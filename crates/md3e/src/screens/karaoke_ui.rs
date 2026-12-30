//! Native Material Design 3 Expressive karaoke («Караоке») controls shared
//! across the lyrics control row (Now Playing Mega-Lyrics and right Pane)
//! and the Now Playing header.
//!
//! All playback state lives in [`nikgob_view::KaraokeView`]; this module emits
//! [`Command`]s directly and holds only ephemeral presentation state (spring
//! animations, popover anchor, last non-100% vocal level, and short slider
//! shadow to avoid round-trip jitter).

use std::f32::consts::{FRAC_PI_2, PI, TAU};

use egui::{
    Align, Align2, Color32, Context, Id, Key, LayerId, Layout, Modifiers, Order, Painter, Pos2,
    Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, UiBuilder, epaint::PathShape, pos2, vec2,
};
use nikgob_core::i18n::{KaraokeStrings, Locale, karaoke_in};
use nikgob_motion::Spring;
use nikgob_view::{
    Command, KaraokeNext, KaraokePhase, KaraokeScope, StemFallbackReason, StemModelUsed, ViewState,
};

use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, ConnectedGroup, IconButton, Menu, MenuItem, Radii, Size, Style, anim,
        paint,
        slider::{note_dismissible, press_dismisses},
        text_line,
        tooltip::tooltip,
    },
    tokens::{Elevation, shape, state},
};

/// Tick marks drawn directly on the vocal slider track:
/// pure instrumental (`0%`), backing vocals (`20%`), duet (`50%`), full vocals (`100%`).
pub const VOCAL_TICKS: [f32; 4] = [0.0, 0.2, 0.5, 1.0];

/// Height of the expanded karaoke pill in normal / wide contexts (Now Playing Mega-Lyrics).
pub(crate) const PILL_HEIGHT_WIDE: f32 = 40.0;

/// Height of the karaoke pill in compact / narrow contexts (right Pane, bar indicator chip).
pub(crate) const PILL_HEIGHT_COMPACT: f32 = 36.0;

/// Size of the opt-in compact mic button when karaoke is OFF (matches `lyrics_ui::HEIGHT`).
pub(crate) const OFF_BTN_SIZE: f32 = 32.0;

/// Container width threshold separating wide (`40 dp`) and compact (`36 dp`) karaoke pills.
pub(crate) const WIDE_THRESHOLD: f32 = 440.0;

/// Minimum width of a wide expanded karaoke pill before stacking onto its own row.
pub(crate) const PILL_MIN_WIDTH_WIDE: f32 = 324.0;

/// Preferred width of a wide expanded karaoke pill (`140 dp` slider track + generous breathing room).
const PILL_IDEAL_WIDTH_WIDE: f32 = 352.0;

/// Minimum width of a compact expanded karaoke pill (`92 dp` slider track).
pub(crate) const PILL_MIN_WIDTH_COMPACT: f32 = 286.0;

/// Preferred width of a compact expanded karaoke pill (`110 dp` slider track).
const PILL_IDEAL_WIDTH_COMPACT: f32 = 304.0;

/// Compact error / unavailable pill width cap.
const ERROR_PILL_WIDTH: f32 = 276.0;

/// Magnetic detent capture radius (`±5%`) when dragging into a vocal tick.
pub(crate) const SNAP_CAPTURE_RADIUS: f32 = 0.05;

/// Release hysteresis radius (`±6.8%`) so latched detents feel tactile before releasing.
pub(crate) const SNAP_RELEASE_RADIUS: f32 = 0.068;

/// Click-to-snap radius (`±5.5%`) when clicking near a tick mark.
pub(crate) const SNAP_CLICK_RADIUS: f32 = 0.055;

/// Horizontal inset for the slider handle travel so the thumb never pokes past `slider_rect`.
pub(crate) const SLIDER_HANDLE_INSET: f32 = 3.0;

const SETTINGS_REQUEST: &str = "md3e-karaoke-settings-request";
const POPOVER_STATE: &str = "md3e-karaoke-popover";
const LAST_NON_FULL_VOCAL: &str = "md3e-karaoke-last-non-full-vocal";
const VOCAL_DRAG_EPS: f32 = 0.005;
const SHADOW_HOLD_S: f64 = 0.35;

// ---- Material Symbols Rounded vector glyphs ---------------------------------

/// Draws a crisp Material Symbols Rounded microphone glyph centred in `rect`.
pub fn paint_mic_glyph(painter: &Painter, rect: Rect, color: Color32, filled: bool) {
    let scale = rect.width().min(rect.height()) / 24.0;
    if scale <= 0.0 {
        return;
    }
    let origin = pos2(
        rect.center().x - scale * 12.0,
        rect.center().y - scale * 12.0,
    );
    let p = |x: f32, y: f32| origin + vec2(x * scale, y * scale);
    let weight = (1.85 * scale).max(1.0);
    let stroke = Stroke::new(weight, color);

    // Capsule head.
    let head = Rect::from_min_max(p(9.0, 3.6), p(15.0, 13.6));
    let head_r = 3.0 * scale;
    if filled {
        painter.rect_filled(head, head_r, color);
    } else {
        painter.rect_stroke(head, head_r, stroke, StrokeKind::Inside);
    }

    // Semicircular cradle with short vertical tips.
    let mut cradle = Vec::with_capacity(13);
    cradle.push(p(6.4, 10.2));
    for i in 0..=10 {
        let a = PI * (1.0 - i as f32 / 10.0);
        cradle.push(p(12.0 + 5.6 * a.cos(), 10.8 + 5.6 * a.sin()));
    }
    cradle.push(p(17.6, 10.2));
    painter.add(Shape::line(cradle, stroke));

    // Stem and rounded foot.
    painter.line_segment([p(12.0, 16.4), p(12.0, 20.1)], stroke);
    painter.line_segment([p(8.4, 20.1), p(15.6, 20.1)], stroke);
}

/// Draws a Material Symbols Rounded slashed/muted microphone glyph (`mic_off`)
/// centred in `rect`, with a subtle background cutout behind the diagonal slash.
pub fn paint_mic_off_glyph(painter: &Painter, rect: Rect, color: Color32, cut_bg: Color32) {
    let scale = rect.width().min(rect.height()) / 24.0;
    if scale <= 0.0 {
        return;
    }
    paint_mic_glyph(painter, rect, color.gamma_multiply(0.76), false);
    let origin = pos2(
        rect.center().x - scale * 12.0,
        rect.center().y - scale * 12.0,
    );
    let p = |x: f32, y: f32| origin + vec2(x * scale, y * scale);
    let cut_w = (3.6 * scale).max(2.2);
    let slash_w = (1.95 * scale).max(1.1);
    painter.line_segment([p(4.0, 4.0), p(20.0, 20.0)], Stroke::new(cut_w, cut_bg));
    painter.line_segment([p(4.2, 4.2), p(19.8, 19.8)], Stroke::new(slash_w, color));
}

/// Outlined microphone glyph matching [`crate::components::Glyph`].
pub fn mic_glyph_outlined(painter: &Painter, rect: Rect, color: Color32) {
    paint_mic_glyph(painter, rect, color, false);
}

/// Filled microphone glyph matching [`crate::components::Glyph`].
pub fn mic_glyph_filled(painter: &Painter, rect: Rect, color: Color32) {
    paint_mic_glyph(painter, rect, color, true);
}

/// Draws a crisp Material Symbols Rounded bookmark glyph centred in `rect`
/// (used for «Сохранить караоке» / pinned stems).
pub fn paint_bookmark_glyph(painter: &Painter, rect: Rect, color: Color32, filled: bool) {
    let scale = rect.width().min(rect.height()) / 24.0;
    if scale <= 0.0 {
        return;
    }
    let origin = pos2(
        rect.center().x - scale * 12.0,
        rect.center().y - scale * 12.0,
    );
    let p = |x: f32, y: f32| origin + vec2(x * scale, y * scale);
    if filled {
        // Rounded top header + two strictly convex trapezoids so the bottom V-notch stays crisp.
        let top = Rect::from_min_max(p(6.0, 3.8), p(18.0, 8.2));
        painter.rect_filled(top, 2.0 * scale, color);
        painter.add(Shape::convex_polygon(
            vec![p(6.0, 6.2), p(12.0, 6.2), p(12.0, 16.4), p(6.0, 20.0)],
            color,
            Stroke::NONE,
        ));
        painter.add(Shape::convex_polygon(
            vec![p(12.0, 6.2), p(18.0, 6.2), p(18.0, 20.0), p(12.0, 16.4)],
            color,
            Stroke::NONE,
        ));
    } else {
        let stroke = Stroke::new((1.85 * scale).max(1.0), color);
        let pts = vec![
            p(6.4, 5.8),
            p(7.8, 4.4),
            p(16.2, 4.4),
            p(17.6, 5.8),
            p(17.6, 19.6),
            p(12.0, 16.4),
            p(6.4, 19.6),
        ];
        painter.add(Shape::Path(PathShape::closed_line(pts, stroke)));
    }
}

/// Outlined bookmark glyph matching [`crate::components::Glyph`].
pub fn bookmark_glyph_outlined(painter: &Painter, rect: Rect, color: Color32) {
    paint_bookmark_glyph(painter, rect, color, false);
}

/// Filled bookmark glyph matching [`crate::components::Glyph`].
pub fn bookmark_glyph_filled(painter: &Painter, rect: Rect, color: Color32) {
    paint_bookmark_glyph(painter, rect, color, true);
}

/// Draws a crisp Material Symbols Rounded «Чисто вокал» (vocals-only / acapella)
/// glyph (`record_voice_over` silhouette: speaker bust + two vocal wave arcs).
pub fn paint_solo_vocal_glyph(painter: &Painter, rect: Rect, color: Color32, filled: bool) {
    let scale = rect.width().min(rect.height()) / 24.0;
    if scale <= 0.0 {
        return;
    }
    let origin = pos2(
        rect.center().x - scale * 12.0,
        rect.center().y - scale * 12.0,
    );
    let p = |x: f32, y: f32| origin + vec2(x * scale, y * scale);
    let weight = (1.75 * scale).max(1.0);
    let stroke = Stroke::new(weight, color);

    // Head.
    let head = p(8.8, 8.2);
    let head_r = 3.1 * scale;
    if filled {
        painter.circle_filled(head, head_r, color);
    } else {
        painter.circle_stroke(head, head_r, stroke);
    }

    // Shoulders dome.
    let mut dome: Vec<Pos2> = (0..=10)
        .map(|i| {
            let a = PI * (1.0 - i as f32 / 10.0);
            p(8.8 + 5.4 * a.cos(), 19.6 - 5.2 * a.sin())
        })
        .collect();
    if filled {
        painter.add(Shape::convex_polygon(dome, color, Stroke::NONE));
    } else {
        dome.push(p(3.4, 19.6));
        painter.add(Shape::line(dome, stroke));
    }

    // Two radiating vocal wave arcs on the right.
    for radius in [3.1_f32, 5.9_f32] {
        let wave: Vec<Pos2> = (0..=6)
            .map(|i| {
                let a = (-42.0 + 84.0 * i as f32 / 6.0).to_radians();
                p(14.0 + radius * a.cos(), 9.2 + radius * a.sin())
            })
            .collect();
        painter.add(Shape::line(wave, stroke));
    }
}

// ---- Settings navigation handoff --------------------------------------------

/// Requests the shell to navigate to Settings → Текст → Караоке.
pub(crate) fn request_settings(ctx: &Context) {
    ctx.data_mut(|d| d.insert_temp(Id::new(SETTINGS_REQUEST), true));
    ctx.request_repaint();
}

/// Consumes a pending [`request_settings`] signal.
pub(crate) fn take_settings_request(ctx: &Context) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(Id::new(SETTINGS_REQUEST)))
        .unwrap_or(false)
}

// ---- Value snapping, mic toggle & localization helpers ----------------------

/// Clamps `raw` to `0.0..=1.0` and applies tactile magnetic tick snapping
/// around [`VOCAL_TICKS`] (`0%`, `20%`, `50%`, `100%`):
/// - During drag (`dragging`), entering within `±0.05` ([`SNAP_CAPTURE_RADIUS`])
///   latches onto that tick, and breaking free requires pulling past `±0.068`
///   ([`SNAP_RELEASE_RADIUS`]) so detents feel distinct without blocking fine
///   positioning between ticks.
/// - On click (`!dragging`), snaps within `±0.055` ([`SNAP_CLICK_RADIUS`]).
///
/// Returns `(snapped_value, latched_tick)`.
pub fn snap_vocal_with_hysteresis(
    raw: f32,
    dragging: bool,
    latched_tick: Option<f32>,
) -> (f32, Option<f32>) {
    let value = if raw.is_finite() {
        raw.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if dragging {
        if let Some(tick) = latched_tick
            && (value - tick).abs() <= SNAP_RELEASE_RADIUS
        {
            return (tick, Some(tick));
        }
        for tick in VOCAL_TICKS {
            if (value - tick).abs() <= SNAP_CAPTURE_RADIUS {
                return (tick, Some(tick));
            }
        }
        (value, None)
    } else {
        for tick in VOCAL_TICKS {
            if (value - tick).abs() <= SNAP_CLICK_RADIUS {
                return (tick, Some(tick));
            }
        }
        (value, None)
    }
}

/// Stateless magnetic snap convenience wrapper (no prior latched tick).
#[cfg(test)]
pub(crate) fn snap_vocal_value(raw: f32, dragging: bool) -> f32 {
    snap_vocal_with_hysteresis(raw, dragging, None).0
}

/// Computes the command emitted when clicking the karaoke mic mute/unmute icon:
/// - If `solo_vocal` is active, returns to normal mix (`KaraokeSetSolo(false)`).
/// - If vocals are below `100%` (`< 0.99`), remembers the current level in egui
///   temp memory and restores full vocals (`1.0`).
/// - If vocals are at `100%` (`>= 0.99`), mutes/attenuates vocals back to the
///   remembered non-100% level (defaulting to `0.0`).
pub fn mic_click_command(ctx: &Context, vocal_level: f32, solo_vocal: bool) -> Command {
    if solo_vocal {
        return Command::KaraokeSetSolo(false);
    }
    let key = Id::new(LAST_NON_FULL_VOCAL);
    let cur = if vocal_level.is_finite() {
        vocal_level.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if cur < 0.99 {
        ctx.data_mut(|d| d.insert_temp(key, cur));
        Command::KaraokeSetVocal(1.0)
    } else {
        let target = ctx
            .data(|d| d.get_temp::<f32>(key))
            .filter(|v| v.is_finite() && *v < 0.99)
            .map_or(0.0, |v| v.clamp(0.0, 0.95));
        Command::KaraokeSetVocal(target)
    }
}

fn vocal_percent(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 100.0).round() as u8
}

fn active_locale(state: &ViewState) -> Locale {
    state.prefs.resolved_locale()
}

fn model_label(model: StemModelUsed, k: &KaraokeStrings) -> &'static str {
    match model {
        StemModelUsed::RoFormer => k.model_roformer,
        StemModelUsed::KimVocal2 => k.model_kim,
    }
}

