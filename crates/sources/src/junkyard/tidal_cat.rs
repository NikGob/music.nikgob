//! Shared Tidal v1 public catalogue client used by Tidal-backed Junkyard
//! backends ([`super::rhythmax`] and [`super::loudl`]).
//!
//! Fetches a free public catalogue token directly from Tidal's web OAuth
//! client (`auth.tidal.com/v1/oauth2/token`, `grant_type=client_credentials`)
//! with automatic fallback to `auth.odskyler.workers.dev/token`, and serves
//! track search, album search, and paginated album track listings.

use std::time::{Duration, Instant};

use base64::Engine as _;
use nikgob_core::model::Codec;
use nikgob_core::source::{Format, Offer, OfferScope, SourceError, SourceKey, Want};
use serde::Deserialize;

use crate::dash::classify;
use crate::http::{PAGE_TIMEOUT, Pace, Reply, unreachable};
use crate::text::catalogue_queries;

/// Tidal's public web catalogue API.
pub const CATALOGUE: &str = "https://api.tidal.com/v1";
/// Tidal's direct public OAuth token endpoint (client_credentials).
pub const TIDAL_OAUTH_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
/// Public web client ID and key used by Tidal's unauthenticated desktop web app.
const WEB_CLIENT_ID: &str = "txNoH4kkV41MfH25";
const WEB_CLIENT_KEY: &str = "dQjy0MinCEvxi1O4UmxvxWnDjt4cgHBPw8ll6nYBk98=";
/// Fallback Cloudflare Worker handing out a free catalogue token.
pub const FALLBACK_TOKEN_URL: &str = "https://auth.odskyler.workers.dev/token";
/// Token refresh margin before expiry.
const TOKEN_SLACK: Duration = Duration::from_secs(30);
/// Cap on token lifetime so bogus `expires_in` values cannot stick forever.
const LONGEST_TOKEN: Duration = Duration::from_secs(24 * 3600);
/// Page size for album track listings.
const ALBUM_PAGE: usize = 100;
/// Cap on pages walked for one album listing.
const MAX_ALBUM_PAGES: usize = 10;

/// A cached bearer token and its expiry.
#[derive(Clone)]
pub struct Token {
    pub value: String,
    until: Instant,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    #[serde(default)]
    expires_in: u64,
}

impl Token {
    pub fn of(body: &str) -> Result<Self, SourceError> {
        let answer: TokenAnswer = serde_json::from_str(body).map_err(|e| SourceError::Parse(format!("a token: {e}")))?;
        if answer.access_token.trim().is_empty() {
            return Err(SourceError::Parse("an empty token".into()));
        }
        let life = Duration::from_secs(answer.expires_in).min(LONGEST_TOKEN).saturating_sub(TOKEN_SLACK);
        Ok(Self { value: answer.access_token, until: Instant::now() + life })
    }

    pub fn good(&self) -> bool {
        self.until > Instant::now()
    }
}

#[derive(Deserialize)]
pub struct TrackPage {
    #[serde(default)]
    pub items: Vec<TrackItem>,
    #[serde(default, rename = "totalNumberOfItems")]
    pub total: usize,
}

#[derive(Deserialize)]
pub struct AlbumPage {
    #[serde(default)]
    pub items: Vec<AlbumItem>,
}

/// One track of Tidal's catalogue answer.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct TrackItem {
    pub id: serde_json::Value,
    pub title: String,
    #[serde(default)]
    pub version: Option<String>,
    /// Seconds.
    #[serde(default)]
    pub duration: Option<u32>,
    #[serde(default)]
    pub track_number: Option<u32>,
    #[serde(default)]
    pub volume_number: Option<u32>,
    #[serde(default)]
    pub isrc: Option<String>,
    #[serde(default)]
    pub audio_quality: Option<String>,
    #[serde(default)]
    pub media_metadata: Option<MediaMetadata>,
    #[serde(default)]
    pub artist: Option<Named>,
    #[serde(default)]
    pub album: Option<AlbumRef>,
}

/// One album of Tidal's catalogue answer.
#[derive(Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct AlbumItem {
    pub id: serde_json::Value,
    pub title: String,
    #[serde(default)]
    pub version: Option<String>,
    #[allow(dead_code)]
    #[serde(default)]
    pub number_of_tracks: Option<u32>,
    #[serde(default)]
    pub duration: Option<u32>,
    #[serde(default)]
    pub audio_quality: Option<String>,
    #[serde(default)]
    pub media_metadata: Option<MediaMetadata>,
    #[serde(default)]
    pub artist: Option<Named>,
    #[serde(default)]
    pub artists: Vec<Named>,
}

