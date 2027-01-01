//! «ARCOD» (`arcod.xyz`): Qobuz Hi-Res catalogue and player stream gateway
//! inside «Барахолка».
//!
//! Uses the open Qobuz-DL search/album endpoints (`/api/get-music`,
//! `/api/get-album`) paired with ARCOD's `/api/player/stream/{trackId}`
//! endpoint, which returns a signed full-length `audio/flac` URL (up to
//! 24-bit/192 kHz Hi-Res) without login or captcha. Strict polite pacing
//! (one request per 1.5 s) and immediate breaker backoff on 401/403/410/429.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nikgob_core::indexer::BoxFuture;
use nikgob_core::model::Codec;
use nikgob_core::source::{Fetched, Format, Offer, OfferScope, Progress, SourceError, SourceKey, Want, WantScope};
use serde::Deserialize;

use crate::album::{Patience, fetch_each, left_out};
use crate::http::{Reply, client, download, is_bot_check, is_daily_limit, read, safe_name, until_utc_midnight};
use crate::instances::Instances;
use crate::sniff;
use crate::text::catalogue_queries;

use super::{Backend, DEFAULT_ARCOD};

const PACE: Duration = Duration::from_millis(1500);

pub struct Arcod {
    instances: Instances,
    http: reqwest::Client,
}

impl Arcod {
    pub fn new(urls: &[String]) -> Self {
        Self::with_pace(urls, PACE)
    }

    fn with_pace(urls: &[String], every: Duration) -> Self {
        Self {
            instances: Instances::with_own(urls, DEFAULT_ARCOD, true, every),
            http: client(),
        }
    }

    async fn get_music(&self, query: &str) -> Result<Found, SourceError> {
        let path = format!("/api/get-music?q={}&offset=0", enc(query));
        let http = &self.http;
        self.instances
            .call(|base| {
                let path = path.clone();
                async move {
                    let body = checked(read(http, &format!("{base}{path}")).await?)?;
                    let ans: Answer<Found> = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("arcod search: {e}")))?;
                    ans.into_data()
                }
            })
            .await
    }

    async fn get_album(&self, album_id: &str) -> Result<AlbumDetail, SourceError> {
        let path = format!("/api/get-album?album_id={}", enc(album_id));
        let http = &self.http;
        self.instances
            .call(|base| {
                let path = path.clone();
                async move {
                    let body = checked(read(http, &format!("{base}{path}")).await?)?;
                    let ans: Answer<AlbumDetail> =
                        serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("arcod album: {e}")))?;
                    ans.into_data()
                }
            })
            .await
    }

    async fn fetch_one(&self, track_id: &str, dest: &Path, progress: Progress) -> Result<PathBuf, SourceError> {
        let path = format!("/api/player/stream/{}", enc(track_id));
        let http = &self.http;
        let stream: StreamAnswer = self
            .instances
            .call(|base| {
                let path = path.clone();
                async move {
                    let body = checked(read(http, &format!("{base}{path}")).await?)?;
                    let ans: StreamAnswer =
                        serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("arcod stream: {e}")))?;
                    if ans.url.trim().is_empty() {
                        return Err(SourceError::NothingToFetch);
                    }
                    Ok(ans)
                }
            })
            .await?;
        let bases = self.instances.urls();
        let allowed: Vec<&str> = bases.iter().map(String::as_str).collect();
        crate::http::check_remote_url(&stream.url, &allowed)?;
        let saved = download(&self.http, &stream.url, dest, &progress).await?;
        sniff::named_by_bytes(&saved).await
    }
}

