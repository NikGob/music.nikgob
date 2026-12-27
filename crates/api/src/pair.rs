//! Pairing an AI client on this computer that has no token yet (`nikgob
//! mcp`, another MCP client): `POST /v1/mcp/pair` asks, the player shows
//! «Подключить AI-клиент?», and `GET /v1/mcp/pair/{id}` picks the token up
//! once the user allowed it.
//!
//! Only from this computer: the connection must come over loopback,
//! straight (no proxy headers), to a loopback host name (no DNS
//! rebinding), and from no web page of another origin. Nothing else of the
//! API changes: every other route still wants its `Authorization: Bearer`.
//!
//! The token's secret is made here and kept only here until it is picked
//! up (the runtime keeps its hash, once approved, like any other token's).
//! It is handed out once, to whoever shows the request's pickup secret
//! (compared in constant time), and wiped from memory as it goes; a
//! request nobody answers lapses after [`TTL`].

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{ConnectInfo, Path, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use nikgob_core::api_token::{self, Hashed};
use nikgob_view::{ApiReply, Command, McpPairAsk, McpScope, PendingMcpClient};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::Shared;
use crate::auth::Limiter;
use crate::error::{ApiError, Json};

/// How long a request waits for the user's answer.
pub const TTL: Duration = Duration::from_secs(60);
/// How long an answer (an approved token above all) waits to be picked up
/// after the request lapsed or was answered.
const PICKUP_GRACE: Duration = Duration::from_secs(30);
/// Requests waiting for the user at once at most.
pub const MAX_PENDING: usize = 4;
/// The header that carries the pickup secret.
pub const SECRET_HEADER: &str = "x-pair-secret";
/// Where a client without a token is sent.
pub const PAIR_PATH: &str = "/v1/mcp/pair";
/// A request body larger than this is refused.
const BODY_LIMIT: usize = 4 * 1024;
/// New requests a second on average, and at once.
const ASKS_PER_S: f64 = 1.0 / 3.0;
const ASK_BURST: f64 = 4.0;
/// Polls a second on average, and at once (all clients together).
const POLLS_PER_S: f64 = 10.0;
const POLL_BURST: f64 = 20.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Pending,
    Approved(McpScope),
    Denied,
    Expired,
}

struct Entry {
    /// The hash of the pickup secret, for a constant-time comparison.
    pickup: Hashed,
    /// The token's secret: handed out on an approved pickup, wiped on drop.
    token: String,
    phase: Phase,
    /// The request lapses then.
    until: Instant,
    /// The entry goes then, whatever it holds.
    keep_until: Instant,
}

impl Drop for Entry {
    fn drop(&mut self) {
        wipe(&mut self.token);
    }
}

/// Overwrites the bytes of `s` before they are freed (best effort: copies
/// made before are not reached).
fn wipe(s: &mut String) {
    let mut bytes = std::mem::take(s).into_bytes();
    bytes.fill(0);
    std::hint::black_box(&bytes);
}

/// Why a request was not opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// [`MAX_PENDING`] requests wait already.
    Busy,
    /// The system gave no randomness.
    NoRandom,
}

impl From<Refusal> for ApiError {
    fn from(r: Refusal) -> Self {
        match r {
            Refusal::Busy => ApiError::of(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_pending",
                "Too many pairing requests are waiting: answer them in the player first",
            ),
            Refusal::NoRandom => ApiError::internal("No random numbers"),
        }
    }
}

/// A request just opened: what the client gets, and what the runtime gets.
pub struct Opened {
    pub request_id: String,
    pub pickup_secret: String,
    pub token_id: String,
    pub token_hash: String,
}

/// What a poll finds.
#[derive(Debug, PartialEq, Eq)]
pub enum Polled {
    /// No such request, or not its pickup secret.
    Unknown,
    Pending { left_s: u64 },
    Denied,
    Expired,
    Approved { token: String, scope: McpScope },
}

/// The requests and their answers, cleared on listener stop/restart and shutdown.
pub struct Store {
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    notify: Arc<Notify>,
    reaper: Arc<AtomicBool>,
    pub(crate) asks: Limiter,
    pub(crate) polls: Limiter,
}

impl Default for Store {
    fn default() -> Self {
        Self {
            entries: Arc::default(),
            notify: Arc::new(Notify::new()),
            reaper: Arc::new(AtomicBool::new(false)),
            asks: Limiter::new(ASKS_PER_S, ASK_BURST),
            polls: Limiter::new(POLLS_PER_S, POLL_BURST),
        }
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        self.clear();
    }
}

/// 64 hex characters of the system's randomness (two tokens' worth,
/// hashed down to 32 bytes).
fn random_hex() -> Option<String> {
    let (a, b) = (api_token::generate()?, api_token::generate()?);
    let mut h = blake3::Hasher::new();
    h.update(a.as_bytes());
    h.update(b.as_bytes());
    Some(h.finalize().to_hex().to_string())
}

fn prune(m: &mut HashMap<String, Entry>, now: Instant) {
    m.retain(|_, e| now < e.keep_until);
    for e in m.values_mut() {
        if e.phase == Phase::Pending && now >= e.until {
            e.phase = Phase::Expired;
            wipe(&mut e.token);
        }
    }
}

