//! The Expressive slider (16 dp track, 4×44 handle bar with 6 dp gaps) whose
//! active track can turn into a wave while music plays, and the wavy linear
//! progress indicator.

use std::f32::consts::TAU;

use egui::{
    Align2, Color32, Context, Id, Pos2, Rect, Response, Sense, Shape, Stroke, Ui, Vec2, epaint::PathShape, pos2,
    vec2,
};

use super::{anim, paint, paint::Radii};
use crate::{
    Theme, TypeRole,
    tokens::{Elevation, shape},
};

/// Thickness of the active track while it is a wave (a bar is the track's).
const WAVE_THICKNESS: f32 = 6.0;

/// Wave geometry (wavy progress: amplitude 3, wavelength 40).
#[derive(Clone, Copy, Debug)]
pub struct Wave {
    pub amplitude: f32,
    pub wavelength: f32,
    /// Phase speed in wavelengths per second.
    pub speed: f32,
}

impl Default for Wave {
    fn default() -> Self {
        Self {
            amplitude: 3.0,
            wavelength: 40.0,
            speed: 0.6,
        }
    }
}

/// A card that closes on a press outside it (the settings' pinned ⓘ card)
/// notes, every frame it is up, `keep`: what of the window keeps it open.
/// A press that begins outside every `keep` noted the frame before only
/// closes the card: a slider under it takes no value from that press (it
/// used to, so a click to put a card away moved the slider under the
/// pointer, «Размер текста» to wherever the click was).
pub fn note_dismissible(ctx: &Context, keep: Rect) {
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        let notes = d.get_temp_mut_or_default::<(u64, Vec<Rect>)>(dismissible_id());
        if notes.0 != pass {
            *notes = (pass, Vec::new());
        }
        notes.1.push(keep);
    });
}

fn dismissible_id() -> Id {
    Id::new("md3e-dismissible")
}

/// The pointer was pressed this frame outside what keeps a card up (noted
/// the frame before): the press closes it and is nobody else's.
pub fn press_dismisses(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    let Some((at, keep)) = ctx.data(|d| d.get_temp::<(u64, Vec<Rect>)>(dismissible_id())) else { return false };
    if at + 1 < pass || keep.is_empty() {
        return false;
    }
    ctx.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| !keep.iter().any(|k| k.contains(p))))
}

/// Result of a slider frame.
pub struct SliderOutput {
    pub response: Response,
    /// The value under the pointer while dragging (for a live label).
    pub dragging: Option<f32>,
    /// Set once, when the user releases (or clicks) at a new value.
    pub committed: Option<f32>,
}

#[derive(Clone, Copy)]
struct SliderTouch {
    origin: Pos2,
    last: Pos2,
    t0: f64,
    claimed: bool,
    yielded: bool,
}

/// The shell tests its edge gesture before drawing the slider. Give a press
/// that began in the slider's end cap the next pass to resolve its axis.
pub fn slider_touch_pending(ctx: &Context) -> bool {
    let pass = ctx.cumulative_pass_nr();
    !ctx.input(|i| i.pointer.primary_pressed())
        && ctx.data(|d| d.get_temp::<u64>(Id::new("md3e-slider-pending"))) == Some(pass)
}

/// Shared by continuous and stepped sliders in scrolling content. The widget
/// senses clicks only, leaving the scroll area's drag hit intact.
/// Returns (live pointer, released pointer) in the original track coordinates.
pub fn scroll_slider_touch(ui: &Ui, id: Id, rect: Rect, padding: Vec2) -> (Option<Pos2>, Option<Pos2>) {
    let ctx = ui.ctx();
    let key = id.with("scroll-touch");
    let (pressed, down, origin, cur, now) = ctx.input(|i| {
        let p = &i.pointer;
        (p.primary_pressed(), p.primary_down(), p.press_origin(), p.interact_pos().or(p.latest_pos()), i.time)
    });
    let mut touch = ctx.data(|d| d.get_temp::<SliderTouch>(key));
    if pressed {
        let clip = ui.clip_rect();
        let vis = rect.intersect(clip);
        let hit = Rect::from_x_y_ranges(
            (vis.left() - padding.x).max(clip.left())..=(vis.right() + padding.x).min(clip.right()),
            (vis.top() - padding.y).max(clip.top())..=(vis.bottom() + padding.y).min(clip.bottom()),
        );
        touch = origin.or(cur)
            .filter(|&p| {
                vis.is_positive() && hit.contains(p) && ui.is_rect_visible(rect)
                    && !press_dismisses(ctx) && !crate::is_pointer_occluded(ctx, p)
                    && ctx.layer_id_at(p).is_none_or(|layer| layer == ui.layer_id())
            })
            .map(|p| SliderTouch { origin: p, last: p, t0: now, claimed: false, yielded: false });
    }
    if !ui.is_enabled() || crate::is_scroll_blocked(ctx) {
        touch = None;
    }
    let Some(mut st) = touch else {
        ctx.data_mut(|d| d.remove::<SliderTouch>(key));
        return (None, None);
    };
    st.last = cur.unwrap_or(st.last);
    let delta = st.last - st.origin;
    let (dx, dy) = (delta.x.abs(), delta.y.abs());
    if !st.claimed && !st.yielded {
        let axis = crate::drag_axis(ctx);
        if axis == crate::DragAxis::Vertical || (dy >= 8.0 && dy > dx * 1.15) {
            st.yielded = true;
        } else if axis == crate::DragAxis::Horizontal || (dx >= 4.5 && dx >= dy * 0.9)
            || (now - st.t0 >= 0.14 && delta.length() <= 8.0)
        {
            st.claimed = true;
        }
    }
    if !down {
        ctx.data_mut(|d| d.remove::<SliderTouch>(key));
        let tap = !st.yielded && delta.length() <= 10.0;
        return (None, (st.claimed || tap).then_some(st.last));
    }
    if st.claimed {
        crate::set_control_drag(ctx);
        crate::set_drag_axis(ctx, crate::DragAxis::Horizontal);
    } else if !st.yielded {
        let next = ctx.cumulative_pass_nr().saturating_add(1);
        ctx.data_mut(|d| d.insert_temp(Id::new("md3e-slider-pending"), next));
    }
    if !st.yielded {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(key, st));
    (st.claimed.then_some(st.last), None)
}

fn instant_slider(response: &Response, touch: bool, to_value: impl Fn(Pos2) -> f32) -> (Option<f32>, Option<f32>) {
    let ctx = &response.ctx;
    let ignored_id = response.id.with("dismissing-press");
    let down = ctx.input(|i| i.pointer.any_down());
    let was_ignored = ctx.data(|d| d.get_temp::<bool>(ignored_id)).unwrap_or(false);
    let ignored = (down && was_ignored) || (response.is_pointer_button_down_on() && press_dismisses(ctx));
    ctx.data_mut(|d| d.insert_temp(ignored_id, ignored));
    if ignored || was_ignored {
        return (None, None);
    }
    let active = response.dragged() || response.is_pointer_button_down_on();
    let pos = response.interact_pointer_pos();
    let dragging = pos.filter(|_| active).map(&to_value);
    if active {
        crate::set_control_drag(ctx);
        if touch {
            crate::set_drag_axis(ctx, crate::DragAxis::Horizontal);
        }
    }
    let released = response.drag_stopped() || response.clicked();
    let committed = if touch {
        let key = response.id.with("touch-value");
        let pass = ctx.cumulative_pass_nr();
        let last = ctx.data(|d| d.get_temp::<(u64, f32)>(key))
            .filter(|(at, _)| at.saturating_add(1) == pass)
            .map(|(_, value)| value);
        if !down && (released || last.is_some()) {
            ctx.data_mut(|d| d.remove::<(u64, f32)>(key));
            ctx.input(|i| i.pointer.interact_pos().or(i.pointer.latest_pos())).map(to_value).or(last)
        } else {
            if let Some(value) = dragging {
                ctx.data_mut(|d| d.insert_temp(key, (pass, value)));
            }
            None
        }
    } else {
        pos.filter(|_| released).map(to_value)
    };
    (dragging, committed)
}

fn indicator_rect(ctx: &Context, x: f32, top: f32, size: Vec2) -> Rect {
    let bounds = ctx.content_rect().shrink(8.0);
    let y = top - 12.0 - size.y * 0.5;
    let size = vec2(size.x.max(48.0), size.y.max(44.0));
    let limit = ((bounds.width() - size.x) * 0.5).max(0.0);
    let cx = bounds.center().x;
    Rect::from_center_size(pos2(x.clamp(cx - limit, cx + limit), y), size)
}

/// A horizontal slider over `0..=1`.
pub struct Slider {
    id: Id,
    wave_group: Option<Id>,
    value: f32,
    track: f32,
    width: f32,
    in_scroll: bool,
    touch_padding: Vec2,
    smooth: bool,
    wavy: bool,
    wave: Wave,
    label: Option<Box<dyn Fn(f32) -> String>>,
    active: Option<Color32>,
    inactive: Option<Color32>,
    handle: Option<Color32>,
}