fn fallback_label(reason: StemFallbackReason, k: &KaraokeStrings) -> &'static str {
    match reason {
        StemFallbackReason::LowVram => k.fallback_low_vram,
        StemFallbackReason::ModelNotDownloaded => k.fallback_model_missing,
        StemFallbackReason::CpuDevice => k.fallback_cpu,
        StemFallbackReason::RoFormerFailed => k.fallback_roformer_failed,
    }
}

fn phase_is_error(phase: &KaraokePhase) -> bool {
    matches!(
        phase,
        KaraokePhase::Error(_) | KaraokePhase::Unavailable | KaraokePhase::NeedsPeer
    )
}

fn turn_off_label(loc: Locale) -> &'static str {
    match loc {
        Locale::Ru => "Выключить караоке",
        Locale::En => "Turn off karaoke",
    }
}

fn turn_off_short(loc: Locale) -> &'static str {
    match loc {
        Locale::Ru => "Выключить",
        Locale::En => "Turn off",
    }
}

fn settings_label(loc: Locale) -> &'static str {
    match loc {
        Locale::Ru => "Настройки караоке…",
        Locale::En => "Karaoke settings…",
    }
}

fn streaming_cache_label(loc: Locale, progress: f32) -> String {
    let pct = vocal_percent(progress);
    match loc {
        Locale::Ru => format!("кэширование {pct}%"),
        Locale::En => format!("caching {pct}%"),
    }
}

pub fn phase_info_line(
    loc: Locale,
    phase: &KaraokePhase,
    streaming_progress: Option<f32>,
    k: &KaraokeStrings,
) -> String {
    match phase {
        KaraokePhase::Idle => k.status_ready.to_owned(),
        KaraokePhase::WaitingBuffer => k.status_waiting_buffer.to_owned(),
        KaraokePhase::DownloadingModel { progress } => {
            if *progress > 0.005 {
                KaraokeStrings::downloading_pct_in(loc, vocal_percent(*progress))
            } else {
                k.status_downloading.to_owned()
            }
        }
        KaraokePhase::Separating { progress, model } => {
            format!(
                "{} · {}",
                KaraokeStrings::separating_pct_in(loc, vocal_percent(*progress)),
                model_label(*model, k)
            )
        }
        KaraokePhase::Ready { model, fallback } => {
            let base = match fallback {
                Some(reason) => fallback_label(*reason, k),
                None => model_label(*model, k),
            };
            match streaming_progress {
                Some(p) => format!("{base} · {}", streaming_cache_label(loc, p)),
                None => base.to_owned(),
            }
        }
        KaraokePhase::Unavailable => k.status_unavailable.to_owned(),
        KaraokePhase::NeedsPeer => k.status_needs_peer.to_owned(),
        KaraokePhase::Error(message) => message.clone(),
    }
}

fn chip_tooltip(
    loc: Locale,
    phase: &KaraokePhase,
    streaming_progress: Option<f32>,
    k: &KaraokeStrings,
) -> String {
    match phase {
        KaraokePhase::WaitingBuffer => k.status_waiting_buffer.to_owned(),
        KaraokePhase::DownloadingModel { progress } => {
            if *progress > 0.005 {
                KaraokeStrings::downloading_pct_in(loc, vocal_percent(*progress))
            } else {
                k.status_downloading.to_owned()
            }
        }
        KaraokePhase::Separating { progress, .. } => {
            KaraokeStrings::separating_pct_in(loc, vocal_percent(*progress))
        }
        KaraokePhase::Ready { model, fallback } => {
            let mut text = format!("{} · {}", k.status_ready, model_label(*model, k));
            if let Some(p) = streaming_progress {
                text.push_str(" · ");
                text.push_str(&streaming_cache_label(loc, p));
            }
            if let Some(reason) = fallback {
                text.push_str(" — ");
                text.push_str(fallback_label(*reason, k));
            }
            text
        }
        KaraokePhase::Unavailable => k.status_unavailable.to_owned(),
        KaraokePhase::NeedsPeer => k.status_needs_peer.to_owned(),
        KaraokePhase::Error(msg) => msg.clone(),
        KaraokePhase::Idle => k.title.to_owned(),
    }
}

fn mic_mute_tooltip(
    loc: Locale,
    vocal_level: f32,
    solo_vocal: bool,
    phase: &KaraokePhase,
    streaming_progress: Option<f32>,
    k: &KaraokeStrings,
) -> String {
    let action = if solo_vocal || vocal_level >= 0.99 {
        k.mute_vocal
    } else {
        k.unmute_vocal
    };
    match (phase, streaming_progress) {
        (KaraokePhase::WaitingBuffer, _) => format!("{action} · {}", k.status_waiting_buffer),
        (KaraokePhase::DownloadingModel { progress }, _) => {
            let downloading = if *progress > 0.005 {
                KaraokeStrings::downloading_pct_in(loc, vocal_percent(*progress))
            } else {
                k.status_downloading.to_owned()
            };
            format!("{action} · {downloading}")
        }
        (KaraokePhase::Separating { progress, .. }, _) => {
            format!(
                "{action} · {}",
                KaraokeStrings::separating_pct_in(loc, vocal_percent(*progress))
            )
        }
        (KaraokePhase::Ready { .. }, Some(p)) => {
            format!("{action} · {}", streaming_cache_label(loc, p))
        }
        _ => action.to_owned(),
    }
}

fn next_prefetch_line(
    scope: KaraokeScope,
    next: KaraokeNext,
    k: &KaraokeStrings,
) -> Option<&'static str> {
    if scope != KaraokeScope::Session {
        return None;
    }
    match next {
        KaraokeNext::None => None,
        KaraokeNext::Preparing => Some(k.status_next_preparing),
        KaraokeNext::Ready => Some(k.status_next_ready),
    }
}

// ---- Circular progress rings around mic icon --------------------------------

fn paint_determinate_ring(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    progress: f32,
    stroke: f32,
    active: Color32,
    track: Color32,
) {
    let gap = 0.42;
    let arc = |from: f32, to: f32, col: Color32| {
        if to - from < 0.01 {
            return;
        }
        let steps = ((to - from) / TAU * 40.0).ceil().max(2.0) as usize;
        let pts: Vec<Pos2> = (0..=steps)
            .map(|i| {
                let a = from + (to - from) * i as f32 / steps as f32 - FRAC_PI_2;
                center + vec2(a.cos(), a.sin()) * radius
            })
            .collect();
        painter.add(Shape::line(pts, Stroke::new(stroke, col)));
    };
    let sweep = progress.clamp(0.04, 1.0) * TAU;
    arc(0.0, sweep, active);
    if sweep + 2.0 * gap < TAU {
        arc(sweep + gap, TAU - gap, track);
    }
}

fn paint_indeterminate_ring(
    painter: &Painter,
    center: Pos2,
    radius: f32,
    active: Color32,
    track: Color32,
    ctx: &Context,
) {
    let reduced = Theme::get(ctx).reduced_motion;
    painter.circle_stroke(center, radius, Stroke::new(2.0, track));
    let start = if reduced {
        -FRAC_PI_2
    } else {
        ctx.request_repaint();
        ((anim::now(ctx) as f32) * TAU * 0.75) % TAU
    };
    let sweep = PI * 1.15;
    let steps = 18usize;
    let pts: Vec<Pos2> = (0..=steps)
        .map(|i| {
            let a = start + sweep * i as f32 / steps as f32;
            center + vec2(a.cos(), a.sin()) * radius
        })
        .collect();
    painter.add(Shape::line(pts, Stroke::new(2.0, active)));
}

#[allow(clippy::too_many_arguments)]
pub fn paint_phase_ring(
    ctx: &Context,
    painter: &Painter,
    id: Id,
    center: Pos2,
    radius: f32,
    phase: &KaraokePhase,
    streaming_progress: Option<f32>,
    (active, track): (Color32, Color32),
) {
    match (phase, streaming_progress) {
        (KaraokePhase::DownloadingModel { progress }, _) => {
            if *progress > 0.005 {
                let shown = anim::f32(
                    ctx,
                    id.with("dl-prog"),
                    progress.clamp(0.0, 1.0),
                    Spring::new(1.0, 120.0),
                );
                paint_determinate_ring(painter, center, radius, shown, 2.0, active, track);
            } else {
                paint_indeterminate_ring(painter, center, radius, active, track, ctx);
            }
        }
        (KaraokePhase::Separating { progress, .. }, _) => {
            let shown = anim::f32(
                ctx,
                id.with("sep-prog"),
                progress.clamp(0.0, 1.0),
                Spring::new(1.0, 120.0),
            )
            .clamp(0.0, 1.0);
            paint_determinate_ring(painter, center, radius, shown, 2.0, active, track);
        }
        (KaraokePhase::WaitingBuffer, _) => {
            paint_indeterminate_ring(painter, center, radius, active, track, ctx);
        }
        (KaraokePhase::Ready { .. }, Some(p)) => {
            let shown = anim::f32(
                ctx,
                id.with("stream-prog"),
                p.clamp(0.0, 1.0),
                Spring::new(1.0, 100.0),
            )
            .clamp(0.0, 1.0);
            paint_determinate_ring(
                painter,
                center,
                radius,
                shown,
                1.75,
                active.gamma_multiply(0.68),
                track.gamma_multiply(0.75),
            );
        }
        _ => {}
    }
}

// ---- Custom MD3E Vocal Slider with magnetic tick detents --------------------

pub fn read_shadow_vocal(ctx: &Context, slider_id: Id, state_value: f32) -> f32 {
    let now = anim::now(ctx);
    match ctx.data(|d| d.get_temp::<(f32, f64)>(slider_id.with("shadow"))) {
        Some((v, at)) if now - at < SHADOW_HOLD_S && (v - state_value).abs() > 0.002 => v,
        _ => state_value.clamp(0.0, 1.0),
    }
}

pub fn prime_slider_shadow(ctx: &Context, slider_id: Id, value: f32) {
    let now = anim::now(ctx);
    ctx.data_mut(|d| d.insert_temp(slider_id.with("shadow"), (value.clamp(0.0, 1.0), now)));
}

fn remember_bubble_value(ctx: &Context, id: Id, value: f32) {
    if value.is_finite() {
        ctx.data_mut(|d| d.insert_temp(id.with("bubble-value"), value.clamp(0.0, 1.0)));
    }
}

fn bubble_value(ctx: &Context, id: Id, fallback: f32) -> f32 {
    ctx.data(|d| d.get_temp::<f32>(id.with("bubble-value")))
        .filter(|value| value.is_finite())
        .unwrap_or_else(|| fallback.clamp(0.0, 1.0))
}

fn vocal_bubble_rect(
    bounds: Rect,
    x: f32,
    slider_top: f32,
    size: egui::Vec2,
    presence: f32,
) -> Rect {
    let lift = 6.0 * presence.clamp(0.0, 1.0);
    let desired = pos2(x, slider_top - 12.0 - size.y * 0.5 - lift);
    let center = pos2(
        desired.x.clamp(
            bounds.left() + size.x * 0.5,
            (bounds.right() - size.x * 0.5).max(bounds.left() + size.x * 0.5),
        ),
        desired.y.clamp(
            bounds.top() + size.y * 0.5,
            (bounds.bottom() - size.y * 0.5).max(bounds.top() + size.y * 0.5),
        ),
    );
    Rect::from_center_size(center, size)
}

