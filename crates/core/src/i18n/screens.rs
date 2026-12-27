//! Screens, panes and dialogs: now playing, queue pane, sweep, find song, tag editor, output, sleep timer.

use super::{Locale, PluralForms, common_in, locale};

/// Static strings: screens, panes and dialogs: now playing, queue pane, sweep, find song, tag editor, output, sleep timer.
pub struct ScreensStrings {
    // The supporting pane's tabs.
    pub pane_lyrics_tab: &'static str,
    pub pane_info_tab: &'static str,
    pub close_esc: &'static str,
    // The queue pane.
    pub remove_from_queue: &'static str,
    pub played_section: &'static str,
    pub next_section: &'static str,
    pub nothing_next: &'static str,
    pub autoplay: &'static str,
    pub autoplay_on_hover: &'static str,
    pub autoplay_off_hover: &'static str,
    pub autoplay_running: &'static str,
    pub radio_running: &'static str,
    pub configure_autoplay: &'static str,
    pub wave_hover: &'static str,
    pub picking_more: &'static str,
    // The track's info.
    pub info_title: &'static str,
    pub source_row: &'static str,
    pub quality: &'static str,
    pub file_row: &'static str,
    pub show_in_folder: &'static str,
    pub copy_path: &'static str,
    pub edit_tags: &'static str,
    pub download: &'static str,
    // «Найти песню…» / «Другая версия…».
    pub find_song_hint: &'static str,
    pub other_version_hint: &'static str,
    pub find_song_title: &'static str,
    pub other_version_title: &'static str,
    pub find_song_context: &'static str,
    pub clip_cap: &'static str,
    pub clip_word: &'static str,
    pub current_word: &'static str,
    pub where_replace: &'static str,
    pub scope_here: &'static str,
    pub scope_youtube: &'static str,
    pub hint_clip_youtube: &'static str,
    pub hint_song_youtube: &'static str,
    pub hint_clip_here: &'static str,
    pub hint_song_here: &'static str,
    pub replacing: &'static str,
    pub replace: &'static str,
    pub searching_songs: &'static str,
    pub write_query: &'static str,
    pub nothing_found: &'static str,
    pub preview_tip: &'static str,
    pub pause_tip: &'static str,
    // The tag editor.
    pub tags_title: &'static str,
    pub tag_album_artist: &'static str,
    pub tag_year: &'static str,
    pub tag_track_no: &'static str,
    pub tag_disc_no: &'static str,
    pub tag_genre: &'static str,
    pub tag_lookup: &'static str,
    pub tag_suggestions: &'static str,
    // Menus, the save-queue dialog, the output popover.
    pub menu_visualizer: &'static str,
    pub menu_trash: &'static str,
    pub menu_youtube: &'static str,
    pub play_where: &'static str,
    pub sound_window: &'static str,
    pub save_queue_title: &'static str,
    pub enter_name: &'static str,
    pub mute_tooltip: &'static str,
    pub system_device: &'static str,
    pub this_computer: &'static str,
    pub output_devices: &'static str,
    pub move_queue_here: &'static str,
    pub move_here: &'static str,
    pub guest: &'static str,
    pub network_map: &'static str,
    // Picking up what another device plays.
    pub continue_short: &'static str,
    pub continue_from: &'static str,
    pub dismiss: &'static str,
    // The sleep timer.
    pub sleep_timer: &'static str,
    pub sleep_off: &'static str,
    pub sleep_track_end: &'static str,
    pub sleep_album_end: &'static str,
    pub sleep_playlist_end: &'static str,
    pub sleep_queue_end: &'static str,
    pub sleep_configure: &'static str,
    pub sleep_ramp_label: &'static str,
    pub sleep_ramp_hint: &'static str,
    pub sleep_start: &'static str,
    pub hours: PluralForms,
    pub minutes: PluralForms,
    // The sound quality section.
    pub real_band: &'static str,
    // The visualizer.
    pub viz_fullscreen: &'static str,
    pub viz_close: &'static str,
    // Local client access and pairing.
    pub mcp_pair_title: &'static str,
    pub mcp_pair_body: &'static str,
    pub mcp_pair_subtitle_phone: &'static str,
    pub mcp_pair_owner_requested: &'static str,
    pub mcp_pair_control_requested: &'static str,
    pub mcp_pair_revoke_hint_phone: &'static str,
    pub mcp_clients: &'static str,
    pub mcp_revoked: &'static str,
    pub mcp_last_used: &'static str,
    pub mcp_created: &'static str,
    pub mcp_pair_access: &'static str,
    pub mcp_scope_owner: &'static str,
    pub mcp_scope_control: &'static str,
    pub mcp_scope_guest: &'static str,
    pub mcp_scope_owner_hint: &'static str,
    pub mcp_scope_control_hint: &'static str,
    pub mcp_scope_guest_hint: &'static str,
    pub mcp_pair_revoke_hint: &'static str,
    pub mcp_pair_deny: &'static str,
    pub mcp_pair_allow: &'static str,
    pub mcp_approval_title: &'static str,
    pub mcp_approval_subtitle: &'static str,
    pub mcp_approval_approve: &'static str,
    pub mcp_approval_reversible: &'static str,
    pub mcp_approval_irreversible: &'static str,
    pub mcp_action_trash: &'static str,
    pub mcp_action_retag: &'static str,
    pub mcp_action_playlist_remove: &'static str,
    pub mcp_action_playlist_rename: &'static str,
    pub mcp_action_playlist_delete: &'static str,
}

