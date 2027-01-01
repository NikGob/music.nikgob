//! What to search for: the main artist without credit noise, the forms a
//! title goes by (original script and romaji, without «feat.» and upload
//! suffixes), an album without its "Original Soundtrack" words, and the
//! queries made of them, most specific first.
//!
//! Found in the wishes the indexer had nothing for:
//! queries carried every credited artist («Con Fetti Pesto, David Münnich,
//! Alexx Grimm …») or the UI's «и ещё 1 исполнитель», a title in two
//! scripts at once («火星人 - Martian»), upload junk («//speed up//»), and
//! a soundtrack under its composer while trackers name the game.

use nikgob_core::source::{Want, WantScope};
use nikgob_metadata::text::{album_key, artist_key, search_artist, search_title, title_key};

/// The main artist as a search word: the first credited name, no "feat."
/// tail, no «и ещё N исполнитель», no "A, B & C" list.
pub fn main_artist(raw: &str) -> String {
    let mut s = search_artist(raw);
    for marker in [", и ещё", " и ещё ", ", and ", " and 1 more", " и другие"] {
        if let Some(at) = s.find(marker) {
            s.truncate(at);
        }
    }
    // A list of names: the first one ("Rosa Walton, Hallie Coggins").
    if let Some((first, _)) = s.split_once(", ") {
        s = first.to_owned();
    }
    // A compilation's "Various Artists" names nobody.
    let key = nikgob_core::names::name_key(&s);
    if ["variousartists", "various", "va", "разныеисполнители", "сборник", "verschiedeneinterpreten"].contains(&key.as_str()) {
        return String::new();
    }
    s.trim().to_owned()
}

/// Words that mark a YouTube broadcaster / official channel uploader rather
/// than the performing artist.
const UPLOADER_CHANNEL_WORDS: &[&str] = &[
    "youtube",
    "チャンネル",
    "official channel",
    "music channel",
    "anime channel",
    "animation channel",
    "公式チャンネル",
    "公式youtube",
];

/// Whether `raw` looks like a YouTube broadcaster / channel name rather than
/// a performing artist (e.g. `"tv asahi animation YouTubeチャンネル"`).
pub fn is_uploader_channel(raw: &str) -> bool {
    let lower = raw.to_lowercase();
    UPLOADER_CHANNEL_WORDS.iter().any(|w| lower.contains(w))
}

/// Promo/broadcast framing words common in YouTube anime/TV/MV uploads.
const PROMO_WORDS: &[&str] = &[
    "tvアニメ",
    "アニメ",
    "オープニング",
    "エンディング",
    "ノンクレジット",
    "ノンクレ",
    "映像",
    "主題歌",
    "挿入歌",
    "ティザー",
    "トレーラー",
    "公式",
    "opening",
    "ending",
    "creditless",
    "non-credit",
    "teaser",
    "trailer",
    "official",
    "music video",
    "lyric video",
    "pv",
    "mv",
];

fn has_promo_word(s: &str) -> bool {
    let lower = s.to_lowercase();
    PROMO_WORDS.iter().any(|w| {
        if w.is_ascii() {
            contains_word(&lower, w)
        } else {
            lower.contains(w)
        }
    })
}

/// Clips leading noise brackets like `【MV】` or `[Official]` from a credit prefix.
fn strip_leading_brackets(mut s: &str) -> &str {
    loop {
        let trimmed = s.trim_start();
        let close = match trimmed.chars().next() {
            Some('【') => Some('】'),
            Some('[') => Some(']'),
            Some('［') => Some('］'),
            _ => None,
        };
        let Some(c) = close else { return trimmed };
        let Some(end) = trimmed.find(c) else { return trimmed };
        s = &trimmed[end + c.len_utf8()..];
    }
}

/// Pure clip-noise labels that cannot be a song title inside `「...」`.
fn is_clip_label(s: &str) -> bool {
    let lower = s.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "mv" | "pv" | "op" | "ed" | "full" | "short" | "teaser" | "trailer" | "official" | "official video" | "music video" | "lyric video" | "lyrics"
    )
}