impl Backend for Arcod {
    fn name(&self) -> &'static str {
        "ARCOD"
    }

    fn key(&self) -> &'static str {
        "arcod"
    }

    fn sites(&self) -> Vec<String> {
        self.instances.urls()
    }

    fn supports(&self, _scope: WantScope) -> bool {
        true
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            let mut out: Vec<Offer> = Vec::new();
            for q in catalogue_queries(want) {
                let found = self.get_music(&q).await?;
                match want.scope {
                    WantScope::Track => out.extend(found.tracks.items.iter().filter_map(track_offer)),
                    WantScope::Album => out.extend(found.albums.items.iter().filter_map(album_offer)),
                }
                if !out.is_empty() {
                    break;
                }
            }
            out.dedup_by(|a, b| a.id == b.id);
            Ok(out)
        })
    }

    fn fetch<'a>(
        &'a self,
        offer: &'a Offer,
        want: &'a Want,
        dest: &'a Path,
        progress: Progress,
    ) -> BoxFuture<'a, Result<Fetched, SourceError>> {
        Box::pin(async move {
            let rest = offer
                .handle
                .strip_prefix("arcod:")
                .ok_or_else(|| SourceError::Parse(format!("not an ARCOD handle: {}", offer.handle)))?;
            if let Some(album_id) = rest.strip_prefix("album:") {
                let detail = self.get_album(album_id).await?;
                let mut rows: Vec<(String, String, String)> = Vec::new();
                for (idx, t) in detail.tracks.items.iter().enumerate() {
                    let Some(id) = id_text(&t.id) else { continue };
                    let disc = t.media_number.unwrap_or(1);
                    let num = t.track_number.unwrap_or(idx as u32 + 1);
                    let prefix = if disc > 1 { format!("{disc}-{num:02}") } else { format!("{num:02}") };
                    let title = with_version(&t.title, t.version.as_deref());
                    let name = format!("{prefix} - {}", safe_name(&title));
                    rows.push((id, name, title));
                }
                let todo = left_out(rows, &want.got);
                let total_tracks = todo.len() as u64;
                let done = Arc::new(AtomicU64::new(0));
                return fetch_each(todo, Patience::default(), |id, name| {
                    let done = done.clone();
                    let progress = progress.clone();
                    async move {
                        let path = self.fetch_one(&id, &dest.join(format!("{name}.flac")), Arc::new(|_, _| {})).await?;
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(n, Some(total_tracks));
                        Ok(path)
                    }
                })
                .await;
            }
            let name = safe_name(offer.track_title.as_deref().unwrap_or(&offer.title));
            let path = self.fetch_one(rest, &dest.join(format!("{name}.flac")), progress).await?;
            Ok(Fetched::Files(vec![path]))
        })
    }
}

#[derive(Deserialize)]
struct Answer<T> {
    #[serde(default)]
    success: bool,
    data: Option<T>,
    #[serde(default)]
    error: Option<serde_json::Value>,
}

impl<T> Answer<T> {
    fn into_data(self) -> Result<T, SourceError> {
        match self.data {
            Some(d) if self.success => Ok(d),
            _ => Err(SourceError::Parse(format!(
                "arcod said no: {}",
                self.error.map(|e| e.to_string()).unwrap_or_default()
            ))),
        }
    }
}

#[derive(Deserialize)]
struct Page<T> {
    #[serde(default = "Vec::new")]
    items: Vec<T>,
}

impl<T> Default for Page<T> {
    fn default() -> Self {
        Self { items: Vec::new() }
    }
}

#[derive(Deserialize, Default)]
struct Found {
    #[serde(default)]
    tracks: Page<Track>,
    #[serde(default)]
    albums: Page<Album>,
}

#[derive(Deserialize)]
struct AlbumDetail {
    #[serde(default)]
    tracks: Page<Track>,
}

#[derive(Deserialize)]
struct Track {
    id: serde_json::Value,
    title: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    duration: Option<u32>,
    #[serde(default)]
    track_number: Option<u32>,
    #[serde(default)]
    media_number: Option<u32>,
    #[serde(default)]
    isrc: Option<String>,
    #[serde(default)]
    maximum_bit_depth: Option<u8>,
    #[serde(default)]
    maximum_sampling_rate: Option<f64>,
    #[serde(default)]
    performer: Option<Named>,
    #[serde(default)]
    album: Option<TrackAlbum>,
}

#[derive(Deserialize)]
struct TrackAlbum {
    #[serde(default)]
    title: String,
    #[serde(default)]
    artist: Option<Named>,
}

#[derive(Deserialize)]
struct Album {
    id: serde_json::Value,
    title: String,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    duration: Option<u32>,
    #[serde(default)]
    maximum_bit_depth: Option<u8>,
    #[serde(default)]
    maximum_sampling_rate: Option<f64>,
    #[serde(default)]
    artist: Option<Named>,
}

#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct StreamAnswer {
    #[serde(default)]
    url: String,
}

fn id_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn with_version(title: &str, version: Option<&str>) -> String {
    match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if !title.to_lowercase().contains(&v.to_lowercase()) => format!("{title} ({v})"),
        _ => title.to_owned(),
    }
}

fn flac_format(bits: Option<u8>, khz: Option<f64>) -> Format {
    let rate = khz.filter(|k| *k > 0.0).map(|k| (k * 1000.0).round() as u32);
    Format { bit_depth: bits.or(Some(16)), sample_rate: rate.or(Some(44_100)), ..Format::new(Codec::Flac) }
}

