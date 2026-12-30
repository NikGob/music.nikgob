//! Karaoke («Караоке») playback, status, fallback and settings strings.

use super::{Locale, fmt_mb_in};

/// Static strings for karaoke playback, separation phases, fallbacks and settings.
pub struct KaraokeStrings {
    pub title: &'static str,
    pub off: &'static str,
    pub vocal_level: &'static str,
    pub solo_vocal: &'static str,
    pub scope_session: &'static str,
    pub scope_single: &'static str,
    pub status_waiting_buffer: &'static str,
    pub status_separating: &'static str,
    pub status_downloading: &'static str,
    pub status_ready: &'static str,
    pub status_unavailable: &'static str,
    pub status_no_runtime: &'static str,
    pub status_next_preparing: &'static str,
    pub status_next_ready: &'static str,
    pub model_label: &'static str,
    pub model_auto: &'static str,
    pub model_auto_help: &'static str,
    pub model_roformer: &'static str,
    pub model_roformer_help: &'static str,
    pub model_kim: &'static str,
    pub model_kim_help: &'static str,
    pub cache_label: &'static str,
    pub cache_help: &'static str,
    pub cache_off: &'static str,
    pub cache_unlimited: &'static str,
    pub cache_off_note: &'static str,
    pub cache_clear: &'static str,
    pub cache_cleared: &'static str,
    pub show_button_label: &'static str,
    pub show_button_help: &'static str,
    pub fallback_low_vram: &'static str,
    pub fallback_model_missing: &'static str,
    pub fallback_cpu: &'static str,
    pub fallback_roformer_failed: &'static str,
    pub err_no_models: &'static str,
    pub err_offline_models: &'static str,
    pub err_failed: &'static str,
    pub err_live_source: &'static str,
    pub err_peer_timeout: &'static str,
    pub err_peer_stalled: &'static str,
    pub save_karaoke: &'static str,
    pub saved_karaoke: &'static str,
    pub unsave_karaoke: &'static str,
    pub prepare_karaoke: &'static str,
    pub preparing_karaoke: &'static str,
    pub unload_model: &'static str,
    pub model_loaded_gpu: &'static str,
    pub model_loaded_cpu: &'static str,
    pub model_unloaded: &'static str,
    pub mute_vocal: &'static str,
    pub unmute_vocal: &'static str,
    pub close_karaoke: &'static str,
    pub save_offline: &'static str,
    pub vocal_mix: &'static str,
    pub scope_label: &'static str,
    pub peer_processor: &'static str,
    pub peer_connected: &'static str,
    pub peer_disconnected: &'static str,
    pub peer_offline_badge: &'static str,
    pub peer_offline_body: &'static str,
    pub saved_offline_sub: &'static str,
    pub open_mesh: &'static str,
    pub keeps_playing_title: &'static str,
    pub keeps_playing_sub: &'static str,
    pub local_cache_title: &'static str,
    pub saved_offline_title: &'static str,
    pub mesh_note: &'static str,
    pub status_needs_peer: &'static str,
    pub ready_short: &'static str,
    pub clear_short: &'static str,
    pub retry: &'static str,
    pub plays_with_vocals: &'static str,
    pub saved_work_offline: &'static str,
    pub turn_off: &'static str,
}

impl KaraokeStrings {
    /// Formats a model-download progress line in the active locale.
    pub fn downloading_pct_in(loc: Locale, pct: u8) -> String {
        format!("{} {}%", karaoke_in(loc).status_downloading, pct.min(100))
    }

    /// Formats a separation progress line (`"Отделяю вокал… 42%"` / `"Separating vocals… 42%"`).
    pub fn separating_pct_in(loc: Locale, pct: u8) -> String {
        let pct = pct.min(100);
        let base = karaoke_in(loc).status_separating;
        format!("{base} {pct}%")
    }

