//! Localized strings for the Storage & Cache Center (Desktop + Android).

use crate::i18n::Locale;

pub struct StorageStrings {
    pub group_title: &'static str,
    pub app_data: &'static str,
    pub breakdown_toggle: &'static str,
    pub calculating: &'static str,
    pub updating: &'static str,
    pub calc_failed: &'static str,
    pub recalculate_tooltip: &'static str,
    pub clear_cache_btn: &'static str,
    pub action_clear: &'static str,
    pub action_optimize: &'static str,
    pub clearing_cache: &'static str,
    pub cache_is_clear: &'static str,
    pub nothing_to_clear: &'static str,
    pub safe_note: &'static str,
    pub free_up_prefix: &'static str,
    pub phone_disk: &'static str,
    pub free_of_mid: &'static str,
    pub free_only: &'static str,

    // Segmented bar legend
    pub seg_music: &'static str,
    pub seg_streams: &'static str,
    pub seg_karaoke: &'static str,
    pub seg_covers: &'static str,
    pub seg_temp: &'static str,
    pub seg_models: &'static str,
    pub seg_db_logs: &'static str,
    pub seg_cache: &'static str,

    // Category titles
    pub cat_music: &'static str,
    pub cat_streams: &'static str,
    pub cat_karaoke: &'static str,
    pub cat_covers: &'static str,
    pub cat_models: &'static str,
    pub cat_db_logs: &'static str,
    pub cat_temp: &'static str,

    // Category subtitles & labels
    pub music_library_files: &'static str,
    pub music_library_prefix: &'static str,
    pub music_originals_prefix: &'static str,
    pub streams_recent: &'static str,
    pub streams_limit_prefix: &'static str,
    pub streams_limit_suffix: &'static str,
    pub caching_off: &'static str,
    pub saved_prefix: &'static str,
    pub saved_suffix: &'static str,
    pub all_saved: &'static str,
    pub covers_sub: &'static str,
    pub models_sub: &'static str,
    pub db_prefix: &'static str,
    pub logs_prefix: &'static str,
    pub to_clear_prefix: &'static str,
    pub to_clear_suffix: &'static str,
    pub db_optimize_short: &'static str,
    pub db_no_opt_needed: &'static str,
    pub db_old_logs_hint: &'static str,
    pub db_reclaim_detail: &'static str,
    pub temp_sub: &'static str,
    pub empty: &'static str,
    pub used_prefix: &'static str,

    // Action tooltips / accessible names
    pub tip_clear_streams: &'static str,
    pub tip_clear_karaoke: &'static str,
    pub tip_clear_karaoke_saved_kept: &'static str,
    pub tip_clear_covers: &'static str,
    pub tip_optimize_db: &'static str,
    pub tip_clear_temp: &'static str,
    pub tip_open_streams_in_storage: &'static str,
    pub tip_open_karaoke_in_storage: &'static str,

    // Cache limits and library folders
    pub group_cache_limits: &'static str,
    pub limit_streams: &'static str,
    pub limit_streams_shared: &'static str,
    pub limit_karaoke: &'static str,
    pub group_flac: &'static str,
    pub group_folders: &'static str,
    pub folders_hint: &'static str,
    pub open_in_system: &'static str,
    pub open_in_storage: &'static str,

    // Toasts
    pub toast_freed_prefix: &'static str,
    pub toast_cleared: &'static str,
    pub toast_partial_suffix: &'static str,
    pub toast_failed: &'static str,
    pub toast_db_optimized: &'static str,
    pub toast_db_failed: &'static str,
    pub toast_nothing: &'static str,

    // Root settings subtitle tokens (Android)
    pub sub_replacing_flac: &'static str,
}

