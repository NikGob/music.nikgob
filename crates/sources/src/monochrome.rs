//! Monochrome's direct FLAC track streamer (`tracks.monochrome.st`):
//! `GET /search?q=` lists tracks and releases, `GET /releases/{releaseId}`
//! lists an album's tracks, and `GET /track/{trackId}` streams the raw
//! unencrypted `.flac` file directly without authentication or bot checks.
//!
//! Cold cache misses (`x-cache: MISS`) on `/track/{id}` can occasionally
//! close early on the first attempt while the upstream populates its cache,
//! so a truncated or transient transfer is retried once cleanly.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nikgob_core::indexer::BoxFuture;
use nikgob_core::model::Codec;
use nikgob_core::source::{Fetched, Format, Offer, OfferScope, Progress, Source, SourceError, SourceKey, Want, WantScope};
use serde::Deserialize;

use crate::album::{Patience, fetch_each, left_out};
use crate::http::{BROWSER_UA, Reply, client, is_bot_check, is_daily_limit, read, safe_name, save, unreachable, until_utc_midnight};
use crate::instances::Instances;
use crate::sniff;
use crate::text::catalogue_queries;

/// The official Monochrome Track Streamer (replaced `hifi-api` in 2026).
pub const DEFAULT_INSTANCES: &[&str] = &["https://tracks.monochrome.st"];
/// How often the instances are probed before a wish asks them.
const HEALTH_EVERY: Duration = Duration::from_secs(30 * 60);
/// Shorter read timeout for track streaming so stalled cold-cache responses
/// fail fast and let other sources take over instead of blocking a slot.
const STREAM_READ_TIMEOUT: Duration = Duration::from_secs(18);

pub struct Monochrome {
    instances: Instances,
    http: reqwest::Client,
    stream_http: reqwest::Client,
    checked: Mutex<Option<Instant>>,
}

fn stream_client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .read_timeout(STREAM_READ_TIMEOUT)
        .tcp_nodelay(true)
        .user_agent(BROWSER_UA)
        .build()
        .unwrap_or_else(|_| client())
}

impl Monochrome {
    pub fn new(urls: &[String]) -> Self {
        Self::with_pace(urls, Duration::from_millis(1200))
    }

    pub fn with_pace(urls: &[String], every: Duration) -> Self {
        let own = urls.iter().any(|u| !u.trim().is_empty());
        Self::from_list(urls, own, every)
    }

    pub fn from_list(urls: &[String], own: bool, every: Duration) -> Self {
        Self {
            instances: Instances::with_own(urls, DEFAULT_INSTANCES, own, every),
            http: client(),
            stream_http: stream_client(),
            checked: Mutex::new(None),
        }
    }

    pub fn set_instances(&self, urls: &[String], own: bool) {
        self.instances.apply(urls, DEFAULT_INSTANCES, own);
        *self.checked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub fn set_instances_async(&self, urls: &[String], own: bool) {
        self.set_instances(urls, own);
    }

    pub fn instances_now(&self) -> (Vec<String>, bool) {
        (self.instances.urls(), self.instances.is_own())
    }

    async fn health(&self) -> Result<(), SourceError> {
        let fresh = self.checked.lock().unwrap_or_else(std::sync::PoisonError::into_inner).is_none_or(|t| t.elapsed() >= HEALTH_EVERY);
        if !fresh {
            if self.instances.is_empty() {
                return Err(SourceError::NotConfigured);
            }
            let urls = self.instances.urls();
            if urls.iter().all(|u| self.instances.paused(u)) {
                return Err(SourceError::Blocked("every Monochrome instance is sitting out".into()));
            }
            return Ok(());
        }
        let http = &self.http;
        let r = self
            .instances
            .call(|base| async move {
                let body = checked(read(http, &format!("{base}/health")).await?)?;
                let h: Health = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("monochrome health: {e}")))?;
                if h.status.eq_ignore_ascii_case("ok") {
                    Ok(base)
                } else {
                    Err(SourceError::Unreachable(format!("monochrome health status: {}", h.status)))
                }
            })
            .await;
        if r.is_ok() {
            *self.checked.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Instant::now());
        }
        r.map(|_| ())
    }

    async fn search_one(&self, query: &str) -> Result<SearchAnswer, SourceError> {
        let path = format!("/search?q={}", enc(query));
        let http = &self.http;
        self.instances
            .call(|base| {
                let path = path.clone();
                async move {
                    let body = checked(read(http, &format!("{base}{path}")).await?)?;
                    serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("monochrome search: {e}")))
                }
            })
            .await
    }

    async fn release(&self, release_id: &str) -> Result<ReleaseDetail, SourceError> {
        let path = format!("/releases/{}", enc(release_id));
        let http = &self.http;
        self.instances
            .call(|base| {
                let path = path.clone();
                async move {
                    let body = checked(read(http, &format!("{base}{path}")).await?)?;
                    serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("monochrome release: {e}")))
                }
            })
            .await
    }

    async fn fetch_track(&self, track_id: &str, dest: &Path, progress: Progress) -> Result<PathBuf, SourceError> {
        let path = format!("/track/{}", enc(track_id));
        let http = &self.stream_http;
        self.instances
            .call(|base| {
                let path = path.clone();
                let progress = progress.clone();
                async move {
                    let url = format!("{base}{path}");
                    // Cold cache misses occasionally truncate the first response immediately;
                    // retry once on early truncation/disconnect, but fail fast on a full read timeout.
                    let first = download_checked(http, &url, dest, progress.clone()).await;
                    match first {
                        Ok(p) => Ok(p),
                        Err(SourceError::Unreachable(ref msg)) if msg != "timed out" => {
                            tokio::time::sleep(Duration::from_millis(600)).await;
                            download_checked(http, &url, dest, progress).await
                        }
                        Err(e) => Err(e),
                    }
                }
            })
            .await
    }
}

