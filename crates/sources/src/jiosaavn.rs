//! JioSaavn direct web API (`www.jiosaavn.com/api.php`) as a [`Source`]:
//! zero-auth official CDN streams up to 320 kbps AAC (M4A/MP4).
//!
//! Ranked strictly below lossless FLAC by [`crate::select`], so it only
//! wins when no lossless source has the track/album and serves as a higher
//! bitrate lossy fallback than YouTube Music's 160 kbps Opus.
//!
//! `more_info.encrypted_media_url` is decrypted in pure Rust via standard
//! DES-ECB with JioSaavn's public web key (`38346591`) and PKCS#5 unpadding.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use nikgob_core::indexer::BoxFuture;
use nikgob_core::model::Codec;
use nikgob_core::source::{Fetched, Format, Offer, OfferScope, Progress, Source, SourceError, SourceKey, Want, WantScope};
use serde::Deserialize;

use crate::album::{Patience, fetch_each, left_out};
use crate::http::{Breaker, Pace, Reply, client, download, is_bot_check, is_daily_limit, read, safe_name, until_utc_midnight};
use crate::sniff;
use crate::text::catalogue_queries;

pub const DEFAULT_URL: &str = "https://www.jiosaavn.com";
const DES_KEY: [u8; 8] = *b"38346591";

pub struct JioSaavn {
    base: String,
    http: reqwest::Client,
    pace: Pace,
    breaker: Breaker,
}

impl JioSaavn {
    pub fn new(base: &str) -> Self {
        Self::with_pace(base, Duration::from_millis(1200))
    }

    pub fn with_pace(base: &str, every: Duration) -> Self {
        let base = if base.trim().is_empty() { DEFAULT_URL } else { base.trim() };
        Self {
            base: base.trim_end_matches('/').to_owned(),
            http: client(),
            pace: Pace::new(every),
            breaker: Breaker::default(),
        }
    }

    async fn api_get(&self, query_string: &str) -> Result<String, SourceError> {
        self.breaker.check()?;
        self.pace.wait().await;
        let url = format!("{}/api.php?{query_string}", self.base);
        let r = read(&self.http, &url).await.and_then(checked);
        self.breaker.note(&r);
        r
    }

    async fn fetch_stream(&self, url: &str, dest: &Path, progress: Progress) -> Result<PathBuf, SourceError> {
        let saved = download(&self.http, url, dest, &progress).await?;
        sniff::named_by_bytes(&saved).await
    }
}

#[derive(Deserialize, Default)]
struct SongSearch {
    #[serde(default)]
    results: Vec<SongItem>,
}

#[derive(Deserialize, Default)]
struct AlbumSearch {
    #[serde(default)]
    results: Vec<AlbumItem>,
}

#[derive(Deserialize)]
struct SongItem {
    id: String,
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    more_info: SongMoreInfo,
}

#[derive(Deserialize, Default)]
struct SongMoreInfo {
    #[serde(default)]
    album: String,
    #[serde(default)]
    duration: String,
    #[serde(default, rename = "320kbps")]
    is_320: String,
    #[serde(default)]
    encrypted_media_url: String,
    #[serde(default, rename = "artistMap")]
    artist_map: Option<ArtistMap>,
}

#[derive(Deserialize)]
struct AlbumItem {
    id: String,
    title: String,
    #[serde(default)]
    subtitle: String,
    #[serde(default)]
    more_info: AlbumMoreInfo,
}

#[derive(Deserialize, Default)]
struct AlbumMoreInfo {
    #[serde(default, rename = "artistMap")]
    artist_map: Option<ArtistMap>,
}

#[derive(Deserialize, Default)]
struct AlbumDetail {
    #[serde(default)]
    list: Vec<SongItem>,
}

#[derive(Deserialize, Default)]
struct ArtistMap {
    #[serde(default)]
    primary_artists: Vec<ArtistEntry>,
    #[serde(default)]
    artists: Vec<ArtistEntry>,
}

