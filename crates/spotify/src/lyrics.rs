//! Spotify `color-lyrics/v2/track/{id}` over the authenticated `librespot`
//! `spclient` endpoint (spends zero Web API quota).
//!
//! Errors are classified conservatively so a missing track (`404`), a plan or
//! region refusal (`402`/`403`), or a rate limit (`429`) never disconnects the
//! playback session or affects audio streaming.

use std::time::Duration;

use nikgob_core::lyrics::LyricLine;
use nikgob_core::streaming::{StreamError, StreamLyrics};
use reqwest::StatusCode;
use serde::Deserialize;

/// Maximum `color-lyrics` JSON payload accepted (2 MiB).
pub(crate) const MAX_LYRICS_BYTES: usize = 2 * 1024 * 1024;
const LYRICS_TIMEOUT: Duration = Duration::from_secs(10);

/// Internal HTTP outcome before mapping into [`StreamError`], so the caller can
/// retry once on `401 Unauthorized` without dropping the session.
#[derive(Debug)]
pub(crate) enum FetchError {
    Unauthorized,
    Refused(u16),
    RateLimited(Option<Duration>),
    Stream(StreamError),
}

impl From<FetchError> for StreamError {
    fn from(e: FetchError) -> Self {
        match e {
            FetchError::Unauthorized => Self::NotLoggedIn,
            FetchError::Refused(status) => Self::Http { status },
            FetchError::RateLimited(retry_after) => Self::RateLimited { retry_after },
            FetchError::Stream(s) => s,
        }
    }
}

/// Validates a Spotify base-62 track id before interpolating it into a URL path.
pub(crate) fn is_valid_track_id(id: &str) -> bool {
    (16..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Fetches `color-lyrics/v2/track/{track_id}` from `base_url`. Never logs
/// bearer or client tokens.
pub(crate) async fn fetch_from(
    http: &reqwest::Client,
    base_url: &str,
    access_token: &str,
    client_token: Option<&str>,
    track_id: &str,
) -> Result<Option<StreamLyrics>, FetchError> {
    if !is_valid_track_id(track_id) {
        return Ok(None);
    }
    let base = base_url.trim_end_matches('/');
    let url = format!("{base}/color-lyrics/v2/track/{track_id}?format=json&vocalRemoval=false&market=from_token");
    let mut req = http
        .get(&url)
        .timeout(LYRICS_TIMEOUT)
        .header(reqwest::header::ACCEPT, "application/json")
        .header("app-platform", "WebPlayer")
        .bearer_auth(access_token);
    if let Some(ct) = client_token.filter(|s| !s.is_empty()) {
        req = req.header("client-token", ct);
    }
    let mut resp = req
        .send()
        .await
        .map_err(|e| FetchError::Stream(StreamError::Network(e.without_url().to_string())))?;
    let status = resp.status();
    match status {
        StatusCode::OK => {}
        StatusCode::NOT_FOUND | StatusCode::NO_CONTENT => return Ok(None),
        StatusCode::UNAUTHORIZED => return Err(FetchError::Unauthorized),
        StatusCode::FORBIDDEN | StatusCode::PAYMENT_REQUIRED => {
            return Err(FetchError::Refused(status.as_u16()));
        }
        StatusCode::TOO_MANY_REQUESTS => {
            let retry_after = resp
                .headers()
                .get(reqwest::header::RETRY_AFTER)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.trim().parse::<u64>().ok())
                .map(Duration::from_secs);
            return Err(FetchError::RateLimited(retry_after));
        }
        other => {
            return Err(FetchError::Stream(StreamError::Http {
                status: other.as_u16(),
            }));
        }
    }
    if let Some(len) = resp.content_length()
        && len > MAX_LYRICS_BYTES as u64
    {
        return Err(FetchError::Stream(StreamError::Parse(
            "spotify lyrics body too large".into(),
        )));
    }
    let mut buf = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| FetchError::Stream(StreamError::Network(e.without_url().to_string())))?
    {
        if buf.len().saturating_add(chunk.len()) > MAX_LYRICS_BYTES {
            return Err(FetchError::Stream(StreamError::Parse(
                "spotify lyrics body too large".into(),
            )));
        }
        buf.extend_from_slice(&chunk);
    }
    parse_color_lyrics(&buf).map_err(FetchError::Stream)
}

