//! Google Takeout YouTube / YouTube Music watch-history parsing and strict
//! music-only provenance filtering.
//!
//! Handles both English and localized (Russian, Ukrainian, German, French,
//! Spanish, Italian, Portuguese, Polish, Japanese, Korean) Google Takeout
//! `watch-history.json` / `watch-history.html` paths and records while
//! keeping non-music YouTube videos, Shorts, Google Ads, and deleted videos
//! out of the music library and listening statistics.

use std::collections::HashSet;
use std::fmt;
use std::io::Read;
use std::net::Ipv6Addr;

use nikgob_core::model::UnixMs;
use nikgob_library::fold;
use serde::de::{
    self, Deserialize, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor,
};
use serde_json::Value;

/// Search-history file stems (folded, without extension or copy number) that
/// must never be treated as watch history.
const SEARCH_HISTORY_STEMS: &[&str] = &[
    "search-history",
    "search_history",
    "search history",
    "история поиска",
    "история-поиска",
    "история_поиска",
    "історія пошуку",
    "історія-пошуку",
    "suchverlauf",
    "historique des recherches",
    "historial de búsquedas",
    "historial de busquedas",
];

/// Watch-history file stems (folded, without extension or copy number)
/// recognised anywhere, even outside a `Takeout/YouTube…` directory.
const WATCH_HISTORY_STEMS: &[&str] = &[
    "watch-history",
    "watch_history",
    "watch history",
    "история просмотра",
    "история-просмотра",
    "история_просмотра",
    "история просмотров",
    "история-просмотров",
    "история_просмотров",
    "історія переглядів",
    "історія-переглядів",
    "історія перегляду",
    "історія-перегляду",
    "wiedergabeverlauf",
    "historique des vidéos regardées",
    "historique des videos regardees",
    "historial de reproducciones",
    "cronologia visualizzazioni",
    "histórico de exibição",
    "historico de exibicao",
    "historia oglądania",
    "historia ogladania",
    "再生履歴",
    "시청 기록",
];

/// Localized prefixes Takeout puts before a watched title (longest first so
/// `"Просмотрено видео "` matches before `"Просмотрено "`).
const WATCHED_PREFIXES: &[(&str, bool)] = &[
    ("Вы посмотрели видео: ", true),
    ("Вы посмотрели видео ", true),
    ("Вы смотрели видео: ", true),
    ("Вы смотрели видео ", true),
    ("Просмотрено видео: ", true),
    ("Просмотрено видео ", true),
    ("Посмотрели видео: ", true),
    ("Посмотрели видео ", true),
    ("Ви переглянули відео: ", true),
    ("Ви переглянули відео ", true),
    ("Переглянуто відео: ", true),
    ("Переглянуто відео ", true),
    ("Watched ", false),
    ("Посмотрели ", false),
    ("Просмотрено: ", false),
    ("Просмотрено ", false),
    ("Вы посмотрели ", false),
    ("Вы смотрели ", false),
    ("Переглянуто: ", false),
    ("Переглянуто ", false),
    ("Ви переглянули ", false),
    ("Angesehen: ", false),
    ("Vous avez regardé ", false),
    ("Has visto ", false),
    ("Visto ", false),
    ("Assistiu a ", false),
    ("Hai guardato ", false),
    ("Obejrzano: ", false),
];

/// Localized suffixes Takeout puts after a watched title.
const WATCHED_SUFFIXES: &[&str] = &[" angesehen", " を視聴しました", " 시청함"];

/// Removed / deleted / private video placeholder strings (folded, after
/// stripping the watched prefix).
const REMOVED_VIDEO_TITLES: &[&str] = &[
    "a video that has been removed",
    "a video that is no longer available",
    "a private video",
    "a deleted video",
    "deleted video",
    "private video",
    "video unavailable",
    "удаленное видео",
    "видео, которое было удалено",
    "видео удалено",
    "видео с ограниченным доступом",
    "недоступное видео",
    "видалене відео",
    "відео, яке було видалено",
    "приватне відео",
];

/// Auto-generated YouTube artist Topic channel suffixes across locales.
const TOPIC_SUFFIXES: &[&str] = &[
    " - Topic",
    " – Topic",
    " — Topic",
    " - topic",
    " – topic",
    " — topic",
    " - тема",
    " – тема",
    " — тема",
    " - Тема",
    " – Тема",
    " — Тема",
    " - Thema",
    " – Thema",
    " — Thema",
    " - Thème",
    " – Thème",
    " — Thème",
    " - Sujet",
    " – Sujet",
    " — Sujet",
    " - Tema",
    " – Tema",
    " — Tema",
    " - トピック",
    " – トピック",
    " — トピック",
    " - 주제",
    " – 주제",
    " — 주제",
];

/// Ad source labels Google Takeout writes in `details[].name` or HTML captions.
const GOOGLE_ADS_MARKERS: &[&str] = &[
    "google ads",
    "google реклам",
    "реклама google",
    "рекламы google",
    "google 広告",
    "google 广告",
    "google 廣告",
    "google 광고",
];

/// Words of a title that identify a video as music (clip, OST, cover, remix).
const MUSIC_TITLE_WORDS: &[&str] = &[
    "ost",
    "soundtrack",
    "music video",
    "official video",
    "official music video",
    "official audio",
    "official lyric",
    "lyric video",
    "lyrics",
    "lyric",
    "audio",
    "mv",
    "m v",
    "opening",
    "ending",
    "op",
    "ed",
    "op theme",
    "ed theme",
    "feat",
    "ft",
    "prod",
    "cover",
    "remix",
    "nightcore",
    "speed up",
    "sped up",
    "slowed",
    "reverb",
    "amv",
    "mad",
    "instrumental",
    "acoustic",
    "lullaby",
    "the first take",
    "клип",
    "клипа",
    "опенинг",
    "эндинг",
    "кавер",
    "ремикс",
    "акустика",
    "песня",
    "саундтрек",
    "аудио",
];

/// Additional title words used when classifying playlist video uploads.
const MUSIC_VIDEO_WORDS: &[&str] = &["music", "song", "songs", "piano", "theme", "музыка"];

/// Music indicators in scripts without word-separating spaces.
const MUSIC_VIDEO_MARKS: &[&str] = &[
    "歌詞",
    "主題歌",
    "挿入歌",
    "歌ってみた",
    "弾いてみた",
    "演奏",
    "サウンドトラック",
    "オープニング",
    "エンディング",
    "劇伴",
    "ノンクレジット",
    "ミュージックビデオ",
];

/// Words of a title that strongly mark a non-music video (podcasts,
/// livestreams, tech reviews, unboxings, reactions, gaming). Never overrides
/// an explicit `"- Topic"` channel or a known library song id.
const STRONG_NON_MUSIC_TITLE_WORDS: &[&str] = &[
    "podcast",
    "подкаст",
    "unboxing",
    "распаковка",
    "reaction",
    "реакция",
    "стрим",
    "стримы",
    "стримах",
    "стримеров",
    "обзор",
    "прохождение",
    "гайд",
    "tutorial",
    "gameplay",
    "lets play",
    "walkthrough",
    "livestream",
    "live stream",
    "tech review",
];

/// Broad non-music title words that can also appear as legitimate song titles
/// under explicit YouTube Music provenance (especially when channel metadata is
/// missing or the song is literally titled `"Trailer"`, `"Interview"`, or `"Vlog"`).
const AMBIGUOUS_NON_MUSIC_TITLE_WORDS: &[&str] = &[
    "trailer",
    "трейлер",
    "interview",
    "интервью",
    "vlog",
    "влог",
];