fn next_deadline_in(m: &HashMap<String, Entry>) -> Option<Instant> {
    m.values()
        .map(|e| if e.phase == Phase::Pending { e.until.min(e.keep_until) } else { e.keep_until })
        .min()
}

/// The runtime's answer to request `id`, into its entry: `Ok({"scope"})`
/// approved, `Err("expired")` lapsed, any other `Err` denied. An entry
/// already answered, or gone, stays as it is.
fn settle_in(
    entries: &Mutex<HashMap<String, Entry>>,
    notify: &Notify,
    id: &str,
    answer: Result<serde_json::Value, String>,
    now: Instant,
) {
    let mut m = entries.lock();
    let Some(e) = m.get_mut(id) else { return };
    if e.phase != Phase::Pending {
        return;
    }
    e.phase = match answer {
        Ok(v) => match v.get("scope").and_then(serde_json::Value::as_str).and_then(McpScope::parse) {
            Some(scope) => Phase::Approved(scope),
            None => Phase::Denied,
        },
        Err(why) if why == "expired" => Phase::Expired,
        Err(_) => Phase::Denied,
    };
    if matches!(e.phase, Phase::Denied | Phase::Expired) {
        wipe(&mut e.token);
    }
    e.keep_until = e.keep_until.max(now + PICKUP_GRACE);
    drop(m);
    notify.notify_one();
}

impl Store {
    fn ensure_reaper(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self
            .reaper
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let entries = Arc::clone(&self.entries);
        let notify = Arc::clone(&self.notify);
        let reaper = Arc::clone(&self.reaper);
        handle.spawn(async move {
            loop {
                let next = {
                    let mut m = entries.lock();
                    prune(&mut m, Instant::now());
                    next_deadline_in(&m)
                };
                let Some(deadline) = next else {
                    reaper.store(false, Ordering::Release);
                    if entries.lock().is_empty() {
                        break;
                    }
                    if reaper.swap(true, Ordering::AcqRel) {
                        break;
                    }
                    continue;
                };
                let notified = notify.notified();
                tokio::select! {
                    () = notified => {}
                    () = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {}
                }
            }
        });
    }

    /// A new request at `now`, or why not.
    pub fn open(&self, now: Instant) -> Result<Opened, Refusal> {
        let mut m = self.entries.lock();
        prune(&mut m, now);
        let waiting = m.values().filter(|e| e.phase == Phase::Pending && now < e.until).count();
        if waiting >= MAX_PENDING {
            return Err(Refusal::Busy);
        }
        let request_id = format!("{}{}", api_token::new_id().ok_or(Refusal::NoRandom)?, api_token::new_id().ok_or(Refusal::NoRandom)?);
        let pickup_secret = random_hex().ok_or(Refusal::NoRandom)?;
        let token = api_token::generate().ok_or(Refusal::NoRandom)?;
        let token_id = api_token::new_id().ok_or(Refusal::NoRandom)?;
        let token_hash = api_token::hash(&token);
        m.insert(
            request_id.clone(),
            Entry { pickup: Hashed::of(&pickup_secret), token, phase: Phase::Pending, until: now + TTL, keep_until: now + TTL + PICKUP_GRACE },
        );
        drop(m);
        self.notify.notify_one();
        self.ensure_reaper();
        Ok(Opened { request_id, pickup_secret, token_id, token_hash })
    }

    /// The runtime's answer to request `id` (see [`settle_in`]).
    #[cfg(test)]
    pub fn settle(&self, id: &str, answer: Result<serde_json::Value, String>, now: Instant) {
        settle_in(&self.entries, &self.notify, id, answer, now);
    }

    /// Where the runtime answers request `id`.
    pub fn reply_for(&self, id: &str) -> ApiReply {
        let entries = Arc::downgrade(&self.entries);
        let notify = Arc::downgrade(&self.notify);
        let id = id.to_owned();
        ApiReply::new(move |answer| {
            if let (Some(entries), Some(notify)) = (entries.upgrade(), notify.upgrade()) {
                settle_in(&entries, &notify, &id, answer, Instant::now());
            }
        })
    }

    /// Request `id` as `secret` finds it at `now`. Every answer but
    /// «pending» is given once: the entry (and the token with it) goes.
    pub fn poll(&self, id: &str, secret: &str, now: Instant) -> Polled {
        let mut m = self.entries.lock();
        prune(&mut m, now);
        let presented = Hashed::of(secret);
        let Some(e) = m.get_mut(id) else { return Polled::Unknown };
        if !e.pickup.matches(&presented) {
            return Polled::Unknown;
        }
        let polled = match e.phase {
            Phase::Pending if now < e.until => {
                return Polled::Pending { left_s: e.until.saturating_duration_since(now).as_secs() };
            }
            Phase::Pending | Phase::Expired => Polled::Expired,
            Phase::Denied => Polled::Denied,
            Phase::Approved(scope) => Polled::Approved { token: std::mem::take(&mut e.token), scope },
        };
        m.remove(id);
        let empty = m.is_empty();
        drop(m);
        if empty {
            self.notify.notify_one();
        }
        polled
    }

    /// Wipes and removes every pairing entry (used on API listener stop/restart
    /// and shutdown).
    pub fn clear(&self) {
        let mut m = self.entries.lock();
        for e in m.values_mut() {
            wipe(&mut e.token);
        }
        m.clear();
        drop(m);
        self.notify.notify_one();
    }

