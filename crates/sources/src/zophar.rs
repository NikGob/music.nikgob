//! Zophar's Domain (`zophar.net/music`) as a [`Source`]: console and retro
//! video game soundtracks over plain HTML + direct HTTP downloads from
//! `fi.zophar.net`, with no account and no bot check.
//!
//! Asked only for soundtracks (the album says so, or the song names the game
//! it was made for): searches `/music/search?search=`, opens the best matching
//! album pages, reads `<table id="tracklist">` (`number`, `name`, `length`,
//! direct download link), and downloads files straight from the CDN.

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use nikgob_core::indexer::BoxFuture;
use nikgob_core::model::Codec;
use nikgob_core::source::{Fetched, Format, Offer, OfferScope, Progress, Source, SourceError, SourceKey, Want, WantScope};
use nikgob_metadata::text::{similarity, title_key};
use serde::{Deserialize, Serialize};

use crate::album::{Patience, fetch_each, left_out};
use crate::html::{links, table};
use crate::http::{Breaker, Pace, client, download, get_text, safe_name};
use crate::matching::contains_words;
use crate::sniff;
use crate::text::{album_core, album_keys, franchise_of, is_soundtrack, title_keys};

pub const DEFAULT_URL: &str = "https://www.zophar.net";
/// Album pages opened per search.
const ALBUMS: usize = 3;
/// Title match threshold for a track inside an album.
const TITLE: f64 = 0.85;

pub struct Zophar {
    base: String,
    http: reqwest::Client,
    pace: Pace,
    breaker: Breaker,
}

