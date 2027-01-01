//! The player's local REST API: the voice assistant on the Raspberry Pi,
//! scripts and (next) the MCP server drive the player with it, through
//! the same loop as the window's buttons.
//!
//! [`start`] runs it on a thread of its own with its own tokio runtime. It
//! follows the settings live (`[api]` of settings.toml, as the runtime
//! shows them in [`nikgob_view::ApiView`]): on or off, this computer
//! (`127.0.0.1`) or the home network (`0.0.0.0`, or an explicit address),
//! the port (47210 by default); it tells the runtime where it listens or
//! why it cannot ([`nikgob_view::Command::ApiStatus`]). Every `/v1` route
//! needs a token; `/docs` (Swagger UI) and `/openapi.json` do not, and
//! `/install/` wants the download key of the invite the mesh holds instead. It
//! needs no window: the headless player starts it the same way.

mod auth;
mod confirm;
mod connect;
mod discover;
mod docs;
mod downloads;
mod error;
mod events;
mod install;
mod library;
mod mcp;
mod media;
mod mesh;
mod mutate;
mod outputs;
mod pair;
mod play;
mod replica;
mod routes;
mod state;
mod stats;
mod stems;
mod sync;
mod system;
pub mod tokens;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::Duration;

use axum::Router;
use axum::routing::{delete, get, post, put};
use tokio::sync::{oneshot, watch};

use nikgob_library::Library;
use nikgob_runtime::RuntimeHandle;
use nikgob_view::{ApiActor, ApiReply, Command};

pub use auth::Caller;
pub use media::{EXT_HEADER, HASH_HEADER};
pub use tokens::create_token;
pub use install::{InstallCheck, set_install_check};

/// Wakes the API when the runtime publishes a change. Give the runtime a
/// wake that calls both the window's and this one's [`Wake::wake`].
#[derive(Clone)]
pub struct Wake(Arc<watch::Sender<u64>>);

impl Wake {
    pub fn new() -> Self {
        Self(Arc::new(watch::channel(0).0))
    }

    /// Cheap and never blocks for long: call it from the runtime's wake.
    pub fn wake(&self) {
        self.0.send_modify(|n| *n = n.wrapping_add(1));
    }

    /// A receiver that sees every wake (the mesh follows the view with it).
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.0.subscribe()
    }
}

impl Default for Wake {
    fn default() -> Self {
        Self::new()
    }
}

/// What the API needs of its host.
pub struct ApiContext {
    /// The player, as the window drives it.
    pub runtime: RuntimeHandle,
    /// A handle of the library, for reads (it has its own read connections).
    pub library: Library,
    /// The wake the runtime calls on every change.
    pub wake: Wake,
    /// Folders besides the library and the masters folder whose files may
    /// be served (a covers folder of the host's own); none is fine.
    pub media_roots: Vec<std::path::PathBuf>,
}

/// The running API; [`ApiHandle::stop`] (or dropping it) stops the server
/// and its thread.
pub struct ApiHandle {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    local: LocalApi,
}

/// The `/v1` routes for callers known by other means than a token (a
/// paired device through the mesh's tunnel): the same handlers, rights and
/// rate limit, served in this process, whether the TCP listener is on or
/// not.
#[derive(Clone)]
pub struct LocalApi {
    router: Router,
    /// Ends the event streams it serves when the API stops.
    closing: Option<Arc<watch::Sender<bool>>>,
}

/// The caller of an in-process request, put there by [`LocalApi::call`]
/// only (a request from the network cannot carry it).
#[derive(Clone)]
pub(crate) struct Trusted(pub Caller);

/// Marks a request of an in-process caller (a paired device through the
/// mesh's tunnel, or this device's own connect service): the guard puts
/// it there for those only, never for a token.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Paired;

impl LocalApi {
    fn new(sh: Arc<Shared>) -> Self {
        let (closing, closed) = watch::channel(false);
        Self { router: router(sh, Closing(closed)), closing: Some(Arc::new(closing)) }
    }

    /// A router of one's own behind [`Self::call`] (no rights checked): for
    /// tests of what carries the requests.
    pub fn for_router(router: Router) -> Self {
        Self { router, closing: None }
    }

    /// Answers `req` as `caller`.
    pub async fn call(&self, caller: Caller, mut req: axum::extract::Request) -> axum::response::Response {
        req.extensions_mut().insert(Trusted(caller));
        match tower::ServiceExt::oneshot(self.router.clone(), req).await {
            Ok(r) => r,
            Err(never) => match never {},
        }
    }

    fn close(&self) {
        if let Some(c) = &self.closing {
            let _ = c.send(true);
        }
    }
}

impl ApiHandle {
    pub fn stop(mut self) {
        self.shutdown();
    }

    /// The routes in this process, for the mesh's tunnel.
    pub fn local(&self) -> LocalApi {
        self.local.clone()
    }

