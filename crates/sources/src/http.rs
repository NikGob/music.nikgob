//! What the web sources share: a client that reads like a browser, a pace
//! between requests to one site, a pause after a site turned us away
//! (a bot check, a ban, a rate limit), and downloads written to a `.part`
//! file renamed when whole.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use nikgob_core::source::{Progress, SourceError};
use reqwest::{Client, Response, StatusCode};
use tokio::io::AsyncWriteExt;

/// A desktop browser's User-Agent: khinsider's guard turns other agents away.
pub const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// A page or an API answer.
pub const PAGE_TIMEOUT: Duration = Duration::from_secs(30);
/// No byte of a download for this long: it stalled.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// Bigger downloads are refused (a track, or a hi-res album's track).
pub(crate) const MAX_FILE: u64 = 2 << 30;
/// Cap on HTML/JSON/manifest text bodies read into RAM from untrusted sources.
pub(crate) const MAX_TEXT_BYTES: u64 = 16 * 1024 * 1024;
/// Cap on a single DASH/audio segment buffered in RAM.
pub(crate) const MAX_SEGMENT_BYTES: u64 = 64 * 1024 * 1024;

static CLIENT: OnceLock<Client> = OnceLock::new();
static NO_REDIRECT: OnceLock<Client> = OnceLock::new();

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !v4.is_loopback()
                && !v4.is_private()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_documentation()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && a != 0
                && !(a == 100 && (64..=127).contains(&b))
        }
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public_ip(std::net::IpAddr::V4(v4));
            }
            let seg0 = v6.segments()[0];
            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && (seg0 & 0xfe00) != 0xfc00
                && (seg0 & 0xffc0) != 0xfe80
        }
    }
}

fn is_public_host(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(v4)) => is_public_ip(std::net::IpAddr::V4(v4)),
        Some(url::Host::Ipv6(v6)) => is_public_ip(std::net::IpAddr::V6(v6)),
        Some(url::Host::Domain(d)) => {
            let h = d.trim_end_matches('.').to_ascii_lowercase();
            !h.is_empty()
                && h != "localhost"
                && !h.ends_with(".localhost")
                && !h.ends_with(".local")
                && !h.ends_with(".internal")
        }
        None => false,
    }
}

/// Whether two URLs share scheme, host, and effective port.
pub(crate) fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(ua), Ok(ub)) = (url::Url::parse(a), url::Url::parse(b)) else {
        return false;
    };
    ua.scheme() == ub.scheme()
        && ua.host_str().zip(ub.host_str()).is_some_and(|(ha, hb)| ha.eq_ignore_ascii_case(hb))
        && ua.port_or_known_default() == ub.port_or_known_default()
}

/// Whether `raw` is a public `https://` URL (non-loopback, non-private, non-link-local).
pub(crate) fn is_public_https_url(raw: &str) -> bool {
    url::Url::parse(raw)
        .ok()
        .is_some_and(|u| u.scheme() == "https" && is_public_host(&u))
}

/// Validates a remote-supplied URL (from a third-party proxy, mirror, or MPD):
/// allowed when it shares origin with an explicitly configured base URL (or test
/// mock), or when it is a public `https://` URL.
pub(crate) fn check_remote_url(raw: &str, allowed_bases: &[&str]) -> Result<(), SourceError> {
    if allowed_bases.iter().any(|base| same_origin(raw, base)) || is_public_https_url(raw) {
        Ok(())
    } else {
        Err(SourceError::Parse("disallowed remote URL".into()))
    }
}

fn safe_redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let target = attempt.url();
        if !matches!(target.scheme(), "https" | "http") {
            return attempt.error("disallowed redirect scheme");
        }
        if is_public_host(target) {
            return attempt.follow();
        }
        // Only allow redirecting to a non-public host when the initial request
        // already targeted that exact host (e.g. local Subsonic or test mock).
        if let Some(first) = attempt.previous().first()
            && !is_public_host(first)
            && first.host_str() == target.host_str()
            && first.port_or_known_default() == target.port_or_known_default()
        {
            return attempt.follow();
        }
        attempt.error("disallowed redirect to private or loopback host")
    })
}

fn client_builder() -> reqwest::ClientBuilder {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .redirect(safe_redirect_policy())
        .tcp_nodelay(true)
        .tcp_keepalive(Some(Duration::from_secs(30)))
        .http2_adaptive_window(true)
        .http2_keep_alive_interval(Some(Duration::from_secs(30)))
        .http2_keep_alive_timeout(Duration::from_secs(10))
        .http2_keep_alive_while_idle(false)
        .user_agent(BROWSER_UA)
}

pub fn client() -> Client {
    CLIENT
        .get_or_init(|| client_builder().build().unwrap_or_default())
        .clone()
}

