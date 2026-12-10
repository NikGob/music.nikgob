# winit 0.30.13 (patched)

Copy of `crmne/winit` (`ed7caa9023f10b397f5b6ec8284a840cbd8a6f65`, Apache-2.0) with two Android lifecycle fixes:

1. `src/platform_impl/android/mod.rs`: `MainEvent::Destroy` calls `self.window_target.p.exit()` (and skips dispatching further input, user, and redraw events while exiting) so `android_main` returns cleanly and `GameActivity.terminateNativeCode()` no longer deadlocks the Java main thread.
2. `src/event_loop.rs` & `src/platform_impl/android/mod.rs`: `EventLoopBuilder::allow_event_loop_recreation()` is enabled on `android_platform` and invoked when the Android `EventLoop` drops (or fails to build), allowing a recreated `MainActivity` inside the same process to start a new event loop without `EventLoopError::RecreationAttempt`.

Wired in through `[patch.crates-io]` in the workspace `Cargo.toml`. Drop this copy once upstream `winit` handles Android `MainEvent::Destroy` exit and activity recreation cleanly.
