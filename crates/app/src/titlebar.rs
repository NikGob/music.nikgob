//! The window's title bar in the interface colours, so the window reads as
//! one surface with no system-coloured strip on top.
//!
//! The caption stays the system's own (drag, double-click to maximize,
//! resize edges, Snap Layouts on the maximize button, the system menu all
//! keep working); on Windows 11 it is painted through winit's safe DWM
//! wrappers: background in the theme's `surface`, title in `on-surface`,
//! light or dark caption buttons to match. It follows theme switches and
//! the cover-coloured scheme as it animates. Older Windows ignore the
//! colours and keep a dark or light caption.

use std::time::{Duration, Instant};

use egui::{Color32, Context, SystemTheme, ViewportCommand};
use nikgob_view::ThemeMode;

/// While the colours fade (another cover's scheme), the caption takes
/// them at most this often: each change is a call into DWM and a repaint
/// of the frame outside the app's own drawing.
const FADE_STEP: Duration = Duration::from_millis(70);

/// The caption's background, text, buttons' theme, and whether the
/// interface is dark.
type Caption = (Color32, Color32, Option<bool>, bool);

#[derive(Default)]
pub struct TitleBar {
    /// What was last applied.
    applied: Option<Caption>,
    /// When colours were last applied.
    at: Option<Instant>,
}

/// The caption buttons' theme for the app's theme setting: forced when the
/// app forces one, left to the system when the app follows it (forcing it
/// would stop the window from hearing the system switch).
fn caption_theme(mode: ThemeMode) -> Option<bool> {
    match mode {
        ThemeMode::Dark => Some(true),
        ThemeMode::Light => Some(false),
        ThemeMode::System => None,
    }
}

/// Whether a change of the caption from `applied` to `want` goes in now:
/// the first, a switch of light and dark, or a colour step once
/// [`FADE_STEP`] has passed since the last (`since`).
fn due(applied: Option<Caption>, want: Caption, since: Option<Duration>) -> bool {
    match applied {
        None => true,
        Some(a) if a == want => false,
        Some(a) if a.2 != want.2 || a.3 != want.3 => true,
        Some(_) => since.is_none_or(|d| d >= FADE_STEP),
    }
}

impl TitleBar {
    /// Call once per frame, after the interface installed this frame's
    /// theme (and with no lock of the view state held: it calls into DWM).
    pub fn sync(&mut self, ctx: &Context, frame: &eframe::Frame, mode: ThemeMode) {
        let theme = nikgob_md3e::Theme::get(ctx);
        let want = (theme.scheme.surface, theme.scheme.on_surface, caption_theme(mode), theme.dark);
        if self.applied == Some(want) {
            return;
        }
        let since = self.at.map(|t| t.elapsed());
        if !due(self.applied, want, since) {
            // The last step of the fade still comes, once it is due.
            let left = FADE_STEP.saturating_sub(since.unwrap_or_default());
            ctx.request_repaint_after(left);
            return;
        }
        let first = self.applied.is_none();
        if first || self.applied.is_some_and(|a| a.2 != want.2) {
            ctx.send_viewport_cmd(ViewportCommand::SetTheme(match want.2 {
                Some(true) => SystemTheme::Dark,
                Some(false) => SystemTheme::Light,
                None => SystemTheme::SystemDefault,
            }));
        }
        if paint(frame, want.0, want.1) {
            self.applied = Some(want);
            self.at = Some(Instant::now());
        }
    }
}

#[cfg(windows)]
fn paint(frame: &eframe::Frame, bg: Color32, fg: Color32) -> bool {
    use winit::platform::windows::{Color, WindowExtWindows};
    let Some(window) = frame.winit_window() else {
        return false;
    };
    let c = |c: Color32| Color::from_rgb(c.r(), c.g(), c.b());
    window.set_title_background_color(Some(c(bg)));
    window.set_title_text_color(c(fg));
    true
}

#[cfg(not(windows))]
fn paint(_frame: &eframe::Frame, _bg: Color32, _fg: Color32) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caption_buttons_follow_the_system_only_when_the_app_does() {
        assert_eq!(caption_theme(ThemeMode::Dark), Some(true));
        assert_eq!(caption_theme(ThemeMode::Light), Some(false));
        assert_eq!(caption_theme(ThemeMode::System), None);
    }

    #[test]
    fn a_fade_reaches_the_caption_in_steps_and_theme_switches_at_once() {
        let a = (Color32::BLACK, Color32::WHITE, Some(true), true);
        let fading = (Color32::from_gray(10), Color32::WHITE, Some(true), true);
        assert!(due(None, a, None), "the first");
        assert!(!due(Some(a), a, Some(Duration::ZERO)), "nothing changed");
        assert!(!due(Some(a), fading, Some(Duration::from_millis(10))), "a step too soon");
        assert!(due(Some(a), fading, Some(FADE_STEP)), "a step once due");
        let light = (Color32::WHITE, Color32::BLACK, Some(false), false);
        assert!(due(Some(a), light, Some(Duration::ZERO)), "light and dark at once");
        let system_light = (Color32::WHITE, Color32::BLACK, None, false);
        let system_dark = (Color32::BLACK, Color32::WHITE, None, true);
        assert!(due(Some(system_dark), system_light, Some(Duration::ZERO)), "the system's switch at once");
    }
}