#[derive(Deserialize)]
struct ArtistEntry {
    #[serde(default)]
    name: String,
}

fn unescape_html(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
}

fn first_artist(map: Option<&ArtistMap>, subtitle: &str) -> Option<String> {
    if let Some(m) = map {
        let mut names: Vec<String> = Vec::new();
        for a in m.primary_artists.iter().chain(m.artists.iter()) {
            let n = unescape_html(a.name.trim());
            if !n.is_empty() && !names.iter().any(|x| x.eq_ignore_ascii_case(&n)) {
                names.push(n);
            }
            if names.len() >= 4 {
                break;
            }
        }
        if !names.is_empty() {
            return Some(names.join(", "));
        }
    }
    let head = subtitle.split(" - ").next().unwrap_or(subtitle).trim();
    (!head.is_empty()).then(|| unescape_html(head))
}

fn media_url(encrypted: &str, high: bool) -> Option<String> {
    let raw = decrypt_media_url(encrypted)?;
    let url = raw.replace("http://", "https://");
    if high {
        Some(url.replace("_96.mp4", "_320.mp4").replace("_160.mp4", "_320.mp4"))
    } else {
        Some(url.replace("_96.mp4", "_160.mp4"))
    }
}

fn song_offer(item: &SongItem) -> Option<Offer> {
    let is_320 = item.more_info.is_320.eq_ignore_ascii_case("true");
    let stream_url = media_url(&item.more_info.encrypted_media_url, is_320)?;
    let title = unescape_html(&item.title);
    let artist = first_artist(item.more_info.artist_map.as_ref(), &item.subtitle);
    let album = (!item.more_info.album.trim().is_empty()).then(|| unescape_html(&item.more_info.album));
    let duration_ms = item
        .more_info
        .duration
        .trim()
        .parse::<u32>()
        .ok()
        .and_then(|s| s.checked_mul(1000));
    let bitrate = if is_320 { 320 } else { 160 };
    Some(Offer {
        source: SourceKey::JioSaavn,
        provider: "JioSaavn".into(),
        id: format!("jiosaavn:{}", item.id),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: Some(title),
        album,
        duration_ms,
        isrc: None,
        scope: OfferScope::Track,
        format: Some(Format { bitrate_kbps: Some(bitrate), ..Format::new(Codec::Aac) }),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("track:{stream_url}"),
    })
}

fn album_offer(item: &AlbumItem) -> Offer {
    let title = unescape_html(&item.title);
    let artist = first_artist(item.more_info.artist_map.as_ref(), &item.subtitle);
    Offer {
        source: SourceKey::JioSaavn,
        provider: "JioSaavn".into(),
        id: format!("jiosaavn:album:{}", item.id),
        title: format!("{} — {title}", artist.as_deref().unwrap_or("?")),
        artist,
        track_title: None,
        album: Some(title),
        duration_ms: None,
        isrc: None,
        scope: OfferScope::Album,
        format: Some(Format { bitrate_kbps: Some(320), ..Format::new(Codec::Aac) }),
        size_bytes: None,
        seeders: None,
        info_url: None,
        handle: format!("album:{}", item.id),
    }
}

impl Source for JioSaavn {
    fn key(&self) -> SourceKey {
        SourceKey::JioSaavn
    }