    #[cfg(test)]
    fn prune_now(&self, now: Instant) {
        let mut m = self.entries.lock();
        prune(&mut m, now);
    }

    #[cfg(test)]
    fn has_plaintext_token(&self, id: &str) -> bool {
        self.entries.lock().get(id).is_some_and(|e| !e.token.is_empty())
    }

    #[cfg(test)]
    fn set_keep_until(&self, id: &str, keep_until: Instant) {
        if let Some(e) = self.entries.lock().get_mut(id) {
            e.keep_until = keep_until;
        }
        self.notify.notify_one();
        self.ensure_reaper();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.lock().len()
    }
}

fn valid_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// Parses an HTTP `Host` authority (`host[:port]`) strictly and returns
/// `true` only when it is syntactically valid (no userinfo, no path/query,
/// valid IPv6 brackets, valid optional port `1..=65535`) and names a
/// loopback host (`localhost`, `127.0.0.0/8`, or `[::1]` / loopback IPv6).
pub(crate) fn loopback_host(host_port: &str) -> bool {
    let h = host_port.trim();
    if h.is_empty()
        || h.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'@' | b'/' | b'?' | b'#' | b'\\')
        })
    {
        return false;
    }
    if let Some(rest) = h.strip_prefix('[') {
        let Some((inside, after)) = rest.split_once(']') else {
            return false;
        };
        if inside.is_empty() || inside.contains('[') || inside.contains(']') {
            return false;
        }
        if !after.is_empty() {
            let Some(port) = after.strip_prefix(':') else {
                return false;
            };
            if !valid_port(port) {
                return false;
            }
        }
        return inside
            .parse::<Ipv6Addr>()
            .is_ok_and(|ip| IpAddr::V6(ip).to_canonical().is_loopback());
    }
    if h.contains('[') || h.contains(']') {
        return false;
    }
    let host = match h.split_once(':') {
        Some((host, port)) => {
            if !valid_port(port) {
                return false;
            }
            host
        }
        None => h,
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<Ipv4Addr>().is_ok_and(|ip| ip.is_loopback())
}

/// Whether a browser's `Origin` is a page of this computer (`http(s)://<loopback_host>`).
pub(crate) fn loopback_origin(origin: &str) -> bool {
    let origin = origin.trim();
    let Some(rest) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) else {
        return false;
    };
    loopback_host(rest)
}

fn local_only_error() -> ApiError {
    ApiError::of(
        StatusCode::FORBIDDEN,
        "pair_local_only",
        "Pairing works only from this computer: create a token in Settings → System → Detailed → API & MCP instead",
    )
}

fn headless_pairing_error() -> ApiError {
    ApiError::of(
        StatusCode::NOT_IMPLEMENTED,
        "headless_no_interactive_pairing",
        "Interactive MCP pairing is unavailable on headless nikgobd: create a token with `nikgobd token <name> [control|full|read] [owner|assistant|agent|guest]` and pass it via NIKGOB_TOKEN",
    )
}

/// The address of a request that comes from this computer, straight to
/// it; `403 pair_local_only` for anything else (no connection address, as
/// for the mesh's in-process callers, counts as not local; a single valid
/// loopback `Host` header is required).
pub(crate) fn local_only(peer: Option<SocketAddr>, headers: &HeaderMap) -> Result<IpAddr, ApiError> {
    let ip = peer.map(|p| p.ip().to_canonical()).filter(IpAddr::is_loopback).ok_or_else(local_only_error)?;
    // A proxy on this computer would make every request look local.
    if ["forwarded", "x-forwarded-for", "x-forwarded-host", "x-real-ip"].iter().any(|h| headers.contains_key(*h)) {
        return Err(local_only_error());
    }
    let mut hosts = headers.get_all(header::HOST).iter();
    let Some(host_val) = hosts.next() else {
        return Err(local_only_error());
    };
    if hosts.next().is_some() {
        return Err(local_only_error());
    }
    let Ok(host_str) = host_val.to_str() else {
        return Err(local_only_error());
    };
    if !loopback_host(host_str) {
        return Err(local_only_error());
    }
    for origin_val in headers.get_all(header::ORIGIN) {
        let Ok(origin_str) = origin_val.to_str() else {
            return Err(local_only_error());
        };
        if !loopback_origin(origin_str) {
            return Err(local_only_error());
        }
    }
    Ok(ip)
}

/// The `401` of `/mcp` without a live token: where to get one.
pub(crate) fn mcp_unauthorized() -> Response {
    mcp_unauthorized_for(true)
}

/// The `401` of `/mcp` without a live token, advertising `POST /v1/mcp/pair`
/// only when the host supports interactive approval dialogs.
pub(crate) fn mcp_unauthorized_for(interactive_pairing: bool) -> Response {
    if interactive_pairing {
        let mut r = ApiError::of(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "A live token is required: create one in Settings → System → Detailed → API & MCP, or pair a client on this computer with POST /v1/mcp/pair",
        )
        .into_response();
        r.headers_mut().insert(header::LINK, HeaderValue::from_static("</v1/mcp/pair>; rel=\"pair\""));
        r
    } else {
        ApiError::of(
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            "A live token is required: on headless nikgobd, create one with `nikgobd token <name> [control|full|read] [owner|assistant|agent|guest]` and pass it via NIKGOB_TOKEN",
        )
        .into_response()
    }
}