/// Extracts `(artist, title)` from a Japanese/YouTube promo title carrying
/// an embedded credit such as
/// `"TVアニメ『小市民シリーズ』第2期オープニング映像｜ヨルシカ「火星人」"`
/// or `"ヨルシカ「火星人」Official Music Video"`.
pub fn embedded_credit(raw: &str) -> Option<(String, String)> {
    let segments: Vec<&str> = raw
        .split(['｜', '|'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let multi = segments.len() >= 2;
    let has_other_promo = multi && segments.iter().any(|s| has_promo_word(s) || s.contains('『'));

    for seg in &segments {
        if let Some(open) = seg.find('「')
            && let Some(rel_close) = seg[open + '「'.len_utf8()..].find('」')
        {
            let song = seg[open + '「'.len_utf8()..open + '「'.len_utf8() + rel_close].trim();
            let prefix = strip_leading_brackets(&seg[..open])
                .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '/' | '／' | ':' | '：' | '・'))
                .trim();
            let suffix = seg[open + '「'.len_utf8() + rel_close + '」'.len_utf8()..].trim();
            if !song.chars().any(char::is_alphanumeric)
                || !prefix.chars().any(char::is_alphanumeric)
                || is_clip_label(song)
                || prefix.contains(['『', '』', '「', '」'])
                || has_promo_word(prefix)
                || prefix.chars().count() > 48
            {
                continue;
            }
            // Avoid mistaking a dual-script title like "Martian 「火星人」"
            // for an artist+title credit unless a promo segment or clip tail confirms it.
            let same_script = native(prefix) == native(song);
            let promo_tail = !suffix.is_empty() && has_promo_word(suffix);
            if has_other_promo || promo_tail || (same_script && (suffix.is_empty() || is_clip_label(suffix))) {
                return Some((prefix.to_owned(), song.to_owned()));
            }
        }
    }

    if has_other_promo {
        for seg in &segments {
            if has_promo_word(seg) || seg.contains('『') {
                continue;
            }
            for sep in [" - ", " – ", " — ", " / ", "／"] {
                if let Some((a, t)) = seg.split_once(sep) {
                    let a = strip_leading_brackets(a).trim();
                    let t = strip_junk(t.trim());
                    if a.chars().any(char::is_alphanumeric)
                        && t.chars().any(char::is_alphanumeric)
                        && a.chars().count() <= 48
                    {
                        return Some((a.to_owned(), t));
                    }
                }
            }
        }
    }
    None
}

/// Upload junk a title gets on YouTube and SoundCloud that no release has.
const JUNK: &[&str] = &[
    "speed up", "sped up", "speedup", "slowed", "reverb", "nightcore", "8d audio", "bass boosted", "official audio",
    "official video", "official music video", "music video", "lyric video", "lyrics", "audio",
];

/// Lowercases `s` while recording, for every byte of the lowercased output,
/// the `(orig_start, orig_end)` UTF-8 byte span of the source char in `s`.
fn lowercase_with_spans(s: &str) -> (String, Vec<(usize, usize)>) {
    let mut lower = String::with_capacity(s.len());
    let mut spans = Vec::with_capacity(s.len());
    for (orig_start, ch) in s.char_indices() {
        let orig_end = orig_start + ch.len_utf8();
        for lch in ch.to_lowercase() {
            let len = lch.len_utf8();
            lower.push(lch);
            for _ in 0..len {
                spans.push((orig_start, orig_end));
            }
        }
    }
    (lower, spans)
}

/// Finds the first case-insensitive occurrence of lowercase `needle` in `hay`,
/// returning `(start, end)` UTF-8 byte offsets in `hay` on exact char boundaries.
fn find_nocase(hay: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let (lower, spans) = lowercase_with_spans(hay);
    for (at, _) in lower.match_indices(needle) {
        let end = at + needle.len();
        let starts_at_char = at == 0 || spans[at - 1] != spans[at];
        let ends_at_char = end == spans.len() || spans[end - 1] != spans[end];
        if starts_at_char && ends_at_char {
            return Some((spans[at].0, spans[end - 1].1));
        }
    }
    None
}

/// Finds the last case-insensitive occurrence of lowercase `needle` in `hay`,
/// returning `(start, end)` UTF-8 byte offsets in `hay` on exact char boundaries.
fn rfind_nocase(hay: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let (lower, spans) = lowercase_with_spans(hay);
    for (at, _) in lower.rmatch_indices(needle) {
        let end = at + needle.len();
        let starts_at_char = at == 0 || spans[at - 1] != spans[at];
        let ends_at_char = end == spans.len() || spans[end - 1] != spans[end];
        if starts_at_char && ends_at_char {
            return Some((spans[at].0, spans[end - 1].1));
        }
    }
    None
}

