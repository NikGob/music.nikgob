//! Scroll edge effects: where content scrolls under a floating bar it
//! dissolves, blurring progressively and fading into the window's surface,
//! so the bar's labels never sit on busy content. Not decoration: one per
//! edge that has floating UI over it, nothing where nothing floats.

use egui::{Color32, Painter, Rect};

use super::{fallback, gpu};
use crate::Theme;

/// Which edge of the band touches the floating bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EdgeSide {
    Top,
    Bottom,
}

/// How much of the surface the content turns into across the lower band:
/// Liquid Glass stays light behind its floating capsules so album artwork
/// refracts crisply, while `top_cap_px` cleanly seals the open gap above them.
const AMOUNT: f32 = 0.72;
const LIQUID_AMOUNT: f32 = 0.24;

/// Paints the effect over `band`, the strip of content under a floating
/// bar, dissolving into `surface` towards `side`. Paint it after the
/// content and before the bar.
pub fn scroll_edge(painter: &Painter, band: Rect, side: EdgeSide, surface: Color32) {
    scroll_edge_strength(painter, band, side, surface, 1.0, 0.0);
}

/// Scroll-gated scroll edge effect with an optional `top_cap_px` outer gap cap
/// (logical points) ramping smoothly up to `0.95 * strength`. Skips all work
/// when `strength <= 0.001`.
pub fn scroll_edge_strength(
    painter: &Painter,
    band: Rect,
    side: EdgeSide,
    surface: Color32,
    strength: f32,
    top_cap_px: f32,
) {
    let strength = strength.clamp(0.0, 1.0);
    if !band.is_positive() || strength <= 0.001 {
        return;
    }
    let ctx = painter.ctx();
    let look = Theme::get(ctx).glass;
    let opacity = painter.opacity() * strength;
    if opacity <= 0.001 {
        return;
    }
    let amount = if look.is_some_and(super::GlassLook::liquid) { LIQUID_AMOUNT } else { AMOUNT };
    let top = side == EdgeSide::Top;
    let cap = if top { top_cap_px.max(0.0) } else { 0.0 };
    if look.is_some_and(|g| !g.reduce_transparency) && gpu::usable(ctx) {
        gpu::edge_with_cap(painter, band, top, surface, amount, opacity, cap);
    } else {
        fallback::edge(painter, band, top, surface, (amount + 0.15).min(1.0), opacity, cap);
    }
}
