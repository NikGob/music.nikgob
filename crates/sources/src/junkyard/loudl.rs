//! «Loudl» (`loudl.top`): zero-auth Tidal lossless FLAC relay inside
//! «Барахолка».
//!
//! Uses the shared Tidal v1 public catalogue ([`super::tidal_cat`]) for both
//! album and track search, then asks `{base}/api/download?url=https://tidal.com/track/{id}&quality=LOSSLESS`.
//! Handles both segmented DASH FLAC transports (remuxed via
//! [`crate::dash::write_flac_segments`]) and direct file transports.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nikgob_core::indexer::BoxFuture;
use nikgob_core::source::{Fetched, Offer, Progress, SourceError, Want, WantScope};
use serde::Deserialize;

use crate::album::{Patience, fetch_each, left_out};
use crate::dash::{read_bytes, write_flac_segments};
use crate::http::{client, safe_name};
use crate::instances::Instances;
use crate::sniff;

use super::tidal_cat::{TidalCatalogue, album_offer, checked, enc, id_text, read_with, track_offer, with_version};
use super::{Backend, DEFAULT_LOUDL};

const PACE: Duration = Duration::from_millis(1500);

pub struct Loudl {
    instances: Instances,
    catalogue: TidalCatalogue,
    http: reqwest::Client,
}

impl Loudl {
    pub fn new(urls: &[String]) -> Self {
        let http = client();
        Self {
            instances: Instances::with_own(urls, DEFAULT_LOUDL, true, PACE),
            catalogue: TidalCatalogue::new(http.clone(), Duration::from_secs(1)),
            http,
        }
    }

    #[cfg(test)]
    fn with(urls: &[String], api: &str, token_url: &str, every: Duration) -> Self {
        let http = client();
        Self {
            instances: Instances::with_own(urls, DEFAULT_LOUDL, true, every),
            catalogue: TidalCatalogue::with(http.clone(), api, token_url, every),
            http,
        }
    }

    async fn fetch_one(&self, base: &str, track_id: &str, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
        let track_url = format!("https://tidal.com/track/{track_id}");
        let dl_url = format!("{base}/api/download?url={}&quality=LOSSLESS", enc(&track_url));
        let body = checked(read_with(&self.http, &dl_url, None).await?)?;
        let ans: DownloadAnswer = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("loudl download: {e}")))?;
        let session_id = ans.id.trim();
        if session_id.is_empty() {
            return Err(SourceError::NothingToFetch);
        }
        let approx = ans.source.and_then(|s| s.approx_bytes);
        match ans.transport.kind.as_str() {
            "segments" => {
                let count = ans.transport.tokens.len();
                if count < 2 {
                    return Err(SourceError::Parse("loudl returned fewer than 2 segments".into()));
                }
                let mut segs: Vec<(String, Option<String>)> = Vec::with_capacity(count);
                for (i, tok) in ans.transport.tokens.into_iter().enumerate() {
                    let mut seg_url = format!("{base}/api/download/{}/segment/{i}", enc(session_id));
                    if let Some(ck) = ans.transport.cache_keys.get(i).filter(|s| !s.is_empty()) {
                        seg_url.push_str("?v=");
                        seg_url.push_str(&enc(ck));
                    }
                    segs.push((seg_url, Some(tok)));
                }
                write_flac_segments(&self.http, &segs, approx, dest, progress).await
            }
            "file" => {
                let tok = ans
                    .transport
                    .token
                    .or_else(|| ans.transport.tokens.into_iter().next())
                    .filter(|s| !s.is_empty());
                let mut file_url = format!("{base}/api/download/{}/file", enc(session_id));
                if let Some(ck) = ans
                    .transport
                    .cache_key
                    .or_else(|| ans.transport.cache_keys.into_iter().next())
                    .filter(|s| !s.is_empty())
                {
                    file_url.push_str("?v=");
                    file_url.push_str(&enc(&ck));
                }
                let bytes = read_bytes(&self.http, &file_url, tok.as_deref()).await?;
                if bytes.len() < 64 {
                    return Err(SourceError::Unreachable("loudl file response was truncated".into()));
                }
                if let Some(dir) = dest.parent() {
                    tokio::fs::create_dir_all(dir).await.map_err(|e| SourceError::Io(e.to_string()))?;
                }
                let part = dest.with_extension("flac.part");
                tokio::fs::write(&part, &bytes).await.map_err(|e| SourceError::Io(e.to_string()))?;
                let Some(sn) = sniff::sniff_file(&part) else {
                    let _ = tokio::fs::remove_file(&part).await;
                    return Err(SourceError::Parse("loudl file was not audio".into()));
                };
                let target = if sn.ext != "flac" { dest.with_extension(sn.ext) } else { dest.to_owned() };
                tokio::fs::rename(&part, &target).await.map_err(|e| SourceError::Io(e.to_string()))?;
                progress(bytes.len() as u64, Some(bytes.len() as u64));
                Ok(target)
            }
            other => Err(SourceError::Parse(format!("unknown loudl transport: {other}"))),
        }
    }

    async fn fetch_track(&self, track_id: &str, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
        self.instances
            .call(|base| async move { self.fetch_one(&base, track_id, dest, progress).await })
            .await
    }
}