/// Channel name markers that clearly identify talk/podcast channels.
const NON_MUSIC_CHANNEL_WORDS: &[&str] = &["podcast", "подкаст", "talk show"];

/// Provenance flags extracted from a Google Takeout watch-history entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TakeoutWatchMeta {
    /// Headed `"YouTube Music"` (else plain `"YouTube"`).
    pub music_app: bool,
    /// `titleUrl` host was `music.youtube.com`.
    pub music_url: bool,
    /// Channel is an artist's auto-generated `"- Topic"` / `"— тема"` channel.
    pub topic: bool,
    /// Channel is an official VEVO music channel.
    pub vevo: bool,
    /// Entry represents a removed, deleted, or private video.
    pub removed: bool,
}

/// One parsed watch-history entry from Google Takeout JSON or HTML.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TakeoutWatchEntry {
    pub video_id: String,
    pub title: String,
    pub artist: String,
    pub start_ms: UnixMs,
    pub meta: TakeoutWatchMeta,
}

/// Counts of raw and filtered watch-history entries discovered during parsing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeoutParseStats {
    /// Total raw array items or HTML cells inspected.
    pub raw_entries: usize,
    /// Entries skipped as Google Ads (`From Google Ads` / `Google Реклама`).
    pub filtered_ads: usize,
    /// Entries skipped as YouTube Shorts (`/shorts/...`).
    pub filtered_shorts: usize,
    /// Removed/deleted entries without a watch URL (skipped before `entries`).
    pub filtered_removed_no_url: usize,
    /// Removed/deleted entries that kept a watch URL (retained in `entries` with `meta.removed = true` for gap timing, then excluded by music filtering).
    pub marked_removed: usize,
    /// Non-watch entries skipped (searches, channel visits, posts, non-YouTube items).
    pub filtered_other: usize,
}

impl TakeoutParseStats {
    /// Total removed/deleted video entries seen (both with and without a watch URL).
    pub fn filtered_removed(&self) -> usize {
        self.filtered_removed_no_url + self.marked_removed
    }

    /// Entries already dropped before entering the `plays` list (ads, Shorts,
    /// and removed videos without URLs).
    pub fn dropped_before_plays(&self) -> usize {
        self.filtered_ads + self.filtered_shorts + self.filtered_removed_no_url
    }

    /// Accumulates counts from another file in the same export.
    pub fn merge(&mut self, other: &Self) {
        self.raw_entries += other.raw_entries;
        self.filtered_ads += other.filtered_ads;
        self.filtered_shorts += other.filtered_shorts;
        self.filtered_removed_no_url += other.filtered_removed_no_url;
        self.marked_removed += other.marked_removed;
        self.filtered_other += other.filtered_other;
    }
}

/// Parsed Google Takeout watch-history entries and filter counters.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TakeoutWatchHistory {
    pub entries: Vec<TakeoutWatchEntry>,
    pub stats: TakeoutParseStats,
}

/// Parsed canonical YouTube `/watch` URL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedYoutubeUrl {
    pub video_id: String,
    pub is_music_host: bool,
}

/// Strips a browser duplicate suffix like `"watch-history (1)"` -> `"watch-history"`.
pub fn strip_copy_number(stem: &str) -> &str {
    let Some(rest) = stem.strip_suffix(')') else {
        return stem;
    };
    match rest.rsplit_once(" (") {
        Some((name, n))
            if !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()) && !name.trim().is_empty() =>
        {
            name
        }
        _ => stem,
    }
}

/// Whether a folded stem (without extension or copy number) is a Takeout search-history file.
pub fn is_takeout_search_history_stem(folded_stem: &str) -> bool {
    SEARCH_HISTORY_STEMS.contains(&folded_stem)
}

/// Whether a folded stem (without extension or copy number) is a known Takeout watch-history file.
pub fn is_takeout_watch_history_stem(folded_stem: &str) -> bool {
    WATCH_HISTORY_STEMS.contains(&folded_stem)
}

/// Whether `path` (zip entry path or relative filesystem path) is a Google
/// Takeout YouTube / YouTube Music watch-history JSON candidate.
pub fn is_takeout_watch_history_json_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = fold(&normalized);
    let mut parts: Vec<&str> = lower.split('/').filter(|p| !p.is_empty()).collect();
    let Some(name) = parts.pop() else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    let base = strip_copy_number(stem);
    if is_takeout_search_history_stem(base) {
        return false;
    }
    if is_takeout_watch_history_stem(base) {
        return true;
    }
    parts.iter().any(|p| p.contains("youtube"))
}

/// Whether `path` is a Google Takeout watch-history HTML candidate.
pub fn is_takeout_watch_history_html_path(path: &str) -> bool {
    let normalized = path.replace('\\', "/");
    let lower = fold(&normalized);
    let Some(name) = lower.split('/').rfind(|p| !p.is_empty()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".html").or_else(|| name.strip_suffix(".htm")) else {
        return false;
    };
    let base = strip_copy_number(stem);
    !is_takeout_search_history_stem(base)
}

/// Looks like a YouTube video id: YouTube id alphabet with at least one ASCII
/// letter and reasonable bounds (real ids are 11 chars; test fixtures also use
/// 6–20 chars).
pub fn is_youtube_video_id(s: &str) -> bool {
    (6..=20).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        && s.bytes().any(|b| b.is_ascii_alphabetic())
}

fn is_valid_reg_name_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    for label in host.split('.') {
        if label.is_empty() || label.len() > 63 {
            return false;
        }
        let bytes = label.as_bytes();
        if bytes[0] == b'-' || bytes[bytes.len() - 1] == b'-' {
            return false;
        }
        if !bytes.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-') {
            return false;
        }
    }
    true
}

fn parse_valid_port(port: &str) -> Option<u16> {
    if port.is_empty() || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>().ok()
}

fn split_http_host_and_rest(url: &str) -> Option<(String, &str)> {
    let trimmed = url.trim();
    let after_scheme = if trimmed.len() >= 8 && trimmed.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
        &trimmed[8..]
    } else if trimmed.len() >= 7 && trimmed.as_bytes()[..7].eq_ignore_ascii_case(b"http://") {
        &trimmed[7..]
    } else {
        return None;
    };
    let (authority, rest) = match after_scheme.find(['/', '?', '#']) {
        Some(idx) => (&after_scheme[..idx], &after_scheme[idx..]),
        None => (after_scheme, ""),
    };
    if authority.is_empty()
        || authority.contains('@')
        || authority.contains('\\')
        || authority.bytes().any(|b| b <= 0x20 || b >= 0x7f)
    {
        return None;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let (addr_str, after_close) = after_open.split_once(']')?;
        if addr_str.contains(['[', ']']) {
            return None;
        }
        let _: Ipv6Addr = addr_str.parse().ok()?;
        if !after_close.is_empty() {
            let port_str = after_close.strip_prefix(':')?;
            let _ = parse_valid_port(port_str)?;
        }
        format!("[{}]", addr_str.to_ascii_lowercase())
    } else {
        if authority.contains(['[', ']']) {
            return None;
        }
        let host_part = match authority.split_once(':') {
            Some((h, port_str)) => {
                let _ = parse_valid_port(port_str)?;
                h
            }
            None => authority,
        };
        if !is_valid_reg_name_host(host_part) {
            return None;
        }
        host_part.to_ascii_lowercase()
    };
    Some((host, rest))
}

fn is_youtube_host(host: &str) -> bool {
    matches!(host, "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com")
}

