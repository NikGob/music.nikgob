//! Lyrics cache: what LRCLIB answered for a track, including "nothing found".

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use nikgob_core::model::{TrackId, UnixMs};
use rusqlite::types::{Type, Value as SqlValue, ValueRef};
use rusqlite::{OptionalExtension, params};

/// Magic prefix for zlib-compressed `lyrics_align.body` BLOB values.
const ALIGN_ZLIB_MAGIC: &[u8; 4] = b"NKZ1";
/// Upper bound on decompressed `lyrics_align.body` payload (16 MiB) to guard
/// against corrupted or maliciously crafted compressed blobs.
const MAX_ALIGN_BODY_BYTES: u64 = 16 * 1024 * 1024;

fn encode_align_body(body: Option<&str>) -> SqlValue {
    let Some(text) = body else {
        return SqlValue::Null;
    };
    let mut buf = Vec::with_capacity(ALIGN_ZLIB_MAGIC.len() + text.len() / 4);
    buf.extend_from_slice(ALIGN_ZLIB_MAGIC);
    let mut enc = ZlibEncoder::new(buf, Compression::default());
    if enc.write_all(text.as_bytes()).is_ok()
        && let Ok(compressed) = enc.finish()
        && compressed.len() < text.len()
    {
        return SqlValue::Blob(compressed);
    }
    SqlValue::Text(text.to_owned())
}

fn decompress_zlib_bounded(payload: &[u8]) -> std::io::Result<String> {
    let mut out = Vec::new();
    let mut decoder = ZlibDecoder::new(payload).take(MAX_ALIGN_BODY_BYTES + 1);
    decoder.read_to_end(&mut out)?;
    if out.len() as u64 > MAX_ALIGN_BODY_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "lyrics_align.body exceeds maximum decompressed size",
        ));
    }
    String::from_utf8(out).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

fn decode_align_body(val: ValueRef<'_>) -> rusqlite::Result<Option<String>> {
    match val {
        ValueRef::Null => Ok(None),
        ValueRef::Text(bytes) => String::from_utf8(bytes.to_vec())
            .map(Some)
            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(6, Type::Text, Box::new(e))),
        ValueRef::Blob(bytes) => {
            if let Some(payload) = bytes.strip_prefix(ALIGN_ZLIB_MAGIC) {
                decompress_zlib_bounded(payload)
                    .map(Some)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(6, Type::Blob, Box::new(e)))
            } else if bytes.starts_with(&[0x78]) {
                decompress_zlib_bounded(bytes)
                    .map(Some)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(6, Type::Blob, Box::new(e)))
            } else {
                String::from_utf8(bytes.to_vec())
                    .map(Some)
                    .map_err(|e| rusqlite::Error::FromSqlConversionFailure(6, Type::Blob, Box::new(e)))
            }
        }
        other => Err(rusqlite::Error::InvalidColumnType(6, "body".into(), other.data_type())),
    }
}

use crate::db::Library;
use crate::error::Result;
use crate::util::{get_id, now_ms};

/// One cached lookup.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StoredLyrics {
    /// Raw LRC text.
    pub synced: Option<String>,
    pub plain: Option<String>,
    pub instrumental: bool,
    pub fetched_at: UnixMs,
}

impl StoredLyrics {
    /// The lookup found nothing (a "not found" marker).
    pub fn is_miss(&self) -> bool {
        self.synced.is_none() && self.plain.is_none() && !self.instrumental
    }
}

/// What the player made of one text against the recording (`lyrics_align`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AlignedLyrics {
    pub source: String,
    pub text_hash: String,
    pub fit: f32,
    /// `none` | `fits` | `shifted` | `elsewhere`.
    pub timing: String,
    pub offset_ms: i64,
    pub covered: f32,
    /// JSON lines with the made word timing (kept for a text that does not
    /// fit too, when the user keeps them: see [`Self::fits`]).
    pub body: Option<String>,
    pub made_by: String,
    pub made_at: UnixMs,
    pub saved: bool,
    /// The text is this recording's: its timing is shown.
    pub fits: bool,
}

/// How far the background alignment pass is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AlignCounts {
    pub done: u32,
    pub total: u32,
}

