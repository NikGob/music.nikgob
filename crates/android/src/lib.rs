//! Native Android entry crate (`libnikgob_android.so`).
//!
//! Almost the entire Android application lives in safe Rust (`nikgob-mobile`,
//! `nikgob-md3e`, `nikgob-runtime`, `nikgob-playback`, `nikgob-audio` over
//! native AAudio, `nikgob-library`, `nikgob-mesh`, `nikgob-recs`). This crate
//! provides only the small JNI boundary, Wi-Fi socket binding over VPN, and
//! `android_main` entry point connecting that Rust engine to Android's
//! `GameActivity`, `MediaPlaybackService`, and in-app Google sign-in WebView.

pub mod protocol;
pub mod qr_scan;

#[cfg(target_os = "android")]
mod android_entry;
#[cfg(target_os = "android")]
mod logcat;
#[cfg(target_os = "android")]
mod wifi_bind;
