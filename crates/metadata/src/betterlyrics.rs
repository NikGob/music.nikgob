//! Better Lyrics TTML fallback, with a mirror for transport/server failures.

use nikgob_core::lyrics::LyricLine;
use serde::Deserialize;
use url::Url;

use crate::http::{Service, base_url, build_url, ok_body, parse_json};
use crate::{Http, MetadataError, Result, parse_ttml};

#[derive(Clone, Debug)]
pub struct BetterLyrics {
    http: Http,
    base: Url,
    mirror: Url,
}

impl BetterLyrics {
    pub fn new(http: Http) -> Self {
        Self::with_base_urls(
            http,
            "https://lyrics-api.boidu.dev/",
            "https://api.betterlyrics.org/",
        )
        .expect("valid base URLs")
    }

    pub fn with_base_urls(http: Http, base: &str, mirror: &str) -> Result<Self> {
        Ok(Self {
            http,
            base: base_url(base)?,
            mirror: base_url(mirror)?,
        })
    }

    async fn get(&self, base: &Url, artist: &str, title: &str) -> Result<Option<Vec<LyricLine>>> {
        #[derive(Deserialize)]
        struct Payload {
            ttml: String,
        }
        let url = build_url(base, "getLyrics", &[("s", title), ("a", artist)])?;
        // Leave room for the mirror inside the runtime's 20-second deadline.
        let request = self
            .http
            .client()
            .get(url)
            .timeout(std::time::Duration::from_secs(8));
        let payload = async {
            let response = self.http.send(Service::BetterLyrics, request).await?;
            parse_json::<Payload>(&ok_body(response).await?)
        }
        .await;
        match payload {
            Ok(payload) if payload.ttml.trim().is_empty() => Ok(None),
            Ok(payload) => Ok(Some(parse_ttml(&payload.ttml)?.lines).filter(|l| !l.is_empty())),
            Err(MetadataError::NotFound) => Ok(None),
            Err(e) => Err(sanitize_error(e)),
        }
    }

    /// The text from the main address; when it cannot answer (no network,
    /// auth gate on uncached queries, or a server error), from the mirror.
    /// When the main address failed with a transport/server error, a mirror
    /// miss keeps that error so the lookup is retried later. When the main
    /// address requires an API key (`401`/`403`) on uncached queries, a mirror
    /// miss is accepted as `Ok(None)` so a working mirror is not paused for
    /// 24 hours by `NeedsKey`.
    pub async fn find(&self, artist: &str, title: &str) -> Result<Option<Vec<LyricLine>>> {
        match self.get(&self.base, artist, title).await {
            Err(
                e @ (MetadataError::Network(_)
                | MetadataError::Status {
                    status: 500..=599, ..
                }),
            ) => {
                log::info!("betterlyrics: «{artist} — {title}»: {e}; asking the mirror");
                match self.get(&self.mirror, artist, title).await {
                    Ok(None) => Err(e),
                    other => other,
                }
            }
            Err(
                e @ MetadataError::Status {
                    status: 401 | 403, ..
                },
            ) => {
                log::debug!("betterlyrics: «{artist} — {title}»: {e}; asking the mirror");
                self.get(&self.mirror, artist, title).await
            }
            result => result,
        }
    }
}

fn sanitize_error(err: MetadataError) -> MetadataError {
    match err {
        MetadataError::Status { status, body } => MetadataError::Status {
            status,
            body: crate::lyricsplus::summarize_error_body(&body, 120),
        },
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn test_http() -> Http {
        Http::new(&crate::MetadataConfig::new("tests@example.invalid"))
            .unwrap()
            .with_rate_limits(crate::RateLimits::unlimited())
            .with_retry_policy(crate::RetryPolicy {
                max_attempts: 1,
                base_delay: Duration::from_millis(1),
                max_delay: Duration::from_millis(1),
            })
    }

    #[tokio::test]
    async fn sanitizes_multiline_401_and_html_error_bodies() {
        let primary = MockServer::start().await;
        let mirror = MockServer::start().await;
        Mock::given(path("/getLyrics"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_string("{\"error\":\"API key required\"}\n   \n"),
            )
            .mount(&primary)
            .await;
        Mock::given(path("/getLyrics"))
            .respond_with(
                ResponseTemplate::new(401)
                    .set_body_string("{\"error\":\"API key required\",\n  \"hint\":\"configure\"}\n"),
            )
            .mount(&mirror)
            .await;
        let client = BetterLyrics::with_base_urls(test_http(), &primary.uri(), &mirror.uri()).unwrap();
        let err = client.find("Artist", "Song").await.unwrap_err();
        match err {
            MetadataError::Status { status, body } => {
                assert_eq!(status, 401);
                assert!(!body.contains('\n') && !body.contains('\r'), "body had newline: {body:?}");
                assert_eq!(body, "{\"error\":\"API key required\", \"hint\":\"configure\"}");
            }
            other => panic!("expected 401 status error, got {other:?}"),
        }

        let html_err = sanitize_error(MetadataError::Status {
            status: 502,
            body: "<!doctype html>\n<html><title>502 Bad Gateway</title></html>".into(),
        });
        assert!(matches!(
            html_err,
            MetadataError::Status { status: 502, ref body } if body == "502 Bad Gateway"
        ));
    }
}
