//! The Soloist child process: started with the flags of Spotify's command
//! line reference (`--device-name`, `--api-key`, `--ws 127.0.0.1:0`,
//! `--data-dir`, `--cache-dir`, `--cache-size`, `--initial-volume`, and on
//! Linux `--pipewire-device` when a route is given), its API port read from
//! `ws.port` in the data dir, its output kept in `soloist-output.log` with
//! the key blanked out (Soloist takes the key only on its command line, so
//! the command line is never logged). One run lasts until it is stopped,
//! authentication fails or times out, the process exits, or its API
//! connection drops twice within 30 s.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::sync::{Notify, mpsc, watch};

use crate::client::{self, Shared};
use crate::protocol::Command;

/// `CREATE_NO_WINDOW`: no console window flashes up for the child.
#[cfg(windows)]
pub const NO_WINDOW: u32 = 0x0800_0000;
/// How long Soloist may take to open its API.
const START_TIMEOUT: Duration = Duration::from_secs(20);
/// How long a signed-out device may wait to be chosen in Spotify.
const PAIRING_TIMEOUT: Duration = Duration::from_secs(90);
/// A second dropped connection this soon after the first ends the run.
const RECONNECT_WINDOW: Duration = Duration::from_secs(30);
/// Soloist's exit code for an expired build.
pub const EXIT_EXPIRED: i32 = 10;
/// Soloist's own output kept per run, at most.
const LOG_LIMIT: usize = 1 << 20;
/// Diagnostics copied to the player's log across both pipes per run.
const MAX_FORWARDED_LOG_LINES: usize = 20;
/// Maximum bytes read into a single line chunk before processing without waiting for `\n`.
const MAX_LINE_BYTES: usize = 64 * 1024;

