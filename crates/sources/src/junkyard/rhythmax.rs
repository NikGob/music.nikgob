//! «Rhythmax» (odskyler): a hifi API with its own Tidal accounts.
//! The catalogue is Tidal's own v1 API ([`super::tidal_cat`]), and each
//! track's audio comes as an MPEG-DASH manifest of FLAC frames remuxed into
//! a plain `.flac` without decoding anything. Supports both tracks and whole
//! albums.
//!
//! Temporary account pool dips (`active: 0`) or upstream 429 spikes pause
//! the base briefly (a few minutes) instead of triggering a 3–24h ban.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use nikgob_core::indexer::BoxFuture;
use nikgob_core::source::{Fetched, Offer, Progress, SourceError, Want, WantScope};

use crate::album::{Patience, fetch_each, left_out};
use crate::dash::{Plan, read_bytes, write_flac};
use crate::http::{client, safe_name};
use crate::instances::Instances;

use super::tidal_cat::{TidalCatalogue, Token, album_offer, checked, enc, id_text, quality_of, read_with, track_offer, with_version};
use super::{Backend, DEFAULT_RHYTHMAX};

/// The quality asked of the manifest: up to 24-bit Hi-Res FLAC. Tidal's
/// adaptive MPD lists every available tier; [`Plan::of`] picks the best
/// FLAC representation (24-bit hi-res when the track has one, CD FLAC
/// otherwise).
const QUALITY: &str = "HI_RES_LOSSLESS";
/// The base is probed at most this often.
const HEALTH_EVERY: Duration = Duration::from_secs(15 * 60);
/// One request to one site per this.
const PACE: Duration = Duration::from_secs(1);
/// Short retry pause when Rhythmax's account pool dips to zero active
/// accounts (recovered automatically when accounts rotate back).
const NO_ACTIVE_PAUSE: Duration = Duration::from_secs(3 * 60);
/// Short retry pause when Rhythmax reports upstream Tidal 429 inside a 500.
const UPSTREAM_429_PAUSE: Duration = Duration::from_secs(2 * 60);

pub struct Rhythmax {
    /// The bases asked, each with its own pause.
    instances: Instances,
    /// Shared Tidal v1 catalogue (search + album tracks).
    catalogue: TidalCatalogue,
    http: reqwest::Client,
    /// The file token and the base it came from.
    file_token: tokio::sync::Mutex<Option<(String, Token)>>,
    /// When the bases were last probed.
    probed: tokio::sync::Mutex<Option<Instant>>,
}

impl Rhythmax {
    /// The backend on `urls`.
    pub fn new(urls: &[String]) -> Self {
        let http = client();
        Self {
            instances: Instances::with_own(urls, DEFAULT_RHYTHMAX, true, PACE),
            catalogue: TidalCatalogue::new(http.clone(), PACE),
            http,
            file_token: tokio::sync::Mutex::new(None),
            probed: tokio::sync::Mutex::new(None),
        }
    }

    #[cfg(test)]
    fn with(urls: &[String], api: &str, token: &str, every: Duration) -> Self {
        let http = client();
        Self {
            instances: Instances::with_own(urls, DEFAULT_RHYTHMAX, true, every),
            catalogue: TidalCatalogue::with(http.clone(), api, token, every),
            http,
            file_token: tokio::sync::Mutex::new(None),
            probed: tokio::sync::Mutex::new(None),
        }
    }

    async fn health(&self) -> Result<(), SourceError> {
        let fresh = self.probed.lock().await.is_none_or(|t| t.elapsed() >= HEALTH_EVERY);
        if !fresh {
            if self.instances.is_empty() {
                return Err(SourceError::NotConfigured);
            }
            let urls = self.instances.urls();
            if urls.iter().all(|u| self.instances.paused(u)) {
                return Err(SourceError::RateLimited { retry_after: Some(NO_ACTIVE_PAUSE) });
            }
            return Ok(());
        }
        let http = &self.http;
        let r = self.instances.call(|base| async move { probe(http, &base).await.map(|()| base) }).await;
        if r.is_ok() {
            *self.probed.lock().await = Some(Instant::now());
        }
        r.map(|_| ())
    }

    /// The file token of `base`, fetched again when it is spent.
    async fn file_token(&self, base: &str) -> Result<String, SourceError> {
        let mut slot = self.file_token.lock().await;
        if let Some((from, token)) = slot.as_ref()
            && from == base
            && token.good()
        {
            return Ok(token.value.clone());
        }
        let reply = read_with(&self.http, &format!("{base}/token"), None).await?;
        let token = Token::of(&checked(reply)?)?;
        *slot = Some((base.to_owned(), token.clone()));
        Ok(token.value)
    }