impl Slider {
    pub fn new(id_salt: impl egui::AsId, value: f32) -> Self {
        Self {
            id: Id::new(id_salt),
            wave_group: None,
            value: value.clamp(0.0, 1.0),
            track: 16.0,
            width: f32::INFINITY,
            in_scroll: false,
            touch_padding: vec2(12.0, 4.0),
            smooth: false,
            wavy: false,
            wave: Wave::default(),
            label: None,
            active: None,
            inactive: None,
            handle: None,
        }
    }

    /// Shares the wave's play/pause morph (`wave_k`) and phase across multiple
    /// sliders (for example the floating player bar, its transition overlay,
    /// and the full Now Playing screen) so switching views never snaps or
    /// replays the pause/resume transition.
    pub fn wave_group(mut self, group: impl egui::AsId) -> Self {
        self.wave_group = Some(Id::new("md3e-wave-group").with(group));
        self
    }

    /// Keeps a shared [`Self::wave_group`] play/pause morph synchronized even
    /// on frames when no slider in the group is drawn.
    pub fn sync_wave(ctx: &Context, group: impl egui::AsId, wavy: bool) {
        let theme = Theme::get(ctx);
        let gid = Id::new("md3e-wave-group").with(group);
        let _ = anim::fraction(ctx, gid.with("wave"), if wavy { 1.0 } else { 0.0 }, theme.motion.slow_effects);
    }

    /// Track thickness (16 for XS).
    pub fn track(mut self, t: f32) -> Self {
        self.track = t;
        self
    }

    pub fn width(mut self, w: f32) -> Self {
        self.width = w;
        self
    }

    pub fn in_scroll(mut self, in_scroll: bool) -> Self {
        self.in_scroll = in_scroll;
        self
    }

    pub fn touch_overhang(mut self, dp: f32) -> Self {
        self.touch_padding.x = dp.max(0.0);
        self
    }

    pub fn touch_vertical_padding(mut self, dp: f32) -> Self {
        self.touch_padding.y = dp.max(2.0);
        self
    }

    /// Animate external value changes while following the pointer exactly.
    /// Off by default to keep playback progress frame-accurate.
    pub fn smooth(mut self, smooth: bool) -> Self {
        self.smooth = smooth;
        self
    }

    /// Turns the active part into a wave (animated in and out).
    pub fn wavy(mut self, wavy: bool) -> Self {
        self.wavy = wavy;
        self
    }

    pub fn wave(mut self, wave: Wave) -> Self {
        self.wave = wave;
        self
    }

    /// Text in the value indicator shown while dragging.
    pub fn value_label(mut self, f: impl Fn(f32) -> String + 'static) -> Self {
        self.label = Some(Box::new(f));
        self
    }

    pub fn colors(mut self, active: Color32, inactive: Color32) -> Self {
        self.active = Some(active);
        self.inactive = Some(inactive);
        self
    }

    /// The handle in a colour of its own (the active track's otherwise):
    /// a value that holds while what it sets is lowered for a while.
    pub fn handle_color(mut self, color: Color32) -> Self {
        self.handle = Some(color);
        self
    }

