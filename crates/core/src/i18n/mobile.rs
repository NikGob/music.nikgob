//! Phone UI (crates/mobile).

use std::time::Duration;

use super::{Locale, common_in, locale};

/// Static strings: phone UI (crates/mobile).
pub struct MobileStrings {
    // The output sheet (crates/mobile output.rs, host.rs).
    pub this_phone: &'static str,
    pub phone_device_name: &'static str,
    pub network_map: &'static str,
    // Shared parts (crates/mobile parts.rs).
    pub nothing_found: &'static str,
    // Dialogs (queue.rs, menu.rs, library.rs).
    pub save_queue_title: &'static str,
    pub new_playlist: &'static str,
    pub name_placeholder: &'static str,
    pub enter_name: &'static str,
    pub create: &'static str,
    // Library chips and tools (library.rs).
    pub chip_playlists: &'static str,
    pub chip_albums: &'static str,
    pub chip_artists: &'static str,
    pub chip_tracks: &'static str,
    pub layout_grid: &'static str,
    pub layout_list: &'static str,
    pub sort_by_artist: &'static str,
    pub sort_by_title: &'static str,
    pub sort_by_album: &'static str,
    pub sort_by_year: &'static str,
    pub sort_recently_added: &'static str,
    pub sort_by_duration: &'static str,
    // Search sections (search.rs).
    pub section_top_result: &'static str,
    // Settings (settings.rs).
    pub all_settings: &'static str,
    pub group_look: &'static str,
    pub theme_system: &'static str,
    pub theme_dark: &'static str,
    pub theme_light: &'static str,
    pub reduced_motion: &'static str,
    pub sign_out: &'static str,
    pub group_mesh: &'static str,
    pub my_devices: &'static str,
    pub group_favorites: &'static str,
    pub invitation: &'static str,
    pub connect: &'static str,
    // The track menu's tiles (menu.rs).
    pub tile_play_next: &'static str,
    pub tile_to_queue: &'static str,
    pub tile_to_playlist: &'static str,
    // Detail pages (detail.rs).
    pub artist_radio: &'static str,
    pub popular_tracks: &'static str,
    pub singles_eps: &'static str,
    pub download_missing: &'static str,
    // Player & lyrics (player.rs, sheets.rs).
    pub cover_gestures_title: &'static str,
    pub cover_gestures_sub: &'static str,
    pub lyrics_sources: &'static str,
    pub lyrics_display: &'static str,
    pub lyrics_settings: &'static str,
    pub fullscreen: &'static str,
    pub exit_fullscreen: &'static str,
    // Search history & placement (search.rs, settings.rs).
    pub recent_searches: &'static str,
    pub clear_history: &'static str,
    pub search_empty_hint: &'static str,
    pub search_placement: &'static str,
    pub search_in_bar: &'static str,
    pub search_on_top: &'static str,
    // Mobile Settings categories & rows (settings.rs).
    pub cat_player_look: &'static str,
    pub cat_player_look_sub: &'static str,
    pub cat_lyrics: &'static str,
    pub cat_lyrics_sub: &'static str,
    pub cat_sound: &'static str,
    pub cat_sound_sub: &'static str,
    pub cat_library: &'static str,
    pub cat_library_sub: &'static str,
    pub cat_storage: &'static str,
    pub cat_storage_sub: &'static str,
    pub cat_services: &'static str,
    pub cat_services_sub: &'static str,
    pub cat_mesh: &'static str,
    pub cat_mesh_sub: &'static str,
    pub cat_system: &'static str,
    pub cat_system_sub: &'static str,
    pub group_player: &'static str,
    pub group_navigation: &'static str,
    pub group_playback: &'static str,
    pub group_lyrics_style: &'static str,
    pub group_lyrics_layout: &'static str,
    pub spotify_setup: &'static str,
    pub spotify_no_browser: &'static str,
    pub spotify_fallback: &'static str,
    pub group_services: &'static str,
    pub group_storage: &'static str,
    pub cover_shape: &'static str,
    pub cover_spin: &'static str,
    pub cover_pulse: &'static str,
    pub cover_pause_morph: &'static str,
    pub progress_wave: &'static str,
    pub ambient_bg: &'static str,
    pub show_bitrate: &'static str,
    pub gapless: &'static str,
    pub normalization: &'static str,
    pub autoplay: &'static str,
    pub equalizer: &'static str,
    pub speed_control: &'static str,
    pub keep_timbre: &'static str,
    pub lyrics_scale: &'static str,
    pub lyrics_soft_edges: &'static str,
    pub lyrics_glow: &'static str,
    pub lyrics_cascade: &'static str,
    pub lyrics_style_karaoke: &'static str,
    pub lyrics_style_focus: &'static str,
    pub lyrics_style_wave: &'static str,
    pub lyrics_unit: &'static str,
    pub lyrics_unit_letters: &'static str,
    pub lyrics_unit_syllables: &'static str,
    pub lyrics_unit_words: &'static str,
    pub mixes_downloaded_only: &'static str,
    pub library_only_downloaded: &'static str,
    pub like_downloads: &'static str,
    pub push_likes: &'static str,
    pub stream_cache: &'static str,
    pub opus_bitrate: &'static str,
    pub open_downloads: &'static str,
    pub advanced_all_settings: &'static str,
    pub opus_only: &'static str,
    pub removing_flac: &'static str,
    pub remove_flac: &'static str,
    // Units, and the playlist's download rows (settings.rs, detail.rs).
    pub off: &'static str,
    pub mb: &'static str,
    pub gb: &'static str,
    pub kbps: &'static str,
    pub downloaded: &'static str,
    pub download_all: &'static str,
    pub pin_remove: &'static str,
    pub pin_download: &'static str,
    pub pin_downloaded: &'static str,
    pub pin_not_downloaded: &'static str,
    // History & stats shortcuts (home.rs, library.rs, history view).
    pub history: &'static str,
    pub stats: &'static str,
    pub history_empty: &'static str,
    pub history_today: &'static str,
    pub history_yesterday: &'static str,
    pub history_this_week: &'static str,
    pub history_earlier: &'static str,
    // Offline mode & downloaded-only UX.
    pub offline_mode: &'static str,
    pub offline_mode_sub: &'static str,
    pub offline_banner: &'static str,
    pub downloaded_only_chip: &'static str,
    pub offline_skipped_toast: &'static str,
    pub offline_cannot_play_toast: &'static str,
    // Playlist download status clarity.
    pub confirm_downloads: &'static str,
    pub in_wishlist: &'static str,
    // Sleep timer modal dialog (Metrolist-style).
    pub sleep_set_default: &'static str,
    pub sleep_default_saved: &'static str,
    pub sleep_track_end: &'static str,
    pub sleep_queue_end: &'static str,
    pub sleep_reset: &'static str,
    pub sleep_cancel: &'static str,
    pub sleep_ok: &'static str,
    // Lyrics controls & settings.
    pub lyrics_center: &'static str,
    pub lyrics_wave_syllables_only: &'static str,
    pub lyrics_wave_syllables_only_sub: &'static str,
    pub lyrics_lead_label: &'static str,
    // Notifications.
    pub download_toasts: &'static str,
}