/// [`client`] that hands a redirect back instead of following it: a
/// source that keeps a pace between its requests follows it itself.
pub fn client_without_redirects() -> Client {
    NO_REDIRECT
        .get_or_init(|| {
            client_builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default()
        })
        .clone()
}

/// At most one request per `every` to one site.
pub struct Pace {
    every: Duration,
    next: tokio::sync::Mutex<Instant>,
}

impl Pace {
    pub fn new(every: Duration) -> Self {
        Self {
            every,
            next: tokio::sync::Mutex::new(Instant::now()),
        }
    }

    /// Waits for this request's turn.
    pub async fn wait(&self) {
        let mut next = self.next.lock().await;
        let now = Instant::now();
        if *next > now {
            tokio::time::sleep(*next - now).await;
        }
        *next = Instant::now() + self.every;
    }
}

/// A site that turned us away sits out a while ([`pause_for`]): 30
/// minutes, doubling up to a day while it keeps doing so (a bot check from
/// [`BLOCKED_PAUSE`]: a page only a browser with scripts passes does not
/// let us in an hour later either); one answer that works ends it. A bot
/// check or a rate limit starts the pause at once; a 401/403 (an instance
/// whose account the service banned: it finds, it does not give files),
/// no answer at all (an instance whose name is gone), or a 400 right after
/// a pause (a Worker whose day of requests started over and still cannot
/// answer) only once it did so [`STRIKES`] times with no working answer
/// between. A wait the site asked for is waited out whole (up to a day).
pub struct Breaker {
    state: Mutex<BreakerState>,
}

#[derive(Default)]
struct BreakerState {
    until: Option<Instant>,
    /// Pauses in a row.
    pauses: u32,
    /// 401/403 answers (or none) in a row.
    strikes: u32,
    /// What started the pause.
    why: Option<SourceError>,
}

const FIRST_PAUSE: Duration = Duration::from_secs(30 * 60);
/// The first pause after a bot check or a ban.
pub const BLOCKED_PAUSE: Duration = Duration::from_secs(3 * 3600);
pub const LONGEST_PAUSE: Duration = Duration::from_secs(24 * 3600);
/// 401/403 answers (or none) in a row that set an instance aside.
pub const STRIKES: u32 = 2;

/// What a bot check is told as ([`SourceError::Blocked`]).
pub const BOT_CHECK: &str = "a bot check";
/// What a page that wants scripts run first is told as.
pub const SCRIPT_CHECK: &str = "a script check";

/// The site shows a check page only a browser passes (Cloudflare's «Just a
/// moment…»), as opposed to refusing a login or a key.
pub fn is_check(e: &SourceError) -> bool {
    matches!(e, SourceError::Blocked(why) if why == BOT_CHECK || why == SCRIPT_CHECK)
}

/// How long a site that turned us away with `e` sits out, the `n`th pause
/// in a row (from 0): the wait it asked for (a minute to a day), else
/// [`BLOCKED_PAUSE`] for a check or a ban and 30 minutes for the rest,
/// doubling each time up to a day.
pub fn pause_for(e: &SourceError, n: u32) -> Duration {
    let first = match e {
        SourceError::RateLimited { retry_after: Some(d) } => return (*d).clamp(Duration::from_secs(60), LONGEST_PAUSE),
        SourceError::Blocked(_) => BLOCKED_PAUSE,
        _ => FIRST_PAUSE,
    };
    (first * 2u32.pow(n.min(6))).min(LONGEST_PAUSE)
}

impl Default for Breaker {
    fn default() -> Self {
        Self { state: Mutex::new(BreakerState::default()) }
    }
}

impl Breaker {
    /// Err while the site sits out: what set it aside — a bot check stays
    /// a bot check (the site did not ask us to wait), a 403 or no answer
    /// stays what it was; a wait it asked for, with how long is left.
    pub fn check(&self) -> Result<(), SourceError> {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match st.until {
            Some(until) if Instant::now() < until => Err(match &st.why {
                Some(e @ (SourceError::Http { .. } | SourceError::Unreachable(_) | SourceError::Blocked(_))) => e.clone(),
                _ => SourceError::RateLimited { retry_after: Some(until - Instant::now()) },
            }),
            _ => Ok(()),
        }
    }

    /// How long the site still sits out, if it does.
    pub fn left(&self) -> Option<Duration> {
        let st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.until.and_then(|u| u.checked_duration_since(Instant::now())).filter(|d| !d.is_zero())
    }