    fn name(&self) -> &str {
        "JioSaavn"
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            let mut out = Vec::new();
            for q in catalogue_queries(want) {
                match want.scope {
                    WantScope::Track => {
                        let body = self
                            .api_get(&format!(
                                "__call=search.getResults&_format=json&_marker=0&api_version=4&ctx=web6dot0&q={}&n=10",
                                enc(&q)
                            ))
                            .await?;
                        let found: SongSearch = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("jiosaavn songs: {e}")))?;
                        out.extend(found.results.iter().filter_map(song_offer));
                    }
                    WantScope::Album => {
                        let body = self
                            .api_get(&format!(
                                "__call=search.getAlbumResults&_format=json&_marker=0&api_version=4&ctx=web6dot0&q={}&n=10",
                                enc(&q)
                            ))
                            .await?;
                        let found: AlbumSearch = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("jiosaavn albums: {e}")))?;
                        out.extend(found.results.iter().map(album_offer));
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
            if let Some(album_id) = offer.handle.strip_prefix("album:") {
                let body = self
                    .api_get(&format!(
                        "__call=content.getAlbumDetails&_format=json&_marker=0&api_version=4&ctx=web6dot0&albumid={}",
                        enc(album_id)
                    ))
                    .await?;
                let detail: AlbumDetail = serde_json::from_str(&body).map_err(|e| SourceError::Parse(format!("jiosaavn album: {e}")))?;
                let mut rows: Vec<(String, String, String)> = Vec::new();
                for (idx, s) in detail.list.iter().enumerate() {
                    let is_320 = s.more_info.is_320.eq_ignore_ascii_case("true");
                    let Some(url) = media_url(&s.more_info.encrypted_media_url, is_320) else { continue };
                    let title = unescape_html(&s.title);
                    let name = format!("{:02} - {}", idx + 1, safe_name(&title));
                    rows.push((url, name, title));
                }
                let todo = left_out(rows, &want.got);
                let total = todo.len() as u64;
                let done = Arc::new(AtomicU64::new(0));
                return fetch_each(todo, Patience::default(), |url, name| {
                    let done = done.clone();
                    let progress = progress.clone();
                    async move {
                        let path = self.fetch_stream(&url, &dest.join(format!("{name}.m4a")), Arc::new(|_, _| {})).await?;
                        let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                        progress(n, Some(total));
                        Ok(path)
                    }
                })
                .await;
            }
            let url = offer
                .handle
                .strip_prefix("track:")
                .ok_or_else(|| SourceError::Parse(format!("not a JioSaavn handle: {}", offer.handle)))?;
            let name = safe_name(offer.track_title.as_deref().unwrap_or(&offer.title));
            let path = self.fetch_stream(url, &dest.join(format!("{name}.m4a")), progress).await?;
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
        reqwest::StatusCode::TOO_MANY_REQUESTS => Err(SourceError::RateLimited { retry_after: reply.retry_after }),
        s => Err(SourceError::Http { status: s.as_u16() }),
    }
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

// ---------------------------------------------------------------------------
// Minimal pure-Rust FIPS 46-3 DES-ECB decryption for JioSaavn media URLs
// ---------------------------------------------------------------------------

pub fn decrypt_media_url(encoded: &str) -> Option<String> {
    let raw = base64::engine::general_purpose::STANDARD.decode(encoded.trim()).ok()?;
    if raw.is_empty() || raw.len() % 8 != 0 {
        return None;
    }
    let subkeys = des_subkeys(&DES_KEY);
    let mut out = Vec::with_capacity(raw.len());
    for block in raw.chunks_exact(8) {
        let mut b = [0u8; 8];
        b.copy_from_slice(block);
        out.extend_from_slice(&des_decrypt_block(b, &subkeys));
    }
    // PKCS#5 / PKCS#7 unpadding
    let pad = *out.last()? as usize;
    if pad == 0 || pad > 8 || pad > out.len() {
        return None;
    }
    if !out[out.len() - pad..].iter().all(|&x| x as usize == pad) {
        return None;
    }
    out.truncate(out.len() - pad);
    let url = String::from_utf8(out).ok()?;
    (url.starts_with("http://") || url.starts_with("https://")).then_some(url)
}