/// Returns `true` when `url` points to a YouTube Shorts URL (`/shorts/...`).
pub fn is_youtube_shorts_url(url: &str) -> bool {
    let Some((host, rest)) = split_http_host_and_rest(url) else {
        return false;
    };
    if !is_youtube_host(&host) {
        return false;
    }
    let path = rest.split(['?', '#']).next().unwrap_or("");
    path.eq_ignore_ascii_case("/shorts")
        || path
            .as_bytes()
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case(b"/shorts/"))
}

/// Extracts a canonical YouTube video id from a `/watch?v=...` URL on a
/// YouTube or YouTube Music host, strictly rejecting `/shorts/`, channel URLs,
/// posts, search pages, and non-YouTube domains.
pub fn parse_youtube_watch_url(url: &str) -> Option<ParsedYoutubeUrl> {
    let (host, rest) = split_http_host_and_rest(url)?;
    if !is_youtube_host(&host) {
        return None;
    }
    let (path, query_and_frag) = rest.split_once('?')?;
    if !path.eq_ignore_ascii_case("/watch") && !path.eq_ignore_ascii_case("/watch/") {
        return None;
    }
    let query = query_and_frag.split('#').next().unwrap_or(query_and_frag);
    let id = query
        .split('&')
        .find_map(|kv| kv.strip_prefix("v="))
        .map(str::trim)
        .filter(|v| is_youtube_video_id(v))?;
    Some(ParsedYoutubeUrl {
        video_id: id.to_owned(),
        is_music_host: host == "music.youtube.com",
    })
}

/// Whether `name` is an auto-generated YouTube music Topic channel
/// (`"<Artist> - Topic"`, `"<Artist> — тема"`, `"<Artist> - Тема"`, etc.).
pub fn is_topic_channel(name: &str) -> bool {
    let n = name.trim();
    TOPIC_SUFFIXES
        .iter()
        .any(|s| n.strip_suffix(s).is_some_and(|artist| !artist.trim().is_empty()))
}

/// Whether `name` is an official VEVO music channel (`"<Artist>VEVO"`).
pub fn is_vevo_channel(name: &str) -> bool {
    let n = name.trim();
    n.strip_suffix("VEVO")
        .is_some_and(|a| !a.trim_end_matches([' ', '-', '–', '—']).trim().is_empty())
}

/// Normalizes a YouTube channel name to an artist name by stripping `" - Topic"`,
/// localized `" — тема"` / `" - Тема"`, and `"VEVO"` suffixes.
pub fn extract_channel_artist(name: &str) -> String {
    let n = name.trim();
    for suffix in TOPIC_SUFFIXES {
        if let Some(artist) = n.strip_suffix(suffix) {
            let trimmed = artist.trim();
            if !trimmed.is_empty() {
                return trimmed.to_owned();
            }
        }
    }
    if let Some(artist) = n.strip_suffix("VEVO") {
        let trimmed = artist.trim_end_matches([' ', '-', '–', '—']).trim();
        if !trimmed.is_empty() {
            return trimmed.to_owned();
        }
    }
    n.to_owned()
}

/// Normalized artist key used when comparing channels against known artists.
pub fn artist_key(name: &str) -> String {
    fold(&extract_channel_artist(name))
}

/// Whether `text` (a `details[].name` entry or HTML caption) indicates a Google Ad.
pub fn is_google_ads_label(text: &str) -> bool {
    let folded = fold(text);
    GOOGLE_ADS_MARKERS.iter().any(|m| folded.contains(m))
}

/// Whether `title` (raw or stripped) represents a deleted, removed, or private video.
pub fn is_removed_video_title(title: &str) -> bool {
    let t = title.trim();
    if t.is_empty() || t.starts_with("http://") || t.starts_with("https://") {
        return true;
    }
    let folded = fold(t);
    REMOVED_VIDEO_TITLES.contains(&folded.as_str())
}

fn unwrap_guillemets(s: &str) -> &str {
    let t = s.trim();
    if let Some(inner) = t.strip_prefix('«').and_then(|r| r.strip_suffix('»'))
        && !inner.contains('»')
        && !inner.trim().is_empty()
    {
        return inner.trim();
    }
    t
}

/// Strips localized Google Takeout `"Watched …"` / `"Просмотрено видео «…»"`
/// prefixes and suffixes. Returns `""` for URL-only or removed/deleted video entries.
pub fn strip_watched_title(raw: &str) -> String {
    let normalized = raw.trim().replace('\u{a0}', " ");
    let t = normalized.trim();
    if is_removed_video_title(t) {
        return String::new();
    }
    let mut stripped = t;
    let mut unwrap_quotes = false;
    for &(prefix, has_video_word) in WATCHED_PREFIXES {
        if let Some(rest) = stripped.strip_prefix(prefix) {
            stripped = rest.trim();
            unwrap_quotes = has_video_word || stripped.starts_with('«');
            break;
        }
    }
    if stripped == t {
        for suffix in WATCHED_SUFFIXES {
            if let Some(rest) = stripped.strip_suffix(suffix) {
                stripped = rest.trim();
                break;
            }
        }
    }
    if unwrap_quotes {
        stripped = unwrap_guillemets(stripped);
    }
    if is_removed_video_title(stripped) {
        return String::new();
    }
    stripped.to_owned()
}

