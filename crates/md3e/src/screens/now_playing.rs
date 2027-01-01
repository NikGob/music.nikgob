//! Now Playing: morphing cover inside a dotted ring
//! that turns and follows the spectrum, wavy progress, the hero play button
//! in a standard button group, one content slot, and the ambient
//! background (soft colour clouds following the bass).
//!
//! Wide windows put the cover on the left and the text and controls beside
//! it; narrow ones stack them. The content is laid out for the full window
//! even while the container grows out of the floating player, so nothing
//! reflows during the transition (the shell scales and fades it instead).

use egui::{Color32, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_motion::Animated;
use nikgob_view::{Command, CoverShape, LikeTarget, NpSlot, Repeat, RingStyle, Status, ViewState};

use super::{
    chrome::{self, Act, Chrome, WheelZone, Where},
    common,
    pages::{PageState, sound},
    pane,
    stage::{Part, Stage},
};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        ButtonGroup, IconButton, Item, Size, Slider, Style, anim,
        button::{Colors, Shape as BtnShape},
        paint::{self, Radii},
    },
    size_class,
};

mod ring;
mod shapes;

pub use shapes::{Outline, cover_shape};
pub(crate) use ring::{preview, turn as cover_turn};
pub(crate) use shapes::{change_shape, cover_angle, material, pair_morph, random_pool, reroll_shape, shape_cubics, shape_swap};

use self::ring::{RING_PAD, RingInput, bars_rest, bars_room, cava, dots_reach, pulse, ring, ring_on, ring_scale, ring_shown, turn};
use self::shapes::{OPTICAL_MAX, cover_shape_in, optical_boost};

#[cfg(test)]
use self::ring::{BAR_COUNT, Cava, cava_targets, circle_path, dot_phase};
#[cfg(test)]
use self::shapes::{BINS, CoverTurn, cover_morph, square_pose, symmetry};
#[cfg(test)]
use nikgob_shapes::{MaterialShape, Point};
#[cfg(test)]
use std::f32::consts::TAU;

/// Which single tap is waiting out the double click delay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Tap {
    Pause,
}

/// One frame of the cover's tap gesture (see [`cover_tap`]).
#[derive(Debug, Default, PartialEq)]
struct TapStep {
    /// The first tap still waiting out the window: what it will do, when
    /// it landed.
    keep: Option<(Option<Tap>, f64)>,
    /// What the player is told now.
    fire: Option<Tap>,
    /// `fire` was shown when the tap landed, not now.
    delayed: bool,
    /// The play button turns now; the player hears it later.
    show: bool,
    /// What was shown is taken back: the player never heard it.
    unshow: bool,
    /// A double tap: the cover changes shape.
    shape: bool,
}

/// The cover's tap or double tap at `now`. `waiting` is the first tap kept
/// from before; with `instant`, a tap acts at once and a second one undoes
/// it, otherwise it acts once the `window` has passed and only shows at
/// once.
fn cover_tap(waiting: Option<(Option<Tap>, f64)>, tapped: bool, single: Option<Tap>, instant: bool, now: f64, window: f64) -> TapStep {
    let mut step = TapStep { keep: waiting, ..TapStep::default() };
    if tapped {
        match waiting {
            Some((done, at)) if now - at <= window => {
                step.keep = None;
                step.shape = true;
                if instant {
                    // The first tap already paused: take it back.
                    step.fire = done;
                } else {
                    step.unshow = done.is_some();
                }
            }
            _ => {
                step.keep = Some((single, now));
                if instant {
                    step.fire = single;
                } else {
                    step.show = single.is_some();
                }
            }
        }
    }
    if let Some((tap, at)) = step.keep
        && now - at > window
    {
        step.keep = None;
        if !instant {
            // Left from before the player was closed: dropped, with what
            // it showed.
            step.fire = tap.filter(|_| now - at < window + 0.25);
            step.delayed = step.fire.is_some();
            step.unshow = tap.is_some() && step.fire.is_none();
        }
    }
    step
}

/// The container under Now Playing: the floating pill's colour and radius
/// turning into the full surface as `k` goes 0 → 1.
pub fn container(ui: &Ui, rect: Rect, k: f32) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let kc = k.clamp(0.0, 1.0);
    if theme.glass.is_some() {
        let liquid = theme.glass.is_some_and(crate::glass::GlassLook::liquid);
        let start_radius = if liquid { 22.0 } else { crate::components::toolbar::HEIGHT * 0.5 };
        let radius = start_radius.min(rect.height() * 0.5) * (1.0 - kc);
        let origin = crate::glass::surface::transition_origin(&theme).unwrap_or_else(|| crate::glass::tone(&theme));
        let t = (kc / 0.24).clamp(0.0, 1.0);
        let alpha = t * t * (3.0 - 2.0 * t);
        let bg = crate::lerp_color(origin, s.surface, kc).gamma_multiply(alpha);
        paint::container(ui.painter(), rect, Radii::all(radius), bg, Stroke::NONE);
        return;
    }
    // The pill's own radius going to square corners; a full radius on the
    // growing rect would leave the content's rectangular clip poking out
    // of big round ends.
    let radius = (crate::components::toolbar::HEIGHT * 0.5).min(rect.height() * 0.5) * (1.0 - kc);
    let bg = crate::lerp_color(s.primary_container, s.surface, kc);
    paint::container(ui.painter(), rect, Radii::all(radius), bg, Stroke::NONE);
}

/// Floating glass over Now Playing's ambient clouds: uses [`GlassVariant::Clear`]
/// in Liquid Glass unless the user explicitly selected [`GlassVariant::Tinted`].
fn np_glass(theme: &Theme, rect: Rect) -> crate::glass::Glass {
    let g = crate::glass::Glass::new(rect);
    if let Some(look) = theme.glass
        && look.liquid()
        && look.variant != crate::glass::GlassVariant::Tinted
    {
        g.variant(crate::glass::GlassVariant::Clear)
    } else {
        g
    }
}

/// `r` with its corner on the pixel grid (crisp text, no "Unaligned").
fn snap(ui: &Ui, r: Rect) -> Rect {
    let ppp = ui.ctx().pixels_per_point();
    let min = pos2((r.min.x * ppp).round() / ppp, (r.min.y * ppp).round() / ppp);
    Rect::from_min_size(min, r.size())
}

/// Draws Now Playing over `rect` (the whole window). `embedded` = mini mode,
/// with no close button. Returns true when the user closes it (the close
/// button, a click on empty space, a swipe down, or a navigation chosen
/// from a menu).
pub fn show(
    ui: &mut Ui,
    rect: Rect,
    state: &ViewState,
    embedded: bool,
    pages: &mut PageState,
    chrome: &mut Chrome,
    out: &mut Vec<Command>,
) -> bool {
    show_on(ui, rect, state, embedded, pages, chrome, &Stage::REAL, out)
}