fn track_offer(t: &Track) -> Option<Offer> {
    let id = id_text(&t.id)?;
    let title = with_version(&t.title, t.version.as_deref());
    let artist = t
        .performer
        .as_ref()
        .map(|p| p.name.clone())
        .filter(|n| !n.is_empty())
        .or_else(|| t.album.as_ref().and_then(|a| a.artist.as_ref()).map(|a| a.name.clone()).filter(|n| !n.is_empty()));
    let album = t.album.as_ref().map(|a| a.title.clone()).filter(|s| !s.is_empty());
    Some(Offer {
        source: SourceKey::Junkyard,
        provider: "ARCOD".into(),
        id: format!("arcod:{id}"),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: Some(title),
        album,
        duration_ms: t.duration.and_then(|d| d.checked_mul(1000)),
        isrc: t.isrc.clone(),
        scope: OfferScope::Track,
        format: Some(flac_format(t.maximum_bit_depth, t.maximum_sampling_rate)),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("arcod:{id}"),
    })
}

fn album_offer(a: &Album) -> Option<Offer> {
    let id = id_text(&a.id)?;
    let title = with_version(&a.title, a.version.as_deref());
    let artist = a.artist.as_ref().map(|x| x.name.clone()).filter(|n| !n.is_empty());
    Some(Offer {
        source: SourceKey::Junkyard,
        provider: "ARCOD".into(),
        id: format!("arcod:album:{id}"),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: None,
        album: Some(title),
        duration_ms: a.duration.and_then(|d| d.checked_mul(1000)),
        isrc: None,
        scope: OfferScope::Album,
        format: Some(flac_format(a.maximum_bit_depth, a.maximum_sampling_rate)),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("arcod:album:{id}"),
    })
}

fn checked(reply: Reply) -> Result<String, SourceError> {
    let status = reqwest::StatusCode::from_u16(reply.status).unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_success() {
        return Ok(reply.body);
    }
    if is_bot_check(status, &reply.body) {
        return Err(SourceError::Blocked(crate::http::BOT_CHECK.into()));
    }
    if is_daily_limit(status, &reply.body) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        return Err(SourceError::RateLimited { retry_after: Some(until_utc_midnight(now)) });
    }
    match status {
        reqwest::StatusCode::TOO_MANY_REQUESTS => Err(SourceError::RateLimited { retry_after: reply.retry_after }),
        s => Err(SourceError::Http { status: s.as_u16() }),
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::source::Source;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fake_flac() -> Vec<u8> {
        let mut b = b"fLaC".to_vec();
        b.extend_from_slice(&[0u8; 80]);
        b
    }

    #[tokio::test]
    async fn searches_and_downloads_hires_album() {
        let server = MockServer::start().await;
        let json = |body: String| ResponseTemplate::new(200).set_body_raw(body, "application/json");
        Mock::given(path("/api/get-music"))
            .respond_with(json(
                r#"{
                    "success": true,
                    "data": {
                        "tracks": {"items": []},
                        "albums": {"items": [{
                            "id": "dqmn4omzk3ylm",
                            "title": "digital.castle",
                            "duration": 772,
                            "maximum_bit_depth": 24,
                            "maximum_sampling_rate": 48.0,
                            "artist": {"name": "nyan.mp3"}
                        }]}
                    }
                }"#
                .into(),
            ))
            .mount(&server)
            .await;
        Mock::given(path("/api/get-album"))
            .respond_with(json(
                r#"{
                    "success": true,
                    "data": {
                        "tracks": {"items": [
                            {"id": 473253586, "title": "бездомный король", "track_number": 1, "media_number": 1},
                            {"id": 473253587, "title": "друзья и подруги", "track_number": 2, "media_number": 1}
                        ]}
                    }
                }"#
                .into(),
            ))
            .mount(&server)
            .await;
        for id in [473253586, 473253587] {
            Mock::given(path(format!("/api/player/stream/{id}")))
                .respond_with(json(format!(
                    r#"{{"url":"{}/audio/{id}.flac","mimeType":"audio/flac","quality":27}}"#,
                    server.uri()
                )))
                .mount(&server)
                .await;
            Mock::given(path(format!("/audio/{id}.flac")))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(fake_flac()))
                .mount(&server)
                .await;
        }

        let backend = Arcod::with_pace(&[server.uri()], Duration::ZERO);
        let junkyard = super::super::Junkyard::of(vec![Arc::new(backend)]);
        let want = Want {
            artists: vec!["nyan.mp3".into()],
            album: Some("digital.castle".into()),
            scope: WantScope::Album,
            ..Want::default()
        };
        let found = junkyard.search(&want).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].handle, "arcod:album:dqmn4omzk3ylm");
        assert_eq!(found[0].format.as_ref().and_then(|f| f.bit_depth), Some(24));

        let dir = tempfile::tempdir().unwrap();
        let got = junkyard.fetch(&found[0], &want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 2);
        assert!(std::fs::read(&files[0]).unwrap().starts_with(b"fLaC"));
    }
}
