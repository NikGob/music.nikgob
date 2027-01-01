//! Typography setup for the phone UI across desktop and Android.
//!
//! Roboto Flex comes bundled from `nikgob-md3e`; fallback faces for scripts
//! Roboto Flex does not cover (Arabic, Hebrew, Devanagari, Thai, Symbols, CJK)
//! are added behind every font family from the host OS.
//!
//! On Android, lightweight script fallbacks (~1 MB total) load asynchronously
//! at startup, while the ~31 MB `NotoSansCJK-Regular.ttc` is deferred until a
//! CJK character actually appears in rendered text so non-CJK sessions do not
//! pin 31 MB of anonymous dirty RSS on every launch.

use egui::{Context, FontDefinitions};
#[cfg(any(feature = "desktop", target_os = "android"))]
use egui::FontData;
#[cfg(any(feature = "desktop", target_os = "android"))]
use std::sync::Arc;
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
use std::sync::{Mutex, OnceLock, PoisonError};

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
type LoadedFonts = Vec<(&'static str, Arc<FontData>)>;

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static ANDROID_LIGHT_FALLBACKS: OnceLock<LoadedFonts> = OnceLock::new();
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static ANDROID_CJK_FALLBACKS: OnceLock<LoadedFonts> = OnceLock::new();
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static LIGHT_REQUESTED: AtomicBool = AtomicBool::new(false);
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static CJK_REQUESTED: AtomicBool = AtomicBool::new(false);
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static FONT_APPLY_LOCK: Mutex<()> = Mutex::new(());
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
static ACTIVE_ANDROID_CTX: Mutex<Option<Context>> = Mutex::new(None);
#[cfg(all(not(feature = "desktop"), target_os = "android"))]
const CJK_APPLIED_KEY: &str = "nikgob-android-cjk-applied";

/// Clears any retained Android `egui::Context` reference when the UI surface
/// detaches so destroyed surfaces are never kept alive or repainted.
pub fn detach() {
    #[cfg(all(not(feature = "desktop"), target_os = "android"))]
    {
        *ACTIVE_ANDROID_CTX.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}

/// Pre-scans platform fallback fonts on a background thread (desktop only).
pub fn warm_up() {
    #[cfg(feature = "desktop")]
    {
        let _ = std::thread::Builder::new().name("fallback-fonts".into()).spawn(|| {
            fastframe_fonts::system::fallbacks();
        });
    }
}

/// Returns `true` when `text` contains any CJK / Hangul / fullwidth glyph
/// that requires a CJK fallback face on Android.
#[cfg(any(test, all(not(feature = "desktop"), target_os = "android")))]
pub(crate) fn has_cjk(text: &str) -> bool {
    if text.is_ascii() {
        return false;
    }
    text.chars().any(is_cjk_char)
}

#[cfg(any(test, all(not(feature = "desktop"), target_os = "android")))]
fn is_cjk_char(c: char) -> bool {
    matches!(
        c,
        '\u{1100}'..='\u{11FF}'
            | '\u{2E80}'..='\u{9FFF}'
            | '\u{A960}'..='\u{A97F}'
            | '\u{AC00}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FAFF}'
            | '\u{FE30}'..='\u{FE4F}'
            | '\u{FF00}'..='\u{FFEF}'
            | '\u{20000}'..='\u{323AF}'
    )
}

/// Returns `true` if lazy Android CJK loading has already been triggered (or
/// is not needed on this platform), allowing callers to short-circuit scans.
#[cfg(feature = "host")]
#[inline]
pub(crate) fn cjk_requested() -> bool {
    #[cfg(all(not(feature = "desktop"), target_os = "android"))]
    {
        CJK_REQUESTED.load(Ordering::Relaxed)
    }
    #[cfg(not(all(not(feature = "desktop"), target_os = "android")))]
    {
        true
    }
}

/// Lazily kicks off loading Android's system CJK fallback font the first time
/// `text` contains a CJK/Hangul character. If CJK bytes are already loaded in
/// memory and `ctx` has not yet received them (e.g. after Activity recreation),
/// applies them to `ctx` immediately. No-op on desktop.
#[inline]
pub(crate) fn ensure_cjk_for_text(ctx: &Context, text: &str) {
    #[cfg(all(not(feature = "desktop"), target_os = "android"))]
    {
        if !has_cjk(text) {
            return;
        }
        if CJK_REQUESTED.load(Ordering::Acquire) {
            if ANDROID_CJK_FALLBACKS.get().is_some_and(|loaded| !loaded.is_empty())
                && !ctx.data(|d| d.get_temp::<bool>(egui::Id::new(CJK_APPLIED_KEY)).unwrap_or(false))
            {
                set_active_android_ctx(ctx);
                apply_android_fonts(ctx);
            }
            return;
        }
        set_active_android_ctx(ctx);
        if CJK_REQUESTED
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            spawn_android_cjk_loader();
        }
    }
    #[cfg(not(all(not(feature = "desktop"), target_os = "android")))]
    {
        let _ = (ctx, text);
    }
}

/// Installs MD3E typography and platform script fallbacks on `ctx`.
///
/// On Android, installs bundled Roboto Flex immediately so Frame 1 renders
/// without blocking on system font reads, then loads lightweight script
/// fallbacks asynchronously. Heavy CJK system fonts (~31 MB) are loaded on
/// demand via [`ensure_cjk_for_text`] when CJK characters actually appear.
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
        set_active_android_ctx(ctx);
        let has_light = ANDROID_LIGHT_FALLBACKS.get().is_some();
        let has_cjk_loaded = ANDROID_CJK_FALLBACKS.get().is_some();
        if has_light || has_cjk_loaded {
            apply_android_fonts(ctx);
        } else {
            ctx.set_fonts(fonts);
        }
        if !has_light
            && LIGHT_REQUESTED
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            spawn_android_light_loader();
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
fn read_android_light_fallbacks() -> LoadedFonts {
    // Lightweight AOSP / HyperOS / Samsung script fallbacks (~1 MB total),
    // including Android 14–16 variable-font (`-VF.ttf`) filenames. Each group
    // stops at its first readable candidate to avoid loading duplicates.
    const GROUPS: &[(&str, &[&str])] = &[
        (
            "android-arabic",
            &[
                "/system/fonts/NotoNaskhArabic-Regular.ttf",
                "/system/fonts/NotoNaskhArabic-VF.ttf",
                "/system/fonts/NotoSansArabic-VF.ttf",
            ],
        ),
        ("android-hebrew", &["/system/fonts/NotoSansHebrew-Regular.ttf"]),
        (
            "android-devanagari",
            &[
                "/system/fonts/NotoSansDevanagari-Regular.ttf",
                "/system/fonts/NotoSansDevanagari-VF.ttf",
            ],
        ),
        ("android-thai", &["/system/fonts/NotoSansThai-Regular.ttf"]),
        ("android-armenian", &["/system/fonts/NotoSansArmenian-VF.ttf"]),
        ("android-georgian", &["/system/fonts/NotoSansGeorgian-VF.ttf"]),
        ("android-symbols", &["/system/fonts/NotoSansSymbols-Regular-Subsetted.ttf"]),
        ("android-symbols2", &["/system/fonts/NotoSansSymbols-Regular-Subsetted2.ttf"]),
        (
            "android-emoji",
            &[
                "/system/fonts/NotoEmoji-Regular.ttf",
                "/system/fonts/AndroidEmoji.ttf",
            ],
        ),
    ];
    let mut loaded = Vec::new();
    for &(name, paths) in GROUPS {
        for &path in paths {
            let Ok(bytes) = std::fs::read(path) else {
                continue;
            };
            loaded.push((name, Arc::new(FontData::from_owned(bytes))));
            break;
        }
    }
    loaded
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn read_android_cjk_fallback() -> LoadedFonts {
    // Load at most one system CJK face (~31 MB on modern Android ROMs).
    const CANDIDATES: &[(&str, &str)] = &[
        ("android-cjk", "/system/fonts/NotoSansCJK-Regular.ttc"),
        ("android-cjk-jp", "/system/fonts/NotoSansJP-Regular.otf"),
        ("android-fallback", "/system/fonts/DroidSansFallback.ttf"),
    ];
    let mut loaded = Vec::new();
    for &(name, path) in CANDIDATES {
        let Ok(bytes) = std::fs::read(path) else {
            continue;
        };
        loaded.push((name, Arc::new(FontData::from_owned(bytes))));
        break;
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
fn set_active_android_ctx(ctx: &Context) {
    *ACTIVE_ANDROID_CTX.lock().unwrap_or_else(PoisonError::into_inner) = Some(ctx.clone());
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn apply_android_fonts(ctx: &Context) {
    let _guard = FONT_APPLY_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    let mut fonts = FontDefinitions::default();
    nikgob_md3e::typography::install_fonts(&mut fonts);
    if let Some(light) = ANDROID_LIGHT_FALLBACKS.get() {
        append_android_fallbacks(&mut fonts, light);
    }
    let has_cjk = if let Some(cjk) = ANDROID_CJK_FALLBACKS.get() {
        append_android_fallbacks(&mut fonts, cjk);
        !cjk.is_empty()
    } else {
        false
    };
    ctx.set_fonts(fonts);
    if has_cjk {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(CJK_APPLIED_KEY), true));
    }
    ctx.request_repaint();
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn apply_android_fonts_to_active() {
    let Some(target) = ACTIVE_ANDROID_CTX
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
    else {
        return;
    };
    apply_android_fonts(&target);
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn spawn_android_light_loader() {
    let _ = std::thread::Builder::new().name("android-fallback-fonts".into()).spawn(|| {
        let loaded = ANDROID_LIGHT_FALLBACKS.get_or_init(read_android_light_fallbacks);
        if loaded.is_empty() && ANDROID_CJK_FALLBACKS.get().is_none() {
            return;
        }
        apply_android_fonts_to_active();
    });
}

#[cfg(all(not(feature = "desktop"), target_os = "android"))]
fn spawn_android_cjk_loader() {
    let _ = std::thread::Builder::new().name("android-cjk-font".into()).spawn(|| {
        let loaded = ANDROID_CJK_FALLBACKS.get_or_init(read_android_cjk_fallback);
        if loaded.is_empty() {
            return;
        }
        apply_android_fonts_to_active();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cjk_detection_ignores_latin_cyrillic_and_rtl_scripts() {
        for sample in [
            "",
            "Hello world 123",
            "Кино — Группа крови",
            "שלום עולם",
            "مرحبا بالعالم",
            "Ελληνικά",
            "नमस्ते",
            "สวัสดี",
        ] {
            assert!(!has_cjk(sample), "unexpected CJK match for {sample:?}");
        }
    }

    #[test]
    fn cjk_detection_matches_japanese_chinese_korean_and_fullwidth() {
        for sample in [
            "米津玄師 — Kick Back",
            "ひらがな",
            "カタカナ",
            "夜に駆ける",
            "방탄소년단",
            "中文歌曲",
            "Track（Remix）",
        ] {
            assert!(has_cjk(sample), "expected CJK match for {sample:?}");
        }
    }
}