/// [`show`] for the real screen ([`Stage::REAL`]) or the settings' stage:
/// the copy keeps springs of its own, reads no pointer, claims neither the
/// wheel nor the snackbars' spot, plays on the levels it is given and
/// notes where its parts are. (Its commands are the caller's to drop.)
#[allow(clippy::too_many_arguments)]
pub fn show_on(
    ui: &mut Ui,
    rect: Rect,
    state: &ViewState,
    embedded: bool,
    pages: &mut PageState,
    chrome: &mut Chrome,
    stage: &Stage,
    out: &mut Vec<Command>,
) -> bool {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let p = &state.player;
    // Local playback follows audible state; remote targets may show pending_play.
    let pending = if stage.live { chrome.pending_play_for(state) } else { None };
    let playing = pending.unwrap_or(p.status == Status::Playing && !super::output::lost(state));
    let mut closed = false;
    let levels_bass = stage.bass(pages.levels_bass);
    let bands = stage.bands(&chrome.bands);

    // The layer must know its size, or the wheel scrolls the page under it.
    ui.expand_to_include_rect(rect);
    // Swallow input under the overlay; a click on empty space or a swipe
    // down closes it.
    let bg = ui.interact(rect, ui.id().with("np-bg"), Sense::click_and_drag());
    if !embedded
        && stage.live
        && bg.drag_stopped()
        && let Some(d) = bg.total_drag_delta()
        && d.y > 96.0
        && d.y > d.x.abs() * 1.5
    {
        closed = true;
    }
    {
        let _p = crate::prof::scope("np.ambient");
        ambient(ui, rect, state, levels_bass, stage);
    }
    let motion = !theme.reduced_motion;
    let bass = if playing { levels_bass } else { 0.0 };
    // The ring comes in a little slower than it goes, both on the
    // critically damped effects springs (no overshoot), and its size never
    // changes the cover's.
    let ring_shown = ring_shown(state.prefs.ring, state.prefs.cover_shape, playing);
    let ring_spring = if ring_shown { theme.motion.slow_effects } else { theme.motion.default_effects };
    let ring_k = anim::fraction(&ctx, stage.id("np-ring-shown"), if ring_shown { 1.0 } else { 0.0 }, ring_spring).clamp(0.0, 1.0);
    // While the ring fades on a pause its dots fall back at their own pace.
    let (kick, transients) = if motion && (playing || ring_k > 0.01) {
        pulse(ui, stage.id("np-pulse"), bass, &bands, playing)
    } else {
        (0.0, Vec::new())
    };
    let (live_kick, live_transients): (f32, &[f32]) = if playing { (kick, &transients) } else { (0.0, &[]) };
    {
        let _p = crate::prof::scope("np.bg_shapes");
        super::bg_shapes::paint(ui, stage.id("np-bg-shapes"), rect, &state.prefs, playing && stage.moving, live_kick, live_transients, bass);
    }
    stage.part(&ctx, Part::Background, rect);

    let class = size_class(rect.width());
    let margin = class.margin();
    let inner = rect.shrink2(vec2(margin, 16.0));
    // Content scrolls; the wheel elsewhere changes volume.
    if stage.live {
        chrome.volume_zone(rect, WheelZone::Np);
    }

    // Header.
    let header = snap(ui, Rect::from_min_size(inner.min, vec2(inner.width(), 48.0)));
    let mut hui = ui.new_child(
        UiBuilder::new()
            .max_rect(header)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    if !embedded
        && hui
            .add(IconButton::new(Icon::ExpandMore).tooltip(nikgob_core::i18n::player().collapse_tooltip).id_salt("np-close"))
            .clicked()
    {
        closed = true;
    }
    let (ctx_text, ctx_link) = p.cached_context();
    let left_used = hui.min_rect().right() - header.left();
    let right_used = hui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let more = ui.add(IconButton::new(Icon::MoreVert).tooltip(nikgob_core::i18n::common().more).id_salt("np-more"));
        if let Some(t) = p.current.as_ref() {
            // The track's one list, the visualizer before it, the delete
            // last.
            // «Текст песни» while its button is hidden (L opens it too).
            let lyrics = (!state.prefs.player_buttons.lyrics).then_some(Act::Lyrics);
            // «Где играть» while the content is open (its layouts have no
            // row for the button) and this computer plays: another
            // device's pill stands under the progress bar then.
            let output = (chrome.np_slot != NpSlot::None && state.target.is_none() && super::output::available(state)).then_some(Act::Output);
            let karaoke = state.karaoke.available.then_some(Act::Karaoke);
            // Built only while the menu shows.
            let rows = || {
                let top: Vec<Act> = lyrics.into_iter().chain(output).chain(karaoke).chain([Act::Visualizer, Act::SleepMenu]).collect();
                Chrome::player_rows(&ctx, t, state, &top, true, true)
            };
            chrome.track_menu(&more, "np-more", rows, t, state, Where::Np, out);
        }
        let (sleep_bg, sleep_fg) = if crate::glass::liquid(&ctx) {
            (crate::glass::inner_fill(&theme, 1.0), crate::glass::label(&theme))
        } else if crate::glass::sea(&ctx) {
            crate::glass::surface::chip(&theme, true, true, true)
                .map_or((s.secondary_container, s.on_secondary_container), |c| (c.fill, c.fg))
        } else {
            (s.secondary_container, s.on_secondary_container)
        };
        super::sleep_ui::chip(ui, state, "np-sleep", sleep_bg, sleep_fg, class == crate::tokens::SizeClass::Compact, out);
        if stage.live && chrome.np_slot != NpSlot::Lyrics {
            super::karaoke_ui::bar_chip(ui, state, "np-karaoke", sleep_bg, sleep_fg, class == crate::tokens::SizeClass::Compact);
        }
        // Q and L work with the buttons hidden (Settings → Вид).
        let buttons = state.prefs.player_buttons;
        let on_glass = theme.glass.is_some();
        let liquid = theme.glass.is_some_and(crate::glass::GlassLook::liquid);
        let under = on_glass.then(|| ui.painter().add(egui::Shape::Noop));
        let switch = |icon: Icon, on: bool| {
            let b = IconButton::new(icon).style(Style::Tonal).selected(on);
            if liquid {
                let colors = if on {
                    Colors { container: crate::glass::inner_fill(&theme, 1.0), content: s.primary, border: Color32::TRANSPARENT }
                } else {
                    Colors { container: Color32::TRANSPARENT, content: crate::glass::label(&theme), border: Color32::TRANSPARENT }
                };
                b.colors(colors)
            } else if on_glass {
                b.colors(
                    crate::glass::surface::toggle_in_glass(&theme, on)
                        .unwrap_or_else(|| crate::glass::button_colors(&theme, on)),
                )
            } else {
                b
            }
        };
        let mut switches = Rect::NOTHING;
        let mut draw_switches = |ui: &mut Ui| {
            if buttons.queue {
                let r = ui.add(
                    switch(Icon::QueueMusic, chrome.np_slot == NpSlot::Queue)
                        .tooltip(nikgob_core::i18n::player().queue_tooltip)
                        .id_salt("np-queue-btn"),
                );
                switches = switches.union(r.rect);
                if r.clicked() {
                    chrome.np_slot.toggle(NpSlot::Queue);
                }
            }
            if buttons.lyrics {
                let r = ui.add(
                    switch(Icon::Lyrics, chrome.np_slot == NpSlot::Lyrics)
                        .tooltip(nikgob_core::i18n::player().lyrics_tooltip)
                        .id_salt("np-lyrics-btn"),
                );
                switches = switches.union(r.rect);
                if r.clicked() {
                    chrome.np_slot.toggle(NpSlot::Lyrics);
                }
            }
        };
        if on_glass {
            crate::glass::with_glass_scope(&ctx, || draw_switches(ui));
        } else {
            draw_switches(ui);
        }
        if let Some(at) = under
            && switches.is_positive()
        {
            np_glass(&theme, switches.expand(4.0)).paint_at(ui.painter(), at);
        }
        header.right() - ui.min_rect().left()
    }).inner;
    // Centred on the whole screen, not in the gap between the buttons.
    let side = left_used.max(right_used).max(0.0) + 8.0;
    let title = Rect::from_min_max(pos2(header.left() + side, header.top()), pos2(header.right() - side, header.bottom()));
    if title.width() > 40.0 {
        let mut tui = ui.new_child(
            UiBuilder::new()
                .max_rect(title)
                .layout(egui::Layout::centered_and_justified(egui::Direction::LeftToRight)),
        );
        // The album, playlist or artist it plays from: its name is a link to
        // its page, like the album under the title.
        match (ctx_link, p.context_page.clone()) {
            (Some(name), Some(page)) => {
                let format = TypeRole::TitleSmall.style().text_format(s.on_surface_variant);
                if crate::components::link_label(&mut tui, "np-context", &ctx_text, &[name], format).clicked.is_some() {
                    chrome.nav = Some(page);
                }
            }
            _ => {
                common::label(&mut tui, &ctx_text, TypeRole::TitleSmall, s.on_surface_variant);
            }
        }
    }

    let body = Rect::from_min_max(pos2(inner.left(), header.bottom() + 16.0), inner.max);
    let slot_open = chrome.np_slot != NpSlot::None;
    let mega_k = anim::fraction(&ctx, stage.id("np-mega"), if slot_open { 1.0 } else { 0.0 }, theme.motion.default_spatial).clamp(0.0, 1.0);
    let content_alpha = slot_opacities(&ctx, chrome.np_slot, stage);
    let main = body;

    // Layout: cover beside the text when there is room, above it otherwise,
    // with room for all the cover may grow to on a beat.
    let prefs = &state.prefs;
    let normal = normal_layout(main, Reach::of(prefs));
    let (wide, cover_box, info_rect) = (normal.wide, normal.cover_box, normal.info_rect);

    if stage.live {
        snack_spot(&ctx, rect, wide, slot_open, cover_box, info_rect);
    }

    // Cover: playing → its shape, paused → rounded square (with «Менять
    // форму на паузе» off it keeps the shape, only still); the ring follows
    // the outline through the morph.
    // Taps: a click on empty space closes at once, one on the cover shape
    // pauses; a second tap on the shape soon after changes the outline
    // instead. While that gesture is on, a tap on the shape waits only our
    // own double-tap window (`Prefs::np_tap_wait`, not egui's 0.3 s);
    // closing never waits. With no wait at all the tap pauses at once and
    // a second one undoes the pause as it changes the shape.
    let wait = f64::from(prefs.np_tap_wait.clamp(0.0, 0.4));
    let instant = wait < 0.05;
    let double_tap = if instant { 0.3 } else { wait };
    let gesture = match prefs.dbl_click_shape {
        0 => false,
        1 => prefs.cover_shape == CoverShape::Random,
        _ => prefs.cover_shape != CoverShape::Original,
    };
    let tap_id = stage.id("np-tap");
    let toward_now = playing || (pending.is_none() && p.status == Status::Buffering) || !prefs.cover_pause_morph;
    // A tap that may still turn into a double tap leaves the cover's shape
    // alone (the play button shows the pause at once): it squares only once
    // the pause is sure, instead of squaring and then changing shape.
    let now_t = ctx.input(|i| i.time);
    let tap_waiting = stage.live
        && gesture
        && ctx
            .data(|d| d.get_temp::<(Option<Tap>, f64)>(tap_id))
            .is_some_and(|(tap, at)| tap.is_some() && now_t - at <= double_tap);
    let held_id = stage.id("np-cover-toward");
    let toward = if tap_waiting {
        ctx.data(|d| d.get_temp::<bool>(held_id)).unwrap_or(toward_now)
    } else {
        ctx.data_mut(|d| d.insert_temp(held_id, toward_now));
        toward_now
    };
    let morph = anim::fraction(
        &ctx,
        stage.id("np-cover-morph"),
        if toward { 1.0 } else { 0.0 },
        theme.motion.default_spatial,
    );
    let mega = mega_layout(body, Some(&normal));
    // Whether it plays or not: a pause never resizes the cover.
    let bars = ring_on(prefs.ring, prefs.cover_shape) && prefs.ring_style == RingStyle::Bars;
    let current = p.current.as_ref();
    let shape = cover_shape_in(&ctx, stage.id("np-random-shape"), prefs.cover_shape, &prefs.random_shapes, current);
    // The ring and bars breathe proportionally with the cover on large displays.
    let pad = normal.ring_room;
    let normal_cover = normal.cover;
    let cover_rect = if theme.reduced_motion { normal_cover } else { lerp_rect(normal_cover, mega.cover, mega_k) };
    let swap = shape_swap(&ctx, stage, shape, toward && morph >= 0.85, theme.reduced_motion);
    let uri = current.and_then(|t| t.cover.as_ref()).map(|c| c.uri());
    // «Обложка → Скорость» and «Пульсация → Сила».
    let period = if prefs.cover_spin && motion { prefs.cover_spin_s.max(1.0) } else { 0.0 };
    let spin = turn(ui, stage.id("np-cover-angle"), playing, bass, period, prefs.cover_ccw);
    let swell = if prefs.cover_pulse { 1.0 + prefs.cover_pulse_strength * live_kick } else { 1.0 };
    // Instant feedback: the cover sinks a little while pressed, so a tap
    // feels taken even while it waits to see whether a second one comes.
    // (The stage's copy is pressed by its scene, not the pointer.)
    let pressing = if stage.live {
        (prefs.cover_click_pause || prefs.dbl_click_shape > 0)
            && ctx.input(|i| {
                let inside = |p: Pos2| p.distance(cover_rect.center()) < cover_rect.width() * 0.45;
                i.pointer.primary_down()
                    && i.pointer.press_origin().is_some_and(inside)
                    && i.pointer.interact_pos().is_some_and(inside)
            })
    } else {
        stage.pressed
    };
    let press = anim::fraction(&ctx, stage.id("np-cover-press"), if pressing { 1.0 } else { 0.0 }, theme.motion.fast_spatial);
    // Scalloped/polygonal shapes dip inward from the square's corners; a slight
    // optical boost while morphed (by the shape's area) keeps their visual
    // mass level with the paused square.
    let optical = shape.map_or(1.0, |s| 1.0 + (optical_boost(s) - 1.0) * morph.clamp(0.0, 1.0));
    let swell = swell * optical * (1.0 - 0.04 * press);
    let shaped = Rect::from_center_size(cover_rect.center(), cover_rect.size() * swell);
    // No spin through the morph; the shape turns once it is reached.
    let angle = cover_angle(ui, stage.id("np-cover-lobes"), shape, spin, morph, toward);
    let outline = match swap {
        Some((from, to, t)) => Outline::swap(from, to, t, shaped, angle),
        _ => Outline::new(shape, morph, shaped, angle),
    };
    let mega_outline = theme
        .reduced_motion
        .then(|| Outline::new(shape, morph, mega.cover, 0.0));
    let ring_scope = crate::prof::scope("np.ring");
    // Gone and settled: nothing of the ring runs (no frames asked for).
    if ring_k > 0.01 {
        // Against the cover, at its own pace; still with reduced motion.
        let period = if motion { nikgob_view::RING_SPIN_S } else { 0.0 };
        let angle = turn(ui, stage.id("np-ring-angle"), playing, bass, period, !prefs.cover_ccw);
        let heights = if bars { cava(ui, stage, &bands, playing && motion) } else { Vec::new() };
        let mega_pad = if bars { (mega.cover.width() * 0.15).clamp(mega.ring_pad, 96.0) } else { mega.ring_pad };
        let ring_room = pad + (mega_pad - pad) * mega_k;
        let mega_scale = ring_scale(mega.cover.width());
        let scale = if theme.reduced_motion { normal.ring_scale } else { normal.ring_scale + (mega_scale - normal.ring_scale) * mega_k };
        let mut input = RingInput {
                style: prefs.ring_style,
                angle,
                transients: &transients,
                bars: &heights,
                room: ring_room,
                kick,
                // Every style follows the outline as it morphs.
                alpha: ring_k,
                shown: ring_k,
                base: cover_rect.width(),
                scale,
                key: egui::Id::new("np-ring-dots"),
        };
        let alpha = input.alpha;
        input.alpha *= if theme.reduced_motion || !mega.wide { 1.0 - mega_k } else { 1.0 };
        ring(ui, &outline, &input);
        if let Some(mega_outline) = &mega_outline
            && mega.wide
        {
            input.alpha = alpha * mega_k;
            input.room = mega_pad;
            input.base = mega.cover.width();
            input.scale = mega_scale;
            ring(ui, mega_outline, &input);
        }
    }
    drop(ring_scope);
    let cover_scope = crate::prof::scope("np.cover");
    if let Some(mega_outline) = &mega_outline {
        let mut normal_ui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("np-cover-fade"));
        normal_ui.multiply_opacity(1.0 - mega_k);
        outline.paint_swap(&normal_ui, stage.id("np-cover"), uri.as_deref());
        let mut mega_ui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("mega-cover-fade"));
        mega_ui.multiply_opacity(mega_k);
        mega_outline.paint_swap(&mega_ui, stage.id("np-mega-cover"), uri.as_deref());
    } else {
        outline.paint_swap(ui, stage.id("np-cover"), uri.as_deref());
    }
    drop(cover_scope);
    stage.part(&ctx, Part::Cover, cover_rect);
    stage.part(&ctx, Part::Ring, lerp_rect(cover_box, mega.cover.expand(mega.ring_pad), mega_k));
    let mut cover_resp = ui.interact(cover_rect, ui.id().with("np-cover"), Sense::click());
    // Only the shape itself is the cover: its square's corners count as
    // the background.
    let on_shape = |pos: Option<Pos2>| pos.is_some_and(|p| outline.contains(p));
    let hover_shape = cover_resp.hovered() && on_shape(cover_resp.hover_pos());
    if prefs.cover_click_pause && hover_shape {
        cover_resp = cover_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let shape_clicked = cover_resp.clicked() && on_shape(cover_resp.interact_pointer_pos());
    let corner_clicked = cover_resp.clicked() && !shape_clicked;
    let fast_motion = prefs.cover_spin
        || prefs.cover_pulse
        || ring_k > 0.01
        || prefs.bg_shapes != nikgob_view::BgShapes::Off;
    if playing && !theme.reduced_motion && fast_motion {
        stage.repaint(&ctx);
    }

    let info_rect = snap(ui, info_rect);
    // Swallows clicks on the info column so they don't close the player.
    ui.interact(info_rect, ui.id().with("np-info-bg"), Sense::click());

    // Taps (see `tap_id` above).
    if stage.live && (bg.clicked() || corner_clicked) {
        match outside_click(chrome.np_slot, embedded) {
            Outside::CloseInfo => chrome.np_slot = NpSlot::None,
            Outside::ClosePlayer => {
                ctx.data_mut(|d| d.remove::<(Option<Tap>, f64)>(tap_id));
                closed = true;
            }
            Outside::Nothing => {}
        }
    }
    let single = (prefs.cover_click_pause && shape_clicked).then_some(Tap::Pause);
    // The first tap of the gesture waits out the double-tap window before
    // the player hears it, but the cover and the play button turn at once;
    // a second tap in the window takes that back and changes the shape.
    let mut delayed = false;
    let fire = if !stage.live {
        None
    } else if gesture {
        let now = ctx.input(|i| i.time);
        let waiting = ctx.data(|d| d.get_temp::<(Option<Tap>, f64)>(tap_id));
        let step = cover_tap(waiting, shape_clicked, single, instant, now, double_tap);
        if step.keep != waiting {
            ctx.data_mut(|d| match step.keep {
                Some(keep) => {
                    d.insert_temp(tap_id, keep);
                }
                None => d.remove::<(Option<Tap>, f64)>(tap_id),
            });
        }
        if let Some((_, at)) = step.keep {
            stage.repaint_after(&ctx, std::time::Duration::from_secs_f64((at + double_tap - now).max(0.0) + 0.01));
        }
        if step.shape {
            change_shape(&ctx, prefs, out);
        }
        if step.show {
            chrome.show_toggled(&ctx, state);
        }
        if step.unshow {
            chrome.clear_pending_play();
        }
        delayed = step.delayed;
        step.fire
    } else {
        single
    };
    match fire {
        // Shown since the tap: the player hears it now, and the press
        // counts from here.
        Some(Tap::Pause) if delayed => {
            out.push(Command::TogglePlay);
            let now = ctx.input(|i| i.time);
            if let Some((_, at)) = chrome.pending_play.as_mut() {
                *at = now;
            }
        }
        Some(Tap::Pause) => chrome.toggle_play(&ctx, state, out),
        None => {}
    }
    let info_scope = crate::prof::scope("np.info");
    if mega_k < 0.999 {
        let mut normal_ui = ui.new_child(UiBuilder::new().max_rect(info_rect).id_salt("np-normal-info"));
        normal_ui.multiply_opacity(1.0 - mega_k);
        if slot_open { normal_ui.disable(); }
        info(&mut normal_ui, info_rect, wide, normal.mode, state, pages, chrome, stage, out);
    }
    if mega_k > 0.001 {
        let mut mega_ui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("np-mega-body"));
        mega_ui.multiply_opacity(mega_k);
        if !slot_open { mega_ui.disable(); }
        if mega.wide {
            info(&mut mega_ui, mega.info, false, InfoMode::Compact, state, pages, chrome, stage, out);
        } else {
            thumbnail_info(&mut mega_ui, mega.cover, state, chrome, stage);
            info(&mut mega_ui, mega.info, false, InfoMode::Transport, state, pages, chrome, stage, out);
        }
        let slide = if theme.reduced_motion { 0.0 } else { 32.0 * (1.0 - mega_k) };
        let content = mega.content.translate(vec2(slide, 0.0));
        mega_ui.interact(content, mega_ui.id().with("np-content-bg"), Sense::click_and_drag());
        if stage.live {
            let block = Rect::from_min_max(pos2(content.left(), content.top() - mega.lyrics_lift), content.max);
            chrome.wheel_block(block);
        }
        for (slot, alpha) in [NpSlot::Lyrics, NpSlot::Queue, NpSlot::Info].into_iter().zip(content_alpha) {
            if alpha <= 0.001 { continue; }
            // The info lays itself out in columns over the whole width.
            let width = if matches!(slot, NpSlot::Lyrics | NpSlot::Info) { content.width() } else { content.width().min(720.0) };
            // The lyrics take the air above the content too, up to just
            // under the header (or the small cover's row).
            let lift = if slot == NpSlot::Lyrics { mega.lyrics_lift } else { 0.0 };
            let area = Rect::from_min_max(pos2(content.left(), content.top() - lift), pos2(content.left() + width, content.bottom()));
            let mut cui = mega_ui.new_child(UiBuilder::new().max_rect(area).id_salt(("np-content", slot as u8)));
            cui.set_clip_rect(area.intersect(ui.clip_rect()));
            cui.multiply_opacity(alpha);
            if chrome.np_slot != slot { cui.disable(); }
            match slot {
                NpSlot::Lyrics => {
                    let _p = crate::prof::scope("np.lyrics");
                    if super::lyrics::show_on(&mut cui, state, levels_bass, true, stage, out) && stage.live {
                        pages.open_setting_group(super::lyrics_ui::SETTINGS);
                        closed = true;
                    }
                }
                NpSlot::Queue => pane::queue(&mut cui, state, chrome, out),
                NpSlot::Info => {
                    if pane::info_sheet(&mut cui, state, out) && stage.live {
                        chrome.np_slot = NpSlot::None;
                    }
                }
                NpSlot::None => unreachable!(),
            }
        }
    }
    drop(info_scope);
    if state.prefs.np_volume_pop && !state.prefs.np_volume {
        volume_pop(ui, rect, state, chrome, stage, out);
    }

    closed && stage.live
}