const IP: [u8; 64] = [
    58, 50, 42, 34, 26, 18, 10, 2, 60, 52, 44, 36, 28, 20, 12, 4, 62, 54, 46, 38, 30, 22, 14, 6, 64, 56, 48, 40, 32, 24, 16, 8,
    57, 49, 41, 33, 25, 17, 9, 1, 59, 51, 43, 35, 27, 19, 11, 3, 61, 53, 45, 37, 29, 21, 13, 5, 63, 55, 47, 39, 31, 23, 15, 7,
];
const FP: [u8; 64] = [
    40, 8, 48, 16, 56, 24, 64, 32, 39, 7, 47, 15, 55, 23, 63, 31, 38, 6, 46, 14, 54, 22, 62, 30, 37, 5, 45, 13, 53, 21, 61, 29,
    36, 4, 44, 12, 52, 20, 60, 28, 35, 3, 43, 11, 51, 19, 59, 27, 34, 2, 42, 10, 50, 18, 58, 26, 33, 1, 41, 9, 49, 17, 57, 25,
];
const E: [u8; 48] = [
    32, 1, 2, 3, 4, 5, 4, 5, 6, 7, 8, 9, 8, 9, 10, 11, 12, 13, 12, 13, 14, 15, 16, 17,
    16, 17, 18, 19, 20, 21, 20, 21, 22, 23, 24, 25, 24, 25, 26, 27, 28, 29, 28, 29, 30, 31, 32, 1,
];
const P: [u8; 32] = [
    16, 7, 20, 21, 29, 12, 28, 17, 1, 15, 23, 26, 5, 18, 31, 10, 2, 8, 24, 14, 32, 27, 3, 9, 19, 13, 30, 6, 22, 11, 4, 25,
];
const PC1: [u8; 56] = [
    57, 49, 41, 33, 25, 17, 9, 1, 58, 50, 42, 34, 26, 18, 10, 2, 59, 51, 43, 35, 27, 19, 11, 3, 60, 52, 44, 36,
    63, 55, 47, 39, 31, 23, 15, 7, 62, 54, 46, 38, 30, 22, 14, 6, 61, 53, 45, 37, 29, 21, 13, 5, 28, 20, 12, 4,
];
const PC2: [u8; 48] = [
    14, 17, 11, 24, 1, 5, 3, 28, 15, 6, 21, 10, 23, 19, 12, 4, 26, 8, 16, 7, 27, 20, 13, 2,
    41, 52, 31, 37, 47, 55, 30, 40, 51, 45, 33, 48, 44, 49, 39, 56, 34, 53, 46, 42, 50, 36, 29, 32,
];
const SHIFTS: [u32; 16] = [1, 1, 2, 2, 2, 2, 2, 2, 1, 2, 2, 2, 2, 2, 2, 1];
const SBOX: [[[u8; 16]; 4]; 8] = [
    [
        [14, 4, 13, 1, 2, 15, 11, 8, 3, 10, 6, 12, 5, 9, 0, 7],
        [0, 15, 7, 4, 14, 2, 13, 1, 10, 6, 12, 11, 9, 5, 3, 8],
        [4, 1, 14, 8, 13, 6, 2, 11, 15, 12, 9, 7, 3, 10, 5, 0],
        [15, 12, 8, 2, 4, 9, 1, 7, 5, 11, 3, 14, 10, 0, 6, 13],
    ],
    [
        [15, 1, 8, 14, 6, 11, 3, 4, 9, 7, 2, 13, 12, 0, 5, 10],
        [3, 13, 4, 7, 15, 2, 8, 14, 12, 0, 1, 10, 6, 9, 11, 5],
        [0, 14, 7, 11, 10, 4, 13, 1, 5, 8, 12, 6, 9, 3, 2, 15],
        [13, 8, 10, 1, 3, 15, 4, 2, 11, 6, 7, 12, 0, 5, 14, 9],
    ],
    [
        [10, 0, 9, 14, 6, 3, 15, 5, 1, 13, 12, 7, 11, 4, 2, 8],
        [13, 7, 0, 9, 3, 4, 6, 10, 2, 8, 5, 14, 12, 11, 15, 1],
        [13, 6, 4, 9, 8, 15, 3, 0, 11, 1, 2, 12, 5, 10, 14, 7],
        [1, 10, 13, 0, 6, 9, 8, 7, 4, 15, 14, 3, 11, 5, 2, 12],
    ],
    [
        [7, 13, 14, 3, 0, 6, 9, 10, 1, 2, 8, 5, 11, 12, 4, 15],
        [13, 8, 11, 5, 6, 15, 0, 3, 4, 7, 2, 12, 1, 10, 14, 9],
        [10, 6, 9, 0, 12, 11, 7, 13, 15, 1, 3, 14, 5, 2, 8, 4],
        [3, 15, 0, 6, 10, 1, 13, 8, 9, 4, 5, 11, 12, 7, 2, 14],
    ],
    [
        [2, 12, 4, 1, 7, 10, 11, 6, 8, 5, 3, 15, 13, 0, 14, 9],
        [14, 11, 2, 12, 4, 7, 13, 1, 5, 0, 15, 10, 3, 9, 8, 6],
        [4, 2, 1, 11, 10, 13, 7, 8, 15, 9, 12, 5, 6, 3, 0, 14],
        [11, 8, 12, 7, 1, 14, 2, 13, 6, 15, 0, 9, 10, 4, 5, 3],
    ],
    [
        [12, 1, 10, 15, 9, 2, 6, 8, 0, 13, 3, 4, 14, 7, 5, 11],
        [10, 15, 4, 2, 7, 12, 9, 5, 6, 1, 13, 14, 0, 11, 3, 8],
        [9, 14, 15, 5, 2, 8, 12, 3, 7, 0, 4, 10, 1, 13, 11, 6],
        [4, 3, 2, 12, 9, 5, 15, 10, 11, 14, 1, 7, 6, 0, 8, 13],
    ],
    [
        [4, 11, 2, 14, 15, 0, 8, 13, 3, 12, 9, 7, 5, 10, 6, 1],
        [13, 0, 11, 7, 4, 9, 1, 10, 14, 3, 5, 12, 2, 15, 8, 6],
        [1, 4, 11, 13, 12, 3, 7, 14, 10, 15, 6, 8, 0, 5, 9, 2],
        [6, 11, 13, 8, 1, 4, 10, 7, 9, 5, 0, 15, 14, 2, 3, 12],
    ],
    [
        [13, 2, 8, 4, 6, 15, 11, 1, 10, 9, 3, 14, 5, 0, 12, 7],
        [1, 15, 13, 8, 10, 3, 7, 4, 12, 5, 6, 11, 0, 14, 9, 2],
        [7, 11, 4, 1, 9, 12, 14, 2, 0, 6, 10, 13, 15, 3, 5, 8],
        [2, 1, 14, 7, 4, 10, 8, 13, 15, 12, 9, 0, 3, 5, 6, 11],
    ],
];