impl Zophar {
    pub fn new(base: &str) -> Self {
        Self::with_pace(base, Duration::from_millis(1500))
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

    fn url(&self, href: &str) -> String {
        if href.starts_with("http://") || href.starts_with("https://") {
            href.to_owned()
        } else {
            format!("{}/{}", self.base, href.trim_start_matches('/'))
        }
    }

    async fn page(&self, url: &str) -> Result<String, SourceError> {
        self.breaker.check()?;
        self.pace.wait().await;
        let r = get_text(&self.http, url).await;
        self.breaker.note(&r);
        r
    }

    async fn fetch_file(&self, url: &str, dest: &Path, progress: Progress) -> Result<std::path::PathBuf, SourceError> {
        self.breaker.check()?;
        self.pace.wait().await;
        let r = download(&self.http, url, dest, &progress).await;
        self.breaker.note(&r);
        let saved = r?;
        sniff::named_by_bytes(&saved).await
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AlbumHit {
    href: String,
    title: String,
    console: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct TrackRow {
    number: String,
    title: String,
    duration_ms: Option<u32>,
    url: String,
}

#[derive(Serialize, Deserialize)]
enum Handle {
    Track { url: String, title: String, ext: String },
    Album { tracks: Vec<TrackRow> },
}

/// Parses `/music/search?search=` results.
fn parse_search(html: &str) -> Vec<AlbumHit> {
    let mut out = Vec::new();
    for tr in table(html, "regular_table").into_iter().chain(table(html, "<table")) {
        let Some((idx, cell)) = tr.iter().enumerate().find(|(_, c)| {
            c.href
                .as_deref()
                .is_some_and(|h| h.starts_with("/music/") && !h.starts_with("/music/search") && h.trim_matches('/').split('/').count() >= 3)
                && !c.text.is_empty()
        }) else {
            continue;
        };
        let Some(href) = cell.href.clone() else { continue };
        let console = tr.get(idx + 1).map(|c| c.text.clone()).unwrap_or_default();
        if !out.iter().any(|x: &AlbumHit| x.href == href) {
            out.push(AlbumHit { href, title: cell.text.clone(), console });
        }
    }
    if out.is_empty() {
        for (href, label) in links(html) {
            if href.starts_with("/music/")
                && !href.starts_with("/music/search")
                && href.trim_matches('/').split('/').count() >= 3
                && !label.is_empty()
                && !out.iter().any(|x: &AlbumHit| x.href == href)
            {
                out.push(AlbumHit { href, title: label, console: String::new() });
            }
        }
    }
    out
}

/// Parses `<table id="tracklist">` rows from a Zophar album page.
fn parse_tracklist(html: &str) -> Vec<TrackRow> {
    let mut out = Vec::new();
    for tr in table(html, "id=\"tracklist\"") {
        let Some(dl) = tr.iter().find(|c| c.href.as_deref().is_some_and(is_audio_href)) else {
            continue;
        };
        let Some(url) = dl.href.clone() else { continue };
        let number = tr
            .first()
            .map(|c| c.text.trim_end_matches('.').trim().to_owned())
            .filter(|s| s.chars().all(|ch| ch.is_ascii_digit()))
            .unwrap_or_default();
        let duration_ms = tr.iter().find_map(|c| parse_duration(&c.text));
        let title = tr
            .iter()
            .filter(|c| c.href.is_none() && parse_duration(&c.text).is_none())
            .map(|c| c.text.trim())
            .find(|t| !t.is_empty() && !t.trim_end_matches('.').chars().all(|ch| ch.is_ascii_digit()))
            .unwrap_or("")
            .to_owned();
        if title.is_empty() {
            continue;
        }
        out.push(TrackRow { number, title, duration_ms, url });
    }
    out
}

fn is_audio_href(href: &str) -> bool {
    let lower = href.split('?').next().unwrap_or(href).to_ascii_lowercase();
    lower.ends_with(".flac") || lower.ends_with(".mp3") || lower.ends_with(".ogg") || lower.ends_with(".m4a") || lower.ends_with(".wav")
}

fn format_of_url(url: &str) -> (Format, &'static str) {
    let lower = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    if lower.ends_with(".flac") {
        (Format::new(Codec::Flac), "flac")
    } else if lower.ends_with(".wav") {
        (Format::new(Codec::Wav), "wav")
    } else if lower.ends_with(".ogg") {
        (Format { bitrate_kbps: Some(192), ..Format::new(Codec::Vorbis) }, "ogg")
    } else if lower.ends_with(".m4a") {
        (Format { bitrate_kbps: Some(256), ..Format::new(Codec::Aac) }, "m4a")
    } else {
        (Format { bitrate_kbps: Some(192), ..Format::new(Codec::Mp3) }, "mp3")
    }
}

fn parse_duration(s: &str) -> Option<u32> {
    let parts: Vec<u32> = s.trim().split(':').map(|p| p.trim().parse().ok()).collect::<Option<Vec<_>>>()?;
    let secs = match parts.as_slice() {
        [m, s] => m.checked_mul(60)?.checked_add(*s)?,
        [h, m, s] => h.checked_mul(3600)?.checked_add(m.checked_mul(60)?)?.checked_add(*s)?,
        _ => return None,
    };
    secs.checked_mul(1000)
}

fn query_of(want: &Want) -> Option<String> {
    let franchise = want.title.as_deref().and_then(franchise_of).or_else(|| want.album.as_deref().and_then(franchise_of));
    franchise.or_else(|| want.album.as_deref().filter(|a| is_soundtrack(a)).map(album_core))
}

fn queries(want: &Want) -> Vec<String> {
    let mut out = Vec::new();
    let Some(first) = query_of(want) else { return out };
    let mut push = |s: String| {
        let s = s.trim().to_owned();
        if s.len() >= 2 && !out.iter().any(|x: &String| x.eq_ignore_ascii_case(&s)) {
            out.push(s);
        }
    };
    push(first);
    if let Some(a) = want.album.as_deref() {
        push(album_core(a));
    }
    out
}

fn album_matches(hit: &AlbumHit, want: &Want) -> bool {
    let hay = title_key(&hit.title).base;
    if hay.is_empty() {
        return false;
    }
    let needles: Vec<String> = want
        .album
        .as_deref()
        .map(album_keys)
        .unwrap_or_default()
        .into_iter()
        .chain(want.album.as_deref().and_then(franchise_of).map(|f| title_key(&f).base))
        .chain(want.title.as_deref().and_then(franchise_of).map(|f| title_key(&f).base))
        .filter(|k| k.len() >= 2)
        .collect();
    needles.iter().any(|n| contains_words(&hay, n) || contains_words(n, &hay) || similarity(&hay, n) >= 0.78)
}

fn pick_track<'a>(tracks: &'a [TrackRow], want: &Want) -> Option<&'a TrackRow> {
    let wanted = want.title.as_deref()?;
    let keys = title_keys(wanted);
    let mut best: Option<(f64, &TrackRow)> = None;
    for t in tracks {
        let tk = title_key(&t.title).base;
        let sim = keys.iter().map(|k| similarity(k, &tk)).fold(0.0f64, f64::max);
        if sim < TITLE {
            continue;
        }
        if let (Some(w), Some(d)) = (want.duration_ms, t.duration_ms)
            && w.abs_diff(d) > 15_000
        {
            continue;
        }
        if best.is_none_or(|(b, _)| sim > b) {
            best = Some((sim, t));
        }
    }
    best.map(|(_, t)| t)
}

impl Source for Zophar {
    fn key(&self) -> SourceKey {
        SourceKey::Zophar
    }

    fn name(&self) -> &str {
        "Zophar"
    }

    fn search<'a>(&'a self, want: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async move {
            let qs = queries(want);
            if qs.is_empty() {
                return Ok(Vec::new());
            }
            let mut hits: Vec<AlbumHit> = Vec::new();
            for q in qs {
                let url = format!("{}/music/search?search={}", self.base, enc(&q));
                let html = self.page(&url).await?;
                for h in parse_search(&html) {
                    if album_matches(&h, want) && !hits.iter().any(|x| x.href == h.href) {
                        hits.push(h);
                    }
                }
                if !hits.is_empty() {
                    break;
                }
            }
            let mut offers = Vec::new();
            for hit in hits.into_iter().take(ALBUMS) {
                let page_url = self.url(&hit.href);
                let html = match self.page(&page_url).await {
                    Ok(h) => h,
                    Err(e) if e.is_refusal() => return Err(e),
                    Err(_) => continue,
                };
                let tracks = parse_tracklist(&html);
                if tracks.is_empty() {
                    continue;
                }
                let (fmt, _) = format_of_url(&tracks[0].url);
                match want.scope {
                    WantScope::Album => {
                        let title = if hit.console.is_empty() {
                            hit.title.clone()
                        } else {
                            format!("{} ({})", hit.title, hit.console)
                        };
                        let handle = serde_json::to_string(&Handle::Album { tracks }).unwrap_or_default();
                        offers.push(Offer {
                            source: SourceKey::Zophar,
                            provider: "Zophar".into(),
                            id: format!("zophar:album:{}", hit.href),
                            title,
                            artist: want.artists.first().cloned(),
                            track_title: None,
                            album: Some(hit.title),
                            duration_ms: None,
                            isrc: None,
                            scope: OfferScope::Album,
                            format: Some(fmt),
                            size_bytes: None,
                            seeders: None,
                            info_url: Some(page_url),
                            handle,
                        });
                    }
                    WantScope::Track => {
                        if let Some(t) = pick_track(&tracks, want) {
                            let (tfmt, text) = format_of_url(&t.url);
                            let handle = serde_json::to_string(&Handle::Track {
                                url: self.url(&t.url),
                                title: t.title.clone(),
                                ext: text.to_owned(),
                            })
                            .unwrap_or_default();
                            offers.push(Offer {
                                source: SourceKey::Zophar,
                                provider: "Zophar".into(),
                                id: format!("zophar:{}:{}", hit.href, t.number),
                                title: format!("{} — {}", hit.title, t.title),
                                artist: want.artists.first().cloned(),
                                track_title: Some(t.title.clone()),
                                album: Some(hit.title),
                                duration_ms: t.duration_ms,
                                isrc: None,
                                scope: OfferScope::Track,
                                format: Some(tfmt),
                                size_bytes: None,
                                seeders: None,
                                info_url: Some(page_url),
                                handle,
                            });
                        }
                    }
                }
            }
            Ok(offers)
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
            let handle: Handle = serde_json::from_str(&offer.handle).map_err(|e| SourceError::Parse(e.to_string()))?;
            match handle {
                Handle::Track { url, title, ext } => {
                    let ext = crate::http::safe_ext(&ext, "mp3");
                    let name = format!("{}.{ext}", safe_name(&title));
                    let target = crate::http::safe_child_path(dest, &name)?;
                    let path = self.fetch_file(&url, &target, progress).await?;
                    Ok(Fetched::Files(vec![path]))
                }
                Handle::Album { tracks } => {
                    let rows: Vec<(TrackRow, String, String)> = tracks
                        .into_iter()
                        .enumerate()
                        .map(|(i, t)| {
                            let prefix = track_prefix(&t.number, i);
                            let name = format!("{prefix} - {}", safe_name(&t.title));
                            let title = t.title.clone();
                            (t, name, title)
                        })
                        .collect();
                    let todo = left_out(rows, &want.got);
                    let total = todo.len() as u64;
                    let done = Arc::new(AtomicU64::new(0));
                    fetch_each(todo, Patience::default(), |row, name| {
                        let done = done.clone();
                        let progress = progress.clone();
                        async move {
                            let (_, ext) = format_of_url(&row.url);
                            let url = self.url(&row.url);
                            let path = self.fetch_file(&url, &dest.join(format!("{name}.{ext}")), Arc::new(|_, _| {})).await?;
                            let n = done.fetch_add(1, Ordering::Relaxed) + 1;
                            progress(n, Some(total));
                            Ok(path)
                        }
                    })
                    .await
                }
            }
        })
    }
}

