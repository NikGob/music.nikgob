//! Instant bilingual (RU + EN) settings search integrated into the single
//! unified top search bar: partial prefixes, curated synonyms, RU↔EN keyboard
//! layout correction, and typo tolerance, with noise suppression so regular
//! music queries never produce false setting hits.

use egui::{Align, Context, Id, Layout, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::{self, Locale};
use nikgob_view::{CoverShape, Service, SoloistPhase, SourceKey, ViewState};

use super::settings_help::{ALL, Level, SettingId};
use crate::{
    Icon, Theme, TypeRole,
    components::{Radii, paint},
    tokens::shape,
};

const MAX_RESULTS: usize = 24;

/// A matched setting row ranked by relevance.
#[derive(Clone, Debug)]
pub(crate) struct Hit {
    pub id: SettingId,
    pub score: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CacheKey {
    query: String,
    own_build: bool,
    on_settings: bool,
    locale: Locale,
    visibility: u64,
}

#[derive(Clone)]
struct CachedSearch {
    key: CacheKey,
    hits: Vec<Hit>,
}

fn visibility_key(state: &ViewState) -> u64 {
    let mut bits = 0u64;
    let p = &state.prefs;
    if p.scrobble_lastfm {
        bits |= 1 << 0;
    }
    if p.lastfm_session_configured {
        bits |= 1 << 1;
    }
    if p.lastfm_auth_pending {
        bits |= 1 << 2;
    }
    if !p.home_hidden_mixes.is_empty() {
        bits |= 1 << 3;
    }
    if state.account(Service::Spotify).is_some_and(|a| a.account.is_logged_in()) {
        bits |= 1 << 4;
    }
    if state
        .account(Service::Spotify)
        .is_some_and(|a| a.soloist.as_ref().is_some_and(|so| so.phase != SoloistPhase::Unsupported))
    {
        bits |= 1 << 5;
    }
    if state.account(Service::Youtube).is_some_and(|a| a.account.is_logged_in()) {
        bits |= 1 << 6;
    }
    if state.account(Service::Soundcloud).is_some_and(|a| a.account.is_logged_in()) {
        bits |= 1 << 7;
    }
    if p.scrobble_listenbrainz {
        bits |= 1 << 8;
    }
    if !state.mesh.nearby.is_empty() {
        bits |= 1 << 9;
    }
    match p.cover_shape {
        CoverShape::Original => {}
        CoverShape::Random => bits |= 1 << 10,
        _ => bits |= 1 << 11,
    }
    if !state.downloads.sources.is_empty() {
        bits |= 1 << 12;
        for (i, k) in SourceKey::ALL.iter().enumerate() {
            // Bits 62 and 63 track the two independent karaoke visibility conditions.
            if i < 49 && state.downloads.sources.iter().any(|v| v.key == *k && v.available) {
                bits |= 1u64 << (13 + i);
            }
        }
    }
    if state.karaoke.cache_bytes > 0 {
        bits |= 1 << 62;
    }
    if state.karaoke.available {
        bits |= 1u64 << 63;
    }
    bits
}

/// Whether `id` is actually reachable on the current platform and in `state`.
fn is_visible(id: SettingId, own_build: bool, state: Option<&ViewState>) -> bool {
    if matches!(id, SettingId::RadioSource | SettingId::NoSeed) {
        return false;
    }
    if id.level() == Level::Dev && !own_build {
        return false;
    }
    #[cfg(not(windows))]
    if matches!(id, SettingId::ProtocolNikgob | SettingId::ProtocolSpotify | SettingId::LyricsGpu) {
        return false;
    }
    if let SettingId::Preset(area) = id
        && area.names().is_empty()
    {
        return false;
    }
    if id == SettingId::DemoProfile && nikgob_view::dev::profile() {
        return false;
    }
    let Some(st) = state else {
        return true;
    };
    let p = &st.prefs;
    let logged_in = |svc: Service| st.account(svc).is_some_and(|a| a.account.is_logged_in());
    match id {
        SettingId::LastfmAuth => p.scrobble_lastfm || p.lastfm_session_configured || p.lastfm_auth_pending,
        SettingId::LastfmKey | SettingId::LastfmSecret => {
            (p.scrobble_lastfm || p.lastfm_auth_pending) && !p.lastfm_session_configured
        }
        SettingId::ListenbrainzToken => p.scrobble_listenbrainz,
        // Nearby devices moved to `Route::Devices`; no longer rendered in Settings.
        SettingId::MeshNearby => false,
        SettingId::ShapeRange => p.cover_shape == CoverShape::Random,
        SettingId::ShapePick => !matches!(p.cover_shape, CoverShape::Original | CoverShape::Random),
        SettingId::HiddenMixes => !p.home_hidden_mixes.is_empty(),
        SettingId::SpotifyPlayback | SettingId::ImportSpotify => logged_in(Service::Spotify),
        SettingId::SpotifySoloist => {
            logged_in(Service::Spotify)
                && st
                    .account(Service::Spotify)
                    .is_some_and(|a| a.soloist.as_ref().is_some_and(|so| so.phase != SoloistPhase::Unsupported))
        }
        SettingId::SpotifyPersonal => !logged_in(Service::Spotify),
        SettingId::ImportYouTube => logged_in(Service::Youtube),
        SettingId::YouTubeCookies => !logged_in(Service::Youtube),
        SettingId::ImportSoundCloud => logged_in(Service::Soundcloud),
        SettingId::SoundCloudToken => !logged_in(Service::Soundcloud),
        SettingId::DownloadSource(k) => {
            st.downloads.sources.is_empty()
                || st
                    .downloads
                    .sources
                    .iter()
                    .any(|v| v.key == k && (v.available || matches!(k, SourceKey::Torrents | SourceKey::Soulseek)))
        }
        SettingId::KaraokeCache => st.karaoke.available || st.karaoke.cache_bytes > 0,
        SettingId::KaraokeModel | SettingId::KaraokeShowButton => st.karaoke.available,
        _ => true,
    }
}

/// Cached variant of [`search_unified_for`] stored in egui temporary memory so
/// settings search is never recomputed every frame while the query is unchanged.
pub(crate) fn search_unified_cached(
    ctx: &Context,
    query: &str,
    own_build: bool,
    on_settings: bool,
    state: &ViewState,
) -> Vec<Hit> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let key = CacheKey {
        query: trimmed.to_owned(),
        own_build,
        on_settings,
        locale: i18n::locale(),
        visibility: visibility_key(state),
    };
    let cache_id = Id::new("md3e-settings-search-cache");
    if let Some(cached) = ctx.data(|d| d.get_temp::<CachedSearch>(cache_id))
        && cached.key == key
    {
        return cached.hits;
    }
    let hits = search_unified_for(trimmed, own_build, on_settings, Some(state));
    ctx.data_mut(|d| {
        d.insert_temp(cache_id, CachedSearch { key, hits: hits.clone() });
    });
    hits
}

/// Searches visible settings for the unified search bar.
///
/// When `on_settings` is `false` (searching from Home/Library/etc.), requires
/// strong matches on setting titles or direct keywords (never weak help-text
/// fragments, tab names, or music-colliding stopwords) so music searches stay
/// spotless. When `on_settings` is `true`, also allows help, tab, and option matches.
#[cfg(test)]
pub(crate) fn search_unified(query: &str, own_build: bool, on_settings: bool) -> Vec<Hit> {
    search_unified_for(query, own_build, on_settings, None)
}

pub(crate) fn search_unified_for(
    query: &str,
    own_build: bool,
    on_settings: bool,
    state: Option<&ViewState>,
) -> Vec<Hit> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let primary_tokens = tokenize(trimmed);
    if primary_tokens.is_empty() {
        return Vec::new();
    }
    // Avoid noisy single-character matches unless already on Settings.
    let total_chars: usize = primary_tokens.iter().map(|t| t.chars().count()).sum();
    if !on_settings && total_chars < 2 {
        return Vec::new();
    }
    // Single common or music-colliding word (e.g. "the", "blur", "wave", "песня")
    // must not hijack global search with unrelated settings.
    if !on_settings && primary_tokens.len() == 1 && is_stopword(&primary_tokens[0]) {
        return Vec::new();
    }

    let swapped_tokens = qwerty_swap(trimmed)
        .map(|s| tokenize(&s))
        .filter(|t| !t.is_empty() && *t != primary_tokens);
    let strict = !on_settings;

    let mut hits: Vec<Hit> = Vec::new();
    for &id in ALL {
        if !is_visible(id, own_build, state) {
            continue;
        }
        let s1 = score_id(id, &primary_tokens, strict);
        let s2 = swapped_tokens
            .as_deref()
            .filter(|t| !strict || !(t.len() == 1 && is_stopword(&t[0])))
            .and_then(|t| score_id(id, t, strict))
            .map(|s| s.saturating_sub(4));
        if let Some(score) = s1.max(s2) {
            hits.push(Hit { id, score });
        }
    }
    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| a.id.tab().cmp(&b.id.tab()))
            .then_with(|| a.id.label().cmp(b.id.label()))
    });
    hits.truncate(MAX_RESULTS);
    hits
}