#[derive(Deserialize, Default, Clone)]
pub struct MediaMetadata {
    #[serde(default)]
    pub tags: Vec<String>,
}

#[derive(Deserialize, Clone)]
pub struct Named {
    #[serde(default)]
    pub name: String,
}

#[derive(Deserialize, Clone)]
pub struct AlbumRef {
    #[serde(default)]
    pub title: String,
}

pub struct TidalCatalogue {
    http: reqwest::Client,
    pace: Pace,
    api: String,
    oauth_url: Option<String>,
    fallback_token_url: String,
    token: tokio::sync::Mutex<Option<Token>>,
}

impl TidalCatalogue {
    pub fn new(http: reqwest::Client, every: Duration) -> Self {
        Self {
            http,
            pace: Pace::new(every),
            api: CATALOGUE.to_owned(),
            oauth_url: Some(TIDAL_OAUTH_URL.to_owned()),
            fallback_token_url: FALLBACK_TOKEN_URL.to_owned(),
            token: tokio::sync::Mutex::new(None),
        }
    }

    /// Custom endpoints for tests: skips the live Tidal OAuth URL and reads
    /// the token from `token_url`.
    #[cfg(test)]
    pub fn with(http: reqwest::Client, api: &str, token_url: &str, every: Duration) -> Self {
        Self {
            http,
            pace: Pace::new(every),
            api: api.trim_end_matches('/').to_owned(),
            oauth_url: None,
            fallback_token_url: token_url.to_owned(),
            token: tokio::sync::Mutex::new(None),
        }
    }

    async fn fetch_oauth_token(&self, url: &str) -> Result<Token, SourceError> {
        let creds = base64::engine::general_purpose::STANDARD.encode(format!("{WEB_CLIENT_ID}:{WEB_CLIENT_KEY}"));
        let resp = self
            .http
            .post(url)
            .timeout(PAGE_TIMEOUT)
            .header(reqwest::header::AUTHORIZATION, format!("Basic {creds}"))
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body("grant_type=client_credentials")
            .send()
            .await
            .map_err(unreachable)?;
        let status = resp.status();
        let body = crate::http::read_text_capped(resp, crate::http::MAX_TEXT_BYTES).await?;
        if !status.is_success() {
            return Err(classify(status, &body, None));
        }
        Token::of(&body)
    }

    async fn catalogue_token(&self) -> Result<String, SourceError> {
        let mut slot = self.token.lock().await;
        if let Some(t) = slot.as_ref().filter(|t| t.good()) {
            return Ok(t.value.clone());
        }
        let token = if let Some(oauth_url) = &self.oauth_url {
            match self.fetch_oauth_token(oauth_url).await {
                Ok(t) => t,
                Err(first) => {
                    log::info!("tidal catalogue direct oauth failed ({first}), trying fallback token worker");
                    let reply = read_with(&self.http, &self.fallback_token_url, None).await?;
                    Token::of(&checked(reply)?)?
                }
            }
        } else {
            let reply = read_with(&self.http, &self.fallback_token_url, None).await?;
            Token::of(&checked(reply)?)?
        };
        *slot = Some(token.clone());
        Ok(token.value)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path_and_query: &str) -> Result<T, SourceError> {
        let url = format!("{}{path_and_query}", self.api);
        let mut again = true;
        loop {
            let token = self.catalogue_token().await?;
            self.pace.wait().await;
            let reply = read_with(&self.http, &url, Some(&token)).await?;
            if reply.status == 401 && again {
                again = false;
                *self.token.lock().await = None;
                continue;
            }
            let body = checked(reply)?;
            return serde_json::from_str(&body).map_err(|e| SourceError::Parse(e.to_string()));
        }
    }

    pub async fn search_tracks(&self, want: &Want) -> Result<Vec<TrackItem>, SourceError> {
        let mut items = Vec::new();
        for q in catalogue_queries(want) {
            let page: TrackPage = self
                .get_json(&format!("/search/tracks?query={}&limit=25&offset=0&countryCode=US", enc(&q)))
                .await?;
            items.extend(page.items);
            if !items.is_empty() {
                break;
            }
        }
        Ok(items)
    }

    pub async fn search_albums(&self, want: &Want) -> Result<Vec<AlbumItem>, SourceError> {
        let mut items = Vec::new();
        for q in catalogue_queries(want) {
            let page: AlbumPage = self
                .get_json(&format!("/search/albums?query={}&limit=25&offset=0&countryCode=US", enc(&q)))
                .await?;
            items.extend(page.items);
            if !items.is_empty() {
                break;
            }
        }
        Ok(items)
    }