/// Finds the first whole-word case-insensitive occurrence of lowercase `needle`
/// in `hay`, returning `(start, end)` UTF-8 byte offsets in `hay`.
fn find_word_nocase(hay: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    let (lower, spans) = lowercase_with_spans(hay);
    for (at, _) in lower.match_indices(needle) {
        let end = at + needle.len();
        let before = lower[..at].chars().next_back();
        let after = lower[end..].chars().next();
        if before.is_some_and(char::is_alphanumeric) || after.is_some_and(char::is_alphanumeric) {
            continue;
        }
        let starts_at_char = at == 0 || spans[at - 1] != spans[at];
        let ends_at_char = end == spans.len() || spans[end - 1] != spans[end];
        if starts_at_char && ends_at_char {
            return Some((spans[at].0, spans[end - 1].1));
        }
    }
    None
}

fn strip_junk(s: &str) -> String {
    // "//speed up//", "| speed up", "(sped up)": the marks go, then the words.
    let mut out = s.replace("//", " ").replace(['|', '｜'], " ");
    for j in JUNK {
        if let Some((at, end)) = rfind_nocase(&out, j) {
            // Only at the end: "Audio" inside a real title stays.
            if out[end..].trim().is_empty() && at > 0 {
                out.truncate(at);
            }
        }
    }
    out.trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '/' | '|' | '｜')).to_owned()
}

/// Has letters of a script other than Latin (kana, kanji, Cyrillic, Hangul).
fn native(s: &str) -> bool {
    s.chars().any(|c| c.is_alphabetic() && (c as u32) >= 0x250)
}

/// Has Latin letters.
fn latin(s: &str) -> bool {
    s.chars().any(|c| c.is_ascii_alphabetic())
}

/// The forms a title goes by, the fullest first: "火星人 - Martian" →
/// ["火星人 Martian", "火星人", "Martian"]; "Kan Saete Kuyashiiwa
/// (勘冴えて悔しいわ)" → its two scripts; kana also in romaji. No "feat."
/// tails, brackets of release noise, or upload junk.
pub fn title_forms(raw: &str) -> Vec<String> {
    fn push(out: &mut Vec<String>, s: String) {
        let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
        if s.chars().any(char::is_alphanumeric) && !out.iter().any(|o| o.eq_ignore_ascii_case(&s)) {
            out.push(s);
        }
    }
    let mut out: Vec<String> = Vec::new();
    // Promo/broadcast upload titles like "TVアニメ『…』OP映像｜ヨルシカ「火星人」":
    // lead with the quoted song title itself so indexers and Soulseek see it first.
    if let Some((_, embedded_title)) = embedded_credit(raw) {
        let clean_embedded = search_title(&strip_junk(&embedded_title));
        push(&mut out, clean_embedded.replace(" - ", " ").replace(" / ", " "));
        let romaji: Vec<String> = out.iter().filter_map(|f| nikgob_core::names::kana_romaji(f)).collect();
        for r in romaji {
            push(&mut out, r);
        }
        if !out.is_empty() {
            return out;
        }
    }
    let cleaned = strip_junk(raw);
    let base = search_title(&cleaned);
    push(&mut out, base.replace(" - ", " ").replace(" / ", " "));
    // A title in two scripts: "原題 - English", "原題 / Romaji", "Romaji (原題)".
    let mut parts: Vec<String> = Vec::new();
    for sep in [" - ", " – ", " — ", " / ", "／", " | ", "｜"] {
        if let Some((a, b)) = base.split_once(sep) {
            parts.push(a.trim().to_owned());
            parts.push(b.trim().to_owned());
        }
    }
    if parts.is_empty() {
        // A bracket in another script than the rest (search_title kept it,
        // or dropped it as noise: look at the raw title).
        if let (Some(open), Some(close)) = (cleaned.find(['(', '（', '[', '「']), cleaned.rfind([')', '）', ']', '」']))
            && open < close
        {
            let is_corner_quote = cleaned[open..].starts_with('「');
            let inner = cleaned[open..close].trim_start_matches(['(', '（', '[', '「']).trim().to_owned();
            let outer = format!("{}{}", &cleaned[..open], cleaned[close..].trim_start_matches([')', '）', ']', '」']));
            if native(&inner) != native(&outer) && !inner.is_empty() {
                parts.push(outer.trim().to_owned());
                parts.push(inner);
            } else if is_corner_quote && inner.chars().any(char::is_alphanumeric) {
                // Japanese corner quotes `「...」` name the quoted title itself;
                // never discard the title and keep only its prefix.
                push(&mut out, search_title(&inner));
            } else if !is_corner_quote && outer.trim().chars().any(char::is_alphanumeric) {
                // "Das Nennt Ihr Himmel (Supraland … Credits Song)": the
                // song's own name too (a version in brackets is told
                // apart by the matching's version words).
                push(&mut out, search_title(outer.trim()));
            }
        }
    }
    let mixed = parts.len() >= 2 && parts.iter().any(|p| native(p)) && parts.iter().any(|p| latin(p) && !native(p));
    if mixed {
        for p in parts {
            push(&mut out, search_title(&p));
        }
    }
    let romaji: Vec<String> = out.iter().filter_map(|f| nikgob_core::names::kana_romaji(f)).collect();
    for r in romaji {
        push(&mut out, r);
    }
    if out.is_empty() {
        push(&mut out, raw.trim().to_owned());
    }
    out
}