async fn download_checked(http: &reqwest::Client, url: &str, dest: &Path, progress: Progress) -> Result<PathBuf, SourceError> {
    let resp = http.get(url).send().await.map_err(unreachable)?;
    let status = resp.status();
    if matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN) {
        let body = crate::http::read_text_capped(resp, crate::http::MAX_TEXT_BYTES)
            .await
            .unwrap_or_default();
        if is_bot_check(status, &body) {
            return Err(SourceError::Blocked(crate::http::BOT_CHECK.into()));
        }
        let reason = if body.contains("SESSION_REQUIRED") {
            "session required"
        } else if status == reqwest::StatusCode::UNAUTHORIZED {
            "unauthorized"
        } else {
            "forbidden"
        };
        return Err(SourceError::Blocked(reason.into()));
    }
    let saved = save(resp, dest, &progress).await?;
    let meta = tokio::fs::metadata(&saved).await.map_err(|e| SourceError::Io(e.to_string()))?;
    if meta.len() < 64 {
        let _ = tokio::fs::remove_file(&saved).await;
        return Err(SourceError::Unreachable("truncated audio stream".into()));
    }
    sniff::named_by_bytes(&saved).await
}

#[derive(Deserialize)]
struct Health {
    #[serde(default)]
    status: String,
}