    pub fn show(self, ui: &mut Ui) -> SliderOutput {
        let theme = Theme::get(ui.ctx());
        let s = &theme.scheme;
        let ctx = ui.ctx().clone();
        let width = if self.width.is_finite() {
            self.width
        } else {
            ui.available_width()
        };
        let height = 44.0;
        let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
        let id = ui.id().with(self.id);
        let touch = crate::is_touch_mode(&ctx);
        let arbitrate = self.in_scroll && touch;
        let hit = if touch && !arbitrate { rect.expand2(self.touch_padding) } else { rect };
        let sense = if arbitrate { Sense::click() } else { Sense::click_and_drag() };
        let response = ui.interact(hit, id, sense);
        if !crate::suppress_hover(&ctx) && (response.hovered() || response.dragged()) {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }

        let to_value = |p: Pos2| ((p.x - rect.left()) / rect.width().max(1e-6)).clamp(0.0, 1.0);
        let (dragging, committed) = if arbitrate {
            let (live, release) = scroll_slider_touch(ui, id, rect, self.touch_padding);
            (live.map(to_value), release.map(to_value))
        } else {
            instant_slider(&response, touch, to_value)
        };
        let value = dragging.or(committed).unwrap_or(self.value);
        let paint_value = if !self.smooth {
            value
        } else if dragging.is_some() || committed.is_some() {
            anim::snap_f32(&ctx, id.with("smooth-val"), value);
            value
        } else {
            anim::f32(&ctx, id.with("smooth-val"), value, theme.motion.fast_spatial).clamp(0.0, 1.0)
        };

        if ui.is_rect_visible(rect) {
            let pressed = dragging.is_some();
            let cy = rect.center().y;
            let x = rect.left() + paint_value * rect.width();

            if let Some(st) = crate::glass::surface::slider(&theme, crate::glass::in_glass(&ctx)) {
                let active_col = self.active.unwrap_or(st.active);
                let inactive_col = self.inactive.unwrap_or(st.inactive);
                let handle_col = self.handle.unwrap_or(st.handle);
                let hovered = !crate::suppress_hover(&ctx)
                    && (response.hovered() || response.contains_pointer());
                let hover_k = anim::fraction(
                    &ctx,
                    id.with("hover"),
                    f32::from(u8::from(hovered || pressed)),
                    theme.motion.fast_effects,
                )
                .clamp(0.0, 1.0);

                if st.linear_apple {
                    let drag_k = anim::fraction(
                        &ctx,
                        id.with("drag"),
                        f32::from(u8::from(pressed)),
                        theme.motion.fast_spatial,
                    )
                    .clamp(0.0, 1.0);
                    let t = st.track_height + 2.0 * hover_k + 1.0 * drag_k;
                    let track_rect = Rect::from_min_max(
                        pos2(rect.left(), cy - t * 0.5),
                        pos2(rect.right(), cy + t * 0.5),
                    );
                    paint::container_smooth(
                        ui.painter(),
                        track_rect,
                        Radii::all(t * 0.5),
                        inactive_col,
                        st.inactive_stroke,
                    );
                    let fill_w = (x - rect.left()).max(0.0);
                    if fill_w > 0.5 {
                        let fill_rect = Rect::from_min_max(
                            pos2(rect.left(), cy - t * 0.5),
                            pos2((rect.left() + fill_w).min(rect.right()), cy + t * 0.5),
                        );
                        paint::container_smooth(
                            ui.painter(),
                            fill_rect,
                            Radii::all(t * 0.5),
                            active_col,
                            Stroke::NONE,
                        );
                    }
                    if hover_k > 0.01 {
                        let tw = (st.handle_w_rest + (st.handle_w_press - st.handle_w_rest) * drag_k)
                            * (0.75 + 0.25 * hover_k);
                        let th = (st.handle_h_rest + (st.handle_h_hover - st.handle_h_rest) * drag_k)
                            * (0.75 + 0.25 * hover_k);
                        let tx = x.clamp(rect.left() + tw * 0.5, rect.right() - tw * 0.5);
                        let thumb = Rect::from_center_size(pos2(tx, cy), vec2(tw, th));
                        let shadow_a =
                            ((if theme.dark { 52.0 } else { 26.0 }) * hover_k).round() as u8;
                        paint::container_smooth(
                            ui.painter(),
                            thumb.translate(vec2(0.0, 1.0)),
                            Radii::all(shape::FULL),
                            Color32::from_black_alpha(shadow_a),
                            Stroke::NONE,
                        );
                        let rim = Color32::WHITE
                            .gamma_multiply((if theme.dark { 0.45 } else { 0.85 }) * hover_k);
                        paint::container_smooth(
                            ui.painter(),
                            thumb,
                            Radii::all(shape::FULL),
                            handle_col.gamma_multiply(hover_k),
                            Stroke::new(0.75, rim),
                        );
                    }
                } else {
                    let handle_w = anim::f32(
                        &ctx,
                        id.with("hw"),
                        if pressed { st.handle_w_press } else { st.handle_w_rest },
                        theme.motion.fast_spatial,
                    );
                    let handle_h = anim::f32(
                        &ctx,
                        id.with("hh"),
                        if hovered || pressed { st.handle_h_hover } else { st.handle_h_rest },
                        theme.motion.fast_spatial,
                    );
                    let sea_wave = Wave {
                        amplitude: st.wave_amplitude,
                        ..self.wave
                    };
                    let wavy_now = self.wavy && !pressed;
                    let running = wavy_now && !theme.reduced_motion;
                    let (wave_k, phase) = if let Some(gid) = self.wave_group {
                        let play_k = anim::fraction(
                            &ctx,
                            gid.with("wave"),
                            if self.wavy { 1.0 } else { 0.0 },
                            theme.motion.slow_effects,
                        )
                        .clamp(0.0, 1.0);
                        let drag_k = anim::fraction(
                            &ctx,
                            id.with("drag-flat"),
                            if pressed { 0.0 } else { 1.0 },
                            theme.motion.fast_effects,
                        )
                        .clamp(0.0, 1.0);
                        let phase =
                            wave_phase(&ctx, gid.with("phase"), running, sea_wave.speed);
                        ((play_k * drag_k).clamp(0.0, 1.0), phase)
                    } else {
                        let wave_spring = if pressed {
                            theme.motion.fast_effects
                        } else {
                            theme.motion.slow_effects
                        };
                        let wave_k = anim::fraction(
                            &ctx,
                            id.with("wave"),
                            if wavy_now { 1.0 } else { 0.0 },
                            wave_spring,
                        )
                        .clamp(0.0, 1.0);
                        let phase =
                            wave_phase(&ctx, id.with("phase"), running, sea_wave.speed);
                        (wave_k, phase)
                    };
                    let gap = 6.0;
                    let t = st.track_height;

                    let right = Rect::from_min_max(
                        pos2((x + gap + handle_w * 0.5).min(rect.right()), cy - t * 0.5),
                        pos2(rect.right(), cy + t * 0.5),
                    );
                    if right.width() > 0.5 {
                        paint::container_smooth(
                            ui.painter(),
                            right,
                            Radii([2.0, t * 0.5, t * 0.5, 2.0]),
                            inactive_col,
                            st.inactive_stroke,
                        );
                        if right.width() > 12.0 {
                            let dot = if self.active.is_some() {
                                active_col.gamma_multiply(0.40)
                            } else {
                                st.stop_dot
                            };
                            ui.painter()
                                .circle_filled(pos2(rect.right() - t * 0.5, cy), 1.75, dot);
                        }
                    }

                    let left_end = (x - gap - handle_w * 0.5).max(rect.left());
                    if left_end - rect.left() > 0.5 {
                        let ActiveTrack {
                            thickness,
                            amplitude: amp,
                            end_radius: end_r,
                        } = active_track(left_end - rect.left(), t, wave_k, sea_wave);
                        if amp > 0.05 {
                            wave_path(
                                ui,
                                rect.left() + thickness * 0.5,
                                left_end - thickness * 0.5,
                                cy,
                                amp,
                                sea_wave.wavelength,
                                phase,
                                Stroke::new(thickness, active_col),
                                end_r,
                            );
                        } else {
                            let bar = Rect::from_min_max(
                                pos2(rect.left(), cy - thickness * 0.5),
                                pos2(left_end, cy + thickness * 0.5),
                            );
                            paint::container_smooth(
                                ui.painter(),
                                bar,
                                Radii([thickness * 0.5, end_r, end_r, thickness * 0.5]),
                                active_col,
                                Stroke::NONE,
                            );
                        }
                        if running {
                            ctx.request_repaint_after(std::time::Duration::from_millis(22));
                        }
                    }

                    let handle =
                        Rect::from_center_size(pos2(x, cy), vec2(handle_w, handle_h));
                    if hover_k > 0.01 {
                        paint::container_smooth(
                            ui.painter(),
                            handle.expand(3.0),
                            Radii::all(shape::FULL),
                            active_col.gamma_multiply(0.14 * hover_k),
                            Stroke::NONE,
                        );
                    }
                    paint::container_smooth(
                        ui.painter(),
                        handle.translate(vec2(0.0, 1.0)),
                        Radii::all(shape::FULL),
                        Color32::from_black_alpha(if theme.dark { 48 } else { 22 }),
                        Stroke::NONE,
                    );
                    paint::container_smooth(
                        ui.painter(),
                        handle,
                        Radii::all(shape::FULL),
                        handle_col,
                        Stroke::NONE,
                    );
                }

                if let (true, Some(label)) = (pressed, &self.label) {
                    let text = label(value);
                    let font = TypeRole::LabelLarge.font_id();
                    let galley = ui.painter().layout_no_wrap(text, font, st.tooltip_fg);
                    let size = galley.size() + vec2(32.0, 20.0);
                    let bubble = indicator_rect(&ctx, x, rect.top(), size);
                    let layer = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        id.with("indicator"),
                    ));
                    paint::shadow(&layer, bubble, Radii::all(shape::FULL), Elevation::Level2);
                    paint::container_smooth(
                        &layer,
                        bubble,
                        Radii::all(shape::FULL),
                        st.tooltip_fill,
                        st.tooltip_stroke,
                    );
                    layer.galley(
                        Align2::CENTER_CENTER
                            .anchor_size(bubble.center(), galley.size())
                            .min,
                        galley,
                        st.tooltip_fg,
                    );
                }
            } else {
                let active = self.active.unwrap_or(s.primary);
                let inactive = self.inactive.unwrap_or(s.secondary_container);
                let handle_w = anim::f32(
                    &ctx,
                    id.with("hw"),
                    if pressed { 2.0 } else { 4.0 },
                    theme.motion.fast_spatial,
                );
                // No bounce: a spatial spring undershoots 0 on pause and would
                // have to be clamped there, which cuts the flattening short.
                // While pressed/dragged the wave flattens smoothly to a straight
                // bar following the finger/cursor without pausing playback.
                // With less motion the wave stays, still: «Волна на полосе
                // прогресса» shows either way, only its travel stops.
                let wavy_now = self.wavy && !pressed;
                let running = wavy_now && !theme.reduced_motion;
                let (wave_k, phase) = if let Some(gid) = self.wave_group {
                    let play_k = anim::fraction(
                        &ctx,
                        gid.with("wave"),
                        if self.wavy { 1.0 } else { 0.0 },
                        theme.motion.slow_effects,
                    )
                    .clamp(0.0, 1.0);
                    let drag_k = anim::fraction(
                        &ctx,
                        id.with("drag-flat"),
                        if pressed { 0.0 } else { 1.0 },
                        theme.motion.fast_effects,
                    )
                    .clamp(0.0, 1.0);
                    let phase = wave_phase(&ctx, gid.with("phase"), running, self.wave.speed);
                    ((play_k * drag_k).clamp(0.0, 1.0), phase)
                } else {
                    let wave_spring = if pressed {
                        theme.motion.fast_effects
                    } else {
                        theme.motion.slow_effects
                    };
                    let wave_k = anim::fraction(
                        &ctx,
                        id.with("wave"),
                        if wavy_now { 1.0 } else { 0.0 },
                        wave_spring,
                    )
                    .clamp(0.0, 1.0);
                    let phase = wave_phase(&ctx, id.with("phase"), running, self.wave.speed);
                    (wave_k, phase)
                };
                let gap = 6.0;
                let t = self.track;

                // Inactive track (right of the handle).
                let right = Rect::from_min_max(
                    pos2((x + gap + handle_w * 0.5).min(rect.right()), cy - t * 0.5),
                    pos2(rect.right(), cy + t * 0.5),
                );
                if right.width() > 0.5 {
                    paint::container_smooth(
                        ui.painter(),
                        right,
                        Radii([2.0, shape::FULL, shape::FULL, 2.0]),
                        inactive,
                        Stroke::NONE,
                    );
                    // Stop indicator.
                    if right.width() > 12.0 {
                        ui.painter().circle_filled(
                            pos2(rect.right() - t * 0.5, cy),
                            2.0,
                            active,
                        );
                    }
                }

                // Active track (left of the handle): a bar that turns into a wave.
                // One shape for the whole transition: thickness, amplitude and
                // the corner by the handle all follow `wave_k`, so pausing flattens
                // it without a pop where a bar would replace the wave.
                let left_end = (x - gap - handle_w * 0.5).max(rect.left());
                if left_end - rect.left() > 0.5 {
                    let ActiveTrack { thickness, amplitude: amp, end_radius: end_r } =
                        active_track(left_end - rect.left(), t, wave_k, self.wave);
                    if amp > 0.05 {
                        wave_path(
                            ui,
                            rect.left() + thickness * 0.5,
                            left_end - thickness * 0.5,
                            cy,
                            amp,
                            self.wave.wavelength,
                            phase,
                            Stroke::new(thickness, active),
                            end_r,
                        );
                    } else {
                        let bar = Rect::from_min_max(
                            pos2(rect.left(), cy - thickness * 0.5),
                            pos2(left_end, cy + thickness * 0.5),
                        );
                        paint::container_smooth(
                            ui.painter(),
                            bar,
                            Radii([thickness * 0.5, end_r, end_r, thickness * 0.5]),
                            active,
                            Stroke::NONE,
                        );
                    }
                    if running {
                        ctx.request_repaint_after(std::time::Duration::from_millis(22));
                    }
                }

                let hovered = !crate::suppress_hover(&ctx)
                    && (response.hovered() || response.contains_pointer());
                let hover_k = anim::fraction(
                    &ctx,
                    id.with("hover"),
                    f32::from(u8::from(hovered || pressed)),
                    theme.motion.fast_effects,
                )
                .clamp(0.0, 1.0);
                // Handle bar.
                let handle = Rect::from_center_size(pos2(x, cy), vec2(handle_w, height));
                if hover_k > 0.01 {
                    paint::container_smooth(
                        ui.painter(),
                        handle.expand(3.0),
                        Radii::all(shape::FULL),
                        active.gamma_multiply(0.12 * hover_k),
                        Stroke::NONE,
                    );
                }
                paint::container_smooth(
                    ui.painter(),
                    handle,
                    Radii::all(shape::FULL),
                    self.handle.unwrap_or(active),
                    Stroke::NONE,
                );

                // Value indicator above the handle while dragging.
                if let (true, Some(label)) = (pressed, &self.label) {
                    let text = label(value);
                    let font = TypeRole::LabelLarge.font_id();
                    let galley = ui.painter().layout_no_wrap(text, font, s.inverse_on_surface);
                    let size = galley.size() + vec2(32.0, 20.0);
                    let bubble = indicator_rect(&ctx, x, rect.top(), size);
                    let layer = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        id.with("indicator"),
                    ));
                    paint::container_smooth(
                        &layer,
                        bubble,
                        Radii::all(shape::FULL),
                        s.inverse_surface,
                        Stroke::NONE,
                    );
                    layer.galley(
                        Align2::CENTER_CENTER
                            .anchor_size(bubble.center(), galley.size())
                            .min,
                        galley,
                        s.inverse_on_surface,
                    );
                }
            }
        }
        SliderOutput {
            response,
            dragging,
            committed,
        }
    }
}