const RU: StorageStrings = StorageStrings {
    group_title: "Хранилище и кэш",
    app_data: "Данные приложения",
    breakdown_toggle: "Что занимает место",
    calculating: "Считаем размер",
    updating: "Обновляем данные",
    calc_failed: "Не удалось подсчитать размер",
    recalculate_tooltip: "Пересчитать размер",
    clear_cache_btn: "Очистить кэш",
    action_clear: "Очистить",
    action_optimize: "Оптимизировать",
    clearing_cache: "Очищаем кэш",
    cache_is_clear: "Кэш чист",
    nothing_to_clear: "Нечего очищать",
    safe_note: "Музыка и плейлисты сохранятся",
    free_up_prefix: "Можно освободить",
    phone_disk: "Телефон",
    free_of_mid: "свободно",
    free_only: "свободно",

    seg_music: "Музыка",
    seg_streams: "Стримы",
    seg_karaoke: "Караоке",
    seg_covers: "Обложки",
    seg_temp: "Временные файлы",
    seg_models: "Модели",
    seg_db_logs: "База и логи",
    seg_cache: "Кэш",

    cat_music: "Музыка",
    cat_streams: "Кэш стримов",
    cat_karaoke: "Кэш караоке",
    cat_covers: "Обложки и фото",
    cat_models: "ИИ-модели",
    cat_db_logs: "База и логи",
    cat_temp: "Временные файлы",

    music_library_files: "Файлы библиотеки",
    music_library_prefix: "Библиотека",
    music_originals_prefix: "оригиналы",
    streams_recent: "Недавние треки",
    streams_limit_prefix: "Лимит",
    streams_limit_suffix: "",
    caching_off: "Кэширование выключено",
    saved_prefix: "сохранено",
    saved_suffix: "",
    all_saved: "всё сохранено",
    covers_sub: "Загрузятся по запросу",
    models_sub: "Для текста и караоке",
    db_prefix: "База",
    logs_prefix: "логи",
    to_clear_prefix: "к очистке",
    to_clear_suffix: "",
    db_optimize_short: "Оптимизация",
    db_no_opt_needed: "Оптимизация не требуется",
    db_old_logs_hint: "Старые логи и сжатие базы",
    db_reclaim_detail: "старые логи и пустые страницы базы",
    temp_sub: "Остатки загрузок",
    empty: "Пусто",
    used_prefix: "Занято",

    tip_clear_streams: "Очистить кэш стримов",
    tip_clear_karaoke: "Очистить кэш караоке",
    tip_clear_karaoke_saved_kept: "Сохранённые треки останутся",
    tip_clear_covers: "Очистить кэш обложек и фото",
    tip_optimize_db: "Оптимизировать базу и удалить старые логи",
    tip_clear_temp: "Удалить временные файлы",
    tip_open_streams_in_storage: "Открыть кэш стримов в хранилище",
    tip_open_karaoke_in_storage: "Открыть кэш караоке в хранилище",

    group_cache_limits: "Лимиты кэша",
    limit_streams: "Стримы",
    limit_streams_shared: "Общий лимит для всех сервисов",
    limit_karaoke: "Караоке",
    group_flac: "Файлы FLAC",
    group_folders: "Папки библиотеки",
    folders_hint: "Открыть папки или перенести архив FLAC можно в разделе «Система».",
    open_in_system: "Открыть в «Системе»",
    open_in_storage: "Открыть в «Хранилище»",

    toast_freed_prefix: "Освобождено",
    toast_cleared: "Кэш очищен",
    toast_partial_suffix: "Часть файлов используется.",
    toast_failed: "Не удалось очистить кэш",
    toast_db_optimized: "База и логи оптимизированы",
    toast_db_failed: "Не удалось оптимизировать базу",
    toast_nothing: "Нечего очищать",

    sub_replacing_flac: "Заменяем FLAC на Opus",
};