/// One track whose stored lyrics match a searched phrase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LyricsPhraseHit {
    pub track_id: TrackId,
    /// Human-readable matching excerpt around the phrase.
    pub snippet: String,
    /// Where the lyrics came from (`lyrics` or a `lyrics_text` source key).
    pub source: String,
}

/// Case-folds text (`ё` → `е`) and collapses non-alphanumeric runs to single spaces.
fn fold_phrase(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut sep = true;
    for c in s.chars().flat_map(char::to_lowercase) {
        let c = if c == 'ё' { 'е' } else { c };
        if c.is_alphanumeric() {
            out.push(c);
            sep = false;
        } else if !sep {
            out.push(' ');
            sep = true;
        }
    }
    out.trim().to_owned()
}

/// Strips LRC timestamp prefixes (`[01:23.45]`, `<01:23.45>`) and XML/TTML tags
/// from one lyrics line, returning clean display text.
fn clean_lyrics_line(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '[' {
            let mut inner = String::new();
            let mut closed = false;
            for ch in chars.by_ref() {
                if ch == ']' {
                    closed = true;
                    break;
                }
                inner.push(ch);
            }
            // Keep bracketed section markers only if they are not LRC timestamps/metadata.
            let is_ts = inner.contains(':')
                && inner
                    .chars()
                    .all(|x| x.is_ascii_digit() || matches!(x, ':' | '.' | '-' | ' '));
            let is_meta = inner.contains(':')
                && inner
                    .split_once(':')
                    .is_some_and(|(k, _)| matches!(k, "ar" | "ti" | "al" | "au" | "by" | "length" | "offset" | "re" | "ve"));
            if closed && !is_ts && !is_meta {
                out.push('[');
                out.push_str(&inner);
                out.push(']');
            }
        } else if c == '<' {
            for ch in chars.by_ref() {
                if ch == '>' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Extracts plain searchable lyrics lines from a `lyrics_text.body` payload.
///
/// `lyrics_text.body` is normally serialized JSON (either an array of line
/// objects `[{"text": "..."}]` or an object `{"lines": [{"text": "..."}], "plain": "..."}`).
/// Scanning the raw JSON would match JSON keys/booleans and return truncated
/// JSON snippets; non-JSON text falls back to `raw` as-is.
fn lyrics_text_searchable(raw: &str) -> std::borrow::Cow<'_, str> {
    let trimmed = raw.trim();
    if !trimmed.starts_with('[') && !trimmed.starts_with('{') {
        return std::borrow::Cow::Borrowed(raw);
    }
    let Ok(val) = serde_json::from_str::<serde_json::Value>(trimmed) else {
        return std::borrow::Cow::Borrowed(raw);
    };
    let mut lines = Vec::new();
    let collect_arr = |arr: &[serde_json::Value], out: &mut Vec<String>| {
        for item in arr {
            if let Some(text) = item.get("text").and_then(|v| v.as_str()) {
                let t = text.trim();
                if !t.is_empty() {
                    out.push(t.to_owned());
                }
            }
        }
    };
    match &val {
        serde_json::Value::Array(arr) => collect_arr(arr, &mut lines),
        serde_json::Value::Object(map) => {
            if let Some(arr) = map.get("lines").and_then(|v| v.as_array()) {
                collect_arr(arr, &mut lines);
            }
            if lines.is_empty()
                && let Some(plain) = map.get("plain").and_then(|v| v.as_str())
            {
                return std::borrow::Cow::Owned(plain.to_owned());
            }
        }
        _ => return std::borrow::Cow::Borrowed(raw),
    }
    std::borrow::Cow::Owned(lines.join("\n"))
}

/// Finds `needle` (already folded with [`fold_phrase`]) in raw lyrics text and
/// returns a clean snippet of the matching line (or adjacent pair of lines).
fn find_lyrics_snippet(raw: &str, needle: &str) -> Option<String> {
    let lines: Vec<String> = raw
        .lines()
        .map(clean_lyrics_line)
        .filter(|l| !l.is_empty())
        .collect();
    if lines.is_empty() {
        return None;
    }
    let folded_lines: Vec<String> = lines.iter().map(|l| fold_phrase(l)).collect();
    if let Some(idx) = folded_lines.iter().position(|f| f.contains(needle)) {
        return Some(truncate_snippet(&lines[idx], 240));
    }
    // Also match phrases that cross a line boundary.
    for i in 0..lines.len().saturating_sub(1) {
        let joined_folded = format!("{} {}", folded_lines[i], folded_lines[i + 1]);
        if joined_folded.contains(needle) {
            return Some(truncate_snippet(&format!("{} / {}", lines[i], lines[i + 1]), 240));
        }
    }
    // Fallback for multi-line spans across >2 lines.
    let all_folded = folded_lines.join(" ");
    if all_folded.contains(needle) {
        return Some(truncate_snippet(&lines.join(" / "), 240));
    }
    None
}

fn truncate_snippet(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

impl Library {
    pub fn lyrics(&self, track: TrackId) -> Result<Option<StoredLyrics>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT synced, plain, instrumental, fetched_at FROM lyrics WHERE track_id = ?1",
                [track.to_string()],
                |r| {
                    Ok(StoredLyrics {
                        synced: r.get(0)?,
                        plain: r.get(1)?,
                        instrumental: r.get::<_, i64>(2)? != 0,
                        fetched_at: r.get(3)?,
                    })
                },
            )
            .optional()?)
        })
    }

    /// Stores (or replaces) the result of a lookup; blank strings count as absent.
    /// With nothing to store this records the "not found" marker.
    pub fn put_lyrics(
        &self,
        track: TrackId,
        synced: Option<&str>,
        plain: Option<&str>,
        instrumental: bool,
    ) -> Result<()> {
        let keep = |s: Option<&str>| s.filter(|s| !s.trim().is_empty()).map(str::to_owned);
        let (synced, plain) = (keep(synced), keep(plain));
        self.write(|tx| {
            tx.execute(
                "INSERT INTO lyrics(track_id, synced, plain, instrumental, fetched_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(track_id) DO UPDATE SET synced = excluded.synced,
                    plain = excluded.plain, instrumental = excluded.instrumental,
                    fetched_at = excluded.fetched_at",
                params![track.to_string(), synced, plain, instrumental, now_ms()],
            )?;
            Ok(())
        })
    }

    /// A text from another source (`source` is a `LyricsSource::key`):
    /// `Some((body, fetched_at))` once looked up, body `None` = nothing found.
    pub fn lyrics_text(&self, track: TrackId, source: &str) -> Result<Option<(Option<String>, UnixMs)>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT body, fetched_at FROM lyrics_text WHERE track_id = ?1 AND source = ?2",
                params![track.to_string(), source],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
        })
    }

    /// Stores a looked-up text; `None` (or blank) records "not found".
    pub fn put_lyrics_text(&self, track: TrackId, source: &str, body: Option<&str>) -> Result<()> {
        let body = body.filter(|s| !s.trim().is_empty());
        self.write(|tx| {
            tx.execute(
                "INSERT INTO lyrics_text(track_id, source, body, fetched_at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(track_id, source) DO UPDATE SET body = excluded.body,
                    fetched_at = excluded.fetched_at",
                params![track.to_string(), source, body, now_ms()],
            )?;
            Ok(())
        })
    }

    /// Searches all locally stored lyrics (`lyrics` and `lyrics_text`) for
    /// `phrase` (case-insensitive, Unicode/Cyrillic `ё`/`е`-folded, stripping
    /// LRC/TTML timing tags). Returns at most `limit` distinct tracks with a
    /// matching line snippet.
    pub fn search_lyrics_phrase(&self, phrase: &str, limit: u32) -> Result<Vec<LyricsPhraseHit>> {
        let needle = fold_phrase(phrase);
        let limit = limit as usize;
        if needle.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        self.read(|c| {
            let mut seen = std::collections::HashSet::new();
            let mut out = Vec::new();
            {
                let mut stmt = c.prepare_cached(
                    "SELECT l.track_id, l.plain, l.synced
                       FROM lyrics l
                       JOIN track t ON t.id = l.track_id
                      WHERE t.deleted_at IS NULL
                        AND (l.plain IS NOT NULL OR l.synced IS NOT NULL)",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    if out.len() >= limit {
                        break;
                    }
                    let track_id: TrackId = get_id(row, 0)?;
                    let plain: Option<String> = row.get(1)?;
                    let synced: Option<String> = row.get(2)?;
                    let snippet = plain
                        .as_deref()
                        .and_then(|t| find_lyrics_snippet(t, &needle))
                        .or_else(|| synced.as_deref().and_then(|t| find_lyrics_snippet(t, &needle)));
                    if let Some(snippet) = snippet
                        && seen.insert(track_id)
                    {
                        out.push(LyricsPhraseHit {
                            track_id,
                            snippet,
                            source: "lyrics".to_owned(),
                        });
                    }
                }
            }
            if out.len() < limit {
                let mut stmt = c.prepare_cached(
                    "SELECT lt.track_id, lt.source, lt.body
                       FROM lyrics_text lt
                       JOIN track t ON t.id = lt.track_id
                      WHERE t.deleted_at IS NULL
                        AND lt.body IS NOT NULL",
                )?;
                let mut rows = stmt.query([])?;
                while let Some(row) = rows.next()? {
                    if out.len() >= limit {
                        break;
                    }
                    let track_id: TrackId = get_id(row, 0)?;
                    if seen.contains(&track_id) {
                        continue;
                    }
                    let source: String = row.get(1)?;
                    let body: String = row.get(2)?;
                    let searchable = lyrics_text_searchable(&body);
                    if let Some(snippet) = find_lyrics_snippet(&searchable, &needle)
                        && seen.insert(track_id)
                    {
                        out.push(LyricsPhraseHit {
                            track_id,
                            snippet,
                            source,
                        });
                    }
                }
            }
            Ok(out)
        })
    }

    /// The lyrics source the user picked for a track, if any.
    pub fn lyrics_pick(&self, track: TrackId) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row(
                "SELECT source FROM lyrics_pick WHERE track_id = ?1",
                [track.to_string()],
                |r| r.get(0),
            )
            .optional()?)
        })
    }

    /// Remembers the picked source; `None` goes back to the automatic choice.
    pub fn set_lyrics_pick(&self, track: TrackId, source: Option<&str>) -> Result<()> {
        self.write(|tx| {
            match source {
                Some(s) => tx.execute(
                    "INSERT INTO lyrics_pick(track_id, source) VALUES (?1, ?2)
                     ON CONFLICT(track_id) DO UPDATE SET source = excluded.source",
                    params![track.to_string(), s],
                )?,
                None => tx.execute("DELETE FROM lyrics_pick WHERE track_id = ?1", [track.to_string()])?,
            };
            Ok(())
        })
    }

    /// How the user chose to see the track's lyrics (`word`, `line` or
    /// `plain`), if they did.
    pub fn lyrics_show(&self, track: TrackId) -> Result<Option<String>> {
        self.read(|c| {
            Ok(c.query_row("SELECT sync FROM lyrics_show WHERE track_id = ?1", [track.to_string()], |r| r.get(0))
                .optional()?)
        })
    }

    /// Remembers how the track's lyrics are seen; `None` forgets it.
    pub fn set_lyrics_show(&self, track: TrackId, sync: Option<&str>) -> Result<()> {
        self.write(|tx| {
            match sync {
                Some(s) => tx.execute(
                    "INSERT INTO lyrics_show(track_id, sync) VALUES (?1, ?2)
                     ON CONFLICT(track_id) DO UPDATE SET sync = excluded.sync",
                    params![track.to_string(), s],
                )?,
                None => tx.execute("DELETE FROM lyrics_show WHERE track_id = ?1", [track.to_string()])?,
            };
            Ok(())
        })
    }

    /// Local tracks without lyrics that are worth a lookup: never tried, or
    /// "not found" markers older than `retry_before` (unix ms). Untried first.
    pub fn tracks_needing_lyrics(&self, retry_before: UnixMs, limit: u32) -> Result<Vec<TrackId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT t.id FROM track t LEFT JOIN lyrics l ON l.track_id = t.id
                  WHERE t.has_local = 1
                    AND (l.track_id IS NULL
                         OR (l.synced IS NULL AND l.plain IS NULL AND l.instrumental = 0
                             AND l.fetched_at < ?1))
                  ORDER BY l.fetched_at IS NOT NULL, l.fetched_at, t.seq
                  LIMIT ?2",
            )?;
            let ids = stmt.query_map(params![retry_before, limit], |r| get_id(r, 0))?;
            Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
}

