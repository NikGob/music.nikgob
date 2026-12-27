//! The API reached over HTTP with a token (the stdio server talks to the
//! running player this way), or with automatic localhost pairing when no
//! static token was supplied.

use std::path::PathBuf;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use serde_json::Value;

use crate::backend::{ApiRequest, ApiResponse, Backend, Method, Unreachable};
use crate::pair::{self, PairOutcome};

/// The longest a request may take: the dry search of the download sources
/// and the lookups on the services are the slow ones.
const TIMEOUT: Duration = Duration::from_secs(90);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);

pub(crate) const ERR_PAIR_DENIED: &str = "Connection denied in music.nikgob";
pub(crate) const ERR_PAIR_EXPIRED: &str = "Approval timed out in music.nikgob";

/// Configuration for automatic localhost pairing when no static `NIKGOB_TOKEN`
/// is set.
#[derive(Clone, Debug)]
pub struct AutoPair {
    /// Explicit client name override (`--client` / `NIKGOB_MCP_CLIENT`).
    /// When `None`, `initialize.clientInfo.name` is used, else `"MCP Client"`.
    pub client_name: Option<String>,
    /// Requested scope sent to `POST /v1/mcp/pair` (`"guest"` by default, `"control"`, or `"owner"`).
    pub requested_scope: String,
    /// Where approved tokens are cached on disk (`None`: session memory only).
    pub store_path: Option<PathBuf>,
    pub poll_interval: Duration,
    pub max_wait: Duration,
}

impl Default for AutoPair {
    fn default() -> Self {
        Self {
            client_name: None,
            requested_scope: "guest".to_owned(),
            store_path: pair::default_store_path(),
            poll_interval: pair::DEFAULT_POLL_INTERVAL,
            max_wait: pair::DEFAULT_MAX_WAIT,
        }
    }
}

struct AuthState {
    token: Option<String>,
    token_scope: Option<String>,
    detected_client: Option<String>,
    pending_force_pair: bool,
    generation: u64,
    last_error: Option<Unreachable>,
}

/// The API at `base` (`http://127.0.0.1:47210`) with a static `token` or
/// automatic localhost pairing.
pub struct HttpBackend {
    client: reqwest::Client,
    base: String,
    auto_pair: Option<AutoPair>,
    auth: StdMutex<AuthState>,
    pair_lock: tokio::sync::Mutex<()>,
}

