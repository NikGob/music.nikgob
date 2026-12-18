//! YouTube video captions/subtitles (`timedtext` in `json3`, `srv3` XML, or
//! classic XML) turned into timed lyrics.
//!
//! Tracks come from `/youtubei/v1/player`'s
//! `captions.playerCaptionsTracklistRenderer.captionTracks`. Manual tracks are
//! preferred over auto-generated ASR; non-lyric cues (`[Music]`, `[Музыка]`,
//! `[Applause]`, lone `♪`) are stripped and videos whose captions are almost
//! entirely non-lyric markers yield `None`.

use std::time::Duration;

use nikgob_core::lyrics::{LyricLine, LyricWord};
use nikgob_core::streaming::{CaptionTrackInfo, StreamError, StreamLyrics};
use serde::Deserialize;

/// Maximum caption response body accepted (2 MiB).
pub(crate) const MAX_CAPTION_BYTES: usize = 2 * 1024 * 1024;
const CAPTION_TIMEOUT: Duration = Duration::from_secs(10);

/// One caption track advertised by `/youtubei/v1/player`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RawCaptionTrack {
    pub base_url: String,
    pub name: String,
    pub language_code: String,
    pub auto_generated: bool,
    pub vss_id: String,
    pub is_translatable: bool,
}

impl RawCaptionTrack {
    pub(crate) fn info(&self) -> CaptionTrackInfo {
        CaptionTrackInfo {
            lang: self.language_code.clone(),
            name: self.name.clone(),
            auto_generated: self.auto_generated,
        }
    }

    /// True if `base_url` carries a YouTube `expire=<unix_secs>` that has
    /// already passed (or is within 60 seconds of expiry).
    pub(crate) fn is_expired(&self) -> bool {
        let Some(query) = self.base_url.split_once('?').map(|(_, q)| q) else {
            return false;
        };
        let Some(secs) = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("expire="))
            .and_then(|v| v.parse::<u64>().ok())
        else {
            return false;
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        secs <= now.saturating_add(60)
    }
}

/// Validates that a caption `base_url` uses HTTPS and points to a YouTube or
/// Google video host (prevents SSRF via spoofed redirect/caption URLs).
pub(crate) fn is_allowed_caption_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains('\\') {
        return false;
    }
    // Reject explicit ports or IPv6 literals; standard YouTube endpoints use 443.
    if authority.contains(':') || authority.starts_with('[') {
        return false;
    }
    let host = authority.trim_end_matches('.').to_ascii_lowercase();
    matches!(
        host.as_str(),
        "youtube.com" | "googlevideo.com"
    ) || host.ends_with(".youtube.com")
        || host.ends_with(".googlevideo.com")
}

/// Redirect policy for caption HTTP requests: blocks redirects to any host
/// outside [`is_allowed_caption_url`] (prevents open-redirect SSRF).
pub(crate) fn caption_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            attempt.error("too many caption redirects")
        } else if is_allowed_caption_url(attempt.url().as_str()) {
            attempt.follow()
        } else {
            attempt.error("disallowed caption redirect host")
        }
    })
}

/// Language code base subtag (`"en-US"` -> `"en"`, `"zh-Hant"` -> `"zh"`).
fn base_lang(code: &str) -> &str {
    code.split(['-', '_']).next().unwrap_or(code)
}

fn lang_match_rank(track_lang: &str, want: &str) -> u8 {
    if track_lang.eq_ignore_ascii_case(want) {
        2
    } else if base_lang(track_lang).eq_ignore_ascii_case(base_lang(want)) {
        1
    } else {
        0
    }
}