pub static RU: ScreensStrings = ScreensStrings {
    pane_lyrics_tab: "Текст",
    pane_info_tab: "Инфо",
    close_esc: "Закрыть (Esc)",
    remove_from_queue: "Убрать из очереди",
    played_section: "Ранее",
    next_section: "Далее",
    nothing_next: "Дальше ничего нет",
    autoplay: "Автовоспроизведение",
    autoplay_on_hover: "Когда очередь кончится, она продолжится похожим",
    autoplay_off_hover: "Очередь закончится на последнем треке",
    autoplay_running: "Автовоспроизведение: дописывается, пока играет",
    radio_running: "Дописывается сама, пока играет",
    configure_autoplay: "Настроить автовоспроизведение…",
    wave_hover: "Подстраивается под тебя, пока играет",
    picking_more: "Подбираю ещё…",
    info_title: "Источник и качество",
    source_row: "Источник",
    quality: "Качество",
    file_row: "Файл",
    show_in_folder: "Показать в папке",
    copy_path: "Скопировать путь",
    edit_tags: "Редактировать теги…",
    download: "Скачать",
    find_song_hint: "Найти песню…",
    other_version_hint: "Другая версия…",
    find_song_title: "Найти песню",
    other_version_title: "Другая версия",
    find_song_context: "Найти песню",
    clip_cap: "Клип",
    clip_word: "клип",
    current_word: "Сейчас",
    where_replace: "Где заменить",
    scope_here: "Только здесь",
    scope_youtube: "И в YouTube Music",
    hint_clip_youtube: "Клип уйдёт из лайков YouTube Music, лайк получит песня",
    hint_song_youtube: "Лайк в YouTube Music перейдёт на эту песню",
    hint_clip_here: "Лайк в YouTube Music останется на клипе",
    hint_song_here: "В YouTube Music ничего не изменится",
    replacing: "Заменяю…",
    replace: "Заменить",
    searching_songs: "Ищу песни…",
    write_query: "Напиши название и исполнителя",
    nothing_found: "Ничего не нашлось — попробуй иначе",
    preview_tip: "Послушать",
    pause_tip: "Пауза",
    tags_title: "Теги",
    tag_album_artist: "Исполнитель альбома",
    tag_year: "Год",
    tag_track_no: "Трек №",
    tag_disc_no: "Диск №",
    tag_genre: "Жанр",
    tag_lookup: "Найти в MusicBrainz",
    tag_suggestions: "Варианты из MusicBrainz",
    menu_visualizer: "Визуализатор",
    menu_trash: "Удалить из библиотеки",
    menu_youtube: "Включить с YouTube",
    play_where: "Где играть",
    sound_window: "Скорость и эквалайзер",
    save_queue_title: "Сохранить очередь",
    enter_name: "Введи название",
    mute_tooltip: "Без звука",
    system_device: "Системное по умолчанию",
    this_computer: "Этот компьютер",
    output_devices: "Устройства вывода",
    move_queue_here: "Перенести мою очередь сюда",
    move_here: "Перенести сюда",
    guest: "Гость",
    network_map: "Карта сети",
    continue_short: "Продолжить",
    continue_from: "Продолжить с",
    dismiss: "Скрыть",
    sleep_timer: "Таймер сна",
    sleep_off: "Выключить таймер",
    sleep_track_end: "До конца трека",
    sleep_album_end: "До конца альбома",
    sleep_playlist_end: "До конца плейлиста",
    sleep_queue_end: "До конца очереди",
    sleep_configure: "Настроить таймер…",
    sleep_ramp_label: "Плавно ко сну",
    sleep_ramp_hint: "Постепенно снижает темп и энергию треков к концу таймера",
    sleep_start: "Запустить",
    hours: PluralForms { one: "час", few: "часа", many: "часов" },
    minutes: PluralForms { one: "минута", few: "минуты", many: "минут" },
    real_band: "Реальная полоса",
    viz_fullscreen: "Во весь экран (F11)",
    viz_close: "Закрыть (Esc, F12)",
    mcp_pair_title: "Подключить AI-клиент?",
    mcp_pair_body: "Приложение на этом компьютере просит доступ к плееру. Разреши доступ, только если ты сам запустил приложение.",
    mcp_pair_subtitle_phone: "Приложение на этом телефоне просит доступ к плееру.",
    mcp_pair_owner_requested: "Клиент запросил полный доступ",
    mcp_pair_control_requested: "Клиент запросил доступ к управлению",
    mcp_pair_revoke_hint_phone: "Чтобы отозвать доступ, открой Настройки → Клиенты MCP.",
    mcp_clients: "Клиенты MCP",
    mcp_revoked: "Доступ отозван",
    mcp_last_used: "Последний запрос",
    mcp_created: "Подключён",
    mcp_pair_access: "Доступ",
    mcp_scope_owner: "Владелец",
    mcp_scope_control: "Управление",
    mcp_scope_guest: "Гость",
    mcp_scope_owner_hint: "Полный доступ: плеер, лайки, плейлисты и загрузки (удаление и правка тегов требуют подтверждения)",
    mcp_scope_control_hint: "Библиотека, статистика, поиск и плеер — без правки библиотеки и удаления",
    mcp_scope_guest_hint: "Только каталог и плеер — без статистики, лайков и настроек",
    mcp_pair_revoke_hint: "Чтобы отозвать доступ, открой Настройки → Система → Подробно → API и MCP.",
    mcp_pair_deny: "Отклонить",
    mcp_pair_allow: "Разрешить",
    mcp_approval_title: "Подтвердить действие AI-клиента?",
    mcp_approval_subtitle: "AI-клиент хочет внести изменения. Подтверди, только если ты сам попросил об этом.",
    mcp_approval_approve: "Подтвердить",
    mcp_approval_reversible: "Можно отменить в Корзине",
    mcp_approval_irreversible: "Действие нельзя отменить",
    mcp_action_trash: "Перемещение в Корзину",
    mcp_action_retag: "Изменение тегов",
    mcp_action_playlist_remove: "Удаление из плейлиста",
    mcp_action_playlist_rename: "Переименование плейлиста",
    mcp_action_playlist_delete: "Удаление плейлиста",
};

