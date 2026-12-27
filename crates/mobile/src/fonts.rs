//! Typography setup for the phone UI across desktop and Android.
//!
//! Roboto Flex comes bundled from `nikgob-md3e`; fallback faces for scripts
//! Roboto Flex does not cover (CJK, Arabic, Hebrew, Symbols) are added behind
//! every font family from the host OS.

use egui::{Context, FontDefinitions};
#[cfg(any(feature = "desktop", target_os = "android"))]
use egui::FontData;
#[cfg(any(feature = "desktop", target_os = "android"))]
use std::sync::Arc;
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
use std::sync::OnceLock;

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static ANDROID_FALLBACKS: OnceLock<Vec<(&'static str, Arc<FontData>)>> = OnceLock::new();

/// Pre-scans platform fallback fonts on a background thread (desktop only).
pub fn warm_up() {
    #[cfg(feature = "desktop")]
    {
        let _ = std::thread::Builder::new().name("fallback-fonts".into()).spawn(|| {
            fastframe_fonts::system::fallbacks();
        });
    }
}

/// Installs MD3E typography and platform script fallbacks on `ctx`.
///
/// On Android, installs bundled Roboto Flex immediately so Frame 1 renders
/// without blocking on ~20+ MB system CJK/script font reads, then loads system
/// fallbacks asynchronously and updates `ctx` once ready.
pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    nikgob_md3e::typography::install_fonts(&mut fonts);
    #[cfg(feature = "desktop")]
    {
        add_platform_fallbacks(&mut fonts);
        ctx.set_fonts(fonts);
    }
    #[cfg(all(not(feature = "desktop"), target_os = "android"))]
    {
        if let Some(loaded) = ANDROID_FALLBACKS.get() {
            append_android_fallbacks(&mut fonts, loaded);
            ctx.set_fonts(fonts);
        } else {
            ctx.set_fonts(fonts);
            spawn_android_fallback_loader(ctx.clone());
        }
    }
    #[cfg(all(not(feature = "desktop"), not(target_os = "android")))]
    {
        ctx.set_fonts(fonts);
    }
}

#[cfg(feature = "desktop")]
fn add_platform_fallbacks(fonts: &mut FontDefinitions) {
    for f in fastframe_fonts::system::fallbacks() {
        let mut data = FontData::from_static(&f.bytes);
        data.index = f.index;
        data.tweak.scale = f.scale;
        data.tweak.y_offset_factor = f.y_offset_factor;
        fonts.font_data.insert(f.name.clone(), Arc::new(data));
        for family in fonts.families.values_mut() {
            family.push(f.name.clone());
        }
    }
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn read_android_fallbacks() -> Vec<(&'static str, Arc<FontData>)> {
    // Standard AOSP / Pixel / Samsung system fallback faces. Reading only
    // whichever files exist avoids any JNI or fontconfig overhead while still
    // rendering CJK, Arabic, Hebrew, Indic and symbol track titles cleanly.
    const CANDIDATES: &[(&str, &str)] = &[
        ("android-cjk", "/system/fonts/NotoSansCJK-Regular.ttc"),
        ("android-cjk-jp", "/system/fonts/NotoSansJP-Regular.otf"),
        ("android-arabic", "/system/fonts/NotoNaskhArabic-Regular.ttf"),
        ("android-hebrew", "/system/fonts/NotoSansHebrew-Regular.ttf"),
        ("android-devanagari", "/system/fonts/NotoSansDevanagari-Regular.ttf"),
        ("android-symbols", "/system/fonts/NotoSansSymbols-Regular-Subsetted.ttf"),
        ("android-symbols2", "/system/fonts/NotoSansSymbols-Regular-Subsetted2.ttf"),
        ("android-emoji", "/system/fonts/NotoEmoji-Regular.ttf"),
        ("android-emoji-legacy", "/system/fonts/AndroidEmoji.ttf"),
        ("android-fallback", "/system/fonts/DroidSansFallback.ttf"),
    ];
    let mut loaded = Vec::new();
    for &(name, path) in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        loaded.push((name, Arc::new(FontData::from_owned(bytes))));
    }
    loaded
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn append_android_fallbacks(fonts: &mut FontDefinitions, loaded: &[(&'static str, Arc<FontData>)]) {
    for (name, data) in loaded {
        fonts.font_data.insert((*name).to_owned(), Arc::clone(data));
        for family in fonts.families.values_mut() {
            family.push((*name).to_owned());
        }
    }
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn spawn_android_fallback_loader(ctx: Context) {
    let _ = std::thread::Builder::new().name("android-fallback-fonts".into()).spawn(move || {
        let loaded = ANDROID_FALLBACKS.get_or_init(read_android_fallbacks);
        if loaded.is_empty() {
            return;
        }
        let mut fonts = FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        append_android_fallbacks(&mut fonts, loaded);
        ctx.set_fonts(fonts);
        ctx.request_repaint();
    });
}