pub fn vocal_slider(
    ui: &mut Ui,
    id: Id,
    rect: Rect,
    state_value: f32,
    state_rev: u64,
    solo_vocal: bool,
    out: &mut Vec<Command>,
) -> f32 {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let touch = crate::is_touch_mode(&ctx);
    let sense = if touch { Sense::click() } else { Sense::click_and_drag() };
    let response = ui.interact(rect, id, sense);
    if !crate::suppress_hover(&ctx) && (response.hovered() || response.dragged()) {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }

    // Ignore any press that dismissed a popover/menu on the previous pass.
    let ignored_id = id.with("dismiss-ignored");
    let down = ctx.input(|i| i.pointer.any_down());
    let mut ignored = down
        && ctx
            .data(|d| d.get_temp::<bool>(ignored_id))
            .unwrap_or(false);
    if response.is_pointer_button_down_on() && press_dismisses(&ctx) {
        ignored = true;
    }
    if ignored {
        ctx.data_mut(|d| d.insert_temp(ignored_id, true));
    } else {
        ctx.data_mut(|d| d.remove::<bool>(ignored_id));
    }
    let was_ignored = ctx
        .data(|d| d.get_temp::<bool>(ignored_id.with("last")))
        .unwrap_or(false);
    ctx.data_mut(|d| d.insert_temp(ignored_id.with("last"), ignored));

    let track_left = rect.left() + SLIDER_HANDLE_INSET;
    let track_right = (rect.right() - SLIDER_HANDLE_INSET).max(track_left + 1.0);
    let track_w = track_right - track_left;
    let to_raw = |p: Pos2| ((p.x - track_left) / track_w).clamp(0.0, 1.0);

    let latched_id = id.with("latched-tick");
    let prev_latched = ctx
        .data(|d| d.get_temp::<Option<f32>>(latched_id))
        .flatten();
    let (live, commit) = if touch {
        crate::components::slider::scroll_slider_touch(ui, id, rect, vec2(12.0, 4.0))
    } else {
        let active = !ignored && (response.dragged() || response.is_pointer_button_down_on());
        if active {
            crate::set_control_drag(&ctx);
        }
        let released = !ignored && !was_ignored && (response.drag_stopped() || response.clicked());
        let pos = response.interact_pointer_pos();
        (pos.filter(|_| active), pos.filter(|_| released))
    };

    let mut dragging_val = None;
    let mut committed_val = None;
    if let Some(p) = live {
        let (snapped, next_latched) = snap_vocal_with_hysteresis(to_raw(p), true, prev_latched);
        ctx.data_mut(|d| d.insert_temp(latched_id, next_latched));
        dragging_val = Some(snapped);
    }
    if let Some(p) = commit {
        let (snapped, _) =
            snap_vocal_with_hysteresis(to_raw(p), response.drag_stopped() || (touch && prev_latched.is_some()), prev_latched);
        committed_val = Some(snapped);
    }
    if live.is_none() {
        ctx.data_mut(|d| d.remove::<Option<f32>>(latched_id));
    }

    // Brief shadow value avoids jitter while waiting for the runtime to echo the new level.
    let now = anim::now(&ctx);
    let shadow_id = id.with("shadow");
    let pushed_id = id.with("pushed");
    let emit_if_needed = |val: f32, force: bool, out: &mut Vec<Command>| {
        let val = val.clamp(0.0, 1.0);
        let prev = ctx.data(|d| d.get_temp::<(f32, u64)>(pushed_id));
        let same_rev_close =
            prev.is_some_and(|(v, r)| r == state_rev && (v - val).abs() < VOCAL_DRAG_EPS);
        let on_tick = VOCAL_TICKS.iter().any(|t| (*t - val).abs() < 1e-4);
        let changed_from_prev = prev.is_none_or(|(v, _)| {
            (v - val).abs() >= VOCAL_DRAG_EPS || (on_tick && (v - val).abs() > 1e-4)
        });
        if force || (!same_rev_close && changed_from_prev) {
            ctx.data_mut(|d| {
                d.insert_temp(pushed_id, (val, state_rev));
                d.insert_temp(shadow_id, (val, now));
            });
            out.push(Command::KaraokeSetVocal(val));
        }
    };

    if let Some(v) = committed_val {
        emit_if_needed(v, true, out);
    } else if let Some(v) = dragging_val {
        emit_if_needed(v, false, out);
    }

    if let Some(v) = dragging_val.or(committed_val) {
        remember_bubble_value(&ctx, id, v);
    }

    let logical = if let Some(v) = dragging_val.or(committed_val) {
        v
    } else {
        read_shadow_vocal(&ctx, id, state_value)
    };

    // Instant 1:1 tracking while directly dragging; smooth spring on clicks/snaps/mic mute jumps.
    let smooth_id = id.with("smooth-val");
    let paint_val = if dragging_val.is_some() {
        anim::snap_f32(&ctx, smooth_id, logical);
        logical
    } else {
        anim::f32(&ctx, smooth_id, logical, theme.motion.fast_spatial).clamp(0.0, 1.0)
    };

    let pressed = dragging_val.is_some();
    let hovered =
        !crate::suppress_hover(&ctx) && (response.hovered() || response.contains_pointer());
    if ui.is_rect_visible(rect) {
        paint_vocal_slider(
            ui,
            id,
            rect,
            paint_val,
            logical,
            solo_vocal,
            pressed,
            hovered,
            bubble_value(&ctx, id, logical),
        );
    }
    logical
}

#[allow(clippy::too_many_arguments)]
fn paint_vocal_slider(
    ui: &Ui,
    id: Id,
    rect: Rect,
    paint_val: f32,
    logical_val: f32,
    solo_vocal: bool,
    pressed: bool,
    hovered: bool,
    bubble_value: f32,
) {
    let ctx = ui.ctx();
    let theme = Theme::get(ctx);
    let s = theme.scheme;
    let dim_k = anim::fraction(
        ctx,
        id.with("solo-dim"),
        if solo_vocal { 0.42 } else { 1.0 },
        theme.motion.fast_effects,
    )
    .clamp(0.35, 1.0);

    let active_col = s.primary.gamma_multiply(dim_k);
    let inactive_col = s.on_secondary_container.gamma_multiply(0.18 * dim_k);
    let tick_active_col = s.on_primary.gamma_multiply(0.62 * dim_k);
    let tick_inactive_col = s.on_secondary_container.gamma_multiply(0.42 * dim_k);
    let is_snapped = VOCAL_TICKS
        .into_iter()
        .any(|t| (logical_val - t).abs() < 1e-3);

    let cy = rect.center().y;
    let active_track_h = anim::f32(
        ctx,
        id.with("active-track-h"),
        if pressed { 9.0 } else { 8.0 },
        theme.motion.fast_spatial,
    );
    let inactive_track_h = anim::f32(
        ctx,
        id.with("inactive-track-h"),
        if hovered || pressed { 7.0 } else { 6.0 },
        theme.motion.fast_spatial,
    );
    let handle_w = anim::f32(
        ctx,
        id.with("hw"),
        if pressed {
            2.5
        } else if is_snapped {
            4.5
        } else {
            4.0
        },
        theme.motion.fast_spatial,
    );
    let handle_h = anim::f32(
        ctx,
        id.with("hh"),
        if pressed {
            22.0
        } else if hovered {
            20.0
        } else {
            18.0
        },
        theme.motion.fast_spatial,
    );
    let track_left = rect.left() + SLIDER_HANDLE_INSET;
    let track_right = (rect.right() - SLIDER_HANDLE_INSET).max(track_left + 1.0);
    let track_w = track_right - track_left;
    let x = track_left + paint_val.clamp(0.0, 1.0) * track_w;
    let gap = 4.5;

    // Active track (left of handle).
    let left_end = (x - gap - handle_w * 0.5).max(rect.left());
    if left_end - rect.left() > 0.5 {
        let active_rect = Rect::from_min_max(
            pos2(rect.left(), cy - active_track_h * 0.5),
            pos2(left_end, cy + active_track_h * 0.5),
        );
        paint::container_smooth(
            ui.painter(),
            active_rect,
            Radii([active_track_h * 0.5, 2.0, 2.0, active_track_h * 0.5]),
            active_col,
            Stroke::NONE,
        );
    }

    // Inactive track (right of handle).
    let right_start = (x + gap + handle_w * 0.5).min(rect.right());
    if rect.right() - right_start > 0.5 {
        let inactive_rect = Rect::from_min_max(
            pos2(right_start, cy - inactive_track_h * 0.5),
            pos2(rect.right(), cy + inactive_track_h * 0.5),
        );
        paint::container_smooth(
            ui.painter(),
            inactive_rect,
            Radii([2.0, inactive_track_h * 0.5, inactive_track_h * 0.5, 2.0]),
            inactive_col,
            Stroke::NONE,
        );
    }

    // Clean MD3E track tick marks at 0%, 20%, 50%, 100%, hidden cleanly inside
    // the handle + gap exclusion zone so no dot ever collides with the handle.
    let hide_radius = gap + handle_w * 0.5 + 2.5;
    for tick in VOCAL_TICKS {
        let tx = track_left + tick * track_w;
        if (tx - x).abs() < hide_radius {
            continue;
        }
        let col = if tx < x {
            tick_active_col
        } else {
            tick_inactive_col
        };
        ui.painter().circle_filled(pos2(tx, cy), 1.5, col);
    }

    // Hover halo + spotless vertical pill handle.
    let hover_k = anim::fraction_from_rest(
        ctx,
        id.with("hover"),
        0.0,
        f32::from(u8::from(hovered || pressed)),
        theme.motion.fast_effects,
    )
    .clamp(0.0, 1.0);
    let handle = Rect::from_center_size(pos2(x, cy), vec2(handle_w, handle_h));
    if hover_k > 0.01 {
        paint::container_smooth(
            ui.painter(),
            handle.expand(3.5),
            Radii::all(shape::FULL),
            active_col.gamma_multiply(0.14 * hover_k),
            Stroke::NONE,
        );
    }
    paint::container_smooth(
        ui.painter(),
        handle,
        Radii::all(shape::FULL),
        active_col,
        Stroke::NONE,
    );
    // Subtle center pip inside the handle while snapped to a magnetic detent.
    let snap_k = anim::fraction_from_rest(
        ctx,
        id.with("snap-pip"),
        0.0,
        f32::from(u8::from(is_snapped)),
        theme.motion.fast_effects,
    )
    .clamp(0.0, 1.0);
    if snap_k > 0.02 {
        ui.painter().circle_filled(
            pos2(x, cy),
            1.4 * snap_k,
            s.on_primary.gamma_multiply(0.92 * snap_k * dim_k),
        );
    }

    // Floating MD3E value bubble follows the same spring presence as the
    // expressive slider. It remains visible for the short release glide.
    let bubble_k = anim::fraction_from_rest(
        ctx,
        id.with("bubble-presence"),
        0.0,
        f32::from(u8::from(pressed)),
        theme.motion.fast_spatial,
    )
    .clamp(0.0, 1.0);
    if bubble_k > 0.005 {
        let text = format!("{}%", vocal_percent(bubble_value));
        let fg = s.inverse_on_surface.gamma_multiply(bubble_k);
        let fill = s.inverse_surface.gamma_multiply(bubble_k);
        let galley = crate::components::text_plain(
            ui.painter(),
            &text,
            TypeRole::LabelLarge.emphasized(),
            fg,
        );
        let base_size = vec2(
            (galley.size().x + 22.0).max(48.0),
            (galley.size().y + 14.0).max(36.0),
        );
        let scale = (0.86 + 0.14 * bubble_k).clamp(0.86, 1.0);
        let bsize = base_size * scale;
        let bounds = ctx.content_rect().shrink(6.0);
        let bubble = vocal_bubble_rect(bounds, x, rect.top(), bsize, bubble_k);
        let layer = ctx.layer_painter(LayerId::new(Order::Tooltip, id.with("indicator")));
        if bubble_k > 0.08 {
            let mut sh = Elevation::Level2.shadow();
            sh.color = sh.color.gamma_multiply(bubble_k);
            let corner = (bubble.height() * 0.5).round().clamp(0.0, 255.0) as u8;
            layer.add(sh.as_shape(bubble, egui::CornerRadius::same(corner)));
        }
        paint::container_smooth(
            &layer,
            bubble,
            Radii::all(shape::FULL),
            fill,
            Stroke::new(1.0, s.inverse_on_surface.gamma_multiply(0.20 * bubble_k)),
        );
        layer.galley(
            Align2::CENTER_CENTER
                .anchor_size(bubble.center(), galley.size())
                .min,
            galley,
            fg,
        );
    }
}

// ---- Mic mute/unmute & Solo-vocal buttons (shared by pill & popover) --------

#[allow(clippy::too_many_arguments)]
fn mic_mute_button(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    vocal_level: f32,
    solo_vocal: bool,
    phase: &KaraokePhase,
    streaming_progress: Option<f32>,
    fg: Color32,
    cut_bg: Color32,
    loc: Locale,
    k: &KaraokeStrings,
) -> Response {
    let ctx = ui.ctx();
    let theme = Theme::get(ctx);
    let s = theme.scheme;
    let resp = ui
        .interact(rect.expand2(vec2(1.0, 3.0)), id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let pressed = resp.is_pointer_button_down_on();
    let hovered = !crate::suppress_hover(ctx) && resp.hovered();
    let layer_target = if pressed {
        state::PRESSED
    } else if hovered {
        state::HOVER
    } else {
        0.0
    };
    let layer = anim::fraction_from_rest(
        ctx,
        id.with("layer"),
        0.0,
        layer_target,
        theme.motion.fast_effects,
    );
    paint::state_layer(
        ui.painter(),
        rect,
        Radii::all(rect.height() * 0.5),
        fg,
        layer,
    );

    let icon_pad = if rect.width() >= 29.0 { 5.5 } else { 5.0 };
    let icon_rect = rect.shrink(icon_pad);
    let vocal_muted = !solo_vocal && vocal_level <= 0.01;
    let vocal_full = solo_vocal || vocal_level >= 0.99;
    let is_ready = matches!(phase, KaraokePhase::Ready { .. });
    if vocal_muted {
        paint_mic_off_glyph(ui.painter(), icon_rect, fg, cut_bg);
    } else if vocal_full {
        let col = if is_ready { s.primary } else { fg };
        paint_mic_glyph(ui.painter(), icon_rect, col, true);
    } else {
        let col = if is_ready { s.primary } else { fg };
        paint_mic_glyph(ui.painter(), icon_rect, col, false);
    }
    paint_phase_ring(
        ctx,
        ui.painter(),
        id,
        rect.center(),
        (rect.width() * 0.5 - 1.5).max(10.0),
        phase,
        streaming_progress,
        (s.primary, fg.gamma_multiply(0.20)),
    );

    let tip = mic_mute_tooltip(loc, vocal_level, solo_vocal, phase, streaming_progress, k);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, !vocal_muted, &tip)
    });
    tooltip(resp, &tip, None)
}