/// Soundtrack words of an album title.
const OST_WORDS: &[&str] = &[
    "original soundtrack",
    "original game soundtrack",
    "original motion picture soundtrack",
    "original score",
    "official soundtrack",
    "soundtrack",
    "ost",
    "o.s.t.",
    "サウンドトラック",
    "саундтрек",
];

/// An album whose title says it is a soundtrack (of a game, an anime, a
/// film), or a song made for one ("Supraland Credits Song").
pub fn is_soundtrack(album: &str) -> bool {
    let l = album.to_lowercase();
    OST_WORDS.iter().any(|w| contains_word(&l, w)) || l.contains("credits song") || l.contains("theme song")
}

/// `w` in `hay` not glued to letters on either side.
fn contains_word(hay: &str, w: &str) -> bool {
    hay.match_indices(w).any(|(i, _)| {
        let before = hay[..i].chars().next_back();
        let after = hay[i + w.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// The album's own name for a search: no "(Original Soundtrack)", "OST",
/// "Deluxe Edition" or "Vol." noise: "Secrets of the Silent Witch Original
/// Soundtrack" → "Secrets of the Silent Witch", "Cyberpunk 2077: Radio,
/// Vol. 2 (Original Soundtrack)" → "Cyberpunk 2077 Radio Vol. 2".
pub fn album_core(raw: &str) -> String {
    let mut s = search_title(raw);
    for w in OST_WORDS {
        if let Some((at, end)) = find_word_nocase(&s, w) {
            s = format!("{}{}", &s[..at], &s[end..]);
            break;
        }
    }
    let s = s.replace([':', ',', '(', ')', '[', ']'], " ");
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let s = s.trim_matches(|c: char| matches!(c, '-' | '–' | '—' | ' ')).to_owned();
    if s.is_empty() { search_title(raw) } else { s }
}

/// The song a soundtrack track title names besides itself ("Das Nennt
/// Ihr Himmel (Supraland Six Inches Under Credits Song)" → "Supraland Six
/// Inches Under").
pub fn franchise_of(raw: &str) -> Option<String> {
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    let inner = raw.get(open + 1..close)?;
    for w in ["credits song", "theme song", "main theme", "ending theme", "opening theme", "soundtrack"] {
        if let Some((at, _)) = find_nocase(inner, w) {
            let name = inner[..at].trim().trim_start_matches("from ").trim_start_matches("from the ").trim();
            if name.chars().filter(|c| c.is_alphanumeric()).count() >= 3 {
                return Some(name.to_owned());
            }
        }
    }
    None
}

/// Effective search artist(s) for `w`: when the stored artist is a YouTube
/// channel/broadcaster and the title carries an embedded `Artist「Title」`
/// credit, prefer the embedded artist (plus its kana romaji) over the channel
/// name.
fn effective_artists(w: &Want) -> Vec<String> {
    let raw_artist = w.artist();
    let embedded = w.title.as_deref().and_then(embedded_credit).map(|(a, _)| main_artist(&a)).filter(|a| !a.is_empty());
    let mut out = Vec::new();
    let mut push = |s: String| {
        let s = s.trim().to_owned();
        if !s.is_empty() && !out.iter().any(|o: &String| o.eq_ignore_ascii_case(&s)) {
            out.push(s);
        }
    };
    if let Some(emb) = embedded {
        if is_uploader_channel(raw_artist) || main_artist(raw_artist).is_empty() {
            let romaji = nikgob_core::names::kana_romaji(&emb);
            push(emb);
            if let Some(r) = romaji {
                push(r);
            }
            return out;
        }
        push(main_artist(raw_artist));
        let romaji = nikgob_core::names::kana_romaji(&emb);
        push(emb);
        if let Some(r) = romaji {
            push(r);
        }
        return out;
    }
    push(main_artist(raw_artist));
    out
}

/// Queries for a torrent indexer, most specific first, at most `max`:
/// "artist album", "artist title" for each form of the title, the
/// soundtrack's own name, then the artist alone (a discography or a
/// collection the single is in).
pub fn torrent_queries(w: &Want, max: usize) -> Vec<String> {
    let artists = effective_artists(w);
    let artist = artists.first().cloned().unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut push = |q: String| {
        let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
        if !q.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&q)) {
            out.push(q);
        }
    };
    // The game or the show a song was made for, named by its title or
    // its album ("… (Supraland Six Inches Under Credits Song)").
    let franchise = w.title.as_deref().and_then(franchise_of).or_else(|| w.album.as_deref().and_then(franchise_of));
    let ost = w.album.as_deref().is_some_and(is_soundtrack) || franchise.is_some();
    let with_artist = |s: &str| if artist.is_empty() { s.to_owned() } else { format!("{artist} {s}") };
    if let Some(album) = w.album.as_deref().filter(|_| !w.is_single()) {
        push(with_artist(&album_core(album)));
        if ost {
            push(franchise.clone().unwrap_or_else(|| album_core(album)));
        }
    } else if let Some(f) = &franchise {
        push(f.clone());
    }
    if w.scope == WantScope::Track
        && let Some(t) = &w.title
    {
        for f in title_forms(t).into_iter().take(3) {
            push(with_artist(&f));
        }
        if let Some(alt) = artists.get(1)
            && let Some(first) = title_forms(t).into_iter().next()
        {
            push(format!("{alt} {first}"));
        }
    } else if w.scope == WantScope::Album && w.album.is_none() && w.title.is_some() {
        push(with_artist(&album_core(w.title.as_deref().unwrap_or_default())));
    }
    // The artist alone finds the discographies; a name of one or two
    // letters would find everything.
    if artist.chars().filter(|c| c.is_alphanumeric()).count() >= 3 {
        push(artist.clone());
    }
    out.truncate(max);
    out
}

/// Queries for a catalogue service (tracks searched by name): "artist
/// title" for the forms of the title, or "artist album".
pub fn catalogue_queries(w: &Want) -> Vec<String> {
    let artists = effective_artists(w);
    let artist = artists.first().map(String::as_str).unwrap_or_default();
    let mut out: Vec<String> = Vec::new();
    let mut push = |q: String| {
        let q = q.split_whitespace().collect::<Vec<_>>().join(" ");
        if !q.is_empty() && !out.iter().any(|o| o.eq_ignore_ascii_case(&q)) {
            out.push(q);
        }
    };
    match (w.scope, &w.title, &w.album) {
        (WantScope::Track, Some(t), _) => {
            let forms = title_forms(t);
            for f in forms.iter().take(2) {
                push(format!("{artist} {f}"));
            }
            if let Some(alt) = artists.get(1)
                && let Some(first) = forms.first()
            {
                push(format!("{alt} {first}"));
            }
        }
        (_, _, Some(a)) => push(format!("{artist} {}", album_core(a))),
        (_, Some(t), None) => push(format!("{artist} {}", album_core(t))),
        _ => {}
    }
    out
}

/// Folded keys of the title's forms, for matching.
pub fn title_keys(raw: &str) -> Vec<String> {
    let mut out: Vec<String> = title_forms(raw).iter().map(|f| title_key(f).base).filter(|k| !k.is_empty()).collect();
    let full = title_key(raw).base;
    if !full.is_empty() && !out.contains(&full) {
        out.insert(0, full);
    }
    out
}

/// Folded keys of every name of the main artist.
pub fn artist_keys(w: &Want) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in artist_names(w) {
        let k = artist_key(&n);
        if !k.is_empty() && !out.contains(&k) {
            out.push(k);
        }
    }
    out
}

/// Every name of the main artist as written (the main artist without
/// credit noise, then embedded credit aliases, then the aliases), for the
/// keys of [`artist_keys`].
pub fn artist_names(w: &Want) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in effective_artists(w).into_iter().chain(w.aliases.iter().cloned()) {
        if !artist_key(&n).is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

/// The album's folded core.
pub fn album_keys(raw: &str) -> Vec<String> {
    let mut out = vec![album_key(raw)];
    let core = album_key(&album_core(raw));
    if !core.is_empty() && !out.contains(&core) {
        out.push(core);
    }
    out.retain(|k| !k.is_empty());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn want(artist: &str, title: Option<&str>, album: Option<&str>) -> Want {
        Want {
            artists: vec![artist.into()],
            title: title.map(Into::into),
            album: album.map(Into::into),
            ..Want::default()
        }
    }

    #[test]
    fn the_main_artist_is_the_first_name_without_noise() {
        assert_eq!(main_artist("MellSher, и ещё 1 исполнитель"), "MellSher");
        assert_eq!(main_artist("Con Fetti Pesto, David Münnich, Alexx Grimm"), "Con Fetti Pesto");
        assert_eq!(main_artist("MORGENSHTERN feat. Palc"), "MORGENSHTERN");
        assert_eq!(main_artist("Simon & Garfunkel"), "Simon & Garfunkel");
        assert_eq!(main_artist("Разные исполнители"), "");
    }

    #[test]
    fn a_title_in_two_scripts_is_searched_in_each() {
        assert_eq!(title_forms("火星人 - Martian"), ["火星人 Martian", "火星人", "Martian"]);
        assert_eq!(
            title_forms("沈黙の魔女 - Chinmoku no Majo"),
            ["沈黙の魔女 Chinmoku no Majo", "沈黙の魔女", "Chinmoku no Majo"]
        );
        let kan = title_forms("Kan Saete Kuyashiiwa (勘冴えて悔しいわ)");
        assert!(kan.contains(&"勘冴えて悔しいわ".to_owned()), "{kan:?}");
        assert!(kan.contains(&"Kan Saete Kuyashiiwa".to_owned()), "{kan:?}");
        assert_eq!(title_forms("Wind's Anthem (feat. suis From Yorushika)"), ["Wind's Anthem"]);
        assert_eq!(
            title_forms("Das Nennt Ihr Himmel (Supraland Six Inches Under Credits Song)"),
            ["Das Nennt Ihr Himmel Supraland Six Inches Under Credits Song", "Das Nennt Ihr Himmel"]
        );
        assert_eq!(title_forms("Комсомольск - Мозги & деньги //speed up//")[0], "Комсомольск Мозги & деньги");
        // One script: no split into halves.
        assert_eq!(title_forms("Зеленоглазые деффки!"), ["Зеленоглазые деффки!"]);
        let kana = title_forms("ヨフケノパレエド");
        assert!(kana.len() == 2 && kana[1].is_ascii(), "in romaji too: {kana:?}");
    }

    #[test]
    fn soundtracks_are_searched_by_their_own_name() {
        assert!(is_soundtrack("Secrets of the Silent Witch Original Soundtrack"));
        assert!(is_soundtrack("Cyberpunk 2077: Radio, Vol. 2 (Original Soundtrack)"));
        assert!(!is_soundtrack("Lost in the Post"), "no 'ost' inside a word");
        assert_eq!(album_core("Secrets of the Silent Witch Original Soundtrack"), "Secrets of the Silent Witch");
        assert_eq!(album_core("Cyberpunk 2077: Radio, Vol. 2 (Original Soundtrack)"), "Cyberpunk 2077 Radio Vol. 2");
        assert_eq!(
            franchise_of("Das Nennt Ihr Himmel (Supraland Six Inches Under Credits Song)").as_deref(),
            Some("Supraland Six Inches Under")
        );
    }

    #[test]
    fn torrent_queries_go_from_the_album_to_the_artist_alone() {
        let w = want("Yorushika", Some("火星人 - Martian"), Some("second person"));
        assert_eq!(
            torrent_queries(&w, 8),
            ["Yorushika second person", "Yorushika 火星人 Martian", "Yorushika 火星人", "Yorushika Martian", "Yorushika"]
        );
        // A single: the album is the title, said once.
        let w = want("Eve", Some("Underdog"), Some("Underdog"));
        assert_eq!(torrent_queries(&w, 8), ["Eve Underdog", "Eve"]);
        let w = want("Yoshihisa Kato", Some("沈黙の魔女 - Chinmoku no Majo"), Some("Secrets of the Silent Witch Original Soundtrack"));
        let q = torrent_queries(&w, 3);
        assert_eq!(q, ["Yoshihisa Kato Secrets of the Silent Witch", "Secrets of the Silent Witch", "Yoshihisa Kato 沈黙の魔女 Chinmoku no Majo"]);
        let w = want("MellSher, и ещё 1 исполнитель", Some("Разгром"), Some("Разгром"));
        assert_eq!(torrent_queries(&w, 8), ["MellSher Разгром", "MellSher"]);
    }

    #[test]
    fn catalogue_queries_name_the_track() {
        let w = want("Eve", Some("Wind's Anthem (feat. suis From Yorushika)"), Some("Wind's Anthem"));
        assert_eq!(catalogue_queries(&w), ["Eve Wind's Anthem"]);
        let mut w = want("nyan.mp3", None, Some("nyan.pop"));
        w.scope = WantScope::Album;
        assert_eq!(catalogue_queries(&w), ["nyan.mp3 nyan.pop"]);
    }

    #[test]
    fn youtube_promo_titles_extract_embedded_artist_and_song() {
        let raw = "TVアニメ『小市民シリーズ』第2期オープニング映像｜ヨルシカ「火星人」";
        assert_eq!(embedded_credit(raw), Some(("ヨルシカ".into(), "火星人".into())));
        assert_eq!(title_forms(raw), ["火星人"]);

        let w = want("tv asahi  animation YouTubeチャンネル", Some(raw), None);
        let q = catalogue_queries(&w);
        assert_eq!(q[0], "ヨルシカ 火星人");
        assert!(q.iter().any(|s| s.eq_ignore_ascii_case("yorushika 火星人")), "romaji artist fallback: {q:?}");
        assert!(!q.iter().any(|s| s.contains("YouTube") || s.contains("TVアニメ")), "{q:?}");
        assert!(artist_names(&w).contains(&"ヨルシカ".to_owned()));
        assert!(!artist_names(&w).iter().any(|a| a.contains("YouTube")));

        // Real artist with promo title keeps real artist first and adds embedded alias.
        let w2 = want("Yorushika", Some(raw), None);
        let q2 = catalogue_queries(&w2);
        assert_eq!(q2[0], "Yorushika 火星人");
        assert!(q2.contains(&"ヨルシカ 火星人".to_owned()), "{q2:?}");

        // Dual-script corner quotes without promo framing stay dual-script, not artist+song.
        assert_eq!(embedded_credit("Martian 「火星人」"), None);
        let dual = title_forms("Martian 「火星人」");
        assert!(dual.contains(&"火星人".to_owned()) && dual.contains(&"Martian".to_owned()), "{dual:?}");
    }

    #[test]
    fn length_changing_unicode_lowercase_never_panics_or_corrupts() {
        // `'İ'` (2B -> 3B "i\u{307}") and `'K'` (3B -> 1B "k") shift byte offsets in `to_lowercase()`.
        assert_eq!(album_core("İstanbul OST"), "İstanbul");
        assert_eq!(album_core("İ Саундтрек"), "İ");
        assert_eq!(album_core("Lost OST"), "Lost");
        assert_eq!(strip_junk("KЖ audio"), "KЖ");
        assert_eq!(strip_junk("İ audio"), "İ");
        assert_eq!(strip_junk("İ track audio slowed"), "İ track");
        assert_eq!(franchise_of("Song (KЖ Theme Song)"), None);
        assert_eq!(franchise_of("Song (KЖX Theme Song)").as_deref(), Some("KЖX"));
        assert_eq!(franchise_of("Song (İstanbul Theme Song)").as_deref(), Some("İstanbul"));
    }
}
