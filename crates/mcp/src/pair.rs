//! Interactive localhost pairing for `nikgob mcp`: asks the running player
//! (`POST /v1/mcp/pair`), polls `GET /v1/mcp/pair/{id}` with `X-Pair-Secret`
//! until the user allows or denies it, and caches the approved token per
//! `(url, client_name, scope)` in `<config dir>/mcp-tokens.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nikgob_core::api_token;
use nikgob_core::settings::Settings;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::backend::Unreachable;

/// Default name when neither CLI/env nor MCP `initialize.clientInfo.name` names the client.
pub const DEFAULT_CLIENT_NAME: &str = "MCP Client";
/// Default polling cadence while waiting for the player's dialog.
pub const DEFAULT_POLL_INTERVAL: Duration = Duration::from_millis(500);
/// Longest wait for a pairing request (the player's TTL is 60 s; small grace
/// lets the final answer be picked up).
pub const DEFAULT_MAX_WAIT: Duration = Duration::from_secs(65);
/// Longest client name accepted by the pairing API (in characters).
const MAX_CLIENT_NAME: usize = 64;
const PAIR_PATH: &str = "/v1/mcp/pair";
const SECRET_HEADER: &str = "X-Pair-Secret";

/// Where approved stdio MCP tokens are saved beside `settings.toml`.
pub fn default_store_path() -> Option<PathBuf> {
    Settings::default_path().ok().and_then(|p| p.parent().map(|d| d.join("mcp-tokens.json")))
}

fn invisible_format(c: char) -> bool {
    matches!(c, '\u{061C}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}')
}

/// Cleans a client name for display and the pairing API; falls back to
/// [`DEFAULT_CLIENT_NAME`] when nothing usable remains.
pub fn sanitize_client_name(raw: &str) -> String {
    let mut out = String::new();
    let mut space = false;
    for c in raw.chars() {
        if c.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        if c.is_control() || invisible_format(c) {
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(c);
    }
    let out: String = out.chars().take(MAX_CLIENT_NAME).collect();
    let out = out.trim_end();
    if out.is_empty() { DEFAULT_CLIENT_NAME.to_owned() } else { out.to_owned() }
}

/// Normalizes a requested scope (`owner`/`full`, `control`, or `guest`).
pub fn parse_scope(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "owner" | "full" => Some("owner"),
        "control" => Some("control"),
        "guest" => Some("guest"),
        _ => None,
    }
}