pub struct Launch {
    pub exe: PathBuf,
    /// The builds' folder: a stale process is stopped only if it runs one
    /// of ours.
    pub builds: PathBuf,
    pub data_dir: PathBuf,
    pub cache_dir: PathBuf,
    pub device_name: String,
    pub key: String,
    /// 0–100.
    pub initial_volume: u8,
    pub cache_mb: u32,
    /// Linux: the PipeWire node Soloist plays into.
    pub pipewire_device: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Asked to stop.
    Stopped,
    /// The build has expired (exit code 10).
    Expired,
    /// The key was refused (seen in Soloist's own output).
    BadKey,
    /// Soloist reported a login failure without rejecting the key.
    AuthFailed,
    /// The device stayed signed out for the whole pairing window.
    AuthTimedOut,
    /// Anything else, with the reason for the log.
    Failed(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuthSignal {
    BadKey,
    AuthFailed,
}

impl From<AuthSignal> for Outcome {
    fn from(signal: AuthSignal) -> Self {
        match signal {
            AuthSignal::BadKey => Self::BadKey,
            AuthSignal::AuthFailed => Self::AuthFailed,
        }
    }
}

/// Repeated events while waiting must not extend the pairing window.
#[derive(Default)]
struct PairingDeadline {
    pairing_since: Option<Instant>,
}

impl PairingDeadline {
    fn update(&mut self, now: Instant, live: &client::Live) -> Option<Instant> {
        if live.connected && live.auth_seen && !live.logged_in {
            Some(*self.pairing_since.get_or_insert(now) + PAIRING_TIMEOUT)
        } else {
            self.pairing_since = None;
            None
        }
    }
}

/// What one run tells its owner as it goes.
pub struct Hooks {
    /// The child is up (its process id) or gone (`None`).
    pub process: Box<dyn Fn(Option<u32>) + Send + Sync>,
    /// The commands channel of the current API connection.
    pub commands: Box<dyn Fn(Option<mpsc::UnboundedSender<Command>>) + Send + Sync>,
    /// Something changed (state or connection).
    pub changed: Arc<dyn Fn() + Send + Sync>,
}

/// Formats Soloist's `--cache-size` argument in MiB (`0` disables disk
/// caching; positive budgets keep a small 16 MiB floor instead of 100 MiB).
fn cache_size_arg(cache_mb: u32) -> String {
    if cache_mb == 0 {
        "0".to_owned()
    } else {
        cache_mb.max(16).to_string()
    }
}

/// Runs Soloist once.
pub async fn run(launch: &Launch, live: &Shared, hooks: &Hooks, mut stop: watch::Receiver<bool>) -> Outcome {
    if *stop.borrow() {
        return Outcome::Stopped;
    }
    if let Err(e) = std::fs::create_dir_all(&launch.data_dir).and_then(|()| std::fs::create_dir_all(&launch.cache_dir)) {
        return Outcome::Failed(format!("data dir: {e}"));
    }
    for f in ["ws.port", "ws.addr"] {
        let _ = std::fs::remove_file(launch.data_dir.join(f));
    }
    let builds = launch.builds.clone();
    let data = launch.data_dir.clone();
    let _ = tokio::task::spawn_blocking(move || stop_stale(&builds, &data)).await;

    let mut cmd = tokio::process::Command::new(&launch.exe);
    cmd.arg("--device-name")
        .arg(&launch.device_name)
        .arg("--api-key")
        .arg(&launch.key)
        .args(["--ws", "127.0.0.1:0"])
        .arg("--data-dir")
        .arg(&launch.data_dir)
        .arg("--cache-dir")
        .arg(&launch.cache_dir)
        .arg("--cache-size")
        .arg(cache_size_arg(launch.cache_mb))
        .arg("--initial-volume")
        .arg(launch.initial_volume.min(100).to_string());
    if cfg!(target_os = "linux")
        && let Some(d) = &launch.pipewire_device
    {
        cmd.arg("--pipewire-device").arg(d);
    }
    cmd.stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(NO_WINDOW);
    if *stop.borrow() {
        return Outcome::Stopped;
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return Outcome::Failed(format!("spawn: {e}")),
    };
    // Keep a sender alive even if Soloist closes both output pipes early.
    let (auth_tx, mut auth_rx) = watch::channel::<Option<AuthSignal>>(None);
    let drains = keep_output(&launch.data_dir.join("soloist-output.log"), &launch.key, &mut child, auth_tx.clone()).await;
    (hooks.process)(child.id());
    log::info!("soloist: started (pid {:?})", child.id());

    let outcome = async {
        // Wait for the API port.
        let started = Instant::now();
        let port = loop {
            if let Ok(Some(status)) = child.try_wait() {
                return exited(status.code(), *auth_rx.borrow());
            }
            if let Some(signal) = *auth_rx.borrow() {
                return signal.into();
            }
            if let Ok(text) = std::fs::read_to_string(launch.data_dir.join("ws.port"))
                && let Ok(port) = text.trim().parse::<u16>()
                && port != 0
            {
                let addr = std::fs::read_to_string(launch.data_dir.join("ws.addr")).unwrap_or_default();
                if !addr.trim().is_empty() && addr.trim() != "127.0.0.1" {
                    return Outcome::Failed(format!("API bound to {}", addr.trim()));
                }
                break port;
            }
            if started.elapsed() > START_TIMEOUT {
                return Outcome::Failed("API did not open".into());
            }
            tokio::select! {
                _ = stop.changed() => return Outcome::Stopped,
                _ = auth_rx.changed() => continue,
                () = tokio::time::sleep(Duration::from_millis(100)) => {}
            }
        };
        let mut last_drop: Option<Instant> = None;
        loop {
            let (tx, rx) = mpsc::unbounded_channel();
            (hooks.commands)(Some(tx));
            let notify = Notify::new();
            let changed = || {
                notify.notify_one();
                (hooks.changed)();
            };
            let serve = client::serve(port, live.clone(), rx, &changed);
            tokio::pin!(serve);
            let mut pairing = PairingDeadline::default();
            let served = loop {
                if let Some(signal) = *auth_rx.borrow() {
                    return signal.into();
                }
                let now = Instant::now();
                let deadline = pairing.update(now, &client::lock(live));
                if deadline.is_some_and(|end| now >= end) {
                    log::warn!("soloist: still waiting to pair after {} s", PAIRING_TIMEOUT.as_secs());
                    return Outcome::AuthTimedOut;
                }
                tokio::select! {
                    _ = stop.changed() => return Outcome::Stopped,
                    _ = auth_rx.changed() => continue,
                    status = child.wait() => {
                        return exited(status.ok().and_then(|s| s.code()), *auth_rx.borrow());
                    }
                    () = notify.notified() => {}
                    () = tokio::time::sleep_until(deadline.unwrap_or(now).into()), if deadline.is_some() => {}
                    r = &mut serve => break r,
                }
            };
            (hooks.commands)(None);
            if let Some(signal) = *auth_rx.borrow() {
                return signal.into();
            }
            let why = served.err().unwrap_or_else(|| "connection ended".into());
            if last_drop.is_some_and(|t| t.elapsed() < RECONNECT_WINDOW) {
                return Outcome::Failed(format!("API keeps dropping: {why}"));
            }
            log::info!("soloist: API connection dropped ({why}), connecting again");
            last_drop = Some(Instant::now());
            tokio::select! {
                _ = stop.changed() => return Outcome::Stopped,
                _ = auth_rx.changed() => {
                    if let Some(signal) = *auth_rx.borrow() {
                        return signal.into();
                    }
                }
                () = tokio::time::sleep(Duration::from_millis(300)) => {}
            }
        }
    }
    .await;
    (hooks.commands)(None);
    let _ = child.kill().await;
    let _ = child.wait().await;
    // A final login diagnostic can still be in a pipe when the child exits.
    for mut drain in drains {
        if tokio::time::timeout(Duration::from_millis(250), &mut drain).await.is_err() {
            drain.abort();
        }
    }
    let outcome = match (outcome, *auth_rx.borrow()) {
        (Outcome::Stopped, _) => Outcome::Stopped,
        (Outcome::Expired, _) => Outcome::Expired,
        (_, Some(signal)) => signal.into(),
        (outcome, None) => outcome,
    };
    // Killed, it leaves its discovery files behind.
    for f in ["ws.port", "ws.addr", "soloist.pid"] {
        let _ = std::fs::remove_file(launch.data_dir.join(f));
    }
    (hooks.process)(None);
    {
        let mut l = client::lock(live);
        *l = client::Live::default();
    }
    (hooks.changed)();
    log::info!("soloist: stopped ({outcome:?})");
    outcome
}

fn exited(code: Option<i32>, signal: Option<AuthSignal>) -> Outcome {
    match (code, signal) {
        (Some(EXIT_EXPIRED), _) => Outcome::Expired,
        (_, Some(signal)) => signal.into(),
        (c, None) => Outcome::Failed(format!("exited with {c:?}")),
    }
}

/// Whether a line of Soloist's output says the key was refused. Spotify does
/// not document these lines; this looks for an error line about the key.
pub fn says_bad_key(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    if is_transient_network_error(&l) {
        return false;
    }
    let error = l.starts_with("e [")
        || l.contains(" e [")
        || l.contains("error")
        || l.contains("login failed")
        || l.contains("auth failed")
        || l.contains("authentication failed");
    let key = l.contains("api key")
        || l.contains("api-key")
        || l.contains("api_key")
        || l.contains("apikey")
        || l.contains("developer key");
    let refused = ["invalid", "not valid", "revoked", "expired", "rejected", "unauthori", "denied", "forbidden"]
        .iter()
        .any(|w| l.contains(w))
        || (l.contains("make sure") && l.contains("valid"));
    error && key && refused
}

/// Whether `l` (lowercase) mentions an HTTP 5xx status code (`500..=599`).
fn has_http_5xx(l: &str) -> bool {
    const PREFIXES: &[&str] = &["http ", "http/", "status ", "status=", "status:", "code ", "code=", "code:"];
    PREFIXES.iter().any(|prefix| {
        l.match_indices(prefix).any(|(idx, _)| {
            if idx > 0 && l.as_bytes()[idx - 1].is_ascii_alphanumeric() {
                return false;
            }
            let mut rest = &l[idx + prefix.len()..];
            if *prefix == "http/" {
                // Skip HTTP version like `1.1 ` or `2 ` before status code.
                let Some(sp) = rest.find(' ') else {
                    return false;
                };
                let ver = &rest[..sp];
                if ver.is_empty() || !ver.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                    return false;
                }
                rest = rest[sp + 1..].trim_start();
            } else {
                rest = rest.trim_start();
            }
            let bytes = rest.as_bytes();
            bytes.len() >= 3
                && bytes[0] == b'5'
                && bytes[1].is_ascii_digit()
                && bytes[2].is_ascii_digit()
                && !bytes.get(3).is_some_and(u8::is_ascii_alphanumeric)
        })
    })
}

/// Whether a lowercase log line describes a transient network/transport or
/// server-availability failure rather than a rejected credential or account.
fn is_transient_network_error(l: &str) -> bool {
    const TRANSIENT: &[&str] = &[
        "network unreachable",
        "network is unreachable",
        "network error",
        "error sending request",
        "failed to connect",
        "tls handshake",
        "no route to host",
        "host unreachable",
        "unreachable",
        "name or service not known",
        "temporary failure in name resolution",
        "dns",
        "resolve",
        "timed out",
        "timeout",
        "deadline exceeded",
        "connection refused",
        "connection reset",
        "connection aborted",
        "connection closed",
        "broken pipe",
        "unexpected eof",
        "service unavailable",
        "temporarily unavailable",
        "bad gateway",
        "gateway timeout",
        "internal server error",
        "500 internal",
        "502 bad gateway",
        "503 service",
        "504 gateway",
    ];
    TRANSIENT.iter().any(|w| l.contains(w)) || has_http_5xx(l)
}

/// A failed sign-in, distinct from a refused key, an early API command, or a
/// transient network/transport outage.
pub fn says_auth_failed(line: &str) -> bool {
    let l = line.to_ascii_lowercase();
    if l.contains("command requires authentication") || is_transient_network_error(&l) {
        return false;
    }
    let failures = [
        "login failed",
        "authentication failed",
        "auth failed",
        "failed to authenticate",
        "bad credentials",
        "invalid credentials",
        "account is not premium",
        "requires premium",
        "premium required",
        "not a premium",
        "spotify premium is required",
    ];
    failures.iter().any(|w| l.contains(w)) && !says_bad_key(line)
}

/// Only short diagnostics from the redacted output go into the player's log.
fn diagnostic(line: &str) -> Option<&str> {
    let l = line.to_ascii_lowercase();
    let keywords = [" e [", " w [", "error", "fail", "warn", "auth", "login", "denied", "rejected", "expired"];
    if l.starts_with("e [") || l.starts_with("w [") || keywords.iter().any(|w| l.contains(w)) {
        Some(&line[..line.char_indices().nth(240).map_or(line.len(), |(i, _)| i)])
    } else {
        None
    }
}

/// Drains the child's output into `path` (a full pipe would stall it), with
/// the key replaced, at most [`LOG_LIMIT`] per run. Even if the log file cannot
/// be created, both pipes are still taken and drained to prevent pipe deadlock
/// while keeping key-rejection detection working.
async fn keep_output(
    path: &Path,
    key: &str,
    child: &mut tokio::process::Child,
    auth_tx: watch::Sender<Option<AuthSignal>>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let file = match tokio::fs::File::create(path).await {
        Ok(f) => Some(Arc::new(tokio::sync::Mutex::new((f, 0usize)))),
        Err(e) => {
            log::warn!("soloist: failed to create output log {}: {e}", path.display());
            None
        }
    };
    let streams: [Option<Box<dyn tokio::io::AsyncRead + Unpin + Send>>; 2] = [
        child.stdout.take().map(|s| Box::new(s) as _),
        child.stderr.take().map(|s| Box::new(s) as _),
    ];
    let mut handles = Vec::with_capacity(2);
    let forwarded = Arc::new(AtomicUsize::new(0));
    for s in streams.into_iter().flatten() {
        handles.push(tokio::spawn(drain_stream(s, file.clone(), key.to_owned(), auth_tx.clone(), forwarded.clone())));
    }
    handles
}

async fn drain_stream(
    s: Box<dyn tokio::io::AsyncRead + Unpin + Send>,
    file: Option<Arc<tokio::sync::Mutex<(tokio::fs::File, usize)>>>,
    key: String,
    auth_tx: watch::Sender<Option<AuthSignal>>,
    forwarded: Arc<AtomicUsize>,
) {
    let mut reader = tokio::io::BufReader::new(s);
    let mut raw = Vec::new();
    let mut continuation = false;
    loop {
        raw.clear();
        match (&mut reader)
            .take(MAX_LINE_BYTES as u64)
            .read_until(b'\n', &mut raw)
            .await
        {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        // A key can straddle two chunks. Still inspect oversized lines for
        // failures, but never copy fragments of them into either log.
        let more = raw.len() == MAX_LINE_BYTES && !raw.ends_with(b"\n");
        let fragment = continuation || more;
        continuation = more;
        while matches!(raw.last(), Some(b'\n' | b'\r')) {
            raw.pop();
        }
        let mut line = String::from_utf8_lossy(&raw);
        if !key.is_empty() && line.contains(&key) {
            line = std::borrow::Cow::Owned(line.replace(&key, "<key>"));
        }
        if says_bad_key(&line) {
            let _ = auth_tx.send_replace(Some(AuthSignal::BadKey));
        } else if says_auth_failed(&line) {
            auth_tx.send_if_modified(|signal| {
                if signal.is_some() {
                    return false;
                }
                *signal = Some(AuthSignal::AuthFailed);
                true
            });
        }
        if fragment {
            continue;
        }
        if forwarded.load(Ordering::Relaxed) < MAX_FORWARDED_LOG_LINES
            && let Some(message) = diagnostic(&line)
            && forwarded.fetch_add(1, Ordering::Relaxed) < MAX_FORWARDED_LOG_LINES
        {
            log::warn!("soloist: {message}");
        }
        if let Some(file) = &file {
            let mut f = file.lock().await;
            let write_len = line.len() + 1;
            if f.1 + write_len <= LOG_LIMIT {
                f.1 += write_len;
                let _ = f.0.write_all(line.as_bytes()).await;
                let _ = f.0.write_all(b"\n").await;
                let _ = f.0.flush().await;
            }
        }
    }
}

/// Stops a Soloist an earlier run of the player left behind: it still holds
/// the data dir (a second one would exit at once). Only a process started
/// from one of our builds is stopped, as the recorded id may be reused.
pub fn stop_stale(builds: &Path, data: &Path) {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
    let Some(pid) = std::fs::read_to_string(data.join("soloist.pid"))
        .ok()
        .and_then(|t| t.trim().parse::<u32>().ok())
        .map(Pid::from_u32)
    else {
        return;
    };
    let Ok(builds) = builds.canonicalize() else { return };
    let mut sys = System::new();
    let refresh = |sys: &mut System| {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::Some(&[pid]),
            true,
            ProcessRefreshKind::nothing().with_exe(UpdateKind::Always),
        );
    };
    refresh(&mut sys);
    let Some(p) = sys.process(pid) else { return };
    let ours = p
        .exe()
        .and_then(|e| e.canonicalize().ok())
        .is_some_and(|e| e.starts_with(&builds));
    if !ours || !p.kill() {
        return;
    }
    log::info!("soloist: stopped the one an earlier run left");
    let until = Instant::now() + Duration::from_secs(3);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(50));
        refresh(&mut sys);
        if sys.process(pid).is_none() {
            break;
        }
    }
    let _ = std::fs::remove_file(data.join("soloist.pid"));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_error_lines_about_the_key_count() {
        assert!(says_bad_key("03:27:33.741 E [/f:47 ] api key rejected: invalid"));
        assert!(says_bad_key("error: Developer key revoked"));
        assert!(says_bad_key("login failed: make sure --api-key is valid"));
        assert!(says_bad_key("login failed: make sure the API key is valid"));
        assert!(says_bad_key("E [/f:1] api-key rejected"));
        assert!(says_bad_key("authentication failed: api_key not valid"));
        assert!(!says_bad_key("I [/f:1] make sure --api-key is valid"));
        assert!(!says_bad_key("I [/f:1] api key accepted"));
        assert!(!says_bad_key("login failed: network unreachable; make sure --api-key is valid"));
        assert!(!says_bad_key("E [/f:1] error sending request: api-key rejected (HTTP 501)"));
        assert!(!says_bad_key("03:27:33.762 I [/f:462 ] ready, device_name=x"));
        assert!(!says_bad_key("03:27:33.741 E [/f:47 ] Unable to open settings file for reading"));
        assert_eq!(cache_size_arg(0), "0");
        assert_eq!(cache_size_arg(8), "16");
        assert_eq!(cache_size_arg(50), "50");
        assert_eq!(cache_size_arg(250), "250");
    }

    #[test]
    fn login_failures_are_distinct_from_key_and_command_refusals() {
        assert!(says_auth_failed("03:27:33.500 E [/f:1] login failed: bad credentials"));
        assert!(says_auth_failed("error: authentication failed"));
        assert!(says_auth_failed("account is not premium"));
        assert!(says_auth_failed("Spotify Premium is required"));
        assert!(!says_auth_failed("command requires authentication"));
        assert!(!says_auth_failed("I [/f:1] ready"));
        assert!(!says_auth_failed("login failed: make sure --api-key is valid"));
        // Transient network/DNS/timeout/5xx outages must not permanently trip AuthFailed or BadKey.
        assert!(!says_auth_failed("E [/f:1] login failed: network unreachable"));
        assert!(!says_auth_failed("E [/f:1] login failed: DNS resolve timed out"));
        assert!(!says_auth_failed("E [/f:1] login failed: connection refused"));
        assert!(!says_auth_failed("E [/f:1] login failed: connection reset by peer"));
        assert!(!says_auth_failed("E [/f:1] login failed: HTTP 503 service unavailable"));
        assert!(!says_auth_failed("E [/f:1] login failed: HTTP 501"));
        assert!(!says_auth_failed("E [/f:1] login failed: HTTP/1.1 520"));
        assert!(!says_auth_failed("E [/f:1] login failed: status:503"));
        assert!(!says_auth_failed("E [/f:1] login failed: error sending request"));
        assert!(!says_auth_failed("E [/f:1] login failed: failed to connect (tls handshake)"));
        assert!(!says_auth_failed("E [/f:1] login failed: network error"));
        assert!(!says_auth_failed("E [/f:1] login failed: status=502 bad gateway"));
        // Non-HTTP numbers/words containing "code"/"http/" must not mask real auth failures.
        assert!(says_auth_failed("E [http/client.cc 500] login failed: bad credentials"));
        assert!(says_auth_failed("E [/f:1] login failed: decode 500 frames"));
        assert!(says_auth_failed("E [/f:1] login failed: code: 500ms"));
        assert_eq!(exited(Some(EXIT_EXPIRED), Some(AuthSignal::BadKey)), Outcome::Expired);
        assert_eq!(exited(None, Some(AuthSignal::BadKey)), Outcome::BadKey);
        assert_eq!(exited(Some(1), Some(AuthSignal::AuthFailed)), Outcome::AuthFailed);
        assert!(matches!(exited(Some(1), None), Outcome::Failed(_)));
    }

    #[test]
    fn pairing_deadline_counts_only_continuous_signed_out_time() {
        let mut pairing = PairingDeadline::default();
        let mut live = client::Live::default();
        let now = Instant::now();
        live.connected = true;
        assert_eq!(pairing.update(now, &live), None);
        live.auth_seen = true;
        let end = now + PAIRING_TIMEOUT;
        assert_eq!(pairing.update(now, &live), Some(end));
        assert_eq!(pairing.update(now + Duration::from_secs(1), &live), Some(end));
        assert!(pairing.update(end, &live).is_some_and(|at| at <= end));
        live.logged_in = true;
        assert_eq!(pairing.update(end, &live), None);
        live.logged_in = false;
        assert_eq!(pairing.update(end, &live), Some(end + PAIRING_TIMEOUT));
        live.connected = false;
        assert_eq!(pairing.update(end, &live), None);
    }

    #[test]
    fn forwarded_diagnostics_stop_at_a_character_boundary() {
        assert_eq!(diagnostic("I [/f:1] ready"), None);
        let line = format!("W [/f:1] {}", "я".repeat(300));
        assert_eq!(diagnostic(&line).unwrap().chars().count(), 240);
    }

    #[tokio::test]
    async fn both_pipes_share_the_log_limit_but_still_report_auth_failures() {
        let (auth_tx, auth_rx) = watch::channel(None);
        let forwarded = Arc::new(AtomicUsize::new(0));
        for output in ["warning\n".repeat(15), "error\n".repeat(15) + "login failed\n"] {
            let pipe = std::io::Cursor::new(output.into_bytes());
            let drain = drain_stream(Box::new(pipe), None, String::new(), auth_tx.clone(), forwarded.clone());
            tokio::time::timeout(Duration::from_secs(2), drain).await.unwrap();
        }
        assert_eq!(forwarded.load(Ordering::Relaxed), MAX_FORWARDED_LOG_LINES);
        assert_eq!(*auth_rx.borrow(), Some(AuthSignal::AuthFailed));
    }

    #[tokio::test]
    async fn keep_output_drains_pipes_without_deadlock_when_log_create_fails() {
        let dir = tempfile::tempdir().unwrap();
        // Creating a file at an existing directory path always fails across platforms.
        let unwritable_log = dir.path();

        let payload = "x".repeat(800);
        #[cfg(windows)]
        let mut cmd = {
            let script = format!(
                "for /L %i in (1,1,120) do @(echo {payload} & echo {payload} 1>&2) & echo error: api key rejected 1>&2"
            );
            let mut c = tokio::process::Command::new("cmd");
            c.args(["/C", &script]).creation_flags(NO_WINDOW);
            c
        };
        #[cfg(not(windows))]
        let mut cmd = {
            let script = format!(
                "i=0; while [ $i -lt 120 ]; do printf '%s\\n' '{payload}'; printf '%s\\n' '{payload}' >&2; i=$((i+1)); done; printf 'error: api key rejected\\n' >&2"
            );
            let mut c = tokio::process::Command::new("sh");
            c.args(["-c", &script]);
            c
        };

        let mut child = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();

        let (auth_tx, auth_rx) = watch::channel(None);
        let handles = keep_output(unwritable_log, "secret-key", &mut child, auth_tx).await;
        assert!(child.stdout.is_none(), "stdout pipe must be taken");
        assert!(child.stderr.is_none(), "stderr pipe must be taken");
        assert_eq!(handles.len(), 2);

        let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
            .await
            .expect("child deadlocked on full output pipe")
            .unwrap();
        assert!(status.success(), "child failed: {status}");
        for h in handles {
            tokio::time::timeout(Duration::from_secs(5), h)
                .await
                .expect("drain task hung")
                .unwrap();
        }
        assert_eq!(
            *auth_rx.borrow(), Some(AuthSignal::BadKey),
            "bad-key detection must still work without log file"
        );
    }

    #[tokio::test]
    async fn drain_stream_redacts_key_and_survives_invalid_utf8() {
        let dir = tempfile::tempdir().unwrap();
        let log_path = dir.path().join("soloist-output.log");
        let file = tokio::fs::File::create(&log_path).await.unwrap();
        let shared = Arc::new(tokio::sync::Mutex::new((file, 0usize)));
        let (auth_tx, mut auth_rx) = watch::channel(None);
        let forwarded = Arc::new(AtomicUsize::new(0));

        let (mut tx, rx) = tokio::io::duplex(256);
        let task = tokio::spawn(drain_stream(
            Box::new(rx),
            Some(shared),
            "super-secret".into(),
            auth_tx,
            forwarded.clone(),
        ));
        tx.write_all(b"starting with super-secret token\n").await.unwrap();
        tx.write_all(&[0xff, 0xfe, b' ', b'b', b'i', b'n', b'\n']).await.unwrap();
        tx.write_all(b"login failed: network unreachable\n").await.unwrap();
        tx.write_all(b"login failed: bad credentials\n").await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), auth_rx.changed()).await.unwrap().unwrap();
        assert_eq!(*auth_rx.borrow(), Some(AuthSignal::AuthFailed));
        tx.write_all(b"error: api key invalid: super-secret\n").await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), auth_rx.changed()).await.unwrap().unwrap();
        assert_eq!(*auth_rx.borrow(), Some(AuthSignal::BadKey));
        tx.write_all(b"authentication failed\n").await.unwrap();
        drop(tx);

        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("drain task hung")
            .unwrap();
        assert_eq!(*auth_rx.borrow(), Some(AuthSignal::BadKey));
        assert_eq!(forwarded.load(Ordering::Relaxed), 4);
        let logged = std::fs::read_to_string(&log_path).unwrap();
        assert!(logged.contains("starting with <key> token"));
        assert!(!logged.contains("super-secret"));
        assert!(logged.contains("error: api key invalid: <key>"));
    }
}