#[derive(Deserialize)]
struct ColorLyricsResponse {
    lyrics: Option<ColorLyricsPayload>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ColorLyricsPayload {
    #[serde(default)]
    sync_type: String,
    #[serde(default)]
    lines: Vec<ColorLyricsLine>,
    #[serde(default)]
    language: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ColorLyricsLine {
    #[serde(default)]
    start_time_ms: String,
    #[serde(default)]
    end_time_ms: String,
    #[serde(default)]
    words: String,
}

/// Parses Spotify's `color-lyrics/v2` JSON response into [`StreamLyrics`].
pub(crate) fn parse_color_lyrics(body: &[u8]) -> Result<Option<StreamLyrics>, StreamError> {
    if body.is_empty() {
        return Ok(None);
    }
    let parsed: ColorLyricsResponse = serde_json::from_slice(body)
        .map_err(|e| StreamError::Parse(format!("spotify lyrics: {e}")))?;
    let Some(payload) = parsed.lyrics else {
        return Ok(None);
    };
    if payload.lines.is_empty() {
        return Ok(None);
    }
    let language = payload.language.filter(|l| !l.trim().is_empty());
    let is_synced = payload.sync_type.eq_ignore_ascii_case("LINE_SYNCED");

    if is_synced {
        let mut lines = Vec::with_capacity(payload.lines.len());
        for raw in payload.lines {
            let Ok(start_ms) = raw.start_time_ms.trim().parse::<u64>() else {
                continue;
            };
            let end_ms = raw
                .end_time_ms
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|&e| e > start_ms);
            let words = raw.words.trim();
            // Spotify uses `"♪"` or `""` for instrumental pauses.
            let text = if matches!(words, "" | "♪" | "♫" | "🎵") {
                String::new()
            } else {
                words.to_owned()
            };
            lines.push(LyricLine {
                start: Duration::from_millis(start_ms),
                end: end_ms.map(Duration::from_millis),
                text,
                ..Default::default()
            });
        }
        // Trim leading and trailing empty instrumental breaks.
        while lines.first().is_some_and(|l| l.text.is_empty()) {
            lines.remove(0);
        }
        while lines.last().is_some_and(|l| l.text.is_empty()) {
            lines.pop();
        }
        if !lines.iter().any(|l| !l.text.is_empty()) {
            return Ok(None);
        }
        Ok(Some(StreamLyrics {
            lines,
            plain: None,
            weak: false,
            language,
        }))
    } else {
        let plain_lines: Vec<&str> = payload
            .lines
            .iter()
            .map(|l| l.words.trim())
            .filter(|w| !w.is_empty() && !matches!(*w, "♪" | "♫" | "🎵"))
            .collect();
        if plain_lines.is_empty() {
            return Ok(None);
        }
        Ok(Some(StreamLyrics {
            lines: Vec::new(),
            plain: Some(plain_lines.join("\n")),
            weak: false,
            language,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TRACK_ID: &str = "0DiWol3AO6WpXZgp0goxAV";

    #[tokio::test]
    async fn fetches_and_parses_line_synced_lyrics_with_instrumental_markers() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "lyrics": {
                "syncType": "LINE_SYNCED",
                "language": "en",
                "lines": [
                    { "startTimeMs": "500", "words": "♪", "endTimeMs": "0" },
                    { "startTimeMs": "12340", "words": "One more time", "endTimeMs": "15000" },
                    { "startTimeMs": "16000", "words": "♪", "endTimeMs": "0" },
                    { "startTimeMs": "20500", "words": "We're gonna celebrate", "endTimeMs": "0" },
                    { "startTimeMs": "25000", "words": "", "endTimeMs": "0" }
                ]
            }
        });
        Mock::given(method("GET"))
            .and(path(format!("/color-lyrics/v2/track/{TRACK_ID}")))
            .and(query_param("format", "json"))
            .and(query_param("vocalRemoval", "false"))
            .and(query_param("market", "from_token"))
            .and(header("app-platform", "WebPlayer"))
            .and(header("authorization", "Bearer test-tok"))
            .and(header("client-token", "test-ct"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;

        crate::install_crypto_provider();
        let http = reqwest::Client::new();
        let got = fetch_from(&http, &server.uri(), "test-tok", Some("test-ct"), TRACK_ID)
            .await
            .unwrap()
            .expect("lyrics");
        assert!(got.plain.is_none());
        assert!(!got.weak);
        assert_eq!(got.language.as_deref(), Some("en"));
        assert_eq!(got.lines.len(), 3);
        assert_eq!(got.lines[0].start, Duration::from_millis(12340));
        assert_eq!(got.lines[0].end, Some(Duration::from_millis(15000)));
        assert_eq!(got.lines[0].text, "One more time");
        assert_eq!(got.lines[1].text, "", "middle instrumental break kept");
        assert_eq!(got.lines[2].text, "We're gonna celebrate");
        assert_eq!(got.lines[2].end, None, "endTimeMs=0 maps to None");
    }

    #[tokio::test]
    async fn parses_unsynced_lyrics_as_plain_text() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "lyrics": {
                "syncType": "UNSYNCED",
                "language": "ru",
                "lines": [
                    { "startTimeMs": "0", "words": "Первая строка", "endTimeMs": "0" },
                    { "startTimeMs": "0", "words": "♪", "endTimeMs": "0" },
                    { "startTimeMs": "0", "words": "Вторая строка", "endTimeMs": "0" }
                ]
            }
        });
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;

        crate::install_crypto_provider();
        let http = reqwest::Client::new();
        let got = fetch_from(&http, &server.uri(), "tok", None, TRACK_ID)
            .await
            .unwrap()
            .expect("plain");
        assert!(got.lines.is_empty());
        assert_eq!(got.plain.as_deref(), Some("Первая строка\nВторая строка"));
        assert_eq!(got.language.as_deref(), Some("ru"));
    }

    #[tokio::test]
    async fn classifies_404_403_401_429_gracefully() {
        crate::install_crypto_provider();
        let http = reqwest::Client::new();

        // 404 -> Ok(None) (track has no lyrics).
        let s404 = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(404)).mount(&s404).await;
        assert!(fetch_from(&http, &s404.uri(), "tok", None, TRACK_ID).await.unwrap().is_none());

        // 403 -> Refused(403) without erroring as NotLoggedIn.
        let s403 = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(403)).mount(&s403).await;
        assert!(matches!(
            fetch_from(&http, &s403.uri(), "tok", None, TRACK_ID).await,
            Err(FetchError::Refused(403))
        ));

        // 401 -> Unauthorized.
        let s401 = MockServer::start().await;
        Mock::given(method("GET")).respond_with(ResponseTemplate::new(401)).mount(&s401).await;
        assert!(matches!(
            fetch_from(&http, &s401.uri(), "tok", None, TRACK_ID).await,
            Err(FetchError::Unauthorized)
        ));

        // 429 -> RateLimited with Retry-After.
        let s429 = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "12"))
            .mount(&s429)
            .await;
        assert!(matches!(
            fetch_from(&http, &s429.uri(), "tok", None, TRACK_ID).await,
            Err(FetchError::RateLimited(Some(d))) if d == Duration::from_secs(12)
        ));
    }

    #[test]
    fn rejects_invalid_track_id_characters() {
        assert!(is_valid_track_id(TRACK_ID));
        assert!(!is_valid_track_id("../evil"));
        assert!(!is_valid_track_id("short"));
    }
}