fn permute(input: u64, in_bits: u32, table: &[u8]) -> u64 {
    let mut out = 0u64;
    for &pos in table {
        let bit = (input >> (in_bits - pos as u32)) & 1;
        out = (out << 1) | bit;
    }
    out
}

fn des_subkeys(key: &[u8; 8]) -> [u64; 16] {
    let k = u64::from_be_bytes(*key);
    let pk = permute(k, 64, &PC1);
    let mut c = ((pk >> 28) & 0x0fff_ffff) as u32;
    let mut d = (pk & 0x0fff_ffff) as u32;
    let mut out = [0u64; 16];
    for (i, &shift) in SHIFTS.iter().enumerate() {
        c = ((c << shift) | (c >> (28 - shift))) & 0x0fff_ffff;
        d = ((d << shift) | (d >> (28 - shift))) & 0x0fff_ffff;
        let cd = ((c as u64) << 28) | (d as u64);
        out[i] = permute(cd, 56, &PC2);
    }
    out
}

fn feistel(r: u32, subkey: u64) -> u32 {
    let expanded = permute(r as u64, 32, &E) ^ subkey;
    let mut s_out = 0u32;
    for (i, sbox) in SBOX.iter().enumerate() {
        let chunk = ((expanded >> (42 - 6 * i)) & 0x3f) as usize;
        let row = ((chunk & 0x20) >> 4) | (chunk & 1);
        let col = (chunk >> 1) & 0x0f;
        s_out = (s_out << 4) | (sbox[row][col] as u32);
    }
    permute(s_out as u64, 32, &P) as u32
}