impl Library {
    /// Every text of a track the player has fitted to the recording.
    pub fn lyrics_aligned(&self, track: TrackId) -> Result<Vec<AlignedLyrics>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT source, text_hash, fit, timing, offset_ms, covered, body, made_by, made_at, saved, fits
                   FROM lyrics_align WHERE track_id = ?1 ORDER BY source",
            )?;
            let rows = stmt.query_map([track.to_string()], |r| {
                Ok(AlignedLyrics {
                    source: r.get(0)?,
                    text_hash: r.get(1)?,
                    fit: r.get::<_, f64>(2)? as f32,
                    timing: r.get(3)?,
                    offset_ms: r.get(4)?,
                    covered: r.get::<_, f64>(5)? as f32,
                    body: decode_align_body(r.get_ref(6)?)?,
                    made_by: r.get(7)?,
                    made_at: r.get(8)?,
                    saved: r.get::<_, i64>(9)? != 0,
                    fits: r.get::<_, i64>(10)? != 0,
                })
            })?;
            Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Stores (or replaces) what was made of one text. A text the user saved
    /// is only replaced by another saved one.
    pub fn put_lyrics_aligned(&self, track: TrackId, a: &AlignedLyrics) -> Result<()> {
        let encoded_body = encode_align_body(a.body.as_deref());
        self.write(|tx| {
            tx.execute(
                "INSERT INTO lyrics_align(track_id, source, text_hash, fit, timing, offset_ms, covered, body, made_by, made_at, saved, fits)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(track_id, source) DO UPDATE SET text_hash = excluded.text_hash, fit = excluded.fit,
                    timing = excluded.timing, offset_ms = excluded.offset_ms, covered = excluded.covered,
                    body = excluded.body, made_by = excluded.made_by, made_at = excluded.made_at, saved = excluded.saved,
                    fits = excluded.fits
                 WHERE lyrics_align.saved = 0 OR excluded.saved = 1",
                params![
                    track.to_string(),
                    a.source,
                    a.text_hash,
                    f64::from(a.fit),
                    a.timing,
                    a.offset_ms,
                    f64::from(a.covered),
                    encoded_body,
                    a.made_by,
                    if a.made_at == 0 { now_ms() } else { a.made_at },
                    a.saved,
                    a.fits,
                ],
            )?;
            Ok(())
        })
    }

    /// Forgets what was made of a track's text (`None`: of all its texts).
    pub fn delete_lyrics_aligned(&self, track: TrackId, source: Option<&str>) -> Result<()> {
        self.write(|tx| {
            match source {
                Some(s) => tx.execute("DELETE FROM lyrics_align WHERE track_id = ?1 AND source = ?2", params![track.to_string(), s])?,
                None => tx.execute("DELETE FROM lyrics_align WHERE track_id = ?1", [track.to_string()])?,
            };
            Ok(())
        })
    }

    /// Local tracks the background pass of `made_by` has not been through,
    /// or that failed before `retry_before` (unix ms). Newest first.
    pub fn tracks_needing_alignment(&self, made_by: &str, retry_before: UnixMs, limit: u32) -> Result<Vec<TrackId>> {
        self.read(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT t.id FROM track t LEFT JOIN lyrics_align_done d ON d.track_id = t.id
                  WHERE t.has_local = 1 AND t.deleted_at IS NULL
                    AND (d.track_id IS NULL OR d.made_by <> ?1 OR (d.state = 'failed' AND d.at < ?2))
                  ORDER BY d.track_id IS NOT NULL, t.seq DESC
                  LIMIT ?3",
            )?;
            let ids = stmt.query_map(params![made_by, retry_before, limit], |r| get_id(r, 0))?;
            Ok(ids.collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }

    /// Records the background pass's result for a track.
    pub fn mark_alignment(&self, track: TrackId, state: &str, detail: Option<&str>, made_by: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO lyrics_align_done(track_id, state, detail, made_by, at) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(track_id) DO UPDATE SET state = excluded.state, detail = excluded.detail,
                    made_by = excluded.made_by, at = excluded.at",
                params![track.to_string(), state, detail, made_by, now_ms()],
            )?;
            Ok(())
        })
    }

    /// Local tracks, and how many of them the pass of `made_by` is done with.
    pub fn alignment_counts(&self, made_by: &str) -> Result<AlignCounts> {
        self.read(|c| {
            let (total, done): (i64, i64) = c.query_row(
                "SELECT COUNT(*), COUNT(d.track_id) FROM track t
                   LEFT JOIN lyrics_align_done d ON d.track_id = t.id AND d.made_by = ?1 AND d.state <> 'failed'
                  WHERE t.has_local = 1 AND t.deleted_at IS NULL",
                [made_by],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            Ok(AlignCounts { done: done as u32, total: total as u32 })
        })
    }
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track};

    use super::*;

    fn local_track(lib: &Library, title: &str) -> Track {
        let a = lib.upsert_artist(&Artist::new("Кино")).unwrap();
        let t = lib
            .upsert_track(&Track::new(title, ArtistCredit::single("Кино", Some(a.id))))
            .unwrap();
        lib.add_source(
            &Source::new(t.id, SourceKind::LocalFile, format!("{title}.flac"), Codec::Flac)
                .with_quality(false),
        )
        .unwrap();
        t
    }

    #[test]
    fn roundtrip_and_miss_marker() {
        let lib = Library::open_in_memory().unwrap();
        let t = local_track(&lib, "Группа крови");
        assert!(lib.lyrics(t.id).unwrap().is_none());

        lib.put_lyrics(t.id, None, Some("  "), false).unwrap();
        assert!(lib.lyrics(t.id).unwrap().unwrap().is_miss());

        lib.put_lyrics(t.id, Some("[00:01.00]Привет"), Some("Привет"), false)
            .unwrap();
        let got = lib.lyrics(t.id).unwrap().unwrap();
        assert!(!got.is_miss());
        assert_eq!(got.synced.as_deref(), Some("[00:01.00]Привет"));
        assert_eq!(got.plain.as_deref(), Some("Привет"));
    }

    #[test]
    fn other_sources_and_pick() {
        let lib = Library::open_in_memory().unwrap();
        let t = local_track(&lib, "Кукушка");
        assert!(lib.lyrics_text(t.id, "lyricsplus").unwrap().is_none());
        lib.put_lyrics_text(t.id, "lyricsplus", Some(" ")).unwrap();
        assert_eq!(lib.lyrics_text(t.id, "lyricsplus").unwrap().unwrap().0, None);
        lib.put_lyrics_text(t.id, "lyricsplus", Some("<tt/>")).unwrap();
        assert_eq!(lib.lyrics_text(t.id, "lyricsplus").unwrap().unwrap().0.as_deref(), Some("<tt/>"));

        assert_eq!(lib.lyrics_pick(t.id).unwrap(), None);
        lib.set_lyrics_pick(t.id, Some("lrclib")).unwrap();
        lib.set_lyrics_pick(t.id, Some("lyricsplus")).unwrap();
        assert_eq!(lib.lyrics_pick(t.id).unwrap().as_deref(), Some("lyricsplus"));
        lib.set_lyrics_pick(t.id, None).unwrap();
        assert_eq!(lib.lyrics_pick(t.id).unwrap(), None);

        assert_eq!(lib.lyrics_show(t.id).unwrap(), None);
        lib.set_lyrics_show(t.id, Some("line")).unwrap();
        lib.set_lyrics_show(t.id, Some("plain")).unwrap();
        assert_eq!(lib.lyrics_show(t.id).unwrap().as_deref(), Some("plain"));
        lib.set_lyrics_show(t.id, None).unwrap();
        assert_eq!(lib.lyrics_show(t.id).unwrap(), None);
    }

    #[test]
    fn aligned_texts_roundtrip_and_a_saved_one_stays() {
        let lib = Library::open_in_memory().unwrap();
        let t = local_track(&lib, "Спокойная ночь");
        assert!(lib.lyrics_aligned(t.id).unwrap().is_empty());
        let auto = AlignedLyrics {
            source: "lrclib".into(),
            text_hash: "a".into(),
            fit: 0.8,
            timing: "shifted".into(),
            offset_ms: -2180,
            covered: 0.9,
            body: Some("[]".into()),
            made_by: "v1".into(),
            ..Default::default()
        };
        lib.put_lyrics_aligned(t.id, &auto).unwrap();
        let got = lib.lyrics_aligned(t.id).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].offset_ms, got[0].timing.as_str(), got[0].saved), (-2180, "shifted", false));
        assert!(got[0].made_at > 0);
        // What the user saved is not overwritten by the background.
        lib.put_lyrics_aligned(t.id, &AlignedLyrics { saved: true, body: Some("[1]".into()), ..auto.clone() }).unwrap();
        lib.put_lyrics_aligned(t.id, &AlignedLyrics { body: Some("[2]".into()), ..auto.clone() }).unwrap();
        assert_eq!(lib.lyrics_aligned(t.id).unwrap()[0].body.as_deref(), Some("[1]"));
        lib.delete_lyrics_aligned(t.id, Some("lrclib")).unwrap();
        assert!(lib.lyrics_aligned(t.id).unwrap().is_empty());
    }

    #[test]
    fn aligned_body_compresses_transparently_and_reads_legacy_plain_json() {
        let lib = Library::open_in_memory().unwrap();
        let t = local_track(&lib, "Звезда по имени Солнце");
        let large_json: String = (0..80)
            .map(|i| {
                format!(
                    r#"{{"start":{{"secs":{i},"nanos":0}},"end":{{"secs":{i},"nanos":500000000}},"text":"Слово {i}","words":[]}}"#
                )
            })
            .collect::<Vec<_>>()
            .join(",");
        let large_json = format!("[{large_json}]");
        let row = AlignedLyrics {
            source: "lrclib".into(),
            text_hash: "h1".into(),
            fit: 0.95,
            timing: "fits".into(),
            offset_ms: 0,
            covered: 0.98,
            body: Some(large_json.clone()),
            made_by: "v1".into(),
            made_at: 1_700_000_000_000,
            saved: false,
            fits: true,
        };
        lib.put_lyrics_aligned(t.id, &row).unwrap();
        let (kind, stored_len): (String, usize) = lib
            .read(|c| {
                Ok(c.query_row(
                    "SELECT typeof(body), length(body) FROM lyrics_align WHERE track_id = ?1 AND source = 'lrclib'",
                    [t.id.to_string()],
                    |r| Ok((r.get(0)?, r.get::<_, i64>(1)? as usize)),
                )?)
            })
            .unwrap();
        assert_eq!(kind, "blob", "large JSON body should be stored compressed as BLOB");
        assert!(stored_len * 3 < large_json.len(), "expected >3x compression: {stored_len} vs {}", large_json.len());
        let got = lib.lyrics_aligned(t.id).unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].body.as_deref(), Some(large_json.as_str()));

        // Legacy uncompressed plain-JSON TEXT rows remain readable as-is.
        let legacy_json = r#"[{"start":{"secs":1,"nanos":0},"text":"Legacy"}]"#;
        lib.write(|tx| {
            tx.execute(
                "INSERT INTO lyrics_align(track_id, source, text_hash, fit, timing, offset_ms, covered, body, made_by, made_at, saved, fits)
                 VALUES (?1, 'genius', 'h2', 0.8, 'fits', 0, 0.9, ?2, 'v0', 100, 0, 1)",
                params![t.id.to_string(), legacy_json],
            )?;
            Ok(())
        })
        .unwrap();
        let all = lib.lyrics_aligned(t.id).unwrap();
        assert_eq!(all.len(), 2);
        let legacy = all.iter().find(|r| r.source == "genius").unwrap();
        assert_eq!(legacy.body.as_deref(), Some(legacy_json));
    }

    #[test]
    fn alignment_pass_queue_and_counts() {
        let lib = Library::open_in_memory().unwrap();
        let a = local_track(&lib, "a");
        let b = local_track(&lib, "b");
        assert_eq!(lib.alignment_counts("v1").unwrap(), AlignCounts { done: 0, total: 2 });
        assert_eq!(lib.tracks_needing_alignment("v1", 0, 10).unwrap(), vec![b.id, a.id]);
        lib.mark_alignment(b.id, "done", None, "v1").unwrap();
        lib.mark_alignment(a.id, "failed", Some("decode"), "v1").unwrap();
        assert!(lib.tracks_needing_alignment("v1", 0, 10).unwrap().is_empty());
        assert_eq!(lib.tracks_needing_alignment("v1", now_ms() + 1000, 10).unwrap(), vec![a.id]);
        assert_eq!(lib.alignment_counts("v1").unwrap(), AlignCounts { done: 1, total: 2 });
        // A new aligner goes through everything again.
        assert_eq!(lib.tracks_needing_alignment("v2", 0, 10).unwrap().len(), 2);
    }

    #[test]
    fn backfill_queue_skips_found_and_fresh_misses() {
        let lib = Library::open_in_memory().unwrap();
        let fresh = local_track(&lib, "a");
        let found = local_track(&lib, "b");
        let never = local_track(&lib, "c");
        lib.put_lyrics(fresh.id, None, None, false).unwrap();
        lib.put_lyrics(found.id, None, Some("text"), false).unwrap();

        let week_ago = now_ms() - 7 * 86_400_000;
        assert_eq!(lib.tracks_needing_lyrics(week_ago, 10).unwrap(), vec![never.id]);
        // Once the marker is old enough it is retried, after the untried tracks.
        let queue = lib.tracks_needing_lyrics(now_ms() + 1000, 10).unwrap();
        assert_eq!(queue, vec![never.id, fresh.id]);
    }

    #[test]
    fn search_lyrics_phrase_matches_cyrillic_lrc_and_other_sources() {
        let lib = Library::open_in_memory().unwrap();
        let a = local_track(&lib, "Группа крови");
        let b = local_track(&lib, "Кукушка");
        let c = local_track(&lib, "Спокойная ночь");
        lib.put_lyrics(a.id, Some("[00:12.34]Тёплое место, но улицы ждут\n[00:16.00]Отпечатков наших ног"), None, false)
            .unwrap();
        lib.put_lyrics_text(b.id, "genius", Some("Солнце моё, взгляни на меня\nМоя ладонь превратилась в кулак"))
            .unwrap();
        lib.put_lyrics(c.id, None, Some("Крыши домов дрожат под тяжестью дней"), false)
            .unwrap();

        // Case-insensitive + `е`/`ё` folding + stripped LRC timestamp.
        let hits = lib.search_lyrics_phrase("теплое место", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].track_id, a.id);
        assert_eq!(hits[0].snippet, "Тёплое место, но улицы ждут");
        assert_eq!(hits[0].source, "lyrics");

        // Matches secondary `lyrics_text` sources too.
        let hits = lib.search_lyrics_phrase("ЛАДОНЬ ПРЕВРАТИЛАСЬ", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].track_id, b.id);
        assert_eq!(hits[0].source, "genius");
        assert!(hits[0].snippet.contains("превратилась"));

        // Cross-line phrase match.
        let hits = lib.search_lyrics_phrase("улицы ждут отпечатков", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].track_id, a.id);

        // Blank phrase or limit 0 yields empty.
        assert!(lib.search_lyrics_phrase("   ", 10).unwrap().is_empty());
        assert!(lib.search_lyrics_phrase("место", 0).unwrap().is_empty());
    }

    #[test]
    fn search_lyrics_phrase_parses_json_lyrics_text_without_matching_json_keys() {
        let lib = Library::open_in_memory().unwrap();
        let a = local_track(&lib, "Synced JSON");
        let b = local_track(&lib, "Genius Plain JSON");
        lib.put_lyrics_text(
            a.id,
            "lyricsplus",
            Some(r#"[{"start":{"secs":12},"text":"Midnight train to Georgia","words":[{"text":"Midnight"}]},{"start":{"secs":16},"text":"Going back to find"}]"#),
        )
        .unwrap();
        lib.put_lyrics_text(
            b.id,
            "genius",
            Some(r#"{"lines":[],"weak":false,"plain":"Hello darkness my old friend\nI came to talk"}"#),
        )
        .unwrap();

        // JSON field names and literals must never produce false matches.
        for noise in ["words", "secs", "start", "lines", "weak", "plain", "false"] {
            assert!(
                lib.search_lyrics_phrase(noise, 10).unwrap().is_empty(),
                "JSON token `{noise}` must not match"
            );
        }

        // Real lyric phrases match cleanly with human-readable snippets (including cross-line).
        let hits = lib.search_lyrics_phrase("georgia going back", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].track_id, a.id);
        assert_eq!(hits[0].snippet, "Midnight train to Georgia / Going back to find");

        let hits = lib.search_lyrics_phrase("old friend", 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].track_id, b.id);
        assert_eq!(hits[0].snippet, "Hello darkness my old friend");
    }
}