    /// Formats a Mesh-offload separation progress line naming the peer PC.
    pub fn separating_on_peer_pct_in(loc: Locale, peer: &str, pct: u8) -> String {
        let pct = pct.min(100);
        match loc {
            Locale::Ru => format!("Отделяю вокал на «{peer}»… {pct}%"),
            Locale::En => format!("Separating vocals on “{peer}”… {pct}%"),
        }
    }

    /// Formats the passive source subtitle for stems separated by a Mesh peer.
    pub fn from_peer_in(loc: Locale, peer: &str, bytes: u64) -> String {
        let sz = (bytes > 0).then(|| fmt_mb_in(loc, bytes));
        match (loc, sz) {
            (Locale::Ru, Some(s)) => format!("с ПК «{peer}» · {s}"),
            (Locale::Ru, None) => format!("с ПК «{peer}»"),
            (Locale::En, Some(s)) => format!("from PC “{peer}” · {s}"),
            (Locale::En, None) => format!("from PC “{peer}”"),
        }
    }

    /// Formats the passive source subtitle for stems loaded from local offline cache.
    pub fn offline_cache_in(loc: Locale, bytes: u64) -> String {
        let sz = (bytes > 0).then(|| fmt_mb_in(loc, bytes));
        match (loc, sz) {
            (Locale::Ru, Some(s)) => format!("Телефон · офлайн-кэш · {s}"),
            (Locale::Ru, None) => "Телефон · офлайн-кэш".to_owned(),
            (Locale::En, Some(s)) => format!("Phone · offline cache · {s}"),
            (Locale::En, None) => "Phone · offline cache".to_owned(),
        }
    }

    /// Formats the offline-saved tracks summary line (`"Сохранено офлайн: 4 трека · 36 МБ"`).
    pub fn saved_offline_summary_in(loc: Locale, count: u32, bytes: u64) -> String {
        if count == 0 {
            return match loc {
                Locale::Ru => "Нет сохранённых офлайн-треков".to_owned(),
                Locale::En => "No offline tracks saved yet".to_owned(),
            };
        }
        let tracks = super::tracks_count_in(loc, u64::from(count));
        let sz = fmt_mb_in(loc, bytes);
        match loc {
            Locale::Ru => format!("Сохранено офлайн: {tracks} · {sz}"),
            Locale::En => format!("Saved offline: {tracks} · {sz}"),
        }
    }

    /// Formats a cache-cleared toast noting freed bytes and whether active stems stayed pinned.
    pub fn cache_cleared_in(loc: Locale, freed_bytes: u64, kept_pinned: bool) -> String {
        let s = karaoke_in(loc);
        if freed_bytes == 0 {
            return match (loc, kept_pinned) {
                (Locale::Ru, true) => "Кэш караоке пуст (активный трек оставлен)".to_owned(),
                (Locale::En, true) => "Karaoke cache cleared (active track kept)".to_owned(),
                _ => s.cache_cleared.to_owned(),
            };
        }
        let size = fmt_mb_in(loc, freed_bytes);
        match (loc, kept_pinned) {
            (Locale::Ru, true) => format!(
                "{} · освобождено {size} (активный трек оставлен)",
                s.cache_cleared
            ),
            (Locale::Ru, false) => format!("{} · освобождено {size}", s.cache_cleared),
            (Locale::En, true) => format!("{} · freed {size} (active track kept)", s.cache_cleared),
            (Locale::En, false) => format!("{} · freed {size}", s.cache_cleared),
        }
    }

    /// Formats a toast noting that karaoke separation started for `title`.
    pub fn preparing_track_in(loc: Locale, title: &str) -> String {
        match loc {
            Locale::Ru => format!("Готовлю караоке для «{title}»…"),
            Locale::En => format!("Preparing karaoke for “{title}”…"),
        }
    }

    /// Formats a toast confirming karaoke stems were saved for `title`.
    pub fn saved_track_in(loc: Locale, title: &str) -> String {
        match loc {
            Locale::Ru => format!("Караоке сохранено: «{title}»"),
            Locale::En => format!("Karaoke saved: “{title}”"),
        }
    }