/// Compact single-line setting row used inside the floating Search Preview dropdown.
pub(crate) fn preview_row(ui: &mut Ui, id: SettingId) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = i18n::locale();
    let tabs = i18n::settings::tabs_in(loc);
    let tab_label = tabs.get(id.tab()).copied().unwrap_or("");
    let label = id.label_in(loc);
    let deep_badge = (id.level() != Level::Simple).then(|| i18n::settings_in(loc).level_deep);

    let w = ui.available_width();
    let h = 44.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let radii = Radii::all(shape::MEDIUM);
    if resp.hovered() {
        paint::container(ui.painter(), rect, radii, s.surface_container_highest, Stroke::NONE);
    }

    let icon_rect = Rect::from_center_size(pos2(rect.left() + 22.0, rect.center().y), vec2(20.0, 20.0));
    ui.put(icon_rect, Icon::Settings.widget(false, s.primary, 20.0));

    let inner = Rect::from_min_max(pos2(rect.left() + 44.0, rect.top()), pos2(rect.right() - 12.0, rect.bottom()));
    let mut rui = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center))
            .id_salt(("set-prev", id)),
    );
    rui.add(egui::Label::new(TypeRole::BodyLarge.style().rich(label, s.on_surface)).truncate());
    rui.with_layout(Layout::right_to_left(Align::Center), |ui| {
        pill(ui, tab_label, s.secondary_container, s.on_secondary_container);
        if let Some(d) = deep_badge {
            ui.add_space(4.0);
            pill(ui, d, s.surface_container, s.on_surface_variant);
        }
    });

    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

