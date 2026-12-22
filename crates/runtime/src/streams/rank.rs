//! How well a search hit matches the query: one local score for the rows of
//! every source, so the merged «Всё» answer reads as one list instead of each service's own order.
//!
//! * Text is compared normalised: lower case, `ё` → `е`, no diacritics, no
//!   punctuation, single spaces. Same-script hits always win ties; for
//!   queries of at least four characters, cross-script phonetic matching
//!   (Cyrillic/kana ↔ Latin via [`nikgob_core::names::latin_key`]) also
//!   matches transliterated artists and titles («моргенштерн» →
//!   «MORGENSHTERN», «gruppa krovi» → «Группа крови»).
//! * Signals, strongest first: the exact title (or name), the title starting
//!   with the query, every query word in the title, the words split between
//!   the artist and the title («morgenshtern aristocrat», «кино группа
//!   крови»), the query as a prefix of the words (still typing), then the
//!   artist and the album alone.
//! * Another take of a song counts for much less unless the query asks for
//!   it: reactions, 8D, nightcore, slowed / sped up, covers, karaoke; a
//!   remix goes below the original. A clip or upload whose channel is not
//!   the song's artist («MORGENSHTERN ARISTOCRAT.» by «утка утиная 2») counts
//!   less too.
//! * Short Cyrillic queries that only meet a Latin hit (YouTube Music
//!   transliterates «лед» and finds Led Zeppelin) and the reverse count for
//!   much less; clips and uploads less than official songs.
//! * Ties go by the source (library, Spotify, Deezer, YouTube), then the
//!   source's own order (Deezer ranks by popularity, YouTube by its
//!   relevance): see `Worker::rebuild_answer`.
//! * The top result is an artist whose name is the query (exact or exact
//!   transliteration); else the best of the best track and the best album
//!   (a track on a tie), if it matches at all well.

use nikgob_core::streaming::TrackKind;

/// The query, normalised once.
#[derive(Clone, Debug)]
pub(crate) struct Query {
    norm: String,
    words: Vec<String>,
    cyrillic: bool,
    latin: bool,
    kana: bool,
    /// Phonetic Latin key of the query for cross-script matching.
    phonetic: Option<String>,
    phonetic_words: Vec<String>,
    /// True when the query is long enough for cross-script transliteration
    /// matching (4+ non-space chars, so short false friends like «лед» → «Led»
    /// stay penalized).
    allow_translit: bool,
}

/// Scores at or above this can be the top result.
pub(crate) const TOP_MIN: f64 = 0.5;
/// Cross-script transliteration multiplier: keeps same-script hits ahead on
/// a tie while letting exact transliterated matches («моргенштерн» →
/// «MORGENSHTERN») beat partial hits and qualify as the top artist.
const TRANSLIT_FACTOR: f64 = 0.92;
/// Exact artist score threshold for [`top`]: covers exact same-script (`1.0`)
/// and exact transliterated (`0.92`) matches, staying above prefix (`0.82`)
/// and typo (`0.78`) matches.
pub(crate) const TOP_EXACT_ARTIST: f64 = 0.90;

fn fold_char(c: char, out: &mut String) {
    let s = match c {
        'ё' => "е",
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'č' => "c",
        'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => "e",
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' | 'ı' => "i",
        'ñ' | 'ń' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => "o",
        'ŕ' | 'ř' => "r",
        'ś' | 'š' | 'ş' | 'ș' => "s",
        'ť' | 'ţ' | 'ț' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ł' => "l",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        // Combining marks of decomposed text.
        '\u{0300}'..='\u{036F}' => "",
        // Apostrophes join a word («don't» → «dont»).
        '\'' | '’' | 'ʼ' | '`' | '´' => "",
        c if c.is_alphanumeric() => {
            out.push(c);
            return;
        }
        _ => " ",
    };
    out.push_str(s);
}