const EN: StorageStrings = StorageStrings {
    group_title: "Storage & cache",
    app_data: "App data",
    breakdown_toggle: "Storage breakdown",
    calculating: "Calculating size",
    updating: "Updating storage usage",
    calc_failed: "Couldn't calculate storage usage",
    recalculate_tooltip: "Recalculate storage usage",
    clear_cache_btn: "Clear cache",
    action_clear: "Clear",
    action_optimize: "Optimize",
    clearing_cache: "Clearing cache",
    cache_is_clear: "Cache is clear",
    nothing_to_clear: "Nothing to clear",
    safe_note: "Your music and playlists are safe",
    free_up_prefix: "Free up",
    phone_disk: "Phone",
    free_of_mid: "free of",
    free_only: "free",

    seg_music: "Music",
    seg_streams: "Streams",
    seg_karaoke: "Karaoke",
    seg_covers: "Covers",
    seg_temp: "Temporary files",
    seg_models: "Models",
    seg_db_logs: "Database & logs",
    seg_cache: "Cache",

    cat_music: "Music",
    cat_streams: "Stream cache",
    cat_karaoke: "Karaoke cache",
    cat_covers: "Covers & photos",
    cat_models: "AI models",
    cat_db_logs: "Database & logs",
    cat_temp: "Temporary files",

    music_library_files: "Library files",
    music_library_prefix: "Library",
    music_originals_prefix: "originals",
    streams_recent: "Recently played tracks",
    streams_limit_prefix: "",
    streams_limit_suffix: "limit",
    caching_off: "Caching is off",
    saved_prefix: "",
    saved_suffix: "saved",
    all_saved: "all saved",
    covers_sub: "Reloaded as needed",
    models_sub: "For lyrics and karaoke",
    db_prefix: "Database",
    logs_prefix: "logs",
    to_clear_prefix: "",
    to_clear_suffix: "to clear",
    db_optimize_short: "Free up",
    db_no_opt_needed: "No optimization needed",
    db_old_logs_hint: "Old logs and unused space",
    db_reclaim_detail: "old logs and unused DB pages",
    temp_sub: "Leftover downloads",
    empty: "Empty",
    used_prefix: "Used",

    tip_clear_streams: "Clear stream cache",
    tip_clear_karaoke: "Clear karaoke cache",
    tip_clear_karaoke_saved_kept: "Saved tracks will be kept",
    tip_clear_covers: "Clear cached covers & photos",
    tip_optimize_db: "Optimize database and remove old logs",
    tip_clear_temp: "Delete temporary files",
    tip_open_streams_in_storage: "Open stream cache in Storage",
    tip_open_karaoke_in_storage: "Open karaoke cache in Storage",

    group_cache_limits: "Cache limits",
    limit_streams: "Streams",
    limit_streams_shared: "Shared across services",
    limit_karaoke: "Karaoke",
    group_flac: "FLAC files",
    group_folders: "Library folders",
    folders_hint: "Open folders or move the FLAC archive in System.",
    open_in_system: "Open in System",
    open_in_storage: "Open in Storage",

    toast_freed_prefix: "Freed",
    toast_cleared: "Cache cleared",
    toast_partial_suffix: "Some files are in use.",
    toast_failed: "Couldn't clear cache",
    toast_db_optimized: "Database and logs optimized",
    toast_db_failed: "Couldn't optimize the database",
    toast_nothing: "Nothing to clear",

    sub_replacing_flac: "Replacing FLAC with Opus",
};

locale_table!(
    storage_in -> StorageStrings,
    storage,
    {
        Ru => RU,
        En => EN,
    }
);

/// Formats a storage disk line:
/// - RU: `C: · свободно 62 ГБ из 237 ГБ` or `C: · свободно 62 ГБ`
/// - EN: `C: · 62 GB free of 237 GB` or `C: · 62 GB free`
pub fn fmt_storage_disk_in(loc: Locale, name: &str, free: &str, total: Option<&str>) -> String {
    let s = storage_in(loc);
    match (loc, total) {
        (Locale::Ru, Some(t)) => format!("{name} · {} {free} из {t}", s.free_of_mid),
        (Locale::Ru, None) => format!("{name} · {} {free}", s.free_only),
        (Locale::En, Some(t)) => format!("{name} · {free} {} {t}", s.free_of_mid),
        (Locale::En, None) => format!("{name} · {free} {}", s.free_only),
    }
}

/// Formats `к очистке 412 МБ` / `412 MB to clear`.
pub fn fmt_to_clear_in(loc: Locale, size: &str) -> String {
    let s = storage_in(loc);
    match loc {
        Locale::Ru => format!("{} {size}", s.to_clear_prefix),
        Locale::En => format!("{size} {}", s.to_clear_suffix),
    }
}

/// Explains the space recovered by database and log maintenance.
pub fn fmt_db_reclaim_in(loc: Locale, size: &str) -> String {
    let detail = storage_in(loc).db_reclaim_detail;
    match loc {
        Locale::Ru => format!("можно освободить {size} ({detail})"),
        Locale::En => format!("{size} reclaimable ({detail})"),
    }
}

