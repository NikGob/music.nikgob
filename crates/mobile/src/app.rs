//! Shared [`eframe::App`] shell for the native phone app (Android and
//! lightweight desktop hosts).
//!
//! Connects [`PhoneHost`], [`SystemBridge`] and [`MobileUi`], deduplicating
//! every OS UI state transition (soft keyboard, status-bar icon tint, screen
//! wake lock, predictive back) so platform hooks are only called when a value
//! actually changes.

use std::sync::Arc;

use nikgob_view::Command;

use crate::host::PhoneHost;
use crate::{FrameOut, MobileEnv, MobileUi};

/// Platform-specific UI hooks mirrored from Rust to the host OS shell.
/// Every boolean callback is deduplicated by [`MobileApp`] and fires only on
/// transitions.
pub trait PlatformHooks {
    fn on_wants_keyboard(&mut self, _wants: bool) {}
    fn on_light_status_bar(&mut self, _light: bool) {}
    fn on_keep_screen_on(&mut self, _keep: bool) {}
    fn on_can_go_back(&mut self, _can: bool) {}
    /// Called when the user pressed Back on root Главная with nothing open.
    /// On Android, call `moveTaskToBack(true)` so audio keeps playing.
    fn on_back_unhandled(&mut self) {}
    /// Copies `text` to the system clipboard.
    fn on_copy_text(&mut self, ctx: &egui::Context, text: &str) {
        ctx.copy_text(text.to_owned());
    }
    /// Opens an external HTTP(S) URL in the platform browser / Custom Tab.
    fn on_open_url(&mut self, ctx: &egui::Context, url: &str) {
        ctx.open_url(egui::OpenUrl::new_tab(url));
    }
    /// Installs a verified downloaded update package or opens its fallback release URL.
    fn on_install_update(&mut self, _req: &nikgob_view::InstallUpdateRequest) {}
}

/// Default no-op hooks for hosts that need no custom OS integration.
#[derive(Default)]
pub struct NoopHooks;

impl PlatformHooks for NoopHooks {}

/// Complete [`eframe::App`] driving [`MobileUi`] over a [`PhoneHost`].
pub struct MobileApp<H: PlatformHooks = NoopHooks> {
    host: Arc<PhoneHost>,
    ui: MobileUi,
    hooks: H,
    commands: Vec<Command>,
    copied_id: u64,
    install_update_id: u64,
    last_keyboard: Option<bool>,
    last_light_bar: Option<bool>,
    last_keep_screen: Option<bool>,
    last_can_back: Option<bool>,
    was_foreground: bool,
    clear_hover_next: bool,
    cjk_track: Option<nikgob_view::TrackId>,
    cjk_lyrics: (Option<nikgob_view::TrackId>, usize),
    cjk_home_checked: bool,
    clear: [f32; 4],
}

impl<H: PlatformHooks> MobileApp<H> {
    pub fn new(host: Arc<PhoneHost>, hooks: H) -> Self {
        Self {
            host,
            ui: MobileUi::new(),
            hooks,
            commands: Vec::new(),
            copied_id: 0,
            install_update_id: 0,
            last_keyboard: None,
            last_light_bar: None,
            last_keep_screen: None,
            last_can_back: None,
            was_foreground: true,
            clear_hover_next: false,
            cjk_track: None,
            cjk_lyrics: (None, 0),
            cjk_home_checked: false,
            clear: nikgob_md3e::ColorScheme::baseline(true)
                .surface
                .to_normalized_gamma_f32(),
        }
    }

    fn sync_hooks(&mut self, out: FrameOut) {
        if self.last_keyboard != Some(out.wants_keyboard) {
            self.last_keyboard = Some(out.wants_keyboard);
            self.hooks.on_wants_keyboard(out.wants_keyboard);
        }
        if self.last_light_bar != Some(out.light_status_bar) {
            self.last_light_bar = Some(out.light_status_bar);
            self.hooks.on_light_status_bar(out.light_status_bar);
        }
        if self.last_keep_screen != Some(out.keep_screen_on) {
            self.last_keep_screen = Some(out.keep_screen_on);
            self.hooks.on_keep_screen_on(out.keep_screen_on);
        }
        if self.last_can_back != Some(out.can_go_back) {
            self.last_can_back = Some(out.can_go_back);
            self.hooks.on_can_go_back(out.can_go_back);
        }
        if out.back_unhandled {
            self.hooks.on_back_unhandled();
        }
    }
}