    fn shutdown(&mut self) {
        self.local.close();
        if let Some(s) = self.stop.take() {
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ApiHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Host capabilities for the local REST API server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ApiOptions {
    /// Whether this host can show interactive approval dialogs for localhost
    /// MCP pairing (`POST /v1/mcp/pair`). Enabled by default on desktop and
    /// mobile; disabled on headless `nikgobd`.
    pub interactive_pairing: bool,
}

impl Default for ApiOptions {
    fn default() -> Self {
        Self { interactive_pairing: true }
    }
}

impl ApiOptions {
    /// Options for headless hosts (`nikgobd`) without an approval UI.
    pub const fn headless() -> Self {
        Self { interactive_pairing: false }
    }
}

/// Starts the API's thread. It listens only while the settings say so.
pub fn start(ctx: ApiContext) -> std::io::Result<ApiHandle> {
    start_with_options(ctx, ApiOptions::default())
}

/// Starts the API's thread with explicit [`ApiOptions`].
pub fn start_with_options(ctx: ApiContext, options: ApiOptions) -> std::io::Result<ApiHandle> {
    let (stop_tx, stop_rx) = oneshot::channel();
    let sh = Arc::new(Shared::new_with_options(ctx, options));
    let local = LocalApi::new(sh.clone());
    let thread = std::thread::Builder::new().name("nikgob-api".into()).spawn(move || {
        let rt = match tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("nikgob-api-io").enable_all().build() {
            Ok(rt) => rt,
            Err(e) => {
                log::error!("api: no runtime: {e}");
                return;
            }
        };
        rt.block_on(supervise(sh, stop_rx));
        rt.shutdown_timeout(Duration::from_secs(1));
    })?;
    Ok(ApiHandle { stop: Some(stop_tx), thread: Some(thread), local })
}

/// How long an answer waits for the runtime to get past its commands.
const SYNC_WAIT: Duration = Duration::from_secs(2);
/// A server that could not listen tries again this often.
const RETRY: Duration = Duration::from_secs(15);
/// How long a stopping server may finish its answers.
const STOP_WAIT: Duration = Duration::from_secs(2);
/// Maximum concurrent `?compat=wav` on-the-fly PCM decode streams (`SEC-11`).
const MAX_WAV_STREAMS: usize = 4;
/// Rate limit for `/install/{file}` requests (`SEC-23`).
const INSTALL_PER_S: f64 = 2.0;
const INSTALL_BURST: f64 = 10.0;
/// Idle TTL for cached album cover resolver & periodic cache pruning.
const COVER_RESOLVER_TTL: Duration = Duration::from_secs(5 * 60);

/// What the routes share, across restarts of the server.
pub(crate) struct Shared {
    pub rt: RuntimeHandle,
    pub lib: Library,
    pub media_roots: Vec<std::path::PathBuf>,
    pub wake: Wake,
    pub tokens: auth::Tokens,
    pub limiter: auth::Limiter,
    pub uses: auth::Uses,
    /// Concurrent external HTTP SSE streams counted per `token_id`.
    pub sse_external: parking_lot::Mutex<std::collections::HashMap<String, usize>>,
    /// Concurrent in-process paired mesh/connect SSE streams (isolated from external quota).
    pub sse_paired_clients: AtomicUsize,
    /// Bounded concurrency slots for `?compat=wav` streaming transcodes.
    pub wav_streams: Arc<tokio::sync::Semaphore>,
    /// Per-IP rate limiter for `/install/{file}` downloads.
    pub install_limiter: auth::Limiter,
    /// Cached album-cover resolver shared across `GET /v1/media/albums/{id}/cover`
    /// requests so each request avoids rebuilding 11 full-table SQLite caches.
    cover_resolver: parking_lot::Mutex<Option<(std::path::PathBuf, u64, std::time::Instant, nikgob_runtime::Resolver)>>,
    /// The last acknowledgement sent; held while a request is sent, so the
    /// loop gets the requests in the order of their acknowledgements.
    sent: parking_lot::Mutex<u64>,
    /// The plans of destructive requests waiting for their confirmation.
    pub confirms: confirm::Store,
    /// In-player destructive MCP approvals waiting for user click.
    pub approvals: confirm::ApprovalStore,
    /// Lookups on the services and the sources, per token (slower).
    pub lookups: auth::Limiter,
    /// The library's sound vectors for similar tracks, made at most every
    /// few minutes.
    pub sound: stats::SoundCache,
    /// Service tracks the API found, handed to the loop with a request
    /// that acts on them.
    pub seen: parking_lot::Mutex<discover::Seen>,
    /// AI clients of this computer pairing without a token (`/v1/mcp/pair`).
    pub pairs: pair::Store,
    /// Whether interactive localhost MCP pairing (`POST /v1/mcp/pair`) is supported.
    pub interactive_pairing: bool,
    /// Optional explicit cache directory override (tests); runtime's
    /// authoritative `cache_dir` is used when `None`.
    pub cache_dir: Option<std::path::PathBuf>,
    /// Optional explicit stems directory override (tests); runtime's
    /// authoritative `stems_dir` (`<cache_dir>/stems`) is used when `None`.
    pub stems_dir: Option<std::path::PathBuf>,
}

impl Shared {
    #[cfg(test)]
    pub(crate) fn new(ctx: ApiContext) -> Self {
        Self::new_with_options(ctx, ApiOptions::default())
    }

    pub(crate) fn new_with_options(ctx: ApiContext, options: ApiOptions) -> Self {
        Self {
            rt: ctx.runtime,
            lib: ctx.library,
            media_roots: ctx.media_roots,
            wake: ctx.wake,
            tokens: auth::Tokens::default(),
            limiter: auth::Limiter::default(),
            uses: auth::Uses::default(),
            sse_external: parking_lot::Mutex::new(std::collections::HashMap::new()),
            sse_paired_clients: AtomicUsize::new(0),
            wav_streams: Arc::new(tokio::sync::Semaphore::new(MAX_WAV_STREAMS)),
            install_limiter: auth::Limiter::new(INSTALL_PER_S, INSTALL_BURST),
            cover_resolver: parking_lot::Mutex::new(None),
            sent: parking_lot::Mutex::new(0),
            confirms: confirm::Store::default(),
            approvals: confirm::ApprovalStore::default(),
            lookups: auth::Limiter::new(auth::LOOKUPS_PER_S, auth::LOOKUP_BURST),
            sound: stats::SoundCache::default(),
            seen: parking_lot::Mutex::new(discover::Seen::default()),
            pairs: pair::Store::default(),
            interactive_pairing: options.interactive_pairing,
            cache_dir: None,
            stems_dir: None,
        }
    }

    /// Fallback cache directory when the runtime has not registered one yet.
    pub(crate) fn fallback_cache_dir(&self) -> std::path::PathBuf {
        self.rt
            .state()
            .prefs
            .library_dir
            .join(".musiclib")
            .join("cache")
    }

    /// Authoritative cache directory for private API temporary files (such as
    /// `stems-upload/`), preferring explicit override then `RuntimeHandle::cache_dir`.
    pub(crate) fn resolved_cache_dir(&self) -> Option<std::path::PathBuf> {
        self.cache_dir.clone().or_else(|| self.rt.cache_dir())
    }

    /// Authoritative stems cache directory, preferring explicit override then
    /// `RuntimeHandle::stems_dir`.
    pub(crate) fn resolved_stems_dir(&self) -> Option<std::path::PathBuf> {
        self.stems_dir
            .clone()
            .or_else(|| self.rt.stems_dir())
            .or_else(|| self.cache_dir.as_ref().map(|d| d.join("stems")))
    }

    /// Sends `commands` as one request with an acknowledgement of its own
    /// (the loop runs them with nothing between them), then waits (at most
    /// [`SYNC_WAIT`]) until the loop shows it: acknowledgements are sent in
    /// order under one lock, so a larger one shown means this one was run.
    /// Not shown in time: an error, not a state the commands may not have
    /// made.
    pub async fn run(&self, commands: Vec<Command>) -> Result<(), error::ApiError> {
        self.run_by(None, commands).await
    }

    /// [`Self::run`] of a request whose token plays for `actor`: the loop
    /// keeps it while the commands run (for the history).
    pub async fn run_by(&self, actor: Option<ApiActor>, commands: Vec<Command>) -> Result<(), error::ApiError> {
        let mut changes = self.wake.subscribe();
        let ack = {
            let mut sent = self.sent.lock();
            *sent += 1;
            self.rt.send(Command::ApiRun { commands, ack: *sent, actor });
            *sent
        };
        let deadline = tokio::time::Instant::now() + SYNC_WAIT;
        loop {
            {
                let st = self.rt.state();
                if st.api.synced >= ack {
                    // What the loop could not do (a service track it no
                    // longer knows, a file outside the library) is not done.
                    return match st.api.skipped.iter().find(|(a, _)| *a == ack) {
                        Some((_, why)) => Err(error::ApiError::of(axum::http::StatusCode::CONFLICT, "not_done", format!("Not done: {}", why.join("; ")))),
                        None => Ok(()),
                    };
                }
            }
            match tokio::time::timeout_at(deadline, changes.changed()).await {
                Ok(Ok(())) => {}
                _ => {
                    log::warn!("api: the player did not answer in time");
                    return Err(error::ApiError::timeout());
                }
            }
        }
    }

    /// Sends the command `make` builds around a reply (as one request of
    /// `actor`), then waits at most `wait` for the loop's answer: work of
    /// its own (a lookup, a read of files) that ends after the loop took
    /// the request.
    pub async fn ask(&self, actor: Option<ApiActor>, wait: Duration, make: impl FnOnce(ApiReply) -> Command) -> Result<serde_json::Value, error::ApiError> {
        let (tx, rx) = oneshot::channel();
        let slot = Arc::new(parking_lot::Mutex::new(Some(tx)));
        let reply = ApiReply::new(move |answer| {
            if let Some(tx) = slot.lock().take() {
                let _ = tx.send(answer);
            }
        });
        self.run_by(actor, vec![make(reply)]).await?;
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(Ok(v))) => Ok(v),
            Ok(Ok(Err(why))) => Err(error::ApiError::of(axum::http::StatusCode::BAD_GATEWAY, "lookup_failed", why)),
            // The loop dropped the request without an answer.
            Ok(Err(_)) => Err(error::ApiError::internal("The player did not answer the request")),
            Err(_) => Err(error::ApiError::of(axum::http::StatusCode::GATEWAY_TIMEOUT, "lookup_timeout", "The search did not make it in time")),
        }
    }

    /// Whether `caller` may make another lookup on the services now
    /// (`429` otherwise).
    pub fn lookup_allowed(&self, caller: &Caller) -> Result<(), error::ApiError> {
        if self.lookups.allow(&caller.token_id, std::time::Instant::now()) {
            Ok(())
        } else {
            Err(error::ApiError::of(axum::http::StatusCode::TOO_MANY_REQUESTS, "rate_limited", "Service searches are too frequent: wait a bit"))
        }
    }

    /// The caller of `secret` as the tokens are now (a revoke counts at
    /// once).
    pub fn caller(&self, secret: &str) -> Option<Caller> {
        {
            let st = self.rt.state();
            self.tokens.refresh(&st.api.tokens);
        }
        self.tokens.find(secret)
    }

    /// Whether token `id` still works (kept and not revoked). Token IDs never
    /// contain `:`; paired in-process callers are recognized strictly via
    /// `Extension<Paired>` rather than by string prefix (`SEC-10`).
    pub fn token_works(&self, id: &str) -> bool {
        !id.contains(':') && self.rt.state().api.tokens.iter().any(|t| t.id == id && !t.revoked)
    }

    /// No sound can come out: `503 no_audio` (unless the music plays on
    /// another device the window drives).
    pub fn audio(&self) -> Result<(), error::ApiError> {
        let st = self.rt.state();
        if st.no_audio && st.target.is_none() { Err(error::ApiError::no_audio()) } else { Ok(()) }
    }

    /// Resolves a release cover through a shared, TTL-bounded `Resolver` so
    /// burst cover fetches reuse warm lookup maps instead of rescanning SQLite.
    pub(crate) fn resolve_release_cover(&self, id: nikgob_core::model::ReleaseId) -> Option<nikgob_view::Cover> {
        let (root, cover_files) = {
            let st = self.rt.state();
            (st.prefs.library_dir.clone(), st.cover_files)
        };
        let now = std::time::Instant::now();
        let mut guard = self.cover_resolver.lock();
        let refresh = match guard.as_ref() {
            Some((r, cover_gen, at, _)) => {
                r != &root || *cover_gen != cover_files || now.saturating_duration_since(*at) >= COVER_RESOLVER_TTL
            }
            None => true,
        };
        if refresh {
            *guard = Some((root.clone(), cover_files, now, nikgob_runtime::Resolver::new(self.lib.clone(), root)));
        }
        let (_, _, at, resolver) = guard.as_mut().expect("cover resolver initialized");
        *at = now;
        resolver.release_cover(id)
    }

    /// Reclaims idle/expired API caches so headless hosts stay compact when idle.
    pub(crate) fn prune_idle_caches(&self) {
        self.sound.prune_if_expired();
        let now = std::time::Instant::now();
        {
            let mut guard = self.cover_resolver.lock();
            if guard.as_ref().is_some_and(|(_, _, at, _)| now.saturating_duration_since(*at) >= COVER_RESOLVER_TTL) {
                *guard = None;
            }
        }
        self.limiter.prune_idle(now);
        self.lookups.prune_idle(now);
        self.install_limiter.prune_idle(now);
        self.uses.prune_idle(now);
    }

    /// The state now.
    pub fn snapshot(&self) -> state::PlayerState {
        let st = self.rt.state();
        state::PlayerState::of(&st, nikgob_library::now_ms())
    }
}

/// Stops a server's event streams when it stops (axum waits for every
/// connection to end, and a stream never does by itself).
#[derive(Clone)]
pub(crate) struct Closing(pub watch::Receiver<bool>);

async fn not_found() -> error::ApiError {
    error::ApiError::not_found("No such route")
}

/// Returns true for origins allowed to call the local LAN API directly
/// (loopback and private RFC-1918 / ULA / Tailscale / `.local` LAN origins,
/// e.g. LG webOS / Quest / local web clients). Public websites, malformed
/// authorities, paths/userinfo, and opaque `Origin: null` are always rejected
/// so sandboxed iframes on public websites cannot access LAN APIs.
fn allowed_lan_origin(origin: &str) -> bool {
    let Some(rest) = origin.strip_prefix("http://").or_else(|| origin.strip_prefix("https://")) else {
        return false;
    };
    if rest.is_empty()
        || rest.bytes().any(|b| {
            b.is_ascii_whitespace()
                || b.is_ascii_control()
                || matches!(b, b'/' | b'?' | b'#' | b'@' | b'\\')
        })
    {
        return false;
    }
    allowed_api_host(rest, "")
}

/// Unauthenticated routes (`/openapi.json`, `/docs`, `/install/*`) that must
/// never receive cross-origin CORS allow headers (including `Origin: null`).
fn is_unauthenticated_non_cors_path(path: &str) -> bool {
    is_docs_path(path) || path == "/install" || path.starts_with("/install/")
}

/// Handles CORS preflight and LAN origin headers so packaged TV clients (e.g. LG webOS)
/// can stream directly from the player without a separate proxy, while keeping
/// public websites blocked from calling localhost/LAN endpoints and never
/// emitting CORS allow headers on unauthenticated docs/install routes.
async fn lan_cors(
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::http::{HeaderValue, Method, StatusCode, header};

    let path = req.uri().path();
    let allow_cors = !is_unauthenticated_non_cors_path(path);
    let origin = if allow_cors {
        req.headers()
            .get(header::ORIGIN)
            .and_then(|v| v.to_str().ok())
            .filter(|o| allowed_lan_origin(o))
            .and_then(|o| HeaderValue::from_str(o).ok())
    } else {
        None
    };
    let is_media = path.starts_with("/v1/media/");

    if req.method() == Method::OPTIONS {
        let mut res = axum::response::Response::new(axum::body::Body::empty());
        *res.status_mut() = StatusCode::NO_CONTENT;
        if let Some(o) = origin {
            let h = res.headers_mut();
            h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
            h.insert(header::VARY, HeaderValue::from_static("Origin"));
            h.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, HEAD, POST, PUT, DELETE, OPTIONS"),
            );
            h.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("Authorization, Content-Type, Range"),
            );
            h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
        }
        return res;
    }

    let mut res = next.run(req).await;
    if let Some(o) = origin {
        let h = res.headers_mut();
        h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, o);
        h.append(header::VARY, HeaderValue::from_static("Origin"));
        h.insert(
            header::ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("Content-Range, Accept-Ranges, Content-Length, X-NikGob-Blake3, X-NikGob-Ext"),
        );
    }
    if is_media && !res.headers().contains_key(header::CACHE_CONTROL) {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    }
    res
}

