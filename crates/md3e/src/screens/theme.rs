//! Colour scheme animation and the scheme helpers of the screens.

use std::collections::HashMap;

use nikgob_motion::Spring;
use nikgob_view::ThemeMode;

use super::*;
use crate::{ColorScheme, Contrast, SchemeVariant};

pub(super) type SchemeKey = (u32, bool, SchemeVariant, Contrast);

/// «Моя волна» (or a card started as one) is what the queue plays.
pub(crate) fn wave_plays(state: &nikgob_view::ViewState) -> bool {
    state.queue.radio.as_ref().is_some_and(|r| r.wave.is_some())
}

/// Where [`Md3eUi`] keeps the seed the scheme is made from.
pub(crate) fn scheme_seed_id() -> egui::Id {
    egui::Id::new("md3e-scheme-seed")
}

/// Dark or light, the scheme variant and the contrast `prefs` ask for.
pub(crate) fn theme_key(ctx: &Context, prefs: &nikgob_view::Prefs) -> (bool, SchemeVariant, Contrast) {
    let dark = match prefs.theme {
        ThemeMode::Dark => true,
        ThemeMode::Light => false,
        ThemeMode::System => ctx.system_theme() != Some(egui::Theme::Light),
    };
    let variant = match prefs.scheme_variant {
        1 => SchemeVariant::TonalSpot,
        2 => SchemeVariant::Vibrant,
        3 => SchemeVariant::Expressive,
        4 => SchemeVariant::Fidelity,
        5 => SchemeVariant::Monochrome,
        6 => SchemeVariant::Neutral,
        _ => SchemeVariant::Content,
    };
    let contrast = match prefs.contrast {
        1 => Contrast::Medium,
        2 => Contrast::High,
        _ => Contrast::Standard,
    };
    (dark, variant, contrast)
}

/// How many schemes [`SchemeAnim`] keeps made (one per cover seen lately).
const SCHEME_CACHE: usize = 64;

/// Animates the whole scheme from one palette to the next (slow effects).
pub(super) struct SchemeAnim {
    key: Option<SchemeKey>,
    from: ColorScheme,
    to: ColorScheme,
    k: Animated<f32>,
    /// The fade only changes the seed (another cover): text and outline
    /// roles take the new colours at once, so the text laid out in them
    /// is not laid out again on every frame of the fade.
    text_at_once: bool,
    cache: HashMap<SchemeKey, ColorScheme>,
}

impl Default for SchemeAnim {
    fn default() -> Self {
        let base = ColorScheme::baseline(true);
        Self {
            key: None,
            from: base,
            to: base,
            k: Animated::new(1.0, crate::tokens::Motion::expressive().slow_effects)
                .with_threshold(0.001),
            text_at_once: false,
            cache: HashMap::new(),
        }
    }
}

impl SchemeAnim {
    /// The scheme of `key`, made once and kept (the oldest let go past
    /// [`SCHEME_CACHE`]).
    fn scheme_of(&mut self, key: SchemeKey) -> ColorScheme {
        if let Some(s) = self.cache.get(&key) {
            return *s;
        }
        if self.cache.len() >= SCHEME_CACHE {
            // Any but the ones on screen: the cache only saves work.
            let keep = [self.key];
            if let Some(old) = self.cache.keys().find(|k| !keep.contains(&Some(**k))).copied() {
                self.cache.remove(&old);
            }
        }
        let s = ColorScheme::from_seed(key.0, key.2, key.1, key.3);
        self.cache.insert(key, s);
        s
    }

    /// Makes the scheme of `key` ahead (the next track's cover), so the
    /// frame its track starts on does not.
    pub(super) fn prewarm(&mut self, key: SchemeKey) {
        if self.key.is_some() && !self.cache.contains_key(&key) {
            let _ = self.scheme_of(key);
        }
    }

    pub(super) fn frame(&mut self, ctx: &Context, key: SchemeKey, spring: Spring) -> ColorScheme {
        let t = anim::now(ctx);
        if self.key != Some(key) {
            let current = self.value(t);
            let to = self.scheme_of(key);
            match self.key {
                None => {
                    self.from = to;
                    self.k.snap(1.0);
                    self.text_at_once = false;
                }
                Some(old) => {
                    self.from = current;
                    self.k.snap(0.0);
                    self.k.animate_to(1.0, spring, t);
                    // Light and dark (or another variant, another contrast)
                    // fade whole: text keeps its contrast on the way.
                    self.text_at_once = (old.1, old.2, old.3) == (key.1, key.2, key.3);
                }
            }
            self.to = to;
            self.key = Some(key);
        }
        let scheme = self.value(t);
        if !self.k.is_settled(t) {
            if scheme == self.to {
                // Every quantized 8-bit Color32 role has already converged;
                // snap the spring to skip ~0.2 s of invisible tail repaints.
                self.k.snap(1.0);
            } else {
                ctx.request_repaint();
            }
        }
        scheme
    }