fn track_prefix(number: &str, index: usize) -> String {
    let trimmed = number.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c == '.' || c.is_whitespace()) {
        return format!("{:02}", index + 1);
    }
    let clean = safe_name(trimmed);
    if clean.is_empty() || clean.chars().all(|c| c == '.' || c == '_' || c.is_whitespace()) {
        format!("{:02}", index + 1)
    } else {
        clean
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

    fn fake_mp3() -> Vec<u8> {
        let mut b = b"ID3\x03\x00\x00\x00\x00\x00\x00".to_vec();
        b.extend_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
        b.extend_from_slice(&[0u8; 64]);
        b
    }

    #[tokio::test]
    async fn parses_zophar_search_and_downloads_track_and_album() {
        let server = MockServer::start().await;
        let search_html = r#"
        <table class="regular_table">
            <tr>
                <td class="name"><a href="/music/nintendo-snes-spc/chrono-trigger">Chrono Trigger</a></td>
                <td class="console">Nintendo SNES (SPC)</td>
                <td class="year">1995</td>
            </tr>
        </table>"#;
        let album_html = format!(
            r#"
        <table id="tracklist">
            <tr class="regularrow trackrow">
                <td class="number">101.</td>
                <td class="name">Presentiment</td>
                <td class="length">0:34</td>
                <td class="download"><a href="{u}/soundfiles/101.mp3">Download</a></td>
            </tr>
            <tr class="regularrow trackrow">
                <td class="number">102.</td>
                <td class="name">Wind Scene</td>
                <td class="length">3:15</td>
                <td class="download"><a href="{u}/soundfiles/102.mp3">Download</a></td>
            </tr>
        </table>"#,
            u = server.uri()
        );
        Mock::given(path("/music/search"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(search_html, "text/html"))
            .mount(&server)
            .await;
        Mock::given(path("/music/nintendo-snes-spc/chrono-trigger"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(album_html, "text/html"))
            .mount(&server)
            .await;
        for f in ["/soundfiles/101.mp3", "/soundfiles/102.mp3"] {
            Mock::given(path(f))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(fake_mp3()))
                .mount(&server)
                .await;
        }

        let zophar = Zophar::with_pace(&server.uri(), Duration::ZERO);
        let non_ost = Want {
            artists: vec!["nyan.mp3".into()],
            album: Some("digital.castle".into()),
            scope: WantScope::Album,
            ..Want::default()
        };
        assert!(zophar.search(&non_ost).await.unwrap().is_empty(), "non-soundtrack is skipped");

        let want = Want {
            artists: vec!["Yasunori Mitsuda".into()],
            title: Some("Wind Scene".into()),
            album: Some("Chrono Trigger Original Soundtrack".into()),
            duration_ms: Some(195_000),
            scope: WantScope::Track,
            ..Want::default()
        };
        let offers = zophar.search(&want).await.unwrap();
        assert_eq!(offers.len(), 1);
        assert_eq!(offers[0].source, SourceKey::Zophar);
        let dir = tempfile::tempdir().unwrap();
        let got = zophar.fetch(&offers[0], &want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 1);

        let album_want = Want {
            artists: vec!["Yasunori Mitsuda".into()],
            album: Some("Chrono Trigger Original Soundtrack".into()),
            scope: WantScope::Album,
            ..Want::default()
        };
        let albums = zophar.search(&album_want).await.unwrap();
        assert_eq!(albums.len(), 1);
        let got = zophar.fetch(&albums[0], &album_want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 2);
    }

    #[tokio::test]
    async fn sanitizes_untrusted_track_numbers_in_album_paths() {
        assert_eq!(track_prefix("../evil", 0), ".._evil");
        assert_eq!(track_prefix("1/2", 1), "1_2");
        assert_eq!(track_prefix("CD1:01", 2), "CD1_01");
        assert_eq!(track_prefix("..", 3), "04");
        assert_eq!(track_prefix(" . ", 4), "05");
        assert_eq!(track_prefix("", 5), "06");
        assert_eq!(track_prefix("../..", 6), "07");

        let server = MockServer::start().await;
        for f in ["/t1.mp3", "/t2.mp3", "/t3.mp3", "/t4.mp3"] {
            Mock::given(path(f))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(fake_mp3()))
                .mount(&server)
                .await;
        }
        let tracks = vec![
            TrackRow { number: "../evil".into(), title: "One".into(), duration_ms: None, url: format!("{}/t1.mp3", server.uri()) },
            TrackRow { number: "1/2".into(), title: "Two".into(), duration_ms: None, url: format!("{}/t2.mp3", server.uri()) },
            TrackRow { number: "CD1:01".into(), title: "Three".into(), duration_ms: None, url: format!("{}/t3.mp3", server.uri()) },
            TrackRow { number: "..".into(), title: "Four".into(), duration_ms: None, url: format!("{}/t4.mp3", server.uri()) },
        ];
        let offer = Offer {
            source: SourceKey::Zophar,
            provider: "Zophar".into(),
            id: "zophar:album:test".into(),
            title: "Test OST".into(),
            artist: None,
            track_title: None,
            album: Some("Test OST".into()),
            duration_ms: None,
            isrc: None,
            scope: OfferScope::Album,
            format: Some(Format::new(Codec::Mp3)),
            size_bytes: None,
            seeders: None,
            info_url: None,
            handle: serde_json::to_string(&Handle::Album { tracks }).unwrap(),
        };
        let want = Want {
            artists: vec!["Composer".into()],
            album: Some("Test OST".into()),
            scope: WantScope::Album,
            ..Want::default()
        };
        let dir = tempfile::tempdir().unwrap();
        let zophar = Zophar::with_pace(&server.uri(), Duration::ZERO);
        let got = zophar.fetch(&offer, &want, dir.path(), Arc::new(|_, _| {})).await.unwrap();
        let Fetched::Files(files) = got else { panic!("{got:?}") };
        assert_eq!(files.len(), 4);
        for f in &files {
            assert_eq!(f.parent(), Some(dir.path()), "must stay directly inside dest: {f:?}");
            let name = f.file_name().unwrap().to_str().unwrap();
            assert!(!name.contains('/') && !name.contains('\\') && !name.contains(':'), "{name}");
        }
        assert!(dir.path().join(".._evil - One.mp3").is_file());
        assert!(dir.path().join("1_2 - Two.mp3").is_file());
        assert!(dir.path().join("CD1_01 - Three.mp3").is_file());
        assert!(dir.path().join("04 - Four.mp3").is_file());
    }
}