    /// The manifest's `uri` of `id` on `base`, with the file token; a 401
    /// drops the token and asks once more.
    async fn manifest(&self, base: &str, id: &str) -> Result<String, SourceError> {
        let url = format!("{base}/manifests?id={}&quality={QUALITY}", enc(id));
        let mut again = true;
        loop {
            let token = self.file_token(base).await?;
            self.instances.wait().await;
            let reply = read_with(&self.http, &url, Some(&token)).await?;
            if reply.status == 401 && again {
                again = false;
                *self.file_token.lock().await = None;
                continue;
            }
            if reply.status == 500 && reply.body.contains("(429)") {
                return Err(SourceError::RateLimited { retry_after: Some(UPSTREAM_429_PAUSE) });
            }
            return manifest_uri(&checked(reply)?);
        }
    }

    /// The `.flac` of `id` from `base` into `dest`.
    async fn fetch_one(&self, base: &str, id: &str, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
        let uri = self.manifest(base, id).await?;
        crate::http::check_remote_url(&uri, &[base])?;
        let mpd = read_bytes(&self.http, &uri, None).await?;
        let plan = Plan::of(&mpd)?;
        crate::http::check_remote_url(&plan.init, &[base])?;
        crate::http::check_remote_url(&plan.segment(0), &[base])?;
        write_flac(&self.http, &plan, dest, progress).await
    }

    async fn fetch_track(&self, id: &str, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
        self.instances
            .call(|base| async move { self.fetch_one(&base, id, dest, progress).await })
            .await
    }
}

impl Backend for Rhythmax {
    fn name(&self) -> &'static str {
        "Rhythmax"
    }

    fn key(&self) -> &'static str {
        "rhythmax"
    }

    fn sites(&self) -> Vec<String> {
        self.instances.urls()
    }

    fn supports(&self, _scope: WantScope) -> bool {
        true
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            self.health().await?;
            let mut out: Vec<Offer> = match want.scope {
                WantScope::Track => self
                    .catalogue
                    .search_tracks(want)
                    .await?
                    .iter()
                    .filter_map(|i| track_offer("Rhythmax", "rhythmax", i, true))
                    .collect(),
                WantScope::Album => self
                    .catalogue
                    .search_albums(want)
                    .await?
                    .iter()
                    .filter_map(|i| album_offer("Rhythmax", "rhythmax", i, true))
                    .collect(),
            };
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
                .strip_prefix("rhythmax:")
                .ok_or_else(|| SourceError::Parse(format!("not a Rhythmax handle: {}", offer.handle)))?;
            if let Some(album_id) = rest.strip_prefix("album:") {
                let tracks = self.catalogue.album_tracks(album_id).await?;
                let mut rows: Vec<(String, String, String)> = Vec::new();
                for (idx, t) in tracks.iter().enumerate() {
                    if quality_of(t.audio_quality.as_deref(), t.media_metadata.as_ref(), true).is_none() {
                        continue;
                    }
                    let Some(id) = id_text(&t.id) else { continue };
                    let disc = t.volume_number.unwrap_or(1);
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
                        let quiet: Progress = Arc::new(|_, _| {});
                        let path = self.fetch_track(&id, &dest.join(format!("{name}.flac")), &quiet).await?;
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(n, Some(total_tracks));
                        Ok(path)
                    }
                })
                .await;
            }
            let name = safe_name(offer.track_title.as_deref().unwrap_or(&offer.title));
            let path = self.fetch_track(rest, &dest.join(format!("{name}.flac")), &progress).await?;
            Ok(Fetched::Files(vec![path]))
        })
    }
}

/// The manifest's `uri` in a `/manifests` answer: `data.data.attributes`
/// (the web app's shape) or `data.attributes` (one level up). A
/// presentation other than `FULL` is a preview, and there is no file.
fn manifest_uri(body: &str) -> Result<String, SourceError> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| SourceError::Parse(format!("a manifest: {e}")))?;
    let data = v.get("data").ok_or_else(|| SourceError::Parse("a manifest without data".into()))?;
    let attributes = data
        .get("data")
        .and_then(|d| d.get("attributes"))
        .or_else(|| data.get("attributes"))
        .ok_or_else(|| SourceError::Parse("a manifest without attributes".into()))?;
    let presentation = attributes.get("trackPresentation").and_then(serde_json::Value::as_str).unwrap_or("FULL");
    if presentation != "FULL" {
        return Err(SourceError::NothingToFetch);
    }
    attributes
        .get("uri")
        .and_then(serde_json::Value::as_str)
        .filter(|u| !u.is_empty())
        .map(str::to_owned)
        .ok_or(SourceError::NothingToFetch)
}