impl Backend for Loudl {
    fn name(&self) -> &'static str {
        "Loudl"
    }

    fn key(&self) -> &'static str {
        "loudl"
    }

    fn sites(&self) -> Vec<String> {
        self.instances.urls()
    }

    fn supports(&self, _scope: WantScope) -> bool {
        true
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            if self.instances.is_empty() {
                return Err(SourceError::NotConfigured);
            }
            if self.instances.urls().iter().all(|u| self.instances.paused(u)) {
                return Err(SourceError::RateLimited { retry_after: Some(Duration::from_secs(300)) });
            }
            let mut out: Vec<Offer> = match want.scope {
                WantScope::Track => self
                    .catalogue
                    .search_tracks(want)
                    .await?
                    .iter()
                    .filter_map(|i| track_offer("Loudl", "loudl", i, false))
                    .collect(),
                WantScope::Album => self
                    .catalogue
                    .search_albums(want)
                    .await?
                    .iter()
                    .filter_map(|i| album_offer("Loudl", "loudl", i, false))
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
                .strip_prefix("loudl:")
                .ok_or_else(|| SourceError::Parse(format!("not a Loudl handle: {}", offer.handle)))?;
            if let Some(album_id) = rest.strip_prefix("album:") {
                let tracks = self.catalogue.album_tracks(album_id).await?;
                let mut rows: Vec<(String, String, String)> = Vec::new();
                for (idx, t) in tracks.iter().enumerate() {
                    if super::tidal_cat::quality_of(t.audio_quality.as_deref(), t.media_metadata.as_ref(), false).is_none() {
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

#[derive(Deserialize)]
struct DownloadAnswer {
    #[serde(default)]
    id: String,
    transport: Transport,
    #[serde(default)]
    source: Option<SourceInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Transport {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    tokens: Vec<String>,
    #[serde(default)]
    cache_keys: Vec<String>,
    #[serde(default)]
    token: Option<String>,
    #[serde(default)]
    cache_key: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SourceInfo {
    #[serde(default)]
    approx_bytes: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::source::Source;
    use wiremock::matchers::{header, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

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
        let mut out = boxed(b"ftyp", b"iso8");
        out.extend_from_slice(&boxed(b"moov", &trak));
        out
    }

    fn media_segment(frames: &[u8]) -> Vec<u8> {
        let mut out = boxed(b"moof", b"mfhd");
        out.extend_from_slice(&boxed(b"mdat", frames));
        out
    }

    #[tokio::test]
    async fn searches_and_remuxes_segmented_album_flac() {
        let server = MockServer::start().await;
        let json = |body: &str| ResponseTemplate::new(200).set_body_raw(body.to_owned(), "application/json");
        Mock::given(path("/cat-token"))
            .respond_with(json(r#"{"access_token":"cat-tok","expires_in":14400}"#))
            .mount(&server)
            .await;
        Mock::given(path("/v1/search/albums"))
            .respond_with(json(
                r#"{"items":[{"id":585034433,"title":"digital.castle","numberOfTracks":1,"duration":107,"audioQuality":"LOSSLESS","artist":{"name":"nyan.mp3"}}]}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(path("/v1/albums/585034433/tracks"))
            .respond_with(json(
                r#"{"items":[{"id":585034440,"title":"бездомный король","trackNumber":1,"volumeNumber":1,"duration":107,"audioQuality":"LOSSLESS","artist":{"name":"nyan.mp3"}}],"totalNumberOfItems":1}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(path("/api/download"))
            .respond_with(json(
                r#"{"id":"tidal:585034440","transport":{"type":"segments","tokens":["t0","t1","t2"],"cacheKeys":["k0","k1","k2"]},"source":{"approxBytes":1000}}"#,
            ))
            .mount(&server)
            .await;
        Mock::given(path("/api/download/tidal%3A585034440/segment/0"))
            .and(header("authorization", "Bearer t0"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(init_segment()))
            .mount(&server)
            .await;
        Mock::given(path("/api/download/tidal%3A585034440/segment/1"))
            .and(header("authorization", "Bearer t1"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(media_segment(b"seg-one")))
            .mount(&server)
            .await;
        Mock::given(path("/api/download/tidal%3A585034440/segment/2"))
            .and(header("authorization", "Bearer t2"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(media_segment(b"seg-two")))
            .mount(&server)
            .await;

        let backend = Loudl::with(
            &[server.uri()],
            &format!("{}/v1", server.uri()),
            &format!("{}/cat-token", server.uri()),
            Duration::ZERO,
        );
        let junkyard = super::super::Junkyard::of(vec![Arc::new(backend)]);
        let want = Want {
            artists: vec!["nyan.mp3".into()],
            album: Some("digital.castle".into()),
            scope: WantScope::Album,
            ..Want::default()
        };
        let found = junkyard.search(&want).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].handle, "loudl:album:585034433");

        let dir = tempfile::tempdir().unwrap();
        let got = junkyard.fetch(&found[0], &want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1);
        let bytes = std::fs::read(&files[0]).unwrap();
        assert!(bytes.starts_with(b"fLaC"));
        assert!(bytes.windows(7).any(|w| w == b"seg-one"));
        assert!(bytes.ends_with(b"seg-two"));
    }
}