/// What a click on Now Playing's empty space does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outside {
    /// The track's info is put away; the player stays.
    CloseInfo,
    ClosePlayer,
    Nothing,
}

/// A click beside the track's info (a look-up opened from the ⋮ menu) puts
/// it away, in the window and in mini mode alike; otherwise it closes the
/// player, which mini mode (`embedded`) has nothing under to close to.
fn outside_click(slot: NpSlot, embedded: bool) -> Outside {
    match (slot, embedded) {
        (NpSlot::Info, _) => Outside::CloseInfo,
        (_, false) => Outside::ClosePlayer,
        (_, true) => Outside::Nothing,
    }
}

/// Where snackbars go while Now Playing is open: `(area, bottom inset)`,
/// written each frame and read by the shell the next ([`snack_spot`]).
pub const SNACK_SPOT: &str = "np-snack-spot";

/// Picks the snackbars' place so they cover neither the transport nor the
/// cover: under the controls column (the cover beside it) or below
/// everything (the cover above), and where there is no room for that over
/// the cover's lower edge, on top of the picture, never of a control; with
/// a slot open, at the bottom.
fn snack_spot(ctx: &egui::Context, rect: Rect, wide: bool, slot_open: bool, cover: Rect, info: Rect) {
    // A two-line snackbar and its margins.
    const ROOM: f32 = 72.0 + 24.0 + 8.0;
    const INSET: f32 = 24.0;
    let room = rect.bottom() - info.bottom() >= ROOM;
    let over_cover = (rect.bottom() - cover.bottom() + 12.0).max(INSET);
    let spot = match (slot_open, wide, room) {
        (true, ..) => (rect, INSET),
        (false, true, true) => (Rect::from_x_y_ranges(info.x_range(), rect.y_range()), INSET),
        (false, true, false) => (Rect::from_x_y_ranges(cover.x_range(), rect.y_range()), over_cover),
        (false, false, true) => (rect, INSET),
        (false, false, false) => (rect, over_cover),
    };
    ctx.data_mut(|d| d.insert_temp(egui::Id::new(SNACK_SPOT), spot));
}