fn is_docs_path(path: &str) -> bool {
    path == "/openapi.json" || path == "/docs" || path.starts_with("/docs/")
}

fn is_cgnat_v4(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xc0) == 64
}

fn valid_host_port(port: &str) -> bool {
    !port.is_empty()
        && port.bytes().all(|b| b.is_ascii_digit())
        && port.parse::<u16>().is_ok_and(|p| p > 0)
}

/// Returns `true` for RFC 6762 / local-network reserved hostnames (`.local`,
/// `.lan`, `.home`, `.home.arpa`) matching `tv-pair`, while rejecting bare
/// suffixes, malformed DNS labels, and arbitrary public domains.
fn is_local_lan_hostname(host: &str) -> bool {
    let h = host.strip_suffix('.').unwrap_or(host);
    if h.is_empty() || h.len() > 253 {
        return false;
    }
    let lower = h.to_ascii_lowercase();
    let has_lan_suffix = lower.ends_with(".local")
        || lower.ends_with(".lan")
        || lower.ends_with(".home")
        || lower.ends_with(".home.arpa");
    if !has_lan_suffix {
        return false;
    }
    let mut labels = 0usize;
    for label in lower.split('.') {
        if label.is_empty()
            || label.len() > 63
            || label.starts_with('-')
            || label.ends_with('-')
            || !label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        {
            return false;
        }
        labels += 1;
    }
    labels >= 2
}