/// The active track's shape in the `span` left of the handle (the gap
/// taken off already): its thickness, the wave's amplitude and the radius
/// of its corners by the handle.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ActiveTrack {
    thickness: f32,
    amplitude: f32,
    end_radius: f32,
}

/// [`ActiveTrack`] of a slider whose track is `track` thick, `wave_k` of the
/// way from a bar to a wave.
///
/// Near the start of a song the played part is shorter than the bar is
/// thick: the shape is a dot as wide as the span, so it never reaches into
/// the gap or past the handle, and it shrinks to a point with the span.
/// Shorter than half a wavelength, the wave flattens with the span, so a
/// few pixels of it are never a full crest on a dot. Every value is
/// continuous in the span and in `wave_k`: pausing and playing again morph
/// it, whatever the span.
fn active_track(span: f32, track: f32, wave_k: f32, wave: Wave) -> ActiveTrack {
    let span = span.max(0.0);
    let k = wave_k.clamp(0.0, 1.0);
    let thickness = (track + (WAVE_THICKNESS.min(track) - track) * k).min(span);
    // Between the centres of the two caps: where the wave has room.
    let room = span - thickness;
    let flat = (room / (wave.wavelength * 0.5).max(1.0)).clamp(0.0, 1.0);
    let amplitude = wave.amplitude * k * flat;
    // 2 dp inner corner as a bar, a round cap as a wave.
    let end_radius = (2.0 + (thickness * 0.5 - 2.0) * k).clamp(0.0, thickness * 0.5);
    ActiveTrack { thickness, amplitude, end_radius }
}

/// A sine polyline from `x0` to `x1` around `cy`, with round caps. The wave
/// is anchored at `x1` (the handle) and runs away from it as `phase` grows,
/// so it seems to come out of the handle.
#[allow(clippy::too_many_arguments)]
pub fn wave_line(
    ui: &Ui,
    x0: f32,
    x1: f32,
    cy: f32,
    amplitude: f32,
    wavelength: f32,
    phase: f32,
    stroke: Stroke,
) {
    wave_path(ui, x0, x1, cy, amplitude, wavelength, phase, stroke, stroke.width * 0.5);
}

fn smootherstep(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (10.0 + t * (-15.0 + 6.0 * t))
}

fn smootherstep_deriv(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    30.0 * t * t * (1.0 - t) * (1.0 - t)
}

/// Centerline samples and analytic unit left-normals for a wavy ribbon from
/// `x0` to `x1` around `cy`. A quintic smootherstep envelope tapers amplitude
/// to zero (with zero slope and curvature) over `0.40 * wavelength` at both
/// ends so the wave leaves and meets the caps calm and horizontal.
fn wave_samples(
    x0: f32,
    x1: f32,
    cy: f32,
    amplitude: f32,
    wavelength: f32,
    phase: f32,
    width: f32,
    ppp: f32,
) -> (Vec<Pos2>, Vec<Vec2>) {
    let span = x1 - x0;
    let wavelength = wavelength.max(4.0);
    let k = TAU / wavelength;
    let feather = 1.0 / ppp.max(0.5);
    let outer = width * 0.5 + feather * 0.5;
    let max_amp = if outer > 0.0 { 0.75 / (outer * k * k) } else { amplitude };
    let amp = amplitude.max(0.0).min(max_amp);
    let fade = (wavelength * 0.40).max(1.0);
    // ~24 samples per wavelength (~1.67 dp at 40 dp wavelength) keeps curves
    // smooth with analytic normals while cutting ribbon vertices by ~3x at HiDPI.
    let step = (wavelength / 24.0).clamp(1.5, 1.85);

    let est = (span / step).ceil().max(1.0) as usize + 2;
    let mut pts = Vec::with_capacity(est);
    let mut normals = Vec::with_capacity(est);
    let sample = |x: f32| {
        let u = (x - x0) / fade;
        let v = (x1 - x) / fade;
        let a = smootherstep(u);
        let b = smootherstep(v);
        let env = a * b;
        let d_env = (smootherstep_deriv(u) * b - a * smootherstep_deriv(v)) / fade;
        let theta = k * (x1 - x) - phase;
        let (sin_t, cos_t) = theta.sin_cos();
        let y = cy + amp * env * sin_t;
        let dy_dx = amp * (d_env * sin_t - k * env * cos_t);
        (pos2(x, y), vec2(-dy_dx, 1.0).normalized())
    };

    let mut x = x0;
    while x < x1 - 1e-3 {
        let (p, n) = sample(x);
        pts.push(p);
        normals.push(n);
        x += step;
    }
    if pts.last().is_none_or(|p| (x1 - p.x).abs() > 1e-3) {
        let (p, n) = sample(x1);
        pts.push(p);
        normals.push(n);
    } else if let Some(last) = pts.last_mut() {
        *last = pos2(x1, cy);
        if let Some(n) = normals.last_mut() {
            *n = vec2(0.0, 1.0);
        }
    }
    (pts, normals)
}

/// [`wave_line`] whose end at `x1` has corners of radius `end_radius` (up to
/// half the stroke width, which is the round cap). Rendered as one continuous
/// zero-overdraw antialiased ribbon mesh with integrated caps.
#[allow(clippy::too_many_arguments)]
fn wave_path(
    ui: &Ui,
    x0: f32,
    x1: f32,
    cy: f32,
    amplitude: f32,
    wavelength: f32,
    phase: f32,
    stroke: Stroke,
    end_radius: f32,
) {
    if stroke.width <= 0.0 || stroke.color.a() == 0 {
        return;
    }
    let ppp = ui.painter().pixels_per_point().max(0.5);
    let feather = 1.0 / ppp;
    if x1 <= x0 + 1e-3 {
        ui.painter().add(paint::smooth_disc(pos2(x0, cy), stroke.width * 0.5, stroke.color, feather));
        return;
    }
    let (pts, normals) = wave_samples(x0, x1, cy, amplitude, wavelength, phase, stroke.width, ppp);
    ui.painter().add(paint::ribbon_with_normals(
        &pts,
        &normals,
        stroke.width,
        stroke.color,
        feather,
        end_radius,
    ));
}

/// A straight piece of a track at its exact place: a line segment would be
/// moved to whole pixels, and an end that moves with the playback would jump
/// a pixel at a time.
fn smooth_segment(painter: &egui::Painter, points: [Pos2; 2], stroke: impl Into<Stroke>) {
    painter.add(Shape::Path(PathShape::line(points.to_vec(), stroke.into())));
}

/// The wave's phase (0..TAU) of the slider `id`. It advances while `running`
/// and holds its value otherwise, so a wave that is flattening by a pause
/// stays where it was instead of running on, and the next play continues
/// from the same crest.
fn wave_phase(ctx: &Context, id: Id, running: bool, speed: f32) -> f32 {
    let now = anim::now(ctx);
    ctx.data_mut(|d| {
        let (turns, last) = d.get_temp_mut_or_insert_with(id, || (0.0_f64, now));
        // A frame that comes late (a minimized window) must not spin the wave.
        let dt = (now - *last).clamp(0.0, 0.1);
        if running {
            *turns = (*turns + dt * f64::from(speed)).rem_euclid(1.0);
        }
        *last = now;
        *turns as f32 * TAU
    })
}