/// Deduplicates caption tracks by `(language_code, auto_generated)` and orders
/// manual tracks before auto-generated ones for the UI picker.
pub(crate) fn unique_track_infos(tracks: &[RawCaptionTrack]) -> Vec<CaptionTrackInfo> {
    let mut manual: Vec<CaptionTrackInfo> = Vec::new();
    let mut asr: Vec<CaptionTrackInfo> = Vec::new();
    let mut seen: Vec<(String, bool)> = Vec::new();
    for t in tracks {
        if t.language_code.trim().is_empty() || !is_allowed_caption_url(&t.base_url) {
            continue;
        }
        let key = (t.language_code.to_ascii_lowercase(), t.auto_generated);
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        if t.auto_generated {
            asr.push(t.info());
        } else {
            manual.push(t.info());
        }
    }
    // If a language has a manual track, hide the duplicate auto-generated track for it.
    let manual_langs: Vec<String> = manual.iter().map(|m| m.lang.to_ascii_lowercase()).collect();
    asr.retain(|a| !manual_langs.contains(&a.lang.to_ascii_lowercase()));
    manual.extend(asr);
    manual
}

/// Picks the best caption track for `preferred_lang` (explicit user pick) or
/// `app_lang`:
/// 1. Explicit `preferred_lang`: manual match > ASR match.
/// 2. Automatic: manual tracks strictly beat ASR; prefer original/default
///    non-translated manual tracks matching `app_lang`, then non-translated
///    manual tracks, then English manual, then any manual, then ASR (matching
///    `app_lang`, then English, then first).
pub(crate) fn select_track<'a>(
    tracks: &'a [RawCaptionTrack],
    preferred_lang: Option<&str>,
    app_lang: &str,
) -> Option<&'a RawCaptionTrack> {
    let valid: Vec<&RawCaptionTrack> = tracks
        .iter()
        .filter(|t| !t.base_url.is_empty() && is_allowed_caption_url(&t.base_url))
        .collect();
    if valid.is_empty() {
        return None;
    }
    if let Some(want) = preferred_lang.map(str::trim).filter(|s| !s.is_empty())
        && let Some(best) = valid
            .iter()
            .copied()
            .filter(|t| lang_match_rank(&t.language_code, want) > 0)
            .max_by_key(|t| (!t.auto_generated, lang_match_rank(&t.language_code, want)))
    {
        return Some(best);
    }
    valid
        .into_iter()
        .enumerate()
        .max_by_key(|(idx, t)| {
            let manual = !t.auto_generated;
            let not_translated = !t.vss_id.contains("tlang=");
            let app = lang_match_rank(&t.language_code, app_lang);
            let en = lang_match_rank(&t.language_code, "en");
            // Manual strictly beats ASR; among manual tracks prefer app lang,
            // then original (non-translated), then English, preserving order.
            (manual, app, not_translated, en, std::cmp::Reverse(*idx))
        })
        .map(|(_, t)| t)
}

/// Replaces or appends `fmt=<fmt>` on a YouTube timedtext URL.
pub(crate) fn with_fmt(base_url: &str, fmt: &str) -> String {
    let Some((path, query)) = base_url.split_once('?') else {
        return format!("{base_url}?fmt={fmt}");
    };
    let mut parts: Vec<String> = query
        .split('&')
        .filter(|kv| !kv.is_empty() && !kv.starts_with("fmt="))
        .map(str::to_owned)
        .collect();
    parts.push(format!("fmt={fmt}"));
    format!("{path}?{}", parts.join("&"))
}

/// Fetches and parses a caption track, trying `fmt=json3`, then `fmt=srv3` XML,
/// then default XML. Returns `Ok(None)` when captions are empty or non-lyric.
pub(crate) async fn fetch_track(
    http: &reqwest::Client,
    track: &RawCaptionTrack,
) -> Result<Option<StreamLyrics>, StreamError> {
    if !is_allowed_caption_url(&track.base_url) {
        return Err(StreamError::Parse("disallowed caption URL host".into()));
    }
    let attempts = [
        (with_fmt(&track.base_url, "json3"), true),
        (with_fmt(&track.base_url, "srv3"), false),
        (track.base_url.clone(), false),
    ];
    let mut last_err: Option<StreamError> = None;
    for (url, is_json) in attempts {
        match fetch_body(http, &url).await {
            Ok(body) => {
                if body.trim().is_empty() {
                    continue;
                }
                let parsed = if is_json {
                    parse_json3(&body)
                } else {
                    parse_timedtext_xml(&body)
                };
                if let Some(lines) = parsed {
                    return Ok(Some(StreamLyrics {
                        lines,
                        plain: None,
                        weak: track.auto_generated,
                        language: Some(track.language_code.clone()),
                    }));
                }
                // Non-empty valid payload with no usable sung lines (e.g. [Music] only).
                if (is_json && body.trim_start().starts_with('{'))
                    || (!is_json && body.contains('<'))
                {
                    return Ok(None);
                }
            }
            Err(e @ (StreamError::RateLimited { .. } | StreamError::Http { status: 403 | 410 })) => {
                return Err(e);
            }
            Err(e) => {
                last_err = Some(e);
            }
        }
    }
    match last_err {
        Some(e) => Err(e),
        None => Ok(None),
    }
}

