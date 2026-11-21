//! Native Android entry crate (`libnikgob_android.so`).
//!
//! Almost the entire Android application lives in safe Rust (`nikgob-mobile`,
//! `nikgob-md3e`, `nikgob-runtime`, `nikgob-playback`, `nikgob-audio` over
//! native AAudio, `nikgob-library`, `nikgob-mesh`, `nikgob-recs`). This crate
//! provides only the small JNI boundary and `android_main` entry point
//! connecting that Rust engine to Android's `GameActivity` and
//! `MediaPlaybackService`.

pub mod protocol;

#[cfg(target_os = "android")]
mod android_entry;
#[cfg(target_os = "android")]
mod logcat;