fn padded_words(text: &str) -> String {
    let words: String = fold(text)
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { ' ' })
        .collect();
    format!(" {} ", words.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Catches numbered podcast episode titles like `"Episode 12: our week"` or
/// `"Выпуск 5"` without false-positiving on songs like `"The Next Episode"`.
fn has_numbered_episode_marker(padded: &str) -> bool {
    let tokens: Vec<&str> = padded.split_whitespace().collect();
    tokens.windows(2).any(|w| {
        matches!(w[0], "episode" | "эпизод" | "выпуск")
            && !w[1].is_empty()
            && w[1].bytes().all(|b| b.is_ascii_digit())
    })
}

fn strong_non_music_title(title: &str) -> bool {
    let t = padded_words(title);
    STRONG_NON_MUSIC_TITLE_WORDS
        .iter()
        .any(|w| t.contains(&format!(" {w} ")))
        || has_numbered_episode_marker(&t)
}

fn ambiguous_non_music_title(title: &str) -> bool {
    let t = padded_words(title);
    AMBIGUOUS_NON_MUSIC_TITLE_WORDS
        .iter()
        .any(|w| t.contains(&format!(" {w} ")))
}

fn is_bare_ambiguous_song_title(title: &str) -> bool {
    let t = padded_words(title);
    let words: Vec<&str> = t.split_whitespace().collect();
    match words.as_slice() {
        [w] => AMBIGUOUS_NON_MUSIC_TITLE_WORDS.contains(w),
        ["the", w] => AMBIGUOUS_NON_MUSIC_TITLE_WORDS.contains(w),
        _ => false,
    }
}

/// Whether `title` carries clear non-music markers (podcasts, trailers, vlogs,
/// reactions, livestreams, unboxings, tutorials, tech reviews).
pub fn non_music_title(title: &str) -> bool {
    strong_non_music_title(title) || ambiguous_non_music_title(title)
}

/// Whether `channel` carries explicit non-music channel markers (e.g. `"Some Podcast"`).
pub fn non_music_channel(channel: &str) -> bool {
    if channel.trim().is_empty() {
        return false;
    }
    let c = padded_words(channel);
    NON_MUSIC_CHANNEL_WORDS
        .iter()
        .any(|w| c.contains(&format!(" {w} ")))
}

/// Whether `title` carries explicit music keywords (`OST`, `Official Video`, `MV`, etc.).
pub fn music_title(title: &str) -> bool {
    let folded = fold(title);
    let t = padded_words(title);
    MUSIC_TITLE_WORDS
        .iter()
        .any(|w| t.contains(&format!(" {w} ")))
        || MUSIC_VIDEO_MARKS.iter().any(|m| folded.contains(m))
}

/// Whether a playlist video title looks like music ([`music_title`] plus broader
/// upload words like `music`, `song`, `piano`, `theme`).
pub fn music_video_title(title: &str) -> bool {
    let folded = fold(title);
    let t = padded_words(title);
    music_title(title)
        || MUSIC_VIDEO_WORDS
            .iter()
            .any(|w| t.contains(&format!(" {w} ")))
        || MUSIC_VIDEO_MARKS.iter().any(|m| folded.contains(m))
}

/// Strict music-only filter for Google Takeout watch-history entries.
///
/// Accepts an entry only when it has strong music provenance:
/// 1. Auto-generated `"- Topic"` / `"— тема"` music channel (already non-`/shorts/`), OR
/// 2. `video_id` already matches a known YouTube music track (`known_ids`:
///    user's library, liked songs, saved songs, or individually verified songs), OR
/// 3. Non-music channel / strong non-music veto passes AND:
///    - explicit YouTube Music provenance (`header == "YouTube Music"` or `music.youtube.com` URL),
///      evaluating ambiguous words (`Trailer`, `Interview`, `Vlog`) contextually so legitimate
///      songs—especially with missing subtitles—are not falsely rejected, OR
///    - official VEVO channel (not vetoed as non-music), OR
///    - ordinary YouTube (`header == "YouTube"`, `www.youtube.com`) channel matching a known
///      library artist (`known_artists`, >= 3 chars) WITH explicit musical evidence (`music_title`).
///
/// Rejects regular `header == "YouTube"` videos from normal channels—including
/// non-music uploads from known artist channels (e.g., studio tours, Q&As)—as
/// well as Shorts, ads, podcasts, and removed videos.
pub fn is_music_watch_entry(
    meta: TakeoutWatchMeta,
    video_id: Option<&str>,
    title: &str,
    artist: &str,
    known_ids: &HashSet<String>,
    known_artists: &HashSet<String>,
) -> bool {
    if meta.removed || title.trim().is_empty() {
        return false;
    }
    let is_topic = meta.topic || is_topic_channel(artist);
    if is_topic || video_id.is_some_and(|id| known_ids.contains(id)) {
        return true;
    }
    if non_music_channel(artist) || strong_non_music_title(title) {
        return false;
    }
    let explicit_music = meta.music_app || meta.music_url;
    let is_vevo = meta.vevo || is_vevo_channel(artist);
    if ambiguous_non_music_title(title) {
        let allowed_under_ytm = explicit_music
            && (artist.trim().is_empty()
                || music_title(title)
                || is_bare_ambiguous_song_title(title));
        if !allowed_under_ytm {
            return false;
        }
    }
    if is_vevo || explicit_music {
        return true;
    }
    let artist_k = artist_key(artist);
    artist_k.chars().count() >= 3 && known_artists.contains(&artist_k) && music_title(title)
}

impl TakeoutWatchEntry {
    /// Applies [`is_music_watch_entry`] to this entry.
    pub fn is_music(&self, known_ids: &HashSet<String>, known_artists: &HashSet<String>) -> bool {
        is_music_watch_entry(
            self.meta,
            Some(self.video_id.as_str()),
            &self.title,
            &self.artist,
            known_ids,
            known_artists,
        )
    }
}

/// Filters `history` through [`is_music_watch_entry`], returning
/// `(kept_music_entries, total_filtered_non_music_count)`.
pub fn filter_music_watch_entries(
    history: TakeoutWatchHistory,
    known_ids: &HashSet<String>,
    known_artists: &HashSet<String>,
) -> (Vec<TakeoutWatchEntry>, usize) {
    let mut kept = Vec::with_capacity(history.entries.len());
    let mut filtered = history.stats.dropped_before_plays();
    for entry in history.entries {
        if entry.is_music(known_ids, known_artists) {
            kept.push(entry);
        } else {
            filtered += 1;
        }
    }
    (kept, filtered)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let d = i64::from(day);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parses an RFC-3339 / ISO-8601 timestamp (e.g. `2025-11-04T19:42:15.123Z` or
/// `2025-11-04T22:42:15+03:00`) into Unix milliseconds.
pub fn parse_rfc3339_ms(raw: &str) -> Option<UnixMs> {
    let s = raw.trim();
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !matches!(b[10], b'T' | b't' | b' ') {
        return None;
    }
    if b[13] != b':' || b[16] != b':' {
        return None;
    }
    let year: i64 = s.get(0..4)?.parse().ok()?;
    let month: u32 = s.get(5..7)?.parse().ok()?;
    let day: u32 = s.get(8..10)?.parse().ok()?;
    let hour: i64 = s.get(11..13)?.parse().ok()?;
    let min: i64 = s.get(14..16)?.parse().ok()?;
    let sec_raw: i64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    if !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=60).contains(&sec_raw) {
        return None;
    }
    let sec = sec_raw.min(59);

    let mut rest = s.get(19..)?;
    let mut millis: i64 = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let digit_len = after_dot.bytes().take_while(u8::is_ascii_digit).count();
        if digit_len == 0 {
            return None;
        }
        let frac = &after_dot[..digit_len];
        let mut mul = 100i64;
        for d in frac.bytes().take(3) {
            millis += i64::from(d - b'0') * mul;
            mul /= 10;
        }
        rest = &after_dot[digit_len..];
    }

    let offset_ms: i64 = if rest.eq_ignore_ascii_case("Z") {
        0
    } else {
        let (sign, tz) = if let Some(r) = rest.strip_prefix('+') {
            (1i64, r)
        } else if let Some(r) = rest.strip_prefix('-') {
            (-1i64, r)
        } else {
            return None;
        };
        let (off_h, off_m) = match tz.as_bytes() {
            [h1, h2, b':', m1, m2]
                if h1.is_ascii_digit()
                    && h2.is_ascii_digit()
                    && m1.is_ascii_digit()
                    && m2.is_ascii_digit() =>
            {
                (tz[0..2].parse::<i64>().ok()?, tz[3..5].parse::<i64>().ok()?)
            }
            [h1, h2, m1, m2]
                if h1.is_ascii_digit()
                    && h2.is_ascii_digit()
                    && m1.is_ascii_digit()
                    && m2.is_ascii_digit() =>
            {
                (tz[0..2].parse::<i64>().ok()?, tz[2..4].parse::<i64>().ok()?)
            }
            _ => return None,
        };
        if !(0..=23).contains(&off_h) || !(0..=59).contains(&off_m) {
            return None;
        }
        sign * (off_h * 3_600 + off_m * 60) * 1_000
    };

    let days = days_from_civil(year, month, day);
    let secs = days
        .checked_mul(86_400)?
        .checked_add(hour * 3_600 + min * 60 + sec)?;
    secs.checked_mul(1_000)?.checked_add(millis)?.checked_sub(offset_ms)
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn is_ad_json(v: &Value) -> bool {
    v.get("details")
        .and_then(Value::as_array)
        .is_some_and(|details| {
            details
                .iter()
                .filter_map(|d| str_of(d, "name"))
                .any(is_google_ads_label)
        })
}

/// Parses a Google Takeout `watch-history.json` array into structured watch
/// entries and detailed filter statistics (ads, Shorts, removed videos).
pub fn parse_watch_history_json(json: &Value) -> TakeoutWatchHistory {
    let mut out = TakeoutWatchHistory::default();
    let Some(items) = json.as_array() else {
        return out;
    };
    for v in items {
        out.stats.raw_entries += 1;
        let music_app = match str_of(v, "header") {
            Some("YouTube Music") => true,
            Some("YouTube") => false,
            _ => {
                out.stats.filtered_other += 1;
                continue;
            }
        };
        if is_ad_json(v) {
            out.stats.filtered_ads += 1;
            continue;
        }
        let raw_title = str_of(v, "title").unwrap_or_default();
        let Some(url) = str_of(v, "titleUrl") else {
            if !raw_title.is_empty() && strip_watched_title(raw_title).is_empty() {
                out.stats.filtered_removed_no_url += 1;
            } else {
                out.stats.filtered_other += 1;
            }
            continue;
        };
        if is_youtube_shorts_url(url) {
            out.stats.filtered_shorts += 1;
            continue;
        }
        let Some(parsed_url) = parse_youtube_watch_url(url) else {
            out.stats.filtered_other += 1;
            continue;
        };
        let Some(start_ms) = str_of(v, "time").and_then(parse_rfc3339_ms) else {
            out.stats.filtered_other += 1;
            continue;
        };
        let channel = v
            .get("subtitles")
            .and_then(Value::as_array)
            .and_then(|s| s.first())
            .and_then(|s| str_of(s, "name"));
        let topic = channel.is_some_and(is_topic_channel);
        let vevo = channel.is_some_and(is_vevo_channel);
        let artist = channel.map(extract_channel_artist).unwrap_or_default();
        let title = strip_watched_title(raw_title);
        let removed = title.is_empty();
        if removed {
            out.stats.marked_removed += 1;
        }
        out.entries.push(TakeoutWatchEntry {
            video_id: parsed_url.video_id,
            title,
            artist,
            start_ms,
            meta: TakeoutWatchMeta {
                music_app,
                music_url: parsed_url.is_music_host,
                topic,
                vevo,
                removed,
            },
        });
    }
    out
}

struct StripBomReader<R> {
    inner: R,
    prefix: [u8; 3],
    prefix_pos: usize,
    prefix_len: usize,
    checked: bool,
}

impl<R: Read> StripBomReader<R> {
    fn new(inner: R) -> Self {
        Self {
            inner,
            prefix: [0; 3],
            prefix_pos: 0,
            prefix_len: 0,
            checked: false,
        }
    }
}

impl<R: Read> Read for StripBomReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if !self.checked {
            while self.prefix_len < 3 {
                match self.inner.read(&mut self.prefix[self.prefix_len..]) {
                    Ok(0) => break,
                    Ok(n) => self.prefix_len += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            if self.prefix_len == 3 && self.prefix == *b"\xEF\xBB\xBF" {
                self.prefix_pos = 3;
            }
            self.checked = true;
        }
        if self.prefix_pos < self.prefix_len {
            let rem = self.prefix_len - self.prefix_pos;
            let n = rem.min(buf.len());
            buf[..n].copy_from_slice(&self.prefix[self.prefix_pos..self.prefix_pos + n]);
            self.prefix_pos += n;
            return Ok(n);
        }
        self.inner.read(buf)
    }
}

#[derive(Default)]
struct LenientString(Option<String>);

impl<'de> Deserialize<'de> for LenientString {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = LenientString;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an optional string")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(LenientString(Some(v.to_owned())))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(LenientString(Some(v)))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(LenientString(None))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(LenientString(None))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(LenientString(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

enum NameField {
    Name,
    Ignore,
}

impl<'de> Deserialize<'de> for NameField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NameField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a field name")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(if v == "name" { NameField::Name } else { NameField::Ignore })
            }
        }
        deserializer.deserialize_identifier(V)
    }
}

