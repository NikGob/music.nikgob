//! «Rhythmax» (odskyler): a hifi API with its own Tidal accounts, the one
//! site of this class that answered without a check when the source was
//! written. It is not the hifi-api protocol of [`crate::tidal`]: the
//! catalogue is Tidal's own v1 API, asked with a token a Cloudflare Worker
//! hands out, and the file comes as an MPEG-DASH manifest of FLAC frames
//! that is remuxed here into a plain `.flac` without decoding anything.
//!
//! Two tokens, both free and both cached until shortly before they expire:
//! the catalogue one ([`CATALOGUE_TOKEN`]) and the file one (`{base}/token`).
//! A 401 drops the cached token and asks once more.
//!
//! The manifest's `uri` is a static MPD: an initialization segment (an
//! `ftyp` + `moov` whose `stsd` carries the FLAC `dfLa` metadata blocks)
//! and numbered media segments whose `mdat` payloads are the FLAC frames in
//! order. The `.flac` is `fLaC`, the `dfLa` blocks, then every payload.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nikgob_core::indexer::BoxFuture;
use nikgob_core::model::Codec;
use nikgob_core::source::{Fetched, Format, Offer, OfferScope, Progress, SourceError, SourceKey, Want, WantScope};
use serde::Deserialize;

use crate::dash::{Plan, classify, read_bytes, write_flac};
use crate::http::{PAGE_TIMEOUT, Pace, Reply, client, safe_name, unreachable};
use crate::instances::Instances;
use crate::text::catalogue_queries;

use super::{Backend, DEFAULT_RHYTHMAX};

/// Where the catalogue token comes from: a Cloudflare Worker, free, no
/// account of ours.
const CATALOGUE_TOKEN: &str = "https://auth.odskyler.workers.dev/token";
/// Tidal's own catalogue, as the web app asks it.
const CATALOGUE: &str = "https://api.tidal.com/v1";
/// The quality asked of the manifest: up to 24-bit Hi-Res FLAC. Tidal's
/// adaptive MPD lists every available tier; [`Plan::of`] picks the best
/// FLAC representation (24-bit hi-res when the track has one, CD FLAC
/// otherwise).
const QUALITY: &str = "HI_RES_LOSSLESS";
/// A token is fetched again this long before it expires.
const TOKEN_SLACK: Duration = Duration::from_secs(30);
/// A token is never trusted for longer than this, whatever it says: an
/// `expires_in` of `u64::MAX` is not a date.
const LONGEST_TOKEN: Duration = Duration::from_secs(24 * 3600);
/// The base is probed at most this often.
const HEALTH_EVERY: Duration = Duration::from_secs(30 * 60);
/// One request to one site per this.
const PACE: Duration = Duration::from_secs(1);

/// A token and when it stops being good.
#[derive(Clone)]
struct Token {
    value: String,
    until: Instant,
}

#[derive(Deserialize)]
struct TokenAnswer {
    access_token: String,
    #[serde(default)]
    expires_in: u64,
}

impl Token {
    fn of(body: &str) -> Result<Self, SourceError> {
        let answer: TokenAnswer = serde_json::from_str(body).map_err(|e| SourceError::Parse(format!("a token: {e}")))?;
        let life = Duration::from_secs(answer.expires_in).min(LONGEST_TOKEN).saturating_sub(TOKEN_SLACK);
        Ok(Self { value: answer.access_token, until: Instant::now() + life })
    }

    fn good(&self) -> bool {
        self.until > Instant::now()
    }
}

#[derive(Deserialize)]
struct Found {
    #[serde(default)]
    items: Vec<Item>,
}

/// One track of Tidal's catalogue answer.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: serde_json::Value,
    title: String,
    #[serde(default)]
    version: Option<String>,
    /// Seconds.
    #[serde(default)]
    duration: Option<u32>,
    #[serde(default)]
    isrc: Option<String>,
    #[serde(default)]
    audio_quality: Option<String>,
    #[serde(default)]
    media_metadata: Option<MediaMetadata>,
    #[serde(default)]
    artist: Option<Named>,
    #[serde(default)]
    album: Option<Album>,
}

