//! Native safe-Rust Discord Rich Presence IPC client.
//!
//! Connects to Discord's local IPC endpoint (`\\.\pipe\discord-ipc-0..9` on
//! Windows, `$XDG_RUNTIME_DIR/discord-ipc-0..9` or `/tmp/discord-ipc-0..9` on
//! Unix) on a dedicated background thread running a tiny single-threaded Tokio
//! runtime so every read/write has an OS-backed timeout and shutdown never hangs.

use std::collections::HashSet;
use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nikgob_core::i18n::activity::{activity_in, fmt_discord_listen_on_in};
use nikgob_core::model::TrackId;
use nikgob_core::source::SourceError;
use nikgob_core::streaming::{EntityKind, RemoteId, Service};
use nikgob_metadata::{
    CoverArtArchive, CoverTarget, Deezer, DeezerTrack, Http, MetadataConfig, MetadataError,
    text::{album_key, artist_key, title_key},
};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Notify, mpsc};

/// Default Discord Application ID for music.nikgob Rich Presence.
/// Users can override it via `metadata.discord_app_id` in `settings.toml`.
pub const DEFAULT_APP_ID: &str = "1575209549642862592";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

const MAX_FRAME_LEN: usize = 256 * 1024;
const RECONNECT_MIN: Duration = Duration::from_secs(5);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
const IO_TIMEOUT: Duration = Duration::from_secs(3);
const CLEAR_TIMEOUT: Duration = Duration::from_millis(300);
const SHUTDOWN_JOIN_TIMEOUT: Duration = Duration::from_millis(500);

/// What Discord shows while a track plays.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordPresence {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    pub playing: bool,
    /// Unix epoch seconds when track playback started (accounting for current position).
    pub start_epoch_s: Option<i64>,
    /// Unix epoch seconds when track playback will end.
    pub end_epoch_s: Option<i64>,
    /// Optional clickable button `(label, url)` shown in the Discord activity card.
    pub button: Option<(String, String)>,
}

impl DiscordPresence {
    /// Whether `other` represents substantially the same displayed status
    /// (tolerating ±2 seconds of clock/position drift so we don't spam Discord).
    fn nearly_same(&self, other: &Self) -> bool {
        self.title == other.title
            && self.artist == other.artist
            && self.album == other.album
            && self.cover_url == other.cover_url
            && self.playing == other.playing
            && self.button == other.button
            && match (self.start_epoch_s, other.start_epoch_s) {
                (Some(a), Some(b)) => (a - b).abs() <= 2,
                (None, None) => true,
                _ => false,
            }
            && match (self.end_epoch_s, other.end_epoch_s) {
                (Some(a), Some(b)) => (a - b).abs() <= 2,
                (None, None) => true,
                _ => false,
            }
    }
}

enum DiscordCmd {
    Configure { enabled: bool, client_id: String },
    Presence(Option<DiscordPresence>),
    Shutdown,
}

/// Handle held by [`crate::Worker`]. Spawns its background thread lazily only
/// once Discord Rich Presence is enabled, so disabled runs allocate zero threads.
pub(crate) struct DiscordRpc {
    tx: Option<mpsc::Sender<DiscordCmd>>,
    stop: Arc<AtomicBool>,
    stop_notify: Arc<Notify>,
    done_rx: Option<crossbeam_channel::Receiver<()>>,
    handle: Option<std::thread::JoinHandle<()>>,
    enabled: bool,
    client_id: String,
    share_page_url: Option<String>,
    art_http: Option<(String, Http)>,
    art_in_flight: HashSet<TrackId>,
    last: Option<DiscordPresence>,
}

impl Default for DiscordRpc {
    fn default() -> Self {
        Self {
            tx: None,
            stop: Arc::new(AtomicBool::new(false)),
            stop_notify: Arc::new(Notify::new()),
            done_rx: None,
            handle: None,
            enabled: false,
            client_id: DEFAULT_APP_ID.to_owned(),
            share_page_url: None,
            art_http: None,
            art_in_flight: HashSet::new(),
            last: None,
        }
    }
}

impl DiscordRpc {
    fn ensure_thread(&mut self) -> Option<&mpsc::Sender<DiscordCmd>> {
        if self.tx.is_none() {
            self.stop = Arc::new(AtomicBool::new(false));
            self.stop_notify = Arc::new(Notify::new());
            let (tx, rx) = mpsc::channel(32);
            let (done_tx, done_rx) = crossbeam_channel::bounded(1);
            let stop = Arc::clone(&self.stop);
            let stop_notify = Arc::clone(&self.stop_notify);
            match std::thread::Builder::new()
                .name("nikgob-discord-rpc".into())
                .spawn(move || {
                    rpc_thread(rx, stop, stop_notify);
                    let _ = done_tx.try_send(());
                })
            {
                Ok(h) => {
                    self.tx = Some(tx);
                    self.done_rx = Some(done_rx);
                    self.handle = Some(h);
                }
                Err(e) => {
                    log::debug!("discord rpc: failed to spawn thread: {e}");
                    return None;
                }
            }
        }
        self.tx.as_ref()
    }

    pub(crate) fn configure(&mut self, enabled: bool, client_id: Option<&str>) {
        let cid = client_id
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_APP_ID)
            .to_owned();
        if self.enabled == enabled && self.client_id == cid {
            return;
        }
        self.enabled = enabled;
        self.client_id = cid.clone();
        if !enabled {
            self.last = None;
            if let Some(tx) = &self.tx {
                let _ = tx.try_send(DiscordCmd::Configure { enabled: false, client_id: cid });
            }
            return;
        }
        if let Some(tx) = self.ensure_thread() {
            let _ = tx.try_send(DiscordCmd::Configure { enabled: true, client_id: cid });
        }
    }

    pub(crate) fn update(&mut self, presence: Option<DiscordPresence>) {
        if !self.enabled {
            self.last = None;
            return;
        }
        let unchanged = match (&self.last, &presence) {
            (Some(a), Some(b)) => a.nearly_same(b),
            (None, None) => true,
            _ => false,
        };
        if unchanged {
            return;
        }
        if let Some(tx) = self.ensure_thread()
            && tx.try_send(DiscordCmd::Presence(presence.clone())).is_ok()
        {
            self.last = presence;
        }
    }

    /// Requests cancellation without blocking on a full channel and waits at most
    /// [`SHUTDOWN_JOIN_TIMEOUT`] so a stalled Discord client can never hang exit.
    pub(crate) fn shutdown(&mut self) {
        self.enabled = false;
        self.last = None;
        self.stop.store(true, Ordering::Release);
        self.stop_notify.notify_waiters();
        if let Some(tx) = self.tx.take() {
            let _ = tx.try_send(DiscordCmd::Shutdown);
        }
        let done = self
            .done_rx
            .take()
            .is_some_and(|rx| rx.recv_timeout(SHUTDOWN_JOIN_TIMEOUT).is_ok());
        if let Some(h) = self.handle.take() {
            if done {
                let _ = h.join();
            } else {
                log::debug!("discord rpc: worker still closing after {:?}, detaching", SHUTDOWN_JOIN_TIMEOUT);
            }
        }
    }
}

// ---- IPC framing & JSON --------------------------------------------------

/// Encodes a Discord IPC binary frame: `[op: u32 LE][len: u32 LE][payload]`.
pub fn encode_frame(op: u32, payload: &[u8]) -> Vec<u8> {
    let mut buf = Vec::with_capacity(8 + payload.len());
    buf.extend_from_slice(&op.to_le_bytes());
    buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    buf.extend_from_slice(payload);
    buf
}

/// Decodes an 8-byte Discord IPC frame header into `(op, len)`.
pub fn decode_header(hdr: [u8; 8]) -> (u32, usize) {
    let op = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
    let len = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    (op, len)
}

/// Pads short strings to at least 2 characters (Discord rejects 1-char fields)
/// and truncates cleanly at 128 characters.
fn clamp_field(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return "\u{200B}\u{200B}".to_owned();
    }
    let mut out: String = trimmed.chars().take(128).collect();
    if out.chars().count() < 2 {
        out.push('\u{200B}');
    }
    out
}

/// Discord Rich Presence rejects `large_image` URLs that are not HTTP(S) or exceed 256 bytes.
const MAX_DISCORD_COVER_URL_LEN: usize = 256;

fn is_discord_cover_url(u: &str) -> bool {
    let u = u.trim();
    (u.starts_with("https://") || u.starts_with("http://")) && u.len() <= MAX_DISCORD_COVER_URL_LEN
}

