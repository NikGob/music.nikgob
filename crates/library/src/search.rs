//! Full-text search over tracks, releases, artists and playlists (FTS5),
//! augmented with RU↔EN keyboard-layout swap, Cyrillic↔Latin transliteration,
//! infix substring matching, and typo-tolerant fuzzy fallback.
//!
//! Behaviour (all covered by tests):
//! * case-insensitive for every script (`Кино` finds `кино`);
//! * `ё` and `е` are interchangeable in both the index and the query
//!   (`звёзд` finds `Звезда`, `звезд` finds `Звёзды`); the index text is folded
//!   in SQL by the triggers, the query is folded here;
//! * Latin diacritics are removed (`beyonce` finds `Beyoncé`) by the tokenizer
//!   (`unicode61 remove_diacritics 2`);
//! * every query word is a prefix match and all words must match
//!   (`pink fl` finds `Pink Floyd`); punctuation in the query is ignored, so FTS
//!   syntax characters can never cause an error;
//! * when strict FTS5 prefix hits are sparse or empty, falls back to QWERTY
//!   RU↔EN layout correction (`rbyj` → `кино`), Cyrillic↔Latin transliteration
//!   (`kino` → `кино`), infix substring, and Damerau-Levenshtein typo matching
//!   (`radiehead` → `Radiohead`, `виктр цой` → `Виктор Цой`).

use std::collections::HashSet;

use rusqlite::{Connection, params};

use crate::catalog::{
    ARTIST_ROW_SELECT, RELEASE_ROW_SELECT_ALL, TRACK_ROW_SELECT, artist_row, release_row, track_row,
};
use crate::db::Library;
use crate::error::Result;
use crate::playlists::{PLAYLIST_SUMMARY_SELECT, playlist_summary};
use crate::types::SearchResults;
use crate::util::fold;

/// Most words of a query that are used.
const MAX_TERMS: usize = 8;
/// Cap on rows scanned during fuzzy fallback so huge libraries stay snappy.
const FUZZY_SCAN_CAP: u32 = 4_000;

/// Turns user input into an FTS5 MATCH expression: `"звезд"* "кино"*`.
/// `None` when the input has no searchable words.
pub fn match_expression(query: &str) -> Option<String> {
    let terms: Vec<String> = query_terms(query)
        .into_iter()
        .map(|t| format!("\"{t}\"*"))
        .collect();
    if terms.is_empty() {
        None
    } else {
        Some(terms.join(" "))
    }
}

fn query_terms(query: &str) -> Vec<String> {
    fold(query)
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .take(MAX_TERMS)
        .map(str::to_owned)
        .collect()
}