    /// The scheme at `t` of the fade.
    fn value(&self, t: f64) -> ColorScheme {
        let k = self.k.value(t).clamp(0.0, 1.0);
        let s = ColorScheme::lerp(&self.from, &self.to, k);
        if self.text_at_once && k < 1.0 { text_roles_of(s, &self.to) } else { s }
    }
}

/// `s` with the text and outline roles of `to`.
pub(super) fn text_roles_of(mut s: ColorScheme, to: &ColorScheme) -> ColorScheme {
    s.on_primary = to.on_primary;
    s.on_primary_container = to.on_primary_container;
    s.on_secondary = to.on_secondary;
    s.on_secondary_container = to.on_secondary_container;
    s.on_tertiary = to.on_tertiary;
    s.on_tertiary_container = to.on_tertiary_container;
    s.on_error = to.on_error;
    s.on_error_container = to.on_error_container;
    s.on_surface = to.on_surface;
    s.on_surface_variant = to.on_surface_variant;
    s.outline = to.outline;
    s.outline_variant = to.outline_variant;
    s.inverse_on_surface = to.inverse_on_surface;
    s.on_primary_fixed = to.on_primary_fixed;
    s.on_primary_fixed_variant = to.on_primary_fixed_variant;
    s.on_secondary_fixed = to.on_secondary_fixed;
    s.on_secondary_fixed_variant = to.on_secondary_fixed_variant;
    s.on_tertiary_fixed = to.on_tertiary_fixed;
    s.on_tertiary_fixed_variant = to.on_tertiary_fixed_variant;
    s
}

/// The spring Now Playing opens and closes on (`Prefs::np_motion`):
/// smooth, lively (a quick one with a little bounce) or fast.
pub(crate) fn np_spring(motion: u8) -> nikgob_motion::Spring {
    match motion {
        0 => nikgob_motion::Spring::new(0.85, 220.0),
        2 => nikgob_motion::Spring::new(0.9, 1000.0),
        _ => nikgob_motion::Spring::new(0.72, 520.0),
    }
}

/// Pages mini mode shows in place of Now Playing: settings, and the artist
/// opened from the player, «Карта сети».
pub(super) fn compact_page(route: &Route) -> bool {
    matches!(route, Route::Settings | Route::Artist(_) | Route::Devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_fade_keeps_text_roles_stable_while_surfaces_animate() {
        let ctx = Context::default();
        let mut anim = SchemeAnim::default();
        let spring = crate::tokens::Motion::expressive().slow_effects;
        let k1 = (0xFF33_66CC, true, SchemeVariant::Content, Contrast::Standard);
        let k2 = (0xFFCC_6633, true, SchemeVariant::Content, Contrast::Standard);
        let target = ColorScheme::from_seed(k2.0, k2.2, k2.1, k2.3);

        let mut out = ctx.run_ui(egui::RawInput { time: Some(0.0), ..Default::default() }, |root| {
            let _ = anim.frame(root.ctx(), k1, spring);
        });
        out.textures_delta.clear();
        let mut seen = Vec::new();
        for step in 1..=6 {
            let mut cur = target;
            let mut out = ctx.run_ui(egui::RawInput { time: Some(f64::from(step) * 0.03), ..Default::default() }, |root| {
                cur = anim.frame(root.ctx(), k2, spring);
            });
            out.textures_delta.clear();
            seen.push(cur);
        }
        for s in &seen {
            assert_eq!(s.on_surface, target.on_surface);
            assert_eq!(s.on_surface_variant, target.on_surface_variant);
            assert_eq!(s.on_primary, target.on_primary);
        }
        // Background surfaces still animate smoothly (not snapped immediately on frame 1).
        assert_ne!(seen[0].surface_container, target.surface_container);
    }

    #[test]
    fn dark_light_switch_still_interpolates_text_roles() {
        let ctx = Context::default();
        let mut anim = SchemeAnim::default();
        let spring = crate::tokens::Motion::expressive().slow_effects;
        let dark = (0xFF33_66CC, true, SchemeVariant::Content, Contrast::Standard);
        let light = (0xFF33_66CC, false, SchemeVariant::Content, Contrast::Standard);
        let target = ColorScheme::from_seed(light.0, light.2, light.1, light.3);

        let mut out = ctx.run_ui(egui::RawInput { time: Some(0.0), ..Default::default() }, |root| {
            let _ = anim.frame(root.ctx(), dark, spring);
        });
        out.textures_delta.clear();
        let mut mid = target;
        let mut out = ctx.run_ui(egui::RawInput { time: Some(0.05), ..Default::default() }, |root| {
            mid = anim.frame(root.ctx(), light, spring);
        });
        out.textures_delta.clear();
        assert_ne!(mid.on_surface, target.on_surface);
    }
}