/// Builds the JSON payload for a Discord `SET_ACTIVITY` command.
pub fn build_set_activity_json(pid: u32, nonce: u64, presence: Option<&DiscordPresence>) -> String {
    let activity = presence.map(|p| {
        let web_cover = p
            .cover_url
            .as_deref()
            .map(str::trim)
            .filter(|u| is_discord_cover_url(u));
        let large_text = p
            .album
            .as_deref()
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .map(clamp_field)
            .unwrap_or_else(|| "music.nikgob".to_owned());
        let assets = match web_cover {
            Some(url) => serde_json::json!({
                "large_image": url,
                "large_text": large_text,
                "small_image": "nikgob",
                "small_text": "music.nikgob",
            }),
            None => serde_json::json!({
                "large_image": "nikgob",
                "large_text": large_text,
            }),
        };
        let mut act = serde_json::json!({
            "type": 2,
            "status_display_type": 2,
            "details": clamp_field(&p.title),
            "state": clamp_field(&p.artist),
            "assets": assets,
        });
        if p.playing
            && let (Some(start), Some(end)) = (p.start_epoch_s, p.end_epoch_s)
            && end > start
        {
            act["timestamps"] = serde_json::json!({
                "start": start,
                "end": end,
            });
        }
        if let Some((label, url)) = &p.button {
            let lbl: String = label.trim().chars().take(32).collect();
            let u = url.trim();
            if !lbl.is_empty() && (u.starts_with("https://") || u.starts_with("http://")) && u.len() <= 512 {
                act["buttons"] = serde_json::json!([{
                    "label": lbl,
                    "url": u,
                }]);
            }
        }
        act
    });

    serde_json::json!({
        "cmd": "SET_ACTIVITY",
        "args": {
            "pid": pid,
            "activity": activity,
        },
        "nonce": nonce.to_string(),
    })
    .to_string()
}

// ---- Platform async IPC transport (100% safe Rust, timeout-bounded) ------

#[cfg(windows)]
type IpcStream = tokio::net::windows::named_pipe::NamedPipeClient;

#[cfg(unix)]
type IpcStream = tokio::net::UnixStream;

#[cfg(not(any(windows, unix)))]
struct IpcStream;

#[cfg(windows)]
async fn open_ipc() -> io::Result<IpcStream> {
    let mut last_err = io::Error::new(io::ErrorKind::NotFound, "no discord ipc pipe");
    for idx in 0..10 {
        let path = format!(r"\\.\pipe\discord-ipc-{idx}");
        match tokio::net::windows::named_pipe::ClientOptions::new().open(&path) {
            Ok(client) => return Ok(client),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

#[cfg(unix)]
async fn open_ipc() -> io::Result<IpcStream> {
    use std::path::PathBuf;
    let mut dirs: Vec<PathBuf> = Vec::new();
    for var in ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"] {
        if let Some(v) = std::env::var_os(var) {
            let p = PathBuf::from(v);
            dirs.push(p.join("app/com.discordapp.Discord"));
            dirs.push(p.join("snap.discord"));
            dirs.push(p);
        }
    }
    dirs.push(PathBuf::from("/tmp"));
    let mut last_err = io::Error::new(io::ErrorKind::NotFound, "no discord ipc socket");
    for dir in dirs {
        for idx in 0..10 {
            let sock = dir.join(format!("discord-ipc-{idx}"));
            if !sock.exists() {
                continue;
            }
            match tokio::time::timeout(IO_TIMEOUT, tokio::net::UnixStream::connect(&sock)).await {
                Ok(Ok(s)) => return Ok(s),
                Ok(Err(e)) => last_err = e,
                Err(_) => last_err = io::Error::new(io::ErrorKind::TimedOut, "discord ipc connect timed out"),
            }
        }
    }
    Err(last_err)
}

#[cfg(not(any(windows, unix)))]
async fn open_ipc() -> io::Result<IpcStream> {
    Err(io::Error::new(io::ErrorKind::Unsupported, "discord ipc unsupported on this platform"))
}

/// Cancel-safe framed Discord IPC transport over any async byte stream.
#[allow(dead_code)]
struct FramedIpc<S> {
    stream: S,
    rx_buf: Vec<u8>,
}

#[allow(dead_code)]
impl<S: AsyncRead + AsyncWrite + Unpin> FramedIpc<S> {
    fn new(stream: S) -> Self {
        Self { stream, rx_buf: Vec::new() }
    }

    fn pop_buffered_frame(&mut self) -> io::Result<Option<(u32, Vec<u8>)>> {
        if self.rx_buf.len() < 8 {
            return Ok(None);
        }
        let hdr: [u8; 8] = self.rx_buf[..8].try_into().expect("checked 8 bytes");
        let (op, len) = decode_header(hdr);
        if len > MAX_FRAME_LEN {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "discord ipc frame too large"));
        }
        if self.rx_buf.len() < 8 + len {
            return Ok(None);
        }
        let payload = self.rx_buf[8..8 + len].to_vec();
        self.rx_buf.drain(..8 + len);
        Ok(Some((op, payload)))
    }

    /// Reads one complete IPC frame; cancel-safe across `tokio::select!` because
    /// partial bytes stay buffered in `self.rx_buf`.
    async fn read_frame(&mut self) -> io::Result<(u32, Vec<u8>)> {
        loop {
            if let Some(frame) = self.pop_buffered_frame()? {
                return Ok(frame);
            }
            let mut tmp = [0u8; 4096];
            let n = self.stream.read(&mut tmp).await?;
            if n == 0 {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "discord closed connection"));
            }
            self.rx_buf.extend_from_slice(&tmp[..n]);
        }
    }

    async fn read_frame_until(&mut self, deadline: tokio::time::Instant) -> io::Result<(u32, Vec<u8>)> {
        tokio::time::timeout_at(deadline, self.read_frame())
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "discord ipc read timed out"))?
    }

    async fn write_frame_until(&mut self, op: u32, payload: &[u8], deadline: tokio::time::Instant) -> io::Result<()> {
        let frame = encode_frame(op, payload);
        tokio::time::timeout_at(deadline, async {
            self.stream.write_all(&frame).await?;
            self.stream.flush().await
        })
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "discord ipc write timed out"))?
    }

    async fn handshake(&mut self, client_id: &str, timeout: Duration) -> io::Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        let handshake = serde_json::json!({ "v": 1, "client_id": client_id }).to_string();
        self.write_frame_until(OP_HANDSHAKE, handshake.as_bytes(), deadline).await?;
        let (op, payload) = self.read_frame_until(deadline).await?;
        if op == OP_CLOSE {
            let reason = String::from_utf8_lossy(&payload);
            log::warn!("discord rpc: handshake rejected: {reason}");
            return Err(io::Error::new(
                io::ErrorKind::ConnectionRefused,
                format!("discord closed handshake: {reason}"),
            ));
        }
        if op == OP_FRAME
            && let Ok(v) = serde_json::from_slice::<serde_json::Value>(&payload)
            && v.get("evt").and_then(|e| e.as_str()) == Some("ERROR")
        {
            let msg = v
                .get("data")
                .and_then(|d| d.get("message"))
                .and_then(|m| m.as_str())
                .unwrap_or("handshake error");
            return Err(io::Error::new(io::ErrorKind::ConnectionRefused, msg.to_owned()));
        }
        Ok(())
    }

    /// Sends `SET_ACTIVITY` and reads frames until the matching response nonce arrives,
    /// replying `OP_PONG` to interleaved `OP_PING`s and surfacing `"evt":"ERROR"` frames.
    async fn send_activity(
        &mut self,
        pid: u32,
        nonce: u64,
        presence: Option<&DiscordPresence>,
        timeout: Duration,
    ) -> io::Result<()> {
        const MAX_REPLY_FRAMES: usize = 16;
        let deadline = tokio::time::Instant::now() + timeout;
        let json = build_set_activity_json(pid, nonce, presence);
        self.write_frame_until(OP_FRAME, json.as_bytes(), deadline).await?;
        let expected_nonce = nonce.to_string();
        for _ in 0..MAX_REPLY_FRAMES {
            let (op, payload) = self.read_frame_until(deadline).await?;
            match op {
                OP_CLOSE => return Err(io::Error::new(io::ErrorKind::ConnectionReset, "discord closed connection")),
                OP_PING => {
                    self.write_frame_until(OP_PONG, &payload, deadline).await?;
                }
                OP_PONG => {}
                OP_FRAME => {
                    let v: serde_json::Value = serde_json::from_slice(&payload)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("bad discord json: {e}")))?;
                    let evt = v.get("evt").and_then(|e| e.as_str());
                    let got_nonce = v.get("nonce").and_then(|n| n.as_str());
                    if got_nonce == Some(expected_nonce.as_str()) {
                        if evt == Some("ERROR") {
                            let msg = v
                                .get("data")
                                .and_then(|d| d.get("message"))
                                .and_then(|m| m.as_str())
                                .unwrap_or("discord RPC error");
                            return Err(io::Error::other(format!("discord SET_ACTIVITY error: {msg}")));
                        }
                        return Ok(());
                    }
                    if evt == Some("ERROR") && got_nonce.is_none() {
                        let msg = v
                            .get("data")
                            .and_then(|d| d.get("message"))
                            .and_then(|m| m.as_str())
                            .unwrap_or("discord RPC error");
                        return Err(io::Error::other(format!("discord RPC error: {msg}")));
                    }
                }
                _ => {}
            }
        }
        Err(io::Error::new(io::ErrorKind::InvalidData, "discord ipc missing SET_ACTIVITY reply"))
    }

    async fn send_pong(&mut self, payload: &[u8], timeout: Duration) -> io::Result<()> {
        let deadline = tokio::time::Instant::now() + timeout;
        self.write_frame_until(OP_PONG, payload, deadline).await
    }

    async fn clear_and_close(mut self, pid: u32, nonce: u64) {
        let _ = self.send_activity(pid, nonce, None, CLEAR_TIMEOUT).await;
        let deadline = tokio::time::Instant::now() + CLEAR_TIMEOUT;
        let _ = self.write_frame_until(OP_CLOSE, b"{}", deadline).await;
    }
}