fn des_decrypt_block(block: [u8; 8], subkeys: &[u64; 16]) -> [u8; 8] {
    let permuted = permute(u64::from_be_bytes(block), 64, &IP);
    let mut l = (permuted >> 32) as u32;
    let mut r = (permuted & 0xffff_ffff) as u32;
    for &sk in subkeys.iter().rev() {
        let next_r = l ^ feistel(r, sk);
        l = r;
        r = next_r;
    }
    let pre = ((r as u64) << 32) | (l as u64);
    permute(pre, 64, &FP).to_be_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn fake_m4a() -> Vec<u8> {
        fn boxed(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
            let mut out = ((payload.len() + 8) as u32).to_be_bytes().to_vec();
            out.extend_from_slice(kind);
            out.extend_from_slice(payload);
            out
        }
        let mp4a = boxed(b"mp4a", &[0u8; 28]);
        let mut stsd = vec![0u8; 8];
        stsd.extend_from_slice(&mp4a);
        let moov = boxed(b"moov", &boxed(b"trak", &boxed(b"mdia", &boxed(b"minf", &boxed(b"stbl", &boxed(b"stsd", &stsd))))));
        let mut b = boxed(b"ftyp", b"M4A \x00\x00\x00\x00M4A isom");
        b.extend_from_slice(&moov);
        b
    }

    #[test]
    fn decrypts_real_jiosaavn_encrypted_media_url() {
        let enc = "ID2ieOjCrwfgWvL5sXl4B1ImC5QfbsDyryhkSYK5IH2E7FCO52VR6yhNbcEbes5iCcja4+W8xhE0SwtCJToN4Bw7tS9a8Gtq";
        let dec = decrypt_media_url(enc).expect("must decrypt real JioSaavn payload");
        assert!(dec.contains("saavncdn.com"), "{dec}");
        assert!(dec.ends_with("_96.mp4"), "{dec}");
        let hi = media_url(enc, true).unwrap();
        assert!(hi.starts_with("https://"), "{hi}");
        assert!(hi.ends_with("_320.mp4"), "{hi}");
    }

    #[tokio::test]
    async fn searches_tracks_and_downloads_m4a() {
        let server = MockServer::start().await;
        let enc = "ID2ieOjCrwfgWvL5sXl4B1ImC5QfbsDyryhkSYK5IH2E7FCO52VR6yhNbcEbes5iCcja4+W8xhE0SwtCJToN4Bw7tS9a8Gtq";
        Mock::given(path("/api.php"))
            .and(query_param("__call", "search.getResults"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                format!(
                    r#"{{"results":[{{"id":"rjkrTnma","title":"Kesariya","subtitle":"Pritam, Arijit Singh - Brahmastra","more_info":{{"album":"Brahmastra","duration":"268","320kbps":"true","encrypted_media_url":"{enc}","artistMap":{{"primary_artists":[{{"name":"Arijit Singh"}}],"artists":[]}}}}}}]}}"#
                ),
                "application/json",
            ))
            .mount(&server)
            .await;
        Mock::given(path("/track.m4a"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(fake_m4a()))
            .mount(&server)
            .await;

        let src = JioSaavn::with_pace(&server.uri(), Duration::ZERO);
        let want = Want {
            artists: vec!["Arijit Singh".into()],
            title: Some("Kesariya".into()),
            duration_ms: Some(268_000),
            ..Want::default()
        };
        let found = src.search(&want).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].source, SourceKey::JioSaavn);
        assert_eq!(found[0].format.as_ref().and_then(|f| f.bitrate_kbps), Some(320));
        assert!(!found[0].lossless());

        let mut offer = found[0].clone();
        offer.handle = format!("track:{}/track.m4a", server.uri());
        let dir = tempfile::tempdir().unwrap();
        let got = src.fetch(&offer, &want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1);
    }
}