/// Validates an HTTP `Host` header against DNS rebinding (`BS-03`).
/// Permits loopback (`localhost`, `127.0.0.0/8`, `[::1]`), private/link-local
/// LAN IPs (RFC1918, `169.254/16`, Tailscale CGNAT `100.64/10`, IPv6 ULA
/// `fc00::/7`, link-local `fe80::/10`), local-network hostnames (`.local`,
/// `.lan`, `.home`, `.home.arpa`), and an exact match to `configured_addr`
/// when explicitly set in `[api] address`. Arbitrary external domains are rejected.
pub(crate) fn allowed_api_host(host_port: &str, configured_addr: &str) -> bool {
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
    if pair::loopback_host(h) {
        return true;
    }
    let bare_host = if let Some(rest) = h.strip_prefix('[') {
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
            if !valid_host_port(port) {
                return false;
            }
        }
        let Ok(v6) = inside.parse::<std::net::Ipv6Addr>() else {
            return false;
        };
        let allowed_ip = match std::net::IpAddr::V6(v6).to_canonical() {
            std::net::IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local() || is_cgnat_v4(v4),
            std::net::IpAddr::V6(v6) => {
                let s0 = v6.segments()[0];
                v6.is_loopback() || (s0 & 0xfe00) == 0xfc00 || (s0 & 0xffc0) == 0xfe80
            }
        };
        if allowed_ip {
            return true;
        }
        inside
    } else {
        if h.contains('[') || h.contains(']') {
            return false;
        }
        let host = match h.split_once(':') {
            Some((host, port)) => {
                if !valid_host_port(port) {
                    return false;
                }
                host
            }
            None => h,
        };
        if let Ok(v4) = host.parse::<std::net::Ipv4Addr>() {
            if v4.is_loopback() || v4.is_private() || v4.is_link_local() || is_cgnat_v4(v4) {
                return true;
            }
        } else if is_local_lan_hostname(host) {
            return true;
        }
        host
    };
    let cfg = configured_addr.trim().trim_start_matches('[').trim_end_matches(']');
    !cfg.is_empty() && !cfg.eq_ignore_ascii_case("0.0.0.0") && cfg != "::" && bare_host.eq_ignore_ascii_case(cfg)
}

/// Global DNS-rebinding `Host` guard across all routes (`/v1/*`, `/mcp`, `/docs`,
/// `/openapi.json`, `/install/*`, `/v1/mcp/pair/*`), loopback-only guard for
/// `/docs` & `/openapi.json` (`BS-03`), and `X-Content-Type-Options: nosniff` (`SEC-23`).
async fn host_guard(
    axum::extract::State(sh): axum::extract::State<Arc<Shared>>,
    req: axum::http::Request<axum::body::Body>,
    next: axum::middleware::Next,
) -> axum::response::Response {
    use axum::extract::ConnectInfo;
    use axum::http::{HeaderValue, StatusCode, header};
    use axum::response::IntoResponse;

    if req.extensions().get::<Trusted>().is_some() {
        let mut res = next.run(req).await;
        res.headers_mut()
            .entry(header::X_CONTENT_TYPE_OPTIONS)
            .or_insert(HeaderValue::from_static("nosniff"));
        return res;
    }

    let path = req.uri().path().to_owned();
    let docs = is_docs_path(&path);
    let peer = req.extensions().get::<ConnectInfo<std::net::SocketAddr>>().map(|c| c.0);

    if docs {
        if peer.is_some_and(|p| !p.ip().to_canonical().is_loopback()) {
            return error::ApiError::of(StatusCode::FORBIDDEN, "docs_local_only", "API docs are only available from localhost").into_response();
        }
        if ["forwarded", "x-forwarded-for", "x-forwarded-host", "x-real-ip"]
            .iter()
            .any(|h| req.headers().contains_key(*h))
        {
            return error::ApiError::of(StatusCode::FORBIDDEN, "docs_local_only", "API docs are only available from localhost").into_response();
        }
        for origin in req.headers().get_all(header::ORIGIN) {
            if origin.to_str().ok().is_none_or(|o| !pair::loopback_origin(o)) {
                return error::ApiError::of(StatusCode::FORBIDDEN, "docs_local_only", "API docs are only available from localhost").into_response();
            }
        }
    }

    let mut hosts = req.headers().get_all(header::HOST).iter();
    match (hosts.next(), hosts.next()) {
        (Some(_), Some(_)) => {
            return error::ApiError::of(StatusCode::FORBIDDEN, "invalid_host", "Duplicate Host header").into_response();
        }
        (Some(val), None) => {
            let Ok(host_str) = val.to_str() else {
                return error::ApiError::of(StatusCode::FORBIDDEN, "invalid_host", "Invalid Host header").into_response();
            };
            let ok = if docs {
                pair::loopback_host(host_str)
            } else {
                let configured = sh.rt.state().api.address.clone();
                allowed_api_host(host_str, &configured)
            };
            if !ok {
                return error::ApiError::of(StatusCode::FORBIDDEN, "invalid_host", "Host header is not allowed").into_response();
            }
        }
        (None, _) => {
            if peer.is_some() {
                return error::ApiError::of(StatusCode::FORBIDDEN, "invalid_host", "Host header is required").into_response();
            }
        }
    }

    let mut res = next.run(req).await;
    res.headers_mut()
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert(HeaderValue::from_static("nosniff"));
    res
}