/// Lower case, `ё` → `е`, no diacritics or punctuation, single spaces.
pub(crate) fn norm(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().flat_map(char::to_lowercase) {
        fold_char(c, &mut out);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// At most this many «ё» spellings of a query are asked of the catalogue.
pub(crate) const YO_VARIANTS: usize = 2;

/// The «ё» spellings of a query written with «е» (the catalogues match
/// letters as written: Deezer's «лед» and «лёд» barely overlap): one
/// variant per Cyrillic «е» with only that letter made «ё», the ones in
/// the shortest words first (then left to right), at most
/// [`YO_VARIANTS`]. None when the query has a «ё» already (the catalogue
/// finds it, the ranking folds it) or no Cyrillic «е».
pub(crate) fn yo_variants(query: &str) -> Vec<String> {
    let q = query.trim();
    if q.chars().any(|c| matches!(c, 'ё' | 'Ё')) {
        return Vec::new();
    }
    let chars: Vec<char> = q.chars().collect();
    // (length of the word, position) of every «е».
    let mut spots: Vec<(usize, usize)> = Vec::new();
    let mut start = 0;
    for i in 0..=chars.len() {
        if i < chars.len() && chars[i].is_alphanumeric() {
            continue;
        }
        let word = &chars[start..i];
        spots.extend(
            word.iter()
                .enumerate()
                .filter(|(_, c)| matches!(c, 'е' | 'Е'))
                .map(|(j, _)| (word.len(), start + j)),
        );
        start = i + 1;
    }
    spots.sort_unstable();
    spots
        .into_iter()
        .take(YO_VARIANTS)
        .map(|(_, at)| {
            let mut v = chars.clone();
            v[at] = if v[at] == 'Е' { 'Ё' } else { 'ё' };
            v.into_iter().collect()
        })
        .collect()
}

fn is_cyrillic(c: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&c)
}

fn is_kana(c: char) -> bool {
    matches!(c, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{FF65}'..='\u{FF9F}')
}

fn scripts(s: &str) -> (bool, bool, bool) {
    (
        s.chars().any(is_cyrillic),
        s.chars().any(|c| c.is_ascii_alphabetic()),
        s.chars().any(is_kana),
    )
}

/// Standard Cyrillic → Latin transliteration for catalogue fallback queries
/// (Deezer does not transliterate Cyrillic queries on its own). Returns `None`
/// when there are fewer than 4 Cyrillic characters (so short words like «лед»
/// or pure-Latin queries never trigger extra requests).
pub(crate) fn cyrillic_to_latin(query: &str) -> Option<String> {
    let q = query.trim();
    let cyr_count = q.chars().filter(|&c| is_cyrillic(c)).count();
    if cyr_count < 4 {
        return None;
    }
    let mut out = String::with_capacity(q.len() * 2);
    for ch in q.chars().flat_map(char::to_lowercase) {
        let mapped = match ch {
            'а' => "a",
            'б' => "b",
            'в' => "v",
            'г' | 'ґ' => "g",
            'д' => "d",
            'е' | 'ё' | 'э' => "e",
            'ж' => "zh",
            'з' => "z",
            'и' | 'і' => "i",
            'й' => "y",
            'к' => "k",
            'л' => "l",
            'м' => "m",
            'н' => "n",
            'о' => "o",
            'п' => "p",
            'р' => "r",
            'с' => "s",
            'т' => "t",
            'у' => "u",
            'ф' => "f",
            'х' => "kh",
            'ц' => "ts",
            'ч' => "ch",
            'ш' => "sh",
            'щ' => "shch",
            'ъ' | 'ь' => "",
            'ы' => "y",
            'ю' => "yu",
            'я' => "ya",
            other => {
                out.push(other);
                continue;
            }
        };
        out.push_str(mapped);
    }
    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    (!cleaned.is_empty() && cleaned != q.to_lowercase()).then_some(cleaned)
}

/// The title without what follows its first bracket or «feat.»:
/// «Лёд (feat. X)» → «Лёд».
fn base_title(t: &str) -> &str {
    let mut end = t.len();
    for sep in [" (", " [", " feat", " ft.", " Feat", " FEAT"] {
        if let Some(i) = t.find(sep)
            && i > 0
        {
            end = end.min(i);
        }
    }
    &t[..end]
}

/// Words that make a title another take of the song: pushed down hard.
const JUNK: &[&str] = &[
    "reaction", "реакция", "реакции", "8d", "nightcore", "slowed", "sped", "speed", "cover", "кавер",
    "karaoke", "караоке", "минус", "instrumental", "инструментал", "tiktok", "1 hour", "1 час",
];
/// Words of a remix: below the original.
const REMIX: &[&str] = &["remix", "ремикс", "mix", "rmx", "edit", "bootleg", "flip", "mashup"];

/// What the normalised `words` say about the take: 1 for the song
/// itself, less for another take the query does not ask for.
fn take_factor(q: &Query, words: &[&str]) -> f64 {
    let asked = |w: &str| q.words.iter().any(|x| x == w);
    let has = |list: &[&str]| {
        list.iter().any(|j| {
            if j.contains(' ') {
                words.join(" ").contains(j)
            } else {
                words.contains(j) && !asked(j)
            }
        })
    };
    if has(JUNK) {
        0.2
    } else if has(REMIX) {
        0.75
    } else {
        1.0
    }
}

/// A clip's «Artist - Title» split for the merge: its artist side (if
/// any) and its title side, both normalised, the title without brackets.
pub(crate) fn clip_parts(title: &str) -> (Option<String>, String) {
    match dash_parts(title) {
        Some((l, r)) => (Some(norm(l)), norm(base_title(r))),
        None => (None, norm(base_title(title))),
    }
}

/// The normalised title of a song without brackets («Лёд (feat. X)» →
/// «лед»), for the merge.
pub(crate) fn song_title(title: &str) -> String {
    norm(base_title(title))
}

/// A clip's «Artist - Title»: the two sides of its first dash.
fn dash_parts(t: &str) -> Option<(&str, &str)> {
    [" - ", " – ", " — "]
        .iter()
        .filter_map(|sep| t.split_once(sep))
        .min_by_key(|(left, _)| left.len())
        .filter(|(l, r)| !l.trim().is_empty() && !r.trim().is_empty())
}

/// Restricted Damerau-Levenshtein edit distance (substitutions, insertions,
/// deletions, and adjacent transpositions each count as 1).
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

/// Edit distance between two normalised words when within the typo budget
/// (`<= 1` for 4+ chars with matching first char on 4-char words, `<= 2` for 8+ chars).
fn word_typo_distance(q: &str, w: &str) -> Option<usize> {
    let qc: Vec<char> = q.chars().collect();
    let wc: Vec<char> = w.chars().collect();
    let ql = qc.len();
    let max_d = if ql >= 8 { 2 } else if ql >= 4 { 1 } else { 0 };
    if max_d == 0 || wc.len().abs_diff(ql) > max_d {
        return None;
    }
    if ql == 4 && qc.first() != wc.first() {
        return None;
    }
    let d = damerau_levenshtein(&qc, &wc);
    (d <= max_d).then_some(d)
}

/// How well one normalised text field matches a normalised query `(q_norm, q_words)`, 0..=1.
fn field_raw(q_norm: &str, q_words: &[String], text: &str) -> f64 {
    if text.is_empty() || q_words.is_empty() {
        return 0.0;
    }
    if text == q_norm {
        return 1.0;
    }
    if text.len() > q_norm.len() && text.starts_with(q_norm) && text[q_norm.len()..].starts_with(' ') {
        return 0.82;
    }
    // Whole-string 1- or 2-edit typo (also catches missing/extra spaces).
    let qc: Vec<char> = q_norm.chars().collect();
    let tc: Vec<char> = text.chars().collect();
    let ql = qc.len();
    let whole_max = if ql >= 8 { 2 } else if ql >= 4 { 1 } else { 0 };
    let mut whole_typo = 0.0_f64;
    if whole_max > 0 && tc.len().abs_diff(ql) <= whole_max && (ql >= 5 || qc.first() == tc.first()) {
        let d = damerau_levenshtein(&qc, &tc);
        if d == 1 {
            return 0.78;
        }
        if d == 2 && ql >= 8 {
            whole_typo = 0.66;
        }
    }
    let words: Vec<&str> = text.split(' ').collect();
    let exact = q_words.iter().filter(|w| words.contains(&w.as_str())).count();
    if exact == q_words.len() {
        // Every word exact: the fewer extra words, the better.
        return (0.60 + 0.15 * q_words.len() as f64 / words.len().max(1) as f64).max(whole_typo);
    }
    // All query words matched via exact, typo, or prefix.
    let mut all_ok = true;
    let mut used_typo = false;
    let mut sum_q = 0.0_f64;
    for qw in q_words {
        if words.contains(&qw.as_str()) {
            sum_q += 1.0;
        } else if words.iter().any(|tw| word_typo_distance(qw, tw) == Some(1)) {
            used_typo = true;
            sum_q += 0.78;
        } else if words.iter().any(|tw| word_typo_distance(qw, tw) == Some(2)) {
            used_typo = true;
            sum_q += 0.65;
        } else if words.iter().any(|tw| tw.starts_with(qw.as_str())) {
            sum_q += 0.50;
        } else {
            all_ok = false;
            break;
        }
    }
    if all_ok {
        let score = if used_typo {
            let avg = sum_q / q_words.len() as f64;
            let density = q_words.len() as f64 / words.len().max(1) as f64;
            (0.50 + 0.22 * avg * (0.5 + 0.5 * density)).min(0.74)
        } else {
            0.50 + 0.10 * (exact as f64 / q_words.len() as f64)
        };
        return score.max(whole_typo);
    }
    let partial: f64 = q_words
        .iter()
        .map(|qw| {
            if words.contains(&qw.as_str()) {
                1.0
            } else if words.iter().any(|tw| word_typo_distance(qw, tw) == Some(1)) {
                0.7
            } else {
                0.0
            }
        })
        .sum();
    (0.3 * partial / q_words.len() as f64).max(whole_typo)
}

/// The query's words split between two fields (artist + title), each
/// giving at least one: «кино группа крови» (also tolerates a single typo).
fn split_raw(q_words: &[String], a: &str, b: &str) -> f64 {
    if q_words.len() < 2 || a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let wa: Vec<&str> = a.split(' ').collect();
    let wb: Vec<&str> = b.split(' ').collect();
    let mut any_a = false;
    let mut any_b = false;
    let mut typos = 0usize;
    for w in q_words {
        let ea = wa.contains(&w.as_str());
        let eb = wb.contains(&w.as_str());
        if ea || eb {
            any_a |= ea;
            any_b |= eb;
            continue;
        }
        let fa = wa.iter().any(|tw| word_typo_distance(w, tw) == Some(1));
        let fb = wb.iter().any(|tw| word_typo_distance(w, tw) == Some(1));
        if fa || fb {
            typos += 1;
            any_a |= fa;
            any_b |= fb;
            continue;
        }
        return 0.0;
    }
    if !any_a || !any_b || typos > 1 {
        return 0.0;
    }
    // The fields hold nothing but the query: as good as exact.
    let extra = (wa.len() + wb.len()).saturating_sub(q_words.len());
    match (typos, extra) {
        (0, 0) => 0.95,
        (0, _) => 0.85,
        (_, 0) => 0.82,
        _ => 0.74,
    }
}

impl Query {
    pub(crate) fn new(q: &str) -> Self {
        let norm = norm(q);
        let (cyrillic, latin, kana) = scripts(&norm);
        let phonetic = nikgob_core::names::latin_key(&norm);
        let phonetic_words: Vec<String> = phonetic
            .as_deref()
            .map(|p| p.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect())
            .unwrap_or_default();
        let norm_chars = norm.chars().filter(|c| !c.is_whitespace()).count();
        let phonetic_chars = phonetic
            .as_deref()
            .map_or(0, |p| p.chars().filter(|c| !c.is_whitespace()).count());
        let allow_translit = norm_chars >= 4 && phonetic_chars >= 4;
        Self {
            words: norm.split(' ').filter(|w| !w.is_empty()).map(str::to_owned).collect(),
            norm,
            cyrillic,
            latin,
            kana,
            phonetic,
            phonetic_words,
            allow_translit,
        }
    }

    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.words.is_empty()
    }

    pub(crate) fn word_count(&self) -> usize {
        self.words.len()
    }

    /// True when `title` is an official song take (not a remix, cover,
    /// slowed/8D/reaction, video or upload).
    pub(crate) fn is_original_song(&self, title: &str, kind: TrackKind) -> bool {
        if kind != TrackKind::Song {
            return false;
        }
        let full = norm(title);
        let words: Vec<&str> = full.split(' ').collect();
        take_factor(self, &words) >= 0.999
    }

    /// True when comparing the query with `text` crosses Cyrillic/kana ↔ Latin.
    fn scripts_differ(&self, text: &str) -> bool {
        let (cyr, lat, kana) = scripts(text);
        (self.cyrillic && lat) || (self.latin && cyr) || (self.kana && lat) || (self.latin && kana)
    }

    /// Cross-script phonetic field score, discounted by [`TRANSLIT_FACTOR`].
    fn field_translit(&self, text: &str) -> f64 {
        if !self.allow_translit || !self.scripts_differ(text) {
            return 0.0;
        }
        let Some(q_lat) = self.phonetic.as_deref() else {
            return 0.0;
        };
        let Some(t_lat) = nikgob_core::names::latin_key(text) else {
            return 0.0;
        };
        TRANSLIT_FACTOR * field_raw(q_lat, &self.phonetic_words, &t_lat)
    }

    /// Cross-script phonetic artist+title split score, discounted by [`TRANSLIT_FACTOR`].
    fn split_translit(&self, a: &str, b: &str) -> f64 {
        if !self.allow_translit
            || self.phonetic_words.len() < 2
            || (!self.scripts_differ(a) && !self.scripts_differ(b))
        {
            return 0.0;
        }
        let (Some(la), Some(lb)) = (nikgob_core::names::latin_key(a), nikgob_core::names::latin_key(b)) else {
            return 0.0;
        };
        TRANSLIT_FACTOR * split_raw(&self.phonetic_words, &la, &lb)
    }

    /// The hit is in the other script only (a transliteration's false
    /// friend): «лед» → «Led Zeppelin», «kino» → «Кино».
    fn script_penalty(&self, text: &str) -> f64 {
        let (cyr, lat, _) = scripts(text);
        let only_other = (self.cyrillic && !self.latin && !cyr && lat) || (self.latin && !self.cyrillic && cyr && !lat);
        if only_other {
            0.35
        } else {
            1.0
        }
    }

    /// A track: its title, its artists, its album.
    ///
    /// The title proper counts most; what its brackets add («(Daft Punk
    /// Remix)», «(feat. X)») less; a clip's «Artist - Title» counts by its
    /// title side, its artist side only a little. For official songs whose
    /// dash holds an edition («Title - Remastered 2019»), the left side is
    /// still the title unless it matches the track's artist. A song by the
    /// artist named in the query comes before songs that merely mention it.
    pub(crate) fn track(&self, title: &str, artists: &[&str], album: Option<&str>, kind: TrackKind) -> f64 {
        let full = norm(title);
        let artist_norms: Vec<String> = artists.iter().map(|a| norm(a)).collect();
        let (left, right) = match dash_parts(title) {
            Some((l, r)) => (norm(l), norm(base_title(r))),
            None => (String::new(), norm(base_title(title))),
        };
        let left_is_artist = !left.is_empty()
            && (kind != TrackKind::Song
                || artist_norms.iter().any(|a| {
                    !a.is_empty()
                        && (a.contains(left.as_str())
                            || left.contains(a.as_str())
                            || nikgob_core::translit::same_translit(a, &left)
                            || nikgob_core::names::same_name(a, &left))
                }));
        let left_weight = if left_is_artist { 0.6 } else { 0.95 };

        let mut title_d = field_raw(&self.norm, &self.words, &right)
            .max(0.8 * field_raw(&self.norm, &self.words, &full));
        let mut title_t = self.field_translit(&right).max(0.8 * self.field_translit(&full));
        if !left.is_empty() {
            title_d = title_d.max(left_weight * field_raw(&self.norm, &self.words, &left));
            title_t = title_t.max(left_weight * self.field_translit(&left));
        }

        let artist_d = artist_norms
            .iter()
            .map(|a| field_raw(&self.norm, &self.words, a))
            .fold(0.0, f64::max);
        let artist_t = artist_norms
            .iter()
            .map(|a| self.field_translit(a))
            .fold(0.0, f64::max);

        let split_d = artist_norms
            .iter()
            .map(|a| {
                let who = if left.is_empty() { a.clone() } else { format!("{a} {left}") };
                let base_split = split_raw(&self.words, &who, &right)
                    .max(0.9 * split_raw(&self.words, a, &full));
                if !left.is_empty() && !left_is_artist {
                    base_split.max(0.95 * split_raw(&self.words, a, &left))
                } else {
                    base_split
                }
            })
            .fold(0.0, f64::max);
        let split_t = artist_norms
            .iter()
            .map(|a| {
                let who = if left.is_empty() { a.clone() } else { format!("{a} {left}") };
                let base_split = self
                    .split_translit(&who, &right)
                    .max(0.9 * self.split_translit(a, &full));
                if !left.is_empty() && !left_is_artist {
                    base_split.max(0.95 * self.split_translit(a, &left))
                } else {
                    base_split
                }
            })
            .fold(0.0, f64::max);

        let album_norm = album.map(norm);
        let album_d = album_norm
            .as_deref()
            .map_or(0.0, |a| field_raw(&self.norm, &self.words, a));
        let album_t = album_norm.as_deref().map_or(0.0, |a| self.field_translit(a));

        let direct = title_d
            .max(split_d)
            .max(0.85 * artist_d)
            .max(0.45 * album_d)
            * self.script_penalty(&format!("{full} {}", artist_norms.join(" ")));
        let trans = title_t.max(split_t).max(0.85 * artist_t).max(0.45 * album_t);
        let mut s = direct.max(trans);
        let words: Vec<&str> = full.split(' ').collect();
        s *= take_factor(self, &words);
        // A clip or upload by someone else than the song's artist.
        if kind != TrackKind::Song && !artist_norms.is_empty() {
            let theirs = |a: &String| {
                if left.is_empty() {
                    // No «Artist - Title»: the channel shares a word with
                    // the title or the query.
                    a.split(' ').any(|w| {
                        words.contains(&w)
                            || self.words.iter().any(|q| {
                                q == w || (self.allow_translit && nikgob_core::names::same_name(q, w))
                            })
                    })
                } else {
                    // In either script: «Borislav Slavov - …» by «Борислав Славов».
                    a.contains(left.as_str())
                        || left.contains(a.as_str())
                        || nikgob_core::translit::same_translit(a, &left)
                        || nikgob_core::names::same_name(a, &left)
                }
            };
            if !artist_norms.iter().any(theirs) {
                s *= 0.6;
            }
        }
        s *= match kind {
            TrackKind::Song => 1.0,
            TrackKind::Video => 0.8,
            TrackKind::Upload => 0.65,
        };
        s
    }

    /// An album: its title, its artist.
    pub(crate) fn album(&self, title: &str, artist: &str) -> f64 {
        let t = norm(title);
        let base = norm(base_title(title));
        let a = norm(artist);
        let direct = field_raw(&self.norm, &self.words, &t)
            .max(field_raw(&self.norm, &self.words, &base))
            .max(split_raw(&self.words, &a, &base))
            .max(0.5 * field_raw(&self.norm, &self.words, &a))
            * self.script_penalty(&format!("{t} {a}"));
        let trans = self
            .field_translit(&t)
            .max(self.field_translit(&base))
            .max(self.split_translit(&a, &base))
            .max(0.5 * self.field_translit(&a));
        direct.max(trans)
    }

    /// An artist: its name.
    pub(crate) fn artist(&self, name: &str) -> f64 {
        let n = norm(name);
        let direct = field_raw(&self.norm, &self.words, &n) * self.script_penalty(&n);
        direct.max(self.field_translit(&n))
    }

    /// A playlist: its name.
    pub(crate) fn playlist(&self, name: &str) -> f64 {
        let n = norm(name);
        let direct = field_raw(&self.norm, &self.words, &n) * self.script_penalty(&n);
        direct.max(self.field_translit(&n))
    }
}

/// Which kind of hit is the top result, and its index in its list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Top {
    Artist(usize),
    Track(usize),
    Album(usize),
}