impl HttpBackend {
    fn build_client() -> Result<reqwest::Client, String> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT)
            // The player is on this computer or the home network: never
            // through a proxy the system may name.
            .no_proxy()
            .build()
            .map_err(|e| e.to_string())
    }

    pub fn new(base: &str, token: &str) -> Result<Self, String> {
        Ok(Self {
            client: Self::build_client()?,
            base: base.trim_end_matches('/').to_owned(),
            auto_pair: None,
            auth: StdMutex::new(AuthState {
                token: Some(token.to_owned()),
                token_scope: None,
                detected_client: None,
                pending_force_pair: false,
                generation: 0,
                last_error: None,
            }),
            pair_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Creates a backend that loads a cached token or runs the interactive
    /// `POST /v1/mcp/pair` approval flow automatically.
    pub fn with_auto_pair(base: &str, opts: AutoPair) -> Result<Self, String> {
        Ok(Self {
            client: Self::build_client()?,
            base: base.trim_end_matches('/').to_owned(),
            auto_pair: Some(opts),
            auth: StdMutex::new(AuthState {
                token: None,
                token_scope: None,
                detected_client: None,
                pending_force_pair: false,
                generation: 0,
                last_error: None,
            }),
            pair_lock: tokio::sync::Mutex::new(()),
        })
    }

    /// Runs interactive pairing right away (used by `--pair` when `--client` is known),
    /// ignoring any cached token and persisting the new one if a store path is configured.
    pub async fn pair_now(&self) -> Result<String, Unreachable> {
        self.resolve_token(true, None).await.map(|(tok, _)| tok)
    }

    /// Defers forced `--pair` until the first API call so MCP `initialize` can
    /// supply `clientInfo.name` before the approval dialog and cache key are chosen.
    pub fn defer_force_pair(&self) {
        let mut st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.pending_force_pair = true;
        st.token = None;
        st.token_scope = None;
    }

    fn effective_client_name(&self) -> String {
        let explicit = self.auto_pair.as_ref().and_then(|o| o.client_name.as_deref());
        let detected = self
            .auth
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .detected_client
            .clone();
        let raw = explicit.or(detected.as_deref()).unwrap_or(pair::DEFAULT_CLIENT_NAME);
        pair::sanitize_client_name(raw)
    }

    async fn resolve_token(&self, force_pair: bool, prior_gen: Option<u64>) -> Result<(String, u64), Unreachable> {
        let seen_gen = {
            let st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let force = force_pair || st.pending_force_pair;
            if !force {
                if let Some(t) = &st.token {
                    return Ok((t.clone(), st.generation));
                }
                if let Some(prior) = prior_gen
                    && st.generation != prior
                    && let Some(err) = &st.last_error
                {
                    return Err(err.clone());
                }
            }
            prior_gen.unwrap_or(st.generation)
        };
        let Some(opts) = &self.auto_pair else {
            return Err(Unreachable::Other("NIKGOB_TOKEN is not set".to_owned()));
        };

        let _guard = self.pair_lock.lock().await;
        let effective_force = {
            let st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let force = force_pair || st.pending_force_pair;
            if !force
                && let Some(t) = &st.token
            {
                return Ok((t.clone(), st.generation));
            }
            if st.generation != seen_gen {
                if let Some(t) = &st.token {
                    return Ok((t.clone(), st.generation));
                }
                if let Some(err) = &st.last_error {
                    return Err(err.clone());
                }
            }
            force
        };

        let client_name = self.effective_client_name();
        let req_scope = pair::parse_scope(&opts.requested_scope).unwrap_or("guest");
        if !effective_force
            && let Some(path) = &opts.store_path
            && let Some(saved) = pair::load_saved_token(path, &self.base, &client_name, req_scope)
        {
            let mut st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            st.token = Some(saved.clone());
            st.token_scope = Some(req_scope.to_owned());
            st.last_error = None;
            st.generation = st.generation.wrapping_add(1);
            return Ok((saved, st.generation));
        }

        let outcome = pair::pair_interactive(
            &self.client,
            &self.base,
            &client_name,
            req_scope,
            opts.poll_interval,
            opts.max_wait,
        )
        .await;

        let result = match outcome {
            Ok(PairOutcome::Approved { token, scope }) => {
                let granted_scope = pair::parse_scope(&scope).unwrap_or(req_scope).to_owned();
                if let Some(path) = &opts.store_path
                    && let Err(e) = pair::save_token(path, &self.base, &client_name, &token, &granted_scope)
                {
                    log::warn!("mcp: could not save paired token: {e}");
                }
                Ok((token, granted_scope))
            }
            Ok(PairOutcome::Denied) => Err(Unreachable::Other(ERR_PAIR_DENIED.to_owned())),
            Ok(PairOutcome::Expired) => Err(Unreachable::Other(ERR_PAIR_EXPIRED.to_owned())),
            Err(e) => Err(e),
        };

        let mut st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        st.generation = st.generation.wrapping_add(1);
        let auth_gen = st.generation;
        match result {
            Ok((tok, granted_scope)) => {
                st.token = Some(tok.clone());
                st.token_scope = Some(granted_scope);
                st.pending_force_pair = false;
                st.last_error = None;
                Ok((tok, auth_gen))
            }
            Err(e) => {
                st.token = None;
                st.token_scope = None;
                st.last_error = Some(e.clone());
                Err(e)
            }
        }
    }

    /// Removes `rejected` if it is still the active credential. Returns `true`
    /// when `rejected` was still active (caller should force a fresh pairing),
    /// or `false` when a newer credential (or another 401 handler) already
    /// replaced it.
    fn invalidate_token(&self, rejected: &str) -> bool {
        let mut removed_scope = None;
        let was_current = {
            let mut st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.token.as_deref() == Some(rejected) {
                st.token = None;
                removed_scope = st.token_scope.take();
                true
            } else {
                false
            }
        };
        if was_current
            && let Some(opts) = &self.auto_pair
            && let Some(path) = &opts.store_path
        {
            let client_name = self.effective_client_name();
            let scope = removed_scope
                .as_deref()
                .or_else(|| pair::parse_scope(&opts.requested_scope))
                .unwrap_or("guest");
            pair::remove_saved_token(path, &self.base, &client_name, scope);
        }
        was_current
    }

    async fn send(&self, request: &ApiRequest, token: &str) -> Result<ApiResponse, Unreachable> {
        let url = format!("{}{}", self.base, request.path);
        let mut rb = self
            .client
            .request(method(request.method), url)
            .header("Authorization", format!("Bearer {token}"));
        if let Some(body) = &request.body {
            rb = rb
                .header("Content-Type", "application/json")
                .body(serde_json::to_vec(body).unwrap_or_default());
        }
        let resp = rb.send().await.map_err(|e| {
            if e.is_connect() {
                Unreachable::NotRunning
            } else if e.is_timeout() {
                Unreachable::Other("no answer in time".to_owned())
            } else {
                Unreachable::Other(e.to_string())
            }
        })?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| Unreachable::Other(e.to_string()))?;
        let body = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
        Ok(ApiResponse { status, body })
    }
}

fn method(m: Method) -> reqwest::Method {
    match m {
        Method::Get => reqwest::Method::GET,
        Method::Post => reqwest::Method::POST,
        Method::Put => reqwest::Method::PUT,
        Method::Delete => reqwest::Method::DELETE,
    }
}

impl Backend for HttpBackend {
    async fn call(&self, request: ApiRequest) -> Result<ApiResponse, Unreachable> {
        if self.auto_pair.is_none() {
            let token = self
                .auth
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .token
                .clone()
                .unwrap_or_default();
            return self.send(&request, &token).await;
        }
        let (token, token_gen) = self.resolve_token(false, None).await?;
        let resp = self.send(&request, &token).await?;
        if resp.status == 401 {
            let was_current = self.invalidate_token(&token);
            let (fresh, _) = self.resolve_token(was_current, Some(token_gen)).await?;
            return self.send(&request, &fresh).await;
        }
        Ok(resp)
    }

    fn note_client(&self, name: &str) {
        if let Some(opts) = &self.auto_pair
            && opts.client_name.is_none()
        {
            let clean = pair::sanitize_client_name(name);
            let mut st = self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if st.token.is_none() {
                st.detected_client = Some(clean);
            }
        }
    }

    fn auth_generation(&self) -> u64 {
        self.auth.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;

    fn read_http(stream: &mut std::net::TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 2048];
        let mut header_end = None;
        let mut content_len = 0usize;
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while std::time::Instant::now() < deadline {
            let Ok(n) = stream.read(&mut buf) else { break };
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if header_end.is_none()
                && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
            {
                header_end = Some(pos + 4);
                let head = String::from_utf8_lossy(&raw[..pos]);
                for line in head.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("content-length")
                    {
                        content_len = v.trim().parse().unwrap_or(0);
                    }
                }
            }
            if let Some(end) = header_end
                && raw.len() >= end + content_len
            {
                break;
            }
        }
        String::from_utf8_lossy(&raw).into_owned()
    }

    fn spawn(responses: Vec<(u16, String)>) -> (String, Arc<StdMutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(StdMutex::new(Vec::new()));
        let bg = seen.clone();
        let handle = std::thread::spawn(move || {
            for (code, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let req = read_http(&mut stream);
                bg.lock().unwrap().push(req);
                let reply = format!(
                    "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://{addr}"), seen, handle)
    }

    /// Auto-pair uses the client name from `initialize`, saves the token,
    /// and re-pairs automatically if a saved token is later revoked (401).
    #[tokio::test]
    async fn auto_pair_uses_client_name_and_recovers_from_revoked_token() {
        let dir = std::env::temp_dir().join(format!(
            "nikgob-mcp-http-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let store = dir.join("mcp-tokens.json");
        let stale = nikgob_core::api_token::generate().unwrap();
        let fresh = nikgob_core::api_token::generate().unwrap();

        let (base, seen, handle) = spawn(vec![
            // 1. Stale saved token gets 401.
            (401, serde_json::json!({"error": "unauthorized"}).to_string()),
            // 2. Auto-pair POST /v1/mcp/pair.
            (200, serde_json::json!({"request_id": "p1", "pickup_secret": "sec", "expires_in_s": 60}).to_string()),
            // 3. Poll returns approved fresh token.
            (200, serde_json::json!({"status": "approved", "token": fresh, "scope": "owner"}).to_string()),
            // 4. Retried API call succeeds with fresh token.
            (200, serde_json::json!({"status": "playing"}).to_string()),
        ]);

        pair::save_token(&store, &base, "Claude Desktop", &stale, "owner").unwrap();

        let backend = HttpBackend::with_auto_pair(
            &base,
            AutoPair {
                client_name: None,
                requested_scope: "owner".into(),
                store_path: Some(store.clone()),
                poll_interval: Duration::from_millis(10),
                max_wait: Duration::from_secs(5),
            },
        )
        .unwrap();
        backend.note_client("Claude Desktop");

        let resp = backend.call(ApiRequest::get("/v1/state")).await.unwrap();
        handle.join().unwrap();
        assert_eq!(resp.status, 200);
        assert_eq!(resp.body["status"], "playing");
        assert!(backend.auth_generation() >= 2);
        assert_eq!(pair::load_saved_token(&store, &base, "Claude Desktop", "owner").as_deref(), Some(fresh.as_str()));

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert!(reqs[0].contains(&format!("Bearer {stale}")));
        assert!(reqs[1].contains("Claude Desktop"));
        assert!(reqs[3].contains(&format!("Bearer {fresh}")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn guest_default_never_reuses_cached_owner_token() {
        let dir = std::env::temp_dir().join(format!(
            "nikgob-mcp-http-scope-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let store = dir.join("mcp-tokens.json");
        let owner_tok = nikgob_core::api_token::generate().unwrap();
        let guest_tok = nikgob_core::api_token::generate().unwrap();

        let (base, seen, handle) = spawn(vec![
            (200, serde_json::json!({"request_id": "g1", "pickup_secret": "sec", "expires_in_s": 60}).to_string()),
            (200, serde_json::json!({"status": "approved", "token": guest_tok, "scope": "guest"}).to_string()),
            (200, serde_json::json!({"status": "paused"}).to_string()),
        ]);

        pair::save_token(&store, &base, "Claude Desktop", &owner_tok, "owner").unwrap();

        let backend = HttpBackend::with_auto_pair(
            &base,
            AutoPair {
                store_path: Some(store.clone()),
                poll_interval: Duration::from_millis(10),
                max_wait: Duration::from_secs(5),
                ..AutoPair::default()
            },
        )
        .unwrap();
        assert_eq!(AutoPair::default().requested_scope, "guest");
        backend.note_client("Claude Desktop");

        let resp = backend.call(ApiRequest::get("/v1/state")).await.unwrap();
        handle.join().unwrap();
        assert_eq!(resp.status, 200);
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].starts_with("POST /v1/mcp/pair "));
        assert!(reqs[0].contains("\"requested_scope\":\"guest\""), "{}", reqs[0]);
        assert!(reqs[2].contains(&format!("Bearer {guest_tok}")));
        assert!(!reqs[2].contains(&owner_tok), "must never send cached owner token for guest request");
        assert_eq!(pair::load_saved_token(&store, &base, "Claude Desktop", "owner").as_deref(), Some(owner_tok.as_str()));
        assert_eq!(pair::load_saved_token(&store, &base, "Claude Desktop", "guest").as_deref(), Some(guest_tok.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn concurrent_stale_401_triggers_only_one_re_pair_prompt() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        let dir = std::env::temp_dir().join(format!(
            "nikgob-mcp-http-401-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let store = dir.join("mcp-tokens.json");
        let stale = nikgob_core::api_token::generate().unwrap();
        let fresh = nikgob_core::api_token::generate().unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let base = format!("http://{addr}");

        pair::save_token(&store, &base, "Claude Desktop", &stale, "guest").unwrap();

        let stop = Arc::new(AtomicBool::new(false));
        let pair_posts = Arc::new(AtomicUsize::new(0));
        let stale_hits = Arc::new(AtomicUsize::new(0));
        let stale_barrier = Arc::new(std::sync::Barrier::new(2));

        let stop_bg = Arc::clone(&stop);
        let pair_posts_bg = Arc::clone(&pair_posts);
        let stale_hits_bg = Arc::clone(&stale_hits);
        let stale_barrier_bg = Arc::clone(&stale_barrier);
        let stale_bg = stale.clone();
        let fresh_bg = fresh.clone();

        let server = std::thread::spawn(move || {
            let mut workers = Vec::new();
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while !stop_bg.load(Ordering::Acquire) && std::time::Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_nonblocking(false);
                        let pair_posts = Arc::clone(&pair_posts_bg);
                        let stale_hits = Arc::clone(&stale_hits_bg);
                        let stale_barrier = Arc::clone(&stale_barrier_bg);
                        let stale = stale_bg.clone();
                        let fresh = fresh_bg.clone();
                        workers.push(std::thread::spawn(move || {
                            let req = read_http(&mut stream);
                            let (code, body) = if req.starts_with("POST /v1/mcp/pair ") {
                                pair_posts.fetch_add(1, Ordering::AcqRel);
                                (200, serde_json::json!({"request_id": "p1", "pickup_secret": "sec", "expires_in_s": 60}).to_string())
                            } else if req.starts_with("GET /v1/mcp/pair/p1 ") {
                                (200, serde_json::json!({"status": "approved", "token": fresh, "scope": "guest"}).to_string())
                            } else if req.contains(&format!("Bearer {stale}")) {
                                if stale_hits.fetch_add(1, Ordering::AcqRel) < 2 {
                                    stale_barrier.wait();
                                }
                                (401, serde_json::json!({"error": "unauthorized"}).to_string())
                            } else if req.contains(&format!("Bearer {fresh}")) {
                                (200, serde_json::json!({"status": "playing"}).to_string())
                            } else {
                                (400, serde_json::json!({"error": "unexpected"}).to_string())
                            };
                            let reply = format!(
                                "HTTP/1.1 {code} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            );
                            let _ = stream.write_all(reply.as_bytes());
                            let _ = stream.flush();
                        }));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
            for w in workers {
                let _ = w.join();
            }
        });

        let backend = Arc::new(
            HttpBackend::with_auto_pair(
                &base,
                AutoPair {
                    client_name: Some("Claude Desktop".into()),
                    requested_scope: "guest".into(),
                    store_path: Some(store.clone()),
                    poll_interval: Duration::from_millis(10),
                    max_wait: Duration::from_secs(5),
                },
            )
            .unwrap(),
        );

        let (r1, r2) = tokio::join!(
            backend.call(ApiRequest::get("/v1/state")),
            backend.call(ApiRequest::get("/v1/state")),
        );
        stop.store(true, Ordering::Release);
        server.join().unwrap();

        assert_eq!(r1.unwrap().status, 200);
        assert_eq!(r2.unwrap().status, 200);
        assert_eq!(pair_posts.load(Ordering::Acquire), 1, "concurrent stale 401s must trigger at most one pairing prompt");
        assert!(!backend.invalidate_token(&stale), "stale token is no longer current");
        assert_eq!(pair::load_saved_token(&store, &base, "Claude Desktop", "guest").as_deref(), Some(fresh.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn deferred_force_pair_waits_for_initialize_client_name_and_ignores_cache() {
        let dir = std::env::temp_dir().join(format!(
            "nikgob-mcp-http-defer-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let store = dir.join("mcp-tokens.json");
        let cached = nikgob_core::api_token::generate().unwrap();
        let fresh = nikgob_core::api_token::generate().unwrap();

        let (base, seen, handle) = spawn(vec![
            (200, serde_json::json!({"request_id": "d1", "pickup_secret": "sec", "expires_in_s": 60}).to_string()),
            (200, serde_json::json!({"status": "approved", "token": fresh, "scope": "guest"}).to_string()),
            (200, serde_json::json!({"status": "playing"}).to_string()),
            (200, serde_json::json!({"status": "playing"}).to_string()),
        ]);

        pair::save_token(&store, &base, "Cursor", &cached, "guest").unwrap();

        let backend = HttpBackend::with_auto_pair(
            &base,
            AutoPair {
                client_name: None,
                requested_scope: "guest".into(),
                store_path: Some(store.clone()),
                poll_interval: Duration::from_millis(10),
                max_wait: Duration::from_secs(5),
            },
        )
        .unwrap();
        backend.defer_force_pair();
        backend.note_client("Cursor");

        assert_eq!(backend.call(ApiRequest::get("/v1/state")).await.unwrap().status, 200);
        assert_eq!(backend.call(ApiRequest::get("/v1/state")).await.unwrap().status, 200);
        handle.join().unwrap();

        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 4);
        assert!(reqs[0].starts_with("POST /v1/mcp/pair "));
        assert!(reqs[0].contains("\"client_name\":\"Cursor\""), "must use clientInfo.name from initialize: {}", reqs[0]);
        assert!(reqs[2].contains(&format!("Bearer {fresh}")));
        assert!(reqs[3].contains(&format!("Bearer {fresh}")));
        assert_eq!(pair::load_saved_token(&store, &base, "Cursor", "guest").as_deref(), Some(fresh.as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