/// The wavy linear progress indicator (4 dp, gap 4, stop dot). `fraction` in 0..1.
pub fn wavy_progress(ui: &mut Ui, id_salt: impl egui::AsId, fraction: f32, width: f32) -> Response {
    let theme = Theme::get(ui.ctx());
    let track = crate::glass::surface::slider(&theme, crate::glass::in_glass(ui.ctx()))
        .map_or(theme.scheme.secondary_container, |st| st.inactive);
    wavy_progress_on(ui, id_salt, fraction, width, track)
}

/// [`wavy_progress`] with its own track colour, for a container whose
/// colour is the usual track's (the card of Главная on secondary_container).
pub fn wavy_progress_on(ui: &mut Ui, id_salt: impl egui::AsId, fraction: f32, width: f32, track: Color32) -> Response {
    let theme = Theme::get(ui.ctx());
    let s = &theme.scheme;
    let glass = crate::glass::surface::slider(&theme, crate::glass::in_glass(ui.ctx()));
    let (rect, response) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let id = ui.id().with(id_salt);
        let f = anim::fraction(ui.ctx(), id, fraction.clamp(0.0, 1.0), theme.motion.default_effects);
        let cy = rect.center().y;
        let thick: f32 = 4.0;
        let x = rect.left() + f * rect.width();
        let active_col = glass.map_or(s.primary, |st| st.active);
        let stop_col = glass.map_or(s.primary, |st| st.stop_dot);
        let amp = if theme.reduced_motion {
            0.0
        } else {
            glass.map_or(3.0, |st| st.wave_amplitude)
        };
        let active_span = x - rect.left();
        if active_span > 0.5 {
            let thick_active = thick.min(active_span);
            let phase = (anim::now(ui.ctx()) as f32 * 0.6).fract() * TAU;
            wave_line(
                ui,
                rect.left() + thick_active * 0.5,
                (x - thick_active * 0.5).max(rect.left() + thick_active * 0.5),
                cy,
                amp,
                40.0,
                phase,
                Stroke::new(thick_active, active_col),
            );
        }
        let track_start = x + 4.0 + thick * 0.5;
        if track_start < rect.right() - thick * 0.5 {
            smooth_segment(ui.painter(), 
                [pos2(track_start, cy), pos2(rect.right() - thick * 0.5, cy)],
                Stroke::new(thick, track),
            );
            if !glass.is_some_and(|st| st.linear_apple) {
                ui.painter().circle_filled(pos2(rect.right() - 2.0, cy), 2.0, stop_col);
            }
        }
        if amp > 0.0 && f > 0.0 && f < 1.0 {
            ui.ctx().request_repaint();
        }
    }
    response
}

/// The wavy linear progress indicator while how much is not known yet: a
/// wavy piece runs along the track, with the gaps of the determinate one.
pub fn wavy_progress_indeterminate(ui: &mut Ui, width: f32) -> Response {
    let theme = Theme::get(ui.ctx());
    let s = &theme.scheme;
    let glass = crate::glass::surface::slider(&theme, crate::glass::in_glass(ui.ctx()));
    let (rect, response) = ui.allocate_exact_size(vec2(width, 10.0), Sense::hover());
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let cy = rect.center().y;
    let thick = 4.0;
    let (left, right) = (rect.left() + thick * 0.5, rect.right() - thick * 0.5);
    if right <= left {
        return response;
    }
    let (head, tail) = indeterminate_span(anim::now(ui.ctx()), left, right);
    let track = Stroke::new(thick, glass.map_or(s.secondary_container, |st| st.inactive));
    let active_col = glass.map_or(s.primary, |st| st.active);
    // The track before the piece and after it, 4 dp away.
    if tail - 4.0 - thick > left {
        smooth_segment(ui.painter(), [pos2(left, cy), pos2(tail - 4.0 - thick, cy)], track);
    }
    if head + 4.0 + thick < right {
        smooth_segment(ui.painter(), [pos2(head + 4.0 + thick, cy), pos2(right, cy)], track);
    }
    if head > tail {
        let amp = if theme.reduced_motion {
            0.0
        } else {
            glass.map_or(3.0, |st| st.wave_amplitude)
        };
        let phase = (anim::now(ui.ctx()) as f32 * 0.6).fract() * TAU;
        wave_line(ui, tail, head, cy, amp, 40.0, phase, Stroke::new(thick, active_col));
    }
    ui.ctx().request_repaint();
    response
}