/// The top result from the scores of each list (in the lists' order): an
/// artist whose name is the query (exact or exact transliteration), else the
/// best track or album (a track on a tie) when it matches well enough, else
/// an artist that matches better than both.
pub(crate) fn top(artists: &[f64], tracks: &[f64], albums: &[f64]) -> Option<Top> {
    let best = |v: &[f64]| {
        v.iter()
            .copied()
            .enumerate()
            .fold(None::<(usize, f64)>, |b, (i, s)| match b {
                Some((_, bs)) if bs >= s => b,
                _ => Some((i, s)),
            })
    };
    let (a, t, al) = (best(artists), best(tracks), best(albums));
    if let Some((i, s)) = a
        && s >= TOP_EXACT_ARTIST
    {
        return Some(Top::Artist(i));
    }
    let ts = t.map_or(0.0, |(_, s)| s);
    let als = al.map_or(0.0, |(_, s)| s);
    let as_ = a.map_or(0.0, |(_, s)| s);
    if as_ > ts && as_ > als && as_ >= 0.70 {
        return a.map(|(i, _)| Top::Artist(i));
    }
    if ts >= als && ts >= TOP_MIN {
        return t.map(|(i, _)| Top::Track(i));
    }
    if als >= TOP_MIN {
        return al.map(|(i, _)| Top::Album(i));
    }
    None
}