/// Formats `сохранено 40 МБ` / `40 MB saved`.
pub fn fmt_saved_in(loc: Locale, size: &str) -> String {
    let s = storage_in(loc);
    match loc {
        Locale::Ru => format!("{} {size}", s.saved_prefix),
        Locale::En => format!("{size} {}", s.saved_suffix),
    }
}

/// Formats `Лимит 500 МБ` / `500 MB limit`.
pub fn fmt_limit_in(loc: Locale, size: &str) -> String {
    let s = storage_in(loc);
    match loc {
        Locale::Ru => format!("{} {size}", s.streams_limit_prefix),
        Locale::En => format!("{size} {}", s.streams_limit_suffix),
    }
}

/// Formats `Очистить кэш · 412 МБ` / `Clear cache · 412 MB`.
pub fn fmt_clear_cta_in(loc: Locale, size: &str) -> String {
    let s = storage_in(loc);
    format!("{} · {size}", s.clear_cache_btn)
}

/// Formats `Освобождено 412 МБ` (optionally with partial suffix) or fallback `Кэш очищен`.
pub fn fmt_freed_toast_in(loc: Locale, freed_size: Option<&str>, partial: bool) -> String {
    let s = storage_in(loc);
    match (freed_size, partial) {
        (Some(sz), false) => format!("{} {sz}", s.toast_freed_prefix),
        (Some(sz), true) => format!("{} {sz}. {}", s.toast_freed_prefix, s.toast_partial_suffix),
        (None, false) => s.toast_cleared.to_owned(),
        (None, true) => format!("{}. {}", s.toast_cleared, s.toast_partial_suffix),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_actions_navigation_and_reclaim_details_are_localized() {
        for (loc, clear, optimize, segments, folders, system, storage) in [
            (
                Locale::Ru, "Очистить", "Оптимизировать",
                ["Стримы", "Караоке", "Обложки", "Временные файлы"],
                "Папки библиотеки", "Открыть в «Системе»", "Открыть в «Хранилище»",
            ),
            (
                Locale::En, "Clear", "Optimize",
                ["Streams", "Karaoke", "Covers", "Temporary files"],
                "Library folders", "Open in System", "Open in Storage",
            ),
        ] {
            let s = storage_in(loc);
            assert_eq!((s.action_clear, s.action_optimize), (clear, optimize));
            assert_eq!([s.seg_streams, s.seg_karaoke, s.seg_covers, s.seg_temp], segments);
            assert_eq!((s.group_folders, s.open_in_system, s.open_in_storage), (folders, system, storage));
            assert!(s.folders_hint.contains("FLAC"));
            assert!(!s.used_prefix.is_empty());
        }
        assert_eq!(
            fmt_db_reclaim_in(Locale::Ru, "8 МБ"),
            "можно освободить 8 МБ (старые логи и пустые страницы базы)"
        );
        assert_eq!(
            fmt_db_reclaim_in(Locale::En, "8 MB"),
            "8 MB reclaimable (old logs and unused DB pages)"
        );
    }

    #[test]
    fn storage_strings_cover_both_locales() {
        for loc in [Locale::Ru, Locale::En] {
            let s = storage_in(loc);
            assert!(!s.group_title.is_empty());
            assert!(!s.clear_cache_btn.is_empty());
            assert!(!s.safe_note.is_empty());
            assert!(!s.cat_db_logs.is_empty());
            assert!(!fmt_storage_disk_in(loc, "C:", "62 GB", Some("237 GB")).is_empty());
            assert!(!fmt_clear_cta_in(loc, "412 MB").is_empty());
            assert!(!fmt_freed_toast_in(loc, Some("412 MB"), false).is_empty());
            assert!(!fmt_freed_toast_in(loc, Some("380 MB"), true).is_empty());
        }
        assert_eq!(
            fmt_storage_disk_in(Locale::Ru, "C:", "62 ГБ", Some("237 ГБ")),
            "C: · свободно 62 ГБ из 237 ГБ"
        );
        assert_eq!(
            fmt_storage_disk_in(Locale::En, "C:", "62 GB", Some("237 GB")),
            "C: · 62 GB free of 237 GB"
        );
    }
}