#[cfg(any(windows, unix))]
type Connection = FramedIpc<IpcStream>;

#[cfg(any(windows, unix))]
impl Connection {
    async fn connect(client_id: &str) -> io::Result<Self> {
        let stream = open_ipc().await?;
        let mut conn = Self::new(stream);
        conn.handshake(client_id, IO_TIMEOUT).await?;
        Ok(conn)
    }
}

#[cfg(not(any(windows, unix)))]
struct Connection;

#[cfg(not(any(windows, unix)))]
impl Connection {
    async fn connect(_client_id: &str) -> io::Result<Self> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "unsupported"))
    }
    async fn send_activity(
        &mut self,
        _pid: u32,
        _nonce: u64,
        _presence: Option<&DiscordPresence>,
        _timeout: Duration,
    ) -> io::Result<()> {
        Ok(())
    }
    async fn read_frame(&mut self) -> io::Result<(u32, Vec<u8>)> {
        std::future::pending().await
    }
    async fn send_pong(&mut self, _payload: &[u8], _timeout: Duration) -> io::Result<()> {
        Ok(())
    }
    async fn clear_and_close(self, _pid: u32, _nonce: u64) {}
}

async fn read_idle_frame(conn: &mut Option<Connection>) -> io::Result<(u32, Vec<u8>)> {
    match conn.as_mut() {
        Some(c) => c.read_frame().await,
        None => std::future::pending().await,
    }
}

fn rpc_thread(rx: mpsc::Receiver<DiscordCmd>, stop: Arc<AtomicBool>, stop_notify: Arc<Notify>) {
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_io()
        .enable_time()
        .build()
    else {
        return;
    };
    rt.block_on(rpc_loop(rx, stop, stop_notify));
}

#[allow(clippy::too_many_arguments)]
async fn try_push_cancellable(
    conn: &mut Option<Connection>,
    desired: &Option<DiscordPresence>,
    client_id: &str,
    pid: u32,
    nonce: &mut u64,
    backoff: &mut Duration,
    next_retry: &mut tokio::time::Instant,
    stop: &AtomicBool,
    stop_notify: &Notify,
) {
    // Register notification listener BEFORE checking the atomic flag to prevent lost wakeups.
    let stop_fut = stop_notify.notified();
    tokio::pin!(stop_fut);
    stop_fut.as_mut().enable();
    if stop.load(Ordering::Acquire) {
        return;
    }
    if conn.is_none() {
        if tokio::time::Instant::now() < *next_retry {
            return;
        }
        let res = tokio::select! {
            biased;
            _ = &mut stop_fut => return,
            r = Connection::connect(client_id) => r,
        };
        match res {
            Ok(c) => {
                log::debug!("discord rpc: connected");
                *conn = Some(c);
                *backoff = RECONNECT_MIN;
            }
            Err(e) => {
                log::debug!("discord rpc: connect skipped/failed ({e}), retry in {}s", backoff.as_secs());
                *next_retry = tokio::time::Instant::now() + *backoff;
                *backoff = (*backoff * 2).min(RECONNECT_MAX);
                return;
            }
        }
    }
    if let Some(c) = conn.as_mut() {
        *nonce = nonce.wrapping_add(1);
        let res = tokio::select! {
            biased;
            _ = &mut stop_fut => return,
            r = c.send_activity(pid, *nonce, desired.as_ref(), IO_TIMEOUT) => r,
        };
        if let Err(e) = res {
            log::debug!("discord rpc: send failed ({e}), will reconnect");
            *conn = None;
            *next_retry = tokio::time::Instant::now() + *backoff;
            *backoff = (*backoff * 2).min(RECONNECT_MAX);
        }
    }
}