/// Outcome of an interactive pairing handshake.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairOutcome {
    Approved { token: String, scope: String },
    Denied,
    Expired,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SavedFile {
    #[serde(default)]
    tokens: BTreeMap<String, SavedEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct SavedEntry {
    token: String,
    #[serde(default)]
    scope: String,
}

static STORE_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn lock_path(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_owned();
    os.push(".lock");
    PathBuf::from(os)
}

/// Serializes read-modify-write transactions on `mcp-tokens.json` across both
/// threads (via `STORE_MUTEX`) and concurrent `nikgob mcp` processes (via an
/// OS advisory lock on `<path>.lock`). Fields drop in declaration order so the
/// OS lock is released before the in-process mutex.
struct StoreLock {
    _file: Option<std::fs::File>,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl StoreLock {
    fn acquire(path: &Path, exclusive: bool, create_dir: bool) -> Result<Self, String> {
        let guard = STORE_MUTEX.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if create_dir
            && let Some(dir) = path.parent()
        {
            std::fs::create_dir_all(dir).map_err(|e| format!("create token dir: {e}"))?;
        }
        let lp = lock_path(path);
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true).write(true).create(true).truncate(false);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        match opts.open(&lp) {
            Ok(file) => {
                let res = if exclusive { file.lock() } else { file.lock_shared() };
                res.map_err(|e| format!("lock token file: {e}"))?;
                Ok(Self { _file: Some(file), _guard: guard })
            }
            Err(_) if !exclusive => Ok(Self { _file: None, _guard: guard }),
            Err(e) => Err(format!("open token lock file: {e}")),
        }
    }
}

fn legacy_store_key(base_url: &str, client_name: &str) -> String {
    format!(
        "{}|{}",
        base_url.trim_end_matches('/').to_ascii_lowercase(),
        sanitize_client_name(client_name).to_ascii_lowercase()
    )
}

fn store_key(base_url: &str, client_name: &str, scope: &str) -> String {
    let scope = parse_scope(scope).unwrap_or("guest");
    format!("{}|{scope}", legacy_store_key(base_url, client_name))
}

/// Reads a previously saved well-formed token for `(base_url, client_name,
/// requested_scope)`. Never returns a token whose recorded scope does not
/// match `requested_scope` (including legacy entries with missing/unknown scope).
pub fn load_saved_token(path: &Path, base_url: &str, client_name: &str, requested_scope: &str) -> Option<String> {
    let want_scope = parse_scope(requested_scope)?;
    if !path.exists() {
        return None;
    }
    let _lock = StoreLock::acquire(path, false, false).ok();
    let text = std::fs::read_to_string(path).ok()?;
    let file: SavedFile = serde_json::from_str(&text).ok()?;
    let check_entry = |entry: &SavedEntry| -> Option<String> {
        let tok = entry.token.trim();
        (api_token::well_formed(tok) && parse_scope(&entry.scope) == Some(want_scope)).then(|| tok.to_owned())
    };
    let key = store_key(base_url, client_name, want_scope);
    if let Some(entry) = file.tokens.get(&key) {
        return check_entry(entry);
    }
    let legacy = legacy_store_key(base_url, client_name);
    file.tokens.get(&legacy).and_then(check_entry)
}

fn write_atomic(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write;
    static SAVES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("create token dir: {e}"))?;
    }
    let n = SAVES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut tmp_os = path.as_os_str().to_owned();
    tmp_os.push(format!(".{}.{n}.tmp", std::process::id()));
    let tmp = PathBuf::from(tmp_os);
    let written = (|| -> std::io::Result<()> {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)?;
        Ok(())
    })();
    if let Err(e) = written {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("save token file: {e}"));
    }
    Ok(())
}

/// Persists an approved token for `(base_url, client_name, scope)` atomically
/// while holding the token-store lock.
pub fn save_token(path: &Path, base_url: &str, client_name: &str, token: &str, scope: &str) -> Result<(), String> {
    let granted_scope = parse_scope(scope).ok_or_else(|| format!("invalid token scope: {scope}"))?;
    let _lock = StoreLock::acquire(path, true, true)?;
    let mut file = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<SavedFile>(&t).ok())
        .unwrap_or_default();
    file.tokens.insert(
        store_key(base_url, client_name, granted_scope),
        SavedEntry { token: token.to_owned(), scope: granted_scope.to_owned() },
    );
    let legacy = legacy_store_key(base_url, client_name);
    if file
        .tokens
        .get(&legacy)
        .is_some_and(|e| parse_scope(&e.scope).is_none_or(|s| s == granted_scope))
    {
        file.tokens.remove(&legacy);
    }
    let text = serde_json::to_string_pretty(&file).map_err(|e| e.to_string())?;
    write_atomic(path, &text)
}

/// Removes a stale or revoked token for `(base_url, client_name, scope)` if stored.
pub fn remove_saved_token(path: &Path, base_url: &str, client_name: &str, scope: &str) {
    let Some(norm_scope) = parse_scope(scope) else { return };
    if !path.exists() {
        return;
    }
    let Ok(_lock) = StoreLock::acquire(path, true, false) else { return };
    let Ok(text) = std::fs::read_to_string(path) else { return };
    let Ok(mut file) = serde_json::from_str::<SavedFile>(&text) else { return };
    let key = store_key(base_url, client_name, norm_scope);
    let mut removed = file.tokens.remove(&key).is_some();
    let legacy = legacy_store_key(base_url, client_name);
    if file.tokens.get(&legacy).is_some_and(|e| parse_scope(&e.scope) == Some(norm_scope)) {
        file.tokens.remove(&legacy);
        removed = true;
    }
    if removed
        && let Ok(updated) = serde_json::to_string_pretty(&file)
    {
        let _ = write_atomic(path, &updated);
    }
}

fn map_reqwest_err(e: reqwest::Error) -> Unreachable {
    if e.is_connect() {
        Unreachable::NotRunning
    } else if e.is_timeout() {
        Unreachable::Other("no answer in time".to_owned())
    } else {
        Unreachable::Other(e.to_string())
    }
}