pub static RU: MobileStrings = MobileStrings {
    this_phone: "Этот телефон",
    phone_device_name: "Телефон",
    network_map: "Карта сети",
    nothing_found: "Ничего не нашлось",
    save_queue_title: "Сохранить как плейлист",
    new_playlist: "Новый плейлист",
    name_placeholder: "Название",
    enter_name: "Введи название",
    create: "Создать",
    chip_playlists: "Плейлисты",
    chip_albums: "Альбомы",
    chip_artists: "Исполнители",
    chip_tracks: "Треки",
    layout_grid: "Сетка",
    layout_list: "Список",
    sort_by_artist: "По исполнителю",
    sort_by_title: "По названию",
    sort_by_album: "По альбому",
    sort_by_year: "По году",
    sort_recently_added: "Недавно добавленные",
    sort_by_duration: "По длительности",
    section_top_result: "Лучший результат",
    all_settings: "Все настройки",
    group_look: "Вид",
    theme_system: "Системная",
    theme_dark: "Тёмная",
    theme_light: "Светлая",
    reduced_motion: "Меньше движения",
    sign_out: "Выйти",
    group_mesh: "Mesh-сеть",
    my_devices: "Мои устройства",
    group_favorites: "Избранное",
    invitation: "Приглашение",
    connect: "Подключить",
    tile_play_next: "Следующим",
    tile_to_queue: "В очередь",
    tile_to_playlist: "В плейлист",
    artist_radio: "Радио исполнителя",
    popular_tracks: "Популярные треки",
    singles_eps: "Синглы и EP",
    download_missing: "Докачать недостающие",
    cover_gestures_title: "Жесты по обложке",
    cover_gestures_sub: "Двойной тап: −10с, лайк, +10с",
    lyrics_sources: "Источники текста",
    lyrics_display: "Отображение",
    lyrics_settings: "Настройки текста",
    fullscreen: "На весь экран",
    exit_fullscreen: "Выйти из полноэкранного",
    recent_searches: "Недавние поиски",
    clear_history: "Очистить",
    search_empty_hint: "Введи название трека, альбома или исполнителя",
    search_placement: "Расположение Поиска",
    search_in_bar: "В нижней панели",
    search_on_top: "Строкой сверху",
    cat_player_look: "Внешний вид и плеер",
    cat_player_look_sub: "Обложка, фон, жесты, Поиск",
    cat_lyrics: "Текст песен",
    cat_lyrics_sub: "Подсветка, размер, мягкие края",
    cat_sound: "Звук и воспроизведение",
    cat_sound_sub: "Переходы, скорость, эквалайзер",
    cat_library: "Библиотека и рекомендации",
    cat_library_sub: "Миксы, лайки, рекомендации",
    cat_storage: "Загрузки и память",
    cat_storage_sub: "Формат Opus, кэш, очистка",
    cat_services: "Сервисы и аккаунты",
    cat_services_sub: "YouTube Music, Deezer, Spotify, SoundCloud",
    cat_mesh: "Устройства и Mesh-сеть",
    cat_mesh_sub: "Синхронизация, профиль, приглашения",
    cat_system: "О приложении и расширенные",
    cat_system_sub: "Язык, все параметры",
    group_player: "Плеер",
    group_navigation: "Навигация",
    group_playback: "Воспроизведение",
    group_lyrics_style: "Подсветка",
    group_lyrics_layout: "Оформление текста",
    spotify_setup: "Нужен Premium. Создай приложение на developer.spotify.com/dashboard, включи Web API и Web Playback SDK. Укажи адрес возврата http://127.0.0.1:8989/login и введи Client ID.",
    spotify_no_browser: "Не удалось открыть браузер для входа в Spotify. Проверь браузер по умолчанию.",
    spotify_fallback: "Пока звук Spotify недоступен, плеер ищет треки в YouTube Music.",
    group_services: "Стриминги",
    group_storage: "Хранилище",
    cover_shape: "Форма обложки",
    cover_spin: "Вращение обложки",
    cover_pulse: "Пульсация в такт",
    cover_pause_morph: "Квадрат на паузе",
    progress_wave: "Волна на полосе прогресса",
    ambient_bg: "Подсветка фона",
    show_bitrate: "Показывать битрейт",
    gapless: "Без пауз между треками",
    normalization: "Выравнивание громкости",
    autoplay: "Автовоспроизведение",
    equalizer: "Эквалайзер",
    speed_control: "Скорость воспроизведения",
    keep_timbre: "Сохранять тембр голоса",
    lyrics_scale: "Размер текста",
    lyrics_soft_edges: "Мягкие края",
    lyrics_glow: "Свечение строки",
    lyrics_cascade: "Каскадный скролл",
    lyrics_style_karaoke: "Караоке",
    lyrics_style_focus: "Фокус",
    lyrics_style_wave: "Волна",
    lyrics_unit: "Шаг подсветки",
    lyrics_unit_letters: "По буквам",
    lyrics_unit_syllables: "По слогам",
    lyrics_unit_words: "По словам",
    mixes_downloaded_only: "Миксы только из скачанного",
    library_only_downloaded: "Только скачанные треки",
    like_downloads: "Скачивать при лайке",
    push_likes: "Отправлять лайки в сервисы",
    stream_cache: "Кэш стримов",
    opus_bitrate: "Битрейт Opus",
    open_downloads: "Открыть Загрузки",
    advanced_all_settings: "Полный список настроек",
    opus_only: "Только Opus (без FLAC)",
    removing_flac: "Удаление FLAC и перевод в Opus…",
    remove_flac: "Удалить FLAC с телефона",
    off: "Выкл",
    mb: "МБ",
    gb: "ГБ",
    kbps: "кбит/с",
    downloaded: "Скачано",
    download_all: "Скачать все",
    pin_remove: "Убрать из загрузок на телефоне",
    pin_download: "Скачать на телефон",
    pin_downloaded: "Скачано на телефон",
    pin_not_downloaded: "Не скачано",
    history: "История",
    stats: "Статистика",
    history_empty: "История прослушиваний пока пуста",
    history_today: "Сегодня",
    history_yesterday: "Вчера",
    history_this_week: "На этой неделе",
    history_earlier: "Ранее",
    offline_mode: "Автономный режим",
    offline_mode_sub: "Без сети — играть только скачанное",
    offline_banner: "Нет сети — работают скачанные треки",
    downloaded_only_chip: "Скачанное",
    offline_skipped_toast: "Нет сети — пропущены нескачанные треки",
    offline_cannot_play_toast: "Трек не скачан, а сети сейчас нет",
    confirm_downloads: "Подтвердить загрузки",
    in_wishlist: "В «Хочу скачать»",
    sleep_set_default: "Установить по умолчанию",
    sleep_default_saved: "По умолчанию",
    sleep_track_end: "Конец трека",
    sleep_queue_end: "Конец очереди",
    sleep_reset: "Сбросить",
    sleep_cancel: "Отмена",
    sleep_ok: "OK",
    lyrics_center: "Текст по центру",
    lyrics_wave_syllables_only: "Только с пословным таймингом",
    lyrics_wave_syllables_only_sub: "Для обычных строк показывать спокойный фокус",
    lyrics_lead_label: "Смещение тайминга",
    download_toasts: "Уведомления о загрузках",
};