/// Full setting card with description and badges used on the dedicated Search Page.
pub(crate) fn result_card(ui: &mut Ui, id: SettingId) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = i18n::locale();
    let tabs = i18n::settings::tabs_in(loc);
    let tab_label = tabs.get(id.tab()).copied().unwrap_or("");
    let label = id.label_in(loc);
    let help = id.help_in(loc);
    let deep_badge = (id.level() != Level::Simple).then(|| i18n::settings_in(loc).level_deep);

    let w = ui.available_width();
    let h = if help.is_empty() { 56.0 } else { 74.0 };
    let (rect, resp) = ui.allocate_exact_size(vec2(w, h), Sense::click());
    let bg = if resp.hovered() { s.surface_container_high } else { s.surface_container };
    let radii = Radii::all(shape::LARGE);
    paint::container(ui.painter(), rect, radii, bg, Stroke::NONE);
    if resp.hovered() {
        paint::state_layer(ui.painter(), rect, radii, s.on_surface, 0.06);
    }

    let icon_rect = Rect::from_center_size(pos2(rect.left() + 26.0, rect.center().y), vec2(22.0, 22.0));
    ui.put(icon_rect, Icon::Settings.widget(false, s.primary, 22.0));

    let inner = Rect::from_min_max(
        pos2(rect.left() + 50.0, rect.top() + 10.0),
        pos2(rect.right() - 16.0, rect.bottom() - 10.0),
    );
    let mut rui = ui.new_child(
        UiBuilder::new()
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min))
            .id_salt(("set-hit", id)),
    );
    rui.horizontal(|ui| {
        ui.add(egui::Label::new(TypeRole::TitleSmall.emphasized().rich(label, s.on_surface)).truncate());
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            pill(ui, tab_label, s.secondary_container, s.on_secondary_container);
            if let Some(d) = deep_badge {
                ui.add_space(4.0);
                pill(ui, d, s.surface_container_highest, s.on_surface_variant);
            }
        });
    });
    if !help.is_empty() {
        let mut job = TypeRole::BodySmall.style().job(help.to_owned(), s.on_surface_variant);
        job.wrap = egui::text::TextWrapping {
            max_width: inner.width(),
            max_rows: 2,
            break_anywhere: false,
            overflow_character: Some('…'),
        };
        let g = rui.painter().layout_job(job);
        rui.painter().galley(pos2(inner.left(), inner.top() + 26.0), g, s.on_surface_variant);
    }

    resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}