async fn rpc_loop(mut rx: mpsc::Receiver<DiscordCmd>, stop: Arc<AtomicBool>, stop_notify: Arc<Notify>) {
    let pid = std::process::id();
    let mut enabled = false;
    let mut client_id = DEFAULT_APP_ID.to_owned();
    let mut desired: Option<DiscordPresence> = None;
    let mut conn: Option<Connection> = None;
    let mut nonce: u64 = 1;
    let mut backoff = RECONNECT_MIN;
    let mut next_retry = tokio::time::Instant::now();

    loop {
        let stop_fut = stop_notify.notified();
        tokio::pin!(stop_fut);
        stop_fut.as_mut().enable();
        if stop.load(Ordering::Acquire) {
            if let Some(c) = conn.take() {
                nonce = nonce.wrapping_add(1);
                c.clear_and_close(pid, nonce).await;
            }
            break;
        }
        let has_conn = conn.is_some();
        let want_retry = enabled && !has_conn && desired.is_some();
        tokio::select! {
            biased;
            _ = &mut stop_fut => {
                if let Some(c) = conn.take() {
                    nonce = nonce.wrapping_add(1);
                    c.clear_and_close(pid, nonce).await;
                }
                break;
            }
            msg = rx.recv() => match msg {
                Some(DiscordCmd::Configure { enabled: en, client_id: cid }) => {
                    let cid_changed = cid != client_id;
                    client_id = cid;
                    if !en {
                        enabled = false;
                        desired = None;
                        if let Some(c) = conn.take() {
                            nonce = nonce.wrapping_add(1);
                            c.clear_and_close(pid, nonce).await;
                        }
                    } else {
                        let was_off = !enabled;
                        enabled = true;
                        if cid_changed
                            && let Some(c) = conn.take()
                        {
                            nonce = nonce.wrapping_add(1);
                            c.clear_and_close(pid, nonce).await;
                        }
                        if was_off || cid_changed {
                            backoff = RECONNECT_MIN;
                            next_retry = tokio::time::Instant::now();
                        }
                        if desired.is_some() {
                            try_push_cancellable(
                                &mut conn, &desired, &client_id, pid, &mut nonce,
                                &mut backoff, &mut next_retry, &stop, &stop_notify,
                            ).await;
                        }
                    }
                }
                Some(DiscordCmd::Presence(p)) => {
                    desired = p;
                    if enabled && (conn.is_some() || desired.is_some()) {
                        try_push_cancellable(
                            &mut conn, &desired, &client_id, pid, &mut nonce,
                            &mut backoff, &mut next_retry, &stop, &stop_notify,
                        ).await;
                    }
                }
                Some(DiscordCmd::Shutdown) | None => {
                    if let Some(c) = conn.take() {
                        nonce = nonce.wrapping_add(1);
                        c.clear_and_close(pid, nonce).await;
                    }
                    break;
                }
            },
            idle = read_idle_frame(&mut conn), if has_conn => match idle {
                Ok((OP_PING, payload)) => {
                    if let Some(c) = conn.as_mut()
                        && let Err(e) = c.send_pong(&payload, IO_TIMEOUT).await
                    {
                        log::debug!("discord rpc: idle pong failed ({e}), will reconnect");
                        conn = None;
                        next_retry = tokio::time::Instant::now() + backoff;
                        backoff = (backoff * 2).min(RECONNECT_MAX);
                    }
                }
                Ok((OP_CLOSE, _)) => {
                    log::debug!("discord rpc: peer closed idle connection, will reconnect");
                    conn = None;
                    next_retry = tokio::time::Instant::now() + backoff;
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
                Ok((OP_FRAME, payload)) => {
                    if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&payload)
                        && v.get("evt").and_then(|e| e.as_str()) == Some("ERROR")
                    {
                        log::debug!("discord rpc: idle error frame: {}", String::from_utf8_lossy(&payload));
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    log::debug!("discord rpc: idle read failed ({e}), will reconnect");
                    conn = None;
                    next_retry = tokio::time::Instant::now() + backoff;
                    backoff = (backoff * 2).min(RECONNECT_MAX);
                }
            },
            _ = tokio::time::sleep_until(next_retry), if want_retry => {
                try_push_cancellable(
                    &mut conn, &desired, &client_id, pid, &mut nonce,
                    &mut backoff, &mut next_retry, &stop, &stop_notify,
                ).await;
            }
        }
    }
}

// ---- Web cover & link resolution for Discord -----------------------------

const ART_CACHE_PREFIX: &str = "discord.art.v2.";
const ART_HIT_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;
const ART_MISS_TTL_MS: i64 = 12 * 60 * 60 * 1000;
const MAX_BUTTON_URL_LEN: usize = 512;
const CJK_DURATION_SLACK_SECS: u32 = 6;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CachedDiscordArt {
    cover_url: Option<String>,
    deezer_url: Option<String>,
}

struct DiscordArtQuery {
    track_id: TrackId,
    artist: String,
    title: String,
    album: Option<String>,
    duration_ms: Option<u32>,
    isrc: Option<String>,
    artist_aliases: Vec<String>,
    remotes: Vec<RemoteId>,
    release_mbid: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ItunesHit {
    artist_name: String,
    track_name: String,
    collection_name: Option<String>,
    track_time_millis: Option<u64>,
    artwork_url100: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct ItunesSearchRaw {
    results: Vec<ItunesHit>,
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn norm_title(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars().flat_map(char::to_lowercase) {
        let c = if c == 'ё' { 'е' } else { c };
        if c.is_alphanumeric() {
            out.push(c);
        } else if !out.ends_with(' ') && !out.is_empty() {
            out.push(' ');
        }
    }
    out.trim_end().to_owned()
}

fn titles_match(want: &str, got: &str) -> bool {
    let a = norm_title(want);
    let b = norm_title(got);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    if a == b || b.starts_with(&format!("{a} ")) || a.starts_with(&format!("{b} ")) {
        return true;
    }
    let ka = title_key(want).base;
    let kb = title_key(got).base;
    if ka.is_empty() || kb.is_empty() {
        return false;
    }
    ka == kb || kb.starts_with(&format!("{ka} ")) || ka.starts_with(&format!("{kb} "))
}

fn contains_cjk(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x3040..=0x30FF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF))
}

fn albums_match(want: Option<&str>, got: Option<&str>) -> bool {
    let (Some(w), Some(g)) = (want, got) else {
        return false;
    };
    let kw = album_key(w);
    let kg = album_key(g);
    !kw.is_empty()
        && !kg.is_empty()
        && (kw == kg || kg.starts_with(&format!("{kw} ")) || kw.starts_with(&format!("{kg} ")))
}

/// Splits a multi-artist credit string (e.g. `"Daft Punk feat. Pharrell, Nile Rodgers"`)
/// into normalized [`artist_key`] tokens without allowing arbitrary substring matches.
fn artist_credit_keys(raw: &str) -> Vec<String> {
    let mut keys = Vec::new();
    for piece in raw.split([',', ';', '&', '/', '×']) {
        let mut current: Vec<&str> = Vec::new();
        for word in piece.split_whitespace() {
            let low = word.to_ascii_lowercase();
            if matches!(low.as_str(), "feat." | "feat" | "ft." | "ft" | "featuring" | "vs." | "vs") {
                if !current.is_empty() {
                    let k = artist_key(&current.join(" "));
                    if !k.is_empty() {
                        keys.push(k);
                    }
                    current.clear();
                }
            } else {
                current.push(word);
            }
        }
        if !current.is_empty() {
            let k = artist_key(&current.join(" "));
            if !k.is_empty() {
                keys.push(k);
            }
        }
    }
    keys
}

/// Strict artist comparison for Discord cover art lookup: rejects empty inputs
/// and avoids false substring matches (e.g. `"Air"` never matches `"Air Supply"`),
/// while allowing cross-script equivalents via [`nikgob_core::names::same_name`].
fn artists_match(want: &str, got: &str) -> bool {
    let want_k = artist_key(want);
    let got_k = artist_key(got);
    if want_k.is_empty() || got_k.is_empty() {
        return false;
    }
    if want_k == got_k || nikgob_core::names::same_name(want, got) {
        return true;
    }
    let want_parts = artist_credit_keys(want);
    let got_parts = artist_credit_keys(got);
    if want_parts.is_empty() || got_parts.is_empty() {
        return false;
    }
    want_parts[0] == got_parts[0]
        || want_parts.iter().any(|w| w == &got_k)
        || got_parts.iter().any(|g| g == &want_k)
}

fn artists_match_with_aliases(want: &str, aliases: &[String], got: &str) -> bool {
    if artists_match(want, got) {
        return true;
    }
    aliases
        .iter()
        .any(|alias| !alias.trim().is_empty() && artists_match(alias, got))
}

fn deezer_best_cover(t: &DeezerTrack) -> Option<String> {
    let album = t.album.as_ref()?;
    [
        album.cover_xl.as_deref(),
        album.cover_big.as_deref(),
        album.cover_medium.as_deref(),
        album.cover_small.as_deref(),
    ]
    .into_iter()
    .flatten()
    .map(str::trim)
    .find(|u| is_discord_cover_url(u))
    .map(str::to_owned)
}

fn pick_deezer_hit<'a>(
    hits: &'a [DeezerTrack],
    title: &str,
    artist: &str,
    aliases: &[String],
    album: Option<&str>,
    duration_ms: Option<u32>,
) -> Option<&'a DeezerTrack> {
    // Pass 1: exact title + artist match (preferring one with a usable Discord cover URL).
    let exact: Vec<&DeezerTrack> = hits
        .iter()
        .filter(|t| titles_match(title, &t.title) && artists_match_with_aliases(artist, aliases, t.artist_name()))
        .collect();
    if let Some(&hit) = exact.iter().find(|t| deezer_best_cover(t).is_some()).or_else(|| exact.first()) {
        return Some(hit);
    }
    // Pass 2: CJK cross-script titles (e.g. "怪獣" by "sakanaction" -> "Kaiju" by "Sakanaction").
    let cjk = contains_cjk(title) || contains_cjk(artist) || aliases.iter().any(|a| contains_cjk(a));
    if !cjk {
        return None;
    }
    let artist_hits: Vec<&DeezerTrack> = hits
        .iter()
        .filter(|t| artists_match_with_aliases(artist, aliases, t.artist_name()))
        .collect();
    if artist_hits.is_empty() {
        return None;
    }
    if let Some(want_s) = duration_ms.filter(|&ms| ms > 0).map(|ms| (ms + 500) / 1000) {
        let dur_hits: Vec<&DeezerTrack> = artist_hits
            .iter()
            .copied()
            .filter(|t| t.duration.is_some_and(|d| d.abs_diff(want_s) <= CJK_DURATION_SLACK_SECS))
            .collect();
        return dur_hits
            .iter()
            .copied()
            .find(|t| deezer_best_cover(t).is_some())
            .or_else(|| dur_hits.first().copied());
    }
    let album_hits: Vec<&DeezerTrack> = artist_hits
        .iter()
        .copied()
        .filter(|t| albums_match(album, t.album.as_ref().map(|a| a.title.as_str())))
        .collect();
    if let Some(&hit) = album_hits.iter().find(|t| deezer_best_cover(t).is_some()).or_else(|| album_hits.first()) {
        return Some(hit);
    }
    (artist_hits.len() == 1).then_some(artist_hits[0])
}

fn itunes_sized_cover(hit: &ItunesHit) -> Option<String> {
    let raw = hit.artwork_url100.as_deref()?.trim();
    if raw.is_empty() {
        return None;
    }
    let upgraded = nikgob_metadata::itunes::sized_artwork(raw, 600);
    if is_discord_cover_url(&upgraded) {
        Some(upgraded)
    } else if is_discord_cover_url(raw) {
        Some(raw.to_owned())
    } else {
        None
    }
}

fn pick_itunes_cover(
    hits: &[ItunesHit],
    title: &str,
    artist: &str,
    aliases: &[String],
    album: Option<&str>,
    duration_ms: Option<u32>,
) -> Option<String> {
    if let Some(url) = hits
        .iter()
        .filter(|h| titles_match(title, &h.track_name) && artists_match_with_aliases(artist, aliases, &h.artist_name))
        .find_map(itunes_sized_cover)
    {
        return Some(url);
    }
    let cjk = contains_cjk(title) || contains_cjk(artist) || aliases.iter().any(|a| contains_cjk(a));
    if !cjk {
        return None;
    }
    let artist_hits: Vec<&ItunesHit> = hits
        .iter()
        .filter(|h| artists_match_with_aliases(artist, aliases, &h.artist_name))
        .collect();
    if let Some(want_ms) = duration_ms.filter(|&ms| ms > 0).map(u64::from) {
        return artist_hits
            .iter()
            .filter(|h| h.track_time_millis.is_some_and(|d| d.abs_diff(want_ms) <= u64::from(CJK_DURATION_SLACK_SECS) * 1000))
            .find_map(|h| itunes_sized_cover(h));
    }
    artist_hits
        .iter()
        .filter(|h| albums_match(album, h.collection_name.as_deref()))
        .find_map(|h| itunes_sized_cover(h))
        .or_else(|| (artist_hits.len() == 1).then(|| itunes_sized_cover(artist_hits[0])).flatten())
}

fn is_transient_source_err(e: &SourceError) -> bool {
    matches!(e, SourceError::Unreachable(_) | SourceError::Blocked(_) | SourceError::RateLimited { .. })
        || matches!(e, SourceError::Http { status } if *status >= 500 || *status == 429)
}