/// Sorts `items` by score (best first); ties keep their order (the source's
/// own ranking, then the source). Scores are compared at 0.01, as the
/// merged answer compares them.
#[cfg(test)]
pub(crate) fn order(scores: &[f64]) -> Vec<usize> {
    let mut idx: Vec<usize> = (0..scores.len()).collect();
    let q = |s: f64| (s * 100.0).round() as i64;
    idx.sort_by_key(|&i| std::cmp::Reverse(q(scores[i])));
    idx
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Hit {
        title: &'static str,
        artist: &'static str,
        kind: TrackKind,
    }

    fn song(title: &'static str, artist: &'static str) -> Hit {
        Hit { title, artist, kind: TrackKind::Song }
    }

    /// The titles in the order the ranking gives (hits listed in the
    /// sources' own order).
    fn ranked(q: &str, hits: &[Hit]) -> Vec<&'static str> {
        let q = Query::new(q);
        let scores: Vec<f64> = hits.iter().map(|h| q.track(h.title, &[h.artist], None, h.kind)).collect();
        order(&scores).into_iter().map(|i| hits[i].title).collect()
    }

    #[test]
    fn normalising_folds_case_yo_diacritics_and_punctuation() {
        assert_eq!(norm("  Лёд!  "), "лед");
        assert_eq!(norm("Björk — Jóga"), "bjork joga");
        assert_eq!(norm("Don't  Stop (Remix)"), "dont stop remix");
        assert_eq!(norm("MORGENSHTERN"), "morgenshtern");
        assert_eq!(norm("Cafe\u{0301}"), "cafe");
    }

    #[test]
    fn yo_variants_of_a_query_written_with_ye() {
        assert_eq!(yo_variants("лед"), vec!["лёд"]);
        assert_eq!(yo_variants(" Лед "), vec!["Лёд"]);
        let green = yo_variants("зеленый");
        assert!(green.len() <= YO_VARIANTS, "{green:?}");
        assert!(green.contains(&"зелёный".to_owned()), "{green:?}");
        // The short word first.
        assert_eq!(yo_variants("песня про лед"), vec!["песня про лёд", "пёсня про лед"]);
        assert!(yo_variants("led zeppelin").is_empty());
        assert!(yo_variants("лёд").is_empty());
        assert!(yo_variants("зелёный лес").is_empty());
        assert!(yo_variants("кино").is_empty());
        assert!(yo_variants("").is_empty());
    }

    #[test]
    fn led_puts_the_russian_songs_above_whole_lotta_love() {
        // YouTube Music transliterates «лед»: Led Zeppelin comes first
        // there, the wanted songs are lower and in Deezer.
        let hits = [
            song("Whole Lotta Love", "Led Zeppelin"),
            song("Stairway to Heaven", "Led Zeppelin"),
            song("Лёд", "Монеточка"),
            song("Лед", "Stigmata"),
            song("Лёд (feat. Тима Белорусских)", "NILETTO"),
        ];
        let got = ranked("лед", &hits);
        let pos = |t: &str| got.iter().position(|x| *x == t).unwrap();
        assert!(pos("Лёд") < pos("Whole Lotta Love"), "{got:?}");
        assert!(pos("Лед") < pos("Whole Lotta Love"), "{got:?}");
        assert!(pos("Лёд (feat. Тима Белорусских)") < pos("Whole Lotta Love"), "{got:?}");
        assert_eq!(&got[3..], ["Whole Lotta Love", "Stairway to Heaven"], "the false friends last, in order");
        // «лёд» reads the same.
        assert_eq!(ranked("лёд", &hits)[0], "Лёд");
        // A Latin-only artist matching a Cyrillic query counts for little.
        let q = Query::new("лед");
        assert!(q.track("Led", &["Led Zeppelin"], None, TrackKind::Song) < TOP_MIN);
    }

    #[test]
    fn kino_makes_the_band_the_top_result() {
        let q = Query::new("кино");
        let artists = [q.artist("Kino"), q.artist("Кино"), q.artist("Кино и немцы")];
        let tracks = [
            q.track("Группа крови", &["Кино"], Some("Группа крови"), TrackKind::Song),
            q.track("Кино", &["Ирина Аллегрова"], None, TrackKind::Song),
        ];
        let albums = [q.album("Кино", "Сплин")];
        assert_eq!(top(&artists, &tracks, &albums), Some(Top::Artist(1)), "{artists:?}");
        // Without the artist: the exact title wins over the band's song.
        assert_eq!(top(&[], &tracks, &[]), Some(Top::Track(1)));
    }

    #[test]
    fn morgenshtern_aristocrat_puts_aristocrat_by_morgenshtern_on_top() {
        let q = Query::new("morgenshtern aristocrat");
        let hits = [
            ("Cadillac", "MORGENSHTERN", TrackKind::Song),
            ("Aristocrat (Remix)", "DJ Someone", TrackKind::Song),
            ("MORGENSHTERN - ARISTOCRAT (Клип)", "MORGENSHTERN", TrackKind::Video),
            ("ARISTOCRAT", "MORGENSHTERN", TrackKind::Song),
        ];
        let tracks: Vec<f64> = hits.iter().map(|(t, a, k)| q.track(t, &[a], None, *k)).collect();
        let artists = [q.artist("MORGENSHTERN")];
        let albums = [q.album("LAST ONE", "MORGENSHTERN")];
        assert_eq!(top(&artists, &tracks, &albums), Some(Top::Track(3)), "{tracks:?}");
        let order = order(&tracks);
        assert_eq!(order[0], 3, "the song before its clip: {tracks:?}");
        assert_eq!(order[1], 2, "then the clip");
        // «кино группа крови»: the band and the title.
        let q = Query::new("кино группа крови");
        let s = q.track("Группа крови", &["Кино"], Some("Группа крови"), TrackKind::Song);
        let other = q.track("Группа крови", &["Ария"], None, TrackKind::Song);
        assert!(s > other && s >= 0.9, "{s} {other}");
    }

    #[test]
    fn an_exact_title_beats_a_partial_one() {
        let hits = [
            song("Звезда по имени Солнце", "Кино"),
            song("Звёздочка", "Someone"),
            song("Звезда", "Кино"),
        ];
        assert_eq!(ranked("звезда", &hits), ["Звезда", "Звезда по имени Солнце", "Звёздочка"]);
        let q = Query::new("daft punk");
        let artists = [q.artist("Daft Punk Tribute Band"), q.artist("Daft Punk")];
        assert_eq!(top(&artists, &[], &[]), Some(Top::Artist(1)));
        // Ties keep the sources' order.
        assert_eq!(ranked("x", &[song("A", "B"), song("C", "D")]), ["A", "C"]);
    }

    #[test]
    fn songs_by_the_artist_come_before_songs_that_only_mention_it() {
        let hits = [
            song("Get Lucky (Daft Punk Remix)", "Pharrell Williams"),
            Hit { title: "Daft Punk - Harder, Better, Faster, Stronger", artist: "Trap Nation", kind: TrackKind::Video },
            song("Starboy (feat. Daft Punk)", "The Weeknd"),
            song("One More Time", "Daft Punk"),
        ];
        let got = ranked("daft punk", &hits);
        assert_eq!(got[0], "One More Time", "{got:?}");
        // A clip «Кино - Группа крови» is the song by its title side.
        let q = Query::new("группа крови");
        let clip = q.track("Кино - Группа крови (клип)", &["КИНО Цоя"], None, TrackKind::Video);
        let other = q.track("Группа крови (Live)", &["Кино"], None, TrackKind::Song);
        assert!(clip >= 0.75 && other > clip, "{clip} {other}");
    }

    #[test]
    fn other_takes_and_strangers_uploads_go_down() {
        // What YouTube Music gave for «morgenshtern aristocrat».
        let hits = [
            Hit { title: "MORGENSHTERN ARISTOCRAT (8D Music) (трек из альбома)", artist: "Crucian BEATS", kind: TrackKind::Video },
            Hit { title: "MORGENSHTERN ARISTOCRAT.", artist: "утка утиная 2", kind: TrackKind::Video },
            Hit { title: "MORGENSHTERN - ARISTOCRAT реакция", artist: "Реакции Бабы Нины", kind: TrackKind::Video },
            song("ARISTOCRAT (ROCK REMIX)", "MORGENSHTERN"),
            Hit { title: "MORGENSHTERN - ARISTOCRAT (Клип)", artist: "MORGENSHTERN", kind: TrackKind::Video },
            song("ARISTOCRAT", "MORGENSHTERN"),
        ];
        let got = ranked("morgenshtern aristocrat", &hits);
        assert_eq!(
            got,
            [
                "ARISTOCRAT",
                "ARISTOCRAT (ROCK REMIX)",
                "MORGENSHTERN - ARISTOCRAT (Клип)",
                "MORGENSHTERN ARISTOCRAT.",
                "MORGENSHTERN ARISTOCRAT (8D Music) (трек из альбома)",
                "MORGENSHTERN - ARISTOCRAT реакция",
            ]
        );
        // Asked for: the remix is the match.
        let q = Query::new("aristocrat remix");
        let remix = q.track("ARISTOCRAT (ROCK REMIX)", &["MORGENSHTERN"], None, TrackKind::Song);
        assert!(remix >= TOP_MIN && remix > q.track("ARISTOCRAT", &["MORGENSHTERN"], None, TrackKind::Song));
        assert_eq!(clip_parts("MORGENSHTERN - ARISTOCRAT (Клип)"), (Some("morgenshtern".into()), "aristocrat".into()));
    }

    #[test]
    fn the_artists_own_clip_in_another_script_is_theirs() {
        let q = Query::new("down by the river");
        let own = q.track("Borislav Slavov - Down by the River", &["Борислав Славов"], None, TrackKind::Video);
        let other = q.track("Borislav Slavov - Down by the River", &["Game OST Archive"], None, TrackKind::Video);
        assert!(own > other, "{own} > {other}");
    }

    #[test]
    fn weak_matches_make_no_top_result() {
        let q = Query::new("совсем другое");
        let tracks = [q.track("Something", &["Else"], None, TrackKind::Song)];
        assert_eq!(top(&[], &tracks, &[]), None);
        assert!(Query::new("  ").is_empty());
    }

    #[test]
    fn single_char_typo_and_yo_find_song_over_loose_artist() {
        // User types a 1-char typo in a song title: matching song beats unrelated
        // songs and beats an artist whose name only partially matches.
        let q = Query::new("група крови");
        let tracks = [
            q.track("Группа", &["Кто-то"], None, TrackKind::Song),
            q.track("Группа крови", &["Кино"], Some("Группа крови"), TrackKind::Song),
        ];
        let artists = [q.artist("Кино"), q.artist("Группа крови Tribute")];
        assert_eq!(top(&artists, &tracks, &[]), Some(Top::Track(1)), "{tracks:?} {artists:?}");

        // Single-word song title with 1-char typo ties with artist of the same name -> Track wins.
        let q2 = Query::new("зведа");
        let t2 = [q2.track("Звезда", &["Кино"], None, TrackKind::Song)];
        let a2 = [q2.artist("Звезда")];
        assert_eq!(top(&a2, &t2, &[]), Some(Top::Track(0)), "{t2:?} {a2:?}");

        // Typing ё instead of е matches exact song title at 1.0.
        let q3 = Query::new("звёзда");
        let s3 = q3.track("Звезда", &["Кино"], None, TrackKind::Song);
        assert!((s3 - 1.0).abs() < 1e-6, "{s3}");
    }

    #[test]
    fn remastered_song_with_dash_beats_loose_artist() {
        let q = Query::new("группа крови");
        let tracks = [q.track("Группа крови - Remastered 2019", &["Кино"], None, TrackKind::Song)];
        let artists = [q.artist("Группа крови Tribute Band")];
        assert_eq!(top(&artists, &tracks, &[]), Some(Top::Track(0)), "{tracks:?} {artists:?}");

        // A 1-char typo in an artist name still picks the artist over its tracks.
        let qa = Query::new("radiehead");
        let ta = [qa.track("Creep", &["Radiohead"], None, TrackKind::Song)];
        let aa = [qa.artist("Radiohead")];
        assert_eq!(top(&aa, &ta, &[]), Some(Top::Artist(0)), "{aa:?} {ta:?}");
    }

    #[test]
    fn cyrillic_query_finds_latin_artist_and_tracks_via_transliteration() {
        let q = Query::new("моргенштерн");
        let artists = [
            q.artist("Никита Моргенштерн"),
            q.artist("Morgenstern"),
            q.artist("MORGENSHTERN"),
        ];
        let tracks = [
            q.track("Моргенштерн", &["ERM"], None, TrackKind::Song),
            q.track("Я КОГДА-НИБУДЬ УЙДУ", &["MORGENSHTERN"], None, TrackKind::Song),
            q.track("DINERO", &["MORGENSHTERN"], None, TrackKind::Song),
            q.track("Morgenshtern-RATATATATA", &["Алексей Цубко епт"], None, TrackKind::Video),
        ];
        assert!(artists[2] >= TOP_EXACT_ARTIST, "{artists:?}");
        assert!(artists[2] > artists[0] && artists[2] > artists[1], "{artists:?}");
        assert!(tracks[1] >= 0.75 && tracks[2] >= 0.75, "songs by MORGENSHTERN match strongly: {tracks:?}");
        assert!(tracks[1] > tracks[3], "official song beats stranger video: {tracks:?}");
        assert_eq!(top(&artists, &tracks, &[]), Some(Top::Artist(2)), "{artists:?} {tracks:?}");

        // Transliterated multi-word artist + title.
        let q2 = Query::new("моргенштерн аристократ");
        let t2 = [
            q2.track("Cadillac", &["MORGENSHTERN"], None, TrackKind::Song),
            q2.track("ARISTOCRAT", &["MORGENSHTERN"], None, TrackKind::Song),
        ];
        assert_eq!(top(&[], &t2, &[]), Some(Top::Track(1)), "{t2:?}");
        assert!(t2[1] > t2[0] && t2[1] >= 0.7, "{t2:?}");

        // Latin query finding Cyrillic artist & title.
        let q3 = Query::new("morgenshtern pochemu");
        let s3 = q3.track("ПОЧЕМУ?", &["MORGENSHTERN"], None, TrackKind::Song);
        assert!(s3 >= 0.8, "{s3}");

        let q4 = Query::new("kino");
        assert!(q4.artist("Кино") >= TOP_EXACT_ARTIST);
        assert_eq!(top(&[q4.artist("Кино")], &[q4.track("Группа крови", &["Кино"], None, TrackKind::Song)], &[]), Some(Top::Artist(0)));

        // Multi-word «лед зеппелин» matches Led Zeppelin while 3-char «лед» stays penalized.
        let q5 = Query::new("лед зеппелин");
        assert!(q5.artist("Led Zeppelin") >= TOP_EXACT_ARTIST);
    }

    #[test]
    fn cyrillic_to_latin_transliterates_queries_of_four_or_more_cyrillic_chars() {
        assert_eq!(cyrillic_to_latin("моргенштерн").as_deref(), Some("morgenshtern"));
        assert_eq!(cyrillic_to_latin("кизару").as_deref(), Some("kizaru"));
        assert_eq!(cyrillic_to_latin("майот").as_deref(), Some("mayot"));
        assert_eq!(cyrillic_to_latin("слава марлоу").as_deref(), Some("slava marlou"));
        assert_eq!(cyrillic_to_latin("моргенштерн аристократ").as_deref(), Some("morgenshtern aristokrat"));
        assert_eq!(cyrillic_to_latin("лед"), None);
        assert_eq!(cyrillic_to_latin("лёд"), None);
        assert_eq!(cyrillic_to_latin("daft punk"), None);
    }
}
