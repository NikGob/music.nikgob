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
pub fn install(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    nikgob_md3e::typography::install_fonts(&mut fonts);
    add_platform_fallbacks(&mut fonts);
    ctx.set_fonts(fonts);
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
fn add_platform_fallbacks(fonts: &mut FontDefinitions) {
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
        ("android-fallback", "/system/fonts/DroidSansFallback.ttf"),
    ];
    for (name, path) in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        fonts
            .font_data
            .insert((*name).to_owned(), Arc::new(FontData::from_owned(bytes)));
        for family in fonts.families.values_mut() {
            family.push((*name).to_owned());
        }
    }
}

#[cfg(all(not(feature = "desktop"), not(target_os = "android")))]
fn add_platform_fallbacks(_fonts: &mut FontDefinitions) {}
