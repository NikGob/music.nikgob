//! Genius: plain lyrics, often the only text of a new release. No account:
//! the site's own search (`/api/search/multi`, what its search box asks)
//! finds the song, its public page has the text.
//!
//! The track's artists are matched one by one against Genius's own («MellSher»
//! and «и ещё 1 исполнитель» against «MellSher & и ещё 1 исполнитель (i eshe
//! 1 ispolnitel')»), and the search is asked again with the title alone when
//! the main artist and the title find nothing that fits.
//!
//! A song can be on Genius twice (a re-recording, «космоцветок (ONF)» next
//! to «Космоцветок» of 2020): when the track's album is known, the version
//! on that album wins. Translation and romanisation pages (by «Genius …»
//! accounts) are never taken.
//!
//! Genius's bot check turns this client away with 403 at times (November
//! 2026: every request, for hours, while the system's curl got through):
//! then a registered platform HTTP fallback (e.g. Android `HttpURLConnection`)
//! or the system's curl asks for the rest of the session.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use serde::Deserialize;
use url::Url;

use crate::error::{MetadataError, Result};
use crate::http::{Http, Service, base_url, build_url, ok_body, parse_json};
use crate::text::{album_key, artist_key, search_artist, search_title, similarity, title_key};

const DEFAULT_BASE: &str = "https://genius.com/";
/// The pages answer a browser; the default client gets a challenge.
const BROWSER: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36";
const BROWSER_ACCEPT: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";
const BROWSER_ACCEPT_LANGUAGE: &str = "en-US,en;q=0.9";
const BROWSER_REFERER: &str = "https://genius.com/";
const CURL_MAX_RETRIES: usize = 2;
const CURL_RETRY_BACKOFF: Duration = Duration::from_millis(500);
const MIN_TITLE_SIMILARITY: f64 = 0.85;
const MIN_ARTIST_SIMILARITY: f64 = 0.7;
/// Candidates whose album is looked at when there are several.
const ALBUM_CHECKS: usize = 3;
/// When the current matching came (2026-11-06 UTC): a miss stored before it
/// was found by an older one and is worth asking again.
pub const MATCHING_SINCE: i64 = 1_793_923_200_000;

/// Platform HTTP fallback invoked with `(url, user_agent)` when `reqwest` is
/// turned away with HTTP 403. Returns `Ok((status, body))` or a transport error
/// message.
pub type HttpFallbackFn = fn(&str, &str) -> std::result::Result<(u16, Vec<u8>), String>;

static HTTP_FALLBACK: RwLock<Option<HttpFallbackFn>> = RwLock::new(None);

/// Registers a platform HTTP fallback for Genius requests after a 403 response.
/// When set, Genius uses this hook instead of spawning `curl`.
pub fn set_http_fallback(f: HttpFallbackFn) {
    *HTTP_FALLBACK.write().unwrap_or_else(PoisonError::into_inner) = Some(f);
}

fn http_fallback() -> Option<HttpFallbackFn> {
    *HTTP_FALLBACK.read().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Artist {
    name: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct Song {
    id: u64,
    title: String,
    artist_names: String,
    primary_artist: Artist,
    url: String,
    lyrics_state: String,
    instrumental: bool,
}

#[derive(Clone, Debug)]
pub struct Genius {
    http: Http,
    base: Url,
    /// Genius turned the client away: curl asks (shared by the clones).
    turned_away: Arc<AtomicBool>,
}

impl Genius {
    pub fn new(http: Http) -> Self {
        Self { http, base: base_url(DEFAULT_BASE).expect("default base URL is valid"), turned_away: Arc::default() }
    }

    pub fn with_base_url(http: Http, base: &str) -> Result<Self> {
        Ok(Self { http, base: base_url(base)?, turned_away: Arc::default() })
    }

    async fn get(&self, url: Url) -> Result<Vec<u8>> {
        let mut reqwest_net_err: Option<String> = None;
        if !self.turned_away.load(Ordering::Relaxed) {
            self.http.wait_turn(Service::Genius).await;
            let req = self
                .http
                .client()
                .get(url.clone())
                .header(reqwest::header::USER_AGENT, BROWSER)
                .header(reqwest::header::ACCEPT, BROWSER_ACCEPT)
                .header(reqwest::header::ACCEPT_LANGUAGE, BROWSER_ACCEPT_LANGUAGE)
                .header(reqwest::header::REFERER, BROWSER_REFERER);
            let via = if http_fallback().is_some() {
                "platform HTTP fallback"
            } else {
                "curl"
            };
            match req.send().await {
                Ok(resp) if resp.status() == reqwest::StatusCode::FORBIDDEN => {
                    log::info!("genius: turned away (403), asking through {via} from now on");
                    self.turned_away.store(true, Ordering::Relaxed);
                }
                Ok(resp) if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS => {
                    let hinted = resp
                        .headers()
                        .get(reqwest::header::RETRY_AFTER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|v| v.trim().parse::<u64>().ok())
                        .map(Duration::from_secs);
                    return Err(MetadataError::RateLimited(hinted));
                }
                Ok(resp) => match ok_body(resp).await {
                    Ok(body) => return Ok(body),
                    Err(MetadataError::Network(e)) => {
                        log::info!("genius: reqwest failed ({e}), trying {via}");
                        reqwest_net_err = Some(e);
                    }
                    Err(e) => return Err(e),
                },
                Err(e) => {
                    let msg = e.without_url().to_string();
                    log::info!("genius: reqwest failed ({msg}), trying {via}");
                    reqwest_net_err = Some(msg);
                }
            }
        }
        self.http.wait_turn(Service::Genius).await;
        let got = if let Some(fallback) = http_fallback() {
            tokio::task::spawn_blocking(move || run_http_fallback(fallback, &url))
                .await
                .map_err(|e| MetadataError::Network(format!("http fallback: {e}")))?
        } else {
            tokio::task::spawn_blocking(move || curl(&url))
                .await
                .map_err(|e| MetadataError::Network(format!("curl: {e}")))?
        };
        match &got {
            Ok(_) if reqwest_net_err.is_some() => {
                // Fallback succeeded where reqwest failed (e.g. TLS/schannel): keep using it.
                self.turned_away.store(true, Ordering::Relaxed);
            }
            Err(MetadataError::NotConfigured(_)) => {
                // No curl here: the client is tried again next time.
                self.turned_away.store(false, Ordering::Relaxed);
                if let Some(msg) = reqwest_net_err {
                    return Err(MetadataError::Network(msg));
                }
            }
            _ => {}
        }
        got
    }

    async fn search(&self, query: &str) -> Result<Vec<Song>> {
        #[derive(Deserialize)]
        struct Hit {
            #[serde(rename = "type")]
            kind: String,
            result: serde_json::Value,
        }
        #[derive(Deserialize)]
        struct Section {
            hits: Vec<Hit>,
        }
        #[derive(Deserialize)]
        struct Resp {
            sections: Vec<Section>,
        }
        #[derive(Deserialize)]
        struct Envelope {
            response: Resp,
        }
        let url = build_url(&self.base, "api/search/multi", &[("q", query)])?;
        let env: Envelope = parse_json(&self.get(url).await?)?;
        let mut out: Vec<Song> = Vec::new();
        for s in env.response.sections {
            for h in s.hits {
                if h.kind != "song" {
                    continue;
                }
                if let Ok(song) = serde_json::from_value::<Song>(h.result)
                    && !out.iter().any(|o| o.id == song.id)
                {
                    out.push(song);
                }
            }
        }
        Ok(out)
    }

    async fn album(&self, id: u64) -> Result<Option<String>> {
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Album {
            name: String,
        }
        #[derive(Deserialize, Default)]
        #[serde(default)]
        struct Detail {
            album: Option<Album>,
        }
        #[derive(Deserialize)]
        struct Resp {
            song: Detail,
        }
        #[derive(Deserialize)]
        struct Envelope {
            response: Resp,
        }
        let url = build_url(&self.base, &format!("api/songs/{id}"), &[])?;
        let env: Envelope = parse_json(&self.get(url).await?)?;
        Ok(env.response.song.album.map(|a| a.name).filter(|n| !n.trim().is_empty()))
    }

    /// The plain text of the song, `None` when Genius has none. `artists`:
    /// the track's credited artists, the main one first (one shown credit
    /// such as «A, B» or «A feat. B» is split here).
    pub async fn find(&self, artists: &[&str], title: &str, album: Option<&str>) -> Result<Option<String>> {
        let names = credited(artists);
        let mut found = Vec::new();
        for query in queries(&names, title) {
            found = self.search(&query).await?.into_iter().filter(|s| same_song(s, &names, title)).collect();
            if !found.is_empty() {
                break;
            }
        }
        if found.is_empty() {
            return Ok(None);
        }
        if let Some(album) = album.map(album_key).filter(|a| !a.is_empty())
            && found.len() > 1
        {
            let mut best: Option<(f64, usize)> = None;
            for (i, s) in found.iter().enumerate().take(ALBUM_CHECKS) {
                let name = match self.album(s.id).await {
                    Ok(Some(name)) => name,
                    Ok(None) => continue,
                    Err(MetadataError::RateLimited(after)) => {
                        log::debug!("genius: album lookup for song {} rate limited ({after:?}), stopping album checks", s.id);
                        break;
                    }
                    Err(e) => {
                        log::debug!("genius: album lookup for song {} failed: {e}", s.id);
                        continue;
                    }
                };
                let sim = similarity(&album, &album_key(&name)).max(similarity(&album, &album_key(base_part(&name))));
                if best.is_none_or(|(b, _)| sim > b) {
                    best = Some((sim, i));
                }
            }
            if let Some((sim, i)) = best
                && sim >= MIN_TITLE_SIMILARITY
            {
                let s = found.remove(i);
                found.insert(0, s);
            }
        }
        let song = &found[0];
        if song.instrumental {
            return Ok(None);
        }
        let Some(page) = resolve_song_page(&self.base, &song.url)? else {
            return Ok(None);
        };
        let html = String::from_utf8_lossy(&self.get(page).await?).into_owned();
        Ok(lyrics_of(&html).filter(|t| !t.trim().is_empty()))
    }
}

fn is_genius_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("genius.com")
        || host
            .len()
            .checked_sub(".genius.com".len())
            .is_some_and(|i| host.is_char_boundary(i) && host[i..].eq_ignore_ascii_case(".genius.com"))
}

fn is_allowed_song_url(u: &Url, base: &Url) -> bool {
    if u.scheme() == "https" && u.host_str().is_some_and(is_genius_host) {
        return true;
    }
    // Allow mock server URLs in tests when `base` is not production genius.com.
    base.host_str().is_some_and(|h| !is_genius_host(h))
        && u.scheme() == base.scheme()
        && u.host_str() == base.host_str()
        && u.port_or_known_default() == base.port_or_known_default()
}

fn resolve_song_page(base: &Url, raw: &str) -> Result<Option<Url>> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    let page = match Url::parse(raw) {
        Ok(parsed) => {
            if !is_allowed_song_url(&parsed, base) {
                log::warn!("genius: rejecting disallowed song URL: {parsed}");
                return Ok(None);
            }
            parsed
        }
        Err(_) => {
            // Protocol-relative URLs like `//evil.com/...` must not escape `base`.
            if raw.starts_with("//") {
                return Ok(None);
            }
            let joined = build_url(base, raw.trim_start_matches('/'), &[])?;
            if !is_allowed_song_url(&joined, base) {
                log::warn!("genius: rejecting escaped relative song URL: {joined}");
                return Ok(None);
            }
            joined
        }
    };
    // Tests serve the page from the mock server.
    let page = if base.host_str().is_some_and(is_genius_host) {
        page
    } else {
        build_url(base, page.path().trim_start_matches('/'), &[])?
    };
    Ok(Some(page))
}