#[derive(Default)]
struct NamedObj(Option<String>);

impl<'de> Deserialize<'de> for NamedObj {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = NamedObj;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with a name field")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut name = None;
                while let Some(key) = map.next_key::<NameField>()? {
                    match key {
                        NameField::Name => name = map.next_value::<LenientString>()?.0,
                        NameField::Ignore => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(NamedObj(name))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(NamedObj(None))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(NamedObj(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct FirstNamed(Option<String>);

impl<'de> Deserialize<'de> for FirstNamed {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = FirstNamed;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a subtitles array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let first = seq.next_element::<NamedObj>()?.and_then(|n| n.0);
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(FirstNamed(first))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(FirstNamed(None))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(FirstNamed(None))
            }
        }
        deserializer.deserialize_any(V)
    }
}

#[derive(Default)]
struct HasGoogleAd(bool);

impl<'de> Deserialize<'de> for HasGoogleAd {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = HasGoogleAd;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a details array")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut is_ad = false;
                while let Some(NamedObj(name)) = seq.next_element::<NamedObj>()? {
                    if !is_ad
                        && let Some(n) = name.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        && is_google_ads_label(n)
                    {
                        is_ad = true;
                    }
                }
                Ok(HasGoogleAd(is_ad))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(HasGoogleAd(false))
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(HasGoogleAd(false))
            }
        }
        deserializer.deserialize_any(V)
    }
}

enum WatchField {
    Header,
    Title,
    TitleUrl,
    Time,
    Subtitles,
    Details,
    Ignore,
}

impl<'de> Deserialize<'de> for WatchField {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = WatchField;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a watch-history field name")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(match v {
                    "header" => WatchField::Header,
                    "title" => WatchField::Title,
                    "titleUrl" => WatchField::TitleUrl,
                    "time" => WatchField::Time,
                    "subtitles" => WatchField::Subtitles,
                    "details" => WatchField::Details,
                    _ => WatchField::Ignore,
                })
            }
        }
        deserializer.deserialize_identifier(V)
    }
}

#[derive(Default)]
struct RawWatchItem {
    header: Option<String>,
    title: Option<String>,
    title_url: Option<String>,
    time: Option<String>,
    channel: Option<String>,
    is_ad: bool,
}

impl<'de> Deserialize<'de> for RawWatchItem {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = RawWatchItem;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a watch-history entry object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut item = RawWatchItem::default();
                while let Some(key) = map.next_key::<WatchField>()? {
                    match key {
                        WatchField::Header => item.header = map.next_value::<LenientString>()?.0,
                        WatchField::Title => item.title = map.next_value::<LenientString>()?.0,
                        WatchField::TitleUrl => item.title_url = map.next_value::<LenientString>()?.0,
                        WatchField::Time => item.time = map.next_value::<LenientString>()?.0,
                        WatchField::Subtitles => item.channel = map.next_value::<FirstNamed>()?.0,
                        WatchField::Details => item.is_ad = map.next_value::<HasGoogleAd>()?.0,
                        WatchField::Ignore => {
                            let _ = map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(item)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(RawWatchItem::default())
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }

            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }

            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }

            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }

            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }

            fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
                Ok(RawWatchItem::default())
            }
        }
        deserializer.deserialize_any(V)
    }
}