/// «Громкость — при изменении»: a floating pill at the bottom centre that
/// shows the volume while it changes (wheel, keys, media keys, the menu)
/// and slips away `Prefs::np_volume_pop_hold` after the last change; it
/// stays while the pointer is on it, so it can be dragged too.
fn volume_pop(ui: &mut Ui, area: Rect, state: &ViewState, chrome: &mut Chrome, stage: &Stage, out: &mut Vec<Command>) {
    let hold = f64::from(state.prefs.np_volume_pop_hold.clamp(0.3, 5.0));
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let p = &state.player;
    let volume = if p.muted { 0.0 } else { chrome.volume_now(&ctx, state) };
    let now = ctx.input(|i| i.time);
    let id = stage.id("np-vol-pop");
    // (last volume, muted, when it last changed, pointer on the pill).
    let (last, muted, at, held) = ctx
        .data(|d| d.get_temp::<(f32, bool, f64, bool)>(id))
        .unwrap_or((volume, p.muted, f64::NEG_INFINITY, false));
    let at = if (last - volume).abs() > 1e-4 || muted != p.muted { now } else { at };
    let shown = held || now - at < hold;
    let k = anim::fraction(&ctx, id.with("k"), if shown { 1.0 } else { 0.0 }, theme.motion.fast_spatial);
    if shown && !held {
        stage.repaint_after(&ctx, std::time::Duration::from_secs_f64((at + hold - now).max(0.0) + 0.02));
    }
    let mut hovered = false;
    if k > 0.001 {
        let size = vec2(area.width().min(360.0) - 32.0, 64.0);
        let rise = if theme.reduced_motion { 0.0 } else { 28.0 * (1.0 - k) };
        let pill = Rect::from_center_size(
            pos2(area.center().x, area.bottom() - 24.0 - size.y * 0.5 + rise),
            size * (0.92 + 0.08 * k),
        );
        let radii = Radii::all(pill.height() * 0.5);
        let mut pui = ui.new_child(UiBuilder::new().max_rect(pill).id_salt("np-vol-pop-ui"));
        pui.multiply_opacity(k.clamp(0.0, 1.0));
        // Clicks and drags on the pill must not close the player under it.
        let on_glass = crate::glass::on(&ctx);
        let liquid = crate::glass::liquid(&ctx);
        let back = pui.interact(pill, id.with("bg"), Sense::click_and_drag());
        if on_glass {
            // A floating glass capsule over the ambient, not a flat Material
            // container.
            np_glass(&theme, pill).paint(pui.painter());
        } else {
            let rim = if theme.dark {
                s.on_surface.gamma_multiply(0.10)
            } else {
                s.outline_variant.gamma_multiply(0.35)
            };
            paint::shadow(pui.painter(), pill, radii, crate::tokens::Elevation::Level3);
            paint::container(pui.painter(), pill, radii, s.surface_container_high, Stroke::new(1.0, rim));
        }
        let inner = pill.shrink2(vec2(12.0, 8.0));
        let mut row = pui.new_child(
            UiBuilder::new()
                .max_rect(inner)
                .layout(egui::Layout::left_to_right(egui::Align::Center))
                .id_salt("np-vol-pop-row"),
        );
        let mut dragging_vol = false;
        let mut draw_row = |row: &mut Ui| {
            let mut mute = IconButton::new(super::output::volume_icon(state, volume, p.muted))
                .tooltip(nikgob_core::i18n::player().sound_tip)
                .id_salt("np-vol-pop-mute");
            if on_glass {
                mute = mute.colors(Colors {
                    container: Color32::TRANSPARENT,
                    content: crate::glass::label(&theme),
                    border: Color32::TRANSPARENT,
                });
            }
            if row.add(mute).clicked() {
                out.push(Command::ToggleMute);
            }
            let max_vol = state.prefs.volume_boost.max_volume();
            let label_w = 48.0;
            let w = (row.available_width() - label_w - 8.0).max(64.0);
            dragging_vol = if liquid {
                let (line, _) = row.allocate_exact_size(vec2(w, 28.0), Sense::hover());
                let sid = row.make_persistent_id("np-vol-pop-line");
                let label = crate::glass::label(&theme);
                let fill = if volume > 1.005 { s.tertiary } else { label };
                let track = label.gamma_multiply(if theme.dark { 0.22 } else { 0.16 });
                let vo = super::liquid::thin_slider(row, line, sid, (volume / max_vol).clamp(0.0, 1.0), fill, track);
                if let Some(f) = vo.held.or(vo.committed) {
                    chrome.push_volume(state, f * max_vol, out);
                }
                vo.held.is_some()
            } else {
                let mut sl = Slider::new("np-vol-pop-slider", (volume / max_vol).clamp(0.0, 1.0)).track(12.0).width(w);
                if volume > 1.005 {
                    let inactive = if on_glass {
                        crate::glass::surface::slider(&theme, true)
                            .map_or(s.surface_container_highest, |t| t.inactive)
                    } else {
                        s.surface_container_highest
                    };
                    sl = sl.colors(s.tertiary, inactive);
                }
                let vo = sl.show(row);
                if let Some(f) = vo.dragging.or(vo.committed) {
                    chrome.push_volume(state, f * max_vol, out);
                }
                vo.dragging.is_some()
            };
            let pct_color = if volume > 1.005 {
                s.tertiary
            } else if on_glass {
                crate::glass::label(&theme)
            } else {
                s.on_surface
            };
            common::label(row, &format!("{:.0}%", volume * 100.0), TypeRole::LabelLarge, pct_color);
        };
        if on_glass {
            crate::glass::with_glass_scope(&ctx, || draw_row(&mut row));
        } else {
            draw_row(&mut row);
        }
        hovered = stage.live && (back.contains_pointer() || dragging_vol);
        if stage.live {
            chrome.volume_zone(pill, WheelZone::Np);
        }
        stage.part(&ctx, Part::Volume, pill);
    }
    ctx.data_mut(|d| d.insert_temp(id, (volume, p.muted, if hovered { now } else { at }, hovered)));
}

/// Retain the last content on close; only switching open slots crossfades it.
fn slot_opacities(ctx: &egui::Context, slot: NpSlot, stage: &Stage) -> [f32; 4] {
    let theme = Theme::get(ctx);
    let spring = anim::effective(ctx, theme.motion.fast_effects);
    let now = anim::now(ctx);
    let (alpha, settled) = ctx.data_mut(|d| {
        let target = match slot {
            NpSlot::None | NpSlot::Lyrics => [1.0, 0.0, 0.0, 0.0],
            NpSlot::Queue => [0.0, 1.0, 0.0, 0.0],
            NpSlot::Info => [0.0, 0.0, 1.0, 0.0],
        };
        let (last, a) = d.get_temp_mut_or_insert_with(stage.id("np-content-fade"), || (slot, Animated::new(target, spring)));
        if slot != NpSlot::None {
            if *last == NpSlot::None { a.snap(target); }
            if a.spring() != spring {
                a.animate_to(target, spring, now);
            } else {
                a.set_target(target, now);
            }
        }
        *last = slot;
        a.value_and_settled(now)
    });
    // A crossfade finishes even on a still stage.
    if !settled { ctx.request_repaint(); }
    alpha.map(|a| a.clamp(0.0, 1.0))
}

/// Height of the text and controls block (the [`InfoMode::Normal`] title
/// and subtitle; see [`info_height`]).
const INFO_H: f32 = TITLE_H + 4.0 + SUB_H + 24.0 + 64.0 + PROGRESS_GAP + CONTROLS_H + 16.0 + 48.0;
/// Air between the progress bar and the transport row.
const PROGRESS_GAP: f32 = 28.0;
/// The title's line: Display Small, Medium ([`InfoMode::Grand`]) and Large
/// ([`InfoMode::Hero`]).
const TITLE_H: f32 = 44.0;
const TITLE_H_GRAND: f32 = 52.0;
const TITLE_H_HERO: f32 = 64.0;
/// The «Artist · Album» line: Title Medium, Title Large beside a grand title.
const SUB_H: f32 = 24.0;
const SUB_H_GRAND: f32 = 28.0;
const CONTROLS_H: f32 = 96.0;
/// The cover side (at rest) from which the title grows to Display Medium
/// and to Display Large.
const GRAND_COVER: f32 = 620.0;
const HERO_COVER: f32 = 800.0;
/// The cover beside the text: its least and most side (at rest).
const COVER_MIN: f32 = 140.0;
const COVER_MAX: f32 = 860.0;
/// The text column beside the cover: its width when it mirrors a small
/// cover, and the least it ever gets.
const INFO_MIN_W: f32 = 360.0;
const INFO_FLOOR_W: f32 = 300.0;

/// The title's line height in `mode`.
fn title_height(mode: InfoMode) -> f32 {
    match mode {
        InfoMode::Compact | InfoMode::Transport => 32.0,
        InfoMode::Normal => TITLE_H,
        InfoMode::Grand => TITLE_H_GRAND,
        InfoMode::Hero => TITLE_H_HERO,
    }
}

/// The «Artist · Album» line's height in `mode`.
fn sub_height(mode: InfoMode) -> f32 {
    if matches!(mode, InfoMode::Grand | InfoMode::Hero) { SUB_H_GRAND } else { SUB_H }
}

/// Height of the text and controls block beside the cover in `mode`.
fn info_height(mode: InfoMode) -> f32 {
    INFO_H + (title_height(mode) - TITLE_H) + (sub_height(mode) - SUB_H)
}