#[derive(Deserialize, Default)]
struct MediaMetadata {
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct Named {
    #[serde(default)]
    name: String,
}

#[derive(Deserialize)]
struct Album {
    #[serde(default)]
    title: String,
}

pub struct Rhythmax {
    /// The bases asked, each with its own pause.
    instances: Instances,
    /// One request to Tidal's catalogue per this.
    catalogue: Pace,
    http: reqwest::Client,
    /// The catalogue's address and its token's, the built-in ones or a
    /// test's.
    api: String,
    token_url: String,
    catalogue_token: tokio::sync::Mutex<Option<Token>>,
    /// The file token and the base it came from.
    file_token: tokio::sync::Mutex<Option<(String, Token)>>,
    /// When the bases were last probed.
    probed: tokio::sync::Mutex<Option<Instant>>,
}

impl Rhythmax {
    /// The backend on `urls`, asking Tidal's catalogue with the token
    /// `auth.odskyler.workers.dev` hands out.
    pub fn new(urls: &[String]) -> Self {
        Self::with(urls, CATALOGUE, CATALOGUE_TOKEN, PACE)
    }

    /// `api` and `token` are the catalogue's addresses and `every` the pace
    /// between requests: the built-in ones, or a test's.
    fn with(urls: &[String], api: &str, token: &str, every: Duration) -> Self {
        Self {
            instances: Instances::with_own(urls, DEFAULT_RHYTHMAX, true, every),
            catalogue: Pace::new(every),
            http: client(),
            api: api.trim_end_matches('/').to_owned(),
            token_url: token.to_owned(),
            catalogue_token: tokio::sync::Mutex::new(None),
            file_token: tokio::sync::Mutex::new(None),
            probed: tokio::sync::Mutex::new(None),
        }
    }

    /// The bases are probed at most every [`HEALTH_EVERY`], so one whose
    /// accounts are all gone is skipped before a wish asks it. Between
    /// probes nothing is asked: a call through [`Instances`] would count as
    /// an answer and wipe the strikes of a base that is failing.
    async fn health(&self) -> Result<(), SourceError> {
        let fresh = self.probed.lock().await.is_none_or(|t| t.elapsed() >= HEALTH_EVERY);
        if !fresh {
            if self.instances.is_empty() {
                return Err(SourceError::NotConfigured);
            }
            let urls = self.instances.urls();
            if urls.iter().all(|u| self.instances.paused(u)) {
                return Err(SourceError::Blocked("every base is sitting out".into()));
            }
            return Ok(());
        }
        let http = &self.http;
        let r = self.instances.call(|base| async move { probe(http, &base).await.map(|()| base) }).await;
        // A probe that failed is asked again on the next wish; the base's
        // own pause keeps that from being a request every time.
        if r.is_ok() {
            *self.probed.lock().await = Some(Instant::now());
        }
        r.map(|_| ())
    }

    /// The catalogue token, fetched again when it is spent.
    async fn catalogue_token(&self) -> Result<String, SourceError> {
        let mut slot = self.catalogue_token.lock().await;
        if let Some(token) = slot.as_ref().filter(|t| t.good()) {
            return Ok(token.value.clone());
        }
        let reply = read_with(&self.http, &self.token_url, None).await?;
        let token = Token::of(&checked(reply)?)?;
        *slot = Some(token.clone());
        Ok(token.value)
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

    /// Tidal's catalogue answer for `query`, with the catalogue token; a
    /// 401 drops the token and asks once more.
    async fn tracks(&self, query: &str) -> Result<Found, SourceError> {
        let url = format!("{}/search/tracks?query={}&limit=25&offset=0&countryCode=US", self.api, enc(query));
        let mut again = true;
        loop {
            let token = self.catalogue_token().await?;
            self.catalogue.wait().await;
            let reply = read_with(&self.http, &url, Some(&token)).await?;
            if reply.status == 401 && again {
                again = false;
                *self.catalogue_token.lock().await = None;
                continue;
            }
            let body = checked(reply)?;
            return serde_json::from_str(&body).map_err(|e| SourceError::Parse(e.to_string()));
        }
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
            return manifest_uri(&checked(reply)?);
        }
    }