fn pill(ui: &mut Ui, text: &str, bg: egui::Color32, fg: egui::Color32) {
    let g = ui.painter().layout_job(TypeRole::LabelSmall.emphasized().job(text.to_owned(), fg));
    let size = vec2(g.size().x + 14.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    paint::container(ui.painter(), rect, Radii::all(10.0), bg, Stroke::NONE);
    ui.painter().galley(pos2(rect.center().x - g.size().x * 0.5, rect.center().y - g.size().y * 0.5), g, fg);
}

// ---- scoring -------------------------------------------------------------

fn is_stopword(tok: &str) -> bool {
    matches!(
        tok,
        // Common short articles/conjunctions and music genres/terms that frequently
        // appear as artist, band, album, or song names.
        "the" | "and" | "for" | "not" | "all" | "new" | "one" | "day" | "you" | "are" | "out" | "off" | "use" | "pro"
            | "mix" | "mixes" | "pop" | "rap" | "rock" | "dj" | "blur" | "wave" | "pulse" | "home" | "slowed"
            | "nightcore" | "ambient" | "ring" | "song" | "songs" | "track" | "tracks" | "music" | "album" | "albums"
            | "radio" | "sound" | "cover" | "covers" | "live" | "remix" | "play" | "pause" | "stop" | "skip" | "repeat"
            | "love" | "night" | "light" | "dark" | "glow" | "spin" | "vinyl" | "fade" | "rate" | "speed" | "bass"
            | "size" | "line" | "lines" | "word" | "words" | "name" | "shape" | "shapes" | "art" | "time"
            | "что" | "как" | "про" | "для" | "или" | "без" | "под" | "над" | "все" | "всё" | "нет" | "да" | "на"
            | "по" | "из" | "от" | "до" | "песня" | "песни" | "песен" | "трек" | "треки" | "треков" | "музыка"
            | "музыки" | "альбом" | "альбомы" | "волна" | "волны" | "микс" | "миксы" | "радио" | "кольцо"
            | "круг" | "винил" | "слова" | "строки" | "имя" | "дом" | "ночь" | "свет" | "день" | "звук" | "голос"
            | "поиск" | "фон" | "вид" | "цвет" | "цвета" | "ритм" | "бас" | "тебя"
    )
}

fn score_id(id: SettingId, tokens: &[String], strict: bool) -> Option<u32> {
    let label_ru = fold(id.label_in(Locale::Ru));
    let label_en = fold(id.label_in(Locale::En));
    let syns = fold(synonyms(id));

    let (tab_ru, tab_en, help_ru, help_en, choices_buf) = if !strict {
        let mut cb = String::new();
        for loc in [Locale::Ru, Locale::En] {
            for c in id.choices_in(loc) {
                cb.push(' ');
                cb.push_str(&fold(c.label));
                cb.push(' ');
                cb.push_str(&fold(c.help));
            }
        }
        (
            fold(i18n::settings::tabs_in(Locale::Ru).get(id.tab()).copied().unwrap_or("")),
            fold(i18n::settings::tabs_in(Locale::En).get(id.tab()).copied().unwrap_or("")),
            fold(id.help_in(Locale::Ru)),
            fold(id.help_in(Locale::En)),
            cb,
        )
    } else {
        (String::new(), String::new(), String::new(), String::new(), String::new())
    };

    let label_words = split_words_multi(&[&label_ru, &label_en]);
    let syn_words = split_words(&syns);
    let tab_words = split_words_multi(&[&tab_ru, &tab_en]);
    let choice_words = split_words(&choices_buf);
    let help_words = split_words_multi(&[&help_ru, &help_en]);

    let mut total = 0u32;
    for tok in tokens {
        let s = score_token(
            tok,
            &label_ru,
            &label_en,
            &label_words,
            &syn_words,
            &tab_words,
            &choice_words,
            &help_words,
            strict,
        )?;
        total += s;
    }
    if id.level() == Level::Simple {
        total += 3;
    }
    Some(total)
}

#[allow(clippy::too_many_arguments)]
fn score_token(
    tok: &str,
    label_ru: &str,
    label_en: &str,
    label_words: &[&str],
    syn_words: &[&str],
    tab_words: &[&str],
    choice_words: &[&str],
    help_words: &[&str],
    strict: bool,
) -> Option<u32> {
    let tok_len = tok.chars().count();
    let mut best = 0u32;
    if label_words.iter().any(|w| *w == tok) {
        best = best.max(120);
    } else if (!strict || tok_len >= 3) && label_words.iter().any(|w| w.starts_with(tok)) {
        best = best.max(95);
    } else if !strict && (label_ru.contains(tok) || label_en.contains(tok)) {
        best = best.max(75);
    }

    if syn_words.iter().any(|w| *w == tok) {
        best = best.max(90);
    } else if (!strict || tok_len >= 3) && syn_words.iter().any(|w| w.starts_with(tok)) {
        best = best.max(72);
    } else if !strict && tok_len >= 4 && syn_words.iter().any(|w| w.contains(tok)) {
        best = best.max(55);
    }

    if !strict {
        if tab_words.iter().any(|w| *w == tok || (tok_len >= 4 && w.starts_with(tok))) {
            best = best.max(52);
        }
        if choice_words.iter().any(|w| w.starts_with(tok)) {
            best = best.max(58);
        }
        if help_words.iter().any(|w| w.starts_with(tok)) {
            best = best.max(36);
        } else if tok_len >= 4 && help_words.iter().any(|w| w.contains(tok)) {
            best = best.max(24);
        }
    }

    // Typo tolerance via Damerau-Levenshtein on label and synonym words.
    // In global strict mode require whole-word match on longer tokens (>= 6 chars)
    // so short artist/song names never collide with settings.
    if best == 0 {
        let min_len = if strict { 6 } else { 4 };
        let max_dist = if tok_len >= 7 { 2 } else if tok_len >= min_len { 1 } else { 0 };
        if max_dist > 0 {
            let matched = if strict {
                label_words.iter().chain(syn_words).any(|w| whole_word_fuzzy(tok, w, max_dist))
            } else {
                label_words.iter().chain(syn_words).any(|w| fuzzy_match(tok, w, max_dist))
            };
            if matched {
                best = 32;
            } else if !strict && tab_words.iter().chain(choice_words).any(|w| fuzzy_match(tok, w, max_dist)) {
                best = 20;
            }
        }
    }

    (best > 0).then_some(best)
}

fn whole_word_fuzzy(query: &str, word: &str, max_dist: usize) -> bool {
    let q_chars: Vec<char> = query.chars().collect();
    let w_chars: Vec<char> = word.chars().collect();
    if w_chars.len().abs_diff(q_chars.len()) > max_dist {
        return false;
    }
    damerau_levenshtein(&q_chars, &w_chars) <= max_dist
}

fn fuzzy_match(query: &str, word: &str, max_dist: usize) -> bool {
    let q_chars: Vec<char> = query.chars().collect();
    let w_chars: Vec<char> = word.chars().collect();
    let cmp_len = w_chars.len().min(q_chars.len() + max_dist);
    if w_chars.len() + max_dist < q_chars.len() {
        return false;
    }
    damerau_levenshtein(&q_chars, &w_chars[..cmp_len]) <= max_dist
        || (w_chars.len() != cmp_len && damerau_levenshtein(&q_chars, &w_chars) <= max_dist)
}

fn damerau_levenshtein(a: &[char], b: &[char]) -> usize {
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let mut d = vec![vec![0usize; m + 1]; n + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    for j in 0..=m {
        d[0][j] = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[i - 2][j - 2] + 1);
            }
            d[i][j] = best;
        }
    }
    d[n][m]
}

