//! Interactive export import preview dialog strings (Spotify, YouTube Music, M3U).

use super::{Locale, PluralForms, locale, plural_forms};

pub struct ExportImportStrings {
    pub dialog_title: &'static str,
    pub reading: &'static str,
    pub empty_error: &'static str,
    pub sources_label: &'static str,
    pub opt_history: &'static str,
    pub opt_likes: &'static str,
    pub opt_saved: &'static str,
    pub opt_saved_hint: &'static str,
    pub opt_wishlist: &'static str,
    pub opt_wishlist_hint: &'static str,
    pub playlists_head: &'static str,
    pub select_all: &'static str,
    pub select_none: &'static str,
    pub warnings_head: &'static str,
    pub import_btn: &'static str,
    pub pick_file_btn: &'static str,
    pub pick_file_title: &'static str,
    pub pick_file_filter: &'static str,
    pub fab_import_export: &'static str,
    pub skipped_playlists: &'static str,
    pub files_forms: PluralForms,
    pub plays_forms: PluralForms,
    pub tracks_forms: PluralForms,
    pub playlists_forms: PluralForms,
    pub entries_forms: PluralForms,
}

pub static RU: ExportImportStrings = ExportImportStrings {
    dialog_title: "Импорт из выгрузки",
    reading: "Читаю архив и проверяю содержимое…",
    empty_error: "В выбранном файле или папке не нашлось выгрузки Spotify, YouTube Music или плейлистов M3U.",
    sources_label: "Найдены источники",
    opt_history: "История прослушиваний",
    opt_likes: "Любимые треки",
    opt_saved: "Сохранённые песни YouTube Music",
    opt_saved_hint: "Обучают вкус без добавления лайков",
    opt_wishlist: "Добавить импортированные лайки в «Хочу скачать»",
    opt_wishlist_hint: "По умолчанию ничего не качается автоматически",
    playlists_head: "Плейлисты",
    select_all: "Все",
    select_none: "Ни одного",
    warnings_head: "Замечания при чтении",
    import_btn: "Импортировать",
    pick_file_btn: "Файл / .zip…",
    pick_file_title: "Архив или файл выгрузки (Spotify, Google Takeout, M3U)",
    pick_file_filter: "Выгрузки и плейлисты",
    fab_import_export: "Импорт из Spotify / YouTube…",
    skipped_playlists: "Пропущено немузыкальных плейлистов",
    files_forms: PluralForms { one: "файл", few: "файла", many: "файлов" },
    plays_forms: PluralForms { one: "прослушивание", few: "прослушивания", many: "прослушиваний" },
    tracks_forms: PluralForms { one: "трек", few: "трека", many: "треков" },
    playlists_forms: PluralForms { one: "плейлист", few: "плейлиста", many: "плейлистов" },
    entries_forms: PluralForms { one: "запись", few: "записи", many: "записей" },
};

pub static EN: ExportImportStrings = ExportImportStrings {
    dialog_title: "Import from export",
    reading: "Reading archive and inspecting contents…",
    empty_error: "No Spotify export, Google Takeout YouTube Music files, or M3U playlists were found here.",
    sources_label: "Detected sources",
    opt_history: "Listening history",
    opt_likes: "Liked tracks",
    opt_saved: "Saved YouTube Music library songs",
    opt_saved_hint: "Teaches taste without adding likes",
    opt_wishlist: "Add imported likes to Wishlist",
    opt_wishlist_hint: "Nothing downloads automatically by default",
    playlists_head: "Playlists",
    select_all: "All",
    select_none: "None",
    warnings_head: "Warnings while reading",
    import_btn: "Import",
    pick_file_btn: "File / .zip…",
    pick_file_title: "Export archive or playlist (Spotify, Google Takeout, M3U)",
    pick_file_filter: "Exports & playlists",
    fab_import_export: "Import from Spotify / YouTube…",
    skipped_playlists: "Non-music playlists skipped",
    files_forms: PluralForms { one: "file", few: "files", many: "files" },
    plays_forms: PluralForms { one: "play", few: "plays", many: "plays" },
    tracks_forms: PluralForms { one: "track", few: "tracks", many: "tracks" },
    playlists_forms: PluralForms { one: "playlist", few: "playlists", many: "playlists" },
    entries_forms: PluralForms { one: "entry", few: "entries", many: "entries" },
};

locale_table! {
    /// Returns export import preview strings for `loc`.
    export_import_in -> ExportImportStrings,
    /// Returns export import preview strings for the active process locale.
    export_import,
    { Ru => RU, En => EN }
}

pub fn fmt_files_in(loc: Locale, n: usize) -> String {
    format!("{n} {}", plural_forms(loc, n as u64, &export_import_in(loc).files_forms))
}

pub fn fmt_files(n: usize) -> String {
    fmt_files_in(locale(), n)
}

pub fn fmt_plays_in(loc: Locale, n: usize) -> String {
    format!("{n} {}", plural_forms(loc, n as u64, &export_import_in(loc).plays_forms))
}

pub fn fmt_plays(n: usize) -> String {
    fmt_plays_in(locale(), n)
}

pub fn fmt_tracks_in(loc: Locale, n: usize) -> String {
    format!("{n} {}", plural_forms(loc, n as u64, &export_import_in(loc).tracks_forms))
}

pub fn fmt_tracks(n: usize) -> String {
    fmt_tracks_in(locale(), n)
}

pub fn fmt_no_music_in_takeout_in(loc: Locale, filtered: usize) -> String {
    let entries = format!(
        "{filtered} {}",
        plural_forms(loc, filtered as u64, &export_import_in(loc).entries_forms)
    );
    match loc {
        Locale::Ru => format!(
            "В истории YouTube нашлось {entries}, но среди них нет музыки — обычные видео, Shorts и реклама пропущены."
        ),
        Locale::En => format!(
            "Found {entries} in YouTube watch history, but none were music — regular videos, Shorts, and ads were filtered out."
        ),
    }
}