    /// Formats a toast reporting that background karaoke preparation failed for `title`.
    pub fn prepare_failed_in(loc: Locale, title: &str, err: &str) -> String {
        match loc {
            Locale::Ru => format!("Не удалось подготовить караоке для «{title}»: {err}"),
            Locale::En => format!("Could not prepare karaoke for “{title}”: {err}"),
        }
    }
}

pub static RU: KaraokeStrings = KaraokeStrings {
    title: "Караоке",
    off: "Выключено",
    vocal_level: "Вокал",
    solo_vocal: "Чисто вокал",
    scope_session: "На сессию",
    scope_single: "Только этот трек",
    status_waiting_buffer: "Жду загрузки трека…",
    status_separating: "Отделяю вокал…",
    status_downloading: "Загружаю модель…",
    status_ready: "Караоке готово",
    status_unavailable: "Недоступно для этого трека",
    status_no_runtime: "На этой платформе нет ONNX Runtime",
    status_next_preparing: "Готовлю следующий трек…",
    status_next_ready: "Следующий трек готов",
    model_label: "Модель караоке",
    model_auto: "Авто",
    model_auto_help: "Mel-Band RoFormer на видеокарте, если хватает памяти; иначе быстрая Kim Vocal 2.",
    model_roformer: "Mel-Band RoFormer",
    model_roformer_help: "Максимальное качество разделения. Требует больше видеопамяти и времени.",
    model_kim: "Kim Vocal 2",
    model_kim_help: "Быстрая и лёгкая модель для мгновенного караоке и работы на процессоре.",
    cache_label: "Кэш караоке",
    cache_help: "Сколько места хранить для готовых дорожек караоке. «Выкл» удаляет их после трека, «Без лимита» хранит все.",
    cache_off: "Выкл",
    cache_unlimited: "Без лимита",
    cache_off_note: "Дорожки удаляются после трека",
    cache_clear: "Очистить кэш",
    cache_cleared: "Кэш караоке очищен",
    show_button_label: "Показывать кнопку караоке у текста",
    show_button_help: "Постоянная кнопка микрофона рядом с текстом. Без неё караоке доступно в меню «⋮».",
    fallback_low_vram: "Мало видеопамяти — использована Kim Vocal 2",
    fallback_model_missing: "Mel-Band RoFormer не загружена — использована Kim Vocal 2",
    fallback_cpu: "На процессоре использована Kim Vocal 2",
    fallback_roformer_failed: "Ошибка Mel-Band RoFormer — переключено на Kim Vocal 2",
    err_no_models: "Не удалось загрузить модели разделения",
    err_offline_models: "Нет сети для загрузки модели разделения",
    err_failed: "Не удалось отделить вокал",
    err_live_source: "Караоке недоступно для внешнего плеера",
    err_peer_timeout: "ПК не успел ответить — попробуйте снова",
    err_peer_stalled: "Разделение на ПК прервалось — попробуйте снова",
    save_karaoke: "Сохранить караоке",
    saved_karaoke: "Караоке сохранено",
    unsave_karaoke: "Убрать из сохранённых",
    prepare_karaoke: "Подготовить караоке",
    preparing_karaoke: "Готовлю караоке…",
    unload_model: "Выгрузить из памяти",
    model_loaded_gpu: "Загружена в видеопамять (GPU)",
    model_loaded_cpu: "Загружена в память (CPU)",
    model_unloaded: "Выгружена из памяти",
    mute_vocal: "Убрать вокал (0%)",
    unmute_vocal: "Вернуть вокал (100%)",
    close_karaoke: "Закрыть караоке",
    save_offline: "Сохранить",
    vocal_mix: "Смешивание вокала",
    scope_label: "Область применения",
    peer_processor: "ПК-обработчик в Межсети",
    peer_connected: "Подключён",
    peer_disconnected: "ПК не в сети",
    peer_offline_badge: "ПК не в сети",
    peer_offline_body: "Новые треки разделяет ПК по Межсети, а сохранённые играют офлайн на телефоне.",
    saved_offline_sub: "Готовые стемы доступны без интернета и без ПК",
    open_mesh: "Открыть Межсеть",
    keeps_playing_title: "Музыка продолжает играть без паузы",
    keeps_playing_sub: "Стемы загрузятся автоматически сразу после готовности.",
    local_cache_title: "Локальный кэш",
    saved_offline_title: "Сохранённые офлайн",
    mesh_note: "ПК разделяет новые треки по Межсети. Готовые дорожки сохраняются в локальном кэше телефона и работают офлайн.",
    status_needs_peer: "Нужен ПК в Межсети",
    ready_short: "Готово",
    clear_short: "Очистить",
    retry: "Повторить",
    plays_with_vocals: "Играет с исходным вокалом",
    saved_work_offline: "Сохранённые работают офлайн",
    turn_off: "Выключить караоке",
};