    /// Notes what a request did: a block or a rate limit starts (or
    /// lengthens) the pause, so do repeated 401/403 answers and repeated
    /// failures to answer; an answer ends it.
    pub fn note<T>(&self, r: &Result<T, SourceError>) {
        let mut st = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pause = match r {
            Ok(_) => {
                *st = BreakerState::default();
                return;
            }
            Err(SourceError::Blocked(_) | SourceError::RateLimited { .. }) => true,
            Err(SourceError::Http { status: 401 | 403 } | SourceError::Unreachable(_)) => {
                st.strikes += 1;
                st.strikes >= STRIKES
            }
            // Back from a pause and still no answer (a Worker's day started
            // over, its way to the service broken): not well yet.
            Err(SourceError::Http { status: 400 }) if st.pauses > 0 => {
                st.strikes += 1;
                st.strikes >= STRIKES
            }
            Err(_) => false,
        };
        if !pause {
            return;
        }
        let Err(e) = r else { return };
        let long = pause_for(e, st.pauses);
        st.until = Some(Instant::now() + long);
        st.pauses += 1;
        st.strikes = 0;
        st.why = r.as_ref().err().cloned();
    }
}

/// A Cloudflare (or alike) check page instead of the answer.
pub fn is_bot_check(status: StatusCode, body: &str) -> bool {
    matches!(status.as_u16(), 403 | 429 | 503)
        && (body.contains("Just a moment") || body.contains("cf-chl") || body.contains("Attention Required") || body.contains("challenge-platform"))
}

/// A Cloudflare Worker past the requests its free plan gives a day
/// (error 1027): nothing until the count starts over at midnight UTC.
pub fn is_daily_limit(status: StatusCode, body: &str) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS && (body.contains("Error 1027") || body.contains("error code: 1027"))
}

/// From `now` (unix seconds) to the next midnight UTC.
pub fn until_utc_midnight(now: u64) -> Duration {
    const DAY: u64 = 86_400;
    Duration::from_secs(DAY - now % DAY)
}

/// A wait of `left` from `now` (unix seconds) ends at a midnight UTC, give
/// or take two minutes: a Worker's day of requests, not a wait it named.
pub fn ends_at_utc_midnight(now: u64, left: Duration) -> bool {
    const DAY: u64 = 86_400;
    const SLACK: u64 = 120;
    let r = (now + left.as_secs()) % DAY;
    left.as_secs() >= SLACK && (r <= SLACK || r >= DAY - SLACK)
}

/// No answer, with why (the name not found, the TLS handshake): reqwest's
/// own line says only that sending failed.
pub(crate) fn unreachable(e: reqwest::Error) -> SourceError {
    if e.is_timeout() {
        return SourceError::Unreachable("timed out".into());
    }
    let e = e.without_url();
    let mut text = e.to_string();
    let mut cause = std::error::Error::source(&e);
    while let Some(c) = cause {
        let line = c.to_string();
        if !text.contains(&line) {
            text.push_str(": ");
            text.push_str(&line);
        }
        cause = c.source();
    }
    SourceError::Unreachable(text)
}

fn retry_after(resp: &Response) -> Option<Duration> {
    resp.headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
}

/// The cookies a site sets, sent back on the next requests as a browser
/// does: a bot guard (Cloudflare's `__cf_bm`) turns away a client that
/// comes back without the cookie it gave.
#[derive(Default)]
pub struct Cookies(Mutex<Vec<(String, String)>>);

impl Cookies {
    fn header(&self) -> Option<String> {
        let jar = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        (!jar.is_empty()).then(|| jar.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("; "))
    }

    fn keep(&self, resp: &Response) {
        let mut jar = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for v in resp.headers().get_all(reqwest::header::SET_COOKIE) {
            let Some((pair, _)) = v.to_str().ok().map(|s| s.split_once(';').unwrap_or((s, ""))) else { continue };
            let Some((k, val)) = pair.split_once('=') else { continue };
            let (k, val) = (k.trim().to_owned(), val.trim().to_owned());
            jar.retain(|(name, _)| *name != k);
            if !val.is_empty() {
                jar.push((k, val));
            }
        }
    }
}

/// Navigation headers a browser sends with a document (khinsider's check
/// stays up without them). `site` is `none` on the first visit and
/// `same-origin` after; `referer` is set for the later pages.
pub struct Nav {
    pub site: &'static str,
    pub referer: Option<String>,
}

/// A response that arrived, including one that is not 2xx. A failure to
/// connect is [`SourceError`], not this.
pub struct Reply {
    pub status: u16,
    pub body: String,
    pub retry_after: Option<Duration>,
}

/// The status and body of `url`, including an error page. Cookies, when
/// given, are sent and kept as [`get_page`] does.
pub async fn read(http: &Client, url: &str) -> Result<Reply, SourceError> {
    exchange(http, url, None, None).await
}

/// The body of a page or an API answer; a bot check is `Blocked`, a 429
/// `RateLimited`, any other failure `Http`.
pub async fn get_text(http: &Client, url: &str) -> Result<String, SourceError> {
    get_page(http, url, None).await
}

/// [`get_text`] with the site's cookies kept and sent back.
pub async fn get_page(http: &Client, url: &str, cookies: Option<&Cookies>) -> Result<String, SourceError> {
    classify_page(exchange(http, url, cookies, None).await?)
}