fn run_http_fallback(fallback: HttpFallbackFn, url: &Url) -> Result<Vec<u8>> {
    let (status, body) = fallback(url.as_str(), BROWSER).map_err(MetadataError::Network)?;
    map_status(status, body)
}

fn map_status(status: u16, body: Vec<u8>) -> Result<Vec<u8>> {
    match status {
        200..=299 => Ok(body),
        404 => Err(MetadataError::NotFound),
        429 => Err(MetadataError::RateLimited(None)),
        _ => Err(MetadataError::Status {
            status,
            body: String::from_utf8_lossy(&body).chars().take(200).collect(),
        }),
    }
}

struct CurlOutput {
    success: bool,
    code: Option<i32>,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Curl exit codes that represent transient transport failures worth retrying:
/// 28 (timeout), 35 (TLS/SSL connect error), 52 (empty reply), 56 (recv reset).
fn is_transient_curl_exit(code: Option<i32>) -> bool {
    matches!(code, Some(28 | 35 | 52 | 56))
}

fn curl_args(url: &str, compressed: bool) -> Vec<String> {
    let mut args = vec![
        "--silent".into(),
        "--show-error".into(),
        "--location".into(),
        "--proto".into(),
        "=http,https".into(),
        "--proto-redir".into(),
        "=http,https".into(),
        "--max-filesize".into(),
        "16777216".into(),
        "--connect-timeout".into(),
        "10".into(),
        "--max-time".into(),
        "25".into(),
    ];
    if compressed {
        args.push("--compressed".into());
    }
    args.extend([
        "--user-agent".into(),
        BROWSER.into(),
        "-H".into(),
        format!("Accept: {BROWSER_ACCEPT}"),
        "-H".into(),
        format!("Accept-Language: {BROWSER_ACCEPT_LANGUAGE}"),
        "-H".into(),
        format!("Referer: {BROWSER_REFERER}"),
        "--write-out".into(),
        "%{http_code}".into(),
        "--".into(),
        url.into(),
    ]);
    args
}

fn curl_once(url: &Url, compressed: bool) -> Result<CurlOutput> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(MetadataError::Network(format!("curl: unsupported scheme {}", url.scheme())));
    }
    let mut cmd = std::process::Command::new("curl");
    cmd.args(curl_args(url.as_str(), compressed))
        .stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window flashing up.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => MetadataError::NotConfigured("curl"),
        _ => MetadataError::Network(format!("curl: {e}")),
    })?;
    Ok(CurlOutput {
        success: out.status.success(),
        code: out.status.code(),
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

fn curl_with(
    backoff: Duration,
    mut run: impl FnMut(bool) -> Result<CurlOutput>,
) -> Result<Vec<u8>> {
    let mut compressed = true;
    let mut retries = 0usize;
    loop {
        let out = run(compressed)?;
        if out.success {
            // The body, then the three digits of the status.
            let mut body = out.stdout;
            let at = body
                .len()
                .checked_sub(3)
                .ok_or_else(|| MetadataError::Parse("curl: no status".into()))?;
            let status: u16 = std::str::from_utf8(&body[at..])
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| MetadataError::Parse("curl: no status".into()))?;
            body.truncate(at);
            return map_status(status, body);
        }
        // Exit code 2: curl rejected an unsupported option (e.g. --compressed without libz).
        if compressed && out.code == Some(2) {
            log::debug!("genius: curl exited with code 2, retrying without --compressed");
            compressed = false;
            continue;
        }
        if is_transient_curl_exit(out.code) && retries < CURL_MAX_RETRIES {
            retries += 1;
            let err = String::from_utf8_lossy(&out.stderr);
            log::debug!(
                "genius: curl exit {:?} ({}), retry {retries}/{CURL_MAX_RETRIES} in {backoff:?}",
                out.code,
                err.trim()
            );
            if !backoff.is_zero() {
                std::thread::sleep(backoff);
            }
            continue;
        }
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(MetadataError::Network(format!("curl: {}", err.trim())));
    }
}

/// `url` through the system's curl (in Windows since 10 1803), as
/// [`ok_body`] would read it. No curl: [`MetadataError::NotConfigured`].
fn curl(url: &Url) -> Result<Vec<u8>> {
    curl_with(CURL_RETRY_BACKOFF, |compressed| curl_once(url, compressed))
}

/// «космоцветок (cosmoflower) (ONF)» → «космоцветок»: Genius puts the
/// translation of a title in brackets (with or without a preceding space).
fn base_part(title: &str) -> &str {
    let trimmed = title.trim();
    match trimmed.find(['(', '[', '（']) {
        Some(i) => {
            let head = trimmed[..i].trim();
            if head.is_empty() { trimmed } else { head }
        }
        None => trimmed,
    }
}

/// Whether a parenthetical suffix is release/translation/feature noise rather
/// than an alternate or translated title.
fn paren_is_noise(inner: &str) -> bool {
    let lower = inner.trim().to_lowercase();
    if lower.is_empty() {
        return true;
    }
    if [
        "feat.",
        "feat ",
        "ft.",
        "ft ",
        "featuring ",
        "prod.",
        "prod ",
        "with ",
        "при уч.",
        "при участии ",
    ]
    .iter()
    .any(|p| lower.starts_with(p))
    {
        return true;
    }
    const NOISE: &[&str] = &[
        "translation",
        "romanized",
        "romanization",
        "перевод",
        "remix",
        "ремикс",
        "live",
        "лайв",
        "acoustic",
        "акустика",
        "акустическая",
        "instrumental",
        "инструментал",
        "remaster",
        "remastered",
        "ремастер",
        "karaoke",
        "караоке",
        "demo",
        "deluxe",
        "edition",
        "version",
        "версия",
        "edit",
        "bonus",
        "explicit",
        "clean",
        "feat",
        "ft",
        "featuring",
        "prod",
    ];
    let mut count = 0usize;
    let mut single_year = false;
    for w in lower
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        count += 1;
        if NOISE.contains(&w) {
            return true;
        }
        single_year = count == 1
            && w.len() == 4
            && w.starts_with(['1', '2'])
            && w.bytes().all(|b| b.is_ascii_digit());
    }
    count == 0 || (count == 1 && single_year)
}