fn trimmed_opt(opt: &Option<String>) -> Option<&str> {
    opt.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

fn process_raw_watch_item(
    item: RawWatchItem,
    stats: &mut TakeoutParseStats,
    on_entry: &mut impl FnMut(TakeoutWatchEntry),
) {
    stats.raw_entries += 1;
    let music_app = match trimmed_opt(&item.header) {
        Some("YouTube Music") => true,
        Some("YouTube") => false,
        _ => {
            stats.filtered_other += 1;
            return;
        }
    };
    if item.is_ad {
        stats.filtered_ads += 1;
        return;
    }
    let raw_title = trimmed_opt(&item.title).unwrap_or_default();
    let Some(url) = trimmed_opt(&item.title_url) else {
        if !raw_title.is_empty() && strip_watched_title(raw_title).is_empty() {
            stats.filtered_removed_no_url += 1;
        } else {
            stats.filtered_other += 1;
        }
        return;
    };
    if is_youtube_shorts_url(url) {
        stats.filtered_shorts += 1;
        return;
    }
    let Some(parsed_url) = parse_youtube_watch_url(url) else {
        stats.filtered_other += 1;
        return;
    };
    let Some(start_ms) = trimmed_opt(&item.time).and_then(parse_rfc3339_ms) else {
        stats.filtered_other += 1;
        return;
    };
    let channel = trimmed_opt(&item.channel);
    let topic = channel.is_some_and(is_topic_channel);
    let vevo = channel.is_some_and(is_vevo_channel);
    let artist = channel.map(extract_channel_artist).unwrap_or_default();
    let title = strip_watched_title(raw_title);
    let removed = title.is_empty();
    if removed {
        stats.marked_removed += 1;
    }
    on_entry(TakeoutWatchEntry {
        video_id: parsed_url.video_id,
        title,
        artist,
        start_ms,
        meta: TakeoutWatchMeta {
            music_app,
            music_url: parsed_url.is_music_host,
            topic,
            vevo,
            removed,
        },
    });
}

struct WatchHistorySeed<'a, F> {
    on_entry: &'a mut F,
}

impl<'de, F: FnMut(TakeoutWatchEntry)> DeserializeSeed<'de> for WatchHistorySeed<'_, F> {
    type Value = TakeoutParseStats;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de, F: FnMut(TakeoutWatchEntry)> Visitor<'de> for WatchHistorySeed<'_, F> {
    type Value = TakeoutParseStats;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a Google Takeout watch-history JSON array")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut stats = TakeoutParseStats::default();
        while let Some(item) = seq.next_element::<RawWatchItem>()? {
            process_raw_watch_item(item, &mut stats, &mut *self.on_entry);
        }
        Ok(stats)
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
        Ok(TakeoutParseStats::default())
    }

    fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }

    fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }

    fn visit_bool<E: de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }

    fn visit_i64<E: de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }

    fn visit_u64<E: de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }

    fn visit_f64<E: de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }

    fn visit_str<E: de::Error>(self, _: &str) -> Result<Self::Value, E> {
        Ok(TakeoutParseStats::default())
    }
}

/// Streams a Google Takeout `watch-history.json` directly from `reader`
/// (optionally UTF-8 BOM-prefixed) into `on_entry` one typed item at a time,
/// without building an intermediate `serde_json::Value` DOM.
pub fn parse_watch_history_json_reader<R: Read>(
    reader: R,
    mut on_entry: impl FnMut(TakeoutWatchEntry),
) -> Result<TakeoutParseStats, String> {
    let mut de = serde_json::Deserializer::from_reader(StripBomReader::new(reader));
    let stats = WatchHistorySeed {
        on_entry: &mut on_entry,
    }
    .deserialize(&mut de)
    .map_err(|e| e.to_string())?;
    de.end().map_err(|e| e.to_string())?;
    Ok(stats)
}

