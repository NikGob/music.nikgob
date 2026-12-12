//! The interface thread's priority: one step above normal on Windows.
//!
//! A frame's own work is about a millisecond, but with another program busy
//! on every core (a game, a build, a browser) Windows sometimes runs the
//! interface thread a vblank or more late, and the lyrics, the progress bar
//! and the springs skip a frame though the frame itself was ready in time.
//! One step up lets that millisecond go first; the audio thread already
//! runs at the top (the audio engine sets its own).

/// Raises the calling thread (the interface's) above normal.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn raise() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL};
    // SAFETY: GetCurrentThread returns a pseudo handle to this thread that
    // needs no closing, and SetThreadPriority only reads it.
    let ok = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    if ok == 0 {
        log::debug!("interface thread: priority not raised");
    }
}

#[cfg(not(windows))]
pub fn raise() {}