/// Extracts the first non-noise inner parenthetical/bracketed title, e.g.
/// «cursed blacksmith» from «проклятый кузнец (cursed blacksmith)».
fn paren_part(title: &str) -> Option<&str> {
    let mut rest = title;
    while let Some(open_idx) = rest.find(['(', '[', '（']) {
        let open = rest[open_idx..].chars().next()?;
        let close = match open {
            '(' => ')',
            '[' => ']',
            '（' => '）',
            _ => unreachable!(),
        };
        let after = &rest[open_idx + open.len_utf8()..];
        let close_idx = after.find(close)?;
        let inner = after[..close_idx].trim();
        if !inner.is_empty() && !paren_is_noise(inner) {
            return Some(inner);
        }
        rest = &after[close_idx + close.len_utf8()..];
    }
    None
}

/// The names to match: each credited artist, or one shown credit split
/// («A, B», «A feat. B» → «A», «B»). Only clear separators split: «и ещё 1
/// исполнитель», «Florence and the Machine» stay whole.
fn credited(artists: &[&str]) -> Vec<String> {
    let parts: Vec<String> = match artists {
        [one] => {
            let main = search_artist(one);
            let feat = one.trim().strip_prefix(main.as_str()).unwrap_or("");
            let feat = feat.trim_start().split_once(' ').map_or("", |(_, rest)| rest);
            main.split([',', '&', ';']).chain(feat.split([',', '&', ';'])).map(str::to_owned).collect()
        }
        many => many.iter().map(|a| search_artist(a)).collect(),
    };
    let mut out: Vec<String> = Vec::new();
    for part in parts {
        let part = part.trim();
        if !part.is_empty() && !out.iter().any(|o| o == part) {
            out.push(part.to_owned());
        }
    }
    out
}

/// What the search is asked, in order until one finds the song: the main
/// artist with the title, the main artist with the one-script title (when
/// bilingual), every artist with it (when there are several), the title alone,
/// and the one-script title alone.
fn queries(names: &[String], title: &str) -> Vec<String> {
    let clean = search_title(title);
    let single = one_script(title)
        .map(search_title)
        .filter(|s| !s.is_empty() && s != &clean);
    let mut out = Vec::new();
    let mut push = |q: String| {
        if !q.is_empty() && !out.contains(&q) {
            out.push(q);
        }
    };
    if let Some(main) = names.first() {
        push(format!("{main} {clean}"));
        if let Some(s) = &single {
            push(format!("{main} {s}"));
        }
    }
    if names.len() > 1 {
        push(format!("{} {clean}", names.join(" ")));
    }
    push(clean);
    if let Some(s) = single {
        push(s);
    }
    out
}

/// A Genius credit's names: the primary artist, every one in «A, B & C
/// (Ft. D)», each also without its transliteration in brackets.
fn genius_names(s: &Song) -> Vec<String> {
    let names = s.artist_names.replace(" (Ft. ", ", ").replace(" (Feat. ", ", ").replace(" (feat. ", ", ");
    let mut out = vec![artist_key(&s.primary_artist.name), artist_key(base_part(&s.primary_artist.name)), artist_key(&names)];
    for part in names.split([',', '&']) {
        let part = part.trim().trim_end_matches(')').trim();
        out.push(artist_key(part));
        out.push(artist_key(base_part(part)));
    }
    out.retain(|k| !k.is_empty());
    out
}

/// A title in two scripts, «Разгром (Mayhem)» or «Mayhem (Разгром)»: the
/// part before the bracket, which says the same in another script.
fn one_script(title: &str) -> Option<&str> {
    let trimmed = title.trim();
    let open = trimmed.find(['(', '[', '（'])?;
    let base = trimmed[..open].trim();
    if base.is_empty() {
        return None;
    }
    let rest = &trimmed[open..];
    let cyrillic = |t: &str| t.chars().any(|c| matches!(c, '\u{0400}'..='\u{04FF}'));
    let latin = |t: &str| t.chars().any(|c| c.is_ascii_alphabetic());
    let other = (cyrillic(base) && !cyrillic(rest) && latin(rest)) || (latin(base) && !latin(rest) && cyrillic(rest));
    other.then_some(base)
}

