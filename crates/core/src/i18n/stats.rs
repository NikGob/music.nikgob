//! Listening statistics screen strings and formatters.

use super::{Locale, PluralForms, locale, plural_forms};

pub struct StatsStrings {
    pub title: &'static str,
    pub subtitle: &'static str,
    pub period_week: &'static str,
    pub period_month: &'static str,
    pub period_year: &'static str,
    pub period_all: &'static str,
    pub refresh: &'static str,
    pub kpi_listened: &'static str,
    pub kpi_plays: &'static str,
    pub kpi_active_days: &'static str,
    pub kpi_unique_tracks: &'static str,
    pub completion_rate: &'static str,
    pub streak_current: &'static str,
    pub streak_best: &'static str,
    pub section_activity: &'static str,
    pub section_activity_weeks: &'static str,
    pub section_activity_months: &'static str,
    pub section_hours: &'static str,
    pub peak_hour: &'static str,
    pub section_artists: &'static str,
    pub section_albums: &'static str,
    pub section_tracks: &'static str,
    pub section_forgotten: &'static str,
    pub forgotten_subtitle: &'static str,
    pub section_contexts: &'static str,
    pub section_library: &'static str,
    pub empty_title: &'static str,
    pub empty_body: &'static str,
    pub empty_import_hint: &'static str,
    pub lib_tracks: &'static str,
    pub lib_local: &'static str,
    pub lib_albums: &'static str,
    pub lib_artists: &'static str,
    pub lib_playlists: &'static str,
    pub lib_liked: &'static str,
    pub lib_masters: &'static str,
    pub lib_no_lyrics: &'static str,
    pub lib_fakes: &'static str,
    pub cov_local: &'static str,
    pub cov_lyrics: &'static str,
    pub cov_masters: &'static str,
    pub cov_liked: &'static str,
    pub cov_of: &'static str,
    pub ctx_home: &'static str,
    pub ctx_album: &'static str,
    pub ctx_playlist: &'static str,
    pub ctx_artist: &'static str,
    pub ctx_radio: &'static str,
    pub ctx_mix: &'static str,
    pub ctx_search: &'static str,
    pub ctx_library: &'static str,
    pub ctx_queue: &'static str,
    pub ctx_other: &'static str,
    pub fmt_lossless: &'static str,
    pub fmt_opus: &'static str,
    pub fmt_mp3: &'static str,
    pub fmt_aac: &'static str,
    pub fmt_vorbis: &'static str,
    pub fmt_other: &'static str,
    pub plays_forms: PluralForms,
    pub days_forms: PluralForms,
    pub tracks_forms: PluralForms,
    pub unit_h: &'static str,
    pub unit_m: &'static str,
    pub unit_s: &'static str,
    pub play_all: &'static str,
}