pub static EN: ScreensStrings = ScreensStrings {
    pane_lyrics_tab: "Lyrics",
    pane_info_tab: "Info",
    close_esc: "Close (Esc)",
    remove_from_queue: "Remove from queue",
    played_section: "Earlier",
    next_section: "Up next",
    nothing_next: "Nothing up next",
    autoplay: "Autoplay",
    autoplay_on_hover: "Adds similar tracks when the queue ends.",
    autoplay_off_hover: "Playback stops after the last track in the queue.",
    autoplay_running: "Autoplay: keeps adding tracks as you listen.",
    radio_running: "Keeps adding tracks as you listen.",
    configure_autoplay: "Configure autoplay…",
    wave_hover: "Adapts to you as you listen.",
    picking_more: "Picking more…",
    info_title: "Source and quality",
    source_row: "Source",
    quality: "Quality",
    file_row: "File",
    show_in_folder: "Show in folder",
    copy_path: "Copy path",
    edit_tags: "Edit tags…",
    download: "Download",
    find_song_hint: "Find a song…",
    other_version_hint: "Another version…",
    find_song_title: "Find a song",
    other_version_title: "Another version",
    find_song_context: "Find a song",
    clip_cap: "Video",
    clip_word: "video",
    current_word: "Current",
    where_replace: "Where to replace",
    scope_here: "Only here",
    scope_youtube: "Also in YouTube Music",
    hint_clip_youtube: "Removes the video's like in YouTube Music and likes the song instead.",
    hint_song_youtube: "Moves your YouTube Music like to this song.",
    hint_clip_here: "Keeps your YouTube Music like on the video.",
    hint_song_here: "Nothing changes in YouTube Music.",
    replacing: "Replacing…",
    replace: "Replace",
    searching_songs: "Searching for songs…",
    write_query: "Enter the song title and artist.",
    nothing_found: "Nothing found — try a different search.",
    preview_tip: "Play preview",
    pause_tip: "Pause",
    tags_title: "Tags",
    tag_album_artist: "Album artist",
    tag_year: "Year",
    tag_track_no: "Track #",
    tag_disc_no: "Disc #",
    tag_genre: "Genre",
    tag_lookup: "Look up on MusicBrainz",
    tag_suggestions: "Suggestions from MusicBrainz",
    menu_visualizer: "Visualizer",
    menu_trash: "Remove from library",
    menu_youtube: "Play from YouTube",
    play_where: "Play on device",
    sound_window: "Speed and equalizer",
    save_queue_title: "Save queue",
    enter_name: "Enter a name",
    mute_tooltip: "Mute",
    system_device: "System default",
    this_computer: "This computer",
    output_devices: "Output devices",
    move_queue_here: "Move my queue here",
    move_here: "Move here",
    guest: "Guest",
    network_map: "Network map",
    continue_short: "Continue",
    continue_from: "Continue from",
    dismiss: "Dismiss",
    sleep_timer: "Sleep timer",
    sleep_off: "Turn off timer",
    sleep_track_end: "When the track ends",
    sleep_album_end: "When the album ends",
    sleep_playlist_end: "When the playlist ends",
    sleep_queue_end: "When the queue ends",
    sleep_configure: "Custom timer…",
    sleep_ramp_label: "Sleep Ramp",
    sleep_ramp_hint: "Gradually lowers track tempo and energy until pause",
    sleep_start: "Start timer",
    hours: PluralForms { one: "hour", few: "hours", many: "hours" },
    minutes: PluralForms { one: "minute", few: "minutes", many: "minutes" },
    real_band: "Actual bandwidth",
    viz_fullscreen: "Fullscreen (F11)",
    viz_close: "Close (Esc, F12)",
    mcp_pair_title: "Connect AI client?",
    mcp_pair_body: "An app on this computer wants access to the player. Allow access only if you started the app.",
    mcp_pair_subtitle_phone: "An app on this phone wants access to the player.",
    mcp_pair_owner_requested: "Client requested full access",
    mcp_pair_control_requested: "Client requested control access",
    mcp_pair_revoke_hint_phone: "To revoke access, go to Settings → MCP clients.",
    mcp_clients: "MCP clients",
    mcp_revoked: "Access revoked",
    mcp_last_used: "Last used",
    mcp_created: "Connected",
    mcp_pair_access: "Access",
    mcp_scope_owner: "Owner",
    mcp_scope_control: "Control",
    mcp_scope_guest: "Guest",
    mcp_scope_owner_hint: "Full access: playback, likes, playlists and downloads (deletion and tag edits require approval)",
    mcp_scope_control_hint: "Library, stats, search and playback — no library edits or deletion",
    mcp_scope_guest_hint: "Catalog and playback only — no stats, likes or settings",
    mcp_pair_revoke_hint: "To revoke access, go to Settings → System → Detailed → API & MCP.",
    mcp_pair_deny: "Deny",
    mcp_pair_allow: "Allow",
    mcp_approval_title: "Approve AI client action?",
    mcp_approval_subtitle: "An AI client wants to make a change. Approve only if you requested it.",
    mcp_approval_approve: "Approve",
    mcp_approval_reversible: "Can be undone from Trash",
    mcp_approval_irreversible: "This action cannot be undone",
    mcp_action_trash: "Move to Trash",
    mcp_action_retag: "Edit tags",
    mcp_action_playlist_remove: "Remove from playlist",
    mcp_action_playlist_rename: "Rename playlist",
    mcp_action_playlist_delete: "Delete playlist",
};