#[derive(Deserialize, Default)]
struct SearchAnswer {
    #[serde(default)]
    tracks: Vec<SearchTrack>,
    #[serde(default)]
    releases: Vec<SearchRelease>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchTrack {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    track_id: Option<String>,
    title: String,
    #[serde(default)]
    artist_names: Vec<String>,
    #[serde(default)]
    artists: Vec<ArtistRef>,
    #[serde(default)]
    duration: Option<u32>,
    #[serde(default)]
    duration_ms: Option<u32>,
    #[serde(default)]
    isrc: Option<String>,
    #[serde(default = "yes")]
    playable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SearchRelease {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    release_id: Option<String>,
    title: String,
    #[serde(default)]
    artist_names: Vec<String>,
    #[serde(default)]
    artists: Vec<ArtistRef>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseDetail {
    #[serde(default)]
    tracks: Vec<ReleaseTrack>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReleaseTrack {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    track_id: Option<String>,
    title: String,
    #[serde(default)]
    disc_number: Option<u32>,
    #[serde(default)]
    track_number: Option<u32>,
    #[serde(default = "yes")]
    playable: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ArtistRef {
    #[serde(default)]
    name: String,
    #[serde(default)]
    display_name: String,
}

fn yes() -> bool {
    true
}

fn first_artist(names: &[String], refs: &[ArtistRef]) -> Option<String> {
    let mut out: Vec<String> = Vec::new();
    for s in names.iter().map(|s| s.trim()).filter(|s| !s.is_empty()) {
        if !out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
            out.push(s.to_owned());
        }
    }
    if out.is_empty() {
        for a in refs {
            let s = if !a.name.trim().is_empty() { a.name.trim() } else { a.display_name.trim() };
            if !s.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(s)) {
                out.push(s.to_owned());
            }
        }
    }
    (!out.is_empty()).then(|| out.join(", "))
}

fn cd_flac() -> Format {
    Format { bit_depth: Some(16), sample_rate: Some(44_100), ..Format::new(Codec::Flac) }
}

fn track_offer(t: &SearchTrack) -> Option<Offer> {
    if !t.playable {
        return None;
    }
    let id = t.track_id.as_deref().or(t.id.as_deref()).map(str::trim).filter(|s| !s.is_empty())?;
    let artist = first_artist(&t.artist_names, &t.artists);
    let duration_ms = t.duration_ms.or(t.duration);
    Some(Offer {
        source: SourceKey::Monochrome,
        provider: "Monochrome".into(),
        id: format!("monochrome:{id}"),
        title: format!("{} — {}", artist.as_deref().unwrap_or("?"), t.title),
        artist,
        track_title: Some(t.title.clone()),
        album: None,
        duration_ms,
        isrc: t.isrc.clone().filter(|s| !s.trim().is_empty()),
        scope: OfferScope::Track,
        format: Some(cd_flac()),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: id.to_owned(),
    })
}

fn release_offer(r: &SearchRelease) -> Option<Offer> {
    let id = r.release_id.as_deref().or(r.id.as_deref()).map(str::trim).filter(|s| !s.is_empty())?;
    let artist = first_artist(&r.artist_names, &r.artists);
    Some(Offer {
        source: SourceKey::Monochrome,
        provider: "Monochrome".into(),
        id: format!("monochrome:album:{id}"),
        title: format!("{} — {}", artist.as_deref().unwrap_or("?"), r.title),
        artist,
        track_title: None,
        album: Some(r.title.clone()),
        duration_ms: None,
        isrc: None,
        scope: OfferScope::Album,
        format: Some(cd_flac()),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("album:{id}"),
    })
}

impl Source for Monochrome {
    fn key(&self) -> SourceKey {
        SourceKey::Monochrome
    }

    fn name(&self) -> &str {
        "Monochrome"
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            self.health().await?;
            let mut out: Vec<Offer> = Vec::new();
            for q in catalogue_queries(want) {
                let ans = self.search_one(&q).await?;
                match want.scope {
                    WantScope::Track => {
                        out.extend(ans.tracks.iter().filter_map(track_offer));
                    }
                    WantScope::Album => {
                        out.extend(ans.releases.iter().filter_map(release_offer));
                    }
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
            if let Some(release_id) = offer.handle.strip_prefix("album:") {
                let detail = self.release(release_id).await?;
                let mut rows: Vec<(String, String, String)> = Vec::new();
                for (idx, t) in detail.tracks.iter().enumerate() {
                    if !t.playable {
                        continue;
                    }
                    let Some(id) = t.track_id.as_deref().or(t.id.as_deref()).map(str::trim).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    let disc = t.disc_number.unwrap_or(1);
                    let num = t.track_number.unwrap_or(idx as u32 + 1);
                    let prefix = if disc > 1 { format!("{disc}-{num:02}") } else { format!("{num:02}") };
                    let name = format!("{prefix} - {}", safe_name(&t.title));
                    rows.push((id.to_owned(), name, t.title.clone()));
                }
                let todo = left_out(rows, &want.got);
                let total_tracks = todo.len() as u64;
                let done = Arc::new(AtomicU64::new(0));
                return fetch_each(todo, Patience::default(), |id, name| {
                    let done = done.clone();
                    let progress = progress.clone();
                    async move {
                        let path = self.fetch_track(&id, &dest.join(format!("{name}.flac")), Arc::new(|_, _| {})).await?;
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(n, Some(total_tracks));
                        Ok(path)
                    }
                })
                .await;
            }
            let name = safe_name(offer.track_title.as_deref().unwrap_or(&offer.title));
            let path = self.fetch_track(&offer.handle, &dest.join(format!("{name}.flac")), progress).await?;
            Ok(Fetched::Files(vec![path]))
        })
    }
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
        reqwest::StatusCode::UNAUTHORIZED => Err(SourceError::Blocked(
            if reply.body.contains("SESSION_REQUIRED") { "session required" } else { "unauthorized" }.into(),
        )),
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
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fake_flac() -> Vec<u8> {
        let mut b = b"fLaC".to_vec();
        b.extend_from_slice(&[0u8; 80]);
        b
    }

    #[tokio::test]
    async fn searches_and_downloads_album_and_track() {
        let server = MockServer::start().await;
        let json = |body: &str| ResponseTemplate::new(200).set_body_raw(body.to_owned(), "application/json");
        Mock::given(path("/health"))
            .respond_with(json(r#"{"cache":{"size":100},"status":"ok"}"#))
            .mount(&server)
            .await;
        Mock::given(path("/search"))
            .respond_with(json(
                r#"{
                    "tracks": [{
                        "trackId": "169144765000974336",
                        "title": "У батарей",
                        "artistNames": ["nyan.mp3"],
                        "duration": 105200,
                        "isrc": "RUAGW2401905",
                        "playable": true
                    }],
                    "releases": [{
                        "releaseId": "252726969278861312",
                        "title": "nyan.pop",
                        "artistNames": ["nyan.mp3"]
                    }]
                }"#,
            ))
            .mount(&server)
            .await;
        Mock::given(path("/releases/252726969278861312"))
            .respond_with(json(
                r#"{
                    "releaseId": "252726969278861312",
                    "title": "nyan.pop",
                    "tracks": [
                        {"trackId": "101", "title": "Забывал", "discNumber": 1, "trackNumber": 1, "playable": true},
                        {"trackId": "102", "title": "Ну-ну-ну", "discNumber": 1, "trackNumber": 2, "playable": true}
                    ]
                }"#,
            ))
            .mount(&server)
            .await;
        for id in ["169144765000974336", "101", "102"] {
            Mock::given(path(format!("/track/{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(fake_flac()))
                .mount(&server)
                .await;
        }

        let src = Monochrome::from_list(&[server.uri()], true, Duration::ZERO);
        let track_want = Want {
            artists: vec!["nyan.mp3".into()],
            title: Some("У батарей".into()),
            duration_ms: Some(105_200),
            ..Want::default()
        };
        let tracks = src.search(&track_want).await.unwrap();
        assert_eq!(tracks.len(), 1);
        assert_eq!(tracks[0].source, SourceKey::Monochrome);
        assert_eq!(tracks[0].isrc.as_deref(), Some("RUAGW2401905"));
        assert!(tracks[0].lossless());
        let dir = tempfile::tempdir().unwrap();
        let got = src.fetch(&tracks[0], &track_want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1);
        assert!(std::fs::read(&files[0]).unwrap().starts_with(b"fLaC"));

        let album_want = Want {
            artists: vec!["nyan.mp3".into()],
            album: Some("nyan.pop".into()),
            scope: WantScope::Album,
            got: vec!["Забывал".into()],
            ..Want::default()
        };
        let albums = src.search(&album_want).await.unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].handle, "album:252726969278861312");
        let got = src.fetch(&albums[0], &album_want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1, "already-got track skipped");
        assert!(files[0].file_name().unwrap().to_string_lossy().contains("Ну-ну-ну"));
    }

    #[tokio::test]
    async fn session_required_401_blocks_instance_immediately() {
        let server = MockServer::start().await;
        let json = |body: &str| ResponseTemplate::new(200).set_body_raw(body.to_owned(), "application/json");
        Mock::given(path("/health"))
            .respond_with(json(r#"{"status":"ok"}"#))
            .mount(&server)
            .await;
        Mock::given(path("/search"))
            .respond_with(json(
                r#"{"tracks":[{"trackId":"42","title":"Song","artistNames":["Artist"],"playable":true}],"releases":[]}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(path("/track/42"))
            .respond_with(ResponseTemplate::new(401).set_body_raw(r#"{"error":"SESSION_REQUIRED"}"#, "application/json"))
            .mount(&server)
            .await;

        let src = Monochrome::from_list(&[server.uri()], true, Duration::ZERO);
        let want = Want { artists: vec!["Artist".into()], title: Some("Song".into()), ..Want::default() };
        let offers = src.search(&want).await.unwrap();
        assert_eq!(offers.len(), 1);
        let dir = tempfile::tempdir().unwrap();
        let err = src.fetch(&offers[0], &want, dir.path(), Arc::new(|_, _| {})).await.unwrap_err();
        assert!(matches!(err, SourceError::Blocked(ref msg) if msg == "session required"), "got {err:?}");
        // Breaker must immediately pause the instance so follow-up searches stop returning dead offers.
        let again = src.search(&want).await.unwrap_err();
        assert!(matches!(again, SourceError::Blocked(_)), "expected paused breaker, got {again:?}");
    }
}