pub static RU: StatsStrings = StatsStrings {
    title: "Статистика",
    subtitle: "История прослушиваний и состояние библиотеки",
    period_week: "7 дней",
    period_month: "30 дней",
    period_year: "Год",
    period_all: "Всё время",
    refresh: "Обновить статистику",
    kpi_listened: "Прослушано",
    kpi_plays: "Запусков",
    kpi_active_days: "Активных дней",
    kpi_unique_tracks: "Разных треков",
    completion_rate: "дослушано",
    streak_current: "Серия",
    streak_best: "Рекорд",
    section_activity: "Активность по дням",
    section_activity_weeks: "Активность по неделям",
    section_activity_months: "Активность по месяцам",
    section_hours: "Ритм дня",
    peak_hour: "Пик",
    section_artists: "Топ исполнителей",
    section_albums: "Топ альбомов",
    section_tracks: "Топ треков",
    section_forgotten: "Давно не слушал",
    forgotten_subtitle: "Любимые и частые треки, которые не включались больше 2 месяцев",
    section_contexts: "Откуда слушаешь",
    section_library: "Коллекция и форматы",
    empty_title: "Пока тихо за этот период",
    empty_body: "Послушай несколько треков или импортируй историю из Spotify / YouTube Music в настройках.",
    empty_import_hint: "Открыть настройки сервисов",
    lib_tracks: "Треков",
    lib_local: "Локально",
    lib_albums: "Альбомов",
    lib_artists: "Исполнителей",
    lib_playlists: "Плейлистов",
    lib_liked: "Любимых",
    lib_masters: "FLAC-оригиналов",
    lib_no_lyrics: "Без синхр. текста",
    lib_fakes: "Подозр. lossless",
    cov_local: "Скачано локально",
    cov_lyrics: "Синхронизированные тексты",
    cov_masters: "FLAC-архив (оригиналы)",
    cov_liked: "В любимых",
    cov_of: "из",
    ctx_home: "Главная и миксы",
    ctx_album: "Альбомы",
    ctx_playlist: "Плейлисты",
    ctx_artist: "Исполнители",
    ctx_radio: "Радио",
    ctx_mix: "Миксы",
    ctx_search: "Поиск",
    ctx_library: "Библиотека",
    ctx_queue: "Очередь",
    ctx_other: "Другое",
    fmt_lossless: "Lossless",
    fmt_opus: "Opus",
    fmt_mp3: "MP3",
    fmt_aac: "AAC",
    fmt_vorbis: "Vorbis",
    fmt_other: "Другие",
    plays_forms: PluralForms { one: "прослушивание", few: "прослушивания", many: "прослушиваний" },
    days_forms: PluralForms { one: "день", few: "дня", many: "дней" },
    tracks_forms: PluralForms { one: "трек", few: "трека", many: "треков" },
    unit_h: "ч",
    unit_m: "мин",
    unit_s: "с",
    play_all: "Слушать всё",
};

pub static EN: StatsStrings = StatsStrings {
    title: "Listening Stats",
    subtitle: "Listening history and library overview",
    period_week: "7 days",
    period_month: "30 days",
    period_year: "Year",
    period_all: "All time",
    refresh: "Refresh statistics",
    kpi_listened: "Time listened",
    kpi_plays: "Plays",
    kpi_active_days: "Active days",
    kpi_unique_tracks: "Unique tracks",
    completion_rate: "completed",
    streak_current: "Streak",
    streak_best: "Best",
    section_activity: "Daily activity",
    section_activity_weeks: "Weekly activity",
    section_activity_months: "Monthly activity",
    section_hours: "Listening rhythm",
    peak_hour: "Peak",
    section_artists: "Top artists",
    section_albums: "Top albums",
    section_tracks: "Top tracks",
    section_forgotten: "Forgotten gems",
    forgotten_subtitle: "Loved or frequent tracks not played in over 2 months",
    section_contexts: "Where plays come from",
    section_library: "Library & formats",
    empty_title: "No listening activity in this period",
    empty_body: "Play some music or import your Spotify / YouTube Music history in Settings.",
    empty_import_hint: "Open Services settings",
    lib_tracks: "Tracks",
    lib_local: "Local files",
    lib_albums: "Albums",
    lib_artists: "Artists",
    lib_playlists: "Playlists",
    lib_liked: "Liked",
    lib_masters: "FLAC masters",
    lib_no_lyrics: "No synced lyrics",
    lib_fakes: "Suspect lossless",
    cov_local: "Downloaded locally",
    cov_lyrics: "Synced lyrics",
    cov_masters: "FLAC masters archive",
    cov_liked: "Liked share",
    cov_of: "of",
    ctx_home: "Home & Mixes",
    ctx_album: "Albums",
    ctx_playlist: "Playlists",
    ctx_artist: "Artists",
    ctx_radio: "Radio",
    ctx_mix: "Mixes",
    ctx_search: "Search",
    ctx_library: "Library",
    ctx_queue: "Queue",
    ctx_other: "Other",
    fmt_lossless: "Lossless",
    fmt_opus: "Opus",
    fmt_mp3: "MP3",
    fmt_aac: "AAC",
    fmt_vorbis: "Vorbis",
    fmt_other: "Other",
    plays_forms: PluralForms { one: "play", few: "plays", many: "plays" },
    days_forms: PluralForms { one: "day", few: "days", many: "days" },
    tracks_forms: PluralForms { one: "track", few: "tracks", many: "tracks" },
    unit_h: "h",
    unit_m: "min",
    unit_s: "s",
    play_all: "Play all",
};