locale_table! {
    /// Returns these strings for `loc`.
    screens_in -> ScreensStrings,
    /// Returns these strings for the active process locale.
    screens,
    { Ru => RU, En => EN }
}

/// The four visualizer pictures' names for `loc`, in `VizConcept::ALL` order.
pub const fn viz_names_in(loc: Locale) -> [&'static str; 4] {
    match loc {
        Locale::Ru => ["Обложка", "Спектр", "Фигуры", "Спокойно"],
        Locale::En => ["Cover", "Spectrum", "Shapes", "Calm"],
    }
}

/// The four visualizer pictures' names in the active locale.
pub fn viz_names() -> [&'static str; 4] {
    viz_names_in(locale())
}

/// Month names in the genitive («23 октября 2026») for `loc`.
pub const fn months_gen_in(loc: Locale) -> [&'static str; 12] {
    match loc {
        Locale::Ru => [
            "января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря",
        ],
        Locale::En => [
            "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
        ],
    }
}

/// Month names in the nominative («Октябрь 2026») for `loc`.
pub const fn months_nom_in(loc: Locale) -> [&'static str; 12] {
    match loc {
        Locale::Ru => [
            "Январь", "Февраль", "Март", "Апрель", "Май", "Июнь", "Июль", "Август", "Сентябрь", "Октябрь", "Ноябрь", "Декабрь",
        ],
        Locale::En => [
            "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December",
        ],
    }
}