fn solo_toggle_button(
    ui: &mut Ui,
    rect: Rect,
    id: Id,
    solo_vocal: bool,
    idle_fg: Color32,
    tip: &str,
) -> Response {
    let ctx = ui.ctx();
    let theme = Theme::get(ctx);
    let s = theme.scheme;
    let resp = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let pressed = resp.is_pointer_button_down_on();
    let hovered = !crate::suppress_hover(ctx) && resp.hovered();

    let target_bg = if solo_vocal {
        s.primary
    } else {
        Color32::TRANSPARENT
    };
    let target_fg = if solo_vocal { s.on_primary } else { idle_fg };
    let bg = anim::color(ctx, id.with("bg"), target_bg, theme.motion.fast_effects);
    let fg = anim::color(ctx, id.with("fg"), target_fg, theme.motion.fast_effects);
    let target_r = if pressed {
        shape::SMALL
    } else if solo_vocal {
        shape::MEDIUM
    } else {
        shape::FULL
    };
    let radius = anim::f32(ctx, id.with("r"), target_r, theme.motion.fast_spatial);
    let radii = Radii::all(radius).clamped(rect);
    paint::container(ui.painter(), rect, radii, bg, Stroke::NONE);
    let layer_target = if pressed {
        state::PRESSED
    } else if hovered {
        state::HOVER
    } else {
        0.0
    };
    let layer = anim::fraction_from_rest(
        ctx,
        id.with("layer"),
        0.0,
        layer_target,
        theme.motion.fast_effects,
    );
    paint::state_layer(ui.painter(), rect, radii, fg, layer);
    let pad = if rect.width() >= 29.0 { 5.0 } else { 4.5 };
    paint_solo_vocal_glyph(ui.painter(), rect.shrink(pad), fg, solo_vocal);
    resp.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, true, solo_vocal, tip)
    });
    tooltip(resp, tip, None)
}

// ---- Pill geometry layout ---------------------------------------------------

/// Computed non-overlapping element slots inside an expanded karaoke pill:
/// `[mic mute]  [vocal slider with ticks]  [fixed-width %]  [solo]  [×]  [⋮]`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PillLayout {
    pub compact: bool,
    pub mic: Rect,
    pub slider: Option<Rect>,
    pub pct: Option<Rect>,
    pub solo: Rect,
    pub close: Rect,
    pub more: Rect,
}

impl PillLayout {
    pub(crate) fn compute(visual: Rect) -> Self {
        let compact = visual.height() < 38.0;
        let cy = visual.center().y;
        let outer = if compact { 5.0 } else { 6.0 };
        let btn = if compact { 28.0 } else { 30.0 };
        let btn_gap = if compact { 4.0 } else { 6.0 };
        let mic_slider_gap = 10.0;
        let slider_pct_gap = 12.0;
        let pct_solo_gap = if compact { 8.0 } else { 10.0 };
        let pct_w = if compact { 34.0 } else { 36.0 };

        let mic = Rect::from_min_size(pos2(visual.left() + outer, cy - btn * 0.5), vec2(btn, btn));
        let more = Rect::from_min_size(
            pos2(visual.right() - outer - btn, cy - btn * 0.5),
            vec2(btn, btn),
        );
        let close = Rect::from_min_size(
            pos2(more.left() - btn_gap - btn, cy - btn * 0.5),
            vec2(btn, btn),
        );
        let solo = Rect::from_min_size(
            pos2(close.left() - btn_gap - btn, cy - btn * 0.5),
            vec2(btn, btn),
        );

        let slider_left = mic.right() + mic_slider_gap;
        let pct_right = solo.left() - pct_solo_gap;
        let pct_left = pct_right - pct_w;
        let slider_right_with_pct = pct_left - slider_pct_gap;
        let slider_y_pad = if compact { 2.0 } else { 3.0 };

        let (slider, pct) = if slider_right_with_pct - slider_left >= 56.0 {
            (
                Some(Rect::from_min_max(
                    pos2(slider_left, visual.top() + slider_y_pad),
                    pos2(slider_right_with_pct, visual.bottom() - slider_y_pad),
                )),
                Some(Rect::from_min_max(
                    pos2(pct_left, visual.top()),
                    pos2(pct_right, visual.bottom()),
                )),
            )
        } else {
            let slider_right = solo.left() - 10.0;
            let slider = (slider_right - slider_left >= 44.0).then(|| {
                Rect::from_min_max(
                    pos2(slider_left, visual.top() + slider_y_pad),
                    pos2(slider_right, visual.bottom() - slider_y_pad),
                )
            });
            (slider, None)
        };

        Self {
            compact,
            mic,
            slider,
            pct,
            solo,
            close,
            more,
        }
    }
}

fn paint_karaoke_capsule(
    painter: &Painter,
    rect: Rect,
    radii: Radii,
    fill: Color32,
    rim: Color32,
    elevate: bool,
) {
    if elevate && (fill.a() > 0 || rim.a() > 0) {
        paint::shadow(painter, rect, radii, Elevation::Level1);
    }
    paint::container_smooth(painter, rect, radii, fill, Stroke::new(1.0, rim));
}

// ---- Expanding Karaoke Pill on the lyrics control row -----------------------

/// Whether the lyrics control row should allocate room for a karaoke control
/// (either active pill or the opt-in compact mic button).
#[cfg(test)]
pub(crate) fn lyrics_control_wants(state: &ViewState) -> bool {
    state.karaoke.available && (state.karaoke.active || state.prefs.karaoke_show_button)
}

/// Height of the karaoke control on the lyrics row (`40 dp` wide, `36 dp` in
/// compact/narrow pane, `32 dp` for the off mic button).
pub(crate) fn lyrics_pill_height(avail_w: f32, state: &ViewState, prev_kw: f32) -> f32 {
    if !state.karaoke.available {
        return OFF_BTN_SIZE;
    }
    let expanded = state.karaoke.active || prev_kw > OFF_BTN_SIZE + 2.0;
    if !expanded {
        OFF_BTN_SIZE
    } else if avail_w >= WIDE_THRESHOLD {
        PILL_HEIGHT_WIDE
    } else {
        PILL_HEIGHT_COMPACT
    }
}

/// Target width for the lyrics-row karaoke control before spring interpolation.
pub(crate) fn lyrics_control_target_width(state: &ViewState, avail_w: f32, max_width: f32) -> f32 {
    if !state.karaoke.available {
        return 0.0;
    }
    let cap = max_width.max(0.0);
    if state.karaoke.active {
        if phase_is_error(&state.karaoke.phase) {
            ERROR_PILL_WIDTH.min(cap)
        } else if avail_w >= WIDE_THRESHOLD {
            PILL_IDEAL_WIDTH_WIDE.min(cap)
        } else {
            PILL_IDEAL_WIDTH_COMPACT.min(cap)
        }
    } else if state.prefs.karaoke_show_button {
        OFF_BTN_SIZE.min(cap)
    } else {
        0.0
    }
}

/// Last animated width of the lyrics-row karaoke control (0 when idle).
pub(crate) fn lyrics_control_peek_width(ctx: &Context, id: Id) -> f32 {
    anim::peek_f32(ctx, id.with("karaoke-lyrics-width"))
        .unwrap_or(0.0)
        .max(0.0)
}

/// Whether the lyrics control row should stack the karaoke pill onto a second
/// row below the lyrics source chip to keep the slider generous and unclipped.
pub(crate) fn lyrics_control_stacked(
    avail_w: f32,
    lyrics_w: f32,
    gap: f32,
    state: &ViewState,
    prev_kw: f32,
) -> bool {
    if !state.karaoke.available {
        return false;
    }
    let needs_pill = state.karaoke.active || prev_kw > OFF_BTN_SIZE + 2.0;
    let min_pill = if avail_w >= WIDE_THRESHOLD {
        PILL_MIN_WIDTH_WIDE
    } else {
        PILL_MIN_WIDTH_COMPACT
    };
    needs_pill && avail_w < lyrics_w + gap + min_pill
}

/// Current spring-animated width of the lyrics-row karaoke control.
pub(crate) fn lyrics_control_width(
    ui: &Ui,
    state: &ViewState,
    avail_w: f32,
    max_width: f32,
) -> f32 {
    if !state.karaoke.available {
        return 0.0;
    }
    let key = ui.id().with("karaoke-lyrics-width");
    let target = lyrics_control_target_width(state, avail_w, max_width);
    if target <= 0.0 && anim::peek_f32(ui.ctx(), key).is_none() {
        return 0.0;
    }
    let spring = Theme::get(ui.ctx()).motion.default_spatial.without_bounce();
    let w = anim::f32(ui.ctx(), key, target, spring);
    if target <= 0.0 && w < 0.5 {
        0.0
    } else {
        w.clamp(0.0, max_width.max(0.0))
    }
}