fn is_transient_meta_err(e: &MetadataError) -> bool {
    !matches!(e, MetadataError::NotFound | MetadataError::InvalidArgument(_))
}

fn percent_encode_into(s: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 0x0F) as usize] as char);
        }
    }
}

fn encoded_len(s: &str) -> usize {
    s.bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') { 1 } else { 3 })
        .sum()
}

fn param_encoded_len(key: &str, val: &str) -> usize {
    let val = val.trim();
    if val.is_empty() {
        0
    } else {
        1 + key.len() + 1 + encoded_len(val)
    }
}

fn push_param_fitted(out: &mut String, first: &mut bool, sep: char, key: &str, val: &str, max_bytes: usize) {
    let val = val.trim();
    if val.is_empty() {
        return;
    }
    let prefix_len = 1 + key.len() + 1;
    if max_bytes <= prefix_len {
        return;
    }
    let budget = max_bytes - prefix_len;
    if encoded_len(val) <= budget {
        out.push(if *first { sep } else { '&' });
        out.push_str(key);
        out.push('=');
        percent_encode_into(val, out);
        *first = false;
        return;
    }
    const ELLIPSIS: &str = "…";
    const ELLIPSIS_ENC_LEN: usize = 9;
    let limit = budget.saturating_sub(ELLIPSIS_ENC_LEN);
    let mut used = 0usize;
    let mut end_byte = 0usize;
    for (idx, ch) in val.char_indices() {
        let mut tmp = [0u8; 4];
        let enc = encoded_len(ch.encode_utf8(&mut tmp));
        if used + enc > limit {
            break;
        }
        used += enc;
        end_byte = idx + ch.len_utf8();
    }
    let prefix = val[..end_byte].trim_end();
    if prefix.is_empty() {
        return;
    }
    out.push(if *first { sep } else { '&' });
    out.push_str(key);
    out.push('=');
    percent_encode_into(prefix, out);
    percent_encode_into(ELLIPSIS, out);
    *first = false;
}

/// Builds a compact M3E universal share URL guaranteed to fit Discord's 512-byte button URL limit.
///
/// Prioritizes `kind`, `url`, and streaming buttons (`sp`, `yt`, `dz`, `sc`) so
/// long Cyrillic titles never strip streaming links, then budgets and truncates
/// `t` and `a` cleanly within the remaining space before optional `al`/`img`.
pub fn build_discord_share_url(
    base: &str,
    title: &str,
    artist: &str,
    album: Option<&str>,
    cover_url: Option<&str>,
    links: &[(Service, String)],
) -> Option<String> {
    let base = base.trim();
    if !(base.starts_with("https://") || base.starts_with("http://")) || base.len() >= MAX_BUTTON_URL_LEN {
        return None;
    }
    let sep = if base.contains('?') { '&' } else { '?' };
    let mut out = String::with_capacity(MAX_BUTTON_URL_LEN.min(base.len() + 256));
    out.push_str(base);
    let mut first = true;
    let mut try_push_exact = |k: &str, v: &str| {
        let v = v.trim();
        if v.is_empty() {
            return;
        }
        let mut piece = String::with_capacity(k.len() + v.len() + 8);
        piece.push(if first { sep } else { '&' });
        piece.push_str(k);
        piece.push('=');
        percent_encode_into(v, &mut piece);
        if out.len() + piece.len() <= MAX_BUTTON_URL_LEN {
            out.push_str(&piece);
            first = false;
        }
    };

    // 1. Essential routing & streaming buttons first so long UTF-8 titles cannot evict them.
    try_push_exact("kind", "track");
    if let Some((_, primary_url)) = links.first() {
        try_push_exact("url", primary_url);
    }
    for (svc, url) in links {
        let key = match svc {
            Service::Spotify => "sp",
            Service::Youtube => "yt",
            Service::Deezer => "dz",
            Service::Soundcloud => "sc",
        };
        try_push_exact(key, url);
    }

    // 2. Budget remaining space between title (`t`) and artist (`a`), truncating cleanly if needed.
    let remaining = MAX_BUTTON_URL_LEN.saturating_sub(out.len());
    let t_need = param_encoded_len("t", title);
    let a_need = param_encoded_len("a", artist);
    let (t_budget, a_budget) = if t_need + a_need <= remaining {
        (t_need, a_need)
    } else if t_need == 0 {
        (0, remaining)
    } else if a_need == 0 {
        (remaining, 0)
    } else {
        let t_share = (remaining * 3) / 5;
        let a_share = remaining - t_share;
        if t_need < t_share {
            (t_need, remaining - t_need)
        } else if a_need < a_share {
            (remaining - a_need, a_need)
        } else {
            (t_share, a_share)
        }
    };
    push_param_fitted(&mut out, &mut first, sep, "t", title, t_budget);
    push_param_fitted(&mut out, &mut first, sep, "a", artist, a_budget);

    // 3. Optional metadata (album & full cover URL) only if space remains.
    let mut try_push_tail = |k: &str, v: &str| {
        let v = v.trim();
        if v.is_empty() {
            return;
        }
        let mut piece = String::with_capacity(k.len() + v.len() + 8);
        piece.push(if first { sep } else { '&' });
        piece.push_str(k);
        piece.push('=');
        percent_encode_into(v, &mut piece);
        if out.len() + piece.len() <= MAX_BUTTON_URL_LEN {
            out.push_str(&piece);
            first = false;
        }
    };
    if let Some(al) = album {
        try_push_tail("al", al);
    }
    if let Some(img) = cover_url.filter(|u| u.starts_with("https://") || u.starts_with("http://")) {
        try_push_tail("img", img);
    }
    (!first && out.len() <= MAX_BUTTON_URL_LEN).then_some(out)
}

fn track_web_url(service: Service, id: &str) -> Option<String> {
    let id = id.trim();
    if id.is_empty() {
        return None;
    }
    match service {
        Service::Spotify => Some(format!("https://open.spotify.com/track/{id}")),
        Service::Youtube => Some(format!("https://music.youtube.com/watch?v={id}")),
        Service::Deezer => Some(format!("https://www.deezer.com/track/{id}")),
        Service::Soundcloud => None,
    }
}

// ---- Worker integration --------------------------------------------------

impl crate::Worker {
    /// Syncs Discord RPC enablement, custom app id, and share page URL from current prefs/settings.
    pub(crate) fn discord_sync_prefs(&mut self) {
        let enabled = self.state.read().prefs.discord_rpc;
        let meta = if enabled {
            self.settings_path
                .as_deref()
                .and_then(|p| nikgob_core::settings::Settings::load(p).ok())
                .map(|s| s.metadata)
        } else {
            None
        };
        let custom_id = meta.as_ref().and_then(|m| m.discord_app_id.clone());
        self.discord.share_page_url = meta
            .and_then(|m| m.share_page_url)
            .map(|u| u.trim().to_owned())
            .filter(|u| u.starts_with("https://") || u.starts_with("http://"));
        self.discord.configure(enabled, custom_id.as_deref());
        self.discord_update();
    }

    /// Re-reads `discord_app_id` / `share_page_url` and refreshes localized Discord button labels.
    pub(crate) fn discord_refresh_settings(&mut self) {
        self.discord_sync_prefs();
    }

    fn discord_http(&mut self, contact: &str) -> Option<Http> {
        if let Some((cached, http)) = &self.discord.art_http
            && cached == contact
        {
            return Some(http.clone());
        }
        let http = Http::new(&MetadataConfig::new(contact.to_owned())).ok()?;
        self.discord.art_http = Some((contact.to_owned(), http.clone()));
        Some(http)
    }