/// Month names in the genitive in the active locale.
pub fn months_gen() -> [&'static str; 12] {
    months_gen_in(locale())
}

/// Month names in the nominative in the active locale.
pub fn months_nom() -> [&'static str; 12] {
    months_nom_in(locale())
}

/// Formats a half hour as a sleep choice (`"1,5 часа"` / `"1.5 hours"`).
pub fn fmt_half_hour_in(loc: Locale, h: u64) -> String {
    match loc {
        Locale::Ru => format!("{h},5 часа"),
        Locale::En => format!("{h}.5 hours"),
    }
}

/// Formats a half hour as a sleep choice in the active locale.
pub fn fmt_half_hour(h: u64) -> String {
    fmt_half_hour_in(locale(), h)
}

/// Formats the time left on a running sleep timer (`"45 с"`, `"2 мин"` / `"45 sec"`, `"2 min"`).
pub fn fmt_sleep_left_in(loc: Locale, secs: u64) -> String {
    let (sec, min) = match loc {
        Locale::Ru => ("с", "мин"),
        Locale::En => (common_in(loc).sec_short, common_in(loc).min_short),
    };
    if secs < 60 { format!("{secs} {sec}") } else { format!("{} {min}", secs.div_ceil(60)) }
}

/// Formats the time left on a running sleep timer in the active locale.
pub fn fmt_sleep_left(secs: u64) -> String {
    fmt_sleep_left_in(locale(), secs)
}

/// Formats the sleep chip's tooltip (`"Таймер сна: 2 мин"` / `"Sleep timer: 2 min"`).
pub fn fmt_sleep_tip_in(loc: Locale, left: &str) -> String {
    format!("{}: {}", screens_in(loc).sleep_timer, left)
}

/// Formats the sleep chip's tooltip in the active locale.
pub fn fmt_sleep_tip(left: &str) -> String {
    fmt_sleep_tip_in(locale(), left)
}

/// Formats the label that picks up another device's music
/// (`"Продолжить с Pixel"` / `"Continue from Pixel"`).
pub fn fmt_continue_from_in(loc: Locale, name: &str) -> String {
    format!("{} {name}", screens_in(loc).continue_from)
}

/// Formats the pick-up label in the active locale.
pub fn fmt_continue_from(name: &str) -> String {
    fmt_continue_from_in(locale(), name)
}

/// Formats the time left on an AI client's request
/// (`"Истекает через 42 с"` / `"Expires in 42 s"`).
pub fn fmt_mcp_pair_expires_in(loc: Locale, secs: u64) -> String {
    match loc {
        Locale::Ru => format!("Истекает через {secs} с"),
        Locale::En => format!("Expires in {secs} s"),
    }
}

/// Formats where an AI client's request came from
/// (`"Этот компьютер · 127.0.0.1"` / `"This computer · 127.0.0.1"`).
pub fn fmt_mcp_pair_source_in(loc: Locale, source: &str) -> String {
    let here = screens_in(loc).this_computer;
    let source = source.trim();
    if source.is_empty() { here.to_owned() } else { format!("{here} · {source}") }
}

/// Formats the snackbar of an approved AI client
/// (`"«Claude Desktop» подключён"` / `"“Claude Desktop” connected"`).
pub fn fmt_mcp_pair_connected_in(loc: Locale, name: &str) -> String {
    match loc {
        Locale::Ru => format!("«{name}» подключён"),
        Locale::En => format!("“{name}” connected"),
    }
}