/// What the ring around the cover takes room for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RingReach {
    None,
    /// «Круг» or «Контур».
    Dots,
    Bars,
}

/// All the cover may grow to on a beat: the pulse's swell times a shape's
/// optical boost, and the ring around it. The layout keeps room for all of
/// it, so even at the peak nothing crosses the window's centre line. It
/// follows the settings only (never whether it plays): a pause never
/// resizes the cover.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Reach {
    swell: f32,
    ring: RingReach,
}

impl Reach {
    fn of(prefs: &nikgob_view::Prefs) -> Self {
        let pulse = if prefs.cover_pulse { prefs.cover_pulse_strength.max(0.0) } else { 0.0 };
        let optical = if prefs.cover_shape == CoverShape::Original { 1.0 } else { OPTICAL_MAX };
        let ring = match (ring_on(prefs.ring, prefs.cover_shape), prefs.ring_style) {
            (false, _) => RingReach::None,
            (true, RingStyle::Bars) => RingReach::Bars,
            (true, _) => RingReach::Dots,
        };
        Self { swell: (1.0 + pulse) * optical, ring }
    }

    /// The room kept around a cover of side `c` (ring scale `sc`) for its
    /// ring: the bars' length, the dots' pad.
    fn room(self, c: f32, sc: f32) -> f32 {
        match self.ring {
            RingReach::None => 0.0,
            RingReach::Dots => RING_PAD * sc,
            RingReach::Bars => bars_room(c, sc),
        }
    }

    /// How far the ring reaches past the circle the outline fits in, for a
    /// cover of side `c` (ring scale `sc`): (at rest, at a beat's peak).
    fn ring_reach(self, c: f32, sc: f32) -> (f32, f32) {
        match self.ring {
            RingReach::None => (0.0, 0.0),
            RingReach::Dots => dots_reach(sc),
            RingReach::Bars => {
                let room = bars_room(c, sc);
                (bars_rest(sc).min(room), room)
            }
        }
    }

    /// Half the width the cover of side `c` and its ring take: (at rest,
    /// at a beat's peak).
    fn half_extent(self, c: f32) -> (f32, f32) {
        let (rest, peak) = self.ring_reach(c, ring_scale(c));
        (c * 0.5 + rest, c * self.swell * 0.5 + peak)
    }
}

/// Air between all the cover reaches at a beat's peak and the window's
/// centre line.
fn axis_air(width: f32) -> f32 {
    (width * 0.008).clamp(12.0, 20.0)
}

struct NormalLayout {
    wide: bool,
    /// How the text beside (or under) the cover is set.
    mode: InfoMode,
    /// The cover at rest (no swell).
    cover: Rect,
    /// Room kept around `cover` for the ring.
    ring_room: f32,
    /// The ring's scale around `cover` ([`ring_scale`]).
    ring_scale: f32,
    /// `cover` with its ring room (the snackbars' and the stage's box).
    cover_box: Rect,
    info_rect: Rect,
}

/// The cover size Now Playing will draw for a full window `rect` and `prefs`,
/// so the shell can pre-warm the matching high-resolution cover tier before
/// Now Playing opens.
pub(crate) fn expected_cover_size(rect: Rect, prefs: &nikgob_view::Prefs) -> egui::Vec2 {
    let class = size_class(rect.width());
    let inner = rect.shrink2(vec2(class.margin(), 16.0));
    let body = Rect::from_min_max(pos2(inner.left(), inner.top() + 48.0 + 16.0), inner.max);
    let normal = normal_layout(body, Reach::of(prefs));
    normal.cover.size()
}

/// Wide: the window's centre line is the gutter. The cover, its swell and
/// its ring at a beat's peak stay [`axis_air`] left of it; the text column
/// mirrors the cover and its resting ring on the right (as far from the
/// line, as wide), so the two halves balance and the outer margins match.
/// Narrow: the cover above the text.
fn normal_layout(main: Rect, reach: Reach) -> NormalLayout {
    let wide = main.width() >= 720.0 && main.height() >= 320.0;
    if wide {
        let mid = main.center().x;
        let half = main.width() * 0.5;
        let half_gap = (main.width() * 0.044).clamp(44.0, 96.0) * 0.5;
        let hpad = (main.width() * 0.04).clamp(24.0, 96.0);
        let air = axis_air(main.width());
        let k = reach.swell;
        // Across: the cover's whole reach at the peak between the edge's
        // margin and the air off the centre line. Up and down: the box of
        // the cover and its ring room as before, and the peak's reach clear
        // of the header. The bars' room goes with the cover, so a few rounds
        // settle it (each step moves it by under a third of the last one).
        let across = half - hpad - air;
        let v_box = (main.height() - 32.0).min(main.height() * 0.75);
        let cap = (main.height() * 0.36 + 380.0).min(COVER_MAX);
        let mut c = ((across - 2.0 * dots_reach(1.0).1) / k).clamp(COVER_MIN, cap);
        for _ in 0..12 {
            let sc = ring_scale(c);
            let (_, peak) = reach.ring_reach(c, sc);
            let room = reach.room(c, sc);
            c = ((across - 2.0 * peak) / k)
                .min(v_box - 2.0 * room)
                .min((main.height() - 16.0 - 2.0 * peak) / k)
                .min(cap)
                .max(COVER_MIN);
        }
        let sc = ring_scale(c);
        let ring_room = reach.room(c, sc);
        let (rest, peak) = reach.half_extent(c);
        let cx = mid - air - peak;

        let mode = if c >= HERO_COVER {
            InfoMode::Hero
        } else if c >= GRAND_COVER {
            InfoMode::Grand
        } else {
            InfoMode::Normal
        };
        let info_h = info_height(mode);
        // The text as far right of the line as the resting ring is left of
        // it, and as wide as the cover with that ring.
        let info_left = (mid + air + peak - rest)
            .min(main.right() - hpad - INFO_FLOOR_W)
            .max(mid + half_gap);
        let info_w = (2.0 * rest)
            .clamp(INFO_MIN_W, (main.width() * 0.40).max(INFO_MIN_W))
            .min(main.right() - hpad - info_left);
        let cy = main.center().y;
        let cover = Rect::from_center_size(pos2(cx, cy), vec2(c, c));
        NormalLayout {
            wide: true,
            mode,
            cover,
            ring_room,
            ring_scale: sc,
            cover_box: cover.expand(ring_room),
            // A touch below centre: the big title makes the block top-heavy.
            info_rect: Rect::from_min_size(pos2(info_left, cy - info_h * 0.5 + info_h * 0.06), vec2(info_w, info_h)),
        }
    } else {
        let col_w = main.width().min(560.0);
        let side = (main.height() - INFO_H - 24.0)
            .min(col_w)
            .clamp(120.0, 560.0);
        let block = side + 24.0 + INFO_H;
        let top = main.top() + ((main.height() - block) * 0.5).max(0.0);
        let cx = main.center().x;
        let cover_box = Rect::from_center_size(pos2(cx, top + side * 0.5), vec2(side, side));
        let dots = RING_PAD * (side / 600.0).clamp(1.0, 1.45);
        let ring_room = if reach.ring == RingReach::Bars { (side * 0.13).clamp(dots, 116.0) } else { dots };
        let cover = cover_box.shrink(ring_room);
        NormalLayout {
            wide: false,
            mode: InfoMode::Normal,
            cover,
            ring_room,
            ring_scale: ring_scale(cover.width()),
            cover_box,
            info_rect: Rect::from_min_size(pos2(cx - col_w * 0.5, top + side + 24.0), vec2(col_w, INFO_H)),
        }
    }
}

const COMPACT_INFO_H: f32 = 32.0 + 4.0 + 24.0 + 16.0 + 64.0 + 16.0 + 56.0;
const TRANSPORT_H: f32 = 64.0 + 16.0 + 56.0;
/// How far the lyrics beside the cover end above the cover column's bottom
/// air: the control on their bottom edge (32 px) is then centred on the
/// transport row (56 px) where the column fills the height.
const LYRICS_CONTROL_LIFT: f32 = 12.0;
/// Air between the header (or the small cover's row) and the lyrics' top.
const LYRICS_TOP_GAP: f32 = 8.0;

struct MegaLayout {
    wide: bool,
    cover: Rect,
    info: Rect,
    content: Rect,
    ring_pad: f32,
    /// How far above `content` the lyrics start: they span from just under
    /// the header (beside the cover) or the small cover's row (narrow) down
    /// to the control's row, their soft bands inside that span.
    lyrics_lift: f32,
}

/// Wide: the cover column and the content form one group centred in the
/// window, so a big screen has no empty half on the right. With `normal`
/// (the layout without the content) the column stands under its cover and
/// the content starts where its text did, so opening the lyrics only
/// shrinks and lifts the cover, and the text column keeps its edge.
fn mega_layout(body: Rect, normal: Option<&NormalLayout>) -> MegaLayout {
    if body.width() >= 900.0 {
        // Apple Music style: the window splits in halves. The cover column
        // sits in the middle of the left half; the lyrics / queue start just
        // right of the centre line. Room at the window edges throughout.
        let pad = (body.width() * 0.05).clamp(24.0, 96.0);
        let mid = body.center().x;
        let half = mid - body.left() - pad;
        let col_max = 500.0 + ((body.width() - 1400.0).max(0.0) * 0.22).min(200.0);
        let col = (half - 24.0).clamp(300.0, col_max).min(half);
        let mut left = body.left() + pad + (half - col) * 0.5;
        let gap = (body.width() * 0.03).clamp(24.0, 64.0);
        let mut content_left = mid + gap * 0.5;
        if let Some(n) = normal.filter(|n| n.wide) {
            // Near the middle of the left half still (no more than the
            // edge's margin out), clear of the centre line.
            let under = (n.cover.center().x - col * 0.5).clamp(left - pad, left + pad * 0.25);
            if under + col < mid - gap * 0.5 {
                left = under.max(body.left() + pad * 0.5);
            }
            let aligned = n.info_rect.left().max(content_left);
            if body.right() - pad - aligned >= 480.0 {
                content_left = aligned;
            }
        }
        let lyrics_w = (body.right() - pad - content_left).min(860.0);
        // Air above and below, so the transport row never hugs the
        // window's bottom edge.
        let vpad = (body.height() * 0.06).clamp(24.0, 56.0);
        let ring_pad = RING_PAD * (col / 500.0).clamp(1.0, 1.35);
        let cover_max = 440.0 + ((body.height() - 800.0).max(0.0) * 0.50).min(200.0);
        let cover = (col - 2.0 * ring_pad)
            .min(body.height() - 2.0 * vpad - 2.0 * ring_pad - 16.0 - COMPACT_INFO_H)
            .clamp(120.0, cover_max);
        let height = cover + 2.0 * ring_pad + 16.0 + COMPACT_INFO_H;
        let top = body.center().y - height * 0.5;
        let info = Rect::from_min_size(pos2(left, top + cover + 2.0 * ring_pad + 16.0), vec2(col, COMPACT_INFO_H));
        MegaLayout {
            wide: true,
            cover: Rect::from_center_size(pos2(left + col * 0.5, top + ring_pad + cover * 0.5), vec2(cover, cover)),
            info,
            // The lyrics reach down to the cover column's bottom air, the
            // control on their bottom edge (they scroll on behind it):
            // level with the transport row where the column fills the
            // height, at that same bottom margin where it is centred
            // higher in a tall window.
            content: Rect::from_min_max(
                pos2(content_left, body.top()),
                pos2(content_left + lyrics_w, body.bottom() - vpad - LYRICS_CONTROL_LIFT),
            ),
            ring_pad,
            // `content` starts 16 px under the header.
            lyrics_lift: 16.0 - LYRICS_TOP_GAP,
        }
    } else {
        MegaLayout {
            wide: false,
            cover: Rect::from_min_size(body.min, vec2(56.0, 56.0)),
            info: Rect::from_min_size(pos2(body.left(), body.bottom() - TRANSPORT_H), vec2(body.width(), TRANSPORT_H)),
            content: Rect::from_min_max(pos2(body.left(), body.top() + 72.0), pos2(body.right(), body.bottom() - TRANSPORT_H - 16.0)),
            ring_pad: RING_PAD,
            // `content` starts 16 px under the small cover's row.
            lyrics_lift: 16.0 - LYRICS_TOP_GAP,
        }
    }
}