/// The routes: `/v1` and `/mcp` behind the token, the docs loopback-only.
pub(crate) fn router(sh: Arc<Shared>, closing: Closing) -> Router {
    let v1 = v1_router(sh.clone(), closing);
    // The headless player's builds for a device with the invite shown now
    // (the ticket is its key, no token).
    let install = Router::new().route("/install/{file}", get(install::serve)).with_state(sh.clone());
    // An AI client of this computer without a token asks for one (no token,
    // loopback only; the user answers in the player).
    let pair = pair::router(sh.clone());
    // MCP calls the `/v1` routes in-process with the caller's token.
    let mcp = Router::new()
        .route("/mcp", post(mcp::post).get(mcp::other).delete(mcp::other))
        .route_layer(axum::middleware::from_fn_with_state(sh.clone(), auth::guard))
        .layer(axum::Extension(mcp::Inner(v1.clone())))
        .with_state(sh.clone());
    Router::new()
        .merge(v1)
        .merge(mcp)
        .merge(install)
        .merge(pair)
        .merge(docs::swagger())
        .fallback(not_found)
        .layer(axum::middleware::from_fn(lan_cors))
        .layer(axum::middleware::from_fn_with_state(sh, host_guard))
}

/// The `/v1` routes behind the token.
fn v1_router(sh: Arc<Shared>, closing: Closing) -> Router {
    Router::new()
        .route("/v1/state", get(routes::state))
        .route("/v1/token", get(auth::whoami))
        .route("/v1/events", get(events::events))
        .route("/v1/player/play", post(routes::play))
        .route("/v1/player/pause", post(routes::pause))
        .route("/v1/player/resume", post(routes::resume))
        .route("/v1/player/toggle", post(routes::toggle))
        .route("/v1/player/next", post(routes::next))
        .route("/v1/player/previous", post(routes::previous))
        .route("/v1/player/seek", post(routes::seek))
        .route("/v1/player/mode", put(routes::mode))
        .route("/v1/player/volume", put(routes::volume))
        .route("/v1/player/duck", put(routes::duck).delete(routes::unduck))
        .route("/v1/player/speed", put(mesh::set_speed))
        .route("/v1/player/output", put(routes::set_output))
        .route("/v1/player/snapshot", get(connect::snapshot))
        .route("/v1/player/load", post(connect::load))
        .route("/v1/player/remote", post(connect::remote))
        .route("/v1/outputs", get(routes::list_outputs))
        .route("/v1/mesh", get(mesh::status))
        .route("/v1/mesh/pins", post(mesh::set_pins))
        .route("/v1/mesh/scope", put(mesh::set_scope))
        .route("/v1/system/update", get(system::update_status).post(system::update_action))
        .route("/v1/queue", get(routes::queue).post(routes::queue_add).delete(routes::queue_clear))
        .route("/v1/queue/move", post(routes::queue_move))
        .route("/v1/queue/{entry}", delete(routes::queue_remove))
        .route("/v1/queue/{entry}/play", post(routes::queue_play))
        .route("/v1/search", get(library::search))
        .route("/v1/tracks", get(library::tracks))
        .route("/v1/tracks/{id}", get(library::track))
        .route("/v1/tracks/{id}/lyrics", get(library::lyrics))
        .route("/v1/lyrics/search", get(mesh::lyrics_search))
        .route("/v1/albums", get(library::albums))
        .route("/v1/albums/{id}", get(library::album))
        .route("/v1/artists", get(library::artists))
        .route("/v1/artists/{id}", get(library::artist))
        .route("/v1/playlists", get(library::playlists).post(mutate::create_playlist))
        .route("/v1/playlists/{id}", get(library::playlist).put(mutate::rename_playlist).delete(mutate::delete_playlist))
        .route("/v1/playlists/{id}/tracks", post(mutate::add_to_playlist))
        .route("/v1/playlists/{id}/remove", post(mutate::remove_from_playlist))
        .route("/v1/library/feedback", post(mutate::feedback))
        .route("/v1/library/retag", post(mutate::retag))
        .route("/v1/library/trash", post(mutate::trash))
        .route("/v1/stats/listening", get(stats::listening))
        .route("/v1/stats/forgotten", get(stats::forgotten))
        .route("/v1/stats/health", get(stats::health))
        .route("/v1/stats/similar", get(stats::similar))
        .route("/v1/discover/search", get(discover::search))
        .route("/v1/discover/identify", get(mesh::discover_identify))
        .route("/v1/discover/artists/{id}/discography", get(discover::discography))
        .route("/v1/discover/share", get(discover::share))
        .route("/v1/downloads", get(downloads::inspect).post(downloads::enqueue))
        .route("/v1/downloads/sources", get(downloads::sources))
        .route("/v1/media/tracks/{id}/audio", get(media::audio))
        .route("/v1/media/albums/{id}/cover", get(media::cover))
        .route("/v1/sync/heads", get(sync::heads))
        .route("/v1/sync/changes", get(sync::changes))
        .route("/v1/sync/apply", post(sync::apply))
        .route("/v1/sync/blob", get(sync::blob))
        .route("/v1/replica/masters", get(replica::masters))
        .route("/v1/replica/masters/{hash}", get(replica::master_file))
        .route("/v1/replica/check", post(replica::check))
        .route("/v1/stems/capabilities", get(stems::capabilities))
        .route(
            "/v1/stems/{id}/prepare",
            post(stems::prepare)
                .layer(axum::extract::DefaultBodyLimit::max(stems::MAX_UPLOAD_BYTES)),
        )
        .route("/v1/stems/{id}", delete(stems::cancel))
        .route("/v1/stems/{id}/status", get(stems::status))
        .route("/v1/stems/{id}/inst.opus", get(stems::inst))
        .route("/v1/stems/{id}/vocals.opus", get(stems::vocals))
        .route_layer(axum::middleware::from_fn_with_state(sh.clone(), auth::guard))
        .layer(axum::Extension(closing))
        .with_state(sh)
}