impl<H: PlatformHooks> eframe::App for MobileApp<H> {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        self.clear
    }

    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // Keep the glyph atlas within mobile GLES texture limits.
        raw_input.max_texture_side = Some(raw_input.max_texture_side.unwrap_or(4096).min(4096));
        let has_active_pointer = raw_input.events.iter().any(|ev| {
            matches!(
                ev,
                egui::Event::PointerButton { pressed: true, .. }
                    | egui::Event::PointerMoved(_)
                    | egui::Event::Touch {
                        phase: egui::TouchPhase::Start | egui::TouchPhase::Move,
                        ..
                    }
            )
        });
        if self.clear_hover_next && !has_active_pointer {
            raw_input.events.push(egui::Event::PointerGone);
            self.clear_hover_next = false;
        }
        let released = raw_input.events.iter().any(|ev| {
            matches!(
                ev,
                egui::Event::PointerButton { pressed: false, .. }
                    | egui::Event::Touch {
                        phase: egui::TouchPhase::End | egui::TouchPhase::Cancel,
                        ..
                    }
            )
        });
        if released {
            self.clear_hover_next = true;
        } else if has_active_pointer {
            self.clear_hover_next = false;
        }
        let fg = self.host.bridge.is_foreground();
        if !fg && self.was_foreground {
            // System gesture / Recents / focus loss: release any in-flight pointer
            // state cleanly so drags and sheets never stay frozen mid-air.
            raw_input.events.push(egui::Event::PointerGone);
            self.clear_hover_next = false;
        }
        self.was_foreground = fg;
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let ev = self.host.bridge.take_ui_events();
        if ev.trim_memory {
            self.host.trim_memory(Some(&ctx));
        }
        let (bass, bands) = if ev.foreground {
            self.host.levels()
        } else {
            (0.0, Vec::new())
        };
        let env = MobileEnv {
            insets: ev.insets,
            back_pressed: ev.back_pressed,
            bass,
            bands,
            reduced_motion: ev.reduced_motion,
            desktop_mouse: false,
        };

        let (frame_out, clip_text, install_req) = {
            let state = self.host.runtime.state();
            if !crate::fonts::cjk_requested() {
                let cur_id = state.player.current.as_ref().map(|t| t.id);
                if cur_id != self.cjk_track {
                    self.cjk_track = cur_id;
                    if let Some(t) = &state.player.current {
                        crate::fonts::ensure_cjk_for_text(&ctx, &t.title);
                        crate::fonts::ensure_cjk_for_text(&ctx, &t.artist);
                        if let Some(album) = &t.album {
                            crate::fonts::ensure_cjk_for_text(&ctx, album);
                        }
                    }
                }
                let lyr_key = (state.lyrics.track, state.lyrics.lines.len());
                if lyr_key != self.cjk_lyrics {
                    self.cjk_lyrics = lyr_key;
                    if let Some(plain) = &state.lyrics.plain {
                        crate::fonts::ensure_cjk_for_text(&ctx, plain);
                    }
                    for line in &state.lyrics.lines {
                        if crate::fonts::cjk_requested() {
                            break;
                        }
                        crate::fonts::ensure_cjk_for_text(&ctx, &line.text);
                    }
                }
                if !self.cjk_home_checked && !state.home.lanes.is_empty() {
                    self.cjk_home_checked = true;
                    for lane in &state.home.lanes {
                        if crate::fonts::cjk_requested() {
                            break;
                        }
                        crate::fonts::ensure_cjk_for_text(&ctx, &lane.title);
                    }
                }
            }
            if !ev.foreground {
                self.ui.cancel_gestures(&ctx, &state);
            }
            let out = self.ui.frame_out(ui, &env, &state, &mut self.commands);
            let clip = state
                .clipboard
                .as_ref()
                .filter(|c| c.id != self.copied_id)
                .map(|c| (c.id, c.text.clone()));
            let install = state
                .install_update
                .as_ref()
                .filter(|r| r.id != self.install_update_id)
                .cloned();
            (out, clip, install)
        };

        self.clear = nikgob_md3e::Theme::get(&ctx)
            .scheme
            .surface
            .to_normalized_gamma_f32();

        if !self.commands.is_empty() {
            self.host.runtime.send_all(self.commands.drain(..));
        }
        if let Some((id, text)) = clip_text {
            self.copied_id = id;
            self.hooks.on_copy_text(&ctx, &text);
        }
        if let Some(text) = frame_out.copy_text.as_deref() {
            self.hooks.on_copy_text(&ctx, text);
        }
        if let Some(url) = frame_out.open_url.as_deref() {
            self.hooks.on_open_url(&ctx, url);
        }
        if let Some(req) = install_req {
            self.install_update_id = req.id;
            self.hooks.on_install_update(&req);
        }
        self.sync_hooks(frame_out);
    }
}