/// The routes of pairing: no token, this computer only.
pub(crate) fn router(sh: Arc<Shared>) -> Router {
    Router::new().route(PAIR_PATH, post(open)).route("/v1/mcp/pair/{id}", get(poll)).with_state(sh)
}

#[derive(Debug, Default, Deserialize)]
struct PairBody {
    #[serde(default)]
    client_name: String,
    #[serde(default)]
    requested_scope: Option<String>,
}

/// `POST /v1/mcp/pair`.
#[derive(Debug, Serialize)]
struct PairOpened {
    request_id: String,
    pickup_secret: String,
    expires_in_s: u64,
}

/// `GET /v1/mcp/pair/{id}`.
#[derive(Debug, Serialize)]
struct PairStatus {
    status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_in_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope: Option<&'static str>,
}

impl PairStatus {
    fn of(status: &'static str) -> Self {
        Self { status, expires_in_s: None, token: None, scope: None }
    }
}

impl Drop for PairStatus {
    fn drop(&mut self) {
        if let Some(t) = self.token.as_mut() {
            wipe(t);
        }
    }
}

fn peer_of(req: &Request) -> Option<SocketAddr> {
    req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0)
}

/// `POST /v1/mcp/pair`: `{"client_name", "requested_scope"}` in, the
/// request's id and pickup secret out; the player shows the dialog.
pub async fn open(State(sh): State<Arc<Shared>>, req: Request) -> Response {
    match open_request(&sh, req).await {
        Ok(r) => r,
        Err(e) => e.into_response(),
    }
}

async fn open_request(sh: &Shared, req: Request) -> Result<Response, ApiError> {
    let source = local_only(peer_of(&req), req.headers())?;
    if !sh.interactive_pairing {
        return Err(headless_pairing_error());
    }
    let guest = sh.rt.state().mesh.is_guest();
    if guest {
        return Err(ApiError::of(StatusCode::FORBIDDEN, "forbidden", "Not available in guest mode"));
    }
    if !sh.pairs.asks.allow("pair", Instant::now()) {
        return Err(ApiError::rate_limited());
    }
    let bytes = axum::body::to_bytes(req.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| ApiError::bad_request("The request body is too large"))?;
    let body: PairBody = crate::error::body(&bytes)?;
    let client_name =
        nikgob_view::sanitize_mcp_client_name(&body.client_name).ok_or_else(|| ApiError::bad_request("client_name is required"))?;
    // Unsaid: the narrower one; the user may widen it in the dialog.
    let requested = match body.requested_scope.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        None => McpScope::Guest,
        Some(s) => McpScope::parse(s)
            .ok_or_else(|| ApiError::bad_request("requested_scope is owner, control or guest"))?,
    };
    let opened = sh.pairs.open(Instant::now())?;
    let ttl_ms = i64::try_from(TTL.as_millis()).unwrap_or(i64::MAX);
    let ask = McpPairAsk {
        client: PendingMcpClient {
            id: opened.request_id.clone(),
            client_name,
            requested,
            source: source.to_string(),
            expires_unix_ms: nikgob_library::now_ms().saturating_add(ttl_ms),
        },
        token_id: opened.token_id,
        token_hash: opened.token_hash,
        reply: sh.pairs.reply_for(&opened.request_id),
    };
    sh.rt.send(Command::McpPairRequest(ask));
    let mut r = Json(PairOpened { request_id: opened.request_id, pickup_secret: opened.pickup_secret, expires_in_s: TTL.as_secs() }).into_response();
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(r)
}