pub static EN: KaraokeStrings = KaraokeStrings {
    title: "Karaoke",
    off: "Off",
    vocal_level: "Vocals",
    solo_vocal: "Vocals only",
    scope_session: "This session",
    scope_single: "This track only",
    status_waiting_buffer: "Waiting for track to buffer…",
    status_separating: "Separating vocals…",
    status_downloading: "Downloading model…",
    status_ready: "Karaoke ready",
    status_unavailable: "Unavailable for this track",
    status_no_runtime: "ONNX Runtime is unavailable on this platform",
    status_next_preparing: "Preparing next track…",
    status_next_ready: "Next track ready",
    model_label: "Karaoke model",
    model_auto: "Auto",
    model_auto_help: "Mel-Band RoFormer on GPU when VRAM allows, otherwise fast Kim Vocal 2.",
    model_roformer: "Mel-Band RoFormer",
    model_roformer_help: "Highest separation quality. Uses more VRAM and time.",
    model_kim: "Kim Vocal 2",
    model_kim_help: "Fast, lightweight model for instant karaoke and CPU playback.",
    cache_label: "Karaoke cache",
    cache_help: "How much space to keep for ready karaoke stems. Off removes them after playback; Unlimited keeps everything.",
    cache_off: "Off",
    cache_unlimited: "Unlimited",
    cache_off_note: "Stems aren't kept after playback",
    cache_clear: "Clear cache",
    cache_cleared: "Karaoke cache cleared",
    show_button_label: "Show karaoke button near lyrics",
    show_button_help: "Always show a mic button near lyrics. When off, Karaoke lives in the “⋮” menu.",
    fallback_low_vram: "Low VRAM — used Kim Vocal 2",
    fallback_model_missing: "Mel-Band RoFormer not downloaded — used Kim Vocal 2",
    fallback_cpu: "Running on CPU — used Kim Vocal 2",
    fallback_roformer_failed: "Mel-Band RoFormer failed — switched to Kim Vocal 2",
    err_no_models: "Could not download vocal separation models",
    err_offline_models: "Offline — cannot download vocal separation model",
    err_failed: "Could not separate vocals",
    err_live_source: "Karaoke is unavailable for external player streams",
    err_peer_timeout: "PC didn't respond in time — try again",
    err_peer_stalled: "Separation stalled on PC — try again",
    save_karaoke: "Save karaoke",
    saved_karaoke: "Karaoke saved",
    unsave_karaoke: "Remove saved karaoke",
    prepare_karaoke: "Prepare karaoke",
    preparing_karaoke: "Preparing karaoke…",
    unload_model: "Unload from memory",
    model_loaded_gpu: "Loaded in VRAM (GPU)",
    model_loaded_cpu: "Loaded in RAM (CPU)",
    model_unloaded: "Unloaded from memory",
    mute_vocal: "Mute vocals (0%)",
    unmute_vocal: "Restore vocals (100%)",
    close_karaoke: "Close karaoke",
    save_offline: "Save",
    vocal_mix: "Vocal mix",
    scope_label: "Applies to",
    peer_processor: "Mesh PC processor",
    peer_connected: "Connected",
    peer_disconnected: "PC offline",
    peer_offline_badge: "PC offline",
    peer_offline_body: "New tracks are separated by your PC over Mesh, while saved tracks play offline on this phone.",
    saved_offline_sub: "Saved stems play without internet or a PC",
    open_mesh: "Open Mesh",
    keeps_playing_title: "Music keeps playing without pausing",
    keeps_playing_sub: "Stems attach automatically as soon as separation finishes.",
    local_cache_title: "Local cache",
    saved_offline_title: "Saved offline",
    mesh_note: "Your PC separates new tracks over Mesh. Ready stems are cached on this phone and work offline.",
    status_needs_peer: "PC needed on Mesh",
    ready_short: "Ready",
    clear_short: "Clear",
    retry: "Retry",
    plays_with_vocals: "Playing with original vocals",
    saved_work_offline: "Saved tracks work offline",
    turn_off: "Turn off karaoke",
};