/// Parses raw UTF-8 (optionally BOM-prefixed) `watch-history.json` bytes using
/// incremental typed deserialization (no `serde_json::Value` DOM).
pub fn parse_watch_history_json_bytes(bytes: &[u8]) -> Result<TakeoutWatchHistory, String> {
    let mut entries = Vec::new();
    let stats = parse_watch_history_json_reader(bytes, |entry| entries.push(entry))?;
    Ok(TakeoutWatchHistory { entries, stats })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_en_ru_and_localized_takeout_paths() {
        assert!(is_takeout_watch_history_json_path(
            "Takeout/YouTube and YouTube Music/history/watch-history.json"
        ));
        assert!(is_takeout_watch_history_json_path(
            "Takeout/YouTube и YouTube Music/история/watch-history.json"
        ));
        assert!(is_takeout_watch_history_json_path(
            "Takeout/YouTube и YouTube Music/история/история-просмотров.json"
        ));
        assert!(is_takeout_watch_history_json_path(
            "Takeout/YouTube и YouTube Music/история/история просмотра.json"
        ));
        assert!(is_takeout_watch_history_json_path("история-просмотров (1).json"));
        assert!(is_takeout_watch_history_json_path("watch-history (2).json"));
        // Search history must be excluded even under YouTube folders.
        assert!(!is_takeout_watch_history_json_path(
            "Takeout/YouTube and YouTube Music/history/search-history.json"
        ));
        assert!(!is_takeout_watch_history_json_path(
            "Takeout/YouTube и YouTube Music/история/история поиска.json"
        ));
        assert!(!is_takeout_watch_history_json_path(
            "Takeout/YouTube и YouTube Music/история/история-поиска.json"
        ));
        assert!(!is_takeout_watch_history_json_path("other/data.json"));
        assert!(is_takeout_watch_history_html_path(
            "Takeout/YouTube и YouTube Music/история/watch-history.html"
        ));
        assert!(!is_takeout_watch_history_html_path(
            "Takeout/YouTube и YouTube Music/история/история поиска.html"
        ));
    }

    #[test]
    fn parses_rfc3339_timestamps_accurately() {
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339_ms("1970-01-01T00:00:01.5Z"), Some(1_500));
        assert_eq!(parse_rfc3339_ms("2025-11-04T19:42:15.123Z"), Some(1_762_285_335_123));
        assert_eq!(parse_rfc3339_ms("2025-11-04T22:42:15.123+03:00"), Some(1_762_285_335_123));
        assert_eq!(parse_rfc3339_ms("2025-11-04T15:12:15.123456-04:30"), Some(1_762_285_335_123));
        assert_eq!(parse_rfc3339_ms("2024-02-29T00:00:00Z"), Some(1_709_164_800_000));
        assert_eq!(parse_rfc3339_ms("2025-02-29T00:00:00Z"), None);
        assert_eq!(parse_rfc3339_ms("not-a-time"), None);
    }

    #[test]
    fn extracts_video_ids_and_rejects_shorts_channels_and_posts() {
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com/watch?v=dQw4w9WgXcQ"),
            Some(ParsedYoutubeUrl {
                video_id: "dQw4w9WgXcQ".into(),
                is_music_host: true,
            })
        );
        assert_eq!(
            parse_youtube_watch_url("https://www.youtube.com/watch?feature=x&v=abcdefghijk#t=10"),
            Some(ParsedYoutubeUrl {
                video_id: "abcdefghijk".into(),
                is_music_host: false,
            })
        );
        assert!(is_youtube_shorts_url("https://www.youtube.com/shorts/dQw4w9WgXcQ"));
        assert_eq!(parse_youtube_watch_url("https://www.youtube.com/shorts/dQw4w9WgXcQ"), None);
        assert_eq!(
            parse_youtube_watch_url("https://www.youtube.com/shorts/dQw4w9WgXcQ?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://www.youtube.com/channel/UCxxxxxxxxxxxxxxxxxxxxxx"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://www.youtube.com/post/Ugkx1234567890"),
            None
        );
        assert_eq!(parse_youtube_watch_url("https://play.google.com/watch?v=notyoutube1"), None);
        assert_eq!(parse_youtube_watch_url("https://www.youtube.com/watch?v=short"), None);
    }

    #[test]
    fn strips_localized_watched_titles_and_topic_vevo_artists() {
        assert_eq!(strip_watched_title("Watched One More Time"), "One More Time");
        assert_eq!(strip_watched_title("Просмотрено видео «Группа крови»"), "Группа крови");
        assert_eq!(strip_watched_title("Вы посмотрели видео Спокойная ночь"), "Спокойная ночь");
        assert_eq!(strip_watched_title("Вы смотрели видео «Кукушка»"), "Кукушка");
        assert_eq!(strip_watched_title("Просмотрено: Звезда по имени Солнце"), "Звезда по имени Солнце");
        assert_eq!(strip_watched_title("Watched a video that has been removed"), "");
        assert_eq!(strip_watched_title("Вы посмотрели удалённое видео"), "");
        assert_eq!(strip_watched_title("Watched https://music.youtube.com/watch?v=removedvid1"), "");
        assert_eq!(strip_watched_title("https://www.youtube.com/watch?v=removedvid1"), "");

        assert!(is_topic_channel("Daft Punk - Topic"));
        assert!(is_topic_channel("Кино — Тема"));
        assert!(is_topic_channel("Кино - тема"));
        assert!(!is_topic_channel(" - Topic"));
        assert_eq!(extract_channel_artist("Daft Punk - Topic"), "Daft Punk");
        assert_eq!(extract_channel_artist("Кино — Тема"), "Кино");
        assert_eq!(extract_channel_artist("Кино - тема"), "Кино");
        assert_eq!(extract_channel_artist("ImagineDragonsVEVO"), "ImagineDragons");
        assert_eq!(extract_channel_artist("Queen - VEVO"), "Queen");
        assert!(is_vevo_channel("ImagineDragonsVEVO"));
        assert!(!is_vevo_channel("VEVO"));
    }

    #[test]
    fn parses_en_and_ru_watch_history_json_with_strict_music_only_filter() {
        let json = serde_json::json!([
            // 1. YouTube Music app play with plain artist channel (no "- Topic", no title keywords) -> KEPT
            {
                "header": "YouTube Music",
                "title": "Watched Bohemian Rhapsody",
                "titleUrl": "https://music.youtube.com/watch?v=fJ9rUzIMcZQ",
                "subtitles": [{"name": "Queen Official", "url": "https://www.youtube.com/channel/UCiMhD4jzUqG-IgPzUmmytRQ"}],
                "time": "2025-11-04T19:42:15.123Z"
            },
            // 2. Russian Takeout entry with "YouTube" header but music.youtube.com URL -> KEPT
            {
                "header": "YouTube",
                "title": "Просмотрено видео «Группа крови»",
                "titleUrl": "https://music.youtube.com/watch?v=ytGruppaK01",
                "subtitles": [{"name": "Кино — Тема", "url": "https://www.youtube.com/channel/UC1"}],
                "time": "2025-11-04T19:47:00.000Z"
            },
            // 3. Regular YouTube header, auto-generated Russian "- тема" Topic channel -> KEPT
            {
                "header": "YouTube",
                "title": "Вы посмотрели видео Спокойная ночь",
                "titleUrl": "https://www.youtube.com/watch?v=ytSpokoyn01",
                "subtitles": [{"name": "Кино - тема", "url": "https://www.youtube.com/channel/UC1"}],
                "time": "2025-11-04T19:52:00.000Z"
            },
            // 4. Regular YouTube header, video already known in user's library -> KEPT
            {
                "header": "YouTube",
                "title": "Watched Rare Live Session",
                "titleUrl": "https://www.youtube.com/watch?v=knownLibVid",
                "subtitles": [{"name": "Random Uploader"}],
                "time": "2025-11-04T20:00:00.000Z"
            },
            // 5. Regular YouTube gaming/vlog/tech review -> REJECTED
            {
                "header": "YouTube",
                "title": "Watched RTX 5090 Tech Review & Benchmarks",
                "titleUrl": "https://www.youtube.com/watch?v=techRev0001",
                "subtitles": [{"name": "Tech Channel"}],
                "time": "2025-11-04T20:10:00.000Z"
            },
            // 6. Regular YouTube vlog with "Official Video" in title (non-music provenance) -> REJECTED
            {
                "header": "YouTube",
                "title": "Watched My Summer Vlog (Official Video)",
                "titleUrl": "https://www.youtube.com/watch?v=plainVlog01",
                "subtitles": [{"name": "Blogger"}],
                "time": "2025-11-04T20:15:00.000Z"
            },
            // 7. YouTube Shorts EVEN WITH "- Topic" channel -> REJECTED
            {
                "header": "YouTube",
                "title": "Watched Short Clip",
                "titleUrl": "https://www.youtube.com/shorts/shortVid001",
                "subtitles": [{"name": "Daft Punk - Topic"}],
                "time": "2025-11-04T20:20:00.000Z"
            },
            // 8. English Google Ad -> REJECTED
            {
                "header": "YouTube Music",
                "title": "Watched Buy This Product",
                "titleUrl": "https://www.youtube.com/watch?v=adVideo0001",
                "details": [{"name": "From Google Ads"}],
                "time": "2025-11-04T20:21:00.000Z"
            },
            // 9. Russian Google Ad -> REJECTED
            {
                "header": "YouTube",
                "title": "Просмотрено видео «Реклама сервиса»",
                "titleUrl": "https://www.youtube.com/watch?v=adVideo0002",
                "details": [{"name": "Google Реклама"}],
                "time": "2025-11-04T20:22:00.000Z"
            },
            // 10. Removed video without URL -> REJECTED
            {
                "header": "YouTube Music",
                "title": "Watched a video that has been removed",
                "time": "2025-11-04T20:25:00.000Z"
            },
            // 11. Removed video with URL as title -> REJECTED
            {
                "header": "YouTube Music",
                "title": "https://music.youtube.com/watch?v=removedVid1",
                "titleUrl": "https://music.youtube.com/watch?v=removedVid1",
                "time": "2025-11-04T20:26:00.000Z"
            },
            // 12. Podcast under YouTube Music -> REJECTED
            {
                "header": "YouTube Music",
                "title": "Watched Episode 12: our week",
                "titleUrl": "https://music.youtube.com/watch?v=podcast0001",
                "subtitles": [{"name": "Some Podcast"}],
                "time": "2025-11-04T20:30:00.000Z"
            },
            // 13. Non-watch post URL -> REJECTED
            {
                "header": "YouTube",
                "title": "Viewed community post",
                "titleUrl": "https://www.youtube.com/post/Ugkx1234567890",
                "time": "2025-11-04T20:35:00.000Z"
            }
        ]);

        let parsed = parse_watch_history_json(&json);
        assert_eq!(parsed.stats.raw_entries, 13);
        assert_eq!(parsed.stats.filtered_ads, 2);
        assert_eq!(parsed.stats.filtered_shorts, 1);
        assert_eq!(parsed.stats.filtered_removed_no_url, 1);
        assert_eq!(parsed.stats.marked_removed, 1);
        assert_eq!(parsed.stats.filtered_removed(), 2);
        assert_eq!(parsed.stats.filtered_other, 1);

        let known_ids = HashSet::from(["knownLibVid".to_owned()]);
        let known_artists = HashSet::new();
        let (music, filtered_total) = filter_music_watch_entries(parsed, &known_ids, &known_artists);

        let ids: Vec<&str> = music.iter().map(|e| e.video_id.as_str()).collect();
        assert_eq!(ids, ["fJ9rUzIMcZQ", "ytGruppaK01", "ytSpokoyn01", "knownLibVid"]);
        assert_eq!(music[0].title, "Bohemian Rhapsody");
        assert_eq!(music[0].artist, "Queen Official");
        assert_eq!(music[0].start_ms, 1_762_285_335_123);
        assert_eq!(music[1].title, "Группа крови");
        assert_eq!(music[1].artist, "Кино");
        assert!(music[1].meta.music_url && music[1].meta.topic);
        assert_eq!(music[2].title, "Спокойная ночь");
        assert_eq!(music[2].artist, "Кино");
        assert!(music[2].meta.topic && !music[2].meta.music_app);
        // Filtered: 2 ads + 1 short + 2 removed + 2 regular YT + 1 YTM podcast = 8
        assert_eq!(filtered_total, 8);
    }

    #[test]
    fn strict_url_authority_rejects_userinfo_brackets_and_stray_colons() {
        // Valid URLs including explicit port and mixed case scheme/host.
        assert_eq!(
            parse_youtube_watch_url("HTTPS://Music.YouTube.COM:443/watch?v=dQw4w9WgXcQ"),
            Some(ParsedYoutubeUrl {
                video_id: "dQw4w9WgXcQ".into(),
                is_music_host: true,
            })
        );
        assert_eq!(
            parse_youtube_watch_url("http://www.youtube.com:80/watch?v=abcdefghijk"),
            Some(ParsedYoutubeUrl {
                video_id: "abcdefghijk".into(),
                is_music_host: false,
            })
        );
        // Reject userinfo (`@`) smuggling YouTube host before evil host.
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com@evil.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com:80@evil.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://user:pass@music.youtube.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert!(!is_youtube_shorts_url("https://www.youtube.com@evil.com/shorts/dQw4w9WgXcQ"));
        // Reject stray colons, empty ports, non-digit ports, and overflowing ports.
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com:/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com:abc/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com:443:80/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com:99999/watch?v=dQw4w9WgXcQ"),
            None
        );
        // Reject invalid brackets, backslashes, trailing/empty DNS labels, and IPv6 hosts.
        assert_eq!(
            parse_youtube_watch_url("https://[music.youtube.com]/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com]/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://[::1]/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music.youtube.com\\@evil.com/watch?v=dQw4w9WgXcQ"),
            None
        );
        assert_eq!(
            parse_youtube_watch_url("https://music..youtube.com/watch?v=dQw4w9WgXcQ"),
            None
        );
    }

    #[test]
    fn classifier_requires_musical_evidence_for_plain_artist_channels_and_respects_ytm_song_titles() {
        let known_ids = HashSet::from(["knownTrack1".to_owned()]);
        let known_artists = HashSet::from([artist_key("Kevin Penkin"), artist_key("Daft Punk")]);
        let plain = TakeoutWatchMeta::default();
        let ytm_app = TakeoutWatchMeta {
            music_app: true,
            ..Default::default()
        };
        let ytm_url = TakeoutWatchMeta {
            music_url: true,
            ..Default::default()
        };
        let topic = TakeoutWatchMeta {
            topic: true,
            ..Default::default()
        };
        let vevo = TakeoutWatchMeta {
            vevo: true,
            ..Default::default()
        };

        // Ordinary YouTube video from a known artist channel without musical evidence -> REJECTED.
        assert!(!is_music_watch_entry(
            plain,
            Some("studioTour1"),
            "Studio tour",
            "Kevin Penkin",
            &known_ids,
            &known_artists,
        ));
        assert!(!is_music_watch_entry(
            plain,
            Some("artistQa001"),
            "Q&A with fans",
            "Daft Punk",
            &known_ids,
            &known_artists,
        ));
        // Ordinary YouTube from known artist WITH musical evidence, Topic, VEVO, or known track -> ACCEPTED.
        assert!(is_music_watch_entry(
            plain,
            Some("artistMv001"),
            "Kevin Penkin - Hanezeve Caradhina (Official Audio)",
            "Kevin Penkin",
            &known_ids,
            &known_artists,
        ));
        assert!(is_music_watch_entry(
            plain,
            Some("knownTrack1"),
            "Studio tour",
            "Kevin Penkin",
            &known_ids,
            &known_artists,
        ));
        assert!(is_music_watch_entry(
            topic,
            Some("topicSong01"),
            "Studio tour",
            "Kevin Penkin",
            &known_ids,
            &known_artists,
        ));
        assert!(is_music_watch_entry(
            vevo,
            Some("vevoSong001"),
            "One More Time",
            "Daft Punk",
            &known_ids,
            &known_artists,
        ));
        // Ordinary YouTube from unknown channel with music keywords still rejected.
        assert!(!is_music_watch_entry(
            plain,
            Some("unknownMv01"),
            "Some song (Official Video)",
            "Random Channel",
            &known_ids,
            &known_artists,
        ));

        // Explicit YouTube Music history entries with missing subtitles and legitimate song titles
        // "Trailer", "Interview", or "Vlog" -> ACCEPTED (not falsely vetoed).
        for title in ["Trailer", "Interview", "Vlog", "The Interview"] {
            assert!(
                is_music_watch_entry(ytm_app, Some("ytmSong0001"), title, "", &known_ids, &known_artists),
                "YTM app entry without subtitles titled {title:?} must pass"
            );
            assert!(
                is_music_watch_entry(ytm_url, Some("ytmSong0002"), title, "", &known_ids, &known_artists),
                "music.youtube.com entry without subtitles titled {title:?} must pass"
            );
        }
        // Genuine non-music content under YouTube Music remains rejected.
        assert!(!is_music_watch_entry(
            ytm_app,
            Some("ytmPod00001"),
            "Episode 12: our week",
            "",
            &known_ids,
            &known_artists,
        ));
        assert!(!is_music_watch_entry(
            ytm_app,
            Some("ytmPod00002"),
            "Podcast #42",
            "Talk show",
            &known_ids,
            &known_artists,
        ));
        assert!(!is_music_watch_entry(
            ytm_app,
            Some("ytmTrl00001"),
            "OMORI Trailer",
            "OMOCAT",
            &known_ids,
            &known_artists,
        ));
        assert!(!is_music_watch_entry(
            plain,
            Some("plainTrl001"),
            "Trailer",
            "",
            &known_ids,
            &known_artists,
        ));
    }

    #[test]
    fn streaming_json_reader_matches_dom_parser_with_bom_and_non_array_safety() {
        let payload = serde_json::json!([
            {
                "header": "YouTube Music",
                "title": "Watched Trailer",
                "titleUrl": "https://music.youtube.com/watch?v=ytTrailer01",
                "time": "2025-11-04T19:42:15.789Z",
                "products": ["YouTube"],
                "activityControls": ["YouTube watch history"]
            },
            {
                "header": "YouTube",
                "title": "Watched Ad",
                "titleUrl": "https://www.youtube.com/watch?v=ytAd0000001",
                "details": [{"name": "From Google Ads"}],
                "time": "2025-11-04T19:43:00.000Z"
            },
            null,
            {
                "header": "YouTube",
                "title": 123,
                "titleUrl": "https://www.youtube.com/shorts/short000001",
                "subtitles": "not-an-array",
                "details": null,
                "time": "2025-11-04T19:44:00.000Z"
            }
        ]);
        let mut with_bom = b"\xEF\xBB\xBF".to_vec();
        with_bom.extend_from_slice(payload.to_string().as_bytes());

        let streamed = parse_watch_history_json_bytes(&with_bom).unwrap();
        let dom = parse_watch_history_json(&payload);
        assert_eq!(streamed, dom);
        assert_eq!(streamed.entries.len(), 1);
        assert_eq!(streamed.entries[0].video_id, "ytTrailer01");
        assert_eq!(streamed.entries[0].title, "Trailer");
        assert_eq!(streamed.entries[0].artist, "");
        assert_eq!(streamed.stats.raw_entries, 4);
        assert_eq!(streamed.stats.filtered_ads, 1);
        assert_eq!(streamed.stats.filtered_shorts, 1);
        assert_eq!(streamed.stats.filtered_other, 1);

        // Non-array JSON objects return empty history cleanly without failing.
        let non_array = parse_watch_history_json_bytes(b"{\"unrelated\": [1, 2, 3]}").unwrap();
        assert!(non_array.entries.is_empty());
        assert_eq!(non_array.stats.raw_entries, 0);
    }
}