pub static EN: MobileStrings = MobileStrings {
    this_phone: "This phone",
    phone_device_name: "Phone",
    network_map: "Network map",
    nothing_found: "Nothing found",
    save_queue_title: "Save as playlist",
    new_playlist: "New playlist…",
    name_placeholder: "Name",
    enter_name: "Enter a name",
    create: "Create",
    chip_playlists: "Playlists",
    chip_albums: "Albums",
    chip_artists: "Artists",
    chip_tracks: "Tracks",
    layout_grid: "Grid",
    layout_list: "List",
    sort_by_artist: "By artist",
    sort_by_title: "By title",
    sort_by_album: "By album",
    sort_by_year: "By year",
    sort_recently_added: "Recently added",
    sort_by_duration: "By duration",
    section_top_result: "Top result",
    all_settings: "All settings",
    group_look: "Appearance",
    theme_system: "System",
    theme_dark: "Dark",
    theme_light: "Light",
    reduced_motion: "Reduced motion",
    sign_out: "Sign out",
    group_mesh: "Mesh",
    my_devices: "My devices",
    group_favorites: "Favorites",
    invitation: "Invitation",
    connect: "Connect",
    tile_play_next: "Play next",
    tile_to_queue: "Add to queue",
    tile_to_playlist: "Add to playlist…",
    artist_radio: "Artist radio",
    popular_tracks: "Popular tracks",
    singles_eps: "Singles and EPs",
    download_missing: "Download missing",
    cover_gestures_title: "Cover gestures",
    cover_gestures_sub: "Double-tap: −10s, like, +10s",
    lyrics_sources: "Lyrics sources",
    lyrics_display: "Display",
    lyrics_settings: "Lyrics settings",
    fullscreen: "Fullscreen",
    exit_fullscreen: "Exit fullscreen",
    recent_searches: "Recent searches",
    clear_history: "Clear",
    search_empty_hint: "Search for a song, album, or artist",
    search_placement: "Search placement",
    search_in_bar: "Bottom bar tab",
    search_on_top: "Top search bar",
    cat_player_look: "Appearance & player",
    cat_player_look_sub: "Cover, ambient, gestures, Search",
    cat_lyrics: "Lyrics",
    cat_lyrics_sub: "Highlight style, scale, soft edges",
    cat_sound: "Sound & playback",
    cat_sound_sub: "Transitions, speed, equalizer",
    cat_library: "Library & recommendations",
    cat_library_sub: "Mixes, likes, recommendations",
    cat_storage: "Downloads & storage",
    cat_storage_sub: "Opus quality, cache, cleanup",
    cat_services: "Services & accounts",
    cat_services_sub: "YouTube Music, Deezer, Spotify, SoundCloud",
    cat_mesh: "Devices & Mesh",
    cat_mesh_sub: "Sync, storage profile, invites",
    cat_system: "About & advanced",
    cat_system_sub: "Language, all parameters",
    group_player: "Player",
    group_navigation: "Navigation",
    group_playback: "Playback",
    group_lyrics_style: "Highlight",
    group_lyrics_layout: "Text appearance",
    spotify_setup: "Premium required. Create an app at developer.spotify.com/dashboard, enable Web API and Web Playback SDK, set the redirect URI to http://127.0.0.1:8989/login and enter the Client ID.",
    spotify_no_browser: "Couldn’t open Spotify sign-in. Check your default browser.",
    spotify_fallback: "While Spotify audio is unavailable, the player looks for tracks on YouTube Music.",
    group_services: "Streaming services",
    group_storage: "Storage",
    cover_shape: "Cover shape",
    cover_spin: "Cover rotation",
    cover_pulse: "Beat pulse",
    cover_pause_morph: "Square on pause",
    progress_wave: "Wavy progress bar",
    ambient_bg: "Ambient background",
    show_bitrate: "Show bitrate",
    gapless: "Gapless playback",
    normalization: "Volume normalization",
    autoplay: "Autoplay",
    equalizer: "Equalizer",
    speed_control: "Playback speed",
    keep_timbre: "Preserve voice pitch",
    lyrics_scale: "Text size",
    lyrics_soft_edges: "Soft edges",
    lyrics_glow: "Line glow",
    lyrics_cascade: "Cascade scroll",
    lyrics_style_karaoke: "Karaoke",
    lyrics_style_focus: "Focus",
    lyrics_style_wave: "Wave",
    lyrics_unit: "Highlight unit",
    lyrics_unit_letters: "By letters",
    lyrics_unit_syllables: "By syllables",
    lyrics_unit_words: "By words",
    mixes_downloaded_only: "Downloaded-only mixes",
    library_only_downloaded: "Downloaded tracks only",
    like_downloads: "Download on like",
    push_likes: "Sync likes to services",
    stream_cache: "Stream cache",
    opus_bitrate: "Opus bitrate",
    open_downloads: "Open Downloads",
    advanced_all_settings: "Full desktop settings",
    opus_only: "Opus only (no FLAC)",
    removing_flac: "Removing FLAC and converting to Opus…",
    remove_flac: "Remove FLAC from phone",
    off: "Off",
    mb: "MB",
    gb: "GB",
    kbps: "kbps",
    downloaded: "Downloaded",
    download_all: "Download all",
    pin_remove: "Remove from phone downloads",
    pin_download: "Download to phone",
    pin_downloaded: "Downloaded on phone",
    pin_not_downloaded: "Not downloaded",
    history: "History",
    stats: "Statistics",
    history_empty: "No listening history yet",
    history_today: "Today",
    history_yesterday: "Yesterday",
    history_this_week: "This week",
    history_earlier: "Earlier",
    offline_mode: "Offline mode",
    offline_mode_sub: "Stay offline and play downloaded tracks only",
    offline_banner: "Offline — playing downloaded tracks",
    downloaded_only_chip: "Downloaded",
    offline_skipped_toast: "Offline — skipped undownloaded tracks",
    offline_cannot_play_toast: "Track isn't downloaded and you're offline",
    confirm_downloads: "Confirm downloads",
    in_wishlist: "In Wishlist",
    sleep_set_default: "Set as default",
    sleep_default_saved: "Default",
    sleep_track_end: "End of track",
    sleep_queue_end: "End of queue",
    sleep_reset: "Reset",
    sleep_cancel: "Cancel",
    sleep_ok: "OK",
    lyrics_center: "Center-align lyrics",
    lyrics_wave_syllables_only: "Word-timed tracks only",
    lyrics_wave_syllables_only_sub: "Use calm focus on line-synced lyrics",
    lyrics_lead_label: "Timing offset",
    download_toasts: "Download notifications",
};