/// The address to listen on: `ip:port` (`[ip]:port` for IPv6).
pub(crate) fn listen_addr(ip: &str, port: u16) -> String {
    if ip.contains(':') && !ip.starts_with('[') { format!("[{ip}]:{port}") } else { format!("{ip}:{port}") }
}

/// Why the server cannot listen, in words for the settings row (the app's
/// UI locale: the row is drawn in it).
pub(crate) fn bind_error(e: &std::io::Error, ip: &str, port: u16) -> String {
    bind_error_in(nikgob_core::i18n::locale(), e, ip, port)
}

pub(crate) fn bind_error_in(loc: nikgob_core::i18n::Locale, e: &std::io::Error, ip: &str, port: u16) -> String {
    use nikgob_core::i18n::ErrorStrings;
    match e.kind() {
        std::io::ErrorKind::AddrInUse => ErrorStrings::api_port_busy_in(loc, port),
        std::io::ErrorKind::AddrNotAvailable => ErrorStrings::api_no_address_in(loc, ip),
        std::io::ErrorKind::PermissionDenied => ErrorStrings::api_port_denied_in(loc, port),
        _ => ErrorStrings::api_port_failed_in(loc, port, &e.to_string()),
    }
}

/// Platform callback invoked with the active non-loopback local TCP port right
/// after the API server binds or when the host asks to rebind sockets (e.g.
/// Android binding the LAN API listener directly to physical Wi-Fi while a VPN
/// is active).
pub type SocketBinder = Arc<dyn Fn(&[u16]) + Send + Sync>;

static SOCKET_BINDER: std::sync::Mutex<Option<SocketBinder>> = std::sync::Mutex::new(None);
static ACTIVE_LAN_PORT: std::sync::Mutex<Option<u16>> = std::sync::Mutex::new(None);

/// Registers a platform socket binder and invokes it immediately if a
/// non-loopback API listener is already open.
pub fn set_socket_binder(binder: SocketBinder) {
    *SOCKET_BINDER.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(binder);
    rebind_sockets();
}

/// Re-invokes the registered socket binder on the currently open non-loopback
/// API listening port, if any.
pub fn rebind_sockets() {
    let binder = SOCKET_BINDER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let port = *ACTIVE_LAN_PORT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let (Some(f), Some(p)) = (binder, port) {
        f(&[p]);
    }
}

fn record_bound_port(port: Option<u16>) {
    *ACTIVE_LAN_PORT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = port;
    rebind_sockets();
}

/// A listening server.
struct Server {
    addr: String,
    local: std::net::SocketAddr,
    closing: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl Server {
    async fn bind(addr: &str, sh: Arc<Shared>) -> std::io::Result<Self> {
        let listener = tokio::net::TcpListener::bind(addr).await?;
        let local = listener.local_addr()?;
        record_bound_port((!local.ip().is_loopback()).then_some(local.port()));
        let (closing, closed) = watch::channel(false);
        let app = router(sh, Closing(closed.clone()));
        let mut stop = closed;
        let task = tokio::spawn(async move {
            let shutdown = async move {
                let _ = stop.wait_for(|c| *c).await;
            };
            // The peer's address goes with each request: pairing answers
            // only this computer.
            let app = app.into_make_service_with_connect_info::<std::net::SocketAddr>();
            if let Err(e) = axum::serve(listener, app).with_graceful_shutdown(shutdown).await {
                log::warn!("api: the server stopped: {e}");
            }
        });
        Ok(Self { addr: addr.to_owned(), local, closing, task })
    }

    async fn stop(self) {
        record_bound_port(None);
        let _ = self.closing.send(true);
        let mut task = self.task;
        if tokio::time::timeout(STOP_WAIT, &mut task).await.is_err() {
            log::warn!("api: the server did not stop in time");
            task.abort();
        }
    }
}

/// Keeps the server as the settings say, until `stop`.
async fn supervise(sh: Arc<Shared>, mut stop: oneshot::Receiver<()>) {
    let mut changes = sh.wake.subscribe();
    let mut running: Option<Server> = None;
    let mut reported: Option<(Option<String>, Option<String>)> = None;
    // The address that could not be had, and when to try it again (a fixed
    // time: other wakes do not put it off).
    let mut failed: Option<(String, tokio::time::Instant)> = None;
    let mut prune_tick = tokio::time::interval_at(tokio::time::Instant::now() + COVER_RESOLVER_TTL, COVER_RESOLVER_TTL);
    prune_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let report = |reported: &mut Option<(Option<String>, Option<String>)>, listening: Option<String>, error: Option<String>| {
        let now = (listening, error);
        if reported.as_ref() != Some(&now) {
            sh.rt.send(Command::ApiStatus { listening: now.0.clone(), error: now.1.clone() });
            *reported = Some(now);
        }
    };
    loop {
        let (want, ip, port) = {
            let st = sh.rt.state();
            sh.tokens.refresh(&st.api.tokens);
            let ip = st.api.bind_ip();
            (st.api.enabled.then(|| listen_addr(&ip, st.api.port)), ip, st.api.port)
        };
        if want.as_deref() != running.as_ref().map(|s| s.addr.as_str()) {
            if let Some(s) = running.take() {
                s.stop().await;
                sh.pairs.clear();
                sh.approvals.clear();
                log::info!("api: stopped");
            }
            match &want {
                Some(addr) => {
                    let due = failed.as_ref().is_none_or(|(a, at)| a != addr || tokio::time::Instant::now() >= *at);
                    if due {
                        match Server::bind(addr, sh.clone()).await {
                            Ok(s) => {
                                log::info!("api: listening on {}", s.local);
                                report(&mut reported, Some(s.local.to_string()), None);
                                running = Some(s);
                                failed = None;
                            }
                            Err(e) => {
                                log::warn!("api: cannot listen on {addr}: {e}");
                                report(&mut reported, None, Some(bind_error(&e, &ip, port)));
                                failed = Some((addr.clone(), tokio::time::Instant::now() + RETRY));
                            }
                        }
                    }
                }
                None => {
                    report(&mut reported, None, None);
                    failed = None;
                }
            }
        }
        tokio::select! {
            _ = &mut stop => break,
            r = changes.changed() => {
                if r.is_err() {
                    break;
                }
            }
            () = tokio::time::sleep_until(failed.as_ref().map_or_else(tokio::time::Instant::now, |(_, at)| *at)), if failed.is_some() => {}
            _ = prune_tick.tick() => {
                sh.prune_idle_caches();
            }
        }
    }
    if let Some(s) = running.take() {
        s.stop().await;
    }
    sh.pairs.clear();
    sh.approvals.clear();
    report(&mut reported, None, None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        assert_eq!(listen_addr("127.0.0.1", 47210), "127.0.0.1:47210");
        assert_eq!(listen_addr("::1", 47210), "[::1]:47210");
        assert_eq!(listen_addr("[::1]", 1), "[::1]:1");
        let busy = std::io::Error::from(std::io::ErrorKind::AddrInUse);
        assert_eq!(bind_error_in(nikgob_core::i18n::Locale::Ru, &busy, "127.0.0.1", 47210), "Порт 47210 занят");
        assert_eq!(bind_error_in(nikgob_core::i18n::Locale::En, &busy, "127.0.0.1", 47210), "Port 47210 is already in use");
        let none = std::io::Error::from(std::io::ErrorKind::AddrNotAvailable);
        assert_eq!(bind_error_in(nikgob_core::i18n::Locale::Ru, &none, "192.168.0.157", 47210), "У компьютера нет адреса 192.168.0.157");
        assert_eq!(
            bind_error_in(nikgob_core::i18n::Locale::En, &none, "192.168.0.157", 47210),
            "This computer does not have the address 192.168.0.157",
        );
    }

    /// A paired device's request in this process: its caller's rights
    /// count as a token's would, and nothing without a caller gets in.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_in_process_caller_has_its_rights() {
        use axum::body::Body;
        use nikgob_view::{ApiActor, ApiPreset};
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: library.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let ctx = ApiContext { runtime: rt.handle(), library, wake: Wake::new(), media_roots: Vec::new() };
        let local = LocalApi::new(Arc::new(Shared::new(ctx)));
        let caller = |preset| Caller { token_id: "mesh:abc".into(), name: "Pi".into(), preset, actor: ApiActor::Owner };
        let get = || axum::http::Request::get("/v1/state").body(Body::empty()).unwrap();
        let r = local.call(caller(ApiPreset::Full), get()).await;
        assert_eq!(r.status(), axum::http::StatusCode::OK);
        let pause = || axum::http::Request::post("/v1/player/pause").body(Body::empty()).unwrap();
        let r = local.call(caller(ApiPreset::Read), pause()).await;
        assert_eq!(r.status(), axum::http::StatusCode::FORBIDDEN);
        // Straight to the router, as from the network: no token, no entry.
        let r = tower::ServiceExt::oneshot(local.router.clone(), get()).await.unwrap();
        assert_eq!(r.status(), axum::http::StatusCode::UNAUTHORIZED);
        drop(rt);
    }