fn fold(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}

fn tokenize(s: &str) -> Vec<String> {
    fold(s)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
        .collect()
}

fn split_words(s: &str) -> Vec<&str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect()
}

fn split_words_multi<'a>(parts: &[&'a str]) -> Vec<&'a str> {
    parts.iter().flat_map(|p| split_words(p)).collect()
}

/// Swaps Latin QWERTY ↔ Russian ЙЦУКЕН characters for wrong-keyboard-layout queries.
fn qwerty_swap(s: &str) -> Option<String> {
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    let en: Vec<char> = EN.chars().collect();
    let ru: Vec<char> = RU.chars().collect();
    let mut out = String::with_capacity(s.len());
    let mut changed = false;
    for ch in s.to_lowercase().chars() {
        if let Some(i) = en.iter().position(|&c| c == ch) {
            out.push(ru[i]);
            changed = true;
        } else if let Some(i) = ru.iter().position(|&c| c == ch) {
            out.push(en[i]);
            changed = true;
        } else {
            out.push(ch);
        }
    }
    changed.then_some(out)
}

/// Curated bilingual keywords & colloquial synonyms for every setting.
fn synonyms(id: SettingId) -> &'static str {
    use SettingId as S;
    match id {
        S::OutputDevice => "аудио колонки наушники вывод динамики audio device output speakers headphones dac",
        S::Gapless => "без пауз бесшовный переход стык gapless seamless transition",
        S::Crossfade => "кроссфейд плавный переход затухание crossfade overlap",
        S::Normalization => "нормализация громкость выравнивание lufs replaygain r128 loudness normalize gain",
        S::NormalizationMode => "нормализация альбом авто replaygain album loudness mode gain громкость",
        S::VolumeBoost => "буст усиление громкость 150 200 громче тихо boost volume gain amplifier preamp loud",
        S::Equalizer => "эквалайзер eq частоты пресеты низкие высокие equalizer treble bands",
        S::TrackSpeed => "скорость замедлить ускорить tempo pitch playbackrate",
        S::KeepTimbre => "тембр тональность питч pitch timbre preserve formant",
        S::Autoplay | S::AutoplayWorld => "автовоспроизведение бесконечное продолжение autoplay infinite endless queue",
        S::SearchPlay => "поиск трек радио очередь воспроизведение search play radio queue",
        S::AlbumOpens | S::AlbumVersions => "альбом песни версии ремиксы инструментал караоке album tracks versions remix instrumental",
        S::RadioNewShare | S::NewShareBy(_) | S::MixesWithNew | S::MixesDownloadedOnly | S::MixCardsWave | S::RadioExplore | S::RadioUnheard | S::RadioNoRepeat => {
            "рекомендации новизна открытия для тебя подборки миксы в ротации recs discovery novelty in rotation"
        }
        S::SoundNeural | S::SoundDevice => "нейросеть нейромодель анализ effnet discogs gpu cpu onnx neural analysis",
        S::DislikeButton | S::DislikeSkips | S::DislikeSkipEverywhere | S::DislikeInRecs | S::Marks => {
            "дизлайк не нравится бан скрыть пропуск dislike ban hide"
        }
        S::GraphUse | S::GraphServices | S::GraphOpenData | S::GraphPersonal | S::LibraryAsTaste | S::BackgroundCountsLess | S::ProfilesSplit | S::ProfileNames => {
            "рекомендации вкусы профиль граф похожие слушатели recs taste profile graph similar"
        }
        S::ListShuffle(_) | S::ShuffleRadio => "перемешать шафл случайно порядок shuffle random",
        S::LyricsStyle | S::LyricsUnit | S::LyricsSmooth | S::LightSpeed | S::WaveJump | S::JumpSpeed | S::LyricsLift | S::LyricsScale | S::LyricsLead | S::LyricsDim | S::LyricsCascade | S::LyricsGlow | S::LyricsSoftEdges | S::LyricsSoftStrength | S::LyricsSoftDepth | S::LyricsSoftFade | S::LyricsGap | S::LyricsGapWavesAuto | S::LyricsGapWaves | S::LyricsGapHeight | S::LyricsGapSize | S::LyricsCountdown | S::WaveFallback | S::LyricsReturn | S::LyricsFromStreams | S::LyricsGenius | S::SaveLyrics | S::LyricsCheck | S::LyricsKeepMisfits | S::LyricsWordsPlaying | S::LyricsWordsAll | S::LyricsLinesAuto | S::LyricsStreams | S::LyricsStreamKeep | S::LyricsRecognize | S::LyricsSeparate | S::LyricsDeep | S::LyricsGpu | S::LyricsModelsAuto | S::LyricsModels | S::LyricsUi => {
            "текст караоке субтитры синхронизация гребни волна проигрыш lrc ttml whisper genius youtube spotify captions lyrics karaoke subtitles sync crests adaptive"
        }
        S::KaraokeModel | S::KaraokeCache | S::KaraokeShowButton => {
            "караоке вокал инструментал акапелла разделение стемы роформер ким кэш кнопка микрофон выгрузить память karaoke instrumental minus vocal acapella stems separation roformer kim cache mic button unload memory"
        }
        S::Language => "язык русский английский перевод locale language russian english ui",
        S::Theme | S::Contrast | S::Scheme => "тема темная светлая палитра акцент theme color palette accent material",
        S::DesignStyle | S::GlassVariant | S::ReduceTransparency => {
            "стиль дизайн стекло прозрачность размытие liquid glass apple material style design transparency blur frosted"
        }
        S::CoverShape | S::ShapeRange | S::ShapePick | S::CoverSpin | S::CoverDir | S::CoverSpinSpeed | S::CoverPulse | S::CoverPulseStrength | S::CoverPauseMorph | S::Ring | S::RingStyle => {
            "обложка форма вращение пульсация"
        }
        S::Ambient | S::AmbientStrength | S::BgShapes | S::BgCount | S::BgSize | S::BgOpacity | S::BgSpeed | S::BgReact | S::BgColors | S::BgHue => {
            "подсветка свечение амбиент ambient фигуры градиент background"
        }
        S::ProgressWave => "прогресс полоса ползунок progress slider",
        S::ShowBitrate => "битрейт формат flac mp3 opus качество значок bitrate quality badge",
        S::NpVolume | S::NpVolumeHold => "громкость плеер ползунок экран volume slider",
        S::UiScale => "масштаб размер шрифт зум интерфейс scale zoom dpi font",
        S::RailCompact | S::NavRoot | S::PaneLyrics | S::PaneInfo | S::TrackMenu | S::PlayerButton(_) | S::HomeSections | S::MixesProfiles | S::MixesEverything | S::MixesMoods | S::MixesOnRepeat | S::BackgroundCards | S::HiddenMixes | S::AlbumDate | S::LikedAlbumsPlace => {
            "интерфейс панель меню кнопки главная разделы layout sidebar pane menu buttons"
        }
        S::ReducedMotion | S::NpMotion | S::Tooltips | S::FpsLimit => {
            "анимация плавность фпс кадры подсказки производительность motion animation fps performance tooltips"
        }
        S::SmoothScroll | S::ScrollSmoothness | S::ScrollSpeed | S::ScrollFlick => {
            "прокрутка скролл колесо листалка плавность инерция скольжение scroll smooth wheel inertia glide speed flick"
        }
        S::SpotifyEnabled | S::Spotify | S::SpotifyPersonal | S::SpotifyPlayback | S::SpotifySoloist | S::ImportSpotify => {
            "спотифай spotify аккаунт вход импорт стриминг soloist"
        }
        S::YouTubeEnabled | S::YouTube | S::YouTubeCookies | S::ImportYouTube | S::YoutubeFallback => {
            "ютуб youtube yt куки cookies вход аккаунт импорт"
        }
        S::SoundCloudEnabled | S::SoundCloud | S::SoundCloudToken | S::ImportSoundCloud => {
            "саундклауд soundcloud sc токен аккаунт импорт"
        }
        S::DeezerEnabled => "дизер deezer стриминг",
        S::LastfmKey | S::LastfmSecret | S::LastfmAuth | S::ScrobbleLastfm => {
            "ластфм lastfm last.fm ключ секрет аккаунт скробблинг scrobble scrobbler"
        }
        S::ListenbrainzToken | S::ScrobbleListenbrainz => {
            "листенбрейнз listenbrainz токен скробблинг scrobble scrobbler"
        }
        S::DiscordRpc => "дискорд discord rpc rich presence статус активность",
        S::ProtocolNikgob | S::ProtocolSpotify => {
            "ссылка протокол nikgob spotify uri handler association"
        }
        S::PushLikes | S::AlbumLike | S::SingleLike | S::PlaylistSync | S::ImportFiles | S::ImportSavedSongs | S::StreamCache | S::StreamAnalysis => {
            "сервисы синхронизация лайки кэш импорт стримы sync likes cache import stream"
        }
        S::DownloadSource(_) | S::LikeDownload | S::AutoDownloads | S::UpgradeEvery | S::UpgradeBar | S::UpgradeAuto | S::OpusBitrate | S::FakeFlac | S::FakeRestore | S::Prowlarr | S::Soulseek | S::SoulseekShare | S::SoulseekUpload | S::SeedLimit | S::SeedDays | S::SeedRatio | S::DownloadLimit | S::UploadLimit | S::DownloadToasts => {
            "загрузки скачать торрент раздача сидирование prowlarr soulseek qobuz tidal flac mp3 opus битрейт download torrent seed bitrate"
        }
        S::MeshEnabled | S::MeshDevices | S::MeshNearby | S::MeshKeepMasters => {
            "меш сеть устройства телефон android pi синхронизация передача mesh devices sync lan"
        }
        S::LowBandwidth | S::NetBgRecs | S::NetBgEnrichment | S::NetBgUpgrades | S::NetBgPreviews => {
            "трафик экономия интернет сеть фон медленный data saver bandwidth network background traffic"
        }
        S::AppUpdates => {
            "обновление релиз версия github проверить update release version check"
        }
        S::Storage => {
            "хранилище память место диск размер очистить очистка кэш кеш стримы караоке обложки временные файлы база логи \
             storage space disk usage clear cleanup cache streams karaoke covers temporary temp files database logs"
        }
        S::DiagnosticLogs => {
            "логи диагностика отчёт ошибка краш ссылка загрузить файл log logs diagnostics crash bug report upload share key"
        }
        S::CloudBackupEnabled | S::CloudBackupProvider | S::CloudBackupAccount | S::CloudBackupLimit => {
            "облако бэкап резервная копия flac google диск drive rclone cloud backup masters"
        }
        S::ApiEnabled | S::ApiAccess | S::ApiPort | S::ApiTokens => {
            "апи порт токен сервер mcp rest api port token local"
        }
        S::Preset(nikgob_view::presets::Area::Sources) => {
            "пресет профиль шаблон набор загрузки источники откуда качать стриминг preset profile template download sources streaming"
        }
        S::Preset(nikgob_view::presets::Area::Seeding) => {
            "пресет профиль шаблон набор раздача сидирование не раздавать торрент preset profile template seeding seed torrent"
        }
        S::Preset(_) => "пресет профиль шаблон набор preset profile template",
        S::UserName | S::Autostart | S::AutostartHidden | S::TrayKeepWindow | S::CoverClickPause | S::DblClickShape | S::TapWait | S::ToastTime | S::LibraryDir | S::MastersDir | S::Inbox | S::Trash | S::ExportData | S::MusicBrainz | S::AcoustId | S::DemoProfile | S::FirstRun => {
            "система автозапуск трей папка библиотека корзина экспорт профиль мастер первый запуск system autostart tray folder library trash export wizard onboarding"
        }
        _ => "",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_settings_by_ru_en_partial_synonym_layout_and_typo() {
        let eq = search_unified("эква", false, false);
        assert!(eq.iter().any(|h| h.id == SettingId::Equalizer), "partial RU eq: {eq:?}");

        let boost = search_unified("volume boost", false, false);
        assert!(boost.iter().any(|h| h.id == SettingId::VolumeBoost), "EN boost: {boost:?}");

        let norm = search_unified("нормализ альбом", false, false);
        assert!(norm.iter().any(|h| h.id == SettingId::NormalizationMode), "RU norm mode: {norm:?}");

        let layout = search_unified("uhjvr", false, false);
        assert!(
            layout.iter().any(|h| h.id == SettingId::VolumeBoost || h.id == SettingId::Normalization),
            "layout swap: {layout:?}"
        );

        let typo = search_unified("karaoki", false, false);
        assert!(!typo.is_empty(), "typo should still match lyrics settings");

        let discord = search_unified("lbcrjhl", false, false);
        assert!(discord.iter().any(|h| h.id == SettingId::DiscordRpc), "layout swap discord: {discord:?}");

        let for_you = search_unified("для тебя", false, false);
        assert!(for_you.iter().any(|h| h.id == SettingId::MixCardsWave), "RU for you cards: {for_you:?}");
        assert!(for_you.iter().any(|h| h.id == SettingId::MixesWithNew), "RU for you with new: {for_you:?}");

        let legacy_syn = search_unified("ротации", false, false);
        assert!(legacy_syn.iter().any(|h| h.id == SettingId::MixCardsWave), "legacy synonym: {legacy_syn:?}");
    }

    #[test]
    fn music_queries_do_not_produce_false_setting_hits() {
        for q in [
            "Кино", "Группа крови", "Radiohead", "The Beatles", "the", "Daft Punk", "Земфира", "a",
            "blur", "wave", "pulse", "home", "slowed", "nightcore", "ambient", "ring", "song", "track",
            "песня", "трек", "музыка", "тебя",
        ] {
            let hits = search_unified(q, false, false);
            assert!(hits.is_empty(), "query {q:?} should not match settings, got: {hits:?}");
        }
        // Inside Settings itself, ambient / ring / home still find their rows.
        assert!(search_unified("ambient", false, true).iter().any(|h| h.id == SettingId::Ambient));
    }

    #[test]
    fn conditional_and_platform_settings_are_filtered() {
        let mut st = ViewState::default();
        st.prefs.scrobble_lastfm = false;
        st.prefs.scrobble_listenbrainz = false;
        st.prefs.lastfm_session_configured = false;
        st.prefs.lastfm_auth_pending = false;
        st.prefs.cover_shape = CoverShape::Original;
        let off = search_unified_for("lastfm", false, true, Some(&st));
        assert!(!off.iter().any(|h| h.id == SettingId::LastfmAuth));
        assert!(!off.iter().any(|h| h.id == SettingId::LastfmKey));
        assert!(!off.iter().any(|h| h.id == SettingId::LastfmSecret));
        assert!(!is_visible(SettingId::ListenbrainzToken, false, Some(&st)));
        assert!(!is_visible(SettingId::MeshNearby, false, Some(&st)));
        assert!(!is_visible(SettingId::ShapeRange, false, Some(&st)));
        assert!(!is_visible(SettingId::ShapePick, false, Some(&st)));
        assert!(!is_visible(SettingId::NoSeed, true, Some(&st)));
        assert!(is_visible(SettingId::FirstRun, false, Some(&st)));

        st.prefs.scrobble_lastfm = true;
        st.prefs.scrobble_listenbrainz = true;
        st.prefs.cover_shape = CoverShape::Random;
        st.mesh.nearby.push(nikgob_view::MeshNearbyView {
            id: "tv".into(),
            name: "TV".into(),
            kind: nikgob_view::MeshKind::Tv,
            addr: None,
        });
        let on = search_unified_for("lastfm", false, true, Some(&st));
        assert!(on.iter().any(|h| h.id == SettingId::LastfmAuth));
        assert!(on.iter().any(|h| h.id == SettingId::LastfmKey));
        assert!(on.iter().any(|h| h.id == SettingId::LastfmSecret));
        assert!(is_visible(SettingId::ListenbrainzToken, false, Some(&st)));
        // Nearby devices moved to `Route::Devices`, so `MeshNearby` is never a Settings search hit.
        assert!(!is_visible(SettingId::MeshNearby, false, Some(&st)));
        assert!(is_visible(SettingId::ShapeRange, false, Some(&st)));
        assert!(!is_visible(SettingId::ShapePick, false, Some(&st)));

        st.prefs.cover_shape = CoverShape::shapes()[0];
        assert!(!is_visible(SettingId::ShapeRange, false, Some(&st)));
        assert!(is_visible(SettingId::ShapePick, false, Some(&st)));

        let updates = search_unified_for("обновления", false, true, Some(&st));
        assert!(updates.iter().any(|h| h.id == SettingId::AppUpdates && h.id.tab() == super::super::settings_help::TAB_SYSTEM));
        let logs = search_unified_for("логи", false, true, Some(&st));
        assert!(logs.iter().any(|h| h.id == SettingId::DiagnosticLogs && h.id.tab() == super::super::settings_help::TAB_SYSTEM));
        let api = search_unified_for("порт", false, true, Some(&st));
        assert!(api.iter().any(|h| h.id == SettingId::ApiPort && h.id.tab() == super::super::settings_help::TAB_SYSTEM));

        #[cfg(not(windows))]
        {
            assert!(!is_visible(SettingId::ProtocolNikgob, true, Some(&st)));
            assert!(!is_visible(SettingId::ProtocolSpotify, true, Some(&st)));
            assert!(!is_visible(SettingId::LyricsGpu, true, Some(&st)));
        }
    }

    #[test]
    fn storage_search_opens_storage_in_both_languages() {
        for query in ["хранилище", "очистить кеш", "место", "storage", "cache cleanup", "temporary files"] {
            let hits = search_unified(query, false, false);
            assert!(
                hits.iter().any(|h| h.id == SettingId::Storage && h.id.tab() == super::super::settings_help::TAB_STORAGE),
                "{query:?}: {hits:?}"
            );
        }
        for id in [SettingId::StreamCache, SettingId::KaraokeCache] {
            for loc in [Locale::Ru, Locale::En] {
                let hits = search_unified(id.label_in(loc), false, false);
                assert!(hits.iter().any(|h| h.id == id && h.id.tab() == super::super::settings_help::TAB_STORAGE));
            }
        }
    }

    #[test]
    fn karaoke_settings_search_respects_availability() {
        let mut st = ViewState::default();
        st.karaoke.available = false;
        let hidden = search_unified_for("караоке", false, true, Some(&st));
        assert!(!hidden.iter().any(|h| matches!(
            h.id,
            SettingId::KaraokeModel | SettingId::KaraokeCache | SettingId::KaraokeShowButton
        )));

        let before = visibility_key(&st);
        st.karaoke.cache_bytes = 1024;
        assert_ne!(before, visibility_key(&st));
        assert!(is_visible(SettingId::KaraokeCache, false, Some(&st)));
        assert!(!is_visible(SettingId::KaraokeModel, false, Some(&st)));
        st.karaoke.cache_bytes = 0;
        st.karaoke.available = true;
        let ru = search_unified_for("караоке", false, true, Some(&st));
        assert!(ru.iter().any(|h| h.id == SettingId::KaraokeModel));
        assert!(ru.iter().any(|h| h.id == SettingId::KaraokeCache));
        assert!(ru.iter().any(|h| h.id == SettingId::KaraokeShowButton));

        let en = search_unified_for("roformer", false, false, Some(&st));
        assert!(en.iter().any(|h| h.id == SettingId::KaraokeModel));

        for id in [
            SettingId::KaraokeModel,
            SettingId::KaraokeCache,
            SettingId::KaraokeShowButton,
        ] {
            assert!(
                !synonyms(id).contains("минусов"),
                "legacy word in synonyms for {id:?}"
            );
        }
    }
}