/// The health answer of a base: `active: 0` is a short rate-limit pause
/// ([`NO_ACTIVE_PAUSE`]) instead of a long bot-check ban.
async fn probe(http: &reqwest::Client, base: &str) -> Result<(), SourceError> {
    let body = checked(read_with(http, &format!("{base}/"), None).await?)?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("the health: {e}")))?;
    match v.get("active").and_then(serde_json::Value::as_u64) {
        Some(0) => Err(SourceError::RateLimited { retry_after: Some(NO_ACTIVE_PAUSE) }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use nikgob_core::model::score;
    use nikgob_core::source::{Source, SourceKey};
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::super::tidal_cat::TrackItem;

    /// One real item of `/search/tracks`, trimmed.
    const ITEM: &str = r#"{"id":172802834,"title":"Warum warum (Supraland Credits Song)","version":null,"duration":161,"trackNumber":1,"volumeNumber":1,"isrc":"DEHY11900690","audioQuality":"LOSSLESS","mediaMetadata":{"tags":["LOSSLESS"]},"artist":{"id":8563652,"name":"Con Fetti Pesto","type":"MAIN"},"artists":[{"id":8563652,"name":"Con Fetti Pesto","type":"MAIN"}],"album":{"id":172802830,"title":"Warum Warum (Supraland Credits Song)","cover":"f287eadb-b7d0-40a8-875a-d3fbe4bec7e6"}}"#;

    fn item(json: &str) -> TrackItem {
        serde_json::from_str(json).unwrap()
    }

    fn want() -> Want {
        Want {
            artists: vec!["Con Fetti Pesto".into()],
            title: Some("Warum warum (Supraland Credits Song)".into()),
            album: Some("Warum Warum (Supraland Credits Song)".into()),
            duration_ms: Some(161_000),
            ..Want::default()
        }
    }

    fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn init_segment() -> Vec<u8> {
        let mut streaminfo = vec![0x80, 0x00, 0x00, 0x22];
        streaminfo.extend_from_slice(&[0x11; 34]);
        let mut dfla = vec![0u8; 4];
        dfla.extend_from_slice(&streaminfo);
        let mut entry = vec![0u8; 28];
        entry.extend_from_slice(&boxed(b"dfLa", &dfla));
        let mut stsd = vec![0u8; 8];
        stsd.extend_from_slice(&boxed(b"fLaC", &entry));
        let stbl = boxed(b"stbl", &boxed(b"stsd", &stsd));
        let minf = boxed(b"minf", &stbl);
        let mdia = boxed(b"mdia", &minf);
        let trak = boxed(b"trak", &mdia);
        let mut out = boxed(b"ftyp", b"isom");
        out.extend_from_slice(&boxed(b"moov", &trak));
        out
    }

    fn media_segment(frames: &[u8]) -> Vec<u8> {
        let mut out = boxed(b"moof", b"mfhd");
        out.extend_from_slice(&boxed(b"mdat", frames));
        out
    }

    fn progress() -> Progress {
        Arc::new(|_, _| {})
    }

    #[test]
    fn a_token_that_claims_forever_is_capped() {
        assert!(Token::of(r#"{"access_token":"x","expires_in":18446744073709551615}"#).is_ok());
    }

    #[test]
    fn a_catalogue_item_becomes_an_offer() {
        let offer = track_offer("Rhythmax", "rhythmax", &item(ITEM), true).unwrap();
        assert_eq!(offer.source, SourceKey::Junkyard);
        assert_eq!(offer.provider, "Rhythmax");
        assert_eq!(offer.handle, "rhythmax:172802834");
        assert_eq!(offer.title, "Con Fetti Pesto — Warum warum (Supraland Credits Song)");
        assert_eq!(offer.artist.as_deref(), Some("Con Fetti Pesto"));
        assert_eq!(offer.album.as_deref(), Some("Warum Warum (Supraland Credits Song)"));
        assert_eq!(offer.duration_ms, Some(161_000));
        assert_eq!(offer.isrc.as_deref(), Some("DEHY11900690"));
        assert!(offer.lossless());
        assert_eq!(offer.quality(), score::CD_LOSSLESS);
        assert_eq!(offer.format.unwrap().label(), "FLAC");

        let tagged_hires = item(
            r#"{"id":68714461,"title":"Dreams","audioQuality":"LOSSLESS","mediaMetadata":{"tags":["LOSSLESS","HIRES_LOSSLESS"]}}"#,
        );
        let hires_offer = track_offer("Rhythmax", "rhythmax", &tagged_hires, true).unwrap();
        assert_eq!(hires_offer.quality(), score::HI_RES_LOSSLESS);
        assert_eq!(hires_offer.format.as_ref().and_then(|f| f.bit_depth), Some(24));
        assert_eq!(hires_offer.format.as_ref().and_then(|f| f.sample_rate), None);

        let versioned = item(r#"{"id":7,"title":"Avant","version":"Remastered","audioQuality":"HI_RES_LOSSLESS"}"#);
        let versioned_offer = track_offer("Rhythmax", "rhythmax", &versioned, true).unwrap();
        assert_eq!(versioned_offer.track_title.as_deref(), Some("Avant (Remastered)"));
        assert_eq!(versioned_offer.quality(), score::HI_RES_LOSSLESS);

        let legacy_mqa = item(r#"{"id":9,"title":"Legacy","audioQuality":"HI_RES","mediaMetadata":{"tags":["LOSSLESS","HIRES_LOSSLESS"]}}"#);
        assert_eq!(track_offer("Rhythmax", "rhythmax", &legacy_mqa, true).unwrap().quality(), score::HI_RES_LOSSLESS);

        let lossy = item(r#"{"id":8,"title":"Avant","audioQuality":"HIGH"}"#);
        assert!(track_offer("Rhythmax", "rhythmax", &lossy, true).is_none(), "no lossless version: no offer");
        let atmos_only = item(r#"{"id":10,"title":"Dreams","audioQuality":"LOW","mediaMetadata":{"tags":["DOLBY_ATMOS"]}}"#);
        assert!(track_offer("Rhythmax", "rhythmax", &atmos_only, true).is_none(), "Dolby Atmos without FLAC: no offer");
    }

    #[test]
    fn a_preview_is_no_file() {
        let full = r#"{"data":{"data":{"attributes":{"trackPresentation":"FULL","uri":"https://im-fa.manifest.tidal.com/1/manifests/x.mpd?token=1"}}}}"#;
        assert_eq!(manifest_uri(full).unwrap(), "https://im-fa.manifest.tidal.com/1/manifests/x.mpd?token=1");
        let one_up = r#"{"data":{"attributes":{"trackPresentation":"FULL","uri":"https://im-fa.manifest.tidal.com/1/manifests/y.mpd"}}}"#;
        assert_eq!(manifest_uri(one_up).unwrap(), "https://im-fa.manifest.tidal.com/1/manifests/y.mpd");
        let preview = r#"{"data":{"data":{"attributes":{"trackPresentation":"PREVIEW","uri":"https://x/y.mpd"}}}}"#;
        assert_eq!(manifest_uri(preview).unwrap_err(), SourceError::NothingToFetch);
        let no_uri = r#"{"data":{"data":{"attributes":{"trackPresentation":"FULL"}}}}"#;
        assert_eq!(manifest_uri(no_uri).unwrap_err(), SourceError::NothingToFetch);
    }

    #[tokio::test]
    async fn zero_active_accounts_is_a_short_rate_limit_not_a_long_ban() {
        let server = MockServer::start().await;
        Mock::given(path("/"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(r#"{"accounts":44,"active":0}"#, "application/json"))
            .mount(&server)
            .await;
        let err = probe(&client(), &server.uri()).await.unwrap_err();
        assert_eq!(err, SourceError::RateLimited { retry_after: Some(NO_ACTIVE_PAUSE) });
    }

    #[tokio::test]
    async fn the_whole_chain_gives_a_flac_for_track_and_album() {
        let server = MockServer::start().await;
        let json = |body: String| ResponseTemplate::new(200).set_body_raw(body, "application/json");
        let init = init_segment();
        let (first, second) = (media_segment(b"frame-one"), media_segment(b"frame-two"));
        let adaptive_mpd = format!(
            concat!(
                r#"<MPD type="static" mediaPresentationDuration="PT0M2S"><Period><AdaptationSet>"#,
                r#"<Representation id="HEAACV1" codecs="mp4a.40.5" bandwidth="96000" audioSamplingRate="44100"><SegmentTemplate timescale="44100" initialization="{u}/aac/0.mp4" media="{u}/aac/$Number$.mp4" startNumber="1"><SegmentTimeline><S d="1"/></SegmentTimeline></SegmentTemplate></Representation>"#,
                r#"<Representation id="FLAC,44100,16" codecs="flac" bandwidth="860000" audioSamplingRate="44100"><SegmentTemplate timescale="44100" initialization="{u}/cd/0.mp4" media="{u}/cd/$Number$.mp4" startNumber="1"><SegmentTimeline><S d="1"/></SegmentTimeline></SegmentTemplate></Representation>"#,
                r#"<Representation id="FLAC_HIRES,96000,24" codecs="flac" bandwidth="2726352" audioSamplingRate="96000"><SegmentTemplate timescale="96000" initialization="{u}/hires/0.mp4" media="{u}/hires/$Number$.mp4" startNumber="1"><SegmentTimeline><S d="1"/><S d="1"/></SegmentTimeline></SegmentTemplate></Representation>"#,
                r#"</AdaptationSet></Period></MPD>"#,
            ),
            u = server.uri()
        );
        let mocks: Vec<(&str, ResponseTemplate)> = vec![
            ("/", json(r#"{"accounts":22,"active":17}"#.into())),
            ("/token", json(r#"{"access_token":"file-token","client_name":"Rhythmax by ODSkyler","expires_in":600}"#.into())),
            (
                "/cat-token",
                json(r#"{"access_token":"cat-token","clientName":"x","expires_in":14400,"scope":"","token_type":"Bearer"}"#.into()),
            ),
            ("/v1/search/tracks", json(format!(r#"{{"items":[{ITEM}],"totalNumberOfItems":1}}"#))),
            (
                "/v1/search/albums",
                json(r#"{"items":[{"id":172802830,"title":"Warum Warum (Supraland Credits Song)","numberOfTracks":1,"duration":161,"audioQuality":"LOSSLESS","artist":{"name":"Con Fetti Pesto"}}]}"#.into()),
            ),
            ("/v1/albums/172802830/tracks", json(format!(r#"{{"items":[{ITEM}],"totalNumberOfItems":1}}"#))),
            ("/track.mpd", ResponseTemplate::new(200).set_body_raw(adaptive_mpd, "application/dash+xml")),
            ("/hires/0.mp4", ResponseTemplate::new(200).set_body_bytes(init)),
            ("/hires/1.mp4", ResponseTemplate::new(200).set_body_bytes(first)),
            ("/hires/2.mp4", ResponseTemplate::new(200).set_body_bytes(second)),
        ];
        for (at, body) in mocks {
            Mock::given(path(at)).respond_with(body).mount(&server).await;
        }
        Mock::given(path("/manifests"))
            .and(query_param("quality", "HI_RES_LOSSLESS"))
            .respond_with(json(format!(
                r#"{{"data":{{"data":{{"attributes":{{"trackPresentation":"FULL","uri":"{}/track.mpd"}}}}}}}}"#,
                server.uri()
            )))
            .mount(&server)
            .await;
        let backend = Rhythmax::with(
            &[server.uri()],
            &format!("{}/v1", server.uri()),
            &format!("{}/cat-token", server.uri()),
            Duration::ZERO,
        );
        let junkyard = super::super::Junkyard::of(vec![Arc::new(backend)]);
        let found = junkyard.search(&want()).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].handle, "rhythmax:172802834");
        let dir = tempfile::tempdir().unwrap();
        let got = junkyard.fetch(&found[0], &want(), dir.path(), progress()).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].file_name().unwrap().to_string_lossy(), "Warum warum (Supraland Credits Song).flac");
        let bytes = std::fs::read(&files[0]).unwrap();
        assert!(bytes.starts_with(b"fLaC"), "a FLAC file");
        assert!(bytes.ends_with(b"frame-two"), "the last segment's frames");
        assert!(bytes.windows(9).any(|w| w == b"frame-one".as_slice()), "the first segment's frames");

        let album_want = Want { scope: WantScope::Album, title: None, ..want() };
        let albums = junkyard.search(&album_want).await.unwrap();
        assert_eq!(albums.len(), 1);
        assert_eq!(albums[0].handle, "rhythmax:album:172802830");
        let got = junkyard.fetch(&albums[0], &album_want, dir.path(), progress()).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1);
        assert!(std::fs::read(&files[0]).unwrap().starts_with(b"fLaC"));
    }
}