fn lerp_rect(from: Rect, to: Rect, k: f32) -> Rect {
    Rect::from_min_max(from.min.lerp(to.min, k), from.max.lerp(to.max, k))
}

fn thumbnail_info(ui: &mut Ui, cover: Rect, state: &ViewState, chrome: &mut Chrome, stage: &Stage) {
    let Some(t) = &state.player.current else { return };
    let s = Theme::get(ui.ctx()).scheme;
    let rect = Rect::from_min_max(pos2(cover.right() + 16.0, cover.top()), pos2(ui.max_rect().right(), cover.bottom()));
    let enter = common::enter_k(ui.ctx(), stage.id("np-mega-text"), t.id);
    let mut tui = ui.new_child(UiBuilder::new().max_rect(rect.translate(vec2(0.0, 8.0 * (1.0 - enter)))).id_salt("mega-title"));
    tui.multiply_opacity(enter.clamp(0.0, 1.0));
    let style = TypeRole::TitleLarge.emphasized();
    let avail_w = tui.available_width().max(1.0);
    let (_, r) = tui.allocate_space(vec2(avail_w, style.line_height));
    crate::components::marquee::paint_moving(&tui, r.min, stage.id("np-mega-title"), &t.title, style, s.on_surface, avail_w, stage.moving);
    let format = TypeRole::TitleMedium.style().text_format(s.on_surface_variant);
    if let Some(r) = super::artist_links::label(&mut tui, "mega-artists", &t.artist, &t.artists, format) {
        chrome.nav = Some(r);
    }
}

/// The natural widths of «Artist · Album»: all the artists, the first
/// one's name, « · » and the album (0 without one).
#[derive(Clone, Copy)]
struct LineWidths {
    artist: f32,
    first: f32,
    sep: f32,
    album: f32,
}

/// The least of the album worth showing after « · »: a few letters and «…».
const ALBUM_MIN: f32 = 48.0;