    /// All tracks of `album_id`, walking pages up to [`MAX_ALBUM_PAGES`].
    pub async fn album_tracks(&self, album_id: &str) -> Result<Vec<TrackItem>, SourceError> {
        let mut out = Vec::new();
        let mut offset = 0usize;
        for _ in 0..MAX_ALBUM_PAGES {
            let page: TrackPage = self
                .get_json(&format!(
                    "/albums/{}/tracks?limit={ALBUM_PAGE}&offset={offset}&countryCode=US",
                    enc(album_id)
                ))
                .await?;
            let got = page.items.len();
            out.extend(page.items);
            offset += got;
            if got == 0 || (page.total > 0 && offset >= page.total) || got < ALBUM_PAGE {
                break;
            }
        }
        Ok(out)
    }
}

pub fn has_tag(meta: Option<&MediaMetadata>, tag: &str) -> bool {
    meta.is_some_and(|m| m.tags.iter().any(|t| t == tag))
}

pub fn quality_of(audio_quality: Option<&str>, meta: Option<&MediaMetadata>, allow_hires: bool) -> Option<Format> {
    let hi_res = audio_quality == Some("HI_RES_LOSSLESS")
        || has_tag(meta, "HIRES_LOSSLESS")
        || has_tag(meta, "HI_RES_LOSSLESS");
    let lossless = hi_res || audio_quality == Some("LOSSLESS") || has_tag(meta, "LOSSLESS");
    if !lossless {
        return None;
    }
    if hi_res && allow_hires {
        Some(Format { bit_depth: Some(24), sample_rate: None, ..Format::new(Codec::Flac) })
    } else {
        Some(Format { bit_depth: Some(16), sample_rate: Some(44_100), ..Format::new(Codec::Flac) })
    }
}

pub fn id_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A version the title does not already say.
pub fn with_version(title: &str, version: Option<&str>) -> String {
    match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if !title.to_lowercase().contains(&v.to_lowercase()) => format!("{title} ({v})"),
        _ => title.to_owned(),
    }
}

pub fn track_offer(provider: &str, prefix: &str, item: &TrackItem, allow_hires: bool) -> Option<Offer> {
    let format = quality_of(item.audio_quality.as_deref(), item.media_metadata.as_ref(), allow_hires)?;
    let id = id_text(&item.id)?;
    let title = with_version(&item.title, item.version.as_deref());
    let artist = item.artist.as_ref().map(|a| a.name.clone()).filter(|n| !n.is_empty());
    Some(Offer {
        source: SourceKey::Junkyard,
        provider: provider.to_owned(),
        id: format!("{prefix}:{id}"),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: Some(title),
        album: item.album.as_ref().map(|a| a.title.clone()).filter(|t| !t.is_empty()),
        duration_ms: item.duration.and_then(|d| d.checked_mul(1000)),
        isrc: item.isrc.clone(),
        scope: OfferScope::Track,
        format: Some(format),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("{prefix}:{id}"),
    })
}

pub fn album_offer(provider: &str, prefix: &str, item: &AlbumItem, allow_hires: bool) -> Option<Offer> {
    let format = quality_of(item.audio_quality.as_deref(), item.media_metadata.as_ref(), allow_hires)?;
    let id = id_text(&item.id)?;
    let title = with_version(&item.title, item.version.as_deref());
    let artist = item
        .artist
        .as_ref()
        .map(|a| a.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| item.artists.iter().map(|a| a.name.clone()).find(|n| !n.is_empty()));
    Some(Offer {
        source: SourceKey::Junkyard,
        provider: provider.to_owned(),
        id: format!("{prefix}:album:{id}"),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: None,
        album: Some(title),
        duration_ms: item.duration.and_then(|d| d.checked_mul(1000)),
        isrc: None,
        scope: OfferScope::Album,
        format: Some(format),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("{prefix}:album:{id}"),
    })
}

/// The body of a reply that came, or the error it is.
pub fn checked(reply: Reply) -> Result<String, SourceError> {
    let status = reqwest::StatusCode::from_u16(reply.status).unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_success() {
        return Ok(reply.body);
    }
    Err(classify(status, &reply.body, reply.retry_after))
}

/// `url` with an optional bearer token.
pub async fn read_with(http: &reqwest::Client, url: &str, token: Option<&str>) -> Result<Reply, SourceError> {
    let mut req = http.get(url).timeout(PAGE_TIMEOUT);
    if let Some(token) = token {
        req = req.header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let resp = req.send().await.map_err(unreachable)?;
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let body = crate::http::read_text_capped(resp, crate::http::MAX_TEXT_BYTES).await?;
    Ok(Reply { status, body, retry_after })
}

pub fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