fn same_song(s: &Song, names: &[String], title: &str) -> bool {
    if s.primary_artist.name.starts_with("Genius ") || s.lyrics_state.eq_ignore_ascii_case("unreleased") {
        return false;
    }
    // A translation or romanisation page under the artist's own name.
    let lower = s.title.to_lowercase();
    if [
        "translation)",
        "romanized)",
        "перевод)",
        "translation]",
        "romanized]",
        "перевод]",
    ]
    .iter()
    .any(|w| lower.contains(w))
    {
        return false;
    }
    let theirs_main: Vec<String> = [s.title.as_str(), base_part(&s.title)]
        .into_iter()
        .map(|t| title_key(t).base)
        .filter(|k| !k.is_empty())
        .collect();
    let theirs_paren = paren_part(&s.title)
        .map(|t| title_key(t).base)
        .filter(|k| !k.is_empty());
    let ours_main: Vec<String> = [Some(title), one_script(title)]
        .into_iter()
        .flatten()
        .map(|o| title_key(o).base)
        .filter(|k| !k.is_empty())
        .collect();
    let ours_paren = paren_part(title)
        .map(|o| title_key(o).base)
        .filter(|k| !k.is_empty());
    // Compare main titles against main titles and against the other side's
    // parenthetical alternate title, without matching unrelated parentheticals
    // solely to each other.
    let mut t = ours_main
        .iter()
        .flat_map(|o| theirs_main.iter().chain(theirs_paren.iter()).map(move |t| similarity(o, t)))
        .fold(0.0, f64::max);
    if let Some(op) = &ours_paren {
        t = theirs_main
            .iter()
            .map(|tm| similarity(op, tm))
            .fold(t, f64::max);
    }
    if t < MIN_TITLE_SIMILARITY {
        return false;
    }
    let mut want: Vec<String> = names.iter().map(|n| artist_key(n)).filter(|k| !k.is_empty()).collect();
    if want.is_empty() {
        return true;
    }
    if names.len() > 1 {
        want.push(artist_key(&names.join(" & ")));
    }
    let theirs = genius_names(s);
    want.iter().any(|w| theirs.iter().any(|t| similarity(w, t) >= MIN_ARTIST_SIMILARITY))
}

/// The text of a song page: every `data-lyrics-container` block, line
/// breaks kept, tags and the blocks Genius excludes from selection (its
/// headers) dropped, section labels and zero-width spaces left out. What
/// is sung stays, a sung tag of the artist in the intro too («Мяу,
/// nyan.mp3» under «[Интро]»).
pub fn lyrics_of(html: &str) -> Option<String> {
    const MARK: &str = "data-lyrics-container=\"true\"";
    let mut out = String::new();
    let mut rest = html;
    let mut any = false;
    while let Some(at) = rest.find(MARK) {
        any = true;
        // Back to the `<div` that carries the mark, then past its `>`.
        let open = rest[..at].rfind('<').unwrap_or(at);
        let after = &rest[open..];
        let Some(gt) = after.find('>') else { break };
        let (inner, end) = container(&after[gt + 1..]);
        out.push_str(&text_of(inner));
        out.push('\n');
        rest = &after[gt + 1 + end..];
    }
    if !any {
        return None;
    }
    // Genius' editors leave zero-width spaces before some lines.
    let out = out.replace(['\u{200b}', '\u{feff}'], "");
    let lines: Vec<&str> = out
        .lines()
        .map(str::trim)
        .filter(|l| !(l.starts_with('[') && l.ends_with(']')))
        .collect();
    // Collapse runs of empty lines (between sections) into one.
    let mut text = String::new();
    let mut blank = true;
    for l in lines {
        if l.is_empty() {
            if !blank {
                text.push('\n');
            }
            blank = true;
        } else {
            text.push_str(l);
            text.push('\n');
            blank = false;
        }
    }
    Some(text.trim().to_owned()).filter(|t| !t.is_empty())
}

/// The inside of a `<div>` whose opening tag was just read: up to its
/// closing tag (nested divs counted), and how far that is.
fn container(s: &str) -> (&str, usize) {
    let mut depth = 1;
    let mut i = 0;
    while i < s.len() {
        let r = &s[i..];
        if r.starts_with("<div") {
            depth += 1;
        } else if r.starts_with("</div") {
            depth -= 1;
            if depth == 0 {
                let end = r.find('>').map_or(s.len(), |g| i + g + 1);
                return (&s[..i], end);
            }
        }
        i += r.chars().next().map_or(1, char::len_utf8);
    }
    (s, s.len())
}

/// Tags out, `<br>` as new lines, entities decoded; an element marked
/// `data-exclude-from-selection` is skipped whole.
fn text_of(html: &str) -> String {
    let mut out = String::new();
    let mut i = 0;
    while i < html.len() {
        let r = &html[i..];
        if r.starts_with('<') {
            let end = r.find('>').map_or(r.len(), |g| g + 1);
            let tag = &r[..end];
            if tag.starts_with("<br") {
                out.push('\n');
            } else if tag.contains("data-exclude-from-selection=\"true\"") {
                // Skip the element with its content.
                let name: String = tag[1..].chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
                let (_, len) = element(&r[end..], &name);
                i += end + len;
                continue;
            }
            i += end;
            continue;
        }
        if r.starts_with('&')
            && let Some(semi) = r.as_bytes()[..r.len().min(12)].iter().position(|&b| b == b';')
            && let Some(c) = entity(&r[1..semi])
        {
            out.push(c);
            i += semi + 1;
            continue;
        }
        let c = r.chars().next().unwrap_or(' ');
        out.push(c);
        i += c.len_utf8();
    }
    out
}

/// Like [`container`] for any element name.
fn element<'a>(s: &'a str, name: &str) -> (&'a str, usize) {
    let (open, close) = (format!("<{name}"), format!("</{name}"));
    let mut depth = 1;
    let mut i = 0;
    while i < s.len() {
        let r = &s[i..];
        if r.starts_with(&open) {
            depth += 1;
        } else if r.starts_with(&close) {
            depth -= 1;
            if depth == 0 {
                let end = r.find('>').map_or(s.len(), |g| i + g + 1);
                return (&s[..i], end);
            }
        }
        i += r.chars().next().map_or(1, char::len_utf8);
    }
    (s, s.len())
}