/// Swaps Latin QWERTY ↔ Russian ЙЦУКЕН characters for wrong-keyboard-layout queries.
pub fn qwerty_swap(query: &str) -> Option<String> {
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`";
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбюё";
    let en: Vec<char> = EN.chars().collect();
    let ru: Vec<char> = RU.chars().collect();
    let mut out = String::with_capacity(query.len());
    let mut changed = false;
    for ch in query.to_lowercase().chars() {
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

/// Generates phonetic Cyrillic ↔ Latin transliteration variants when the query
/// is predominantly one script.
pub fn transliterate_variants(query: &str) -> Vec<String> {
    let lower = fold(query);
    let has_cyr = lower.chars().any(|c| ('а'..='я').contains(&c));
    let has_lat = lower.chars().any(|c| c.is_ascii_alphabetic());
    let mut out = Vec::new();
    if has_cyr && !has_lat {
        let lat = cyr_to_lat(&lower);
        if lat != lower {
            out.push(lat);
        }
    } else if has_lat && !has_cyr {
        let cyr = lat_to_cyr(&lower);
        if cyr != lower {
            out.push(cyr);
        }
    }
    out
}

fn cyr_to_lat(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for ch in s.chars() {
        match ch {
            'а' => out.push('a'),
            'б' => out.push('b'),
            'в' => out.push('v'),
            'г' => out.push('g'),
            'д' => out.push('d'),
            'е' => out.push('e'),
            'ж' => out.push_str("zh"),
            'з' => out.push('z'),
            'и' => out.push('i'),
            'й' => out.push('y'),
            'к' => out.push('k'),
            'л' => out.push('l'),
            'м' => out.push('m'),
            'н' => out.push('n'),
            'о' => out.push('o'),
            'п' => out.push('p'),
            'р' => out.push('r'),
            'с' => out.push('s'),
            'т' => out.push('t'),
            'у' => out.push('u'),
            'ф' => out.push('f'),
            'х' => out.push_str("kh"),
            'ц' => out.push_str("ts"),
            'ч' => out.push_str("ch"),
            'ш' => out.push_str("sh"),
            'щ' => out.push_str("shch"),
            'ы' => out.push('y'),
            'э' => out.push('e'),
            'ю' => out.push_str("yu"),
            'я' => out.push_str("ya"),
            'ъ' | 'ь' => {}
            other => out.push(other),
        }
    }
    out
}

fn lat_to_cyr(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() * 2);
    let mut i = 0;
    while i < chars.len() {
        let rem = &chars[i..];
        if rem.len() >= 4 && rem[..4] == ['s', 'h', 'c', 'h'] {
            out.push('щ');
            i += 4;
            continue;
        }
        if rem.len() >= 2 {
            let dig = match (rem[0], rem[1]) {
                ('z', 'h') => Some('ж'),
                ('k', 'h') => Some('х'),
                ('t', 's') => Some('ц'),
                ('c', 'h') => Some('ч'),
                ('s', 'h') => Some('ш'),
                ('y', 'u') | ('j', 'u') => Some('ю'),
                ('y', 'a') | ('j', 'a') => Some('я'),
                ('y', 'o') | ('j', 'o') => Some('е'),
                _ => None,
            };
            if let Some(c) = dig {
                out.push(c);
                i += 2;
                continue;
            }
        }
        let ch = match chars[i] {
            'a' => 'а',
            'b' => 'б',
            'c' => 'к',
            'd' => 'д',
            'e' => 'е',
            'f' => 'ф',
            'g' => 'г',
            'h' => 'х',
            'i' => 'и',
            'j' => 'й',
            'k' => 'к',
            'l' => 'л',
            'm' => 'м',
            'n' => 'н',
            'o' => 'о',
            'p' => 'п',
            'q' => 'к',
            'r' => 'р',
            's' => 'с',
            't' => 'т',
            'u' => 'у',
            'v' | 'w' => 'в',
            'x' => 'к',
            'y' => 'й',
            'z' => 'з',
            other => other,
        };
        out.push(ch);
        i += 1;
    }
    out
}

fn damerau_levenshtein(d: &mut Vec<usize>, a: &[char], b: &[char]) -> usize {
    let (n, m) = (a.len(), b.len());
    if n == 0 {
        return m;
    }
    if m == 0 {
        return n;
    }
    let width = m + 1;
    d.resize(width * (n + 1), 0);
    for (i, row) in d.chunks_exact_mut(width).enumerate() {
        row[0] = i;
    }
    for (j, cell) in d[..width].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=n {
        for j in 1..=m {
            let cost = usize::from(a[i - 1] != b[j - 1]);
            let mut best = (d[(i - 1) * width + j] + 1).min(d[i * width + (j - 1)] + 1).min(d[(i - 1) * width + (j - 1)] + cost);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                best = best.min(d[(i - 2) * width + (j - 2)] + 1);
            }
            d[i * width + j] = best;
        }
    }
    d[n * width + m]
}

/// Scores how well a single query term matches any word in `words`.
fn match_term(scratch: &mut Vec<usize>, q: &[char], words: &[Vec<char>]) -> u32 {
    let q_len = q.len();
    let max_dist = if q_len >= 8 { 2 } else if q_len >= 4 { 1 } else { 0 };
    let mut best = 0u32;
    for w in words {
        if w.as_slice() == q {
            return 100;
        }
        if w.starts_with(q) {
            best = best.max(85);
            continue;
        }
        // Whole-word typo beats random infix matches. For 4-letter words,
        // require the same leading character so distinct short words
        // (e.g. «иога» vs «йога») do not falsely collide.
        if max_dist > 0 && w.len().abs_diff(q_len) <= max_dist && (q_len >= 5 || w.first() == q.first()) {
            let d = damerau_levenshtein(scratch, q, w);
            if d <= max_dist {
                best = best.max(if d == 1 { 72 } else { 52 });
                continue;
            }
        }
        if q_len >= 3 && w.windows(q_len).any(|win| win == q) {
            best = best.max(60);
            continue;
        }
        if q_len >= 5 && w.len() > q_len {
            let d = damerau_levenshtein(scratch, q, &w[..q_len]).min(damerau_levenshtein(scratch, q, &w[..(q_len + 1).min(w.len())]));
            if d <= 1 {
                best = best.max(48);
            }
        }
    }
    if best == 0 && words.len() >= 2 && q_len >= 6 {
        for pair in words.windows(2) {
            let joined: Vec<char> = pair[0].iter().chain(&pair[1]).copied().collect();
            if joined.as_slice() == q {
                return 75;
            }
            if joined.len().abs_diff(q_len) <= 1 && damerau_levenshtein(scratch, q, &joined) <= 1 {
                best = best.max(58);
            }
        }
    }
    best
}

/// Scores how well `haystack` matches all `terms` (substring, prefix, or typo).
/// Returns `None` if any term fails to match.
fn fuzzy_score(scratch: &mut Vec<usize>, haystack: &str, terms: &[Vec<char>]) -> Option<u32> {
    let folded = fold(haystack);
    let words: Vec<Vec<char>> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.chars().collect())
        .collect();
    if words.is_empty() || terms.is_empty() {
        return None;
    }
    let mut total = 0u32;
    let mut matched_all = true;
    for q in terms {
        let best = match_term(scratch, q, &words);
        if best == 0 {
            matched_all = false;
            break;
        }
        total += best;
    }
    if matched_all {
        return Some(total);
    }
    if terms.len() >= 2 {
        let joined: Vec<char> = terms.iter().flat_map(|t| t.iter().copied()).collect();
        if joined.len() >= 5 {
            let sc = match_term(scratch, &joined, &words);
            if sc > 0 {
                return Some(sc.saturating_sub(10));
            }
        }
    }
    None
}

fn compact_bonus(text: &str, terms_len: usize) -> u32 {
    let count = fold(text).split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).count();
    if count == terms_len { 30 } else { 0 }
}

/// Field-weighted fuzzy score for a track: title matches outweigh artist and album.
fn fuzzy_track_score(scratch: &mut Vec<usize>, title: &str, artist: &str, album: &str, terms: &[Vec<char>]) -> Option<u32> {
    let mut best = fuzzy_score(scratch, title, terms).map(|s| s * 3 + compact_bonus(title, terms.len()));
    if let Some(s) = fuzzy_score(scratch, artist, terms) {
        best = best.max(Some(s * 2));
    }
    if !album.is_empty() && let Some(s) = fuzzy_score(scratch, album, terms) {
        best = best.max(Some(s));
    }
    if terms.len() >= 2 {
        let hay = format!("{title} {artist} {album}");
        if let Some(s) = fuzzy_score(scratch, &hay, terms) {
            best = best.max(Some(s * 2 + 20));
        }
    }
    best
}

fn fuzzy_release_score(scratch: &mut Vec<usize>, title: &str, artist: &str, terms: &[Vec<char>]) -> Option<u32> {
    let mut best = fuzzy_score(scratch, title, terms).map(|s| s * 3 + compact_bonus(title, terms.len()));
    if let Some(s) = fuzzy_score(scratch, artist, terms) {
        best = best.max(Some(s * 2));
    }
    if terms.len() >= 2 {
        let hay = format!("{title} {artist}");
        if let Some(s) = fuzzy_score(scratch, &hay, terms) {
            best = best.max(Some(s * 2 + 20));
        }
    }
    best
}

fn fuzzy_artist_score(scratch: &mut Vec<usize>, name: &str, sort_name: &str, terms: &[Vec<char>]) -> Option<u32> {
    let mut best = fuzzy_score(scratch, name, terms).map(|s| s * 3 + compact_bonus(name, terms.len()));
    if !sort_name.is_empty() && let Some(s) = fuzzy_score(scratch, sort_name, terms) {
        best = best.max(Some(s * 2));
    }
    best
}

fn search_fts(c: &Connection, expr: &str, limit: u32) -> rusqlite::Result<SearchResults> {
    search_fts_masked(c, expr, limit, true, true, true, true)
}

fn search_fts_masked(
    c: &Connection,
    expr: &str,
    limit: u32,
    want_tracks: bool,
    want_releases: bool,
    want_artists: bool,
    want_playlists: bool,
) -> rusqlite::Result<SearchResults> {
    let tracks = if want_tracks {
        let mut stmt = c.prepare_cached(&format!(
            "{TRACK_ROW_SELECT} JOIN track_fts ON track_fts.rowid = t.seq
              WHERE track_fts MATCH ?1 AND t.deleted_at IS NULL AND t.in_library = 1
                AND t.id NOT IN (SELECT track_id FROM recording_spare)
              ORDER BY bm25(track_fts, 8.0, 4.0, 2.0), t.has_local DESC, t.seq LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![expr, limit], track_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let releases = if want_releases {
        let mut stmt = c.prepare_cached(&format!(
            "WITH hits AS MATERIALIZED (
                 SELECT rv.seq, bm25(release_fts, 8.0, 4.0) AS score
                   FROM release_fts JOIN release rv ON rv.seq = release_fts.rowid
                  WHERE release_fts MATCH ?1 AND {visible}
                  ORDER BY score, rv.seq LIMIT ?2
             )
             {RELEASE_ROW_SELECT_ALL} JOIN hits ON hits.seq = r.seq ORDER BY hits.score, r.seq",
            visible = crate::catalog::RELEASE_VISIBLE
        ))?;
        let rows = stmt.query_map(params![expr, limit], release_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let artists = if want_artists {
        let mut stmt = c.prepare_cached(&format!(
            "{ARTIST_ROW_SELECT} JOIN artist_fts ON artist_fts.rowid = a.seq
              WHERE artist_fts MATCH ?1
              ORDER BY bm25(artist_fts, 8.0, 2.0), a.seq LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![expr, limit], artist_row)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    let playlists = if want_playlists {
        let mut stmt = c.prepare_cached(&format!(
            "{PLAYLIST_SUMMARY_SELECT} JOIN playlist_fts ON playlist_fts.rowid = p.seq
              WHERE playlist_fts MATCH ?1 AND p.deleted = 0
              ORDER BY bm25(playlist_fts), p.seq LIMIT ?2"
        ))?;
        let rows = stmt.query_map(params![expr, limit], playlist_summary)?;
        rows.collect::<rusqlite::Result<Vec<_>>>()?
    } else {
        Vec::new()
    };
    Ok(SearchResults { tracks, releases, artists, playlists })
}

fn merge_results_masked(
    dst: &mut SearchResults,
    src: SearchResults,
    limit: usize,
    fill_tracks: bool,
    fill_releases: bool,
    fill_artists: bool,
    fill_playlists: bool,
) {
    if fill_tracks {
        let mut seen_t: HashSet<_> = dst.tracks.iter().map(|t| t.id).collect();
        for t in src.tracks {
            if dst.tracks.len() >= limit {
                break;
            }
            if seen_t.insert(t.id) {
                dst.tracks.push(t);
            }
        }
    }
    if fill_releases {
        let mut seen_r: HashSet<_> = dst.releases.iter().map(|r| r.release.id).collect();
        for r in src.releases {
            if dst.releases.len() >= limit {
                break;
            }
            if seen_r.insert(r.release.id) {
                dst.releases.push(r);
            }
        }
    }
    if fill_artists {
        let mut seen_a: HashSet<_> = dst.artists.iter().map(|a| a.artist.id).collect();
        for a in src.artists {
            if dst.artists.len() >= limit {
                break;
            }
            if seen_a.insert(a.artist.id) {
                dst.artists.push(a);
            }
        }
    }
    if fill_playlists {
        let mut seen_p: HashSet<_> = dst.playlists.iter().map(|p| p.id).collect();
        for p in src.playlists {
            if dst.playlists.len() >= limit {
                break;
            }
            if seen_p.insert(p.id) {
                dst.playlists.push(p);
            }
        }
    }
}

/// Keep scan order on tied scores. The JSON array joins the winning integer
/// primary keys back to their full rows in rank order, in the same snapshot.
fn fuzzy_rows<T>(
    c: &Connection,
    scan: &str,
    select: &str,
    seq: &str,
    limit: usize,
    mut score: impl FnMut(&str, &str, &str) -> Option<u32>,
    hydrate: fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> rusqlite::Result<Vec<T>> {
    let mut stmt = c.prepare_cached(scan)?;
    let mut rows = stmt.query([FUZZY_SCAN_CAP])?;
    let mut scored = Vec::new();
    while let Some(row) = rows.next()? {
        let a: String = row.get(1)?;
        let b: String = row.get(2)?;
        let d: String = row.get(3)?;
        if let Some(points) = score(&a, &b, &d) {
            scored.push((std::cmp::Reverse(points), row.get::<_, i64>(0)?));
        }
    }
    scored.sort_by_key(|x| x.0);
    let ids: Vec<_> = scored.into_iter().take(limit).map(|x| x.1).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut stmt = c.prepare_cached(&format!(
        "{select} JOIN json_each(?1) winners ON {seq} = winners.value ORDER BY winners.key"
    ))?;
    let list = serde_json::to_string(&ids).expect("integer sequence numbers");
    stmt.query_map([list], hydrate)?.collect()
}

fn fuzzy_fill(c: &Connection, variant_terms: &[Vec<Vec<char>>], dst: &mut SearchResults, limit: usize) -> rusqlite::Result<()> {
    let mut scratch = Vec::new();
    let best_of = |score: &mut dyn FnMut(&[Vec<char>]) -> Option<u32>| {
        variant_terms.iter().enumerate()
            .filter_map(|(i, terms)| score(terms).map(|s| s.saturating_sub(if i == 0 { 0 } else { 15 })))
            .max()
    };
    if dst.tracks.is_empty() {
        dst.tracks = fuzzy_rows(c,
            "SELECT t.seq, t.title, t.artist_display, coalesce(r.title, '')
               FROM track t LEFT JOIN release r ON r.id = t.release_id
              WHERE t.deleted_at IS NULL AND t.in_library = 1
                AND t.id NOT IN (SELECT track_id FROM recording_spare)
              ORDER BY t.has_local DESC, t.seq LIMIT ?1",
            TRACK_ROW_SELECT, "t.seq", limit,
            |title, artist, album| best_of(&mut |terms| fuzzy_track_score(&mut scratch, title, artist, album, terms)),
            track_row,
        )?;
    }
    if dst.releases.is_empty() {
        dst.releases = fuzzy_rows(c,
            &format!("SELECT rv.seq, rv.title, rv.artist_display, '' FROM release rv WHERE {} ORDER BY rv.seq LIMIT ?1",
                     crate::catalog::RELEASE_VISIBLE),
            RELEASE_ROW_SELECT_ALL, "r.seq", limit,
            |title, artist, _| best_of(&mut |terms| fuzzy_release_score(&mut scratch, title, artist, terms)),
            release_row,
        )?;
    }
    if dst.artists.is_empty() {
        dst.artists = fuzzy_rows(c,
            &format!("SELECT av.seq, av.name, av.sort_name, '' FROM artist av WHERE {} ORDER BY av.seq LIMIT ?1",
                     crate::catalog::ARTIST_VISIBLE),
            ARTIST_ROW_SELECT, "a.seq", limit,
            |name, sort, _| best_of(&mut |terms| fuzzy_artist_score(&mut scratch, name, sort, terms)),
            artist_row,
        )?;
    }
    if dst.playlists.is_empty() && dst.tracks.is_empty() && dst.releases.is_empty() && dst.artists.is_empty() {
        dst.playlists = fuzzy_rows(c,
            "SELECT seq, name, '', '' FROM playlist WHERE deleted = 0 ORDER BY seq LIMIT ?1",
            PLAYLIST_SUMMARY_SELECT, "p.seq", limit,
            |name, _, _| best_of(&mut |terms| fuzzy_score(&mut scratch, name, terms)),
            playlist_summary,
        )?;
    }
    Ok(())
}

impl Library {
    /// How many tracks match `query` in all (the tracks [`Self::search`]
    /// would page through), using the exact same variant & fuzzy semantics
    /// without artificial truncation.
    pub fn search_track_count(&self, query: &str) -> Result<u32> {
        let Some(expr) = match_expression(query) else {
            return Ok(0);
        };
        self.read(|c| {
            let primary: u32 = c.query_row(
                "SELECT COUNT(*) FROM track t JOIN track_fts ON track_fts.rowid = t.seq
                  WHERE track_fts MATCH ?1 AND t.deleted_at IS NULL AND t.in_library = 1
                    AND t.id NOT IN (SELECT track_id FROM recording_spare)",
                [&expr],
                |r| r.get(0),
            )?;
            if primary > 0 {
                return Ok(primary);
            }

            let mut variants: Vec<String> = Vec::new();
            if let Some(swapped) = qwerty_swap(query) {
                variants.push(swapped);
            }
            variants.extend(transliterate_variants(query));

            let mut matched_seqs: HashSet<i64> = HashSet::new();
            for v in &variants {
                if let Some(vexpr) = match_expression(v)
                    && vexpr != expr
                {
                    let mut stmt = c.prepare_cached(
                        "SELECT t.seq FROM track t JOIN track_fts ON track_fts.rowid = t.seq
                          WHERE track_fts MATCH ?1 AND t.deleted_at IS NULL AND t.in_library = 1
                            AND t.id NOT IN (SELECT track_id FROM recording_spare)",
                    )?;
                    for row in stmt.query_map([&vexpr], |r| r.get::<_, i64>(0))? {
                        matched_seqs.insert(row?);
                    }
                }
            }
            if !matched_seqs.is_empty() {
                return Ok(matched_seqs.len() as u32);
            }

            let primary_terms = query_terms(query);
            let char_len: usize = primary_terms.iter().map(|t| t.chars().count()).sum();
            if char_len < 3 {
                return Ok(0);
            }
            let mut term_sets: Vec<Vec<Vec<char>>> = Vec::new();
            term_sets.push(primary_terms.iter().map(|t| t.chars().collect()).collect());
            for v in &variants {
                let vt: Vec<Vec<char>> = query_terms(v).into_iter().map(|t| t.chars().collect()).collect();
                if !vt.is_empty() && !term_sets.contains(&vt) {
                    term_sets.push(vt);
                }
            }
            let mut stmt = c.prepare_cached(
                "SELECT t.title, t.artist_display, coalesce(r.title, '')
                   FROM track t LEFT JOIN release r ON r.id = t.release_id
                  WHERE t.deleted_at IS NULL AND t.in_library = 1
                    AND t.id NOT IN (SELECT track_id FROM recording_spare)
                  ORDER BY t.has_local DESC, t.seq LIMIT ?1",
            )?;
            let mut count = 0u32;
            let scratch = &mut Vec::new();
            for row in stmt.query_map([FUZZY_SCAN_CAP], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
            })? {
                let (title, artist, album) = row?;
                if term_sets.iter().any(|terms| fuzzy_track_score(scratch, &title, &artist, &album, terms).is_some()) {
                    count = count.saturating_add(1);
                }
            }
            Ok(count)
        })
    }

    /// Searches everything; each category returns at most `limit` best matches.
    pub fn search(&self, query: &str, limit: u32) -> Result<SearchResults> {
        let Some(expr) = match_expression(query) else {
            return Ok(SearchResults::default());
        };
        let lim = limit as usize;
        self.read(|c| {
            let mut out = search_fts(c, &expr, limit)?;
            let no_primary = out.tracks.is_empty() && out.releases.is_empty() && out.artists.is_empty();

            // Only run layout-swap / transliteration / fuzzy fallback when strict
            // FTS5 found zero primary music hits (tracks, releases, artists).
            // This avoids scanning thousands of rows for empty secondary buckets
            // (like playlists or artists when typing a song title) on every keystroke,
            // while still rescuing mistyped queries even if a playlist happened to match.
            if no_primary {
                let fill_p = out.playlists.is_empty();
                let mut variants: Vec<String> = Vec::new();
                if let Some(swapped) = qwerty_swap(query) {
                    variants.push(swapped);
                }
                variants.extend(transliterate_variants(query));
                for v in &variants {
                    if let Some(vexpr) = match_expression(v)
                        && vexpr != expr
                    {
                        let extra = search_fts_masked(c, &vexpr, limit, true, true, true, fill_p)?;
                        merge_results_masked(&mut out, extra, lim, true, true, true, fill_p);
                    }
                }

                let primary_terms = query_terms(query);
                let char_len: usize = primary_terms.iter().map(|t| t.chars().count()).sum();
                let still_no_primary = out.tracks.is_empty() && out.releases.is_empty() && out.artists.is_empty();
                if char_len >= 3 && still_no_primary {
                    let mut term_sets: Vec<Vec<Vec<char>>> = Vec::new();
                    term_sets.push(primary_terms.iter().map(|t| t.chars().collect()).collect());
                    for v in &variants {
                        let vt: Vec<Vec<char>> = query_terms(v).into_iter().map(|t| t.chars().collect()).collect();
                        if !vt.is_empty() && !term_sets.contains(&vt) {
                            term_sets.push(vt);
                        }
                    }
                    fuzzy_fill(c, &term_sets, &mut out, lim)?;
                }
            }

            Ok(out)
        })
    }

    /// Rebuilds all FTS tables from the base tables (repair after manual edits).
    pub fn rebuild_search_index(&self) -> Result<()> {
        self.write(|tx| {
            tx.execute_batch(
                "DELETE FROM track_fts; DELETE FROM release_fts;
                 DELETE FROM artist_fts; DELETE FROM playlist_fts;
                 INSERT INTO track_fts(rowid, title, artist, album)
                   SELECT t.seq,
                          replace(replace(t.title || coalesce(' ' || (SELECT group_concat(title, ' ')
                                      FROM track_alias WHERE track_id = t.id), ''), 'ё', 'е'), 'Ё', 'Е'),
                          replace(replace(t.artist_display || coalesce(' ' || (SELECT group_concat(al.name, ' ')
                                      FROM track_artist ta JOIN artist_alias al ON al.artist_id = ta.artist_id
                                     WHERE ta.track_id = t.id), ''), 'ё', 'е'), 'Ё', 'Е'),
                          replace(replace(coalesce(r.title, ''), 'ё', 'е'), 'Ё', 'Е')
                     FROM track t LEFT JOIN release r ON r.id = t.release_id;
                 INSERT INTO release_fts(rowid, title, artist)
                   SELECT seq, replace(replace(title, 'ё', 'е'), 'Ё', 'Е'),
                          replace(replace(artist_display, 'ё', 'е'), 'Ё', 'Е')
                     FROM release;
                 INSERT INTO artist_fts(rowid, name, alt)
                   SELECT seq, replace(replace(name, 'ё', 'е'), 'Ё', 'Е'),
                          replace(replace(sort_name, 'ё', 'е'), 'Ё', 'Е')
                     FROM artist;
                 INSERT INTO playlist_fts(rowid, name)
                   SELECT seq, replace(replace(name, 'ё', 'е'), 'Ё', 'Е')
                     FROM playlist WHERE deleted = 0;",
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qwerty_and_translit_helpers_cover_common_mistakes() {
        assert_eq!(qwerty_swap("rbyj").as_deref(), Some("кино"));
        assert_eq!(qwerty_swap("зштл").as_deref(), Some("pink"));
        assert!(transliterate_variants("kino").iter().any(|v| v == "кино"));
        assert!(transliterate_variants("кино").iter().any(|v| v == "kino"));
    }

    #[test]
    fn fuzzy_score_matches_typos_and_substrings() {
        let typo: Vec<Vec<char>> = query_terms("radiehead").into_iter().map(|t| t.chars().collect()).collect();
        assert!(fuzzy_score(&mut Vec::new(), "Radiohead - Creep", &typo).is_some());

        let ru_typo: Vec<Vec<char>> = query_terms("виктр цой").into_iter().map(|t| t.chars().collect()).collect();
        assert!(fuzzy_score(&mut Vec::new(), "Виктор Цой", &ru_typo).is_some());

        let infix: Vec<Vec<char>> = query_terms("floyd").into_iter().map(|t| t.chars().collect()).collect();
        assert!(fuzzy_score(&mut Vec::new(), "PinkFloyd", &infix).is_some());
    }

    #[test]
    fn strict_playlist_hit_does_not_suppress_fallback_for_tracks_and_artists() {
        use nikgob_core::model::{Artist, ArtistCredit, Track};

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let t = Track::new("Группа крови", ArtistCredit::single("Кино", Some(a.id)));
        lib.upsert_track(&t).unwrap();
        // A playlist literally named like the mistyped QWERTY query "rbyj".
        lib.create_playlist("rbyj mix").unwrap();

        let res = lib.search("rbyj", 20).unwrap();
        assert_eq!(res.playlists.len(), 1, "strict playlist match stays");
        assert_eq!(res.artists.len(), 1, "artist fallback must still find Кино");
        assert_eq!(res.tracks.len(), 1, "track fallback must still find Группа крови");
    }

    #[test]
    fn search_track_count_does_not_cap_corrected_fts_at_200() {
        use nikgob_core::model::{Artist, ArtistCredit, Track};

        let lib = Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        for i in 0..205 {
            let t = Track::new(format!("Песня {i}"), ArtistCredit::single("Кино", Some(a.id)));
            lib.upsert_track(&t).unwrap();
        }
        // Query in wrong keyboard layout ("rbyj" -> "кино"): 205 matching tracks!
        assert_eq!(lib.search_track_count("rbyj").unwrap(), 205);
    }

    #[test]
    fn yo_ye_and_single_letter_typos_find_expected_track_first() {
        use nikgob_core::model::{Artist, ArtistCredit, Track};

        let lib = Library::open_in_memory().unwrap();
        let kino = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let other = lib.upsert_artist(&Artist::new("Звезда")).unwrap();
        lib.upsert_track(&Track::new("Звезда по имени Солнце", ArtistCredit::single("Кино", Some(kino.id)))).unwrap();
        lib.upsert_track(&Track::new("Звёзды", ArtistCredit::single("Кино", Some(kino.id)))).unwrap();
        lib.upsert_track(&Track::new("Другая песня", ArtistCredit::single("Звезда", Some(other.id)))).unwrap();
        lib.upsert_track(&Track::new("Группа крови", ArtistCredit::single("Кино", Some(kino.id)))).unwrap();

        // ё ↔ е equivalence in both directions.
        let with_yo = lib.search("звёзда", 10).unwrap();
        assert!(with_yo.tracks.iter().any(|t| t.title == "Звезда по имени Солнце"));
        let with_ye = lib.search("звезды", 10).unwrap();
        assert!(with_ye.tracks.iter().any(|t| t.title == "Звёзды"));

        // 1-char typo in song title ranks the matching song title above an artist-only match.
        let typo = lib.search("зведа", 10).unwrap();
        assert!(!typo.tracks.is_empty());
        assert_eq!(typo.tracks[0].title, "Звезда по имени Солнце");

        // 1-char typo in multi-word song title and missing space.
        assert_eq!(lib.search("група крови", 10).unwrap().tracks[0].title, "Группа крови");
        assert_eq!(lib.search("группакрови", 10).unwrap().tracks[0].title, "Группа крови");

        // 1-char typo in 4-letter word with same first character.
        assert_eq!(lib.search("кипо", 10).unwrap().artists[0].artist.name, "Кино");
    }

    #[test]
    fn primary_strict_hit_skips_unrelated_playlist_fuzzy_scan() {
        use nikgob_core::model::{Artist, ArtistCredit, Track};

        let lib = Library::open_in_memory().unwrap();
        let kino = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        lib.upsert_track(&Track::new("Звезда", ArtistCredit::single("Кино", Some(kino.id)))).unwrap();
        // Playlist with 1-char difference from query; should not be fuzzy-pulled
        // when primary strict FTS already matched tracks.
        lib.create_playlist("Звездв").unwrap();

        let res = lib.search("звезда", 10).unwrap();
        assert_eq!(res.tracks.len(), 1);
        assert!(res.playlists.is_empty(), "primary hit should skip secondary playlist fuzzy scan");
    }
}