/// Draws the karaoke control on the lyrics control row inside `rect`:
/// - Hidden when `!available` or when `!active && !prefs.karaoke_show_button`.
/// - Compact tonal mic icon button (`32 dp`) when `!active && prefs.karaoke_show_button`.
/// - Spring-animated expanding MD3E karaoke pill (`40 dp` wide / `36 dp` compact) when `active`:
///   - Left mic mute/unmute toggle (`0% ↔ 100%`, remembering last non-100% vocal level)
///     with separating / progressive-streaming ring
///   - Custom MD3E vocal slider with magnetic `0% / 20% / 50% / 100%` detents
///   - Fixed-width right-aligned tabular `%` readout with `≥ 12 dp` clean air after `100%`
///   - «Чисто вокал» toggle icon button
///   - Explicit compact `×` close button (`Command::KaraokeOff`)
///   - `⋮` menu (scope, save karaoke bookmark toggle, passive status + progressive caching %, off, settings)
pub(crate) fn show_lyrics_control(
    ui: &mut Ui,
    rect: Rect,
    state: &ViewState,
    out: &mut Vec<Command>,
) {
    if !state.karaoke.available || !rect.is_positive() {
        return;
    }
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let loc = active_locale(state);
    let k = karaoke_in(loc);

    let width = rect.width();
    if width < 4.0 {
        return;
    }
    let pill_h = rect.height().clamp(OFF_BTN_SIZE, PILL_HEIGHT_WIDE);
    let visual = Rect::from_min_size(rect.min, vec2(width, pill_h));

    // Compact tonal mic button when OFF and opt-in button pref is enabled.
    if !state.karaoke.active {
        if !state.prefs.karaoke_show_button || width < 24.0 {
            return;
        }
        let btn_side = OFF_BTN_SIZE.min(width);
        let btn_rect = Rect::from_center_size(visual.center(), vec2(btn_side, btn_side));
        let id = ui.id().with("karaoke-lyrics-off-btn");
        let resp = ui
            .interact(btn_rect.expand2(vec2(4.0, 8.0)), id, Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let pressed = resp.is_pointer_button_down_on();
        let hovered = !crate::suppress_hover(&ctx) && resp.hovered();
        let radius = anim::f32(
            &ctx,
            id.with("r"),
            if pressed {
                shape::SMALL
            } else {
                btn_side * 0.5
            },
            theme.motion.fast_spatial,
        );
        let radii = Radii::all(radius).clamped(btn_rect);
        paint::container(
            ui.painter(),
            btn_rect,
            radii,
            s.secondary_container,
            Stroke::NONE,
        );
        let layer = anim::fraction(
            &ctx,
            id.with("layer"),
            if pressed {
                state::PRESSED
            } else if hovered {
                state::HOVER
            } else {
                0.0
            },
            theme.motion.fast_effects,
        );
        paint::state_layer(
            ui.painter(),
            btn_rect,
            radii,
            s.on_secondary_container,
            layer,
        );
        paint_mic_glyph(
            ui.painter(),
            btn_rect.shrink(7.0),
            s.on_secondary_container,
            false,
        );
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, k.title));
        let resp = tooltip(resp, k.title, None);
        if resp.clicked() {
            out.push(Command::KaraokeToggle);
        }
        return;
    }

    // Active expanding MD3E tonal pill.
    let kv = &state.karaoke;
    let is_error = phase_is_error(&kv.phase);
    let reveal = anim::fraction(
        &ctx,
        ui.id().with("karaoke-pill-reveal"),
        if width >= 176.0 { 1.0 } else { 0.0 },
        theme.motion.fast_effects,
    )
    .clamp(0.0, 1.0);

    let (fill, fg, rim) = if is_error {
        (
            s.error_container,
            s.on_error_container,
            s.error.gamma_multiply(0.42),
        )
    } else {
        (
            s.secondary_container,
            s.on_secondary_container,
            s.outline_variant.gamma_multiply(0.62),
        )
    };
    let radii = Radii::all(pill_h * 0.5).clamped(visual);
    paint_karaoke_capsule(ui.painter(), visual, radii, fill, rim, true);

    // Clean dismissible error / unavailable state (never a permanent unclosable banner).
    if is_error {
        let icon_rect = Rect::from_center_size(
            pos2(visual.left() + 18.0, visual.center().y),
            vec2(18.0, 18.0),
        );
        if visual.width() >= 28.0 {
            Icon::Error.widget(false, fg, 18.0).paint_at(ui, icon_rect);
        }

        let close_btn = if pill_h >= 38.0 { 28.0 } else { 26.0 };
        let close_rect = Rect::from_center_size(
            pos2(visual.right() - 6.0 - close_btn * 0.5, visual.center().y),
            vec2(close_btn, close_btn),
        );
        let can_retry = matches!(kv.phase, KaraokePhase::Error(_) | KaraokePhase::NeedsPeer)
            && visual.width() >= 112.0;
        let retry_rect = can_retry.then(|| {
            Rect::from_center_size(
                pos2(close_rect.left() - 2.0 - close_btn * 0.5, visual.center().y),
                vec2(close_btn, close_btn),
            )
        });
        let msg = match &kv.phase {
            KaraokePhase::Error(m) if !m.trim().is_empty() => m.as_str(),
            KaraokePhase::NeedsPeer => k.status_needs_peer,
            KaraokePhase::Unavailable => k.status_unavailable,
            _ => k.err_failed,
        };
        let text_left = if visual.width() >= 28.0 {
            icon_rect.right() + 8.0
        } else {
            visual.left() + 8.0
        };
        let actions_left = retry_rect.map_or(close_rect.left(), |r| r.left());
        let text_avail = (actions_left - text_left - 8.0).max(1.0);
        if text_avail > 12.0 {
            let galley = text_line(
                ui.painter(),
                msg,
                TypeRole::LabelMedium.style(),
                fg,
                text_avail,
            );
            let text_rect = Rect::from_min_size(
                pos2(text_left, visual.center().y - galley.size().y * 0.5),
                galley.size(),
            );
            ui.painter().galley(text_rect.min, galley, fg);
            let msg_resp = ui.interact(text_rect, ui.id().with("karaoke-err-msg"), Sense::hover());
            let _ = tooltip(msg_resp, msg, None);
        }

        if visual.width() < 64.0 {
            return;
        }
        if let Some(retry_rect) = retry_rect {
            let retry_id = ui.id().with("karaoke-err-retry");
            let retry_resp = ui
                .interact(retry_rect.expand(3.0), retry_id, Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let retry_layer = if retry_resp.is_pointer_button_down_on() {
                state::PRESSED
            } else if !crate::suppress_hover(&ctx) && retry_resp.hovered() {
                state::HOVER
            } else {
                0.0
            };
            paint::state_layer(
                ui.painter(),
                retry_rect,
                Radii::all(close_btn * 0.5),
                fg,
                retry_layer,
            );
            Icon::Refresh.widget(false, fg, 16.0).paint_at(
                ui,
                Rect::from_center_size(retry_rect.center(), vec2(16.0, 16.0)),
            );
            retry_resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::WidgetType::Button, true, k.retry)
            });
            let retry_resp = tooltip(retry_resp, k.retry, None);
            if retry_resp.clicked() {
                out.push(Command::KaraokeRetryCurrent);
            }
        }
        let close_id = ui.id().with("karaoke-err-dismiss");
        let close_resp = ui
            .interact(close_rect.expand(4.0), close_id, Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let close_layer = if close_resp.is_pointer_button_down_on() {
            state::PRESSED
        } else if !crate::suppress_hover(&ctx) && close_resp.hovered() {
            state::HOVER
        } else {
            0.0
        };
        paint::state_layer(
            ui.painter(),
            close_rect,
            Radii::all(close_btn * 0.5),
            fg,
            close_layer,
        );
        Icon::Close.widget(false, fg, 16.0).paint_at(
            ui,
            Rect::from_center_size(close_rect.center(), vec2(16.0, 16.0)),
        );
        close_resp.widget_info(|| {
            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, k.close_karaoke)
        });
        let close_resp = tooltip(close_resp, k.close_karaoke, None);
        if close_resp.clicked() {
            out.push(Command::KaraokeOff);
        }
        return;
    }

    let layout = PillLayout::compute(visual);
    let slider_id = ui.id().with("karaoke-pill-slider");
    let effective_vocal = read_shadow_vocal(&ctx, slider_id, kv.vocal_level);

    // 1) Left mic mute/unmute button (0% ↔ 100%, remembering last non-100% level).
    let mic_id = ui.id().with("karaoke-pill-mic");
    let mic_resp = mic_mute_button(
        ui,
        layout.mic,
        mic_id,
        effective_vocal,
        kv.solo_vocal,
        &kv.phase,
        kv.streaming_progress,
        fg,
        fill,
        loc,
        k,
    );
    if mic_resp.clicked() {
        let cmd = mic_click_command(&ctx, effective_vocal, kv.solo_vocal);
        if let Command::KaraokeSetVocal(v) = cmd {
            prime_slider_shadow(&ctx, slider_id, v);
        }
        out.push(cmd);
    }

    if width < 176.0 || reveal <= 0.02 {
        return;
    }

    // 2) Custom MD3E Vocal Slider with magnetic 0% / 20% / 50% / 100% detents.
    let shown_vocal = if let Some(slider_rect) = layout.slider {
        vocal_slider(
            ui,
            slider_id,
            slider_rect,
            kv.vocal_level,
            state.revision,
            kv.solo_vocal,
            out,
        )
    } else {
        effective_vocal
    };

    // 3) Fixed-width right-aligned tabular `%` readout with clean air after 100%.
    if let Some(pct_rect) = layout.pct {
        let pct_text = format!("{}%", vocal_percent(shown_vocal));
        let pct_col = fg.gamma_multiply(if kv.solo_vocal { 0.48 } else { 0.90 } * reveal);
        let role = if layout.compact {
            TypeRole::LabelSmall
        } else {
            TypeRole::LabelMedium
        };
        let g = crate::components::text_plain(
            ui.painter(),
            &pct_text,
            role.style(),
            pct_col,
        );
        let x = (pct_rect.right() - g.size().x).max(pct_rect.left());
        let y = pct_rect.center().y - g.size().y * 0.5;
        ui.painter().galley(pos2(x, y), g, pct_col);

        // A quiet hairline separates the vocal-mix controls from the action
        // cluster without consuming either button's generous hitbox.
        let sep_x = pct_rect.right() + (layout.solo.left() - pct_rect.right()) * 0.5;
        ui.painter().line_segment(
            [
                pos2(sep_x, visual.top() + 9.0),
                pos2(sep_x, visual.bottom() - 9.0),
            ],
            Stroke::new(1.0, s.outline_variant.gamma_multiply(0.52 * reveal)),
        );
    }

    // 4) «Чисто вокал» (vocals-only / acapella) toggle button.
    let solo_resp = solo_toggle_button(
        ui,
        layout.solo,
        ui.id().with("karaoke-pill-solo"),
        kv.solo_vocal,
        fg.gamma_multiply(reveal),
        k.solo_vocal,
    );
    if solo_resp.clicked() {
        out.push(Command::KaraokeSetSolo(!kv.solo_vocal));
    }

    // 5) Explicit compact `×` close button (`Command::KaraokeOff`).
    let close_id = ui.id().with("karaoke-pill-close");
    let close_resp = ui
        .interact(
            layout.close.expand2(vec2(1.0, 3.0)),
            close_id,
            Sense::click(),
        )
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let close_layer = if close_resp.is_pointer_button_down_on() {
        state::PRESSED
    } else if !crate::suppress_hover(&ctx) && close_resp.hovered() {
        state::HOVER
    } else {
        0.0
    };
    paint::state_layer(
        ui.painter(),
        layout.close,
        Radii::all(layout.close.height() * 0.5),
        fg,
        close_layer,
    );
    let icon_sz = if layout.compact { 16.0 } else { 18.0 };
    Icon::Close
        .widget(false, fg.gamma_multiply(reveal), icon_sz)
        .paint_at(
            ui,
            Rect::from_center_size(layout.close.center(), vec2(icon_sz, icon_sz)),
        );
    close_resp
        .widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, k.close_karaoke));
    let close_resp = tooltip(close_resp, k.close_karaoke, None);
    if close_resp.clicked() {
        out.push(Command::KaraokeOff);
    }

    // 6) `⋮` menu button directly on the karaoke pill.
    let menu_id = ui.id().with("karaoke-pill-more");
    let menu_resp = ui
        .interact(layout.more.expand2(vec2(1.0, 3.0)), menu_id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    let menu_layer = if menu_resp.is_pointer_button_down_on() {
        state::PRESSED
    } else if !crate::suppress_hover(&ctx) && menu_resp.hovered() {
        state::HOVER
    } else {
        0.0
    };
    paint::state_layer(
        ui.painter(),
        layout.more,
        Radii::all(layout.more.height() * 0.5),
        fg,
        menu_layer,
    );
    Icon::MoreVert
        .widget(false, fg.gamma_multiply(reveal), icon_sz)
        .paint_at(
            ui,
            Rect::from_center_size(layout.more.center(), vec2(icon_sz, icon_sz)),
        );
    let more_tip = nikgob_core::i18n::common_in(loc).more;
    menu_resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, more_tip));
    let menu_resp = tooltip(menu_resp, more_tip, None);

    if !Menu::attach_idle(&menu_resp, "karaoke-pill-menu") {
        let mut menu = Menu::new("karaoke-pill-menu")
            .align_right(true)
            .item(MenuItem::new(k.scope_session).selected(kv.scope == KaraokeScope::Session))
            .item(MenuItem::new(k.scope_single).selected(kv.scope == KaraokeScope::SingleTrack))
            .divider()
            .group_label(phase_info_line(loc, &kv.phase, kv.streaming_progress, k));
        if let Some(next_line) = next_prefetch_line(kv.scope, kv.next, k) {
            menu = menu.group_label(next_line);
        }
        menu = menu
            .divider()
            .item(MenuItem::new(turn_off_label(loc)).icon(Icon::Close))
            .item(MenuItem::new(settings_label(loc)).icon(Icon::Settings));

        match menu.attach(&menu_resp) {
            Some(0) => out.push(Command::KaraokeSetScope(KaraokeScope::Session)),
            Some(1) => out.push(Command::KaraokeSetScope(KaraokeScope::SingleTrack)),
            Some(2) => out.push(Command::KaraokeOff),
            Some(3) => request_settings(&ctx),
            _ => {}
        }
    }
}

// ---- Compact active indicator chip & anchored MD3E Popover ------------------

#[derive(Clone, Copy, Debug)]
struct PopoverState {
    open: bool,
    anchor: Rect,
    opened_pass: u64,
}

impl Default for PopoverState {
    fn default() -> Self {
        Self {
            open: false,
            anchor: Rect::NOTHING,
            opened_pass: 0,
        }
    }
}

#[cfg(test)]
pub(crate) fn open_popover_for_test(ctx: &Context, anchor: Rect) {
    toggle_popover(ctx, anchor);
}

#[cfg(feature = "perf-bench")]
pub(crate) fn open_popover_for_bench(ctx: &Context, anchor: Rect) {
    let key = Id::new(POPOVER_STATE);
    let pass = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| {
        d.insert_temp(
            key,
            PopoverState {
                open: true,
                anchor,
                opened_pass: pass,
            },
        );
    });
    ctx.request_repaint();
}

fn toggle_popover(ctx: &Context, anchor: Rect) {
    let key = Id::new(POPOVER_STATE);
    let pass = ctx.cumulative_pass_nr();
    let cur = ctx
        .data(|d| d.get_temp::<PopoverState>(key))
        .unwrap_or_default();
    let same_open = cur.open && (cur.anchor.center() - anchor.center()).length_sq() < 9.0;
    ctx.data_mut(|d| {
        d.insert_temp(
            key,
            PopoverState {
                open: !same_open,
                anchor,
                opened_pass: pass,
            },
        );
    });
    ctx.request_repaint();
}

pub(crate) fn is_popover_open(ctx: &Context) -> bool {
    ctx.data(|d| d.get_temp::<PopoverState>(Id::new(POPOVER_STATE)))
        .is_some_and(|state| state.open)
}

pub(crate) fn close_popover(ctx: &Context) -> bool {
    let key = Id::new(POPOVER_STATE);
    let mut popup = ctx
        .data(|d| d.get_temp::<PopoverState>(key))
        .unwrap_or_default();
    if popup.open {
        popup.open = false;
        ctx.data_mut(|d| d.insert_temp(key, popup));
        ctx.request_repaint();
        true
    } else {
        false
    }
}

fn chip_short_label(state: &ViewState, k: &KaraokeStrings) -> String {
    match &state.karaoke.phase {
        KaraokePhase::DownloadingModel { progress } => {
            if *progress > 0.005 {
                format!("{}%", vocal_percent(*progress))
            } else {
                "…".to_owned()
            }
        }
        KaraokePhase::Separating { progress, .. } => format!("{}%", vocal_percent(*progress)),
        KaraokePhase::WaitingBuffer => "…".to_owned(),
        KaraokePhase::Error(_) | KaraokePhase::Unavailable | KaraokePhase::NeedsPeer => {
            "!".to_owned()
        }
        _ if state.karaoke.solo_vocal => k.solo_vocal.to_owned(),
        _ => format!("{}%", vocal_percent(state.karaoke.vocal_level)),
    }
}

fn chip_full_width(ui: &Ui, state: &ViewState, collapsed: bool) -> f32 {
    if collapsed {
        return PILL_HEIGHT_COMPACT;
    }
    let k = karaoke_in(active_locale(state));
    let label = chip_short_label(state, k);
    let text_w = crate::components::text_plain(
        ui.painter(),
        &label,
        TypeRole::LabelLarge.style(),
        Color32::WHITE,
    )
    .size()
    .x;
    (12.0 + 18.0 + 8.0 + text_w + 12.0).clamp(64.0, 156.0)
}

fn chip_presence(ctx: &Context, state: &ViewState, salt: &str) -> f32 {
    let shown = state.karaoke.available && state.karaoke.active && state.player.current.is_some();
    let id = Id::new(("md3e-karaoke-bar-chip", salt, "k"));
    if !shown && anim::peek_f32(ctx, id).is_none() {
        return 0.0;
    }
    let k = anim::f32(
        ctx,
        id,
        if shown { 1.0 } else { 0.0 },
        Theme::get(ctx).motion.fast_spatial,
    );
    if !shown && k < 0.01 { 0.0 } else { k.max(0.0) }
}