/// How `width` is shared by the artists and « · album»: both whole when
/// they fit; else the album truncates down to [`ALBUM_MIN`], then the
/// artists down to the first one's name, then the album goes.
fn split_line(width: f32, w: LineWidths) -> (f32, Option<f32>) {
    if w.album <= 0.0 {
        return (w.artist.min(width), None);
    }
    let album = w.sep + w.album;
    if w.artist + album <= width {
        return (w.artist, Some(album));
    }
    let least = w.sep + ALBUM_MIN.min(w.album);
    if w.artist + least <= width {
        return (w.artist, Some(width - w.artist));
    }
    let artist = (width - least).max(w.first.min(w.artist)).min(width);
    let rest = width - artist;
    (artist, (rest >= least).then_some(rest))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InfoMode {
    Normal,
    /// Beside a big cover: a Display Medium title.
    Grand,
    /// Beside a very big cover: a Display Large title.
    Hero,
    Compact,
    Transport,
}

/// Title, artist · album, progress, transport and the action row (like,
/// add to playlist, volume, dislike).
#[allow(clippy::too_many_arguments)]
fn info(
    ui: &mut Ui,
    rect: Rect,
    wide: bool,
    mode: InfoMode,
    state: &ViewState,
    pages: &mut PageState,
    chrome: &mut Chrome,
    stage: &Stage,
    out: &mut Vec<Command>,
) {
    let ctx = ui.ctx().clone();
    let glass_theme = Theme::get(&ctx);
    let s = glass_theme.scheme;
    let on_glass = glass_theme.glass.is_some();
    let liquid = glass_theme.glass.is_some_and(crate::glass::GlassLook::liquid);
    let sea = on_glass && !liquid;
    let sea_hero = sea.then(|| crate::glass::surface::hero_button(&glass_theme)).flatten();
    let p = &state.player;
    // Another device's music while its link is lost is not shown as
    // playing; while its state comes late, the loading indicator.
    let mut playing = p.status == Status::Playing && !super::output::lost(state);
    let raw_buffering = p.status == Status::Buffering || super::output::reconnecting(state);
    let buffering = if stage.live { chrome.buffering_spinner(&ctx, state) } else { raw_buffering };
    if !raw_buffering
        && let Some(target) = chrome.pending_play_for(state).filter(|_| stage.live)
    {
        playing = target;
    }
    let current = p.current.as_ref();
    let col = rect;
    let mut y = col.top();
    // Of the two layouts crossfading, the one mostly shown has the parts.
    let mostly_shown = ui.opacity() > 0.5;
    let part = |part: Part, r: Rect| {
        if mostly_shown {
            stage.part(&ctx, part, r);
        }
    };

    let compact = matches!(mode, InfoMode::Compact | InfoMode::Transport);
    let title_h = title_height(mode);
    let sub_h = sub_height(mode);
    // Title and links.
    if mode != InfoMode::Transport {
        let text_rect = Rect::from_min_size(pos2(col.left(), y), vec2(col.width(), title_h + 4.0 + sub_h));
        part(Part::Title, text_rect);
        // A new track's title and links rise into place.
        let enter = common::enter_k(&ctx, stage.id("np-text"), current.map(|t| t.id));
        let mut tui = ui.new_child(UiBuilder::new().max_rect(text_rect.translate(vec2(0.0, 12.0 * (1.0 - enter)))).id_salt("np-text"));
        tui.multiply_opacity(enter.clamp(0.0, 1.0));
        tui.spacing_mut().item_spacing.y = 4.0;
        let title_role = if compact {
            TypeRole::HeadlineSmall
        } else if mode == InfoMode::Hero {
            TypeRole::DisplayLarge
        } else if mode == InfoMode::Grand {
            TypeRole::DisplayMedium
        } else if wide {
            TypeRole::DisplaySmall
        } else {
            TypeRole::HeadlineLarge
        };
        match current {
            Some(t) => {
                let style = title_role.emphasized();
                let avail_w = tui.available_width().max(1.0);
                let (_, r) = tui.allocate_space(vec2(avail_w, style.line_height));
                crate::components::marquee::paint_moving(&tui, r.min, stage.id("np-title"), &t.title, style, s.on_surface, avail_w, stage.moving);
                // The artists, « · » and the album are laid out alike, so
                // they share one baseline.
                tui.with_layout(egui::Layout::left_to_right(egui::Align::Min), |ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    // «Artist · Album» in one line: the album gives way
                    // first, the artists keep at least the first one's name.
                    let sub_role = if sub_h > SUB_H { TypeRole::TitleLarge } else { TypeRole::TitleMedium };
                    let sub_style = sub_role.style();
                    let format = sub_style.text_format(s.on_surface_variant);
                    let width_of = |text: &str| {
                        crate::typography::layout_one_line(
                            ui.painter(),
                            text,
                            sub_style,
                            s.on_surface_variant,
                            None,
                        )
                        .size()
                        .x
                        .ceil()
                            + 1.0
                    };
                    let first = t.artists.0.first().map_or(t.artist.as_str(), |c| c.name.as_str());
                    let widths = LineWidths {
                        artist: width_of(&t.artist),
                        first: width_of(first),
                        sep: width_of(" · "),
                        album: t.album.as_deref().map_or(0.0, width_of),
                    };
                    // A track not played as recorded says so, quietly, at
                    // the end of the line (its room comes off the album).
                    let mark = speed_mark_of(state, t.id);
                    let mark = mark.as_deref();
                    let mark_w = mark.map_or(0.0, |m| speed_mark_width(ui, m) + SPEED_MARK_GAP);
                    let (artist_w, album_w) = split_line((ui.available_width() - mark_w).max(0.0), widths);
                    let h = ui.available_height();
                    // Each artist is a link of its own.
                    ui.allocate_ui(vec2(artist_w, h), |ui| {
                        if let Some(r) = super::artist_links::label(ui, "np-artists", &t.artist, &t.artists, format.clone()) {
                            chrome.nav = Some(r);
                        }
                    });
                    if let (Some(a), Some(w)) = (&t.album, album_w) {
                        crate::components::link_label(ui, "np-sep", " · ", &[], format.clone());
                        ui.allocate_ui(vec2(w - widths.sep, h), |ui| {
                            let full = 0..a.len();
                            let ranges = if t.release_id.is_some() { std::slice::from_ref(&full) } else { &[] };
                            let album = crate::components::link_label(ui, "np-album", a, ranges, format.clone());
                            if album.clicked.is_some() {
                                chrome.nav = t.release_id.map(nikgob_view::Route::Release);
                            }
                        });
                    }
                    if let Some(m) = mark {
                        ui.add_space(SPEED_MARK_GAP);
                        // The mark is the way to what it says.
                        if speed_mark(ui, m).clicked() {
                            sound::open(ui.ctx(), sound::Tab::Speed, None);
                        }
                    }
                });
            }
            None => {
                tui.label(title_role.style().rich(nikgob_core::i18n::player().nothing_playing, s.on_surface));
            }
        }
        y += title_h + 4.0 + sub_h + if compact { 16.0 } else { 24.0 };
    }

    // Progress.
    let dur = p.duration.unwrap_or_default();
    let speed = p.speed;
    let prog_rect = Rect::from_min_size(pos2(col.left(), y), vec2(col.width(), 64.0));
    part(Part::Progress, prog_rect);
    let mut pui = ui.new_child(UiBuilder::new().max_rect(prog_rect).id_salt("np-progress"));
    // Liquid Glass: a hairline that thickens under the pointer.
    let (committed, dragging) = if crate::glass::liquid(&ctx) {
        let (line, _) = pui.allocate_exact_size(vec2(col.width(), 28.0), egui::Sense::hover());
        let id = pui.make_persistent_id("np-line");
        let on = s.on_surface;
        let o = super::liquid::thin_slider(&mut pui, line, id, p.fraction_now(), on, on.gamma_multiply(if crate::Theme::get(&ctx).dark { 0.22 } else { 0.16 }));
        (o.committed, o.held)
    } else {
        let mut sl = Slider::new("np-slider", p.fraction_now())
            .width(col.width())
            .wavy(playing && state.prefs.progress_wave)
            .value_label(move |v| common::fmt_time(nikgob_view::heard_time(dur.mul_f32(v), speed)));
        if stage.live {
            sl = sl.wave_group("live-player-progress");
        }
        let so = sl.show(&mut pui);
        (so.committed, so.dragging)
    };
    if let Some(v) = committed {
        out.push(Command::Seek(dur.mul_f32(v)));
    }
    if let Some(after) = common::progress_frame_in(&ctx, p, col.width()) {
        stage.repaint_after(&ctx, after);
    }
    let shown = dragging.map_or_else(|| p.position_now(), |v| dur.mul_f32(v));
    pui.horizontal(|ui| {
        let shown = nikgob_view::heard_time(shown, speed);
        ui.label(TypeRole::LabelMedium.style().rich(common::fmt_time(shown), s.on_surface_variant));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let heard = nikgob_view::heard_time(dur, speed);
            ui.label(TypeRole::LabelMedium.style().rich(common::fmt_time(heard), s.on_surface_variant));
            // What really plays, in one quiet line: where a stream's sound
            // comes from (a Spotify track may play from YouTube Music) and
            // its format, or a file's own format.
            if let Some(line) = common::sound_line(state) {
                ui.add_space(8.0);
                ui.label(TypeRole::LabelMedium.style().rich(line, s.on_surface_variant))
                    .on_hover_text(nikgob_core::i18n::player().sound_line_hint);
            }
            // With the content open there is no row for the output button:
            // another device's pill stands here, by the quality (the
            // settings' stage has none: its springs are the real one's).
            if compact && stage.live {
                let look = super::output::Look {
                    circle: 0.0,
                    pill: 22.0,
                    content: s.on_surface_variant,
                    accent: sea_hero.map_or((s.primary, s.on_primary), |hc| (hc.container, hc.content)),
                    collapsed: false,
                };
                let wanted = state.target.is_some();
                if super::output::slot_width(ui, state, "np-compact-output", look, wanted) > 0.0 {
                    ui.add_space(8.0);
                }
                super::output::button(ui, state, "np-compact-output", look, wanted, chrome);
            }
        });
    });
    y += 64.0 + if compact { 16.0 } else { PROGRESS_GAP };

    // Controls: standard button group, hero play in the middle.
    // The largest sizes whose row fits the column (a narrow window steps
    // the side buttons down first, so play stays the biggest).
    // Shuffle and repeat only where Settings → Вид shows them.
    let buttons = state.prefs.player_buttons;
    let side = f32::from(2 + u8::from(buttons.shuffle) + u8::from(buttons.repeat));
    let row_w = |button: Size, hero: Size| {
        side * IconButton::new(Icon::Shuffle).size(button).natural_width()
            + IconButton::new(Icon::PlayArrow).size(hero).natural_width()
            + side * button.group_gap()
    };
    let tiers: &[(Size, Size)] = if compact || on_glass {
        &[(Size::S, Size::M), (Size::Xs, Size::S)]
    } else {
        &[(Size::M, Size::L), (Size::S, Size::L), (Size::S, Size::M)]
    };
    // The compact layouts keep like and dislike at the transport row's
    // ends (under the progress bar's ends): the group leaves them room.
    let ends = if compact { 2.0 * (IconButton::new(Icon::Favorite).natural_width() + 8.0) } else { 0.0 };
    let (button_size, hero_size) = tiers
        .iter()
        .copied()
        .find(|&(b, h)| row_w(b, h) + ends <= col.width())
        .unwrap_or(tiers[tiers.len() - 1]);
    let group_w = row_w(button_size, hero_size);
    let cy_off = if on_glass && !compact {
        (CONTROLS_H - hero_size.height()).max(0.0) * 0.5
    } else {
        0.0
    };
    let controls = snap(
        ui,
        Rect::from_min_size(
            pos2(col.left() + ((col.width() - group_w) * 0.5).max(0.0), y + cy_off),
            vec2(group_w.min(col.width()), hero_size.height()),
        ),
    );
    let mut cui = ui.new_child(
        UiBuilder::new()
            .max_rect(controls)
            .layout(egui::Layout::left_to_right(egui::Align::Center))
            .id_salt("np-controls"),
    );
    // Liquid Glass: plain white glyphs on the glass, what is on in the
    // accent over a soft fill of light; play no different but bigger.
    let plain = |selected: bool| {
        let label = crate::glass::label(&glass_theme);
        if selected {
            Colors { container: crate::glass::inner_fill(&glass_theme, 1.0), content: s.primary, border: Color32::TRANSPARENT }
        } else {
            Colors { container: Color32::TRANSPARENT, content: label, border: Color32::TRANSPARENT }
        }
    };
    let tonal_on = |icon: Icon, selected: bool| {
        let b = IconButton::new(icon).size(button_size).style(Style::Tonal);
        if liquid {
            b.colors(plain(selected))
        } else if sea {
            b.colors(
                crate::glass::surface::toggle_in_glass(&glass_theme, selected)
                    .unwrap_or_else(|| crate::glass::button_colors(&glass_theme, selected)),
            )
        } else {
            b
        }
    };
    let tonal = |icon: Icon| {
        let b = IconButton::new(icon).size(button_size).style(Style::Tonal);
        if liquid {
            b.colors(plain(false))
        } else if sea {
            b.colors(Colors {
                container: Color32::TRANSPARENT,
                content: crate::glass::label(&glass_theme),
                border: Color32::TRANSPARENT,
            })
        } else {
            b
        }
    };
    let repeat_icon = if p.repeat == Repeat::One { Icon::RepeatOne } else { Icon::Repeat };
    let mut hero = IconButton::new(Icon::PlayArrow)
        .selected_icon(Icon::Pause)
        .size(hero_size)
        .style(Style::Filled)
        .shape(BtnShape::Round)
        .selected(playing || raw_buffering)
        .filled_icon(true)
        .tooltip(nikgob_core::i18n::player().play_tip);
    if on_glass && buffering {
        hero = hero.glyph(|_, _, _| {});
    }
    let hero = if liquid {
        hero.colors(plain(false))
    } else if let Some(hc) = sea_hero {
        hero.colors(hc)
    } else {
        hero.colors(Colors {
            container: s.primary,
            content: s.on_primary,
            border: Color32::TRANSPARENT,
        })
    };
    let mut items = Vec::with_capacity(5);
    // «Моя волна» turns to another cluster in the shuffle's slot.
    let wave = super::wave_plays(state);
    if buttons.shuffle && wave {
        items.push(Item::from(tonal(Icon::Refresh).tooltip(nikgob_core::i18n::player().wave_direction)));
    } else if buttons.shuffle {
        items.push(Item::from(tonal_on(Icon::Shuffle, p.shuffle).selected(p.shuffle).tooltip(nikgob_core::i18n::common().shuffle)));
    }
    // Where «Назад» stands; play and «Далее» follow it.
    let prev = items.len();
    items.push(Item::from(tonal(Icon::SkipPrevious).tooltip(nikgob_core::i18n::player().prev_tooltip)));
    items.push(Item::from(hero));
    items.push(Item::from(tonal(Icon::SkipNext).tooltip(nikgob_core::i18n::player().next_tooltip)));
    if buttons.repeat {
        items.push(Item::from(
            tonal_on(repeat_icon, p.repeat != Repeat::Off)
                .selected(p.repeat != Repeat::Off)
                .tooltip(super::player_bar::repeat_tip(p.repeat)),
        ));
    }
    let under = on_glass.then(|| ui.painter().add(egui::Shape::Noop));
    let r = if on_glass {
        crate::glass::with_glass_scope(&ctx, || ButtonGroup::new("np-group", button_size).show(&mut cui, items))
    } else {
        ButtonGroup::new("np-group", button_size).show(&mut cui, items)
    };
    if let Some(at) = under {
        let group = r.iter().fold(Rect::NOTHING, |a, b| a.union(b.rect));
        if group.is_positive() {
            let capsule = group.expand2(vec2(10.0, 8.0));
            np_glass(&glass_theme, capsule).paint_at(ui.painter(), at);
        }
    }
    if buttons.shuffle && r[0].clicked() {
        out.push(if wave { Command::OtherVibe } else { Command::ToggleShuffle });
    }
    if r[prev].clicked() {
        if stage.live {
            chrome.clear_pending_play();
        }
        chrome::press_previous(&ctx, state, out);
    }
    if buffering {
        if liquid {
            common::buffering_overlay(ui, r[prev + 1].rect, Color32::TRANSPARENT, crate::glass::label(&glass_theme));
        } else if let Some(hc) = sea_hero {
            common::buffering_overlay(ui, r[prev + 1].rect, Color32::TRANSPARENT, hc.content);
        } else {
            common::buffering_overlay(ui, r[prev + 1].rect, s.primary, s.on_primary);
        }
    }
    if r[prev + 1].clicked() {
        if stage.live {
            chrome.toggle_play(&ctx, state, out);
        } else {
            out.push(Command::TogglePlay);
        }
    }
    if r[prev + 2].clicked() {
        if stage.live {
            chrome.clear_pending_play();
        }
        out.push(Command::Next);
    }
    if buttons.repeat && r[prev + 3].clicked() {
        out.push(Command::CycleRepeat);
    }
    if compact {
        // Like at the left end, dislike at the right, as in the full
        // layout's row under the transport; here level with the transport
        // (Now Playing with the lyrics, the queue or the details open).
        let Some(t) = current else { return };
        let ends = Rect::from_min_size(pos2(col.left(), controls.top()), vec2(col.width(), controls.height()));
        let mut lui = ui.new_child(
            UiBuilder::new().max_rect(ends).layout(egui::Layout::left_to_right(egui::Align::Center)).id_salt("np-compact-like"),
        );
        let like_tip = format!("{} (Ctrl+L)", super::pages::like_label(t.liked));
        let mut like = IconButton::new(Icon::Favorite).selected(t.liked).tooltip(like_tip).id_salt("np-like-compact");
        if liquid {
            like = like.colors(plain(t.liked));
        }
        if buttons.like && lui.add(like).clicked() {
            out.push(Command::Like(LikeTarget::Track(t.id), !t.liked));
        }
        if state.prefs.dislike_button {
            let disliked = state.dislikes.track(t.id);
            let mut dui = ui.new_child(
                UiBuilder::new().max_rect(ends).layout(egui::Layout::right_to_left(egui::Align::Center)).id_salt("np-compact-dislike"),
            );
            let mut down = IconButton::new(Icon::ThumbDown).selected(disliked).tooltip(nikgob_core::i18n::player().dislike_tip).id_salt("np-dislike-compact");
            if liquid {
                down = down.colors(plain(disliked));
            }
            if dui.add(down).clicked() {
                out.push(Command::Dislike { track: t.id, dislike: !disliked, sure: false, relike: false });
            }
        }
        return;
    }
    y += CONTROLS_H + 16.0;


    // Actions: like and add on the left; volume, the sound window and
    // dislike on the right, so like and dislike sit at opposite ends of
    // the row.
    let row = snap(ui, Rect::from_min_size(pos2(col.left(), y), vec2(col.width(), 48.0)));
    let mut aui = ui.new_child(
        UiBuilder::new()
            .max_rect(row)
            .layout(egui::Layout::left_to_right(egui::Align::Center))
            .id_salt("np-actions"),
    );
    if let Some(t) = current {
        let mut like = IconButton::new(Icon::Favorite)
            .selected(t.liked)
            .tooltip(format!("{} (Ctrl+L)", super::pages::like_label(t.liked)))
            .id_salt("np-like");
        if liquid {
            like = like.colors(plain(t.liked));
        }
        if buttons.like && aui.add(like).clicked() {
            out.push(Command::Like(LikeTarget::Track(t.id), !t.liked));
        }
        if buttons.add_to_playlist {
            let mut add_btn = IconButton::new(Icon::PlaylistAdd)
                .tooltip(nikgob_core::i18n::player().add_playlist_tip)
                .id_salt("np-add");
            if liquid {
                add_btn = add_btn.colors(plain(false));
            }
            let add = aui.add(add_btn);
            pages.playlist_menu(&add, vec![t.id]);
        }
    }
    // The sound of the track (its speed and the equalizer), by the volume.
    // Lit while either changes what is heard.
    let sound_changed =
        current.filter(|_| buttons.sound).map(|t| state.prefs.eq_on || state.speeds.of(t.id) != nikgob_view::SpeedVariant::Normal);
    let dislike = current.filter(|_| state.prefs.dislike_button).map(|t| (t.id, state.dislikes.track(t.id)));
    // «Где играть» left of the volume once there is another device; the
    // pill of another device's name while the window drives it.
    let output_look = super::output::Look {
        circle: 40.0,
        pill: 28.0,
        content: s.on_surface_variant,
        accent: sea_hero.map_or((s.primary, s.on_primary), |hc| (hc.container, hc.content)),
        collapsed: false,
    };
    let output_on = super::output::available(state);
    let volume_row = aui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        let volume = if p.muted { 0.0 } else { chrome.volume_now(&ctx, state) };
        let output_w = if stage.live { super::output::slot_width(ui, state, "np-output", output_look, output_on) } else { 0.0 };
        // The slider is optional; the wheel sets the volume either way.
        if state.prefs.np_volume {
            let max_vol = state.prefs.volume_boost.max_volume();
            let buttons = 48.0 * (1.0 + f32::from(u8::from(dislike.is_some())) + f32::from(u8::from(sound_changed.is_some())))
                + if output_w > 0.0 { output_w + 8.0 } else { 0.0 };
            let w = (ui.available_width() - buttons).clamp(96.0, 220.0);
            if liquid {
                let (line, _) = ui.allocate_exact_size(vec2(w, 28.0), Sense::hover());
                let sid = ui.make_persistent_id("np-vol-line");
                let on = s.on_surface;
                let fill = if volume > 1.005 { s.tertiary } else { on };
                let track = on.gamma_multiply(if glass_theme.dark { 0.22 } else { 0.16 });
                let vo = super::liquid::thin_slider(ui, line, sid, (volume / max_vol).clamp(0.0, 1.0), fill, track);
                if let Some(f) = vo.held.or(vo.committed) {
                    chrome.push_volume(state, f * max_vol, out);
                }
            } else {
                let mut sl = Slider::new("np-vol", (volume / max_vol).clamp(0.0, 1.0))
                    .track(8.0)
                    .width(w)
                    .value_label(move |f| format!("{:.0}%", f * max_vol * 100.0));
                if volume > 1.005 {
                    let inactive = if sea {
                        crate::glass::surface::slider(&glass_theme, false)
                            .map_or(s.surface_container_highest, |t| t.inactive)
                    } else {
                        s.surface_container_highest
                    };
                    sl = sl.colors(s.tertiary, inactive);
                }
                let vo = sl.show(ui);
                if let Some(f) = vo.dragging.or(vo.committed) {
                    chrome.push_volume(state, f * max_vol, out);
                }
            }
        }
        let mut mute_btn = IconButton::new(Icon::volume(volume, p.muted))
            .tooltip(nikgob_core::i18n::player().volume_wheel_tip)
            .id_salt("np-mute");
        if liquid {
            mute_btn = mute_btn.colors(plain(false));
        }
        if ui.add(mute_btn).clicked() {
            out.push(Command::ToggleMute);
        }
        if stage.live {
            super::output::button(ui, state, "np-output", output_look, output_on, chrome);
        }
        if let Some(changed) = sound_changed {
            let mut tune = IconButton::new(Icon::Tune).selected(changed).tooltip(nikgob_core::i18n::screens().sound_window).id_salt("np-sound");
            if liquid {
                tune = tune.colors(plain(changed));
            }
            let button = ui.add(tune);
            if button.clicked() {
                // The window grows out of its button.
                sound::open_from(ui.ctx(), sound::first_tab(state), None, button.rect);
            }
        }
        if let Some((track, disliked)) = dislike {
            let mut down = IconButton::new(Icon::ThumbDown).selected(disliked).tooltip(nikgob_core::i18n::player().dislike_tip).id_salt("np-dislike");
            if liquid {
                down = down.colors(plain(disliked));
            }
            if ui.add(down).clicked() {
                out.push(Command::Dislike { track, dislike: !disliked, sure: false, relike: false });
            }
        }
    });
    part(Part::Volume, volume_row.response.rect);
}