fn entity(name: &str) -> Option<char> {
    match name {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        n if n.starts_with("#x") || n.starts_with("#X") => u32::from_str_radix(&n[2..], 16).ok().and_then(char::from_u32),
        n if n.starts_with('#') => n[1..].parse().ok().and_then(char::from_u32),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use wiremock::matchers::{path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    static FALLBACK_LOCK: AtomicBool = AtomicBool::new(false);

    struct FallbackGuard;

    impl FallbackGuard {
        async fn acquire() -> Self {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while FALLBACK_LOCK
                .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for fallback test lock"
                );
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            *HTTP_FALLBACK.write().unwrap_or_else(PoisonError::into_inner) = None;
            Self
        }
    }

    impl Drop for FallbackGuard {
        fn drop(&mut self) {
            *HTTP_FALLBACK.write().unwrap_or_else(PoisonError::into_inner) = None;
            FALLBACK_LOCK.store(false, Ordering::Release);
        }
    }

    const PAGE: &str = r#"<html><body><div class="x">
        <div data-lyrics-container="true" class="Lyrics__Container"><div data-exclude-from-selection="true"><span>3 Contributors</span><div>Translations</div></div>[Куплет 1]<br/>Я <a href="/1"><span>смотрю</span></a> в небо,<br/>там&#x27;s космоцветок &amp; звёзды<br/><br/>[Припев]<br/>Лети</div>
        <div>Embed</div>
        <div data-lyrics-container="true">Второй <i>блок</i></div></body></html>"#;

    #[test]
    fn an_ampersand_before_cyrillic_is_text() {
        // A bare «&» with Cyrillic within its first 12 bytes: no entity, no panic.
        assert_eq!(text_of("Рок &Слово и Сердце"), "Рок &Слово и Сердце");
        assert_eq!(text_of("&amp;Сердце"), "&Сердце");
    }

    #[test]
    fn page_text_without_headers_and_labels() {
        let text = lyrics_of(PAGE).unwrap();
        assert_eq!(text, "Я смотрю в небо,\nтам's космоцветок & звёзды\n\nЛети\nВторой блок");
        assert!(lyrics_of("<html></html>").is_none());
    }

    /// The page of «Замок» by nyan.mp3 as Genius serves it: the header
    /// (contributors, «… Lyrics») is not text; the sung intro tag is,
    /// without the zero-width space before «nyan.pop».
    #[test]
    fn a_sung_intro_stays_and_the_header_goes() {
        let page = concat!(
            r#"<div data-lyrics-container="true" class="Lyrics__Container"><div data-exclude-from-selection="true" class="LyricsHeader__Container">"#,
            r#"<button><span><svg viewBox="0 0 22 16.47"><path d="M12.55"></path></svg><span>6 Contributors</span></span></button>"#,
            r#"<div><div><div><svg role="img"><path d="M4 16"></path></svg></div><h2>Замок (Castle) Lyrics</h2></div></div></div>"#,
            "[Текст песни «Замок»]<br/><br/>[Интро]<br/><i>Мяу, nyan.mp3</i><br/><i>\u{200b}nyan.pop</i><br/><br/>",
            "[Куплет 1]<br/>Я невменяемый (Ай)<br/>Грусть и тоска, не хватает внимания (Компании)<br/></div>",
        );
        let text = lyrics_of(page).unwrap();
        assert_eq!(text, "Мяу, nyan.mp3\nnyan.pop\n\nЯ невменяемый (Ай)\nГрусть и тоска, не хватает внимания (Компании)");
    }

    fn http() -> Http {
        Http::new(&crate::MetadataConfig::new("tests@example.invalid")).unwrap()
    }

    #[tokio::test]
    async fn the_version_on_the_tracks_album_wins_and_translations_are_skipped() {
        let server = MockServer::start().await;
        let hits = r#"{"response":{"sections":[{"type":"top_hit","hits":[{"type":"song","result":{"id":1,"title":"Космоцветок (Cosmoflower)","artist_names":"mzlff","primary_artist":{"name":"mzlff"},"url":"https://genius.com/old-lyrics","lyrics_state":"complete"}}]},
            {"type":"song","hits":[{"type":"song","result":{"id":1,"title":"Космоцветок (Cosmoflower)","artist_names":"mzlff","primary_artist":{"name":"mzlff"},"url":"https://genius.com/old-lyrics","lyrics_state":"complete"}},
            {"type":"song","result":{"id":2,"title":"космоцветок (cosmoflower) (ONF)","artist_names":"mzlff","primary_artist":{"name":"mzlff"},"url":"https://genius.com/new-lyrics","lyrics_state":"complete"}},
            {"type":"song","result":{"id":3,"title":"mzlff - космоцветок (cosmoflower) (ONF) (English Translation)","artist_names":"Genius English Translations","primary_artist":{"name":"Genius English Translations"},"url":"https://genius.com/tr-lyrics","lyrics_state":"complete"}}]}]}}"#;
        Mock::given(path("/api/search/multi")).and(query_param("q", "mzlff космоцветок")).respond_with(ResponseTemplate::new(200).set_body_raw(hits, "application/json")).mount(&server).await;
        let album = |name: &str| ResponseTemplate::new(200).set_body_raw(format!(r#"{{"response":{{"song":{{"album":{{"name":"{name}"}}}}}}}}"#), "application/json");
        Mock::given(path("/api/songs/1")).respond_with(album("Космоцветок (Cosmoflower)")).mount(&server).await;
        Mock::given(path("/api/songs/2")).respond_with(album("не забытое старое (old not forgotten)")).mount(&server).await;
        let page = |t: &str| ResponseTemplate::new(200).set_body_raw(format!(r#"<div data-lyrics-container="true">{t}</div>"#), "text/html");
        Mock::given(path("/old-lyrics")).respond_with(page("старый")).mount(&server).await;
        Mock::given(path("/new-lyrics")).respond_with(page("новый")).mount(&server).await;
        let g = Genius::with_base_url(http(), &server.uri()).unwrap();
        assert_eq!(g.find(&["mzlff"], "космоцветок", Some("не забытое старое")).await.unwrap().as_deref(), Some("новый"));
        // Without an album, the first hit.
        assert_eq!(g.find(&["mzlff"], "космоцветок", None).await.unwrap().as_deref(), Some("старый"));
        // Another song: nothing.
        Mock::given(path("/api/search/multi")).and(query_param("q", "mzlff другое")).respond_with(ResponseTemplate::new(200).set_body_raw(hits, "application/json")).mount(&server).await;
        Mock::given(path("/api/search/multi")).and(query_param("q", "другое")).respond_with(ResponseTemplate::new(200).set_body_raw(hits, "application/json")).mount(&server).await;
        assert_eq!(g.find(&["mzlff"], "другое", None).await.unwrap(), None);
    }

    fn song(id: u64, title: &str, artist_names: &str, primary: &str) -> String {
        format!(r#"{{"type":"song","result":{{"id":{id},"title":"{title}","artist_names":"{artist_names}","primary_artist":{{"name":"{primary}"}},"url":"https://genius.com/song-{id}","lyrics_state":"complete"}}}}"#)
    }

    fn hits(songs: &[String]) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(format!(r#"{{"response":{{"sections":[{{"type":"song","hits":[{}]}}]}}}}"#, songs.join(",")), "application/json")
    }

    /// A server that answers every other search with nothing and serves
    /// `song-<id>` pages with «text <id>».
    async fn server() -> MockServer {
        let server = MockServer::start().await;
        Mock::given(path("/api/search/multi")).respond_with(hits(&[])).with_priority(10).mount(&server).await;
        for id in 1..=9 {
            Mock::given(path(format!("/song-{id}")))
                .respond_with(ResponseTemplate::new(200).set_body_raw(format!(r#"<div data-lyrics-container="true">text {id}</div>"#), "text/html"))
                .mount(&server)
                .await;
        }
        server
    }

    /// «Разгром» by MellSher and «и ещё 1 исполнитель»: on Genius as
    /// «Разгром (Mayhem)» by «MellSher & и ещё 1 исполнитель (i eshe 1
    /// ispolnitel')». Each artist is matched on its own, and the shown
    /// credit as one string is split the same way.
    #[tokio::test]
    async fn a_song_of_several_artists_is_found_by_each_of_them() {
        let server = server().await;
        let razgrom = song(1, "Разгром (Mayhem)", "MellSher & и ещё 1 исполнитель (i eshe 1 ispolnitel')", "MellSher");
        Mock::given(path("/api/search/multi")).and(query_param("q", "MellSher Разгром")).respond_with(hits(&[razgrom.clone()])).mount(&server).await;
        let g = Genius::with_base_url(http(), &server.uri()).unwrap();
        let found = |artists: &'static [&'static str]| {
            let g = g.clone();
            async move { g.find(artists, "Разгром", Some("Разгром")).await.unwrap() }
        };
        assert_eq!(found(&["MellSher", "и ещё 1 исполнитель"]).await.as_deref(), Some("text 1"));
        assert_eq!(found(&["MellSher, и ещё 1 исполнитель"]).await.as_deref(), Some("text 1"));
        // Only the second artist known: found by the title alone.
        Mock::given(path("/api/search/multi")).and(query_param("q", "Разгром")).respond_with(hits(&[razgrom])).mount(&server).await;
        assert_eq!(found(&["и ещё 1 исполнитель"]).await.as_deref(), Some("text 1"));
    }

    /// The main artist with the title finds other songs: the title alone
    /// finds this one, the one by another artist of the same title is not
    /// taken, nor a translation page under the artist's own name.
    #[tokio::test]
    async fn the_title_alone_is_asked_when_the_artist_and_title_find_nothing() {
        let server = server().await;
        Mock::given(path("/api/search/multi")).and(query_param("q", "Кино Звезда"))
            .respond_with(hits(&[song(1, "Звезда по имени Солнце", "КИНО (KINO)", "КИНО (KINO)")])).mount(&server).await;
        Mock::given(path("/api/search/multi")).and(query_param("q", "Звезда")).respond_with(hits(&[
            song(2, "Звезда (Star)", "Другой", "Другой"),
            song(3, "Звезда (English Translation)", "Кино", "Кино"),
            song(4, "Звезда (Zvezda)", "КИНО (KINO)", "КИНО (KINO)"),
        ])).mount(&server).await;
        let g = Genius::with_base_url(http(), &server.uri()).unwrap();
        assert_eq!(g.find(&["Кино"], "Звезда", None).await.unwrap().as_deref(), Some("text 4"));
        // Another artist with a song of that title only: nothing.
        assert_eq!(g.find(&["Ария"], "Звезда", None).await.unwrap(), None);
    }

    /// A title in two scripts on our side matches Genius's one-script one.
    #[tokio::test]
    async fn a_title_with_its_translation_in_brackets_matches() {
        let server = server().await;
        Mock::given(path("/api/search/multi")).and(query_param("q", "mzlff Космоцветок Cosmoflower"))
            .respond_with(hits(&[song(5, "Космоцветок", "mzlff", "mzlff")])).mount(&server).await;
        let g = Genius::with_base_url(http(), &server.uri()).unwrap();
        assert_eq!(g.find(&["mzlff"], "Космоцветок (Cosmoflower)", None).await.unwrap().as_deref(), Some("text 5"));
    }

    /// Genius turns the client away: curl asks, for that request and the
    /// ones after it.
    #[tokio::test]
    async fn a_client_genius_turns_away_asks_through_curl() {
        let _guard = FallbackGuard::acquire().await;
        if std::process::Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let server = server().await;
        let razgrom = song(1, "Разгром (Mayhem)", "MellSher & и ещё 1 исполнитель (i eshe 1 ispolnitel')", "MellSher");
        let challenge = ResponseTemplate::new(403).set_body_raw("<!DOCTYPE html><title>Genius</title>", "text/html");
        Mock::given(path("/api/search/multi")).respond_with(challenge).up_to_n_times(1).with_priority(1).mount(&server).await;
        Mock::given(path("/api/search/multi")).and(query_param("q", "MellSher Разгром")).respond_with(hits(&[razgrom])).mount(&server).await;
        let g = Genius::with_base_url(http(), &server.uri()).unwrap();
        assert_eq!(g.find(&["MellSher"], "Разгром", None).await.unwrap().as_deref(), Some("text 1"));
        assert!(g.turned_away.load(Ordering::Relaxed));
        // Answers other than 200 read as the client's would.
        assert!(matches!(curl(&build_url(&g.base, "nowhere", &[]).unwrap()), Err(MetadataError::NotFound)));
    }

    #[test]
    fn credits_split_only_on_clear_separators() {
        assert_eq!(credited(&["MellSher, и ещё 1 исполнитель"]), ["MellSher", "и ещё 1 исполнитель"]);
        assert_eq!(credited(&["A feat. B & C"]), ["A", "B", "C"]);
        assert_eq!(credited(&["Florence and the Machine"]), ["Florence and the Machine"]);
        assert_eq!(credited(&["MellSher", "и ещё 1 исполнитель"]), ["MellSher", "и ещё 1 исполнитель"]);
        assert_eq!(queries(&credited(&["A", "B"]), "T"), ["A T", "A B T", "T"]);
        assert_eq!(queries(&[], "T"), ["T"]);
    }

    #[tokio::test]
    async fn album_disambiguation_failure_does_not_abort_find() {
        let server = server().await;
        Mock::given(path("/api/search/multi"))
            .and(query_param("q", "mzlff Космоцветок"))
            .respond_with(hits(&[
                song(1, "Космоцветок", "mzlff", "mzlff"),
                song(2, "Космоцветок (Live)", "mzlff", "mzlff"),
            ]))
            .mount(&server)
            .await;
        // First candidate's album endpoint fails with 500; second succeeds and matches.
        Mock::given(path("/api/songs/1"))
            .respond_with(ResponseTemplate::new(500))
            .mount(&server)
            .await;
        Mock::given(path("/api/songs/2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_raw(r#"{"response":{"song":{"album":{"name":"Live Session"}}}}"#, "application/json"),
            )
            .mount(&server)
            .await;
        let g = Genius::with_base_url(http(), &server.uri()).unwrap();
        assert_eq!(
            g.find(&["mzlff"], "Космоцветок", Some("Live Session")).await.unwrap().as_deref(),
            Some("text 2")
        );
    }

    #[tokio::test]
    async fn curl_maps_429_to_rate_limited() {
        if std::process::Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let server = MockServer::start().await;
        Mock::given(path("/limited"))
            .respond_with(ResponseTemplate::new(429))
            .mount(&server)
            .await;
        let url = build_url(&base_url(&server.uri()).unwrap(), "limited", &[]).unwrap();
        assert!(matches!(curl(&url), Err(MetadataError::RateLimited(None))));
    }

    #[tokio::test]
    async fn reqwest_sends_browser_headers() {
        let _guard = FallbackGuard::acquire().await;
        let server = MockServer::start().await;
        let razgrom = song(1, "Разгром", "MellSher", "MellSher");
        Mock::given(path("/api/search/multi"))
            .respond_with(hits(&[razgrom]))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/song-1"))
            .respond_with(ResponseTemplate::new(200).set_body_raw(
                r#"<div data-lyrics-container="true">browser headers ok</div>"#,
                "text/html",
            ))
            .expect(1)
            .mount(&server)
            .await;
        let g = Genius::with_base_url(
            http().with_rate_limits(crate::RateLimits::unlimited()),
            &server.uri(),
        )
        .unwrap();
        assert_eq!(
            g.find(&["MellSher"], "Разгром", None).await.unwrap().as_deref(),
            Some("browser headers ok")
        );
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 2);
        for req in &reqs {
            let hdr = |name: &str| req.headers.get(name).and_then(|v| v.to_str().ok());
            assert_eq!(hdr("user-agent"), Some(BROWSER));
            assert_eq!(hdr("accept"), Some(BROWSER_ACCEPT));
            assert_eq!(hdr("accept-language"), Some(BROWSER_ACCEPT_LANGUAGE));
            assert_eq!(hdr("referer"), Some(BROWSER_REFERER));
            assert!(
                hdr("accept-encoding").is_some_and(|v| v.contains("gzip")),
                "expected gzip in accept-encoding, got {:?}",
                hdr("accept-encoding")
            );
        }
    }

    #[test]
    fn curl_args_include_compression_headers_and_timeouts() {
        let with_comp = curl_args("https://genius.com/song", true);
        assert!(with_comp.contains(&"--compressed".to_owned()));
        assert!(with_comp.windows(2).any(|w| w == ["--connect-timeout", "10"]));
        assert!(with_comp.windows(2).any(|w| w == ["--max-time", "25"]));
        assert!(with_comp.windows(2).any(|w| w == ["--user-agent", BROWSER]));
        assert!(with_comp.contains(&format!("Accept: {BROWSER_ACCEPT}")));
        assert!(with_comp.contains(&format!("Accept-Language: {BROWSER_ACCEPT_LANGUAGE}")));
        assert!(with_comp.contains(&format!("Referer: {BROWSER_REFERER}")));

        let without_comp = curl_args("https://genius.com/song", false);
        assert!(!without_comp.contains(&"--compressed".to_owned()));
    }

    #[test]
    fn curl_retries_transient_errors_and_falls_back_from_unsupported_compressed() {
        // Exit code 2 drops --compressed without consuming a transient retry,
        // then transient exit codes 56 and 28 retry and succeed on the 3rd attempt.
        let mut seen = Vec::new();
        let mut step = 0usize;
        let body = curl_with(Duration::ZERO, |compressed| {
            seen.push(compressed);
            step += 1;
            Ok(match step {
                1 => CurlOutput { success: false, code: Some(2), stdout: Vec::new(), stderr: b"option --compressed unsupported".to_vec() },
                2 => CurlOutput { success: false, code: Some(56), stdout: Vec::new(), stderr: b"recv reset".to_vec() },
                3 => CurlOutput { success: false, code: Some(28), stdout: Vec::new(), stderr: b"timed out".to_vec() },
                _ => CurlOutput { success: true, code: Some(0), stdout: b"hello200".to_vec(), stderr: Vec::new() },
            })
        })
        .unwrap();
        assert_eq!(body, b"hello");
        assert_eq!(seen, [true, false, false, false]);

        // Exhausting 2 transient retries (3 attempts total) fails with Network error.
        let mut calls = 0usize;
        let err = curl_with(Duration::ZERO, |_| {
            calls += 1;
            Ok(CurlOutput { success: false, code: Some(35), stdout: Vec::new(), stderr: b"ssl reset".to_vec() })
        })
        .unwrap_err();
        assert_eq!(calls, 3);
        assert!(matches!(err, MetadataError::Network(msg) if msg.contains("ssl reset")));

        // Non-transient error (exit 6: could not resolve host) fails immediately.
        let mut calls = 0usize;
        let err = curl_with(Duration::ZERO, |_| {
            calls += 1;
            Ok(CurlOutput { success: false, code: Some(6), stdout: Vec::new(), stderr: b"dns".to_vec() })
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert!(matches!(err, MetadataError::Network(msg) if msg.contains("dns")));
    }

    #[tokio::test]
    async fn curl_sends_browser_headers_and_retries_empty_reply() {
        if std::process::Command::new("curl").arg("--version").output().is_err() {
            return;
        }
        let server = MockServer::start().await;
        Mock::given(path("/headers"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .mount(&server)
            .await;
        let url = build_url(&base_url(&server.uri()).unwrap(), "headers", &[]).unwrap();
        assert_eq!(curl(&url).unwrap(), b"ok");
        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 1);
        let hdr = |name: &str| reqs[0].headers.get(name).and_then(|v| v.to_str().ok());
        assert_eq!(hdr("user-agent"), Some(BROWSER));
        assert_eq!(hdr("accept"), Some(BROWSER_ACCEPT));
        assert_eq!(hdr("accept-language"), Some(BROWSER_ACCEPT_LANGUAGE));
        assert_eq!(hdr("referer"), Some(BROWSER_REFERER));

        // First connection closes immediately (curl exit 52/56), second serves 200 OK.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            use std::io::{Read, Write};
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                drop(sock);
            }
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 7\r\nConnection: close\r\n\r\nretried");
            }
        });
        let retry_url = Url::parse(&format!("http://{addr}/page")).unwrap();
        let got = tokio::task::spawn_blocking(move || curl(&retry_url))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, b"retried");
        handle.join().unwrap();
    }

    #[tokio::test]
    async fn reqwest_transport_error_fails_over_to_fallback_promptly() {
        static CALLS: Mutex<Vec<String>> = Mutex::new(Vec::new());

        fn mock_fallback(url: &str, _ua: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            CALLS.lock().unwrap_or_else(PoisonError::into_inner).push(url.to_owned());
            if url.contains("/api/search/multi") {
                let body = format!(
                    r#"{{"response":{{"sections":[{{"type":"song","hits":[{}]}}]}}}}"#,
                    song(1, "Разгром", "MellSher", "MellSher")
                );
                Ok((200, body.into_bytes()))
            } else if url.ends_with("/song-1") {
                Ok((200, br#"<div data-lyrics-container="true">recovered via fallback</div>"#.to_vec()))
            } else {
                Ok((404, Vec::new()))
            }
        }

        let _guard = FallbackGuard::acquire().await;
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        set_http_fallback(mock_fallback);

        // Listener accepts once and immediately drops the socket -> reqwest gets EOF/reset.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            use std::io::Read;
            if let Ok((mut sock, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = sock.read(&mut buf);
                drop(sock);
            }
        });

        let g = Genius::with_base_url(
            http().with_rate_limits(crate::RateLimits::unlimited()),
            &format!("http://{addr}/"),
        )
        .unwrap();
        assert_eq!(
            g.find(&["MellSher"], "Разгром", None).await.unwrap().as_deref(),
            Some("recovered via fallback")
        );
        assert!(g.turned_away.load(Ordering::Relaxed));
        handle.join().unwrap();

        let calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(calls.len(), 2, "search failover + subsequent page via fallback: {calls:?}");
    }

    #[tokio::test]
    async fn bilingual_parenthetical_matching_works_both_directions() {
        assert_eq!(base_part("проклятый кузнец (cursed blacksmith)"), "проклятый кузнец");
        assert_eq!(base_part("проклятый кузнец(cursed blacksmith)"), "проклятый кузнец");
        assert_eq!(base_part("проклятый кузнец [cursed blacksmith]"), "проклятый кузнец");
        assert_eq!(base_part("проклятый кузнец（cursed blacksmith）"), "проклятый кузнец");
        assert_eq!(base_part("(Everything I Do)"), "(Everything I Do)");

        assert_eq!(paren_part("проклятый кузнец (cursed blacksmith)"), Some("cursed blacksmith"));
        assert_eq!(paren_part("проклятый кузнец(cursed blacksmith)"), Some("cursed blacksmith"));
        assert_eq!(paren_part("cursed blacksmith [проклятый кузнец]"), Some("проклятый кузнец"));
        assert_eq!(paren_part("проклятый кузнец（cursed blacksmith）"), Some("cursed blacksmith"));
        assert_eq!(paren_part("Song (feat. Guest) (cursed blacksmith)"), Some("cursed blacksmith"));
        for noise in [
            "Song (English Translation)",
            "Song (Romanized)",
            "Song (Перевод)",
            "Song (Remix)",
            "Song (Live)",
            "Song (Acoustic)",
            "Song (Instrumental)",
            "Song (feat. Artist)",
            "Song (ft. Artist)",
        ] {
            assert_eq!(paren_part(noise), None, "expected noise to be skipped: {noise}");
        }

        // Bilingual input generates both full and single-script queries.
        assert_eq!(
            queries(&["Artist".into()], "проклятый кузнец (cursed blacksmith)"),
            [
                "Artist проклятый кузнец cursed blacksmith",
                "Artist проклятый кузнец",
                "проклятый кузнец cursed blacksmith",
                "проклятый кузнец",
            ]
        );

        let mk = |title: &str| Song {
            id: 1,
            title: title.into(),
            artist_names: "Artist".into(),
            primary_artist: Artist { name: "Artist".into() },
            url: "https://genius.com/song-1".into(),
            lyrics_state: "complete".into(),
            instrumental: false,
        };
        let names = credited(&["Artist"]);
        // Both directions: single-script ↔ bilingual, Cyrillic ↔ English parenthetical, swapped order.
        assert!(same_song(&mk("проклятый кузнец (cursed blacksmith)"), &names, "проклятый кузнец"));
        assert!(same_song(&mk("проклятый кузнец"), &names, "проклятый кузнец (cursed blacksmith)"));
        assert!(same_song(&mk("проклятый кузнец (cursed blacksmith)"), &names, "cursed blacksmith"));
        assert!(same_song(&mk("cursed blacksmith"), &names, "проклятый кузнец (cursed blacksmith)"));
        assert!(same_song(&mk("cursed blacksmith (проклятый кузнец)"), &names, "проклятый кузнец"));
        assert!(same_song(&mk("проклятый кузнец(cursed blacksmith)"), &names, "cursed blacksmith"));
        assert!(same_song(&mk("cursed blacksmith (проклятый кузнец)"), &names, "проклятый кузнец (cursed blacksmith)"));

        // Unrelated titles with similar parentheticals or noise suffixes do not falsely match.
        assert!(!same_song(&mk("Other Song (Part 1)"), &names, "Different Song (Part 2)"));
        assert!(!same_song(&mk("Other Song (Live)"), &names, "Live"));
        assert!(!same_song(&mk("проклятый кузнец (English Translation)"), &names, "проклятый кузнец"));

        // End-to-end find() falling back to the single-script query when the bilingual query returns empty.
        let server = server().await;
        Mock::given(path("/api/search/multi"))
            .and(query_param("q", "Artist проклятый кузнец"))
            .respond_with(hits(&[song(7, "проклятый кузнец (cursed blacksmith)", "Artist", "Artist")]))
            .mount(&server)
            .await;
        let g = Genius::with_base_url(
            http().with_rate_limits(crate::RateLimits::unlimited()),
            &server.uri(),
        )
        .unwrap();
        assert_eq!(
            g.find(&["Artist"], "проклятый кузнец (cursed blacksmith)", None).await.unwrap().as_deref(),
            Some("text 7")
        );
    }

    #[tokio::test]
    async fn http_fallback_hook_is_invoked_on_403_and_reused_without_curl() {
        static CALLS: Mutex<Vec<(String, String)>> = Mutex::new(Vec::new());

        fn mock_fallback(url: &str, ua: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            CALLS.lock().unwrap_or_else(PoisonError::into_inner).push((url.to_owned(), ua.to_owned()));
            if url.contains("/api/search/multi") {
                let body = format!(
                    r#"{{"response":{{"sections":[{{"type":"song","hits":[{}]}}]}}}}"#,
                    song(1, "Разгром", "MellSher", "MellSher")
                );
                Ok((200, body.into_bytes()))
            } else if url.ends_with("/song-1") {
                Ok((200, br#"<div data-lyrics-container="true">from fallback</div>"#.to_vec()))
            } else {
                Ok((404, Vec::new()))
            }
        }

        let _guard = FallbackGuard::acquire().await;
        CALLS.lock().unwrap_or_else(PoisonError::into_inner).clear();
        set_http_fallback(mock_fallback);

        let server = MockServer::start().await;
        Mock::given(path("/api/search/multi"))
            .respond_with(ResponseTemplate::new(403).set_body_raw("blocked", "text/html"))
            .expect(1)
            .mount(&server)
            .await;

        let g = Genius::with_base_url(
            http().with_rate_limits(crate::RateLimits::unlimited()),
            &server.uri(),
        )
        .unwrap();
        assert_eq!(
            g.find(&["MellSher"], "Разгром", None).await.unwrap().as_deref(),
            Some("from fallback")
        );
        assert!(g.turned_away.load(Ordering::Relaxed));

        let calls = CALLS.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(calls.len(), 2, "search retry + page fetch via fallback: {calls:?}");
        assert!(calls.iter().all(|(_, ua)| ua == BROWSER));
        assert!(calls[0].0.contains("/api/search/multi"));
        assert!(calls[1].0.ends_with("/song-1"));
        assert_eq!(
            server.received_requests().await.unwrap().len(),
            1,
            "only the initial 403 hit reqwest"
        );
    }

    #[test]
    fn http_fallback_maps_statuses_and_transport_errors() {
        let url = Url::parse("https://genius.com/test").unwrap();

        fn ok_hook(_: &str, _: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            Ok((200, b"hello".to_vec()))
        }
        fn not_found_hook(_: &str, _: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            Ok((404, b"missing".to_vec()))
        }
        fn rate_limited_hook(_: &str, _: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            Ok((429, b"slow down".to_vec()))
        }
        fn status_hook(_: &str, _: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            Ok((503, vec![b'x'; 250]))
        }
        fn err_hook(_: &str, _: &str) -> std::result::Result<(u16, Vec<u8>), String> {
            Err("connection reset".into())
        }

        assert_eq!(run_http_fallback(ok_hook, &url).unwrap(), b"hello");
        assert!(matches!(run_http_fallback(not_found_hook, &url), Err(MetadataError::NotFound)));
        assert!(matches!(
            run_http_fallback(rate_limited_hook, &url),
            Err(MetadataError::RateLimited(None))
        ));
        match run_http_fallback(status_hook, &url) {
            Err(MetadataError::Status { status: 503, body }) => assert_eq!(body.len(), 200),
            other => panic!("expected 503 status error, got {other:?}"),
        }
        match run_http_fallback(err_hook, &url) {
            Err(MetadataError::Network(msg)) => assert_eq!(msg, "connection reset"),
            other => panic!("expected network error, got {other:?}"),
        }
    }

    #[test]
    fn song_url_allowlist_blocks_ssrf_lfi_and_lookalike_hosts() {
        let prod = Url::parse(DEFAULT_BASE).unwrap();
        assert_eq!(
            resolve_song_page(&prod, "https://genius.com/Artist-song-lyrics").unwrap().map(|u| u.to_string()),
            Some("https://genius.com/Artist-song-lyrics".into())
        );
        assert_eq!(
            resolve_song_page(&prod, "https://www.genius.com/Artist-song-lyrics").unwrap().map(|u| u.to_string()),
            Some("https://www.genius.com/Artist-song-lyrics".into())
        );
        assert_eq!(
            resolve_song_page(&prod, "/Artist-song-lyrics").unwrap().map(|u| u.to_string()),
            Some("https://genius.com/Artist-song-lyrics".into())
        );
        for bad in [
            "https://evilgenius.com/song",
            "http://genius.com/song",
            "http://127.0.0.1:8080/admin",
            "file:///etc/passwd",
            "file:///C:/Windows/win.ini",
            "//evil.example/song",
            "https://attacker.tld/song",
        ] {
            assert_eq!(resolve_song_page(&prod, bad).unwrap(), None, "must reject {bad}");
        }
        let args = curl_args("https://genius.com/song", true);
        assert!(args.windows(2).any(|w| w == ["--proto", "=http,https"]));
        assert!(args.windows(2).any(|w| w == ["--proto-redir", "=http,https"]));
        assert!(args.windows(2).any(|w| w == ["--max-filesize", "16777216"]));
        assert_eq!(args[args.len() - 2], "--");
        assert!(curl_once(&Url::parse("file:///etc/passwd").unwrap(), false).is_err());
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// `cargo test -p nikgob-metadata genius_live -- --ignored`
    #[tokio::test]
    #[ignore = "asks genius.com"]
    async fn genius_live() {
        let g = Genius::new(Http::new(&crate::MetadataConfig::new("tests@example.invalid")).unwrap());
        let text = g.find(&["mzlff"], "космоцветок", Some("не забытое старое")).await.unwrap().unwrap();
        println!("{text}");
        assert!(text.lines().count() > 10);
        let text = g.find(&["MellSher", "и ещё 1 исполнитель"], "Разгром", Some("Разгром")).await.unwrap().unwrap();
        println!("{text}");
        assert!(text.lines().count() > 10);
    }
}