/// Width reserved on the desktop player bar for the active karaoke indicator
/// chip (`0.0` when karaoke is inactive or unavailable).
pub(crate) fn bar_chip_width(ui: &Ui, state: &ViewState, salt: &str, collapsed: bool) -> f32 {
    let k_scale = chip_presence(ui.ctx(), state, salt);
    let active_now =
        state.karaoke.available && state.karaoke.active && state.player.current.is_some();
    if k_scale <= 0.001 && !active_now {
        return 0.0;
    }
    chip_full_width(ui, state, collapsed) * k_scale + 6.0 * k_scale.min(1.0)
}

/// Compact active karaoke indicator pill (`36 dp` high) for the
/// `now_playing.rs` header and desktop `player_bar.rs`. Clicking toggles the
/// anchored MD3E Karaoke Popover.
pub(crate) fn bar_chip(
    ui: &mut Ui,
    state: &ViewState,
    salt: &str,
    container: Color32,
    content: Color32,
    collapsed: bool,
) {
    let ctx = ui.ctx().clone();
    let k_scale = chip_presence(&ctx, state, salt);
    let active_now =
        state.karaoke.available && state.karaoke.active && state.player.current.is_some();
    if k_scale <= 0.001 && !active_now {
        return;
    }
    let loc = active_locale(state);
    let k = karaoke_in(loc);
    let full = chip_full_width(ui, state, collapsed);
    let (slot, resp) = ui.allocate_exact_size(
        vec2(full * k_scale + 6.0 * k_scale.min(1.0), PILL_HEIGHT_COMPACT),
        Sense::click(),
    );
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let theme = Theme::get(&ctx);
    let alpha = anim::fraction(
        &ctx,
        Id::new(("md3e-karaoke-bar-chip", salt, "a")),
        if active_now { 1.0 } else { 0.0 },
        theme.motion.fast_effects,
    )
    .clamp(0.0, 1.0);

    let scale = k_scale.clamp(0.0, 1.15);
    let rect = Rect::from_center_size(
        slot.center(),
        vec2(full * scale, PILL_HEIGHT_COMPACT * scale.min(1.0)),
    );
    let painter = ui.painter_at(slot.expand(4.0));
    let radii = Radii::all(PILL_HEIGHT_COMPACT * 0.5).clamped(rect);
    let is_error = phase_is_error(&state.karaoke.phase);
    let (bg, fg) = if is_error {
        (
            theme.scheme.error_container,
            theme.scheme.on_error_container,
        )
    } else {
        (container, content)
    };
    let rim = if is_error {
        theme.scheme.error.gamma_multiply(0.42 * alpha)
    } else {
        theme.scheme.outline_variant.gamma_multiply(0.62 * alpha)
    };
    paint_karaoke_capsule(&painter, rect, radii, bg.gamma_multiply(alpha), rim, false);
    if !crate::suppress_hover(&ctx) && resp.hovered() {
        paint::state_layer(&painter, rect, radii, fg, state::HOVER * alpha);
    }

    let fg_a = fg.gamma_multiply(alpha);
    if scale > 0.5 {
        let is_ready = matches!(state.karaoke.phase, KaraokePhase::Ready { .. });
        let vocal_muted = !state.karaoke.solo_vocal && state.karaoke.vocal_level <= 0.01;
        let ring_id = Id::new(("md3e-karaoke-bar-chip", salt));
        let paint_icon = |icon_rect: Rect| {
            if vocal_muted {
                paint_mic_off_glyph(&painter, icon_rect, fg_a, bg.gamma_multiply(alpha));
            } else {
                paint_mic_glyph(&painter, icon_rect, fg_a, is_ready);
            }
            paint_phase_ring(
                &ctx,
                &painter,
                ring_id,
                icon_rect.center(),
                11.5,
                &state.karaoke.phase,
                state.karaoke.streaming_progress,
                (fg_a, fg_a.gamma_multiply(0.22)),
            );
        };
        if collapsed {
            paint_icon(Rect::from_center_size(rect.center(), vec2(18.0, 18.0)));
        } else {
            let label = chip_short_label(state, k);
            let galley = crate::components::text_plain(
                &painter,
                &label,
                TypeRole::LabelLarge.style(),
                fg_a,
            );
            let total_w = 18.0 + 8.0 + galley.size().x;
            let left = rect.center().x - total_w * 0.5;
            let icon_rect =
                Rect::from_min_size(pos2(left, rect.center().y - 9.0), vec2(18.0, 18.0));
            paint_icon(icon_rect);
            painter.galley(
                pos2(
                    icon_rect.right() + 8.0,
                    rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                fg_a,
            );
        }
    }

    if !active_now {
        return;
    }
    let tip = chip_tooltip(
        loc,
        &state.karaoke.phase,
        state.karaoke.streaming_progress,
        k,
    );
    resp.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &tip));
    let resp = tooltip(resp, &tip, None);
    if resp.clicked() {
        toggle_popover(&ctx, rect);
    }
}