/// `GET /v1/mcp/pair/{id}` with `X-Pair-Secret`: `pending`, `denied`,
/// `expired`, or `approved` with the token (once).
pub async fn poll(State(sh): State<Arc<Shared>>, Path(id): Path<String>, req: Request) -> Response {
    if let Err(e) = local_only(peer_of(&req), req.headers()) {
        return e.into_response();
    }
    if !sh.interactive_pairing {
        return headless_pairing_error().into_response();
    }
    if !sh.pairs.polls.allow("poll", Instant::now()) {
        return ApiError::rate_limited().into_response();
    }
    let secret = req.headers().get(SECRET_HEADER).and_then(|v| v.to_str().ok()).map(str::trim).unwrap_or_default();
    if secret.is_empty() {
        return ApiError::bad_request("The X-Pair-Secret header is required").into_response();
    }
    let status = match sh.pairs.poll(id.trim(), secret, Instant::now()) {
        Polled::Unknown => return ApiError::not_found("No such pairing request").into_response(),
        Polled::Pending { left_s } => {
            let mut s = PairStatus::of("pending");
            s.expires_in_s = Some(left_s);
            s
        }
        Polled::Denied => PairStatus::of("denied"),
        Polled::Expired => PairStatus::of("expired"),
        Polled::Approved { token, scope } => {
            let mut s = PairStatus::of("approved");
            s.token = Some(token);
            s.scope = Some(scope.key());
            s
        }
    };
    let mut r = Json(&status).into_response();
    drop(status);
    r.headers_mut().insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(t0: Instant, s: u64) -> Instant {
        t0 + Duration::from_secs(s)
    }

    #[test]
    fn an_approved_token_is_picked_up_once_with_its_secret_only() {
        let s = Store::default();
        let t0 = Instant::now();
        let o = s.open(t0).unwrap();
        assert_eq!(o.pickup_secret.len(), 64);
        assert!(o.pickup_secret.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(s.poll(&o.request_id, "0".repeat(64).as_str(), t0), Polled::Unknown, "another secret finds nothing");
        assert_eq!(s.poll(&o.request_id, "", t0), Polled::Unknown);
        assert_eq!(s.poll("nope", &o.pickup_secret, t0), Polled::Unknown);
        assert_eq!(s.poll(&o.request_id, &o.pickup_secret, at(t0, 15)), Polled::Pending { left_s: 45 });
        s.settle(&o.request_id, Ok(serde_json::json!({"scope": "owner"})), at(t0, 20));
        let Polled::Approved { token, scope } = s.poll(&o.request_id, &o.pickup_secret, at(t0, 21)) else { panic!("approved") };
        assert_eq!(scope, McpScope::Owner);
        assert!(api_token::well_formed(&token));
        assert_eq!(api_token::hash(&token), o.token_hash, "the runtime kept the hash of exactly this token");
        assert_eq!(s.poll(&o.request_id, &o.pickup_secret, at(t0, 22)), Polled::Unknown, "single use");
        assert_eq!(s.len(), 0, "nothing of it is kept");
    }

    #[test]
    fn denied_and_expired_answers_are_given_once() {
        let s = Store::default();
        let t0 = Instant::now();
        let d = s.open(t0).unwrap();
        s.settle(&d.request_id, Err("denied".into()), t0);
        // A late approval does not overturn the denial.
        s.settle(&d.request_id, Ok(serde_json::json!({"scope": "owner"})), t0);
        assert_eq!(s.poll(&d.request_id, &d.pickup_secret, t0), Polled::Denied);
        assert_eq!(s.poll(&d.request_id, &d.pickup_secret, t0), Polled::Unknown);
        let e = s.open(t0).unwrap();
        s.settle(&e.request_id, Err("expired".into()), t0);
        assert_eq!(s.poll(&e.request_id, &e.pickup_secret, t0), Polled::Expired);
        let bad = s.open(t0).unwrap();
        s.settle(&bad.request_id, Ok(serde_json::json!({"scope": "root"})), t0);
        assert_eq!(s.poll(&bad.request_id, &bad.pickup_secret, t0), Polled::Denied, "an unknown scope is no approval");
    }

    #[test]
    fn an_unanswered_request_lapses_and_goes() {
        let s = Store::default();
        let t0 = Instant::now();
        let o = s.open(t0).unwrap();
        assert_eq!(s.poll(&o.request_id, &o.pickup_secret, t0 + TTL), Polled::Expired);
        assert_eq!(s.len(), 0);
        let late = s.open(t0).unwrap();
        // Approved right at the edge: still picked up within the grace.
        s.settle(&late.request_id, Ok(serde_json::json!({"scope": "guest"})), t0 + TTL + Duration::from_secs(1));
        assert!(matches!(s.poll(&late.request_id, &late.pickup_secret, t0 + TTL + Duration::from_secs(5)), Polled::Approved { scope: McpScope::Guest, .. }));
        let gone = s.open(t0).unwrap();
        assert_eq!(s.poll(&gone.request_id, &gone.pickup_secret, t0 + TTL + PICKUP_GRACE), Polled::Unknown, "pruned");
        s.settle(&gone.request_id, Ok(serde_json::json!({"scope": "owner"})), t0 + TTL + PICKUP_GRACE);
        assert_eq!(s.len(), 0, "an answer for a pruned request is dropped");
    }

    #[test]
    fn at_most_four_wait_at_once() {
        let s = Store::default();
        let t0 = Instant::now();
        let opened: Vec<Opened> = (0..MAX_PENDING).map(|_| s.open(t0).unwrap()).collect();
        assert_eq!(s.open(t0).err(), Some(Refusal::Busy));
        s.settle(&opened[0].request_id, Err("denied".into()), t0);
        assert!(s.open(t0).is_ok(), "an answered one leaves room");
        assert_eq!(s.open(t0).err(), Some(Refusal::Busy));
        assert!(s.open(t0 + TTL).is_ok(), "lapsed ones leave room");
        let e: ApiError = Refusal::Busy.into();
        assert_eq!((e.status, e.code), (StatusCode::TOO_MANY_REQUESTS, "too_many_pending"));
    }

    #[test]
    fn the_runtime_answers_through_its_reply() {
        let s = Store::default();
        let t0 = Instant::now();
        let o = s.open(t0).unwrap();
        s.reply_for(&o.request_id).send(Ok(serde_json::json!({"scope": "guest"})));
        assert!(matches!(s.poll(&o.request_id, &o.pickup_secret, t0), Polled::Approved { scope: McpScope::Guest, .. }));
        let reply = s.reply_for("x");
        drop(s);
        reply.send(Err("denied".into()));
    }

    #[test]
    fn wiping_leaves_nothing() {
        let mut t = "nk_secret".to_owned();
        wipe(&mut t);
        assert!(t.is_empty());
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(header::HeaderName::from_static(k), HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn only_straight_loopback_requests_are_local() {
        let v4 = Some(SocketAddr::from(([127, 0, 0, 1], 50_000)));
        let v6 = Some(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 50_000)));
        let mapped = Some(SocketAddr::from((std::net::Ipv4Addr::LOCALHOST.to_ipv6_mapped(), 50_000)));
        let lan = Some(SocketAddr::from(([192, 168, 0, 9], 50_000)));
        let none = HeaderMap::new();
        let local_host = headers(&[("host", "127.0.0.1:47210")]);
        assert!(local_only(v4, &none).is_err(), "missing Host header must be rejected");
        assert_eq!(local_only(v4, &local_host).unwrap().to_string(), "127.0.0.1");
        assert_eq!(local_only(v6, &headers(&[("host", "[::1]:47210")])).unwrap().to_string(), "::1");
        assert_eq!(local_only(mapped, &local_host).unwrap().to_string(), "127.0.0.1");
        assert_eq!(local_only(lan, &local_host).unwrap_err().code, "pair_local_only");
        assert_eq!(local_only(None, &local_host).unwrap_err().status, StatusCode::FORBIDDEN, "in-process callers are not local");
        assert!(local_only(v4, &headers(&[("host", "127.0.0.1:47210"), ("x-forwarded-for", "203.0.113.7")])).is_err());
        assert!(local_only(v4, &headers(&[("host", "127.0.0.1:47210"), ("forwarded", "for=203.0.113.7")])).is_err());
        for valid_host in ["127.0.0.1", "127.0.0.1:47210", "[::1]", "[::1]:47210", "localhost", "LOCALHOST:47210"] {
            assert!(local_only(v4, &headers(&[("host", valid_host)])).is_ok(), "expected valid Host `{valid_host}`");
        }
        for bad_host in [
            "",
            "evil.example:47210",
            "192.168.0.10:47210",
            "::1",
            "[::1",
            "[::1]evil",
            "[::1]:",
            "[::1]:0",
            "[::1]:99999",
            "[::1]:abc",
            "[::1]:47210:80",
            "[127.0.0.1]:47210",
            "localhost:",
            "localhost:0",
            "localhost:99999",
            "localhost:abc",
            "127.0.0.1:47210:80",
            "user@localhost:47210",
            "127.0.0.1/evil",
            "localhost.evil.example",
        ] {
            assert!(local_only(v4, &headers(&[("host", bad_host)])).is_err(), "expected invalid Host `{bad_host}`");
        }
        let mut dup_hosts = headers(&[("host", "127.0.0.1:47210")]);
        dup_hosts.append(header::HOST, HeaderValue::from_static("evil.example:47210"));
        assert!(local_only(v4, &dup_hosts).is_err(), "duplicate Host headers must be rejected");
        assert!(local_only(v4, &headers(&[("host", "127.0.0.1:47210"), ("origin", "http://127.0.0.1:3000")])).is_ok());
        assert!(local_only(v4, &headers(&[("host", "[::1]:47210"), ("origin", "https://[::1]:3000")])).is_ok());
        assert!(local_only(v4, &headers(&[("host", "127.0.0.1:47210"), ("origin", "http://127.0.0.1:3000/path")])).is_err());
        assert!(local_only(v4, &headers(&[("host", "127.0.0.1:47210"), ("origin", "https://evil.example")])).is_err());
        assert!(local_only(v4, &headers(&[("host", "127.0.0.1:47210"), ("origin", "null")])).is_err());
    }

    #[test]
    fn the_mcp_401_points_to_pairing_only_when_interactive() {
        let r = mcp_unauthorized();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(r.headers().get(header::LINK).unwrap(), "</v1/mcp/pair>; rel=\"pair\"");

        let headless = mcp_unauthorized_for(false);
        assert_eq!(headless.status(), StatusCode::UNAUTHORIZED);
        assert!(headless.headers().get(header::LINK).is_none(), "headless 401 must omit Link rel=\"pair\"");
    }

    #[test]
    fn denied_expired_and_cleared_entries_wipe_token_memory_immediately() {
        let s = Store::default();
        let t0 = Instant::now();

        let denied = s.open(t0).unwrap();
        assert!(s.has_plaintext_token(&denied.request_id));
        s.settle(&denied.request_id, Err("denied".into()), t0);
        assert!(!s.has_plaintext_token(&denied.request_id), "denied token must be wiped immediately");
        assert_eq!(s.poll(&denied.request_id, &denied.pickup_secret, t0), Polled::Denied);

        let expired = s.open(t0).unwrap();
        assert!(s.has_plaintext_token(&expired.request_id));
        s.settle(&expired.request_id, Err("expired".into()), t0);
        assert!(!s.has_plaintext_token(&expired.request_id), "expired token must be wiped immediately");
        assert_eq!(s.poll(&expired.request_id, &expired.pickup_secret, t0), Polled::Expired);

        let lapsed = s.open(t0).unwrap();
        assert!(s.has_plaintext_token(&lapsed.request_id));
        s.prune_now(t0 + TTL);
        assert!(!s.has_plaintext_token(&lapsed.request_id), "pending token past TTL must be wiped on prune");
        assert_eq!(s.poll(&lapsed.request_id, &lapsed.pickup_secret, t0 + TTL), Polled::Expired);

        let pending = s.open(t0).unwrap();
        let approved = s.open(t0).unwrap();
        s.settle(&approved.request_id, Ok(serde_json::json!({"scope": "guest"})), t0);
        assert!(s.has_plaintext_token(&pending.request_id));
        assert!(s.has_plaintext_token(&approved.request_id));
        s.clear();
        assert_eq!(s.len(), 0);
        assert!(!s.has_plaintext_token(&pending.request_id));
        assert!(!s.has_plaintext_token(&approved.request_id));
        assert_eq!(s.poll(&approved.request_id, &approved.pickup_secret, t0), Polled::Unknown);
    }

    #[tokio::test]
    async fn abandoned_approved_entry_is_reaped_automatically_after_grace() {
        let s = Store::default();
        let now = Instant::now();
        let o = s.open(now).unwrap();
        s.settle(&o.request_id, Ok(serde_json::json!({"scope": "guest"})), now);
        assert!(s.has_plaintext_token(&o.request_id));
        // Shorten grace window in test so the background reaper fires quickly.
        s.set_keep_until(&o.request_id, Instant::now() + Duration::from_millis(25));
        let deadline = Instant::now() + Duration::from_secs(2);
        while s.len() > 0 {
            assert!(Instant::now() < deadline, "abandoned pairing entry was never reaped");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!s.has_plaintext_token(&o.request_id));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn headless_mode_rejects_interactive_pairing_and_omits_pair_link() {
        use axum::body::Body;
        use nikgob_library::Library;
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: library.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: Some(tmp.path().join("settings.toml")),
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let h = rt.handle();
        let ctx = crate::ApiContext { runtime: h.clone(), library, wake: crate::Wake::new(), media_roots: Vec::new() };
        let sh = Arc::new(crate::Shared::new_with_options(ctx, crate::ApiOptions::headless()));
        let app = crate::LocalApi::new(sh).router;

        let mut req = axum::http::Request::post(PAIR_PATH)
            .header("host", "127.0.0.1:47210")
            .header("content-type", "application/json")
            .body(Body::from(r#"{"client_name":"Claude Desktop","requested_scope":"guest"}"#))
            .unwrap();
        req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 50_000))));
        let resp = app.clone().oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 20).await.unwrap();
        let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(body["error"], "headless_no_interactive_pairing");
        let msg = body["message"].as_str().unwrap();
        assert!(msg.contains("nikgobd token") && msg.contains("NIKGOB_TOKEN"), "{msg}");
        assert!(h.state().mcp_pair.is_empty(), "headless host must never queue approval dialogs");

        let mcp = axum::http::Request::post("/mcp")
            .header("host", "127.0.0.1:47210")
            .body(Body::from("{}"))
            .unwrap();
        let resp = app.clone().oneshot(mcp).await.unwrap();
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(resp.headers().get(header::LINK).is_none(), "headless /mcp 401 must omit Link rel=\"pair\"");
        drop(rt);
    }

    /// The whole handshake over the routes and a real runtime: the dialog
    /// gets the request, the user's scope wins, the token works at once
    /// and is picked up once; a denial is heard.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_handshake_over_the_routes() {
        use axum::body::Body;
        use nikgob_library::Library;
        use tower::ServiceExt;

        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: library.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: Some(tmp.path().join("settings.toml")),
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let h = rt.handle();
        let ctx = crate::ApiContext { runtime: h.clone(), library, wake: crate::Wake::new(), media_roots: Vec::new() };
        let sh = Arc::new(crate::Shared::new(ctx));
        let app = crate::LocalApi::new(sh).router;
        let from = |ip: [u8; 4], req: axum::http::request::Builder, body: Body| {
            let mut r = req.body(body).unwrap();
            r.extensions_mut().insert(ConnectInfo(SocketAddr::from((ip, 50_000))));
            r
        };
        let ask = |ip: [u8; 4], scope: &str| {
            let body = serde_json::json!({"client_name": " Claude\u{0} Desktop ", "requested_scope": scope}).to_string();
            from(
                ip,
                axum::http::Request::post(PAIR_PATH)
                    .header("host", "127.0.0.1:47210")
                    .header("content-type", "application/json"),
                Body::from(body),
            )
        };
        let read = |r: Response| async move {
            let status = r.status();
            let bytes = axum::body::to_bytes(r.into_body(), 1 << 20).await.unwrap();
            (status, serde_json::from_slice::<serde_json::Value>(&bytes).unwrap_or(serde_json::Value::Null))
        };
        let poll_req = |id: &str, secret: &str| {
            from(
                [127, 0, 0, 1],
                axum::http::Request::get(format!("{PAIR_PATH}/{id}"))
                    .header("host", "127.0.0.1:47210")
                    .header(SECRET_HEADER, secret),
                Body::empty(),
            )
        };
        let shown = |id: &str| {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let found = { h.state().mcp_pair.iter().find(|p| p.id == id).cloned() };
                if let Some(p) = found {
                    return p;
                }
                assert!(Instant::now() < deadline, "the dialog never got the request");
                std::thread::sleep(Duration::from_millis(10));
            }
        };

        let (status, _) = read(app.clone().oneshot(ask([192, 168, 0, 9], "owner")).await.unwrap()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "not from this computer");
        let no_host = from([127, 0, 0, 1], axum::http::Request::post(PAIR_PATH), Body::from("{}"));
        assert_eq!(app.clone().oneshot(no_host).await.unwrap().status(), StatusCode::FORBIDDEN, "missing Host header");
        let bare = axum::http::Request::post(PAIR_PATH).header("host", "127.0.0.1:47210").body(Body::from("{}")).unwrap();
        assert_eq!(app.clone().oneshot(bare).await.unwrap().status(), StatusCode::FORBIDDEN, "no connection address");

        let (status, v) = read(app.clone().oneshot(ask([127, 0, 0, 1], "guest")).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (id, secret) = (v["request_id"].as_str().unwrap().to_owned(), v["pickup_secret"].as_str().unwrap().to_owned());
        assert_eq!(v["expires_in_s"], 60);
        let p = shown(&id);
        assert_eq!((p.client_name.as_str(), p.requested, p.source.as_str()), ("Claude Desktop", McpScope::Guest, "127.0.0.1"));
        let (status, v) = read(app.clone().oneshot(poll_req(&id, &secret)).await.unwrap()).await;
        assert_eq!((status, v["status"].as_str()), (StatusCode::OK, Some("pending")));
        let (status, _) = read(app.clone().oneshot(poll_req(&id, &"f".repeat(64))).await.unwrap()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a wrong secret finds nothing");

        // The user widens the scope before allowing.
        h.send(Command::ApproveMcpPair { id: id.clone(), scope: McpScope::Owner });
        let deadline = Instant::now() + Duration::from_secs(5);
        let v = loop {
            let (_, v) = read(app.clone().oneshot(poll_req(&id, &secret)).await.unwrap()).await;
            if v["status"] != "pending" {
                break v;
            }
            assert!(Instant::now() < deadline, "never approved");
            tokio::time::sleep(Duration::from_millis(150)).await;
        };
        assert_eq!((v["status"].as_str(), v["scope"].as_str()), (Some("approved"), Some("owner")));
        let token = v["token"].as_str().unwrap().to_owned();
        assert!(api_token::well_formed(&token));
        let (status, _) = read(app.clone().oneshot(poll_req(&id, &secret)).await.unwrap()).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "picked up once");
        let who = axum::http::Request::get("/v1/token").header("authorization", format!("Bearer {token}")).body(Body::empty()).unwrap();
        let (status, me) = read(app.clone().oneshot(who).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{me}");
        assert_eq!((me["name"].as_str(), me["preset"].as_str(), me["actor"].as_str()), (Some("MCP: Claude Desktop"), Some("full"), Some("agent")));
        let listed = { h.state().api.tokens.iter().any(|t| t.name == "MCP: Claude Desktop" && !t.revoked) };
        assert!(listed, "in Settings → API and MCP, revocable there");
        assert!({ h.state().mcp_pair.is_empty() }, "the dialog is gone");

        // A denial.
        let (_, v) = read(app.clone().oneshot(ask([127, 0, 0, 1], "owner")).await.unwrap()).await;
        let (id, secret) = (v["request_id"].as_str().unwrap().to_owned(), v["pickup_secret"].as_str().unwrap().to_owned());
        shown(&id);
        h.send(Command::DenyMcpPair { id: id.clone() });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let (_, v) = read(app.clone().oneshot(poll_req(&id, &secret)).await.unwrap()).await;
            if v["status"] == "denied" {
                break;
            }
            assert_eq!(v["status"], "pending");
            assert!(Instant::now() < deadline, "never denied");
            tokio::time::sleep(Duration::from_millis(150)).await;
        }

        // Control scope (3-tier 08-MCP-1): grants (Control, Agent).
        let (status, v) = read(app.clone().oneshot(ask([127, 0, 0, 1], "control")).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (cid, csecret) = (v["request_id"].as_str().unwrap().to_owned(), v["pickup_secret"].as_str().unwrap().to_owned());
        let cp = shown(&cid);
        assert_eq!(cp.requested, McpScope::Control);
        h.send(Command::ApproveMcpPair { id: cid.clone(), scope: McpScope::Control });
        let deadline = Instant::now() + Duration::from_secs(5);
        let cv = loop {
            let (_, cv) = read(app.clone().oneshot(poll_req(&cid, &csecret)).await.unwrap()).await;
            if cv["status"] != "pending" {
                break cv;
            }
            assert!(Instant::now() < deadline, "never approved control scope");
            tokio::time::sleep(Duration::from_millis(100)).await;
        };
        assert_eq!((cv["status"].as_str(), cv["scope"].as_str()), (Some("approved"), Some("control")));
        let ctok = cv["token"].as_str().unwrap().to_owned();
        let cwho = axum::http::Request::get("/v1/token")
            .header("host", "127.0.0.1:47210")
            .header("authorization", format!("Bearer {ctok}"))
            .body(Body::empty())
            .unwrap();
        let (status, cme) = read(app.clone().oneshot(cwho).await.unwrap()).await;
        assert_eq!(status, StatusCode::OK, "{cme}");
        assert_eq!((cme["preset"].as_str(), cme["actor"].as_str()), (Some("control"), Some("agent")));

        // `/mcp` without a token says where to pair.
        let mcp = axum::http::Request::post("/mcp").body(Body::from("{}")).unwrap();
        let r = app.clone().oneshot(mcp).await.unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert!(r.headers().get(header::LINK).is_some());
        drop(rt);
    }
}