    /// Publishes the current playback state (or clears it when paused/stopped/guest) to Discord.
    pub(crate) fn discord_update(&mut self) {
        if !self.state.read().prefs.discord_rpc {
            self.discord.update(None);
            return;
        }
        // Never leak guest sessions to the owner's Discord status.
        if self.play_actor == Some(nikgob_core::settings::ApiActor::Guest) {
            self.discord.update(None);
            return;
        }
        if self.status != nikgob_view::Status::Playing {
            self.discord.update(None);
            return;
        }
        let Some(entry) = self.playing else {
            self.discord.update(None);
            return;
        };
        let Ok(Some(row)) = self.lib.get_track_row(entry.track) else {
            self.discord.update(None);
            return;
        };
        let pos = self.position_now();
        let now_unix_s = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let speed = self.speed.max(0.25);
        let elapsed_real_s = (pos.as_secs_f64() / speed).round() as i64;
        let start_epoch_s = now_unix_s.saturating_sub(elapsed_real_s);
        let end_epoch_s = row.duration_ms.filter(|&ms| ms > 0).map(|ms| {
            let total_real_s = (f64::from(ms) / 1000.0 / speed).round() as i64;
            start_epoch_s.saturating_add(total_real_s.max(1))
        });

        let row_cover_ref = row.cover_ref.clone();

        // Check already-cached web covers in order before any network lookup:
        // 1) row.cover_ref
        let mut cover_url = row_cover_ref
            .as_deref()
            .filter(|u| is_discord_cover_url(u))
            .map(|u| u.trim().to_owned());
        // 2) player.current.cover.web_url()
        if cover_url.is_none() {
            cover_url = self
                .state
                .read()
                .player
                .current
                .as_ref()
                .filter(|t| t.id == entry.track)
                .and_then(|t| t.cover.as_ref())
                .and_then(|c| c.web_url())
                .filter(|u| is_discord_cover_url(u))
                .map(|u| u.trim().to_owned());
        }
        // 3) better_covers cache (release then track)
        if cover_url.is_none() {
            cover_url = row
                .release_id
                .and_then(|rid| {
                    crate::better_covers::cached(
                        &self.lib,
                        crate::better_covers::Target::Release(rid),
                        row_cover_ref.as_deref(),
                    )
                })
                .filter(|u| is_discord_cover_url(u))
                .or_else(|| {
                    crate::better_covers::cached(
                        &self.lib,
                        crate::better_covers::Target::Track(entry.track),
                        None,
                    )
                    .filter(|u| is_discord_cover_url(u))
                })
                .map(|u| u.trim().to_owned());
        }
        // 4) hd_covers cache for the release
        if cover_url.is_none()
            && let Some(rid) = row.release_id
        {
            cover_url = crate::hd_covers::cached(&self.lib, rid)
                .filter(|u| is_discord_cover_url(u))
                .map(|u| u.trim().to_owned());
        }

        let mut remotes = self
            .lib
            .external_ids(EntityKind::Track, *entry.track.as_uuid())
            .unwrap_or_default();
        remotes.sort_by_key(|r| r.service.source_kind().priority());

        // 5) stream_covers cache for any linked YouTube ID
        if cover_url.is_none() {
            for r in remotes.iter().filter(|r| r.service == Service::Youtube) {
                if let Some(u) = crate::stream_covers::cached(&self.lib, &r.id)
                    .filter(|u| is_discord_cover_url(u))
                {
                    cover_url = Some(u.trim().to_owned());
                    break;
                }
            }
        }

        // 6) streaming.known cover_url + streaming links
        let mut links: Vec<(Service, String)> = Vec::new();
        for r in &remotes {
            if cover_url.is_none() {
                cover_url = self
                    .streaming
                    .known
                    .get(r)
                    .and_then(|t| t.cover_url.as_deref())
                    .filter(|u| is_discord_cover_url(u))
                    .map(|u| u.trim().to_owned());
            }
            if !links.iter().any(|(s, _)| *s == r.service) {
                let url = self
                    .service(r.service)
                    .map(|svc| svc.web_url(EntityKind::Track, &r.id))
                    .or_else(|| track_web_url(r.service, &r.id));
                if let Some(u) = url {
                    links.push((r.service, u));
                }
            }
        }

        // 7) SQLite `discord.art.v2.<track_id>` cache, or kick off one background lookup.
        let cache_key = format!("{ART_CACHE_PREFIX}{}", entry.track);
        let cached_fresh = match self.lib.cache_get(&cache_key) {
            Ok(Some((ts_ms, raw))) => serde_json::from_str::<CachedDiscordArt>(&raw).ok().and_then(|art| {
                let ttl = if art.cover_url.is_some() || art.deezer_url.is_some() {
                    ART_HIT_TTL_MS
                } else {
                    ART_MISS_TTL_MS
                };
                (unix_now_ms().saturating_sub(ts_ms) < ttl).then_some(art)
            }),
            _ => None,
        };
        if let Some(art) = cached_fresh {
            if cover_url.is_none() {
                cover_url = art
                    .cover_url
                    .filter(|u| is_discord_cover_url(u))
                    .map(|u| u.trim().to_owned());
            }
            if let Some(dz) = art.deezer_url
                && !links.iter().any(|(s, _)| *s == Service::Deezer)
            {
                links.push((Service::Deezer, dz));
            }
        } else if (cover_url.is_none() || links.is_empty())
            && !self.effective_offline()
            && !cfg!(test)
            && !row.title.trim().is_empty()
            && !row.artist.trim().is_empty()
            && self.discord.art_in_flight.insert(entry.track)
        {
            let track_opt = self.lib.get_track(entry.track).ok().flatten();
            let isrc = track_opt.as_ref().and_then(|t| t.isrc.clone());
            let mut artist_aliases = track_opt
                .as_ref()
                .map(|t| self.artist_names(t))
                .unwrap_or_default();
            if let Some(t) = &track_opt {
                for aid in t.artist_credit.artist_ids() {
                    if let Some(latin) = self
                        .lib
                        .artist_latin(aid)
                        .ok()
                        .flatten()
                        .and_then(|l| l.name)
                        .filter(|n| !n.trim().is_empty())
                    {
                        artist_aliases.push(latin);
                    }
                }
            }
            artist_aliases.sort();
            artist_aliases.dedup();
            let release_mbid = row
                .release_id
                .and_then(|rid| self.lib.get_release(rid).ok().flatten())
                .and_then(|r| r.mbid);
            let query = DiscordArtQuery {
                track_id: entry.track,
                artist: row.artist.clone(),
                title: row.title.clone(),
                album: row.album.clone().filter(|a| !a.trim().is_empty()),
                duration_ms: row.duration_ms,
                isrc,
                artist_aliases,
                remotes,
                release_mbid,
            };
            self.fetch_discord_art(query);
        }

        let album = row.album.filter(|a| !a.trim().is_empty());
        let loc = self.locale();
        let button = if let Some(base) = self.discord.share_page_url.as_deref() {
            build_discord_share_url(base, &row.title, &row.artist, album.as_deref(), cover_url.as_deref(), &links)
                .map(|url| (activity_in(loc).discord_open_track.to_owned(), url))
        } else {
            links
                .first()
                .map(|(svc, url)| (fmt_discord_listen_on_in(loc, svc.display_name()), url.clone()))
        };

        self.discord.update(Some(DiscordPresence {
            title: row.title,
            artist: row.artist,
            album,
            cover_url,
            playing: true,
            start_epoch_s: Some(start_epoch_s),
            end_epoch_s,
            button,
        }));
    }