/// Where the running piece of [`wavy_progress_indeterminate`] is at `now`
/// (seconds) between `left` and `right`: its head and its tail, clipped.
fn indeterminate_span(now: f64, left: f32, right: f32) -> (f32, f32) {
    const PERIOD: f64 = 1.8;
    let w = right - left;
    let t = (now / PERIOD).fract() as f32;
    // Eased: it starts slow, runs, and slows into the end.
    let e = t * t * (3.0 - 2.0 * t);
    let head = left + (e * 1.4 - 0.05) * w;
    let tail = head - 0.35 * w;
    (head.clamp(left, right), tail.clamp(left, right))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The running piece stays on the track and goes from end to end.
    #[test]
    fn the_running_piece_stays_on_the_track() {
        for i in 0..40 {
            let (head, tail) = indeterminate_span(f64::from(i) * 0.05, 0.0, 100.0);
            assert!((0.0..=100.0).contains(&head) && (0.0..=100.0).contains(&tail) && tail <= head);
        }
        assert_eq!(indeterminate_span(0.0, 0.0, 100.0).1, 0.0);
        assert_eq!(indeterminate_span(1.79, 0.0, 100.0).0, 100.0);
    }

    fn context() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        ctx
    }

    #[test]
    fn touch_in_a_scroll_area_yields_vertically_and_tracks_horizontally_through_lift() {
        use crate::touch_test::{button, frame};
        use egui::Event::PointerMoved;

        for vertical in [true, false] {
            let ctx = crate::touch_test::context();
            let step = |events| frame(&ctx, events, |ui| {
                let so = crate::vertical_scroll(ui, "page", false, true).show(ui, |ui| {
                    ui.add_space(220.0);
                    let output = ui.with_layout(egui::Layout::top_down(egui::Align::Center), |ui| {
                        Slider::new("test", 0.0).in_scroll(true).width(280.0).show(ui)
                    }).inner;
                    ui.add_space(1800.0);
                    (output.response.rect, output.dragging, output.committed)
                });
                (so.inner, so.state.offset.y, crate::is_control_drag(ui.ctx()))
            });
            step(vec![]);
            let ((track, _, _), _, _) = step(vec![]);
            assert_eq!(track.height(), 44.0);
            let start = track.center();
            let ((_, live, commit), _, _) = step(button(start, true));
            assert_eq!((live, commit), (None, None));
            if vertical {
                let end = start - vec2(4.0, 115.0);
                for p in [start - vec2(1.0, 15.0), end] {
                    let ((_, live, commit), y, claimed) = step(vec![PointerMoved(p)]);
                    assert_eq!((live, commit, claimed), (None, None, false));
                    assert!(y > 0.0);
                }
                let ((_, live, commit), y, _) = step(button(end, false));
                assert_eq!((live, commit), (None, None));
                assert!(y >= 100.0);
            } else {
                let ((_, live, commit), y, claimed) = step(vec![PointerMoved(start + vec2(70.0, -30.0))]);
                assert_eq!((live, commit, y, claimed), (Some(0.75), None, 0.0, true));
                let ((_, live, commit), y, _) = step(button(track.right_center() - vec2(0.0, 60.0), false));
                assert_eq!((live, commit, y), (None, Some(1.0), 0.0));
                let left = track.left_center() - vec2(8.0, 0.0);
                step(button(left, true));
                assert_eq!(step(vec![PointerMoved(left + vec2(5.0, 0.0))]).0.1, Some(0.0));
                assert_eq!(step(button(start, false)).0.2, Some(0.5));
                let tap = start - vec2(70.0, 0.0);
                step(button(tap, true));
                assert_eq!(step(button(tap, false)).0.2, Some(0.25));
            }
        }
    }

    #[test]
    fn horizontally_clipped_scroll_slider_ignores_press_outside_clip_rect() {
        use crate::touch_test::{button, frame};
        use egui::Event::PointerMoved;

        let ctx = crate::touch_test::context();
        let clip = Rect::from_min_max(pos2(100.0, 20.0), pos2(260.0, 200.0));
        let slot = Rect::from_min_size(pos2(60.0, 80.0), vec2(280.0, 44.0));
        let step = |events| frame(&ctx, events, |ui| {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(slot).id_salt("clipped-wrap"));
            child.set_clip_rect(clip);
            let output = Slider::new("clipped", 0.5).in_scroll(true).width(280.0).show(&mut child);
            (output.dragging, output.committed, crate::is_control_drag(ui.ctx()))
        });
        step(vec![]);
        step(vec![]);
        let cy = slot.center().y;

        // Just outside left clip boundary (inside unclamped 12 dp overhang): ignored.
        let outside_l = pos2(clip.left() - 4.0, cy);
        assert_eq!(step(button(outside_l, true)), (None, None, false));
        assert_eq!(step(vec![PointerMoved(pos2(200.0, cy))]), (None, None, false));
        assert_eq!(step(button(pos2(200.0, cy), false)), (None, None, false));

        // Just outside right clip boundary (inside unclamped 12 dp overhang): ignored.
        let outside_r = pos2(clip.right() + 4.0, cy);
        assert_eq!(step(button(outside_r, true)), (None, None, false));
        assert_eq!(step(vec![PointerMoved(pos2(160.0, cy))]), (None, None, false));
        assert_eq!(step(button(pos2(160.0, cy), false)), (None, None, false));

        // Inside horizontal clip boundary: tracks and commits normally.
        let inside = pos2(120.0, cy);
        assert_eq!(step(button(inside, true)), (None, None, false));
        let (live, commit, claimed) = step(vec![PointerMoved(pos2(200.0, cy))]);
        assert!(live.is_some() && commit.is_none() && claimed);
        let (_, commit, _) = step(button(pos2(200.0, cy), false));
        assert!(commit.is_some());
    }

    /// A click on a slider that only puts a card away (it was up the frame
    /// before, the click is outside it) sets nothing; the next click does.
    #[test]
    fn a_click_that_puts_a_card_away_sets_no_value() {
        let ctx = context();
        let mut time = 0.0;
        let card = Rect::from_min_size(pos2(500.0, 20.0), vec2(200.0, 100.0));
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
                let o = Slider::new("s", 0.5).width(400.0).show(ui);
                got = (o.dragging, o.committed);
                if card_up {
                    note_dismissible(ui.ctx(), card);
                }
            });
            out.textures_delta.clear();
            got
        };
        let at = pos2(380.0, 22.0);
        let button = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE };
        let click = |frame: &mut dyn FnMut(Vec<egui::Event>, bool) -> (Option<f32>, Option<f32>), card: [bool; 4]| {
            let mut seen = Vec::new();
            seen.push(frame(vec![egui::Event::PointerMoved(at)], card[0]));
            seen.push(frame(vec![button(true)], card[1]));
            seen.push(frame(vec![button(false)], card[2]));
            seen.push(frame(Vec::new(), card[3]));
            seen
        };
        frame(Vec::new(), false);
        // The card is up until the press, which puts it away.
        let seen = click(&mut frame, [true, false, false, false]);
        assert!(seen.iter().all(|(d, c)| d.is_none() && c.is_none()), "{seen:?}");
        let seen = click(&mut frame, [false; 4]);
        assert!(seen.iter().any(|(_, c)| c.is_some()), "a plain click sets it: {seen:?}");
    }

    /// Extracts the centerline Y extent (peak-to-peak amplitude) and nominal
    /// stroke thickness from an open ribbon `Mesh` emitted by `wave_path`.
    fn ribbon_metrics(mesh: &egui::Mesh, feather: f32) -> Option<(f32, f32, Color32)> {
        // Body stations occupy contiguous groups of 4 vertices:
        // [outer_left(A=0), core_left(A>0), core_right(A>0), outer_right(A=0)].
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        let mut thickness = None;
        let mut color = None;
        let mut stations = 0usize;
        for chunk in mesh.vertices.chunks_exact(4) {
            if chunk[0].color.a() == 0
                && chunk[1].color.a() > 0
                && chunk[2].color.a() > 0
                && chunk[3].color.a() == 0
                && chunk[1].color == chunk[2].color
            {
                let mid = chunk[1].pos.lerp(chunk[2].pos, 0.5);
                lo = lo.min(mid.y);
                hi = hi.max(mid.y);
                if thickness.is_none() {
                    thickness = Some(chunk[1].pos.distance(chunk[2].pos) + feather);
                    color = Some(chunk[1].color);
                }
                stations += 1;
            } else {
                break;
            }
        }
        (stations > 5).then(|| (hi - lo, thickness.unwrap_or(0.0), color.unwrap_or(Color32::TRANSPARENT)))
    }

    /// One frame of a 400 px slider at `time`; returns the vertical extent
    /// of the wave centerline (0 if the active track is drawn as a flat bar).
    fn frame(ctx: &Context, time: f64, value: f32, wavy: bool) -> f32 {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 100.0))),
            time: Some(time),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            Slider::new("t", value).width(400.0).wavy(wavy).show(ui);
        });
        out.textures_delta.clear();
        let feather = 1.0 / out.pixels_per_point.max(0.5);
        out.shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Mesh(m) => ribbon_metrics(m, feather).map(|(ext, _, _)| ext),
                _ => None,
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn pausing_flattens_the_wave_smoothly_and_playing_brings_it_back() {
        let ctx = context();
        let dt = 1.0 / 60.0;
        let mut t = 0.0;
        for _ in 0..90 {
            frame(&ctx, t, 0.5, true);
            t += dt;
        }
        let full = frame(&ctx, t, 0.5, true);
        assert!(full > 5.0, "a playing slider is wavy: {full}");

        // Pause: the amplitude only ever shrinks, never jumps, and ends flat.
        let mut last = full;
        let mut biggest_step: f32 = 0.0;
        for _ in 0..180 {
            t += dt;
            let a = frame(&ctx, t, 0.5, false);
            assert!(a <= last + 0.05, "the wave grew while pausing: {last} -> {a}");
            biggest_step = biggest_step.max(last - a);
            last = a;
        }
        assert!(last == 0.0, "the wave did not flatten: {last}");
        assert!(biggest_step < full * 0.25, "the wave popped: step {biggest_step} of {full}");

        // Play again: it grows from flat without a jump.
        let mut last = 0.0;
        for _ in 0..180 {
            t += dt;
            let a = frame(&ctx, t, 0.5, true);
            assert!(a <= full + 0.05, "overshoot: {a}");
            assert!(a + 0.05 >= last || last == 0.0, "the wave shrank while starting: {last} -> {a}");
            assert!(a - last < full * 0.25, "the wave popped in: {last} -> {a}");
            last = a;
        }
        assert!((last - full).abs() < 0.2, "{last} vs {full}");
    }

    #[test]
    fn the_played_part_stays_left_of_the_gap_whatever_its_length() {
        let wave = Wave::default();
        for track in [8.0_f32, 16.0] {
            for s in 0..=160 {
                let span = s as f32 * 0.5;
                for k in 0..=20 {
                    let a = active_track(span, track, k as f32 / 20.0, wave);
                    assert!(a.thickness <= span + 1e-4, "{a:?} in {span}");
                    assert!(a.thickness >= 0.0 && a.amplitude >= 0.0, "{a:?}");
                    assert!(a.end_radius <= a.thickness * 0.5 + 1e-4, "{a:?}");
                    // The wave's crests stay within the bar's own height.
                    assert!(a.amplitude <= wave.amplitude + 1e-4);
                }
            }
        }
        // Mid-song the shape is as it was: a full wave, a full bar.
        let a = active_track(300.0, 16.0, 1.0, wave);
        assert_eq!((a.thickness, a.amplitude), (WAVE_THICKNESS, wave.amplitude));
        let a = active_track(300.0, 16.0, 0.0, wave);
        assert_eq!((a.thickness, a.amplitude, a.end_radius), (16.0, 0.0, 2.0));
    }

    #[test]
    fn the_start_of_the_played_part_morphs_without_a_jump() {
        let wave = Wave::default();
        let (dk, ds) = (0.01_f32, 0.25_f32);
        for track in [8.0_f32, 16.0] {
            for s in 0..=200 {
                let span = s as f32 * ds;
                for k in 0..100 {
                    let k = k as f32 * dk;
                    let a = active_track(span, track, k, wave);
                    let b = active_track(span, track, k + dk, wave);
                    let c = active_track(span + ds, track, k, wave);
                    // A step of the morph or of the song moves every part a
                    // little: no pop between a bar, a dot and a wave.
                    for (x, y, step) in [(a, b, 0.2), (a, c, 0.3)] {
                        assert!((x.thickness - y.thickness).abs() <= step + 1e-4, "{x:?} -> {y:?}");
                        assert!((x.amplitude - y.amplitude).abs() <= step + 1e-4, "{x:?} -> {y:?}");
                        assert!((x.end_radius - y.end_radius).abs() <= step + 1e-4, "{x:?} -> {y:?}");
                    }
                }
            }
        }
    }

    /// The horizontal extents of what one frame paints in the active
    /// colour, the handle (as tall as the slider) left out, and the
    /// slider's rect.
    fn active_extents(ctx: &Context, time: f64, value: f32, wavy: bool, track: f32) -> (Vec<(f32, f32)>, Rect) {
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 100.0))),
            time: Some(time),
            ..Default::default()
        };
        let mut rect = Rect::NOTHING;
        let mut out = ctx.run_ui(input, |ui| {
            rect = Slider::new("t", value)
                .width(400.0)
                .track(track)
                .wavy(wavy)
                .colors(Color32::RED, Color32::BLUE)
                .show(ui)
                .response
                .rect;
        });
        out.textures_delta.clear();
        let red = |c: Color32| c == Color32::RED;
        let feather = 1.0 / out.pixels_per_point.max(0.5);
        let mut found = Vec::new();
        for s in &out.shapes {
            match &s.shape {
                Shape::Circle(c) if red(c.fill) => found.push((c.center.x - c.radius, c.center.x + c.radius)),
                Shape::Rect(r) if r.rect.height() <= 30.0 && red(r.fill) => {
                    found.push((r.rect.left(), r.rect.right()));
                }
                Shape::Mesh(m) if m.vertices.iter().any(|v| red(v.color)) => {
                    let (lo, hi) = m
                        .vertices
                        .iter()
                        .filter(|v| red(v.color))
                        .fold((f32::MAX, f32::MIN), |(lo, hi), v| (lo.min(v.pos.x), hi.max(v.pos.x)));
                    if lo <= hi {
                        found.push((lo - feather * 0.5, hi + feather * 0.5));
                    }
                }
                Shape::Path(p) => {
                    let (top, bottom) = p.points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), q| (lo.min(q.y), hi.max(q.y)));
                    if bottom - top > 30.0 {
                        continue;
                    }
                    let stroked = matches!(p.stroke.color, egui::epaint::ColorMode::Solid(c) if red(c));
                    if red(p.fill) || stroked {
                        let half = if stroked { p.stroke.width * 0.5 } else { 0.0 };
                        let (lo, hi) = p.points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), q| (lo.min(q.x), hi.max(q.x)));
                        found.push((lo - half, hi + half));
                    }
                }
                _ => {}
            }
        }
        (found, rect)
    }

    #[test]
    fn play_and_pause_in_a_row_at_the_start_keep_the_shape_by_the_handle() {
        for track in [8.0_f32, 16.0] {
            let ctx = context();
            let dt = 1.0 / 60.0;
            let mut t = 0.0;
            // 0:00 to 0:20 of 3:13 on a 400 px bar, play and pause every
            // fifth of a second.
            for f in 0..240 {
                let value = 0.1 * f as f32 / 240.0;
                let wavy = (f / 12) % 2 == 0;
                let (found, rect) = active_extents(&ctx, t, value, wavy, track);
                let x = rect.left() + value * rect.width();
                // The stop dot at the far end is the active colour too.
                let active_left: Vec<_> = found.into_iter().filter(|(lo, _)| *lo < x).collect();
                if x - 8.0 - rect.left() > 0.5 {
                    assert!(!active_left.is_empty(), "frame {f}: expected active shape for value={value}");
                }
                for (lo, hi) in active_left {
                    assert!(hi <= x - 6.0 + 0.01, "frame {f}: the played part reaches {hi}, the handle's gap starts at {}", x - 6.0);
                    assert!(lo >= rect.left() - 0.01, "frame {f}: {lo} left of {}", rect.left());
                }
                t += dt;
            }
        }
    }

    #[test]
    fn phase_holds_while_paused_and_ignores_a_long_gap() {
        let ctx = context();
        let id = Id::new("phase");
        let at = |t: f64, running: bool| {
            let mut phase = 0.0;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(t), ..Default::default() }, |_| {
                phase = wave_phase(&ctx, id, running, 0.6);
            });
            out.textures_delta.clear();
            phase
        };
        let a = at(0.0, true);
        let b = at(0.05, true);
        assert!(b > a, "the wave runs while playing");
        let held = at(0.1, false);
        assert_eq!(at(0.15, false), held, "paused: the phase holds");
        assert_eq!(at(5.0, false), held, "paused for long: still the same");
        let c = at(5.05, true);
        assert!((c - held).abs() < 0.5, "playing resumes where it was: {held} -> {c}");
        // A frame hours late (a minimized window) advances by at most 0.1 s.
        let late = at(5.05 + 3600.0, true);
        let max_step = 0.1 * 0.6 * TAU;
        assert!(((late - c).rem_euclid(TAU)) <= max_step + 1e-3, "{c} -> {late}");
    }

    #[test]
    fn a_flat_progress_bar_is_drawn_at_its_exact_place() {
        // Whole pixels would make a slowly growing bar tick along a pixel at
        // a time: every rectangle of the slider keeps its exact place, and the
        // played part ends where the value says, not at a rounded pixel.
        let ctx = context();
        let out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 120.0))),
                time: Some(0.0),
                ..Default::default()
            },
            |ui| {
                Slider::new("exact", 0.3337).width(300.0).show(ui);
            },
        );
        let mut rects = Vec::new();
        for clipped in &out.shapes {
            if let Shape::Rect(r) = &clipped.shape {
                rects.push(r.clone());
            }
        }
        out.drop_without_applying_deltas();
        assert!(!rects.is_empty(), "the slider draws rectangles");
        assert!(rects.iter().all(|r| r.round_to_pixels == Some(false)), "no rectangle is moved to whole pixels");
        assert!(
            rects.iter().any(|r| (r.rect.right() - r.rect.right().round()).abs() > 0.01),
            "some edge sits between pixels: {:?}",
            rects.iter().map(|r| r.rect).collect::<Vec<_>>()
        );
    }

    #[test]
    fn smooth_slider_animates_external_changes_and_snaps_on_drag_and_release() {
        let ctx = context();
        let run = |time: f64, value: f32, events: Vec<egui::Event>| {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(420.0, 100.0))),
                time: Some(time),
                events,
                ..Default::default()
            };
            let mut output = None;
            let out = ctx.run_ui(input, |ui| {
                output = Some(Slider::new("smooth", value).width(400.0).smooth(true).show(ui));
            });
            out.drop_without_applying_deltas();
            let slider = output.unwrap();
            let spring = anim::peek_f32(&ctx, slider.response.id.with("smooth-val")).unwrap();
            (slider, spring)
        };
        let (initial, _) = run(0.0, 0.25, vec![]);
        let mid = initial.response.rect.center();
        run(0.01, 0.75, vec![]);
        let (idle, spring) = run(0.03, 0.75, vec![]);
        assert!(spring > 0.25 && spring < 0.75);
        assert_eq!((idle.dragging, idle.committed), (None, None));

        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let start = mid - vec2(100.0, 0.0);
        run(0.04, 0.75, vec![egui::Event::PointerMoved(start), button(start, true)]);
        let (drag, spring) = run(0.05, 0.75, vec![egui::Event::PointerMoved(mid)]);
        assert_eq!((drag.dragging, spring), (Some(0.5), 0.5));
        let end = mid + vec2(50.0, 0.0);
        let (release, spring) = run(0.06, 0.75, vec![egui::Event::PointerMoved(end), button(end, false)]);
        assert_eq!((release.committed, spring), (Some(0.625), 0.625));
    }

    #[test]
    fn wavy_slider_flattens_while_dragging_and_restores_on_release() {
        let ctx = context();
        let mut rect = Rect::NOTHING;
        let mut wave_id = Id::NULL;
        let run = |t: f64, events: Vec<egui::Event>, rect_out: &mut Rect, id_out: &mut Id| -> f32 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 120.0))),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let so = Slider::new("drag-wave", 0.5).width(300.0).wavy(true).show(ui);
                    *rect_out = so.response.rect;
                    *id_out = so.response.id.with("wave");
                },
            );
            out.textures_delta.clear();
            anim::peek_f32(&ctx, *id_out).expect("wave animation state")
        };
        // Settle wavy at 1.0.
        let k0 = run(0.0, Vec::new(), &mut rect, &mut wave_id);
        assert!(k0 > 0.99, "starts wavy: {k0}");
        let mid = rect.center();
        // Press and drag on slider for ~0.5s: wave flattens smoothly toward 0.0.
        let press = vec![
            egui::Event::PointerMoved(mid),
            egui::Event::PointerButton { pos: mid, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
        ];
        run(0.02, press, &mut rect, &mut wave_id);
        let mut k_drag = 1.0;
        for step in 1..=25 {
            k_drag = run(0.02 + step as f64 * 0.02, vec![egui::Event::PointerMoved(pos2(mid.x + 12.0, mid.y))], &mut rect, &mut wave_id);
        }
        assert!(k_drag < 0.08, "wave must flatten while dragging, got {k_drag}");
        // Release: wave smoothly recovers toward 1.0.
        run(0.54, vec![egui::Event::PointerButton { pos: pos2(mid.x + 12.0, mid.y), button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }], &mut rect, &mut wave_id);
        let mut k_after = 0.0;
        for step in 1..=45 {
            k_after = run(0.54 + step as f64 * 0.02, Vec::new(), &mut rect, &mut wave_id);
        }
        assert!(k_after > 0.92, "wave must return after release, got {k_after}");
    }

    #[test]
    fn shared_wave_group_keeps_pause_state_across_views() {
        let ctx = context();
        let gid = Id::new("md3e-wave-group").with("live-player-progress");
        let step = |t: f64, salt: &str, wavy: bool| -> f32 {
            let mut out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 120.0))),
                    time: Some(t),
                    ..Default::default()
                },
                |ui| {
                    Slider::new(salt, 0.5)
                        .wave_group("live-player-progress")
                        .width(300.0)
                        .wavy(wavy)
                        .show(ui);
                },
            );
            out.textures_delta.clear();
            anim::peek_f32(&ctx, gid.with("wave")).expect("shared wave state")
        };
        // Mini bar plays (wavy = true -> settled at 1.0), then pauses and flattens to 0.0.
        assert!(step(0.0, "bar-progress", true) > 0.99);
        let mut flat = 1.0;
        for i in 1..=40 {
            flat = step(i as f64 * 0.03, "bar-progress", false);
        }
        assert!(flat < 0.02, "mini bar flattened on pause: {flat}");
        // Opening Now Playing with a different slider id sees the already-flat state (no jump back to 1.0).
        let np_first = step(1.25, "np-slider", false);
        assert!(np_first < 0.02, "now playing must open already flat, got {np_first}");
        // Unpausing on Now Playing settles to 1.0, and returning to mini bar stays wavy at 1.0.
        let mut resumed = 0.0;
        for i in 1..=40 {
            resumed = step(1.25 + i as f64 * 0.03, "np-slider", true);
        }
        assert!(resumed > 0.98, "now playing resumed wavy: {resumed}");
        let bar_back = step(2.50, "bar-progress", true);
        assert!(bar_back > 0.98, "mini bar must stay wavy on return, got {bar_back}");
    }

    #[test]
    fn sea_glass_slider_has_zero_glass_callbacks_and_morphs_wave_smoothly() {
        let ctx = context();
        let theme = Theme::default().with_glass(Some(crate::glass::GlassLook::new(
            crate::glass::GlassStyle::Sea,
            crate::glass::GlassVariant::Regular,
            false,
        )));
        theme.install(&ctx);
        let tokens = crate::glass::surface::slider(&theme, false).expect("sea glass slider tokens");

        let run_frame = |time: f64, wavy: bool| -> (f32, Option<f32>, Option<f32>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 100.0))),
                time: Some(time),
                ..Default::default()
            };
            let mut rect = Rect::NOTHING;
            let mut out = ctx.run_ui(input, |ui| {
                rect = Slider::new("sea-s", 0.5).width(400.0).wavy(wavy).show(ui).response.rect;
            });
            out.textures_delta.clear();
            let callbacks = out
                .shapes
                .iter()
                .filter(|s| matches!(s.shape, Shape::Callback(_)))
                .count();
            assert_eq!(callbacks, 0, "sea glass slider must emit zero GPU glass callbacks");

            let feather = 1.0 / out.pixels_per_point.max(0.5);
            let mut wave_extent = 0.0_f32;
            let mut wave_stroke_w = None;
            let mut bar_height = None;
            for s in &out.shapes {
                match &s.shape {
                    Shape::Mesh(m) => {
                        if let Some((ext, thick, col)) = ribbon_metrics(m, feather) {
                            wave_extent = wave_extent.max(ext);
                            assert_eq!(col, tokens.active);
                            wave_stroke_w = Some(thick);
                        }
                    }
                    Shape::Path(p) => {
                        if p.closed && p.fill == tokens.active && !p.points.is_empty() {
                            let (x0, x1) = p.points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), q| {
                                (lo.min(q.x), hi.max(q.x))
                            });
                            let (y0, y1) = p.points.iter().fold((f32::MAX, f32::MIN), |(lo, hi), q| {
                                (lo.min(q.y), hi.max(q.y))
                            });
                            if x0 <= rect.left() + 2.0 && x1 > rect.left() + 50.0 {
                                bar_height = Some(y1 - y0);
                            }
                        }
                    }
                    Shape::Rect(r) if r.fill == tokens.active => {
                        if r.rect.left() <= rect.left() + 2.0 && r.rect.right() > rect.left() + 50.0 {
                            bar_height = Some(r.rect.height());
                        }
                    }
                    _ => {}
                }
            }
            (wave_extent, wave_stroke_w, bar_height)
        };

        let dt = 1.0 / 60.0;
        let mut t = 0.0;
        let mut full = 0.0;
        let mut playing_w = None;
        for _ in 0..90 {
            let (e, w, _) = run_frame(t, true);
            full = e;
            playing_w = w;
            t += dt;
        }
        assert!(full > 3.5, "playing sea glass slider is wavy: {full}");
        let playing_w = playing_w.expect("playing wave stroke");

        let mut last = full;
        let mut biggest_step = 0.0_f32;
        let mut paused_h = None;
        for _ in 0..180 {
            t += dt;
            let (e, _, bh) = run_frame(t, false);
            assert!(e <= last + 0.05, "wave grew while pausing: {last} -> {e}");
            biggest_step = biggest_step.max(last - e);
            last = e;
            if bh.is_some() {
                paused_h = bh;
            }
        }
        assert_eq!(last, 0.0, "wave did not flatten: {last}");
        assert!(biggest_step < full * 0.25, "wave popped: {biggest_step} of {full}");
        let paused_h = paused_h.expect("paused active bar in identical active color");
        assert!(
            (paused_h - playing_w).abs() < 0.25,
            "paused thickness {paused_h} must match wave stroke {playing_w}",
        );

        let mut last = 0.0;
        for _ in 0..180 {
            t += dt;
            let (e, _, _) = run_frame(t, true);
            assert!(e <= full + 0.05, "overshoot: {e}");
            assert!(e + 0.05 >= last || last == 0.0, "wave shrank while resuming: {last} -> {e}");
            assert!(e - last < full * 0.25, "wave popped in: {last} -> {e}");
            last = e;
        }
        assert!((last - full).abs() < 0.2, "{last} vs {full}");
    }

    #[test]
    fn wavy_endpoints_sit_centered_and_horizontal_without_overlapping_cap_circles() {
        let cy = 40.0_f32;
        for step in 0..64 {
            let phase = TAU * step as f32 / 64.0;
            let (pts, normals) = wave_samples(10.0, 210.0, cy, 3.0, 40.0, phase, 6.0, 1.5);
            assert!(pts.len() > 100);
            assert!((pts[0].y - cy).abs() < 1e-4, "left end must sit on centerline: {:?}", pts[0]);
            assert!((pts[pts.len() - 1].y - cy).abs() < 1e-4, "right end must sit on centerline: {:?}", pts[pts.len() - 1]);
            assert!((normals[0].x).abs() < 1e-4 && (normals[0].y - 1.0).abs() < 1e-4, "left tangent must be horizontal");
            let last_n = *normals.last().unwrap();
            assert!(last_n.x.abs() < 1e-4 && (last_n.y - 1.0).abs() < 1e-4, "right tangent must be horizontal");
        }

        // Emitted slider shapes use ONE mesh for the wave and zero extra active circles at the endpoints.
        let ctx = context();
        let active = Color32::from_rgba_unmultiplied(240, 180, 190, 160);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(420.0, 100.0))),
                time: Some(0.5),
                ..Default::default()
            },
            |ui| {
                Slider::new("no-dots", 0.5).width(400.0).wavy(true).colors(active, Color32::GRAY).show(ui);
            },
        );
        out.textures_delta.clear();
        let active_meshes: Vec<_> = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                Shape::Mesh(m) if m.vertices.iter().any(|v| v.color == active) => Some(m),
                _ => None,
            })
            .collect();
        assert_eq!(active_meshes.len(), 1, "expected exactly one unified ribbon mesh");
        let mesh = active_meshes[0];
        assert!(mesh.vertices.iter().all(|v| v.pos.x.is_finite() && v.pos.y.is_finite()));
        assert!(mesh.indices.iter().all(|&idx| (idx as usize) < mesh.vertices.len()));
        // Only the far-right stop dot may be an active Circle (x > 380); zero cap circles near the wave!
        let wave_circles = out
            .shapes
            .iter()
            .filter(|s| matches!(&s.shape, Shape::Circle(c) if c.fill == active && c.center.x < 300.0))
            .count();
        assert_eq!(wave_circles, 0, "wave must not paint separate overlapping cap circles");
    }

    #[test]
    fn determinate_wavy_progress_draws_nothing_at_zero() {
        let ctx = context();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 40.0))),
                time: Some(0.1),
                ..Default::default()
            },
            |ui| {
                wavy_progress(ui, "zero-prog", 0.0, 200.0);
            },
        );
        out.textures_delta.clear();
        let meshes = out.shapes.iter().filter(|s| matches!(s.shape, Shape::Mesh(_))).count();
        assert_eq!(meshes, 0, "zero-fraction progress must not emit an active dot mesh");
    }
}