fn api_error_message(body: &Value) -> Option<String> {
    body.get("message").and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Runs the interactive pairing handshake against the player's local API:
/// `POST /v1/mcp/pair` followed by polling `GET /v1/mcp/pair/{id}` with
/// `X-Pair-Secret` until approved, denied, or expired.
pub async fn pair_interactive(
    client: &reqwest::Client,
    base_url: &str,
    client_name: &str,
    requested_scope: &str,
    poll_interval: Duration,
    max_wait: Duration,
) -> Result<PairOutcome, Unreachable> {
    let base = base_url.trim_end_matches('/');
    let clean_name = sanitize_client_name(client_name);
    let scope = parse_scope(requested_scope).unwrap_or("guest");
    let open_body = serde_json::json!({
        "client_name": clean_name,
        "requested_scope": scope,
    });
    let resp = client
        .post(format!("{base}{PAIR_PATH}"))
        .header("Content-Type", "application/json")
        .body(serde_json::to_vec(&open_body).unwrap_or_default())
        .send()
        .await
        .map_err(map_reqwest_err)?;
    let status = resp.status().as_u16();
    let bytes = resp.bytes().await.map_err(|e| Unreachable::Other(e.to_string()))?;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let msg = api_error_message(&body).unwrap_or_else(|| format!("pairing request failed (HTTP {status})"));
        return Err(Unreachable::Other(msg));
    }
    let request_id = body
        .get("request_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Unreachable::Other("pairing response missing request_id".to_owned()))?
        .to_owned();
    let pickup_secret = body
        .get("pickup_secret")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Unreachable::Other("pairing response missing pickup_secret".to_owned()))?
        .to_owned();
    let expires_in_s = body.get("expires_in_s").and_then(Value::as_u64).unwrap_or(60).clamp(1, 300);
    let wait = Duration::from_secs(expires_in_s + 5).min(max_wait);
    let deadline = Instant::now() + wait;

    eprintln!("Waiting for approval in music.nikgob for \"{clean_name}\" (up to {expires_in_s}s)...");
    log::info!("mcp: pairing request {request_id} opened for \"{clean_name}\"");

    let poll_url = format!("{base}{PAIR_PATH}/{request_id}");
    loop {
        let now = Instant::now();
        if now >= deadline {
            eprintln!("music.nikgob: approval request timed out.");
            return Ok(PairOutcome::Expired);
        }
        let resp = client
            .get(&poll_url)
            .header(SECRET_HEADER, &pickup_secret)
            .send()
            .await
            .map_err(map_reqwest_err)?;
        let status = resp.status().as_u16();
        let bytes = resp.bytes().await.map_err(|e| Unreachable::Other(e.to_string()))?;
        let body: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        if status == 404 {
            eprintln!("music.nikgob: approval request expired.");
            return Ok(PairOutcome::Expired);
        }
        if status == 429 {
            let sleep_for = poll_interval.max(Duration::from_secs(1)).min(deadline.saturating_duration_since(Instant::now()));
            if sleep_for.is_zero() {
                return Ok(PairOutcome::Expired);
            }
            tokio::time::sleep(sleep_for).await;
            continue;
        }
        if !(200..300).contains(&status) {
            let msg = api_error_message(&body).unwrap_or_else(|| format!("pairing poll failed (HTTP {status})"));
            return Err(Unreachable::Other(msg));
        }
        match body.get("status").and_then(Value::as_str) {
            Some("approved") => {
                let token = body
                    .get("token")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| Unreachable::Other("pairing approved without token".to_owned()))?
                    .to_owned();
                let granted = body.get("scope").and_then(Value::as_str).unwrap_or(scope).to_owned();
                eprintln!("music.nikgob: connected \"{clean_name}\" ({granted}).");
                return Ok(PairOutcome::Approved { token, scope: granted });
            }
            Some("denied") => {
                eprintln!("music.nikgob: connection denied.");
                return Ok(PairOutcome::Denied);
            }
            Some("expired") => {
                eprintln!("music.nikgob: approval request expired.");
                return Ok(PairOutcome::Expired);
            }
            Some("pending") => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Ok(PairOutcome::Expired);
                }
                tokio::time::sleep(poll_interval.min(remaining)).await;
            }
            other => {
                return Err(Unreachable::Other(format!("unexpected pairing status: {other:?}")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    fn test_client() -> reqwest::Client {
        let _ = rustls::crypto::ring::default_provider().install_default();
        reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(5)).build().unwrap()
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let mut raw = Vec::new();
        let mut buf = [0u8; 2048];
        let mut header_end = None;
        let mut content_len = 0usize;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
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

    fn spawn_mock(responses: Vec<(u16, String)>) -> (String, Arc<Mutex<Vec<String>>>, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = seen.clone();
        let handle = std::thread::spawn(move || {
            for (code, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else { break };
                let req = read_http_request(&mut stream);
                seen_bg.lock().unwrap().push(req);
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

    #[test]
    fn client_names_and_scopes_are_sanitized() {
        assert_eq!(sanitize_client_name("  Claude\u{0}\nDesktop\t"), "Claude Desktop");
        assert_eq!(sanitize_client_name("a\u{202E}b"), "ab");
        assert_eq!(sanitize_client_name("   \u{1b} "), DEFAULT_CLIENT_NAME);
        assert_eq!(sanitize_client_name(&"x".repeat(100)).chars().count(), MAX_CLIENT_NAME);
        assert_eq!(parse_scope("OWNER"), Some("owner"));
        assert_eq!(parse_scope("full"), Some("owner"));
        assert_eq!(parse_scope("Control"), Some("control"));
        assert_eq!(parse_scope(" guest "), Some("guest"));
        assert_eq!(parse_scope("admin"), None);
    }

    #[test]
    fn saved_tokens_round_trip_isolate_scopes_and_reject_unknown_legacy() {
        let base = std::env::temp_dir().join(format!(
            "nikgob-mcp-store-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let path = base.join("mcp-tokens.json");
        let owner_tok = api_token::generate().unwrap();
        let guest_tok = api_token::generate().unwrap();
        assert_eq!(load_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "guest"), None);

        save_token(&path, "http://127.0.0.1:47210/", "Claude Desktop", &owner_tok, "owner").unwrap();
        assert_eq!(
            load_saved_token(&path, "http://127.0.0.1:47210", "claude desktop", "owner").as_deref(),
            Some(owner_tok.as_str())
        );
        assert_eq!(
            load_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "guest"),
            None,
            "guest request must never receive a cached owner token"
        );
        assert_eq!(load_saved_token(&path, "http://127.0.0.1:47211", "Claude Desktop", "owner"), None);

        save_token(&path, "http://127.0.0.1:47210", "Claude Desktop", &guest_tok, "guest").unwrap();
        assert_eq!(
            load_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "guest").as_deref(),
            Some(guest_tok.as_str())
        );
        assert_eq!(
            load_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "owner").as_deref(),
            Some(owner_tok.as_str())
        );

        // Removing one scope leaves the other scope intact.
        remove_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "owner");
        assert_eq!(load_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "owner"), None);
        assert_eq!(
            load_saved_token(&path, "http://127.0.0.1:47210", "Claude Desktop", "guest").as_deref(),
            Some(guest_tok.as_str())
        );

        // Legacy 2-part keys must validate scope and reject missing/unknown scope.
        let legacy_owner = api_token::generate().unwrap();
        let legacy_unknown = api_token::generate().unwrap();
        let legacy_json = serde_json::json!({
            "tokens": {
                "http://127.0.0.1:47210|cursor": {"token": legacy_owner, "scope": "owner"},
                "http://127.0.0.1:47210|codex": {"token": legacy_unknown, "scope": ""}
            }
        });
        std::fs::write(&path, serde_json::to_string_pretty(&legacy_json).unwrap()).unwrap();
        assert_eq!(load_saved_token(&path, "http://127.0.0.1:47210", "Cursor", "guest"), None);
        assert_eq!(
            load_saved_token(&path, "http://127.0.0.1:47210", "Cursor", "owner").as_deref(),
            Some(legacy_owner.as_str())
        );
        assert_eq!(load_saved_token(&path, "http://127.0.0.1:47210", "Codex", "guest"), None);
        assert_eq!(load_saved_token(&path, "http://127.0.0.1:47210", "Codex", "owner"), None);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn concurrent_saves_preserve_all_tokens() {
        let base = std::env::temp_dir().join(format!(
            "nikgob-mcp-concurrent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        let path = Arc::new(base.join("mcp-tokens.json"));
        let pairs: Vec<(String, String, &'static str)> = (0..8)
            .map(|i| {
                let scope = if i % 2 == 0 { "guest" } else { "owner" };
                (format!("Client {i}"), api_token::generate().unwrap(), scope)
            })
            .collect();
        let barrier = Arc::new(std::sync::Barrier::new(pairs.len()));
        let mut threads = Vec::new();
        for (name, tok, scope) in pairs.clone() {
            let path = Arc::clone(&path);
            let barrier = Arc::clone(&barrier);
            threads.push(std::thread::spawn(move || {
                barrier.wait();
                save_token(&path, "http://127.0.0.1:47210", &name, &tok, scope).unwrap();
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        for (name, tok, scope) in &pairs {
            assert_eq!(
                load_saved_token(&path, "http://127.0.0.1:47210", name, scope).as_deref(),
                Some(tok.as_str()),
                "concurrent save lost token for {name}"
            );
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[tokio::test]
    async fn interactive_pair_defaults_unspecified_scope_to_guest() {
        let tok = api_token::generate().unwrap();
        let (base, seen, handle) = spawn_mock(vec![
            (200, serde_json::json!({"request_id": "g1", "pickup_secret": "11", "expires_in_s": 60}).to_string()),
            (200, serde_json::json!({"status": "approved", "token": tok, "scope": "guest"}).to_string()),
        ]);
        let out = pair_interactive(&test_client(), &base, "Cursor", "", Duration::from_millis(10), Duration::from_secs(5))
            .await
            .unwrap();
        handle.join().unwrap();
        assert_eq!(out, PairOutcome::Approved { token: tok, scope: "guest".into() });
        let reqs = seen.lock().unwrap();
        assert!(reqs[0].contains("\"requested_scope\":\"guest\""), "{}", reqs[0]);
    }

    #[tokio::test]
    async fn interactive_pair_polls_until_approved_with_secret_header() {
        let tok = api_token::generate().unwrap();
        let secret = "ab".repeat(32);
        let (base, seen, handle) = spawn_mock(vec![
            (200, serde_json::json!({"request_id": "req1", "pickup_secret": secret, "expires_in_s": 60}).to_string()),
            (200, serde_json::json!({"status": "pending", "expires_in_s": 59}).to_string()),
            (200, serde_json::json!({"status": "approved", "token": tok, "scope": "guest"}).to_string()),
        ]);
        let outcome = pair_interactive(
            &test_client(),
            &base,
            "Claude Desktop",
            "owner",
            Duration::from_millis(10),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
        handle.join().unwrap();
        assert_eq!(outcome, PairOutcome::Approved { token: tok, scope: "guest".into() });
        let reqs = seen.lock().unwrap();
        assert_eq!(reqs.len(), 3);
        assert!(reqs[0].starts_with("POST /v1/mcp/pair "));
        assert!(reqs[1].starts_with("GET /v1/mcp/pair/req1 "));
        assert!(reqs[1].to_ascii_lowercase().contains(&format!("x-pair-secret: {}", "ab".repeat(32))));
    }

    #[tokio::test]
    async fn interactive_pair_handles_denied_expired_and_local_only_403() {
        let (base, _, handle) = spawn_mock(vec![
            (200, serde_json::json!({"request_id": "r2", "pickup_secret": "cc", "expires_in_s": 60}).to_string()),
            (200, serde_json::json!({"status": "denied"}).to_string()),
        ]);
        let out = pair_interactive(&test_client(), &base, "Cursor", "guest", Duration::from_millis(10), Duration::from_secs(5))
            .await
            .unwrap();
        handle.join().unwrap();
        assert_eq!(out, PairOutcome::Denied);

        let (base, _, handle) = spawn_mock(vec![(
            403,
            serde_json::json!({"error": "pair_local_only", "message": "Pairing works only from this computer"}).to_string(),
        )]);
        let err = pair_interactive(&test_client(), &base, "Cursor", "owner", Duration::from_millis(10), Duration::from_secs(5))
            .await
            .unwrap_err();
        handle.join().unwrap();
        assert_eq!(err, Unreachable::Other("Pairing works only from this computer".into()));
    }
}