    fn fetch_discord_art(&mut self, query: DiscordArtQuery) {
        let contact = self.state.read().prefs.metadata_contact.clone();
        let http = self.discord_http(&contact);
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let track_id = query.track_id;
            let mut art = CachedDiscordArt::default();
            let mut had_error = false;
            let web = nikgob_sources::http::client();

            // 1) ISRC lookup on Deezer first (exact match regardless of Kanji vs Romaji).
            if let Some(raw_isrc) = query.isrc.as_deref() {
                let clean: String = raw_isrc
                    .chars()
                    .filter(char::is_ascii_alphanumeric)
                    .map(|c| c.to_ascii_uppercase())
                    .collect();
                if clean.len() == 12 {
                    let url = format!("https://api.deezer.com/track/isrc:{clean}");
                    match nikgob_sources::http::get_json::<serde_json::Value>(&web, &url).await {
                        Ok(v) => {
                            if let Some(err) = v.get("error") {
                                let code = err.get("code").and_then(serde_json::Value::as_i64);
                                if matches!(code, Some(4 | 100)) {
                                    had_error = true;
                                }
                            } else if let Ok(track) = serde_json::from_value::<DeezerTrack>(v) {
                                art.cover_url = deezer_best_cover(&track);
                                if track.id > 0 {
                                    art.deezer_url = Some(format!("https://www.deezer.com/track/{}", track.id));
                                }
                            }
                        }
                        Err(e) => {
                            log::debug!("discord art: deezer isrc lookup failed: {e}");
                            if is_transient_source_err(&e) {
                                had_error = true;
                            }
                        }
                    }
                }
            }

            let dz = http.as_ref().map(|h| Deezer::new(h.clone()));

            // 2) Direct linked external_ids (Deezer track, Spotify oEmbed).
            if art.cover_url.is_none() || art.deezer_url.is_none() {
                if let Some(dz) = dz.as_ref() {
                    for r in query.remotes.iter().filter(|r| r.service == Service::Deezer) {
                        let Ok(dz_id) = r.id.trim().parse::<u64>() else {
                            continue;
                        };
                        match dz.track(dz_id).await {
                            Ok(track) => {
                                if art.cover_url.is_none() {
                                    art.cover_url = deezer_best_cover(&track);
                                }
                                if art.deezer_url.is_none() && track.id > 0 {
                                    art.deezer_url = Some(format!("https://www.deezer.com/track/{}", track.id));
                                }
                                if art.cover_url.is_some() {
                                    break;
                                }
                            }
                            Err(e) => {
                                log::debug!("discord art: deezer linked track {dz_id} failed: {e}");
                                if is_transient_meta_err(&e) {
                                    had_error = true;
                                }
                            }
                        }
                    }
                }
            }
            if art.cover_url.is_none() {
                for r in query.remotes.iter().filter(|r| r.service == Service::Spotify) {
                    let sp_id = r.id.trim();
                    if sp_id.is_empty() || !sp_id.chars().all(|c| c.is_ascii_alphanumeric()) {
                        continue;
                    }
                    let url = format!("https://open.spotify.com/oembed?url=https%3A%2F%2Fopen.spotify.com%2Ftrack%2F{sp_id}");
                    match nikgob_sources::http::get_json::<serde_json::Value>(&web, &url).await {
                        Ok(v) => {
                            if let Some(thumb) = v
                                .get("thumbnail_url")
                                .and_then(serde_json::Value::as_str)
                                .map(str::trim)
                                .filter(|u| is_discord_cover_url(u))
                            {
                                art.cover_url = Some(thumb.to_owned());
                                break;
                            }
                        }
                        Err(e) => {
                            log::debug!("discord art: spotify oembed {sp_id} failed: {e}");
                            if is_transient_source_err(&e) {
                                had_error = true;
                            }
                        }
                    }
                }
            }

            // 3) Improved Deezer text search + CJK cross-script support.
            if art.cover_url.is_none() || art.deezer_url.is_none() {
                if let Some(dz) = dz.as_ref() {
                    let mut picked: Option<DeezerTrack> = None;
                    match dz.search_track(Some(&query.artist), &query.title, 10).await {
                        Ok(hits) => {
                            picked = pick_deezer_hit(
                                &hits,
                                &query.title,
                                &query.artist,
                                &query.artist_aliases,
                                query.album.as_deref(),
                                query.duration_ms,
                            )
                            .cloned();
                        }
                        Err(e) => {
                            log::debug!("discord art: deezer track search failed: {e}");
                            if is_transient_meta_err(&e) {
                                had_error = true;
                            }
                        }
                    }
                    if picked.is_none() {
                        match dz.search_raw(&format!("{} {}", query.artist, query.title), 10).await {
                            Ok(hits) => {
                                picked = pick_deezer_hit(
                                    &hits,
                                    &query.title,
                                    &query.artist,
                                    &query.artist_aliases,
                                    query.album.as_deref(),
                                    query.duration_ms,
                                )
                                .cloned();
                            }
                            Err(e) => {
                                log::debug!("discord art: deezer raw search failed: {e}");
                                if is_transient_meta_err(&e) {
                                    had_error = true;
                                }
                            }
                        }
                    }
                    if picked.is_none() && contains_cjk(&query.artist) {
                        if let Some(latin_alias) = query
                            .artist_aliases
                            .iter()
                            .find(|a| !a.trim().is_empty() && nikgob_core::names::is_latin(a))
                        {
                            match dz.search_raw(&format!("{latin_alias} {}", query.title), 10).await {
                                Ok(hits) => {
                                    picked = pick_deezer_hit(
                                        &hits,
                                        &query.title,
                                        &query.artist,
                                        &query.artist_aliases,
                                        query.album.as_deref(),
                                        query.duration_ms,
                                    )
                                    .cloned();
                                }
                                Err(e) => {
                                    log::debug!("discord art: deezer alias raw search failed: {e}");
                                    if is_transient_meta_err(&e) {
                                        had_error = true;
                                    }
                                }
                            }
                        }
                    }
                    if let Some(hit) = picked {
                        if art.cover_url.is_none() {
                            art.cover_url = deezer_best_cover(&hit);
                        }
                        if art.deezer_url.is_none() && hit.id > 0 {
                            art.deezer_url = Some(format!("https://www.deezer.com/track/{}", hit.id));
                        }
                    }
                } else {
                    had_error = true;
                }
            }

            // 4) iTunes Search API fallback (using country=JP when CJK is present).
            if art.cover_url.is_none() {
                let term = format!("{} {}", query.artist, query.title);
                let mut url = String::from("https://itunes.apple.com/search?term=");
                percent_encode_into(&term, &mut url);
                url.push_str("&entity=song&limit=10");
                let cjk = contains_cjk(&query.title)
                    || contains_cjk(&query.artist)
                    || query.artist_aliases.iter().any(|a| contains_cjk(a));
                if cjk {
                    url.push_str("&country=JP");
                }
                match nikgob_sources::http::get_json::<ItunesSearchRaw>(&web, &url).await {
                    Ok(raw) => {
                        art.cover_url = pick_itunes_cover(
                            &raw.results,
                            &query.title,
                            &query.artist,
                            &query.artist_aliases,
                            query.album.as_deref(),
                            query.duration_ms,
                        );
                    }
                    Err(e) => {
                        log::debug!("discord art: itunes search failed: {e}");
                        if is_transient_source_err(&e) {
                            had_error = true;
                        }
                    }
                }
            }

            // 4b) Cover Art Archive via release MBID if still missing.
            if art.cover_url.is_none()
                && let Some(mbid) = query.release_mbid.as_deref().map(str::trim).filter(|m| !m.is_empty())
                && let Some(http) = http.as_ref()
            {
                let caa = CoverArtArchive::new(http.clone());
                match caa.front_cover(&CoverTarget::Release(mbid.to_owned())).await {
                    Ok(Some(img)) => {
                        let u = img.url_for(500).trim();
                        if is_discord_cover_url(u) {
                            art.cover_url = Some(u.to_owned());
                        }
                    }
                    Ok(None) => {}
                    Err(e) => {
                        log::debug!("discord art: caa lookup failed: {e}");
                        if is_transient_meta_err(&e) {
                            had_error = true;
                        }
                    }
                }
            }

            // 5) YouTube thumbnail last-resort fallback.
            if art.cover_url.is_none()
                && let Some(yt_id) = query
                    .remotes
                    .iter()
                    .find(|r| r.service == Service::Youtube)
                    .map(|r| r.id.trim())
                    .filter(|id| !id.is_empty())
            {
                let yt_url = format!("https://i.ytimg.com/vi/{yt_id}/hqdefault.jpg");
                if is_discord_cover_url(&yt_url) {
                    art.cover_url = Some(yt_url);
                }
            }

            // Never poison the negative cache on transient HTTP/network/client errors.
            let found = art.cover_url.is_some() || art.deezer_url.is_some();
            if found || !had_error {
                let key = format!("{ART_CACHE_PREFIX}{track_id}");
                if let Ok(json) = serde_json::to_string(&art) {
                    let _ = lib.cache_put(&key, unix_now_ms(), &json);
                }
            }
            let _ = later.send(crate::Later::new("discord art", move |w| {
                w.discord.art_in_flight.remove(&track_id);
                if w.playing.is_some_and(|e| e.track == track_id) {
                    w.discord_update();
                }
            }));
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ipc_frame_roundtrips() {
        let payload = br#"{"v":1,"client_id":"123"}"#;
        let frame = encode_frame(OP_HANDSHAKE, payload);
        assert_eq!(frame.len(), 8 + payload.len());
        let hdr: [u8; 8] = frame[..8].try_into().unwrap();
        let (op, len) = decode_header(hdr);
        assert_eq!(op, OP_HANDSHAKE);
        assert_eq!(len, payload.len());
        assert_eq!(&frame[8..], payload);
    }

    #[test]
    fn activity_json_formats_listening_and_clear() {
        let p = DiscordPresence {
            title: "X".into(),
            artist: "Кино".into(),
            album: Some("Группа крови".into()),
            cover_url: Some("https://cdn.example/cover.jpg".into()),
            playing: true,
            start_epoch_s: Some(1_700_000_000),
            end_epoch_s: Some(1_700_000_240),
            button: Some(("Открыть трек".into(), "https://share.example/?t=X".into())),
        };
        let raw = build_set_activity_json(42, 7, Some(&p));
        let v: serde_json::Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(v["cmd"], "SET_ACTIVITY");
        assert_eq!(v["args"]["pid"], 42);
        assert_eq!(v["args"]["activity"]["type"], 2);
        assert_eq!(v["args"]["activity"]["status_display_type"], 2);
        // 1-char title padded to >= 2 chars so Discord accepts it.
        assert!(v["args"]["activity"]["details"].as_str().unwrap().chars().count() >= 2);
        assert_eq!(v["args"]["activity"]["state"], "Кино");
        assert_eq!(v["args"]["activity"]["assets"]["large_image"], "https://cdn.example/cover.jpg");
        assert_eq!(v["args"]["activity"]["assets"]["small_image"], "nikgob");
        assert_eq!(v["args"]["activity"]["timestamps"]["start"], 1_700_000_000);
        assert_eq!(v["args"]["activity"]["timestamps"]["end"], 1_700_000_240);
        assert_eq!(v["args"]["activity"]["buttons"][0]["label"], "Открыть трек");
        assert_eq!(v["args"]["activity"]["buttons"][0]["url"], "https://share.example/?t=X");

        let cleared = build_set_activity_json(42, 8, None);
        let vc: serde_json::Value = serde_json::from_str(&cleared).unwrap();
        assert!(vc["args"]["activity"].is_null());
    }

    #[test]
    fn discord_share_url_fits_512_byte_limit() {
        let links = vec![
            (Service::Spotify, "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT".into()),
            (Service::Youtube, "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into()),
            (Service::Deezer, "https://www.deezer.com/track/12345678".into()),
        ];
        let huge_img = format!("https://cdn.example/{}", "a".repeat(450));
        let url = build_discord_share_url(
            "https://share.nikgob.com/",
            "Группа крови",
            "Кино",
            Some("Группа крови (Remastered)"),
            Some(&huge_img),
            &links,
        )
        .unwrap();
        assert!(url.len() <= MAX_BUTTON_URL_LEN, "url too long: {}", url.len());
        assert!(url.contains("sp="));
        assert!(url.contains("yt="));
        // Oversized cover image is gracefully dropped instead of breaking Discord's 512-byte limit.
        assert!(!url.contains("img="));
    }

    #[test]
    fn shutdown_completes_within_bound() {
        let mut rpc = DiscordRpc::default();
        rpc.configure(true, Some("1234567890"));
        let started = std::time::Instant::now();
        rpc.shutdown();
        assert!(started.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn cyrillic_share_url_preserves_streaming_links_within_512_bytes() {
        let links = vec![
            (Service::Spotify, "https://open.spotify.com/track/4cOdK2wGLETKBW3PvgPWqT".into()),
            (Service::Youtube, "https://music.youtube.com/watch?v=dQw4w9WgXcQ".into()),
            (Service::Deezer, "https://www.deezer.com/track/12345678".into()),
        ];
        let long_ru_title = "Очень длинное кириллическое название композиции с множеством слов для проверки бюджета длины ссылки";
        let long_ru_artist = "Симфонический оркестр имени известного композитора и приглашённых музыкантов";
        let url = build_discord_share_url(
            "https://share.nikgob.com/",
            long_ru_title,
            long_ru_artist,
            Some("Альбом с длинным кириллическим названием"),
            None,
            &links,
        )
        .unwrap();
        assert!(url.len() <= MAX_BUTTON_URL_LEN, "len={}", url.len());
        assert!(url.contains("url="));
        assert!(url.contains("sp="));
        assert!(url.contains("yt="));
        assert!(url.contains("dz="));
        assert!(url.contains("t="));
        assert!(url.contains("a="));
    }

    #[test]
    fn artist_matching_rejects_empty_and_false_substrings() {
        assert!(!artists_match("", "Кино"));
        assert!(!artists_match("Кино", ""));
        assert!(!artists_match("Air", "Air Supply"));
        assert!(!artists_match("A", "ABBA"));
        assert!(!artists_match("X feat. Pharrell", "Z feat. Pharrell"));
        assert!(artists_match("Кино", "Кино"));
        assert!(artists_match("Daft Punk feat. Pharrell Williams", "Daft Punk"));
        assert!(artists_match("Daft Punk", "Daft Punk, Julian Casablancas"));
        assert!(artists_match("Queen & David Bowie", "David Bowie"));
    }

    #[test]
    fn discord_cover_url_enforces_http_and_256_byte_limit() {
        assert!(is_discord_cover_url("https://cdn-images.dzcdn.net/images/cover/abc/1000x1000.jpg"));
        assert!(is_discord_cover_url("http://cdn.example/cover.jpg"));
        assert!(!is_discord_cover_url("file:///C:/cover.jpg"));
        assert!(!is_discord_cover_url(""));

        let exact_256 = format!("https://cdn.example/{}", "a".repeat(256 - "https://cdn.example/".len()));
        let over_256 = format!("https://cdn.example/{}", "a".repeat(257 - "https://cdn.example/".len()));
        assert_eq!(exact_256.len(), 256);
        assert_eq!(over_256.len(), 257);
        assert!(is_discord_cover_url(&exact_256));
        assert!(!is_discord_cover_url(&over_256));

        let p = DiscordPresence {
            title: "Song".into(),
            artist: "Artist".into(),
            album: None,
            cover_url: Some(over_256),
            playing: true,
            start_epoch_s: None,
            end_epoch_s: None,
            button: None,
        };
        let v: serde_json::Value = serde_json::from_str(&build_set_activity_json(1, 1, Some(&p))).unwrap();
        assert_eq!(v["args"]["activity"]["assets"]["large_image"], "nikgob");
    }

    #[test]
    fn cjk_cross_script_matching_uses_artist_aliases_and_duration() {
        use nikgob_metadata::{DeezerAlbum, deezer::DeezerArtist};

        let make_dz = |id, title: &str, artist: &str, duration, cover: &str| DeezerTrack {
            id,
            title: title.into(),
            duration: Some(duration),
            artist: Some(DeezerArtist { id: 1, name: artist.into() }),
            album: Some(DeezerAlbum { cover_xl: Some(cover.into()), ..DeezerAlbum::default() }),
            ..DeezerTrack::default()
        };

        let wrong_dur = make_dz(10, "Shin Takarajima", "Sakanaction", 305, "https://cdn.example/wrong.jpg");
        let kaiju = make_dz(20, "Kaiju", "Sakanaction", 254, "https://cdn.example/kaiju.jpg");
        let hits = vec![wrong_dur, kaiju];

        // "怪獣" by "sakanaction" matches "Kaiju" by "Sakanaction" within ±6s duration.
        let picked = pick_deezer_hit(&hits, "怪獣", "sakanaction", &[], None, Some(253_000)).unwrap();
        assert_eq!(picked.id, 20);
        assert_eq!(deezer_best_cover(picked).as_deref(), Some("https://cdn.example/kaiju.jpg"));

        // Rejects when duration is far off (> ±6s).
        assert!(pick_deezer_hit(&hits, "怪獣", "sakanaction", &[], None, Some(180_000)).is_none());

        // Matches via artist alias (e.g. Kanji/Kana primary artist with Latin alias).
        let aliases = vec!["sakanaction".to_owned()];
        let picked_alias = pick_deezer_hit(&hits, "怪獣", "サカナクション", &aliases, None, Some(252_000)).unwrap();
        assert_eq!(picked_alias.id, 20);

        // iTunes cross-script match upgrades artworkUrl100 -> 600x600bb.jpg.
        let itunes_hits = vec![ItunesHit {
            artist_name: "Sakanaction".into(),
            track_name: "Kaiju".into(),
            collection_name: Some("Kaiju - Single".into()),
            track_time_millis: Some(254_500),
            artwork_url100: Some("https://is1-ssl.mzstatic.com/image/thumb/Music/100x100bb.jpg".into()),
        }];
        let it_cover = pick_itunes_cover(&itunes_hits, "怪獣", "sakanaction", &[], None, Some(253_000)).unwrap();
        assert_eq!(it_cover, "https://is1-ssl.mzstatic.com/image/thumb/Music/600x600bb.jpg");

        // Remastered / feat. stripping via title_key.
        assert!(titles_match("Группа крови (Remastered 2012)", "Группа крови"));
    }

    #[tokio::test]
    async fn ipc_handles_interleaved_ping_and_error_frames() {
        let (client_io, server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            // Read SET_ACTIVITY frame.
            let mut srv = FramedIpc::new(server_io);
            let (op, payload) = srv.read_frame().await.unwrap();
            assert_eq!(op, OP_FRAME);
            let req: serde_json::Value = serde_json::from_slice(&payload).unwrap();
            let nonce = req["nonce"].as_str().unwrap().to_owned();

            // Send OP_PING first, verify OP_PONG arrives, then send matching reply.
            let ping_frame = encode_frame(OP_PING, b"keepalive");
            srv.stream.write_all(&ping_frame).await.unwrap();
            let (pong_op, pong_body) = srv.read_frame().await.unwrap();
            assert_eq!(pong_op, OP_PONG);
            assert_eq!(pong_body, b"keepalive");

            let ok_reply = serde_json::json!({ "cmd": "SET_ACTIVITY", "nonce": nonce, "evt": null }).to_string();
            srv.stream.write_all(&encode_frame(OP_FRAME, ok_reply.as_bytes())).await.unwrap();

            // Next SET_ACTIVITY: answer with evt: ERROR.
            let (_, payload2) = srv.read_frame().await.unwrap();
            let req2: serde_json::Value = serde_json::from_slice(&payload2).unwrap();
            let nonce2 = req2["nonce"].as_str().unwrap().to_owned();
            let err_reply = serde_json::json!({
                "cmd": "SET_ACTIVITY",
                "nonce": nonce2,
                "evt": "ERROR",
                "data": { "message": "invalid activity" }
            })
            .to_string();
            srv.stream.write_all(&encode_frame(OP_FRAME, err_reply.as_bytes())).await.unwrap();
        });

        let mut client = FramedIpc::new(client_io);
        client.send_activity(123, 1, None, Duration::from_secs(2)).await.unwrap();
        let err = client.send_activity(123, 2, None, Duration::from_secs(2)).await.unwrap_err();
        assert!(err.to_string().contains("invalid activity"), "unexpected err: {err}");
        server.await.unwrap();
    }
}