/// [`get_page`] with [`Nav`] added: khinsider's pages, not the other sources.
pub async fn get_page_nav(http: &Client, url: &str, cookies: Option<&Cookies>, nav: Nav) -> Result<String, SourceError> {
    classify_page(exchange(http, url, cookies, Some(&nav)).await?)
}

async fn exchange(http: &Client, url: &str, cookies: Option<&Cookies>, nav: Option<&Nav>) -> Result<Reply, SourceError> {
    let mut req = http
        .get(url)
        .header(reqwest::header::ACCEPT, "text/html,application/xhtml+xml,application/json;q=0.9,*/*;q=0.8")
        .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
        .timeout(PAGE_TIMEOUT);
    if let Some(nav) = nav {
        req = req
            .header("Sec-Fetch-Dest", "document")
            .header("Sec-Fetch-Mode", "navigate")
            .header("Sec-Fetch-Site", nav.site)
            .header("Sec-Fetch-User", "?1")
            .header("Upgrade-Insecure-Requests", "1");
        if let Some(referer) = &nav.referer {
            req = req.header(reqwest::header::REFERER, referer);
        }
    }
    if let Some(c) = cookies.and_then(Cookies::header) {
        req = req.header(reqwest::header::COOKIE, c);
    }
    let resp = req.send().await.map_err(unreachable)?;
    reply_of(resp, cookies).await
}