    /// `/install/` answers only to the key the mesh's check takes, and only
    /// with this version's builds; the script carries the key, not the
    /// ticket.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_install_script_wants_the_invite() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: library.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let h = rt.handle();
        let ctx = ApiContext { runtime: h.clone(), library, wake: Wake::new(), media_roots: Vec::new() };
        let local = LocalApi::new(Arc::new(Shared::new(ctx)));
        let ask = |path: &str| Request::get(path).header("host", "192.168.0.10:47210").body(Body::empty()).unwrap();
        let key = nikgob_core::releases::download_key("nkm1abc");
        let script = format!("/install/nikgobd.sh?k={key}");
        set_install_check(None);
        let r = tower::ServiceExt::oneshot(local.router.clone(), ask(&script)).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "no mesh, no invite");
        let want = key.clone();
        set_install_check(Some(Arc::new(move |k: &str| nikgob_core::releases::same_secret(k.as_bytes(), want.as_bytes()))));
        let other = format!("/install/nikgobd.sh?k={}", nikgob_core::releases::download_key("nkm1abd"));
        let r = tower::ServiceExt::oneshot(local.router.clone(), ask(&other)).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "another invite's key");
        let r = tower::ServiceExt::oneshot(local.router.clone(), ask("/install/nikgobd.sh?t=nkm1abc")).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "the ticket opens nothing");
        let r = tower::ServiceExt::oneshot(local.router.clone(), ask(&script)).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let body = axum::body::to_bytes(r.into_body(), usize::MAX).await.unwrap();
        let text = String::from_utf8(body.to_vec()).unwrap();
        assert!(text.contains("base='http://192.168.0.10:47210'"), "{text}");
        assert!(text.contains(&format!("key='{key}'")), "{text}");
        assert!(!text.contains("nkm1abc"), "{text}");
        let old = ask(&format!("/install/nikgobd-0.0.0-linux-aarch64.tar.gz?k={key}"));
        let r = tower::ServiceExt::oneshot(local.router.clone(), old).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "not this version");
        let r = tower::ServiceExt::oneshot(local.router.clone(), ask(&format!("/install/settings.toml?k={key}"))).await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        set_install_check(None);
        drop(rt);
    }

    /// Two servers cannot share a port: the second says so.
    #[tokio::test]
    async fn a_taken_port_is_an_error() {
        let first = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = first.local_addr().unwrap().port();
        let second = tokio::net::TcpListener::bind(listen_addr("127.0.0.1", port)).await;
        let e = second.err().expect("the port is taken");
        assert_eq!(
            bind_error(&e, "127.0.0.1", port),
            nikgob_core::i18n::ErrorStrings::api_port_busy_in(nikgob_core::i18n::locale(), port),
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn lan_cors_allows_lan_and_blocks_null_and_public_origin() {
        use axum::body::Body;
        use axum::http::{Method, Request, StatusCode, header};
        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: library.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let ctx = ApiContext { runtime: rt.handle(), library, wake: Wake::new(), media_roots: Vec::new() };
        let local = LocalApi::new(Arc::new(Shared::new(ctx)));

        // Opaque `Origin: null` (e.g. sandboxed iframe on an untrusted website) gets no CORS allow header.
        let req = Request::builder()
            .method(Method::OPTIONS)
            .uri("/v1/state")
            .header(header::ORIGIN, "null")
            .body(Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(local.router.clone(), req).await.unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert!(res.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

        // RFC-1918 LAN origin gets reflected.
        let req = Request::builder()
            .method(Method::OPTIONS)
            .uri("/v1/tracks")
            .header(header::ORIGIN, "http://192.168.1.42:8080")
            .body(Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(local.router.clone(), req).await.unwrap();
        assert_eq!(res.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            res.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).and_then(|v| v.to_str().ok()),
            Some("http://192.168.1.42:8080")
        );

        // Public web origin gets no CORS allow header.
        let req = Request::builder()
            .method(Method::OPTIONS)
            .uri("/v1/state")
            .header(header::ORIGIN, "https://evil.example")
            .body(Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(local.router.clone(), req).await.unwrap();
        assert!(res.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());

        // Malformed origin tricks (userinfo, trailing host after `]`, path) are rejected,
        // while Tailscale CGNAT, IPv6 link-local/mapped, and `.local` LAN origins are allowed.
        assert!(!allowed_lan_origin("http://localhost:80@evil.example"));
        assert!(!allowed_lan_origin("http://[::1]evil.example"));
        assert!(!allowed_lan_origin("http://localhost/path"));
        assert!(!allowed_lan_origin("null"));
        assert!(allowed_lan_origin("http://100.80.1.2:8080"));
        assert!(allowed_lan_origin("http://[fe80::1]:8080"));
        assert!(allowed_lan_origin("http://[::ffff:192.168.1.5]:8080"));
        assert!(allowed_lan_origin("http://raspberrypi.local:8080"));

        // Unauthenticated routes (`/openapi.json`, `/docs`, `/install/*`) must
        // never reflect `Access-Control-Allow-Origin` for `Origin: null` or LAN origins.
        for uri in ["/openapi.json", "/docs", "/install/nikgobd.sh"] {
            for origin in ["null", "http://192.168.1.42:8080", "http://127.0.0.1:8080"] {
                for method in [Method::GET, Method::OPTIONS] {
                    let req = Request::builder()
                        .method(method)
                        .uri(uri)
                        .header(header::HOST, "127.0.0.1:47210")
                        .header(header::ORIGIN, origin)
                        .body(Body::empty())
                        .unwrap();
                    let res = tower::ServiceExt::oneshot(local.router.clone(), req).await.unwrap();
                    assert!(
                        res.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none(),
                        "{uri} must never emit ACAO for Origin={origin}"
                    );
                }
            }
        }

        // Media endpoint response carries `Cache-Control: private, no-store` even on LAN origin.
        let req = Request::builder()
            .method(Method::GET)
            .uri("/v1/media/1")
            .header(header::ORIGIN, "http://127.0.0.1:8443")
            .body(Body::empty())
            .unwrap();
        let res = tower::ServiceExt::oneshot(local.router.clone(), req).await.unwrap();
        assert_eq!(
            res.headers().get(header::CACHE_CONTROL).and_then(|v| v.to_str().ok()),
            Some("private, no-store")
        );
        assert_eq!(
            res.headers().get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()),
            Some("nosniff")
        );
        drop(rt);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn host_guard_blocks_dns_rebinding_and_restricts_docs_to_loopback() {
        use axum::body::Body;
        use axum::extract::ConnectInfo;
        use axum::http::{Request, StatusCode, header};
        use std::net::SocketAddr;

        assert!(allowed_api_host("localhost:47210", ""));
        assert!(allowed_api_host("127.0.0.1:47210", ""));
        assert!(allowed_api_host("[::1]:47210", ""));
        assert!(allowed_api_host("192.168.1.50:47210", ""));
        assert!(allowed_api_host("100.80.1.2:47210", ""));
        assert!(allowed_api_host("[fd7a:115c:a1e0::1]:47210", ""));
        assert!(allowed_api_host("raspberrypi.local:47210", ""));
        assert!(allowed_api_host("RaspberryPi.LOCAL.", ""));
        assert!(allowed_api_host("nas.lan:47210", ""));
        assert!(allowed_api_host("stereo.home:47210", ""));
        assert!(allowed_api_host("music.home.arpa:47210", ""));
        assert!(allowed_api_host("music.custom.example:47210", "music.custom.example"));
        assert!(!allowed_api_host("music.custom.example:47210", ""));
        assert!(!allowed_api_host(".local:47210", ""));
        assert!(!allowed_api_host("local:47210", ""));
        assert!(!allowed_api_host("home.arpa:47210", ""));
        assert!(!allowed_api_host("bad..local:47210", ""));
        assert!(!allowed_api_host("-bad.local:47210", ""));
        assert!(!allowed_api_host("foo.local..:47210", ""));
        assert!(!allowed_api_host("[raspberrypi.local]:47210", ""));
        assert!(!allowed_api_host("pi.local.evil.example:47210", ""));
        assert!(!allowed_api_host("evil.example:47210", ""));
        assert!(!allowed_api_host("rebind.attacker.tld", ""));
        assert!(!allowed_api_host("8.8.8.8:47210", ""));

        let tmp = tempfile::tempdir().unwrap();
        let library = Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: library.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let ctx = ApiContext { runtime: rt.handle(), library, wake: Wake::new(), media_roots: Vec::new() };
        let sh = Arc::new(Shared::new(ctx));
        assert!(!sh.token_works("mesh:forged"), "colon token_id must never bypass token_works");
        let local = LocalApi::new(sh);

        // DNS rebinding Host on /v1/state, /mcp, /openapi.json -> 403.
        for uri in ["/v1/state", "/mcp", "/docs", "/openapi.json"] {
            let mut req = Request::get(uri).header(header::HOST, "evil.example:47210").body(Body::empty()).unwrap();
            req.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55_000))));
            let res = tower::ServiceExt::oneshot(local.router.clone(), req).await.unwrap();
            assert_eq!(res.status(), StatusCode::FORBIDDEN, "{uri} with evil Host");
        }

        // /docs and /openapi.json reject LAN peer, LAN IP Host, and `.local` Host, allow loopback.
        for uri in ["/docs", "/openapi.json"] {
            let mut lan = Request::get(uri).header(header::HOST, "192.168.1.10:47210").body(Body::empty()).unwrap();
            lan.extensions_mut().insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 50], 55_000))));
            assert_eq!(tower::ServiceExt::oneshot(local.router.clone(), lan).await.unwrap().status(), StatusCode::FORBIDDEN);

            let mut mdns = Request::get(uri).header(header::HOST, "raspberrypi.local:47210").body(Body::empty()).unwrap();
            mdns.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55_000))));
            assert_eq!(tower::ServiceExt::oneshot(local.router.clone(), mdns).await.unwrap().status(), StatusCode::FORBIDDEN);

            let mut lo = Request::get(uri).header(header::HOST, "127.0.0.1:47210").body(Body::empty()).unwrap();
            lo.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55_000))));
            let res = tower::ServiceExt::oneshot(local.router.clone(), lo).await.unwrap();
            assert!(res.status().is_success() || res.status().is_redirection(), "{uri} on loopback: {}", res.status());
            assert_eq!(res.headers().get(header::X_CONTENT_TYPE_OPTIONS).and_then(|v| v.to_str().ok()), Some("nosniff"));
        }

        // Missing Host on real network peer (ConnectInfo present) -> 403.
        let mut no_host = Request::get("/v1/state").body(Body::empty()).unwrap();
        no_host.extensions_mut().insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55_000))));
        assert_eq!(tower::ServiceExt::oneshot(local.router.clone(), no_host).await.unwrap().status(), StatusCode::FORBIDDEN);

        drop(rt);
    }
}
