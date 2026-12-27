# eframe 0.36.1 (patched)

Copy of `crates/eframe` from `crmne/egui` (`ba6790fe7cf46e58e8d27ce1524cbfdee745e938`, MIT OR Apache-2.0) with standalone `Cargo.toml` dependencies, two Android teardown fixes, and a Windows OpenGL context-switch fix:

1. `src/native/glow_integration.rs` (`GlowWinitApp::save_and_destroy`): uses `window_opt(ViewportId::ROOT)` instead of `window(ViewportId::ROOT)` (matching `save()`) and checks `current_gl_context.is_some()` before passing a GL context to `on_exit` or calling `painter.destroy()`, avoiding panics when exiting after `on_suspend` drops the window and GL surface.
2. `src/native/run.rs` (`with_event_loop` & `handle_event_result` exit path): on Android, creates and drops `EventLoop` within `with_event_loop` instead of caching it in a thread-local (so `winit` drops and resets its recreation guard before `android_main` returns) and avoids calling `std::process::exit(0)`.
3. `src/native/glow_integration.rs` (`GlutinWindowContext` & `change_gl_context`): tracks `current_gl_viewport: Option<ViewportId>` (cleared on suspend, viewport removal, surface recreation, and before `make_not_current`) so `change_gl_context` can safely early-out on Windows when the requested viewport's surface is already bound and `gl_surface.is_current` holds, eliminating redundant `wglMakeCurrent` detach/reattach round-trips every frame while keeping full switching between multiple viewports.
4. `src/epi.rs` & `src/native/glow_integration.rs` (`frame_timings`): opt-in per-stage glow painter timings (`tessellate_us`, `gl_paint_us`, `gl_swap_us`, mesh counts, and `TexturesDelta` upload counts/bytes) gated behind a single relaxed `AtomicBool` (off by default, zero timing/counting overhead unless enabled by the live perf HUD).

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once upstream `eframe` includes these fixes.