locale_table! {
    /// Returns these strings for `loc`.
    mobile_in -> MobileStrings,
    /// Returns these strings for the active process locale.
    mobile,
    { Ru => RU, En => EN }
}

/// Human-readable download status for a playlist: «Скачано 121 из 128» /
/// "Downloaded 121 of 128".
pub fn fmt_downloaded_of_in(loc: Locale, done: usize, total: usize) -> String {
    match loc {
        Locale::Ru => format!("Скачано {done} из {total}"),
        Locale::En => format!("Downloaded {done} of {total}"),
    }
}

/// Formats partial playlist download status in the active locale.
pub fn fmt_downloaded_of(done: usize, total: usize) -> String {
    fmt_downloaded_of_in(locale(), done, total)
}

/// A total length as the phone writes it: «52 мин», «1 ч 12 мин» ("52 min", "1 hr 12 min").
pub fn fmt_total_in(loc: Locale, d: Duration) -> String {
    let c = common_in(loc);
    let m = (d.as_secs() + 30) / 60;
    if m >= 60 {
        format!("{} {} {} {}", m / 60, c.hr_short, m % 60, c.min_short)
    } else {
        format!("{m} {}", c.min_short)
    }
}

/// Formats a total length in the active locale.
pub fn fmt_total(d: Duration) -> String {
    fmt_total_in(locale(), d)
}