locale_table! {
    /// Returns statistics strings for `loc`.
    stats_in -> StatsStrings,
    /// Returns statistics strings for the active process locale.
    stats,
    { Ru => RU, En => EN }
}

/// Formats listened duration in a compact human-readable form ("12 ч 34 мин", "45 мин", "0 мин").
pub fn fmt_duration_in(loc: Locale, ms: i64) -> String {
    let s = stats_in(loc);
    let secs = (ms.max(0) / 1000) as u64;
    if secs < 60 {
        return format!("{secs} {}", s.unit_s);
    }
    let mins = secs / 60;
    let hours = mins / 60;
    let rem_mins = mins % 60;
    if hours == 0 {
        format!("{mins} {}", s.unit_m)
    } else if rem_mins == 0 {
        format!("{hours} {}", s.unit_h)
    } else {
        format!("{hours} {} {rem_mins} {}", s.unit_h, s.unit_m)
    }
}

pub fn fmt_duration(ms: i64) -> String {
    fmt_duration_in(locale(), ms)
}

pub fn fmt_plays_in(loc: Locale, n: u32) -> String {
    format!("{n} {}", plural_forms(loc, u64::from(n), &stats_in(loc).plays_forms))
}

pub fn fmt_plays(n: u32) -> String {
    fmt_plays_in(locale(), n)
}

pub fn fmt_days_in(loc: Locale, n: u32) -> String {
    format!("{n} {}", plural_forms(loc, u64::from(n), &stats_in(loc).days_forms))
}

pub fn fmt_days(n: u32) -> String {
    fmt_days_in(locale(), n)
}

pub fn context_label_in(loc: Locale, key: &str) -> &'static str {
    let s = stats_in(loc);
    match key.to_ascii_lowercase().as_str() {
        "home_section" | "home" => s.ctx_home,
        "album" | "release" => s.ctx_album,
        "playlist" => s.ctx_playlist,
        "artist" => s.ctx_artist,
        "radio" | "wave" => s.ctx_radio,
        "mix" | "daily" => s.ctx_mix,
        "search" => s.ctx_search,
        "library" => s.ctx_library,
        "queue" => s.ctx_queue,
        _ => s.ctx_other,
    }
}

pub fn context_label(key: &str) -> &'static str {
    context_label_in(locale(), key)
}

pub fn format_label_in(loc: Locale, group: &str) -> &'static str {
    let s = stats_in(loc);
    match group {
        "lossless" => s.fmt_lossless,
        "opus" => s.fmt_opus,
        "mp3" => s.fmt_mp3,
        "aac" => s.fmt_aac,
        "vorbis" => s.fmt_vorbis,
        _ => s.fmt_other,
    }
}

pub fn format_label(group: &str) -> &'static str {
    format_label_in(locale(), group)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_durations_and_plurals_in_both_locales() {
        assert_eq!(fmt_duration_in(Locale::Ru, 45_000), "45 с");
        assert_eq!(fmt_duration_in(Locale::Ru, 15 * 60_000), "15 мин");
        assert_eq!(fmt_duration_in(Locale::Ru, (2 * 60 + 5) * 60_000), "2 ч 5 мин");
        assert_eq!(fmt_duration_in(Locale::En, 3 * 3600_000), "3 h");
        assert_eq!(fmt_plays_in(Locale::Ru, 1), "1 прослушивание");
        assert_eq!(fmt_plays_in(Locale::Ru, 3), "3 прослушивания");
        assert_eq!(fmt_plays_in(Locale::Ru, 5), "5 прослушиваний");
        assert_eq!(fmt_plays_in(Locale::En, 1), "1 play");
        assert_eq!(fmt_plays_in(Locale::En, 2), "2 plays");
    }
}