/// Rewrites a `https://www.youtube.com/...` caption URL to `https://m.youtube.com/...`
/// as a transport fallback when `www.youtube.com` is blocked by local DNS/hosts.
pub(crate) fn mobile_fallback_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://www.youtube.com/")?;
    let candidate = format!("https://m.youtube.com/{rest}");
    is_allowed_caption_url(&candidate).then_some(candidate)
}

async fn fetch_body(http: &reqwest::Client, url: &str) -> Result<String, StreamError> {
    let mut resp = match http.get(url).timeout(CAPTION_TIMEOUT).send().await {
        Ok(r) => r,
        Err(first_err) => {
            if let Some(alt) = mobile_fallback_url(url) {
                http.get(&alt)
                    .timeout(CAPTION_TIMEOUT)
                    .send()
                    .await
                    .map_err(|e| StreamError::Network(crate::player::error_chain(e)))?
            } else {
                return Err(StreamError::Network(crate::player::error_chain(first_err)));
            }
        }
    };
    if !is_allowed_caption_url(resp.url().as_str()) {
        return Err(StreamError::Parse("disallowed caption redirect host".into()));
    }
    let status = resp.status().as_u16();
    if status == 429 {
        return Err(StreamError::RateLimited { retry_after: None });
    }
    if status == 404 || status == 204 {
        return Ok(String::new());
    }
    if status != 200 {
        return Err(StreamError::Http { status });
    }
    if let Some(len) = resp.content_length()
        && len > MAX_CAPTION_BYTES as u64
    {
        return Err(StreamError::Parse("caption body too large".into()));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| StreamError::Network(crate::player::error_chain(e)))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_CAPTION_BYTES {
            return Err(StreamError::Parse("caption body too large".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|e| StreamError::Parse(format!("caption utf8: {e}")))
}

// --- json3 parser -----------------------------------------------------------

#[derive(Deserialize)]
struct Json3 {
    #[serde(default)]
    events: Vec<Json3Event>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Json3Event {
    #[serde(default)]
    t_start_ms: Option<u64>,
    #[serde(default)]
    d_duration_ms: Option<u64>,
    #[serde(default)]
    segs: Vec<Json3Seg>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Json3Seg {
    #[serde(default)]
    utf8: String,
    #[serde(default)]
    t_offset_ms: Option<u64>,
}

/// Parses YouTube `timedtext?fmt=json3` into cleaned [`LyricLine`]s.
/// Preserves word-level `tOffsetMs` when multiple segments carry monotonic
/// offsets; drops non-lyric cues (`[Music]`, `[Applause]`, etc.) and rejects
/// tracks that are mostly non-lyric markers.
pub(crate) fn parse_json3(body: &str) -> Option<Vec<LyricLine>> {
    let doc: Json3 = serde_json::from_str(body).ok()?;
    let mut raw_lines: Vec<LyricLine> = Vec::new();
    let mut total_cues = 0usize;
    let mut non_lyric_cues = 0usize;

    for ev in doc.events {
        let Some(start_ms) = ev.t_start_ms else { continue };
        if ev.segs.is_empty() {
            continue;
        }
        let dur_ms = ev.d_duration_ms.unwrap_or(0);
        let full_raw: String = ev.segs.iter().map(|s| s.utf8.as_str()).collect();
        let cleaned = clean_cue_text(&full_raw);
        if cleaned.is_empty() {
            continue;
        }
        total_cues += 1;
        if is_non_lyric_cue(&cleaned) {
            non_lyric_cues += 1;
            continue;
        }

        let start = Duration::from_millis(start_ms);
        let end = (dur_ms > 0).then(|| Duration::from_millis(start_ms.saturating_add(dur_ms)));

        // Extract word/syllable timing when multiple non-empty segments carry offsets.
        let words = build_json3_words(&ev.segs, start_ms, dur_ms, &cleaned);
        raw_lines.push(LyricLine {
            start,
            end,
            text: cleaned,
            words,
            ..Default::default()
        });
    }

    finalize_caption_lines(raw_lines, total_cues, non_lyric_cues)
}

fn build_json3_words(segs: &[Json3Seg], start_ms: u64, dur_ms: u64, expected_line: &str) -> Vec<LyricWord> {
    let has_offsets = segs.iter().filter(|s| s.t_offset_ms.is_some()).count() >= 1
        && segs.iter().filter(|s| !s.utf8.trim().is_empty()).count() >= 2;
    if !has_offsets {
        return Vec::new();
    }
    struct Piece {
        off: u64,
        text: String,
        leading_ws: bool,
        trailing_ws: bool,
    }
    let mut pieces: Vec<Piece> = Vec::new();
    for seg in segs {
        let decoded = decode_cue_entities(&seg.utf8);
        let leading_ws = decoded.chars().next().is_some_and(char::is_whitespace);
        let trailing_ws = decoded.chars().next_back().is_some_and(char::is_whitespace);
        let text = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            // A whitespace-only segment between two text segments separates them.
            if (leading_ws || trailing_ws)
                && let Some(prev) = pieces.last_mut()
            {
                prev.trailing_ws = true;
            }
            continue;
        }
        let off = seg.t_offset_ms.unwrap_or(0);
        // Ensure monotonic offsets.
        if let Some(last) = pieces.last()
            && off < last.off
        {
            return Vec::new();
        }
        pieces.push(Piece {
            off,
            text,
            leading_ws,
            trailing_ws,
        });
    }
    if pieces.len() < 2 {
        return Vec::new();
    }
    // Check that at least two distinct timestamps exist (not all 0).
    if pieces.iter().all(|p| p.off == pieces[0].off) {
        return Vec::new();
    }
    let last_off_end = pieces.last().map_or(0, |p| p.off.saturating_add(300));
    let line_end_ms = start_ms.saturating_add(dur_ms.max(last_off_end));
    let mut out = Vec::with_capacity(pieces.len());
    let mut joined = String::with_capacity(expected_line.len());
    for (i, piece) in pieces.iter().enumerate() {
        let word_start = start_ms.saturating_add(piece.off);
        let word_end = pieces
            .get(i + 1)
            .map(|next| start_ms.saturating_add(next.off))
            .unwrap_or(line_end_ms)
            .max(word_start);
        // Preserve original inter-segment whitespace so sub-word segments
        // (`"Hel"` + `"lo"`) stay joined while spaced words keep trailing space.
        let space_after = pieces
            .get(i + 1)
            .is_some_and(|next| piece.trailing_ws || next.leading_ws);
        let word_text = if space_after {
            format!("{} ", piece.text)
        } else {
            piece.text.clone()
        };
        joined.push_str(&word_text);
        out.push(LyricWord {
            start: Duration::from_millis(word_start),
            end: Duration::from_millis(word_end),
            text: word_text,
        });
    }
    if joined != expected_line {
        return Vec::new();
    }
    out
}

// --- XML parser (`srv3` and classic `<text start dur>`) ---------------------

/// Parses YouTube timedtext XML: both `srv3` (`<p t="ms" d="ms"><s>...</s></p>`)
/// and classic (`<text start="sec" dur="sec">...</text>`).
pub(crate) fn parse_timedtext_xml(body: &str) -> Option<Vec<LyricLine>> {
    let mut raw_lines: Vec<LyricLine> = Vec::new();
    let mut total_cues = 0usize;
    let mut non_lyric_cues = 0usize;

    // 1. Try `srv3` `<p t="..." d="...">...</p>`
    let mut cursor = body;
    while let Some(pos) = cursor.find("<p ") {
        cursor = &cursor[pos + 3..];
        let Some(tag_end) = cursor.find('>') else { break };
        let attrs = &cursor[..tag_end];
        if attrs.ends_with('/') {
            cursor = &cursor[tag_end + 1..];
            continue;
        }
        cursor = &cursor[tag_end + 1..];
        let Some(close) = cursor.find("</p>") else { break };
        let inner = &cursor[..close];
        cursor = &cursor[close + 4..];

        let Some(start_ms) = xml_attr(attrs, "t").and_then(|v| v.parse::<u64>().ok()) else {
            continue;
        };
        let dur_ms = xml_attr(attrs, "d").and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        let text = clean_cue_text(&strip_xml_tags(inner));
        if text.is_empty() {
            continue;
        }
        total_cues += 1;
        if is_non_lyric_cue(&text) {
            non_lyric_cues += 1;
            continue;
        }
        let words = parse_srv3_words(inner, start_ms, dur_ms, &text);
        raw_lines.push(LyricLine {
            start: Duration::from_millis(start_ms),
            end: (dur_ms > 0).then(|| Duration::from_millis(start_ms.saturating_add(dur_ms))),
            text,
            words,
            ..Default::default()
        });
    }

    // 2. Fallback to classic `<text start="1.23" dur="4.56">...</text>`
    if raw_lines.is_empty() && total_cues == 0 {
        let mut cur = body;
        while let Some(pos) = cur.find("<text ") {
            cur = &cur[pos + 6..];
            let Some(tag_end) = cur.find('>') else { break };
            let attrs = &cur[..tag_end];
            if attrs.ends_with('/') {
                cur = &cur[tag_end + 1..];
                continue;
            }
            cur = &cur[tag_end + 1..];
            let Some(close) = cur.find("</text>") else { break };
            let inner = &cur[..close];
            cur = &cur[close + 7..];

            let Some(start_s) = xml_attr(attrs, "start").and_then(|v| v.parse::<f64>().ok()) else {
                continue;
            };
            if !start_s.is_finite() || start_s < 0.0 {
                continue;
            }
            let dur_s = xml_attr(attrs, "dur")
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|d| d.is_finite() && *d > 0.0);
            let text = clean_cue_text(&strip_xml_tags(inner));
            if text.is_empty() {
                continue;
            }
            total_cues += 1;
            if is_non_lyric_cue(&text) {
                non_lyric_cues += 1;
                continue;
            }
            let start_ms = (start_s * 1000.0).round() as u64;
            let end = dur_s.map(|d| Duration::from_millis(start_ms.saturating_add((d * 1000.0).round() as u64)));
            raw_lines.push(LyricLine {
                start: Duration::from_millis(start_ms),
                end,
                text,
                ..Default::default()
            });
        }
    }

    finalize_caption_lines(raw_lines, total_cues, non_lyric_cues)
}

fn parse_srv3_words(inner: &str, start_ms: u64, dur_ms: u64, expected_line: &str) -> Vec<LyricWord> {
    let mut segs: Vec<Json3Seg> = Vec::new();
    let mut cur = inner;
    while let Some(pos) = cur.find("<s") {
        let after = &cur[pos + 2..];
        if !after.starts_with([' ', '>']) {
            cur = after;
            continue;
        }
        let Some(tag_end) = after.find('>') else { break };
        let attrs = &after[..tag_end];
        let rest = &after[tag_end + 1..];
        let Some(close) = rest.find("</s>") else { break };
        let content = &rest[..close];
        cur = &rest[close + 4..];
        let t_offset_ms = xml_attr(attrs, "t").and_then(|v| v.parse::<u64>().ok());
        segs.push(Json3Seg {
            utf8: content.to_owned(),
            t_offset_ms,
        });
    }
    build_json3_words(&segs, start_ms, dur_ms, expected_line)
}

fn xml_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while let Some(pos) = rest.find(name) {
        let before_ok = pos == 0 || rest.as_bytes()[pos - 1].is_ascii_whitespace();
        let after = &rest[pos + name.len()..];
        if before_ok
            && let Some(after_eq) = after.strip_prefix('=')
            && let Some(quote) = after_eq.chars().next().filter(|c| *c == '"' || *c == '\'')
        {
            let val_start = &after_eq[1..];
            if let Some(end) = val_start.find(quote) {
                return Some(&val_start[..end]);
            }
        }
        rest = &rest[pos + name.len()..];
    }
    None
}

fn strip_xml_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for ch in s.chars() {
        match ch {
            '<' => in_tag = true,
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    out
}

// --- text hygiene & non-lyric filtering -------------------------------------

fn finalize_caption_lines(
    mut lines: Vec<LyricLine>,
    total_cues: usize,
    non_lyric_cues: usize,
) -> Option<Vec<LyricLine>> {
    if lines.is_empty() || total_cues == 0 {
        return None;
    }
    // If >85% of cues were `[Music]` / `[Applause]` / lone notes, this caption
    // track is not actual lyrics (e.g. instrumental video auto-captions).
    if non_lyric_cues * 100 > total_cues * 85 {
        return None;
    }
    lines.sort_by_key(|l| l.start);
    // Deduplicate consecutive identical cues at the same timestamp.
    lines.dedup_by(|a, b| a.start == b.start && a.text == b.text);
    (!lines.is_empty()).then_some(lines)
}

fn decode_cue_entities(raw: &str) -> String {
    // YouTube timedtext occasionally double-encodes entities (e.g. `&amp;#39;`).
    let once = decode_entities(raw);
    let decoded = if once.contains('&') {
        decode_entities(&once)
    } else {
        once
    };
    decoded.replace(['\u{200b}', '\u{feff}'], "")
}

/// Decodes HTML/XML entities (including double-encoded `&amp;#39;`) and
/// normalizes whitespace/newlines into a single clean lyric line.
pub(crate) fn clean_cue_text(raw: &str) -> String {
    let cleaned = decode_cue_entities(raw);
    cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn decode_entities(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.char_indices().peekable();
    while let Some((i, ch)) = chars.next() {
        if ch == '&' {
            let rest = &s[i + 1..];
            if let Some(semi) = rest.find(';').filter(|&n| n <= 12) {
                let entity = &rest[..semi];
                let decoded = match entity {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if entity.starts_with("#x") || entity.starts_with("#X") => {
                        u32::from_str_radix(&entity[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if entity.starts_with('#') => {
                        entity[1..].parse::<u32>().ok().and_then(char::from_u32)
                    }
                    _ => None,
                };
                if let Some(c) = decoded {
                    out.push(c);
                    let target = i + 1 + semi + 1;
                    while let Some(&(idx, _)) = chars.peek() {
                        if idx < target {
                            chars.next();
                        } else {
                            break;
                        }
                    }
                    continue;
                }
            }
        }
        out.push(ch);
    }
    out
}

/// Non-lyric sound/stage cues commonly emitted by YouTube ASR or CC tracks.
pub(crate) fn is_non_lyric_cue(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return true;
    }
    // Lone musical notes / symbols without any letters or digits.
    if !t.chars().any(|c| c.is_alphanumeric()) {
        return true;
    }
    // Strip outer brackets/parentheses/notes: `[Music]`, `(Музыка)`, `♪ [Music] ♪`.
    let stripped = t
        .trim_matches(|c: char| matches!(c, '♪' | '♫' | '♬' | '🎵' | '🎶' | ' ' | '\t'))
        .trim();
    let inner = stripped
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .or_else(|| stripped.strip_prefix('(').and_then(|s| s.strip_suffix(')')))
        .or_else(|| stripped.strip_prefix('【').and_then(|s| s.strip_suffix('】')));
    let Some(inner) = inner else {
        return false;
    };
    let lower = inner.trim().to_lowercase();
    matches!(
        lower.as_str(),
        "music"
            | "instrumental"
            | "applause"
            | "cheering"
            | "laughter"
            | "singing"
            | "music playing"
            | "upbeat music"
            | "музыка"
            | "инструментал"
            | "аплодисменты"
            | "смех"
            | "пение"
            | "играет музыка"
            | "música"
            | "musique"
            | "musik"
            | "音楽"
            | "拍手"
            | "음악"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(lang: &str, name: &str, asr: bool, vss: &str) -> RawCaptionTrack {
        RawCaptionTrack {
            base_url: format!("https://www.youtube.com/api/timedtext?v=abc&lang={lang}"),
            name: name.into(),
            language_code: lang.into(),
            auto_generated: asr,
            vss_id: vss.into(),
            is_translatable: true,
        }
    }

    #[test]
    fn host_validation_blocks_non_youtube_urls() {
        assert!(is_allowed_caption_url("https://www.youtube.com/api/timedtext?v=abc"));
        assert!(is_allowed_caption_url("https://music.youtube.com/api/timedtext?v=abc"));
        assert!(is_allowed_caption_url("https://rr1---sn.googlevideo.com/timedtext"));
        assert!(!is_allowed_caption_url("https://youtu.be/timedtext"));
        assert!(!is_allowed_caption_url("http://www.youtube.com/api/timedtext"));
        assert!(!is_allowed_caption_url("https://evil.example/youtube.com/timedtext"));
        assert!(!is_allowed_caption_url("https://youtube.com.evil.example/timedtext"));
        assert!(!is_allowed_caption_url("https://youtube.com@evil.example/timedtext"));
        assert!(!is_allowed_caption_url("https://127.0.0.1/timedtext"));
        assert!(!is_allowed_caption_url("https://www.youtube.com:8443/api/timedtext"));
    }

    #[test]
    fn selects_manual_over_asr_and_respects_language_choice() {
        let tracks = vec![
            track("ru", "Russian (auto-generated)", true, "a.ru"),
            track("en", "English", false, ".en"),
            track("ja", "Japanese", false, ".ja"),
        ];
        // Manual beats ASR even when ASR matches app_lang.
        assert_eq!(select_track(&tracks, None, "ru").unwrap().language_code, "en");
        // Explicit language pick picks Japanese manual.
        assert_eq!(select_track(&tracks, Some("ja"), "ru").unwrap().language_code, "ja");
        // Explicit pick of ASR language still works when requested.
        assert_eq!(select_track(&tracks, Some("ru"), "en").unwrap().language_code, "ru");
        // If Russian manual also exists, it beats English manual for ru app_lang.
        let mut with_ru = tracks.clone();
        with_ru.push(track("ru", "Russian", false, ".ru"));
        assert_eq!(select_track(&with_ru, None, "ru").unwrap().language_code, "ru");
        // unique_track_infos hides ASR Russian once manual Russian exists.
        let infos = unique_track_infos(&with_ru);
        assert_eq!(infos.len(), 3);
        assert!(infos.iter().all(|i| !i.auto_generated));
    }

    #[test]
    fn parses_json3_with_word_offsets_and_filters_music_cues() {
        let json = r#"{
            "events": [
                { "tStartMs": 1000, "dDurationMs": 2000, "segs": [{ "utf8": "[Music]" }] },
                {
                    "tStartMs": 5000,
                    "dDurationMs": 3200,
                    "segs": [
                        { "utf8": "Hello", "tOffsetMs": 0 },
                        { "utf8": " dark&amp;#39;ness", "tOffsetMs": 600 },
                        { "utf8": " my friend", "tOffsetMs": 1400 }
                    ]
                },
                { "tStartMs": 9000, "dDurationMs": 2500, "segs": [{ "utf8": "Line two\ncontinues" }] }
            ]
        }"#;
        let lines = parse_json3(json).expect("parsed lines");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].start, Duration::from_millis(5000));
        assert_eq!(lines[0].end, Some(Duration::from_millis(8200)));
        assert_eq!(lines[0].text, "Hello dark'ness my friend");
        assert_eq!(lines[0].words.len(), 3);
        assert_eq!(lines[0].words[0].start, Duration::from_millis(5000));
        assert_eq!(lines[0].words[1].start, Duration::from_millis(5600));
        assert_eq!(lines[0].words[1].text, "dark'ness ");
        assert_eq!(lines[1].text, "Line two continues");
        assert!(lines[1].words.is_empty());
    }

    #[test]
    fn rejects_music_only_caption_track() {
        let json = r#"{
            "events": [
                { "tStartMs": 1000, "dDurationMs": 4000, "segs": [{ "utf8": "[Music]" }] },
                { "tStartMs": 12000, "dDurationMs": 3000, "segs": [{ "utf8": "♪" }] },
                { "tStartMs": 20000, "dDurationMs": 3000, "segs": [{ "utf8": "[Музыка]" }] }
            ]
        }"#;
        assert!(parse_json3(json).is_none());
    }

    #[test]
    fn parses_srv3_and_classic_xml_formats() {
        let srv3 = r#"<timedtext><body>
            <p t="2000" d="1500">[Applause]</p>
            <p t="4000" d="3000"><s t="0">One</s><s t="800"> more</s><s t="1600"> time</s></p>
        </body></timedtext>"#;
        let lines = parse_timedtext_xml(srv3).expect("srv3");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "One more time");
        assert_eq!(lines[0].words.len(), 3);
        assert_eq!(lines[0].words[1].start, Duration::from_millis(4800));

        let classic = r#"<transcript>
            <text start="1.5" dur="2.25">We&apos;re gonna celebrate &amp; dance</text>
            <text start="4.0" dur="1.5">&#1055;&#1088;&#1080;&#1074;&#1077;&#1090;</text>
        </transcript>"#;
        let lines = parse_timedtext_xml(classic).expect("classic");
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].start, Duration::from_millis(1500));
        assert_eq!(lines[0].end, Some(Duration::from_millis(3750)));
        assert_eq!(lines[0].text, "We're gonna celebrate & dance");
        assert_eq!(lines[1].text, "Привет");
    }

    #[test]
    fn with_fmt_replaces_existing_fmt() {
        assert_eq!(
            with_fmt("https://www.youtube.com/api/timedtext?v=a&fmt=srv1&lang=en", "json3"),
            "https://www.youtube.com/api/timedtext?v=a&lang=en&fmt=json3"
        );
    }

    #[test]
    fn mobile_fallback_url_rewrites_www_youtube_only() {
        assert_eq!(
            mobile_fallback_url("https://www.youtube.com/api/timedtext?v=abc&lang=en").as_deref(),
            Some("https://m.youtube.com/api/timedtext?v=abc&lang=en")
        );
        assert_eq!(mobile_fallback_url("https://m.youtube.com/api/timedtext?v=abc"), None);
        assert_eq!(mobile_fallback_url("https://evil.example/api/timedtext"), None);
    }

    #[test]
    fn preserves_subword_segment_boundaries_without_injecting_spaces() {
        let json = r#"{
            "events": [
                {
                    "tStartMs": 1000,
                    "dDurationMs": 2000,
                    "segs": [
                        { "utf8": "Hel", "tOffsetMs": 0 },
                        { "utf8": "lo", "tOffsetMs": 300 },
                        { "utf8": " wor", "tOffsetMs": 700 },
                        { "utf8": "ld", "tOffsetMs": 1100 }
                    ]
                }
            ]
        }"#;
        let lines = parse_json3(json).expect("subword json3");
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "Hello world");
        let texts: Vec<&str> = lines[0].words.iter().map(|w| w.text.as_str()).collect();
        assert_eq!(texts, vec!["Hel", "lo ", "wor", "ld"]);
        assert_eq!(texts.concat(), lines[0].text);
    }

    #[test]
    fn extreme_segment_offset_does_not_overflow() {
        let json = format!(
            r#"{{"events":[{{"tStartMs":1000,"dDurationMs":500,"segs":[{{"utf8":"Hi","tOffsetMs":0}},{{"utf8":" there","tOffsetMs":{}}}]}}]}}"#,
            u64::MAX
        );
        let lines = parse_json3(&json).expect("no overflow");
        assert_eq!(lines[0].words.len(), 2);
    }
}