    /// The `.flac` of `id` from `base` into `dest`.
    async fn fetch_one(&self, base: &str, id: &str, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
        let uri = self.manifest(base, id).await?;
        let mpd = read_bytes(&self.http, &uri, None).await?;
        let plan = Plan::of(&mpd)?;
        write_flac(&self.http, &plan, dest, progress).await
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

    /// Tracks only: an album is asked of the backends that list one.
    fn supports(&self, scope: WantScope) -> bool {
        scope == WantScope::Track
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            if !self.supports(want.scope) {
                return Ok(Vec::new());
            }
            self.health().await?;
            let mut out: Vec<Offer> = Vec::new();
            for q in catalogue_queries(want) {
                out.extend(self.tracks(&q).await?.items.iter().filter_map(offer_of));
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
        _want: &'a Want,
        dest: &'a Path,
        progress: Progress,
    ) -> BoxFuture<'a, Result<Fetched, SourceError>> {
        Box::pin(async move {
            let id = offer
                .handle
                .strip_prefix("rhythmax:")
                .ok_or_else(|| SourceError::Parse(format!("not a Rhythmax handle: {}", offer.handle)))?;
            let name = safe_name(offer.track_title.as_deref().unwrap_or(&offer.title));
            let progress = &progress;
            let path = self
                .instances
                .call(|base| {
                    let name = name.clone();
                    async move { self.fetch_one(&base, id, &dest.join(format!("{name}.flac")), progress).await }
                })
                .await?;
            Ok(Fetched::Files(vec![path]))
        })
    }
}

fn has_tag(item: &Item, tag: &str) -> bool {
    item.media_metadata.as_ref().is_some_and(|m| m.tags.iter().any(|t| t == tag))
}

/// The offer of one catalogue item, `None` for one that has no lossless
/// version (the manifest would give only AAC, not a FLAC).
fn offer_of(item: &Item) -> Option<Offer> {
    let hi_res = item.audio_quality.as_deref() == Some("HI_RES_LOSSLESS")
        || has_tag(item, "HIRES_LOSSLESS")
        || has_tag(item, "HI_RES_LOSSLESS");
    let lossless = hi_res || item.audio_quality.as_deref() == Some("LOSSLESS") || has_tag(item, "LOSSLESS");
    if !lossless {
        return None;
    }
    let id = id_text(&item.id)?;
    let title = with_version(&item.title, item.version.as_deref());
    let artist = item.artist.as_ref().map(|a| a.name.clone()).filter(|n| !n.is_empty());
    let format = if hi_res {
        // Tidal's catalogue flags hi-res without naming the sample rate
        // (44.1–192 kHz); 24-bit ranks it as hi-res without guessing a rate.
        Format { bit_depth: Some(24), sample_rate: None, ..Format::new(Codec::Flac) }
    } else {
        Format { bit_depth: Some(16), sample_rate: Some(44_100), ..Format::new(Codec::Flac) }
    };
    Some(Offer {
        source: SourceKey::Junkyard,
        provider: "Rhythmax".into(),
        id: format!("rhythmax:{id}"),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: Some(title),
        album: item.album.as_ref().map(|a| a.title.clone()).filter(|t| !t.is_empty()),
        duration_ms: item.duration.map(|d| d * 1000),
        isrc: item.isrc.clone(),
        scope: OfferScope::Track,
        format: Some(format),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("rhythmax:{id}"),
    })
}

fn id_text(v: &serde_json::Value) -> Option<String> {
    match v {
        serde_json::Value::String(s) => Some(s.clone()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// A version the title does not already say.
fn with_version(title: &str, version: Option<&str>) -> String {
    match version.map(str::trim).filter(|v| !v.is_empty()) {
        Some(v) if !title.to_lowercase().contains(&v.to_lowercase()) => format!("{title} ({v})"),
        _ => title.to_owned(),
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

/// The health answer of a base: no active account is a refusal, so the
/// base sits out.
async fn probe(http: &reqwest::Client, base: &str) -> Result<(), SourceError> {
    let body = checked(read_with(http, &format!("{base}/"), None).await?)?;
    let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("the health: {e}")))?;
    match v.get("active").and_then(serde_json::Value::as_u64) {
        Some(0) => Err(SourceError::Blocked("no active account".into())),
        _ => Ok(()),
    }
}

/// The body of a reply that came, or the error it is.
fn checked(reply: Reply) -> Result<String, SourceError> {
    let status = reqwest::StatusCode::from_u16(reply.status).unwrap_or(reqwest::StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_success() {
        return Ok(reply.body);
    }
    Err(classify(status, &reply.body, reply.retry_after))
}

/// `url` with a bearer token, as [`crate::http::read`] reads it.
async fn read_with(http: &reqwest::Client, url: &str, token: Option<&str>) -> Result<Reply, SourceError> {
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
    let body = resp.text().await.map_err(unreachable)?;
    Ok(Reply { status, body, retry_after })
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use nikgob_core::model::score;
    use nikgob_core::source::Source;
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    /// One real item of `/search/tracks`, trimmed.
    const ITEM: &str = r#"{"id":172802834,"title":"Warum warum (Supraland Credits Song)","version":null,"duration":161,"trackNumber":1,"volumeNumber":1,"isrc":"DEHY11900690","audioQuality":"LOSSLESS","mediaMetadata":{"tags":["LOSSLESS"]},"artist":{"id":8563652,"name":"Con Fetti Pesto","type":"MAIN"},"artists":[{"id":8563652,"name":"Con Fetti Pesto","type":"MAIN"}],"album":{"id":172802830,"title":"Warum Warum (Supraland Credits Song)","cover":"f287eadb-b7d0-40a8-875a-d3fbe4bec7e6"}}"#;

    fn item(json: &str) -> Item {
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

    /// A catalogue item becomes an offer of this source: CD or 24-bit Hi-Res
    /// FLAC (from `audioQuality` or `mediaMetadata.tags`), the length in ms,
    /// the artist, the title with its version.
    #[test]
    fn a_catalogue_item_becomes_an_offer() {
        let offer = offer_of(&item(ITEM)).unwrap();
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

        // Real Tidal hi-res catalogue shape: audioQuality is still LOSSLESS,
        // while mediaMetadata.tags carries HIRES_LOSSLESS.
        let tagged_hires = item(
            r#"{"id":68714461,"title":"Dreams","audioQuality":"LOSSLESS","mediaMetadata":{"tags":["LOSSLESS","HIRES_LOSSLESS"]}}"#,
        );
        let hires_offer = offer_of(&tagged_hires).unwrap();
        assert_eq!(hires_offer.quality(), score::HI_RES_LOSSLESS);
        assert_eq!(hires_offer.format.as_ref().and_then(|f| f.bit_depth), Some(24));
        assert_eq!(hires_offer.format.as_ref().and_then(|f| f.sample_rate), None);

        let versioned = item(r#"{"id":7,"title":"Avant","version":"Remastered","audioQuality":"HI_RES_LOSSLESS"}"#);
        let versioned_offer = offer_of(&versioned).unwrap();
        assert_eq!(versioned_offer.track_title.as_deref(), Some("Avant (Remastered)"));
        assert_eq!(versioned_offer.quality(), score::HI_RES_LOSSLESS);

        let legacy_mqa = item(r#"{"id":9,"title":"Legacy","audioQuality":"HI_RES","mediaMetadata":{"tags":["LOSSLESS","HIRES_LOSSLESS"]}}"#);
        assert_eq!(offer_of(&legacy_mqa).unwrap().quality(), score::HI_RES_LOSSLESS);

        let lossy = item(r#"{"id":8,"title":"Avant","audioQuality":"HIGH"}"#);
        assert!(offer_of(&lossy).is_none(), "no lossless version: no offer");
        let atmos_only = item(r#"{"id":10,"title":"Dreams","audioQuality":"LOW","mediaMetadata":{"tags":["DOLBY_ATMOS"]}}"#);
        assert!(offer_of(&atmos_only).is_none(), "Dolby Atmos without FLAC: no offer");
    }

    /// A preview is no file; the two shapes of the answer both give the
    /// `uri`.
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

    /// The whole chain against a mock: token, search, HI_RES_LOSSLESS
    /// manifest, adaptive MPD (AAC + CD FLAC + 24-bit FLAC), init and two
    /// hi-res segments, and the `.flac` on disk.
    #[tokio::test]
    async fn the_whole_chain_gives_a_flac() {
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
    }
}
