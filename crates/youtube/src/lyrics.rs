//! YouTube Music official lyrics (`music_details` -> `lyrics_id` -> timed
//! `ANDROID_MUSIC` `browse` with fallback to RustyPipe's plain `music_lyrics`).

use std::time::Duration;

use nikgob_core::lyrics::LyricLine;
use nikgob_core::streaming::{StreamError, StreamLyrics};
use rustypipe::client::RustyPipe;
use serde_json::{Value, json};

use crate::limit::{Gate, Lane};
use crate::map_err;

const TIMED_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_BROWSE_BYTES: usize = 2 * 1024 * 1024;

/// Fetches official YouTube Music lyrics for `video_id`:
/// 1. `music_details(video_id)` gives `lyrics_id` (`Ok(None)` when absent).
/// 2. Tries `ANDROID_MUSIC` `browse` for synced `timedLyricsData` (line-synced
///    Musixmatch/LyricFind lyrics when YouTube Music has them).
/// 3. Falls back to RustyPipe's `music_lyrics(lyrics_id)` for plain lyrics.
pub(crate) async fn fetch(
    rp: &RustyPipe,
    http: &reqwest::Client,
    gate: &Gate,
    video_id: &str,
    gl: &str,
    hl: &str,
) -> Result<Option<StreamLyrics>, StreamError> {
    let details = gate
        .run(Lane::Catalog, async {
            rp.query().music_details(video_id).await.map_err(map_err)
        })
        .await;
    let lyrics_id = match details {
        Ok(d) => match d.lyrics_id {
            Some(id) if !id.trim().is_empty() => id,
            _ => return Ok(None),
        },
        Err(StreamError::Unavailable) => return Ok(None),
        Err(e) => return Err(e),
    };

    // Prefer timed YTM lyrics via ANDROID_MUSIC browse; fall back silently to
    // DesktopMusic plain lyrics if timed lyrics are unavailable or fail.
    if let Ok(Some(timed)) = gate
        .run(Lane::Catalog, fetch_timed_browse(http, &lyrics_id, gl, hl))
        .await
    {
        return Ok(Some(timed));
    }

    let plain = gate
        .run(Lane::Catalog, async {
            rp.query().music_lyrics(&lyrics_id).await.map_err(map_err)
        })
        .await;
    match plain {
        Ok(l) => {
            let body = l.body.trim();
            if body.is_empty() {
                Ok(None)
            } else {
                Ok(Some(StreamLyrics {
                    lines: Vec::new(),
                    plain: Some(body.to_owned()),
                    weak: false,
                    language: None,
                }))
            }
        }
        Err(StreamError::Unavailable) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Calls YouTube Music's `browse` endpoint with the `ANDROID_MUSIC` client
/// context, which returns `timedLyricsModel.lyricsData.timedLyricsData[]` when
/// synced lyrics exist (and plain `musicDescriptionShelfRenderer` otherwise).
async fn fetch_timed_browse(
    http: &reqwest::Client,
    lyrics_id: &str,
    gl: &str,
    hl: &str,
) -> Result<Option<StreamLyrics>, StreamError> {
    let body = json!({
        "context": {
            "client": {
                "clientName": "ANDROID_MUSIC",
                "clientVersion": "7.27.52",
                "androidSdkVersion": 34,
                "osName": "Android",
                "osVersion": "14",
                "hl": hl,
                "gl": gl,
            }
        },
        "browseId": lyrics_id,
    });
    let mut resp = http
        .post("https://music.youtube.com/youtubei/v1/browse?prettyPrint=false")
        .timeout(TIMED_TIMEOUT)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header(
            reqwest::header::USER_AGENT,
            "com.google.android.apps.youtube.music/7.27.52 (Linux; U; Android 14) gzip",
        )
        .header("X-YouTube-Client-Name", "21")
        .header("X-YouTube-Client-Version", "7.27.52")
        .body(body.to_string())
        .send()
        .await
        .map_err(|e| StreamError::Network(crate::player::error_chain(e)))?;
    let status = resp.status().as_u16();
    if status == 429 {
        return Err(StreamError::RateLimited { retry_after: None });
    }
    if status != 200 {
        return Err(StreamError::Http { status });
    }
    if let Some(len) = resp.content_length()
        && len > MAX_BROWSE_BYTES as u64
    {
        return Err(StreamError::Parse("ytm lyrics body too large".into()));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| StreamError::Network(crate::player::error_chain(e)))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_BROWSE_BYTES {
            return Err(StreamError::Parse("ytm lyrics body too large".into()));
        }
        buf.extend_from_slice(&chunk);
    }
    let v: Value =
        serde_json::from_slice(&buf).map_err(|e| StreamError::Parse(format!("ytm lyrics: {e}")))?;
    Ok(parse_browse_lyrics(&v))
}

/// Extracts timed (`timedLyricsData`) or plain (`musicDescriptionShelfRenderer`)
/// lyrics from a YouTube Music `browse` response.
pub(crate) fn parse_browse_lyrics(v: &Value) -> Option<StreamLyrics> {
    if let Some(arr) = find_key(v, "timedLyricsData").and_then(Value::as_array) {
        let mut lines = Vec::new();
        let mut plain_lines = Vec::new();
        for item in arr {
            let text = item
                .get("lyricLine")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            // Treat lone note symbol as an instrumental break (empty text).
            let normalized = if matches!(text, "♪" | "♫" | "🎵") { "" } else { text };
            if !normalized.is_empty() {
                plain_lines.push(normalized);
            }
            let Some(cue) = item.get("cueRange") else { continue };
            let Some(start_ms) = parse_ms(cue.get("startTimeMilliseconds")) else { continue };
            let end_ms = parse_ms(cue.get("endTimeMilliseconds")).filter(|&e| e > start_ms);
            lines.push(LyricLine {
                start: Duration::from_millis(start_ms),
                end: end_ms.map(Duration::from_millis),
                text: normalized.to_owned(),
                ..Default::default()
            });
        }
        // Drop leading/trailing empty instrumental markers.
        while lines.first().is_some_and(|l| l.text.is_empty()) {
            lines.remove(0);
        }
        while lines.last().is_some_and(|l| l.text.is_empty()) {
            lines.pop();
        }
        if lines.iter().any(|l| !l.text.is_empty()) {
            return Some(StreamLyrics {
                lines,
                plain: None,
                weak: false,
                language: None,
            });
        }
        // Unsynced tracks on ANDROID_MUSIC return `timedLyricsData` entries with
        // `lyricLine` and no `cueRange`: return them as plain lyrics in one request.
        if !plain_lines.is_empty() {
            return Some(StreamLyrics {
                lines: Vec::new(),
                plain: Some(plain_lines.join("\n")),
                weak: false,
                language: None,
            });
        }
    }
    // Plain shelf fallback inside the same browse payload.
    let shelf = find_key(v, "musicDescriptionShelfRenderer")?;
    let desc = shelf.get("description").and_then(crate::innertube::text)?;
    let trimmed = desc.trim();
    (!trimmed.is_empty()).then(|| StreamLyrics {
        lines: Vec::new(),
        plain: Some(trimmed.to_owned()),
        weak: false,
        language: None,
    })
}

fn parse_ms(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
}

fn find_key<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    match v {
        Value::Object(map) => map
            .get(key)
            .or_else(|| map.values().find_map(|c| find_key(c, key))),
        Value::Array(a) => a.iter().find_map(|c| find_key(c, key)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_timed_lyrics_data_from_android_music_browse() {
        let v = json!({
            "contents": {
                "elementRenderer": {
                    "newElement": {
                        "type": {
                            "componentType": {
                                "model": {
                                    "timedLyricsModel": {
                                        "lyricsData": {
                                            "timedLyricsData": [
                                                { "lyricLine": "♪", "cueRange": { "startTimeMilliseconds": "500", "endTimeMilliseconds": "2000" } },
                                                { "lyricLine": "First line", "cueRange": { "startTimeMilliseconds": "5000", "endTimeMilliseconds": "8500" } },
                                                { "lyricLine": "♪", "cueRange": { "startTimeMilliseconds": "9000", "endTimeMilliseconds": "12000" } },
                                                { "lyricLine": "Second line", "cueRange": { "startTimeMilliseconds": 13000, "endTimeMilliseconds": 16000 } }
                                            ]
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let got = parse_browse_lyrics(&v).expect("timed lyrics");
        assert!(got.plain.is_none());
        assert!(!got.weak);
        assert_eq!(got.lines.len(), 3);
        assert_eq!(got.lines[0].text, "First line");
        assert_eq!(got.lines[0].start, Duration::from_millis(5000));
        assert_eq!(got.lines[0].end, Some(Duration::from_millis(8500)));
        assert_eq!(got.lines[1].text, "", "middle instrumental preserved");
        assert_eq!(got.lines[2].text, "Second line");
    }

    #[test]
    fn collects_plain_lines_from_timed_lyrics_data_without_cue_range() {
        let v = json!({
            "contents": {
                "elementRenderer": {
                    "newElement": {
                        "type": {
                            "componentType": {
                                "model": {
                                    "timedLyricsModel": {
                                        "lyricsData": {
                                            "timedLyricsData": [
                                                { "lyricLine": "♪" },
                                                { "lyricLine": "Unsynced line one" },
                                                { "lyricLine": "Unsynced line two" }
                                            ]
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let got = parse_browse_lyrics(&v).expect("plain fallback from timedLyricsData");
        assert!(got.lines.is_empty());
        assert_eq!(got.plain.as_deref(), Some("Unsynced line one\nUnsynced line two"));
    }

    #[test]
    fn falls_back_to_plain_description_shelf() {
        let v = json!({
            "contents": {
                "sectionListRenderer": {
                    "contents": [{
                        "musicDescriptionShelfRenderer": {
                            "description": { "runs": [{ "text": "Line 1\nLine 2" }] },
                            "footer": { "runs": [{ "text": "Source: LyricFind" }] }
                        }
                    }]
                }
            }
        });
        let got = parse_browse_lyrics(&v).expect("plain lyrics");
        assert!(got.lines.is_empty());
        assert_eq!(got.plain.as_deref(), Some("Line 1\nLine 2"));
    }
}