/// A stream-cache size as the phone writes it: «512 МБ», «1 ГБ», «Выкл»
/// ("512 MB", "1 GB", "Off").
pub fn fmt_cache_in(loc: Locale, mb: u32) -> String {
    let m = mobile_in(loc);
    if mb == 0 {
        m.off.to_owned()
    } else if mb % 1024 == 0 {
        format!("{} {}", mb / 1024, m.gb)
    } else {
        format!("{mb} {}", m.mb)
    }
}

/// A bitrate as the phone writes it: «192 кбит/с» ("192 kbps").
pub fn fmt_kbps_in(loc: Locale, kbps: u32) -> String {
    format!("{kbps} {}", mobile_in(loc).kbps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_exist_in_both_locales() {
        for loc in Locale::ALL {
            let m = mobile_in(loc);
            assert!(!m.this_phone.is_empty() && !m.chip_tracks.is_empty() && !m.connect.is_empty());
            assert!(!m.save_queue_title.is_empty() && !m.artist_radio.is_empty() && !m.singles_eps.is_empty());
            assert!(!m.cover_gestures_title.is_empty() && !m.recent_searches.is_empty() && !m.cat_player_look.is_empty());
            assert!(!m.off.is_empty() && !m.mb.is_empty() && !m.gb.is_empty() && !m.kbps.is_empty());
            assert!(!m.downloaded.is_empty() && !m.download_all.is_empty() && !m.pin_remove.is_empty());
        }
        assert_eq!(mobile_in(Locale::Ru).cat_player_look_sub, "Обложка, фон, жесты, Поиск");
        assert_eq!(mobile_in(Locale::En).cat_player_look_sub, "Cover, ambient, gestures, Search");
        assert_eq!(mobile_in(Locale::Ru).cat_library_sub, "Миксы, лайки, рекомендации");
        assert_eq!(mobile_in(Locale::En).cat_library_sub, "Mixes, likes, recommendations");
        assert_eq!(mobile_in(Locale::Ru).this_phone, "Этот телефон");
        assert_eq!(mobile_in(Locale::En).this_phone, "This phone");
        assert_eq!(mobile_in(Locale::Ru).chip_tracks, "Треки");
        assert_eq!(mobile_in(Locale::En).chip_tracks, "Tracks");
        assert_eq!(mobile_in(Locale::Ru).tile_to_queue, "В очередь");
        assert_eq!(mobile_in(Locale::En).tile_to_queue, "Add to queue");
        assert_eq!(fmt_downloaded_of_in(Locale::Ru, 121, 128), "Скачано 121 из 128");
        assert_eq!(fmt_downloaded_of_in(Locale::En, 121, 128), "Downloaded 121 of 128");
    }

    #[test]
    fn totals_read_both_locales() {
        assert_eq!(fmt_total_in(Locale::Ru, Duration::from_secs(52 * 60 + 10)), "52 мин");
        assert_eq!(fmt_total_in(Locale::Ru, Duration::from_secs(72 * 60)), "1 ч 12 мин");
        assert_eq!(fmt_total_in(Locale::En, Duration::from_secs(52 * 60 + 10)), "52 min");
        assert_eq!(fmt_total_in(Locale::En, Duration::from_secs(72 * 60)), "1 hr 12 min");
    }

    /// The cache sizes and bitrates the storage screen shows read in the
    /// user's own units, not English ones.
    #[test]
    fn storage_sizes_read_in_both_locales() {
        assert_eq!(fmt_cache_in(Locale::Ru, 0), "Выкл");
        assert_eq!(fmt_cache_in(Locale::En, 0), "Off");
        assert_eq!(fmt_cache_in(Locale::Ru, 512), "512 МБ");
        assert_eq!(fmt_cache_in(Locale::En, 512), "512 MB");
        assert_eq!(fmt_cache_in(Locale::Ru, 1024), "1 ГБ");
        assert_eq!(fmt_cache_in(Locale::En, 2048), "2 GB");
        assert_eq!(fmt_kbps_in(Locale::Ru, 192), "192 кбит/с");
        assert_eq!(fmt_kbps_in(Locale::En, 192), "192 kbps");
    }
}