locale_table! {
    /// Returns karaoke strings for `loc`.
    karaoke_in -> KaraokeStrings,
    /// Returns karaoke strings for the active process locale.
    karaoke,
    { Ru => RU, En => EN }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn karaoke_strings_exist_in_both_locales() {
        for loc in Locale::ALL {
            let s = karaoke_in(loc);
            assert!(!s.title.is_empty());
            assert!(!s.off.is_empty());
            assert!(!s.vocal_level.is_empty());
            assert!(!s.cache_cleared.is_empty());
            assert!(!s.cache_off.is_empty());
            assert!(!s.cache_unlimited.is_empty());
            assert!(!s.cache_off_note.is_empty());
            assert!(!s.err_failed.is_empty());
            assert!(!s.err_peer_timeout.is_empty());
            assert!(!s.err_peer_stalled.is_empty());
            assert!(!s.save_karaoke.is_empty());
            assert!(!s.saved_karaoke.is_empty());
            assert!(!s.unload_model.is_empty());
            assert!(!s.model_loaded_gpu.is_empty());
            assert!(!s.model_loaded_cpu.is_empty());
            assert!(!s.model_unloaded.is_empty());
            assert!(!s.mute_vocal.is_empty());
            assert!(!s.unmute_vocal.is_empty());
            assert!(!s.close_karaoke.is_empty());
            assert!(!s.retry.is_empty());
            assert!(!s.plays_with_vocals.is_empty());
            assert!(!s.saved_work_offline.is_empty());
            assert!(!s.turn_off.is_empty());
        }
        assert_eq!(karaoke_in(Locale::Ru).title, "Караоке");
        assert_eq!(
            KaraokeStrings::separating_pct_in(Locale::Ru, 42),
            "Отделяю вокал… 42%"
        );
        assert_eq!(
            KaraokeStrings::separating_pct_in(Locale::En, 150),
            "Separating vocals… 100%"
        );
        assert_eq!(
            KaraokeStrings::downloading_pct_in(Locale::Ru, 42),
            "Загружаю модель… 42%"
        );
        assert_eq!(
            KaraokeStrings::downloading_pct_in(Locale::En, 150),
            "Downloading model… 100%"
        );
        assert!(
            KaraokeStrings::cache_cleared_in(Locale::Ru, 10 * 1024 * 1024, true)
                .contains("активный трек")
        );
        assert!(
            KaraokeStrings::cache_cleared_in(Locale::En, 10 * 1024 * 1024, false)
                .contains("10.0 MB")
        );
        assert!(KaraokeStrings::preparing_track_in(Locale::Ru, "Song").contains("Song"));
        assert!(KaraokeStrings::saved_track_in(Locale::En, "Song").contains("Song"));
    }
}