/// Between the artist line and the speed mark.
const SPEED_MARK_GAP: f32 = 8.0;
/// Height of the speed mark and of the line it sits on.
const SPEED_MARK_H: f32 = 18.0;
const SPEED_LINE_H: f32 = 24.0;

/// The mark of the playing track's version («×1.2», «замедленно»), when it
/// is not played as recorded.
fn speed_mark_of(state: &ViewState, track: nikgob_view::TrackId) -> Option<std::borrow::Cow<'static, str>> {
    // A live track of another player plays as recorded whatever was chosen.
    if state.player.speed == 1.0 {
        return None;
    }
    state.speeds.of(track).chip()
}

fn speed_mark_width(ui: &Ui, text: &str) -> f32 {
    let galley = ui.painter().layout_no_wrap(text.to_owned(), TypeRole::LabelSmall.font_id(), Color32::WHITE);
    (galley.size().x + 14.0).ceil()
}

/// A quiet outlined mark: no fill, the colour of the line it ends. A press
/// on it opens the track's speed, so it takes the states of a button.
fn speed_mark(ui: &mut Ui, text: &str) -> egui::Response {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let galley = ui.painter().layout_no_wrap(text.to_owned(), TypeRole::LabelSmall.font_id(), s.on_surface_variant);
    let size = vec2((galley.size().x + 14.0).ceil(), SPEED_LINE_H);
    let (line, response) = ui.allocate_exact_size(size, Sense::click());
    let rect = Rect::from_center_size(line.center(), vec2(size.x, SPEED_MARK_H));
    let layer = if response.is_pointer_button_down_on() {
        crate::tokens::state::PRESSED
    } else if response.hovered() {
        crate::tokens::state::HOVER
    } else {
        0.0
    };
    let layer = anim::fraction(ui.ctx(), response.id.with("layer"), layer, theme.motion.fast_effects);
    let p = ui.painter();
    paint::state_layer(p, rect, Radii::all(SPEED_MARK_H * 0.5), s.on_surface_variant, layer);
    p.rect_stroke(rect, SPEED_MARK_H * 0.5, Stroke::new(1.0, s.outline_variant), egui::StrokeKind::Inside);
    p.galley(rect.center() - galley.size() * 0.5, galley, s.on_surface_variant);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, nikgob_core::i18n::player::fmt_speed_mark(text)));
    crate::components::tooltip(response.on_hover_cursor(egui::CursorIcon::PointingHand), nikgob_core::i18n::player().speed_tip, Some("S"))
}

/// Background: soft colour clouds drifting over the window, breathing with

/// the bass in reactive mode (effects spring, no overshoot).
fn ambient(ui: &Ui, rect: Rect, state: &ViewState, levels_bass: f32, stage: &Stage) {
    let theme = Theme::get(ui.ctx());
    let mode = state.prefs.ambient;
    if mode == nikgob_view::Ambient::Off {
        return;
    }
    let playing = state.player.status == Status::Playing;
    let bass = if mode == nikgob_view::Ambient::Reactive && playing {
        levels_bass
    } else {
        0.0
    };
    let level = anim::fraction(ui.ctx(), stage.id("np-glow"), bass, theme.motion.fast_effects);
    // (The drift is shared with the real screen: one clock for both.)
    super::ambient::paint(ui.ctx(), ui.painter(), rect, level.clamp(0.0, 1.0), playing && stage.moving, state.prefs.ambient_strength);
}

#[cfg(test)]
mod tests;