/// Reads an HTTP response body into memory with a hard upper bound in bytes.
pub(crate) async fn read_bytes_capped(mut resp: Response, limit: u64) -> Result<Vec<u8>, SourceError> {
    if resp.content_length().is_some_and(|n| n > limit) {
        return Err(SourceError::Parse("response body is too large".into()));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(unreachable)? {
        if (out.len() as u64).saturating_add(chunk.len() as u64) > limit {
            return Err(SourceError::Parse("response body is too large".into()));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Reads an HTTP response body as UTF-8 text (lossy) with a hard upper bound.
pub(crate) async fn read_text_capped(resp: Response, limit: u64) -> Result<String, SourceError> {
    let bytes = read_bytes_capped(resp, limit).await?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

async fn reply_of(resp: Response, cookies: Option<&Cookies>) -> Result<Reply, SourceError> {
    if let Some(c) = cookies {
        c.keep(&resp);
    }
    let status = resp.status().as_u16();
    let retry_after = retry_after(&resp);
    let body = read_text_capped(resp, MAX_TEXT_BYTES).await?;
    Ok(Reply { status, body, retry_after })
}

/// The body of a page that came (a request a source sent itself), told as
/// [`get_page`] tells it; its cookies kept.
pub async fn page_of(resp: Response, cookies: Option<&Cookies>) -> Result<String, SourceError> {
    classify_page(reply_of(resp, cookies).await?)
}

/// The `Cookie` header of what a site set, for a request a source builds
/// itself.
pub fn cookie_header(cookies: &Cookies) -> Option<String> {
    cookies.header()
}

fn classify_page(reply: Reply) -> Result<String, SourceError> {
    let status = StatusCode::from_u16(reply.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    if status.is_success() {
        return Ok(reply.body);
    }
    if is_bot_check(status, &reply.body) {
        return Err(SourceError::Blocked(BOT_CHECK.into()));
    }
    if is_daily_limit(status, &reply.body) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        return Err(SourceError::RateLimited { retry_after: Some(until_utc_midnight(now)) });
    }
    Err(match status {
        StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited { retry_after: reply.retry_after },
        s => SourceError::Http { status: s.as_u16() },
    })
}

/// A JSON answer.
pub async fn get_json<T: serde::de::DeserializeOwned>(http: &Client, url: &str) -> Result<T, SourceError> {
    let text = get_text(http, url).await?;
    serde_json::from_str(&text).map_err(|e| SourceError::Parse(e.to_string()))
}

/// Sends a JSON `POST` request with `timeout` and parses the JSON response.
pub async fn post_json<B: serde::Serialize, T: serde::de::DeserializeOwned>(
    http: &Client,
    url: &str,
    body: &B,
    timeout: Duration,
) -> Result<T, SourceError> {
    let resp = http
        .post(url)
        .timeout(timeout)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(body)
        .send()
        .await
        .map_err(unreachable)?;
    let status = resp.status();
    if !status.is_success() {
        return Err(match status {
            StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited { retry_after: retry_after(&resp) },
            s => SourceError::Http { status: s.as_u16() },
        });
    }
    let text = read_text_capped(resp, MAX_TEXT_BYTES).await?;
    serde_json::from_str(&text).map_err(|e| SourceError::Parse(e.to_string()))
}

/// Downloads `url` into `dest` (through `dest.part`), saying how far it got.
/// A page instead of audio (an HTML error) is refused.
pub async fn download(http: &Client, url: &str, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
    let resp = http.get(url).send().await.map_err(unreachable)?;
    save(resp, dest, progress).await
}

/// A download that came (a request a source sent itself) into `dest`, as
/// [`download`] writes it.
pub async fn save(mut resp: Response, dest: &Path, progress: &Progress) -> Result<PathBuf, SourceError> {
    let io = |e: std::io::Error| SourceError::Io(e.to_string());
    let status = resp.status();
    if !status.is_success() {
        return Err(match status {
            StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited { retry_after: retry_after(&resp) },
            s => SourceError::Http { status: s.as_u16() },
        });
    }
    let html = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.starts_with("text/html"));
    if html {
        return Err(SourceError::Parse("a page instead of audio".into()));
    }
    let total = resp.content_length();
    if total.is_some_and(|t| t > MAX_FILE) {
        return Err(SourceError::Parse("the file is too large".into()));
    }
    if let Some(dir) = dest.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(io)?;
    }
    let part = dest.with_extension(format!(
        "{}.part",
        dest.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default()
    ));
    let file = tokio::fs::File::create(&part).await.map_err(io)?;
    let mut file = tokio::io::BufWriter::with_capacity(256 * 1024, file);
    let mut done = 0u64;
    let result: Result<(), SourceError> = async {
        while let Some(chunk) = resp.chunk().await.map_err(unreachable)? {
            done += chunk.len() as u64;
            if done > MAX_FILE {
                return Err(SourceError::Parse("the file is too large".into()));
            }
            file.write_all(&chunk).await.map_err(io)?;
            progress(done, total);
        }
        if total.is_some_and(|t| done < t) {
            return Err(SourceError::Unreachable("the download broke off".into()));
        }
        if done == 0 {
            return Err(SourceError::Parse("an empty file".into()));
        }
        file.flush().await.map_err(io)?;
        Ok(())
    }
    .await;
    drop(file);
    if let Err(e) = result {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(e);
    }
    tokio::fs::rename(&part, dest).await.map_err(io)?;
    Ok(dest.to_owned())
}

/// The bytes `from..from + len` of `url` (fewer when the file is shorter)
/// and the whole file's size when the answer says it: the head of a file,
/// to tell what it is before it is downloaded. A server that ignores the
/// range gives its first bytes (the rest is not read); asked for bytes
/// past the start, such a server is a [`SourceError::Parse`].
pub async fn get_range(http: &Client, url: &str, from: u64, len: u64) -> Result<(Vec<u8>, Option<u64>), SourceError> {
    let resp = http
        .get(url)
        .header(reqwest::header::RANGE, range_header(from, len))
        .timeout(PAGE_TIMEOUT)
        .send()
        .await
        .map_err(unreachable)?;
    read_range(resp, from, len).await
}

/// The `Range` header's value for `len` bytes from `from`.
pub fn range_header(from: u64, len: u64) -> String {
    format!("bytes={from}-{}", from.saturating_add(len.max(1) - 1))
}

/// The answer to a range request (a request a source sent itself), read
/// as [`get_range`] reads it.
pub async fn read_range(mut resp: Response, from: u64, len: u64) -> Result<(Vec<u8>, Option<u64>), SourceError> {
    let status = resp.status();
    if !status.is_success() {
        return Err(match status {
            StatusCode::TOO_MANY_REQUESTS => SourceError::RateLimited { retry_after: retry_after(&resp) },
            s => SourceError::Http { status: s.as_u16() },
        });
    }
    let partial = status == StatusCode::PARTIAL_CONTENT;
    if !partial && from > 0 {
        return Err(SourceError::Parse("the server gives no part of a file".into()));
    }
    let header = |name: reqwest::header::HeaderName| resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
    if header(reqwest::header::CONTENT_TYPE).is_some_and(|t| t.starts_with("text/html")) {
        return Err(SourceError::Parse("a page instead of audio".into()));
    }
    let whole = if partial {
        header(reqwest::header::CONTENT_RANGE).and_then(|r| r.rsplit('/').next()?.trim().parse::<u64>().ok())
    } else {
        resp.content_length()
    };
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(unreachable)? {
        out.extend_from_slice(&chunk);
        if out.len() as u64 >= len {
            out.truncate(len as usize);
            break;
        }
    }
    Ok((out, whole))
}

/// `%XX` escapes decoded (a URL's last part as a file name).
pub fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The name of an album's track file as the library lays it out ("03 -
/// Title", "2-03 - Title" on a later disc), for the import to read.
pub fn track_file_name(disc: u32, no: u32, title: &str) -> String {
    if disc > 1 {
        format!("{disc}-{no:02} - {}", safe_name(title))
    } else {
        format!("{no:02} - {}", safe_name(title))
    }
}

/// A file name of `s` that Windows takes: no `<>:"/\|?*` or control
/// characters, no dot or space at the end, no Windows reserved device name,
/// not too long.
pub fn safe_name(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') { '_' } else { c })
        .collect();
    if out.chars().count() > 120 {
        out = out.chars().take(120).collect();
    }
    let out = out.trim_end_matches(['.', ' ']).trim().to_owned();
    if out.is_empty() {
        return "track".into();
    }
    let stem = out.split('.').next().unwrap_or(&out);
    if is_windows_reserved(stem) {
        format!("_{out}")
    } else {
        out
    }
}

fn is_windows_reserved(stem: &str) -> bool {
    let u = stem.to_ascii_uppercase();
    matches!(
        u.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Sanitizes an untrusted audio file extension to 1..=5 ASCII alphanumeric chars.
pub(crate) fn safe_ext(raw: &str, fallback: &str) -> String {
    let clean: String = raw
        .trim()
        .trim_start_matches('.')
        .chars()
        .take_while(char::is_ascii_alphanumeric)
        .take(5)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() { fallback.to_owned() } else { clean }
}

/// Sanitizes a full filename (`stem.ext` or `stem`) from a deserialized handle
/// so it is guaranteed to be a single safe child filename inside `dest`.
pub(crate) fn safe_handle_file(raw: &str, default_ext: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or(raw);
    match base.rsplit_once('.') {
        Some((stem, ext)) if !ext.is_empty() && ext.len() <= 5 && ext.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            format!("{}.{}", safe_name(stem), safe_ext(ext, default_ext))
        }
        _ => format!("{}.{}", safe_name(base), safe_ext(default_ext, "flac")),
    }
}

/// Joins a single sanitized filename onto `dest`, asserting no traversal.
pub(crate) fn safe_child_path(dest: &Path, filename: &str) -> Result<PathBuf, SourceError> {
    let mut comps = Path::new(filename).components();
    match (comps.next(), comps.next()) {
        (Some(std::path::Component::Normal(_)), None) => Ok(dest.join(filename)),
        _ => Err(SourceError::Parse("unsafe destination filename".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use wiremock::matchers::path;
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn bot_checks_and_limits_are_told_apart() {
        let server = MockServer::start().await;
        Mock::given(path("/cf"))
            .respond_with(ResponseTemplate::new(403).set_body_string("<title>Just a moment...</title>"))
            .mount(&server)
            .await;
        Mock::given(path("/limit"))
            .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "120"))
            .mount(&server)
            .await;
        Mock::given(path("/gone")).respond_with(ResponseTemplate::new(404)).mount(&server).await;
        let http = client();
        let at = |p: &str| format!("{}{p}", server.uri());
        assert!(matches!(get_text(&http, &at("/cf")).await, Err(SourceError::Blocked(_))));
        assert_eq!(
            get_text(&http, &at("/limit")).await.unwrap_err(),
            SourceError::RateLimited { retry_after: Some(Duration::from_secs(120)) }
        );
        assert_eq!(get_text(&http, &at("/gone")).await.unwrap_err(), SourceError::Http { status: 404 });
    }

    /// khinsider's check stays up unless the request looks like a document
    /// navigation. The headers go on those pages only.
    #[tokio::test]
    async fn a_navigated_page_sends_the_browser_headers() {
        use wiremock::matchers::header;
        let server = MockServer::start().await;
        Mock::given(path("/search"))
            .and(header("sec-fetch-dest", "document"))
            .and(header("sec-fetch-mode", "navigate"))
            .and(header("sec-fetch-site", "none"))
            .and(header("sec-fetch-user", "?1"))
            .and(header("upgrade-insecure-requests", "1"))
            .respond_with(ResponseTemplate::new(200).set_body_string("ok"))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(path("/album"))
            .and(header("sec-fetch-site", "same-origin"))
            .and(header("referer", "https://downloads.khinsider.com/"))
            .respond_with(ResponseTemplate::new(200).set_body_string("album"))
            .expect(1)
            .mount(&server)
            .await;
        let http = client();
        let search = get_page_nav(
            &http,
            &format!("{}/search", server.uri()),
            None,
            Nav { site: "none", referer: None },
        )
        .await
        .unwrap();
        assert_eq!(search, "ok");
        let album = get_page_nav(
            &http,
            &format!("{}/album", server.uri()),
            None,
            Nav { site: "same-origin", referer: Some("https://downloads.khinsider.com/".into()) },
        )
        .await
        .unwrap();
        assert_eq!(album, "album");
    }

    #[tokio::test]
    async fn downloads_land_whole_or_not_at_all() {
        let server = MockServer::start().await;
        Mock::given(path("/a.flac"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(b"fLaC\0\0\0\x22rest".to_vec()))
            .mount(&server)
            .await;
        Mock::given(path("/err.flac"))
            .respond_with(ResponseTemplate::new(200).set_body_raw("<html>", "text/html"))
            .mount(&server)
            .await;
        let dir = tempfile::tempdir().unwrap();
        let seen = Arc::new(Mutex::new(0u64));
        let s = seen.clone();
        let progress: Progress = Arc::new(move |done, _| *s.lock().unwrap() = done);
        let http = client();
        let got = download(&http, &format!("{}/a.flac", server.uri()), &dir.path().join("01 - A.flac"), &progress)
            .await
            .unwrap();
        assert_eq!(std::fs::read(&got).unwrap(), b"fLaC\0\0\0\x22rest");
        assert_eq!(*seen.lock().unwrap(), 12);
        let err = download(&http, &format!("{}/err.flac", server.uri()), &dir.path().join("x.flac"), &progress).await;
        assert!(matches!(err, Err(SourceError::Parse(_))));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1, "nothing left of the failed one");
    }

    #[tokio::test]
    async fn cookies_a_site_sets_go_back_to_it() {
        use wiremock::matchers::header;
        let server = MockServer::start().await;
        Mock::given(path("/a"))
            .respond_with(ResponseTemplate::new(200).insert_header("set-cookie", "__cf_bm=abc; path=/; HttpOnly").set_body_string("a"))
            .mount(&server)
            .await;
        Mock::given(path("/b"))
            .and(header("cookie", "__cf_bm=abc"))
            .respond_with(ResponseTemplate::new(200).set_body_string("b"))
            .expect(1)
            .mount(&server)
            .await;
        let (http, jar) = (client(), Cookies::default());
        assert_eq!(get_page(&http, &format!("{}/a", server.uri()), Some(&jar)).await.unwrap(), "a");
        assert_eq!(get_page(&http, &format!("{}/b", server.uri()), Some(&jar)).await.unwrap(), "b");
    }

    #[test]
    fn the_breaker_pauses_after_a_block_and_an_answer_ends_it() {
        let b = Breaker::default();
        assert!(b.check().is_ok());
        b.note::<()>(&Err(SourceError::Blocked("cf".into())));
        assert!(b.check().is_err());
        b.note(&Ok(()));
        assert!(b.check().is_ok());
    }

    /// A bot check is told as a bot check while the site sits out, not as
    /// the site asking to wait (khinsider's «Just a moment…», 2026-11).
    #[test]
    fn a_bot_check_stays_a_bot_check_while_it_sits_out() {
        let b = Breaker::default();
        b.note::<()>(&Err(SourceError::Blocked(BOT_CHECK.into())));
        let got = b.check().unwrap_err();
        assert!(is_check(&got), "{got:?}");
        assert!(b.left().is_some_and(|d| d > Duration::from_secs(2 * 3600)), "a long pause: {:?}", b.left());
        assert!(!is_check(&SourceError::Blocked("the indexer rejected the API key".into())));
    }

    #[test]
    fn pauses_grow_and_a_wait_asked_for_is_kept() {
        let cf = SourceError::Blocked(BOT_CHECK.into());
        assert_eq!(pause_for(&cf, 0), BLOCKED_PAUSE);
        assert_eq!(pause_for(&cf, 1), BLOCKED_PAUSE * 2);
        assert_eq!(pause_for(&cf, 9), LONGEST_PAUSE);
        assert_eq!(pause_for(&SourceError::Http { status: 403 }, 0), Duration::from_secs(30 * 60));
        let wait = SourceError::RateLimited { retry_after: Some(Duration::from_secs(5 * 3600)) };
        assert_eq!(pause_for(&wait, 3), Duration::from_secs(5 * 3600));
    }

    /// The Qobuz Worker on 2026-11-09: past midnight UTC its day started
    /// over and it answered 400 — not a working answer, and twice in a row
    /// it sits out, told as the 400.
    #[test]
    fn a_400_after_a_pause_is_not_an_answer() {
        let b = Breaker::default();
        b.note::<()>(&Err(SourceError::Http { status: 400 }));
        b.note::<()>(&Err(SourceError::Http { status: 400 }));
        assert!(b.check().is_ok(), "a 400 out of the blue is a bad request, not a pause");
        b.note::<()>(&Err(SourceError::RateLimited { retry_after: Some(Duration::from_secs(60)) }));
        // The day started over.
        b.state.lock().unwrap().until = Some(Instant::now());
        assert!(b.check().is_ok());
        b.note::<()>(&Err(SourceError::Http { status: 400 }));
        assert!(b.check().is_ok(), "once is not yet");
        b.note::<()>(&Err(SourceError::Http { status: 400 }));
        assert_eq!(b.check(), Err(SourceError::Http { status: 400 }));
    }

    #[test]
    fn a_wait_until_midnight_utc_is_known() {
        let day = 86_400 * 20_000;
        assert!(ends_at_utc_midnight(day + 3_600, Duration::from_secs(23 * 3_600)));
        assert!(ends_at_utc_midnight(day + 3_600, Duration::from_secs(23 * 3_600 + 60)));
        assert!(!ends_at_utc_midnight(day + 3_600, Duration::from_secs(2 * 3_600)));
        assert!(!ends_at_utc_midnight(day - 30, Duration::from_secs(30)), "too short to tell");
    }

    /// One 403 may be one track the account cannot play; twice in a row,
    /// the instance only finds.
    #[test]
    fn repeated_403s_set_an_instance_aside() {
        let b = Breaker::default();
        b.note::<()>(&Err(SourceError::Http { status: 403 }));
        assert!(b.check().is_ok(), "once is not yet");
        b.note::<()>(&Err(SourceError::Http { status: 404 }));
        b.note::<()>(&Err(SourceError::Http { status: 403 }));
        assert_eq!(b.check(), Err(SourceError::Http { status: 403 }), "told as what it answered, not as a wait");
        b.note(&Ok(()));
        b.note::<()>(&Err(SourceError::Http { status: 403 }));
        assert!(b.check().is_ok(), "an answer between starts the count over");
    }

    /// An instance whose name is gone is asked twice, then sits out; it is
    /// told as gone, not as asking to wait.
    #[test]
    fn an_instance_with_no_answer_sits_out_as_gone() {
        let b = Breaker::default();
        b.note::<()>(&Err(SourceError::Unreachable("dns error".into())));
        assert!(b.check().is_ok());
        b.note::<()>(&Err(SourceError::Unreachable("dns error".into())));
        assert_eq!(b.check(), Err(SourceError::Unreachable("dns error".into())));
    }

    /// A wait the site asked for (a Worker's day of requests) is waited out
    /// whole, not cut to the first half hour.
    #[test]
    fn a_long_wait_asked_for_is_waited_out() {
        let b = Breaker::default();
        b.note::<()>(&Err(SourceError::RateLimited { retry_after: Some(Duration::from_secs(5 * 3600)) }));
        assert!(matches!(b.check(), Err(SourceError::RateLimited { retry_after: Some(d) }) if d > Duration::from_secs(4 * 3600)));
    }

    /// A Worker out of its day's requests (what the Qobuz-DL instance
    /// answered on 2026-11-04): a wait until midnight UTC, not a ban.
    #[tokio::test]
    async fn a_worker_past_its_daily_limit_waits_for_midnight_utc() {
        let server = MockServer::start().await;
        Mock::given(path("/api"))
            .respond_with(ResponseTemplate::new(429).set_body_raw(
                "<title>This website has been temporarily rate limited</title><h2 class=\"cf-subheadline\">Error 1027</h2>",
                "text/html",
            ))
            .mount(&server)
            .await;
        let got = get_text(&client(), &format!("{}/api", server.uri())).await.unwrap_err();
        let SourceError::RateLimited { retry_after: Some(wait) } = got else { panic!("{got:?}") };
        assert!(wait > Duration::ZERO && wait <= Duration::from_secs(86_400), "{wait:?}");
        assert_eq!(until_utc_midnight(86_400 * 20_000 + 3_600), Duration::from_secs(23 * 3_600));
        assert_eq!(until_utc_midnight(86_400 * 20_000), Duration::from_secs(86_400));
    }

    #[test]
    fn names_are_safe_for_windows() {
        assert_eq!(safe_name("AC/DC: Back?"), "AC_DC_ Back_");
        assert_eq!(safe_name("Title. "), "Title");
        assert_eq!(safe_name("NUL"), "_NUL");
        assert_eq!(safe_name("con.txt"), "_con.txt");
        assert_eq!(safe_name("COM1"), "_COM1");
        assert_eq!(safe_name("lpt9.flac"), "_lpt9.flac");
    }

    #[test]
    fn handle_paths_and_remote_urls_block_traversal_and_ssrf() {
        assert_eq!(safe_ext("/../../evil.mp3", "mp3"), "mp3");
        assert_eq!(safe_ext(".FLAC", "mp3"), "flac");
        assert_eq!(safe_handle_file("../../evil.flac", "flac"), "evil.flac");
        assert_eq!(safe_handle_file("C:\\Windows\\system32\\cmd.exe", "flac"), "cmd.exe");
        let dir = Path::new("/tmp/dest");
        assert!(safe_child_path(dir, "01 - song.flac").is_ok());
        assert!(safe_child_path(dir, "../escape.flac").is_err());
        assert!(safe_child_path(dir, "/abs/path.flac").is_err());

        assert!(check_remote_url("https://cdn.example.com/a.flac", &[]).is_ok());
        assert!(check_remote_url("http://127.0.0.1:47210/v1/state", &[]).is_err());
        assert!(check_remote_url("https://169.254.169.254/latest", &[]).is_err());
        assert!(check_remote_url("https://localhost/a.flac", &[]).is_err());
        assert!(check_remote_url("file:///etc/passwd", &[]).is_err());
        assert!(check_remote_url("http://127.0.0.1:8080/f.flac", &["http://127.0.0.1:8080"]).is_ok());
    }
}