/// Anchored single-layer MD3E Karaoke Popover opened from the
/// Now Playing header indicator chip. Dismisses immediately on any outside
/// click or `Esc` without letting clicks pass through to underlying controls.
pub(crate) fn overlays(ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
    let key = Id::new(POPOVER_STATE);
    let mut popup = ctx
        .data(|d| d.get_temp::<PopoverState>(key))
        .unwrap_or_default();
    let blocked_by_top_overlay = super::mcp_pair_dialog::is_open(ctx)
        || super::artist_links::chooser_is_open(ctx)
        || !state.mcp_pair.is_empty()
        || !state.mcp_approvals.is_empty();
    if !state.karaoke.available
        || !state.karaoke.active
        || state.player.current.is_none()
        || blocked_by_top_overlay
    {
        if popup.open {
            popup.open = false;
            ctx.data_mut(|d| d.insert_temp(key, popup));
            ctx.request_repaint();
        }
        return;
    }
    if !popup.open {
        return;
    }

    let loc = active_locale(state);
    let k = karaoke_in(loc);
    let kv = &state.karaoke;
    let is_error = phase_is_error(&kv.phase);
    let has_next = next_prefetch_line(kv.scope, kv.next, k).is_some();

    let screen = ctx.content_rect().shrink(8.0);
    let width = screen.width().clamp(240.0, 348.0);
    let preferred_height: f32 = if is_error {
        196.0
    } else if has_next {
        268.0
    } else {
        248.0
    };
    let height = preferred_height.min(screen.height().max(120.0));
    let x = (popup.anchor.center().x - width * 0.5)
        .clamp(screen.left(), (screen.right() - width).max(screen.left()));
    let above = popup.anchor.top() - 8.0 - height;
    let y = if above >= screen.top() {
        above
    } else {
        popup.anchor.bottom() + 8.0
    }
    .clamp(screen.top(), (screen.bottom() - height).max(screen.top()));
    let card_rect = Rect::from_min_size(pos2(x, y), vec2(width, height));

    let pass = ctx.cumulative_pass_nr();
    let mut close = false;
    if ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape)) {
        close = true;
    }

    // Transparent full-screen scrim on `Order::Tooltip` so clicking anywhere
    // outside closes immediately without activating sliders/buttons underneath.
    let full = ctx.content_rect();
    let scrim = egui::Area::new(Id::new("md3e-karaoke-popover-scrim"))
        .fade_in(false)
        .order(Order::Tooltip)
        .fixed_pos(full.min)
        .constrain(false)
        .interactable(true)
        .show(ctx, |ui| {
            ui.allocate_exact_size(full.size(), Sense::click_and_drag());
        });
    let card_area_id = Id::new("md3e-karaoke-popover-card");
    let card_layer = LayerId::new(Order::Tooltip, card_area_id);
    if pass <= popup.opened_pass {
        ctx.move_to_top(scrim.response.layer_id);
    }
    ctx.set_sublayer(scrim.response.layer_id, card_layer);
    note_dismissible(ctx, card_rect);

    if pass > popup.opened_pass {
        let outside_press = ctx.input(|i| {
            i.pointer.any_pressed()
                && i.pointer
                    .interact_pos()
                    .is_some_and(|p| !card_rect.contains(p))
        });
        if outside_press {
            close = true;
        }
    }

    egui::Area::new(card_area_id)
        .fade_in(false)
        .order(Order::Tooltip)
        .fixed_pos(card_rect.min)
        .constrain(false)
        .interactable(true)
        .show(ctx, |ui| {
            let theme = Theme::get(ui.ctx());
            let s = theme.scheme;
            let (panel, _) = ui.allocate_exact_size(card_rect.size(), Sense::hover());
            let radii = Radii::all(shape::EXTRA_LARGE);
            paint::shadow(ui.painter(), panel, radii, Elevation::Level2);
            let rim = Stroke::new(1.0, s.outline_variant.gamma_multiply(0.45));
            paint::container(ui.painter(), panel, radii, s.surface_container_high, rim);
            ui.interact(panel, card_area_id.with("bg"), Sense::click_and_drag());

            let inner = panel.shrink2(vec2(16.0, 14.0));
            let mut cui = ui.new_child(
                UiBuilder::new()
                    .max_rect(inner)
                    .layout(Layout::top_down(Align::Min))
                    .id_salt("karaoke-popover-inner"),
            );
            cui.spacing_mut().item_spacing.y = 10.0;

            // Header row: status mic + title + save bookmark toggle + close popover button.
            cui.allocate_ui_with_layout(
                vec2(inner.width(), 32.0),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let (icon_slot, _) = ui.allocate_exact_size(vec2(26.0, 26.0), Sense::hover());
                    let ready = matches!(kv.phase, KaraokePhase::Ready { .. });
                    let mic_col = if is_error { s.error } else { s.primary };
                    paint_mic_glyph(ui.painter(), icon_slot.shrink(3.0), mic_col, ready);
                    paint_phase_ring(
                        ctx,
                        ui.painter(),
                        Id::new("karaoke-popover-mic"),
                        icon_slot.center(),
                        12.0,
                        &kv.phase,
                        kv.streaming_progress,
                        (s.primary, s.on_surface_variant.gamma_multiply(0.22)),
                    );
                    ui.add_space(8.0);
                    ui.label(
                        TypeRole::TitleMedium
                            .emphasized()
                            .rich(k.title, s.on_surface),
                    );
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if ui
                            .add(
                                IconButton::new(Icon::Close)
                                    .size(Size::Xs)
                                    .tooltip(nikgob_core::i18n::common_in(loc).close)
                                    .id_salt("karaoke-popover-close"),
                            )
                            .clicked()
                        {
                            close = true;
                        }
                    });
                },
            );

            if is_error {
                let footer_h = Size::S.height();
                let body_max_h = (inner.height() - 42.0 - footer_h - 10.0).max(40.0);
                egui::ScrollArea::vertical()
                    .id_salt("karaoke-popover-scroll")
                    .max_height(body_max_h)
                    .auto_shrink([false, true])
                    .show(&mut cui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let msg = phase_info_line(loc, &kv.phase, kv.streaming_progress, k);
                        ui.label(TypeRole::BodyMedium.style().rich_para(msg, s.error));
                        ui.label(
                            TypeRole::BodySmall
                                .style()
                                .rich_para(k.plays_with_vocals, s.on_surface_variant),
                        );
                    });
                let can_retry = matches!(kv.phase, KaraokePhase::Error(_) | KaraokePhase::NeedsPeer);
                cui.allocate_ui_with_layout(
                    vec2(inner.width(), footer_h),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if can_retry
                            && ui
                                .add(
                                    Button::new(k.retry)
                                        .icon(Icon::Refresh)
                                        .style(Style::Filled)
                                        .size(Size::S)
                                        .id_salt("karaoke-popover-retry"),
                                )
                                .clicked()
                        {
                            out.push(Command::KaraokeRetryCurrent);
                        }
                        let off_label = if can_retry {
                            turn_off_short(loc)
                        } else {
                            turn_off_label(loc)
                        };
                        if ui
                            .add(
                                Button::new(off_label)
                                    .icon(Icon::Close)
                                    .style(Style::Tonal)
                                    .size(Size::S)
                                    .id_salt("karaoke-popover-err-off"),
                            )
                            .clicked()
                        {
                            out.push(Command::KaraokeOff);
                            close = true;
                        }
                    },
                );
                return;
            }

            let footer_h = Size::Xs.height();
            let body_max_h = (inner.height() - 42.0 - footer_h - 10.0).max(40.0);
            egui::ScrollArea::vertical()
                .id_salt("karaoke-popover-body-scroll")
                .max_height(body_max_h)
                .auto_shrink([false, true])
                .show(&mut cui, |ui| {
                    let body_w = ui.available_width();
                    ui.spacing_mut().item_spacing.y = 10.0;

                    // Vocal row: [mic mute/unmute]  [slider with ticks]  [tabular %]  [solo vocal]
                    ui.allocate_ui_with_layout(
                        vec2(body_w, 38.0),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let slider_id = ui.id().with("karaoke-popover-slider");
                            let effective_vocal = read_shadow_vocal(ctx, slider_id, kv.vocal_level);

                            let btn_w = 30.0;
                            let pct_w = 38.0;
                            let gap = if body_w < 248.0 { 4.0 } else { 10.0 };
                            let slider_w = (body_w - btn_w * 2.0 - pct_w - gap * 3.0).max(64.0);

                            let (mic_rect, _) =
                                ui.allocate_exact_size(vec2(btn_w, btn_w), Sense::hover());
                            let mic_resp = mic_mute_button(
                                ui,
                                mic_rect,
                                ui.id().with("karaoke-popover-mute"),
                                effective_vocal,
                                kv.solo_vocal,
                                &kv.phase,
                                kv.streaming_progress,
                                s.on_surface_variant,
                                s.surface_container_high,
                                loc,
                                k,
                            );
                            if mic_resp.clicked() {
                                let cmd = mic_click_command(ctx, effective_vocal, kv.solo_vocal);
                                if let Command::KaraokeSetVocal(v) = cmd {
                                    prime_slider_shadow(ctx, slider_id, v);
                                }
                                out.push(cmd);
                            }
                            ui.add_space(gap);

                            let (slider_rect, _) =
                                ui.allocate_exact_size(vec2(slider_w, 34.0), Sense::hover());
                            let shown = vocal_slider(
                                ui,
                                slider_id,
                                slider_rect,
                                kv.vocal_level,
                                state.revision,
                                kv.solo_vocal,
                                out,
                            );
                            ui.add_space(gap);

                            let (pct_rect, _) =
                                ui.allocate_exact_size(vec2(pct_w, 24.0), Sense::hover());
                            let pct_col = s.on_surface_variant.gamma_multiply(if kv.solo_vocal {
                                0.48
                            } else {
                                1.0
                            });
                            let pct_text = format!("{}%", vocal_percent(shown));
                            let g = crate::components::text_plain(
                                ui.painter(),
                                &pct_text,
                                TypeRole::LabelLarge.style(),
                                pct_col,
                            );
                            ui.painter().galley(
                                pos2(
                                    (pct_rect.right() - g.size().x).max(pct_rect.left()),
                                    pct_rect.center().y - g.size().y * 0.5,
                                ),
                                g,
                                pct_col,
                            );
                            ui.add_space(gap);

                            let (solo_rect, _) =
                                ui.allocate_exact_size(vec2(btn_w, btn_w), Sense::hover());
                            let solo_resp = solo_toggle_button(
                                ui,
                                solo_rect,
                                ui.id().with("karaoke-popover-solo"),
                                kv.solo_vocal,
                                s.on_surface_variant,
                                k.solo_vocal,
                            );
                            if solo_resp.clicked() {
                                out.push(Command::KaraokeSetSolo(!kv.solo_vocal));
                            }
                        },
                    );

                    // Scope connected switcher («На сессию» / «Только этот трек»).
                    let scope_labels = [k.scope_session, k.scope_single];
                    let selected_scope = usize::from(kv.scope == KaraokeScope::SingleTrack);
                    let seg_w = ((body_w - 2.0) * 0.5).floor().max(64.0);
                    if let Some(pick) = ConnectedGroup::new("karaoke-popover-scope", &scope_labels)
                        .size(Size::Xs)
                        .equal_width(seg_w)
                        .show(ui, selected_scope)
                    {
                        let next_scope = if pick == 0 {
                            KaraokeScope::Session
                        } else {
                            KaraokeScope::SingleTrack
                        };
                        if next_scope != kv.scope {
                            out.push(Command::KaraokeSetScope(next_scope));
                        }
                    }

                    // Passive read-only model + progressive caching + next-track prefetch info.
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        ui.add(
                            egui::Label::new(TypeRole::BodySmall.style().rich(
                                phase_info_line(loc, &kv.phase, kv.streaming_progress, k),
                                s.on_surface_variant,
                            ))
                            .truncate(),
                        );
                        if let Some(next_line) = next_prefetch_line(kv.scope, kv.next, k) {
                            ui.add(
                                egui::Label::new(
                                    TypeRole::BodySmall
                                        .style()
                                        .rich(next_line, s.on_surface_variant),
                                )
                                .truncate(),
                            );
                        }
                    });
                });

            // Footer actions: «Настройки» (icon-only on narrow cards so it
            // never collides with «Выключить») and «Выключить».
            cui.allocate_ui_with_layout(
                vec2(inner.width(), footer_h),
                Layout::left_to_right(Align::Center),
                |ui| {
                    let settings_clicked = if inner.width() < 280.0 {
                        ui.add(
                            IconButton::new(Icon::Settings)
                                .size(Size::Xs)
                                .tooltip(nikgob_core::i18n::nav_in(loc).settings)
                                .id_salt("karaoke-popover-settings"),
                        )
                        .clicked()
                    } else {
                        ui.add(
                            Button::new(nikgob_core::i18n::nav_in(loc).settings)
                                .icon(Icon::Settings)
                                .style(Style::Text)
                                .size(Size::Xs)
                                .id_salt("karaoke-popover-settings"),
                        )
                        .clicked()
                    };
                    if settings_clicked {
                        request_settings(ctx);
                        close = true;
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add(
                                Button::new(turn_off_short(loc))
                                    .icon(Icon::Close)
                                    .style(Style::Tonal)
                                    .size(Size::Xs)
                                    .id_salt("karaoke-popover-off"),
                            )
                            .clicked()
                        {
                            out.push(Command::KaraokeOff);
                            close = true;
                        }
                    });
                },
            );
        });

    if close {
        popup.open = false;
    }
    ctx.data_mut(|d| d.insert_temp(key, popup));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn test_ctx() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);
        ctx
    }

    #[test]
    fn vocal_touch_preserves_the_sheet_hit_and_yields_vertical_motion() {
        use crate::touch_test::{button, context, frame};

        let ctx = context();
        let rect = Rect::from_min_size(pos2(32.0, 220.0), vec2(320.0, 48.0));
        let id = Id::new("vocal-touch");
        let step = |events| frame(&ctx, events, |ui| {
            let mut out = Vec::new();
            vocal_slider(ui, id, rect, 0.5, 0, false, &mut out);
            assert_eq!(ctx.read_response(id).unwrap().rect, rect);
            (out, crate::is_control_drag(&ctx))
        });
        step(vec![]);
        let start = rect.center();
        let down = start + vec2(3.0, 72.0);
        for events in [button(start, true), vec![Event::PointerMoved(down)], button(down, false)] {
            let (out, claimed) = step(events);
            assert!(out.is_empty() && !claimed);
        }
        assert!(step(button(start, true)).0.is_empty());
        let right = start + vec2(100.0, 12.0);
        let (out, claimed) = step(vec![Event::PointerMoved(right)]);
        assert!(claimed && matches!(out.as_slice(), [Command::KaraokeSetVocal(v)] if *v > 0.7));
        let (out, _) = step(button(rect.right_center(), false));
        assert!(matches!(out.as_slice(), [Command::KaraokeSetVocal(v)] if *v == 1.0));
    }

    fn sample_track() -> nikgob_view::TrackRow {
        nikgob_view::TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    fn click_events(pos: Pos2, pressed: bool) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn magnetic_ticks_snap_at_five_percent_with_release_hysteresis() {
        assert_eq!(snap_vocal_value(f32::NAN, false), 0.0);
        assert_eq!(snap_vocal_value(-0.5, false), 0.0);
        assert_eq!(snap_vocal_value(1.5, true), 1.0);

        // Click-to-snap around every tick (0%, 20%, 50%, 100%).
        assert_eq!(snap_vocal_value(0.05, false), 0.0);
        assert_eq!(snap_vocal_value(0.15, false), 0.2);
        assert_eq!(snap_vocal_value(0.55, false), 0.5);
        assert_eq!(snap_vocal_value(0.95, false), 1.0);
        assert_eq!(snap_vocal_value(0.35, false), 0.35);

        // Drag capture at ±0.05 latches onto the tick.
        assert_eq!(
            snap_vocal_with_hysteresis(0.245, true, None),
            (0.2, Some(0.2))
        );
        assert_eq!(
            snap_vocal_with_hysteresis(0.455, true, None),
            (0.5, Some(0.5))
        );
        assert_eq!(
            snap_vocal_with_hysteresis(0.045, true, None),
            (0.0, Some(0.0))
        );
        assert_eq!(
            snap_vocal_with_hysteresis(0.955, true, None),
            (1.0, Some(1.0))
        );

        // Release hysteresis keeps the latch up to ±0.068, then releases smoothly.
        assert_eq!(
            snap_vocal_with_hysteresis(0.26, true, Some(0.2)),
            (0.2, Some(0.2))
        );
        assert_eq!(
            snap_vocal_with_hysteresis(0.565, true, Some(0.5)),
            (0.5, Some(0.5))
        );
        assert_eq!(
            snap_vocal_with_hysteresis(0.28, true, Some(0.2)),
            (0.28, None)
        );
        assert_eq!(snap_vocal_with_hysteresis(0.73, true, None), (0.73, None));
    }

    #[test]
    fn vocal_value_bubble_is_clamped_inside_content_bounds() {
        let bounds = Rect::from_min_size(pos2(6.0, 6.0), vec2(188.0, 88.0));
        let bubble = vocal_bubble_rect(bounds, -40.0, 4.0, vec2(48.0, 36.0), 1.0);
        assert!(bounds.contains(bubble.min));
        assert!(bounds.contains(bubble.max));

        let bubble = vocal_bubble_rect(bounds, 240.0, 150.0, vec2(48.0, 36.0), 0.4);
        assert!(bounds.contains(bubble.min));
        assert!(bounds.contains(bubble.max));
        assert!(bubble.top() >= bounds.top() && bubble.bottom() <= bounds.bottom());
    }

    #[test]
    fn pill_layout_has_generous_air_and_no_overlap_in_wide_and_compact_modes() {
        let wide_rect = Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(PILL_IDEAL_WIDTH_WIDE, PILL_HEIGHT_WIDE),
        );
        let wide = PillLayout::compute(wide_rect);
        assert!(!wide.compact);
        let slider = wide.slider.expect("wide slider");
        let pct = wide.pct.expect("wide pct");
        assert!(
            slider.width() >= 112.0,
            "wide slider width: {}",
            slider.width()
        );
        let handle_right_at_100 = slider.right() - SLIDER_HANDLE_INSET + 2.0;
        assert!(
            pct.left() - handle_right_at_100 >= 12.0,
            "100% thumb must have >= 12 dp air before % text: {}",
            pct.left() - handle_right_at_100
        );
        assert!(slider.left() - wide.mic.right() >= 10.0);
        assert!(wide.solo.left() - pct.right() >= 10.0);
        assert!(wide.close.left() - wide.solo.right() >= 6.0);
        assert!(wide.more.left() - wide.close.right() >= 6.0);

        let compact_rect = Rect::from_min_size(
            pos2(0.0, 0.0),
            vec2(PILL_MIN_WIDTH_COMPACT, PILL_HEIGHT_COMPACT),
        );
        let compact = PillLayout::compute(compact_rect);
        assert!(compact.compact);
        let c_slider = compact.slider.expect("compact slider");
        let c_pct = compact.pct.expect("compact pct");
        assert!(
            c_slider.width() >= 92.0,
            "compact slider width: {}",
            c_slider.width()
        );
        let c_handle_right = c_slider.right() - SLIDER_HANDLE_INSET + 2.0;
        assert!(
            c_pct.left() - c_handle_right >= 12.0,
            "compact 100% thumb air: {}",
            c_pct.left() - c_handle_right
        );
        assert!(compact.close.left() > compact.solo.right());
        assert!(compact.more.left() > compact.close.right());
    }

    #[test]
    fn mic_click_toggles_mute_and_remembers_last_non_full_vocal_level() {
        let ctx = Context::default();
        // Starting at 100% with no history mutes to 0%.
        assert_eq!(
            mic_click_command(&ctx, 1.0, false),
            Command::KaraokeSetVocal(0.0)
        );
        // From 0% restores 100% and remembers 0%.
        assert_eq!(
            mic_click_command(&ctx, 0.0, false),
            Command::KaraokeSetVocal(1.0)
        );
        assert_eq!(
            mic_click_command(&ctx, 1.0, false),
            Command::KaraokeSetVocal(0.0)
        );
        // From 20% restores 100% and remembers 20%.
        assert_eq!(
            mic_click_command(&ctx, 0.2, false),
            Command::KaraokeSetVocal(1.0)
        );
        assert_eq!(
            mic_click_command(&ctx, 1.0, false),
            Command::KaraokeSetVocal(0.2)
        );
        // While solo_vocal is active, clicking mic returns to normal mix.
        assert_eq!(
            mic_click_command(&ctx, 0.2, true),
            Command::KaraokeSetSolo(false)
        );
    }

    #[test]
    fn progressive_streaming_phase_info_reports_background_caching_percent() {
        let ready = KaraokePhase::Ready {
            model: StemModelUsed::RoFormer,
            fallback: None,
        };
        let ru = phase_info_line(Locale::Ru, &ready, Some(0.45), karaoke_in(Locale::Ru));
        assert!(
            ru.contains("Mel-Band RoFormer") && ru.contains("45%"),
            "{ru}"
        );
        let en = phase_info_line(Locale::En, &ready, Some(0.8), karaoke_in(Locale::En));
        assert!(
            en.contains("Mel-Band RoFormer") && en.contains("80%"),
            "{en}"
        );
        let done = phase_info_line(Locale::Ru, &ready, None, karaoke_in(Locale::Ru));
        assert_eq!(done, "Mel-Band RoFormer");
    }

    #[test]
    fn settings_request_is_one_shot() {
        let ctx = Context::default();
        assert!(!take_settings_request(&ctx));
        request_settings(&ctx);
        assert!(take_settings_request(&ctx));
        assert!(!take_settings_request(&ctx));
    }

    #[test]
    fn lyrics_control_is_hidden_when_off_and_shows_mic_only_when_pref_enabled() {
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 200.0));
        let slot = Rect::from_min_size(pos2(20.0, 40.0), vec2(480.0, OFF_BTN_SIZE));
        let mut t = 0.0;

        let mut step = |st: &ViewState, events: Vec<Event>| -> (usize, Vec<Command>) {
            t += 0.1;
            let mut cmds = Vec::new();
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let w = lyrics_control_width(ui, st, slot.width(), slot.width());
                    if w > 0.0 {
                        show_lyrics_control(
                            ui,
                            Rect::from_min_size(slot.min, vec2(w, OFF_BTN_SIZE)),
                            st,
                            &mut cmds,
                        );
                    }
                },
            );
            out.textures_delta.clear();
            (out.shapes.len(), cmds)
        };

        // Unavailable: nothing drawn even if show_button is true.
        let mut st = ViewState::default();
        st.prefs.karaoke_show_button = true;
        assert!(!lyrics_control_wants(&st));
        assert_eq!(step(&st, Vec::new()).0, 0);

        // Available, off, show_button = false: zero clutter.
        st.karaoke.available = true;
        st.prefs.karaoke_show_button = false;
        assert!(!lyrics_control_wants(&st));
        assert_eq!(step(&st, Vec::new()).0, 0);

        // Available, off, show_button = true: compact mic button toggles karaoke on.
        st.prefs.karaoke_show_button = true;
        assert!(lyrics_control_wants(&st));
        for _ in 0..8 {
            step(&st, Vec::new());
        }
        let (shapes, _) = step(&st, Vec::new());
        assert!(shapes > 0);
        let center = pos2(slot.left() + OFF_BTN_SIZE * 0.5, slot.center().y);
        step(&st, click_events(center, true));
        let (_, cmds) = step(&st, click_events(center, false));
        assert!(
            cmds.contains(&Command::KaraokeToggle),
            "expected KaraokeToggle, got {cmds:?}"
        );
    }

    #[test]
    fn active_pill_emits_mic_mute_vocal_solo_close_save_and_menu_commands() {
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 500.0));
        let slot = Rect::from_min_size(pos2(20.0, 80.0), vec2(520.0, PILL_HEIGHT_WIDE));
        let mut st = ViewState::default();
        st.karaoke.available = true;
        st.karaoke.active = true;
        st.karaoke.vocal_level = 0.2;
        st.karaoke.phase = KaraokePhase::Ready {
            model: StemModelUsed::RoFormer,
            fallback: None,
        };
        st.karaoke.streaming_progress = Some(0.55);
        st.karaoke.next = KaraokeNext::Ready;

        let mut t = 0.0;
        let mut run = |st: &ViewState, events: Vec<Event>| -> (Vec<Command>, Option<Vec<Rect>>) {
            t += 0.1;
            let mut cmds = Vec::new();
            let mut menu_items = None;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let w = lyrics_control_width(ui, st, slot.width(), slot.width());
                    show_lyrics_control(
                        ui,
                        Rect::from_min_size(slot.min, vec2(w, PILL_HEIGHT_WIDE)),
                        st,
                        &mut cmds,
                    );
                    menu_items = Menu::item_rects(ui.ctx(), "karaoke-pill-menu");
                },
            );
            out.textures_delta.clear();
            (cmds, menu_items)
        };

        // Settle expanding pill spring.
        for _ in 0..16 {
            run(&st, Vec::new());
        }
        let pill_rect =
            Rect::from_min_size(slot.min, vec2(PILL_IDEAL_WIDTH_WIDE, PILL_HEIGHT_WIDE));
        let layout = PillLayout::compute(pill_rect);

        // 1) Click left mic icon at 20% -> restores 100% (does NOT close karaoke!).
        run(&st, click_events(layout.mic.center(), true));
        let (cmds, _) = run(&st, click_events(layout.mic.center(), false));
        assert!(
            cmds.contains(&Command::KaraokeSetVocal(1.0)),
            "mic click should restore 100% vocals: {cmds:?}"
        );
        assert!(
            !cmds.contains(&Command::KaraokeOff),
            "mic click must never close karaoke: {cmds:?}"
        );
        st.karaoke.vocal_level = 1.0;
        run(&st, Vec::new());
        run(&st, click_events(layout.mic.center(), true));
        let (cmds, _) = run(&st, click_events(layout.mic.center(), false));
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Command::KaraokeSetVocal(v) if (*v - 0.2).abs() < 1e-4)),
            "second mic click should restore remembered 20%: {cmds:?}"
        );

        // 2) Click solo-vocal button.
        run(&st, click_events(layout.solo.center(), true));
        let (cmds, _) = run(&st, click_events(layout.solo.center(), false));
        assert!(
            cmds.contains(&Command::KaraokeSetSolo(true)),
            "solo click: {cmds:?}"
        );

        // 3) Click slider near 50% tick.
        let slider = layout.slider.expect("slider rect");
        let tick50 = pos2(
            slider.left()
                + SLIDER_HANDLE_INSET
                + 0.52 * (slider.width() - 2.0 * SLIDER_HANDLE_INSET),
            slider.center().y,
        );
        run(&st, click_events(tick50, true));
        let (cmds, _) = run(&st, click_events(tick50, false));
        assert!(
            cmds.iter()
                .any(|c| matches!(c, Command::KaraokeSetVocal(v) if (*v - 0.5).abs() < 1e-4)),
            "slider click snaps to 50%: {cmds:?}"
        );

        // 4) Click explicit `×` close button -> emits KaraokeOff.
        run(&st, click_events(layout.close.center(), true));
        let (cmds, _) = run(&st, click_events(layout.close.center(), false));
        assert!(
            cmds.contains(&Command::KaraokeOff),
            "explicit close click: {cmds:?}"
        );

        // 5) Open `⋮` pill menu: 2 scopes + off + settings = 4 items.
        run(&st, click_events(layout.more.center(), true));
        run(&st, click_events(layout.more.center(), false));
        let mut items = None;
        for _ in 0..10 {
            items = run(&st, Vec::new()).1;
        }
        let items = items.expect("pill menu open");
        assert_eq!(items.len(), 4, "2 scopes + off + settings");

        // Click «Настройки караоке…» (item 3).
        run(&st, click_events(items[3].center(), true));
        run(&st, click_events(items[3].center(), false));
        assert!(
            take_settings_request(&ctx),
            "settings item should request Karaoke settings"
        );

        // Error state: explicit close `×` dismisses via KaraokeOff.
        st.karaoke.phase = KaraokePhase::Error("separation failed".into());
        for _ in 0..12 {
            run(&st, Vec::new());
        }
        let err_close = pos2(slot.left() + ERROR_PILL_WIDTH - 20.0, slot.center().y);
        run(&st, click_events(err_close, true));
        let (cmds, _) = run(&st, click_events(err_close, false));
        assert!(
            cmds.contains(&Command::KaraokeOff),
            "error dismiss: {cmds:?}"
        );
    }

    #[test]
    fn popover_opens_and_dismisses_on_outside_click_or_escape() {
        let ctx = test_ctx();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 600.0));
        let mut st = ViewState::default();
        st.player.current = Some(sample_track());
        st.karaoke.available = true;
        st.karaoke.active = true;
        st.karaoke.streaming_progress = Some(0.4);
        st.karaoke.phase = KaraokePhase::Ready {
            model: StemModelUsed::KimVocal2,
            fallback: Some(StemFallbackReason::LowVram),
        };

        let anchor = Rect::from_min_size(pos2(340.0, 520.0), vec2(80.0, PILL_HEIGHT_COMPACT));
        let mut t = 0.0;
        let mut step = |events: Vec<Event>| -> (bool, Vec<Command>) {
            t += 0.1;
            let mut cmds = Vec::new();
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |_ui| overlays(&ctx, &st, &mut cmds),
            );
            out.textures_delta.clear();
            let open = ctx
                .data(|d| d.get_temp::<PopoverState>(Id::new(POPOVER_STATE)))
                .is_some_and(|p| p.open);
            (open, cmds)
        };

        // Open and verify Escape dismisses cleanly.
        toggle_popover(&ctx, anchor);
        assert!(step(Vec::new()).0);
        let esc = Event::Key {
            key: Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        };
        assert!(!step(vec![esc]).0, "Escape must dismiss popover");

        // Re-open and verify press outside (including directly above) dismisses cleanly.
        toggle_popover(&ctx, anchor);
        assert!(step(Vec::new()).0);
        assert!(step(Vec::new()).0);
        assert!(
            !step(click_events(pos2(10.0, 10.0), true)).0,
            "outside press must dismiss popover"
        );
    }

    #[test]
    fn downloading_model_phase_reports_download_progress_not_separation() {
        for loc in Locale::ALL {
            let k = karaoke_in(loc);
            let p0 = KaraokePhase::DownloadingModel { progress: 0.0 };
            let line0 = phase_info_line(loc, &p0, None, k);
            assert_eq!(line0, k.status_downloading);
            assert!(!line0.contains(k.status_separating));

            let p42 = KaraokePhase::DownloadingModel { progress: 0.42 };
            let line42 = phase_info_line(loc, &p42, None, k);
            assert!(line42.contains("42%"), "{line42}");
            assert!(line42.contains(k.status_downloading), "{line42}");
            assert!(!line42.contains(k.status_separating), "{line42}");
        }
    }

    #[test]
    fn popover_fits_narrow_and_short_viewports_without_clipping() {
        let ctx = test_ctx();
        let mut st = ViewState::default();
        st.prefs.language = nikgob_core::i18n::LangPref::Ru;
        st.player.current = Some(sample_track());
        st.karaoke.available = true;
        st.karaoke.active = true;
        st.karaoke.phase = KaraokePhase::DownloadingModel { progress: 0.42 };

        let mut t = 0.0;
        let mut render = |size: egui::Vec2, st: &ViewState| {
            let screen = Rect::from_min_size(Pos2::ZERO, size);
            let anchor = Rect::from_min_size(pos2(size.x * 0.5 - 30.0, size.y - 36.0), vec2(60.0, 28.0));
            if !is_popover_open(&ctx) {
                toggle_popover(&ctx, anchor);
            }
            // Run two passes so a freshly created `egui::Area` finishes its
            // invisible first-frame sizing pass and paints all controls.
            let mut shapes = Vec::new();
            for _ in 0..2 {
                t += 0.1;
                let mut cmds = Vec::new();
                let mut out = ctx.run_ui(
                    RawInput {
                        screen_rect: Some(screen),
                        time: Some(t),
                        ..Default::default()
                    },
                    |_ui| overlays(&ctx, st, &mut cmds),
                );
                out.textures_delta.clear();
                shapes = out.shapes;
            }
            shapes
        };

        // Narrow 256x400 viewport in Russian: footer and content stay inside screen bounds.
        let narrow = render(vec2(256.0, 400.0), &st);
        let off_rect = narrow.iter().find_map(|s| {
            let egui::Shape::Text(txt) = &s.shape else { return None };
            (txt.galley.text() == turn_off_short(Locale::Ru))
                .then(|| txt.galley.rect.translate(txt.pos.to_vec2()))
        });
        let off_rect = off_rect.expect("Turn off button rendered");
        assert!(off_rect.right() <= 256.0 && off_rect.bottom() <= 400.0, "{off_rect:?}");

        // Short 600x200 viewport with long error message: Turn off button stays inside viewport.
        st.karaoke.phase = KaraokePhase::Error(
            "Very long error message repeating several times to verify vertical scrolling above footer buttons without clipping or overlap ".repeat(4),
        );
        let short_err = render(vec2(600.0, 200.0), &st);
        let err_off = short_err.iter().find_map(|s| {
            let egui::Shape::Text(txt) = &s.shape else { return None };
            (txt.galley.text() == turn_off_short(Locale::Ru))
                .then(|| txt.galley.rect.translate(txt.pos.to_vec2()))
        });
        let err_off = err_off.expect("Error Turn off button rendered on short viewport");
        assert!(
            err_off.right() <= 600.0 && err_off.bottom() <= 200.0,
            "{err_off:?}"
        );
    }

    #[test]
    fn bar_chip_width_is_zero_when_off_and_error_popover_retries() {
        let ctx = test_ctx();
        let mut st = ViewState::default();
        st.player.current = Some(sample_track());
        st.karaoke.available = true;
        st.karaoke.active = false;
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(600.0, 400.0));
        let mut off_w = -1.0;
        let mut out = ctx.run_ui(RawInput { screen_rect: Some(screen), time: Some(0.1), ..Default::default() }, |ui| {
            off_w = bar_chip_width(ui, &st, "bar-test", false);
        });
        out.textures_delta.clear();
        assert_eq!(off_w, 0.0);

        st.karaoke.active = true;
        st.karaoke.phase = KaraokePhase::Error("boom".into());
        let mut on_w = 0.0;
        let anchor = Rect::from_min_size(pos2(260.0, 340.0), vec2(72.0, 36.0));
        toggle_popover(&ctx, anchor);
        let mut t = 0.2;
        let mut retry_center = None;
        for _ in 0..2 {
            t += 0.1;
            let mut cmds = Vec::new();
            let mut out = ctx.run_ui(
                RawInput { screen_rect: Some(screen), time: Some(t), ..Default::default() },
                |ui| {
                    on_w = bar_chip_width(ui, &st, "bar-test", false);
                    overlays(&ctx, &st, &mut cmds);
                },
            );
            out.textures_delta.clear();
            retry_center = out.shapes.iter().find_map(|s| {
                let egui::Shape::Text(txt) = &s.shape else { return None };
                (txt.galley.text() == karaoke_in(Locale::Ru).retry)
                    .then(|| txt.galley.rect.translate(txt.pos.to_vec2()).center())
            });
        }
        assert!(on_w > 40.0, "expected active chip width > 40, got {on_w}");
        let pos = retry_center.expect("Retry button rendered in error popover");

        let mut cmds = Vec::new();
        for pressed in [true, false] {
            t += 0.05;
            let mut out = ctx.run_ui(
                RawInput {
                    screen_rect: Some(screen),
                    time: Some(t),
                    events: vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                    ..Default::default()
                },
                |_ui| overlays(&ctx, &st, &mut cmds),
            );
            out.textures_delta.clear();
        }
        assert!(
            cmds.contains(&Command::KaraokeRetryCurrent),
            "expected KaraokeRetryCurrent in {cmds:?}"
        );
    }
}