/// Formats the overflow count of affected items in an AI destructive action
/// approval dialog (`"и ещё 3"` / `"and 3 more"`).
pub fn fmt_mcp_approval_more_in(loc: Locale, extra: usize) -> String {
    match loc {
        Locale::Ru => format!("и ещё {extra}"),
        Locale::En => format!("and {extra} more"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::plural_forms;

    #[test]
    fn sleep_timer_formats_both_locales_with_plurals() {
        assert_eq!(fmt_sleep_left_in(Locale::Ru, 45), "45 с");
        assert_eq!(fmt_sleep_left_in(Locale::Ru, 61), "2 мин");
        assert_eq!(fmt_sleep_left_in(Locale::En, 45), "45 sec");
        assert_eq!(fmt_sleep_left_in(Locale::En, 61), "2 min");
        assert_eq!(fmt_half_hour_in(Locale::Ru, 1), "1,5 часа");
        assert_eq!(fmt_half_hour_in(Locale::En, 1), "1.5 hours");
        assert_eq!(fmt_sleep_tip_in(Locale::Ru, "2 мин"), "Таймер сна: 2 мин");
        assert_eq!(fmt_sleep_tip_in(Locale::En, "2 min"), "Sleep timer: 2 min");
        assert_eq!(plural_forms(Locale::Ru, 1, &RU.hours), "час");
        assert_eq!(plural_forms(Locale::Ru, 2, &RU.hours), "часа");
        assert_eq!(plural_forms(Locale::Ru, 5, &RU.hours), "часов");
        assert_eq!(plural_forms(Locale::En, 1, &EN.hours), "hour");
        assert_eq!(plural_forms(Locale::En, 2, &EN.hours), "hours");
        assert_eq!(plural_forms(Locale::Ru, 15, &RU.minutes), "минут");
        assert_eq!(plural_forms(Locale::En, 1, &EN.minutes), "minute");
        assert_eq!(plural_forms(Locale::En, 15, &EN.minutes), "minutes");
    }

    #[test]
    fn continue_from_reads_in_both_locales() {
        assert_eq!(fmt_continue_from_in(Locale::Ru, "Pixel"), "Продолжить с Pixel");
        assert_eq!(fmt_continue_from_in(Locale::En, "Pixel"), "Continue from Pixel");
    }

    #[test]
    fn mcp_pair_strings_read_in_both_locales() {
        assert_eq!(RU.mcp_pair_title, "Подключить AI-клиент?");
        assert_eq!(EN.mcp_pair_title, "Connect AI client?");
        assert_eq!((RU.mcp_pair_deny, RU.mcp_pair_allow), ("Отклонить", "Разрешить"));
        assert_eq!((EN.mcp_scope_owner, EN.mcp_scope_control, EN.mcp_scope_guest), ("Owner", "Control", "Guest"));
        assert_eq!((RU.mcp_scope_owner, RU.mcp_scope_control, RU.mcp_scope_guest), ("Владелец", "Управление", "Гость"));
        assert_eq!(fmt_mcp_pair_expires_in(Locale::Ru, 42), "Истекает через 42 с");
        assert_eq!(fmt_mcp_pair_expires_in(Locale::En, 42), "Expires in 42 s");
        assert_eq!(fmt_mcp_pair_source_in(Locale::Ru, "127.0.0.1"), "Этот компьютер · 127.0.0.1");
        assert_eq!(fmt_mcp_pair_source_in(Locale::En, " "), "This computer");
        assert_eq!(fmt_mcp_pair_connected_in(Locale::Ru, "Claude"), "«Claude» подключён");
        assert_eq!(fmt_mcp_pair_connected_in(Locale::En, "Claude"), "“Claude” connected");
        assert_eq!(fmt_mcp_approval_more_in(Locale::Ru, 3), "и ещё 3");
        assert_eq!(fmt_mcp_approval_more_in(Locale::En, 3), "and 3 more");
        assert!(!RU.mcp_approval_title.is_empty() && !EN.mcp_approval_title.is_empty());
        assert!(!RU.mcp_action_trash.is_empty() && !EN.mcp_action_trash.is_empty());
    }

    #[test]
    fn months_and_viz_names_cover_both_locales() {
        assert_eq!(months_gen_in(Locale::Ru)[0], "января");
        assert_eq!(months_gen_in(Locale::Ru)[9], "октября");
        assert_eq!(months_nom_in(Locale::Ru)[11], "Декабрь");
        assert_eq!(months_gen_in(Locale::En)[0], "January");
        assert_eq!(months_gen_in(Locale::En)[9], "October");
        assert_eq!(months_nom_in(Locale::En)[11], "December");
        assert_eq!(viz_names_in(Locale::Ru), ["Обложка", "Спектр", "Фигуры", "Спокойно"]);
        assert_eq!(viz_names_in(Locale::En), ["Cover", "Spectrum", "Shapes", "Calm"]);
    }
}
