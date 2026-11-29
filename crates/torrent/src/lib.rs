//! Embedded BitTorrent client for the player, built on [librqbit].
//!
//! Choices:
//! - **TLS**: librqbit's `rust-tls` feature (rustls + ring SHA-1) with default
//!   features off, so nothing but a C compiler (already needed for `ring`) is
//!   required on Windows: no OpenSSL, no CMake, and no HTTP API server.
//! - **Persistence**: librqbit's JSON session store (plus fastresume) lives in
//!   `state_dir`, so torrents and their ids survive restarts. librqbit does not
//!   keep completion times or lifetime upload counters, so a small sidecar
//!   (`nikgob-torrent.json`) does; it feeds `seed_days`, `seed_ratio` and the
//!   total-GB cap.
//! - **Seeding policy** is enforced by [`TorrentClient::enforce_seed_policy`]
//!   (the caller ticks it): a torrent whose selected files are complete and
//!   that hits a limit is removed from the session, files kept, and returned so
//!   the caller can import them. The decision itself is the pure
//!   [`policy::torrents_to_stop`].
//! - **Rate limits** are session-wide and applied live by `set_config`.
//!   `downloads_dir` / `state_dir` changes only take effect on the next start.
//! - Existing data in `downloads_dir` is always accepted (`overwrite`), so a
//!   restarted or re-added torrent re-checks and resumes or seeds in place.
//!
//! [librqbit]: https://crates.io/crates/librqbit

pub mod policy;
mod state;

use std::borrow::Cow;
use std::collections::HashSet;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use librqbit::api::TorrentIdOrHash;
use librqbit::limits::LimitsConfig;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, DhtSessionConfig, ListenerMode,
    ListenerOptions, ManagedTorrent, ManagedTorrentState, Session, SessionOptions,
    SessionPersistenceConfig, TorrentStatsState,
};
pub use nikgob_core::indexer::TorrentPayload;

use crate::policy::{PolicyConfig, PolicyItem};
use crate::state::StateFile;

type ManagedTorrentHandle = Arc<ManagedTorrent>;

/// How long `inspect` waits for a magnet's metadata.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `add` waits for a magnet's metadata.
const ADD_TIMEOUT: Duration = Duration::from_secs(120);
/// How often the background health task probes DHT / session liveness.
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
/// How long a localhost BEP-5 DHT ping waits for a reply.
const DHT_PROBE_TIMEOUT: Duration = Duration::from_secs(1);
/// Consecutive missed DHT probes before restarting the session.
const DHT_MISS_LIMIT: u32 = 2;
/// Minimal BEP-5 `ping` query sent to the local DHT socket.
const DHT_PING: &[u8] = b"d1:ad2:id20:abcdefghij0123456789e1:q4:ping1:t2:aa1:y1:qe";

#[derive(Debug, thiserror::Error)]
pub enum TorrentError {
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("torrent engine: {0}")]
    Engine(String),
    #[error("no such torrent: {0}")]
    NotFound(u64),
    #[error("invalid request: {0}")]
    Invalid(String),
    #[error("timed out waiting for torrent metadata")]
    Timeout,
}

pub type Result<T> = std::result::Result<T, TorrentError>;

fn engine(e: impl std::fmt::Display) -> TorrentError {
    TorrentError::Engine(format!("{e:#}"))
}

#[derive(Debug, Clone, PartialEq)]
pub struct TorrentConfig {
    /// Payloads go here, one folder per multi-file torrent.
    pub downloads_dir: PathBuf,
    /// librqbit session persistence and the policy sidecar.
    pub state_dir: PathBuf,
    /// Stop uploading as soon as the selected files complete.
    pub no_seed: bool,
    /// Stop at this uploaded/selected ratio; 0 = no limit.
    pub seed_ratio: f32,
    /// Seed at most N days after completion; 0 = no limit.
    pub seed_days: u32,
    /// Cap on total uploaded GiB across held torrents; 0 = none.
    pub seed_limit_gb: u32,
    /// Download limit in KiB/s; 0 = unlimited.
    pub download_limit_kbps: u32,
    /// Upload limit in KiB/s; 0 = unlimited.
    pub upload_limit_kbps: u32,
}

impl TorrentConfig {
    fn policy(&self) -> PolicyConfig {
        PolicyConfig {
            no_seed: self.no_seed,
            seed_ratio: self.seed_ratio,
            seed_days: self.seed_days,
            seed_limit_gb: self.seed_limit_gb,
        }
    }
}

/// Network knobs; the defaults are what the app wants. Tests turn them off.
#[derive(Debug, Clone, Copy)]
pub struct NetOptions {
    pub dht: bool,
    /// Accept incoming peer connections (TCP + uTP, random port).
    pub listen: bool,
    pub upnp: bool,
    pub local_discovery: bool,
}

impl Default for NetOptions {
    fn default() -> Self {
        Self {
            dht: true,
            listen: true,
            upnp: true,
            local_discovery: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TorrentFile {
    pub index: usize,
    /// Path inside the torrent, `/` separated.
    pub path: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TorrentMeta {
    /// Lowercase hex.
    pub info_hash: String,
    pub name: String,
    pub files: Vec<TorrentFile>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum TorrentState {
    Initializing,
    Downloading,
    Paused,
    Seeding,
    /// Complete and not uploading (`no_seed`).
    Finished,
    Error(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct TorrentStatus {
    /// Stable across restarts (librqbit persists it).
    pub id: u64,
    pub info_hash: String,
    pub name: String,
    pub state: TorrentState,
    /// 0..1 over the selected files.
    pub progress: f32,
    pub down_bps: u64,
    pub up_bps: u64,
    pub downloaded: u64,
    /// Lifetime uploaded bytes (persisted across restarts).
    pub uploaded: u64,
    /// Selected bytes.
    pub total: u64,
    pub eta: Option<Duration>,
    pub completed_at: Option<SystemTime>,
    /// Absolute on-disk paths of the selected files.
    pub selected_files: Vec<PathBuf>,
    /// Peers connected right now (0 when not live).
    pub peers: u32,
}

struct Inner {
    session: Mutex<Arc<Session>>,
    net: NetOptions,
    cfg: Mutex<TorrentConfig>,
    state: Mutex<StateFile>,
    /// Writes the sidecar off the polling thread.
    saver: state::Saver,
    /// Consecutive missed localhost DHT probes.
    dht_misses: AtomicU32,
    /// Prevents overlapping session recovery restarts.
    recovering: AtomicBool,
    /// Set once `shutdown` begins so background recovery does not restart.
    stopped: AtomicBool,
    /// Periodic health check task (aborted in `shutdown`).
    health_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

/// Cheap to clone; all clones share one librqbit session.
#[derive(Clone)]
pub struct TorrentClient {
    inner: Arc<Inner>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn bps(kbps: u32) -> Option<NonZeroU32> {
    NonZeroU32::new(kbps.saturating_mul(1024))
}

fn limits(cfg: &TorrentConfig) -> LimitsConfig {
    LimitsConfig {
        upload_bps: bps(cfg.upload_limit_kbps),
        download_bps: bps(cfg.download_limit_kbps),
    }
}

fn add_torrent(payload: TorrentPayload) -> AddTorrent<'static> {
    match payload {
        TorrentPayload::TorrentFile(bytes) => AddTorrent::from_bytes(bytes),
        TorrentPayload::Magnet(uri) => AddTorrent::Url(Cow::Owned(uri)),
    }
}

/// Errors indicating that the uTP or DHT UDP dispatcher died (e.g. an unhandled
/// socket error beyond Windows ICMP port-unreachable).
fn is_dispatcher_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("dispatcher dead")
        || lower.contains("dispatcherdead")
        || lower.contains("framer failed")
        || lower.contains("dht finished")
        || lower.contains("utp socket")
        || lower.contains("utp dispatcher")
        || lower.contains("session stopped")
}

fn ping_udp(bind: SocketAddr, target: SocketAddr) -> bool {
    let Ok(sock) = UdpSocket::bind(bind) else {
        return false;
    };
    let _ = sock.set_read_timeout(Some(DHT_PROBE_TIMEOUT));
    if sock.send_to(DHT_PING, target).is_err() {
        return false;
    }
    let mut buf = [0u8; 512];
    let deadline = std::time::Instant::now() + DHT_PROBE_TIMEOUT;
    while std::time::Instant::now() < deadline {
        match sock.recv_from(&mut buf) {
            Ok((n, from)) if n > 0 && from.port() == target.port() => return true,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    false
}

fn probe_dht_blocking(addr: SocketAddr) -> bool {
    match addr {
        SocketAddr::V4(v4) => {
            let ip = if v4.ip().is_unspecified() {
                Ipv4Addr::LOCALHOST
            } else {
                *v4.ip()
            };
            ping_udp((Ipv4Addr::LOCALHOST, 0).into(), (ip, v4.port()).into())
        }
        SocketAddr::V6(v6) => {
            let ip = if v6.ip().is_unspecified() {
                Ipv6Addr::LOCALHOST
            } else {
                *v6.ip()
            };
            if ping_udp((Ipv6Addr::LOCALHOST, 0).into(), (ip, v6.port()).into()) {
                return true;
            }
            v6.ip().is_unspecified()
                && ping_udp(
                    (Ipv4Addr::LOCALHOST, 0).into(),
                    (Ipv4Addr::LOCALHOST, v6.port()).into(),
                )
        }
    }
}

async fn open_session(
    cfg: &TorrentConfig,
    net: NetOptions,
    listener_mode: ListenerMode,
) -> Result<Arc<Session>> {
    let dht = net.dht.then(|| DhtSessionConfig {
        persistence: Some(librqbit::dht::DhtPersistenceConfig {
            config_filename: Some(cfg.state_dir.join("dht.json")),
            ..Default::default()
        }),
        ..Default::default()
    });
    let listen = net.listen.then(|| ListenerOptions {
        mode: listener_mode,
        enable_upnp_port_forwarding: net.upnp,
        ..Default::default()
    });
    let opts = SessionOptions {
        dht,
        listen,
        fastresume: true,
        persistence: Some(SessionPersistenceConfig::Json {
            folder: Some(cfg.state_dir.join("session")),
        }),
        ratelimits: limits(cfg),
        disable_local_service_discovery: !net.local_discovery,
        ..Default::default()
    };
    Session::new_with_opts(cfg.downloads_dir.clone(), opts)
        .await
        .map_err(engine)
}

async fn start_session(cfg: &TorrentConfig, net: NetOptions) -> Result<Arc<Session>> {
    match open_session(cfg, net, ListenerMode::TcpAndUtp).await {
        Ok(s) => Ok(s),
        Err(err) if net.listen => {
            log::warn!("torrent: TcpAndUtp listener failed ({err}), falling back to TcpOnly");
            open_session(cfg, net, ListenerMode::TcpOnly).await
        }
        Err(err) => Err(err),
    }
}

/// A status plus what the policy needs, computed in one pass over a handle.
struct Snapshot {
    status: TorrentStatus,
    complete: bool,
    completed_age: Option<Duration>,
}

impl TorrentClient {
    /// Starts the session with default networking and restores persisted torrents.
    pub async fn start(cfg: TorrentConfig) -> Result<Self> {
        Self::start_with(cfg, NetOptions::default()).await
    }

    /// Like [`start`](Self::start) with explicit network options.
    pub async fn start_with(cfg: TorrentConfig, net: NetOptions) -> Result<Self> {
        std::fs::create_dir_all(&cfg.downloads_dir)?;
        std::fs::create_dir_all(&cfg.state_dir)?;

        let mut state = StateFile::load(&cfg.state_dir, unix_now());
        let saver = state::Saver::new(cfg.state_dir.clone());
        if let Err(e) = state.save(&saver) {
            log::warn!("torrent state not saved: {e}");
        }

        let session = start_session(&cfg, net).await?;

        let client = Self {
            inner: Arc::new(Inner {
                session: Mutex::new(session),
                net,
                cfg: Mutex::new(cfg),
                state: Mutex::new(state),
                saver,
                dht_misses: AtomicU32::new(0),
                recovering: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                health_task: Mutex::new(None),
            }),
        };

        if net.dht || net.listen {
            let weak = Arc::downgrade(&client.inner);
            let handle = tokio::spawn(async move {
                let mut tick = tokio::time::interval(HEALTH_INTERVAL);
                tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let c = TorrentClient { inner };
                    if c.inner.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    c.check_health().await;
                }
            });
            *lock(&client.inner.health_task) = Some(handle);
        }

        Ok(client)
    }

    fn session(&self) -> Arc<Session> {
        Arc::clone(&lock(&self.inner.session))
    }

    /// Checks whether the session, DHT, and uTP dispatchers are still alive,
    /// restarting the session automatically if an unhandled socket/dispatcher
    /// error killed them. Returns `true` when healthy or recovered.
    pub async fn check_health(&self) -> bool {
        if self.inner.stopped.load(Ordering::Acquire) {
            return false;
        }
        let session = self.session();
        if session.cancellation_token().is_cancelled() {
            return self.recover("session cancelled", &session).await.is_ok();
        }
        if self.inner.net.dht {
            match session.get_dht() {
                None => {
                    return self.recover("DHT missing", &session).await.is_ok();
                }
                Some(dht) if dht.cancellation_token().is_cancelled() => {
                    return self
                        .recover("DHT dispatcher stopped", &session)
                        .await
                        .is_ok();
                }
                Some(dht) => {
                    let addr = dht.listen_addr();
                    let alive = tokio::task::spawn_blocking(move || probe_dht_blocking(addr))
                        .await
                        .unwrap_or(false);
                    if alive {
                        self.inner.dht_misses.store(0, Ordering::Relaxed);
                    } else {
                        let misses = self.inner.dht_misses.fetch_add(1, Ordering::Relaxed) + 1;
                        if misses >= DHT_MISS_LIMIT {
                            return self
                                .recover("DHT stopped answering", &session)
                                .await
                                .is_ok();
                        }
                    }
                }
            }
        }
        let dispatcher_err = session.with_torrents(|it| {
            for (_, h) in it {
                let st = h.stats();
                if matches!(st.state, TorrentStatsState::Error)
                    && st.error.as_deref().is_some_and(is_dispatcher_error)
                {
                    return true;
                }
            }
            false
        });
        if dispatcher_err {
            return self
                .recover("uTP/DHT dispatcher error", &session)
                .await
                .is_ok();
        }
        true
    }

    async fn recover(&self, reason: &str, unhealthy: &Arc<Session>) -> Result<()> {
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(TorrentError::Engine("session shut down".into()));
        }
        if self
            .inner
            .recovering
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(());
        }
        struct Reset<'a>(&'a AtomicBool);
        impl Drop for Reset<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let _reset = Reset(&self.inner.recovering);

        if !Arc::ptr_eq(&self.session(), unhealthy) {
            return Ok(());
        }
        log::warn!("torrent: {reason}; restarting session to recover uTP/DHT");
        self.flush();
        self.inner.saver.wait();
        unhealthy.stop().await;
        if self.inner.stopped.load(Ordering::Acquire) {
            return Err(TorrentError::Engine("session shut down".into()));
        }
        let cfg = lock(&self.inner.cfg).clone();
        let fresh = start_session(&cfg, self.inner.net).await?;
        let latest = limits(&lock(&self.inner.cfg));
        fresh.ratelimits.set_download_bps(latest.download_bps);
        fresh.ratelimits.set_upload_bps(latest.upload_bps);
        *lock(&self.inner.session) = fresh;
        self.inner.dht_misses.store(0, Ordering::Relaxed);
        log::info!("torrent: session recovered");
        Ok(())
    }

    /// Lists a torrent's files without downloading. Magnets resolve metadata
    /// via DHT/trackers, giving up after 60 s ([`TorrentError::Timeout`]).
    pub async fn inspect(&self, payload: TorrentPayload) -> Result<TorrentMeta> {
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        let session = self.session();
        let fut = session.add_torrent(add_torrent(payload), Some(opts));
        let resp = match tokio::time::timeout(INSPECT_TIMEOUT, fut)
            .await
            .map_err(|_| TorrentError::Timeout)?
        {
            Ok(r) => r,
            Err(e) => {
                let err = engine(e);
                if let TorrentError::Engine(ref msg) = err
                    && is_dispatcher_error(msg)
                {
                    let _ = self.recover("dispatcher error during inspect", &session).await;
                }
                return Err(err);
            }
        };
        let AddTorrentResponse::ListOnly(r) = resp else {
            return Err(TorrentError::Engine("unexpected add response".into()));
        };
        let info_hash = r.info_hash.as_string();
        let files = r
            .info
            .iter_file_details()
            .enumerate()
            .filter(|(_, fd)| !fd.attrs().padding)
            .map(|(index, fd)| TorrentFile {
                index,
                path: fd.filename.to_vec().join("/"),
                size: fd.len,
            })
            .collect();
        let name = r
            .info
            .name()
            .map_or_else(|| info_hash.clone(), Cow::into_owned);
        Ok(TorrentMeta {
            info_hash,
            name,
            files,
        })
    }

    /// Adds a torrent downloading only `only_files` (all files if `None`).
    /// An already-known info hash returns its id, widening the selection if needed.
    pub async fn add(
        &self,
        payload: TorrentPayload,
        only_files: Option<Vec<usize>>,
    ) -> Result<u64> {
        if only_files.as_ref().is_some_and(Vec::is_empty) {
            return Err(TorrentError::Invalid("empty file selection".into()));
        }
        let opts = AddTorrentOptions {
            overwrite: true,
            only_files: only_files.clone(),
            ..Default::default()
        };
        let session = self.session();
        let fut = session.add_torrent(add_torrent(payload), Some(opts));
        let resp = match tokio::time::timeout(ADD_TIMEOUT, fut)
            .await
            .map_err(|_| TorrentError::Timeout)?
        {
            Ok(r) => r,
            Err(e) => {
                let err = engine(e);
                if let TorrentError::Engine(ref msg) = err
                    && is_dispatcher_error(msg)
                {
                    let _ = self.recover("dispatcher error during add", &session).await;
                }
                return Err(err);
            }
        };
        match resp {
            AddTorrentResponse::Added(id, _) => {
                self.flush();
                Ok(id as u64)
            }
            AddTorrentResponse::AlreadyManaged(id, handle) => {
                self.widen_selection(&handle, only_files).await?;
                Ok(id as u64)
            }
            AddTorrentResponse::ListOnly(_) => {
                Err(TorrentError::Engine("unexpected add response".into()))
            }
        }
    }

    async fn widen_selection(
        &self,
        handle: &ManagedTorrentHandle,
        wanted: Option<Vec<usize>>,
    ) -> Result<()> {
        let Some(current) = handle.only_files() else {
            return Ok(()); // already everything
        };
        let merged: HashSet<usize> = match wanted {
            Some(w) => current.iter().chain(&w).copied().collect(),
            None => {
                let n = handle
                    .with_metadata(|m| m.file_infos.len())
                    .map_err(engine)?;
                (0..n).collect()
            }
        };
        if merged.len() == current.len() {
            return Ok(());
        }
        tokio::time::timeout(Duration::from_secs(30), handle.wait_until_initialized())
            .await
            .map_err(|_| TorrentError::Timeout)?
            .map_err(engine)?;
        self.session()
            .update_only_files(handle, &merged)
            .await
            .map_err(engine)
    }

    fn handle(&self, id: u64) -> Result<ManagedTorrentHandle> {
        let session = self.session();
        usize::try_from(id)
            .ok()
            .and_then(|i| session.get(TorrentIdOrHash::Id(i)))
            .ok_or(TorrentError::NotFound(id))
    }

    /// Current status of every torrent in the session.
    pub fn list(&self) -> Vec<TorrentStatus> {
        self.snapshots().into_iter().map(|s| s.status).collect()
    }

    fn snapshots(&self) -> Vec<Snapshot> {
        let handles: Vec<ManagedTorrentHandle> = self
            .session()
            .with_torrents(|it| it.map(|(_, h)| h.clone()).collect());
        let cfg = lock(&self.inner.cfg).clone();
        let now = unix_now();
        let mut state = lock(&self.inner.state);
        let mut out: Vec<Snapshot> = handles
            .iter()
            .map(|h| snapshot(h, &cfg, &mut state, now))
            .collect();
        if self.inner.saver.take_failed() {
            state.dirty = true;
        }
        if state.due(std::time::Instant::now())
            && let Err(e) = state.save(&self.inner.saver)
        {
            log::warn!("cannot save torrent state: {e}");
        }
        out.sort_by_key(|s| s.status.id);
        out
    }

    /// Takes the counters now and writes whatever changed.
    fn flush(&self) {
        let _ = self.snapshots();
        let mut state = lock(&self.inner.state);
        if state.dirty
            && let Err(e) = state.save(&self.inner.saver)
        {
            log::warn!("cannot save torrent state: {e}");
        }
    }

    pub async fn pause(&self, id: u64) -> Result<()> {
        let h = self.handle(id)?;
        if h.is_paused() {
            return Ok(());
        }
        self.session().pause(&h).await.map_err(engine)
    }

    pub async fn resume(&self, id: u64) -> Result<()> {
        let h = self.handle(id)?;
        if h.with_state(|s| matches!(s, ManagedTorrentState::Live(_))) {
            return Ok(());
        }
        self.session().unpause(&h).await.map_err(engine)
    }

    /// Removes from the session; `delete_files` also deletes the payload.
    pub async fn remove(&self, id: u64, delete_files: bool) -> Result<()> {
        let h = self.handle(id)?;
        let hash = h.info_hash().as_string();
        self.session()
            .delete(TorrentIdOrHash::Id(id as usize), delete_files)
            .await
            .map_err(engine)?;
        self.forget(&hash);
        Ok(())
    }

    fn forget(&self, hash: &str) {
        let mut state = lock(&self.inner.state);
        if state.torrents.remove(hash).is_some() {
            state.dirty = true;
        }
        if let Err(e) = state.save(&self.inner.saver) {
            log::warn!("cannot save torrent state: {e}");
        }
    }

    /// Applies new rate limits and seed policy live. `downloads_dir` and
    /// `state_dir` are fixed at start.
    pub fn set_config(&self, cfg: TorrentConfig) {
        let lim = limits(&cfg);
        let session = self.session();
        session.ratelimits.set_download_bps(lim.download_bps);
        session.ratelimits.set_upload_bps(lim.upload_bps);
        *lock(&self.inner.cfg) = cfg;
    }

    /// Removes (keeping files) complete torrents that hit `no_seed`, the ratio,
    /// the day limit or the total-upload cap, and returns them. Call periodically.
    pub async fn enforce_seed_policy(&self) -> Vec<TorrentStatus> {
        let policy = lock(&self.inner.cfg).policy();
        let snaps = self.snapshots();
        let items: Vec<PolicyItem> = snaps
            .iter()
            .map(|s| PolicyItem {
                id: s.status.id,
                complete: s.complete,
                total: s.status.total,
                uploaded: s.status.uploaded,
                completed_age: s.completed_age,
            })
            .collect();

        let mut stopped = Vec::new();
        let session = self.session();
        for id in policy::torrents_to_stop(&items, &policy) {
            let Some(snap) = snaps.iter().find(|s| s.status.id == id) else {
                continue;
            };
            match session
                .delete(TorrentIdOrHash::Id(id as usize), false)
                .await
            {
                Ok(()) => {
                    self.forget(&snap.status.info_hash);
                    let mut status = snap.status.clone();
                    status.state = TorrentState::Finished;
                    status.up_bps = 0;
                    stopped.push(status);
                }
                Err(e) => log::warn!("cannot stop seeding torrent {id}: {e:#}"),
            }
        }
        stopped
    }

    /// Saves state and stops the session. Torrents resume on the next start.
    pub async fn shutdown(&self) {
        self.inner.stopped.store(true, Ordering::Release);
        if let Some(h) = lock(&self.inner.health_task).take() {
            h.abort();
        }
        self.flush();
        self.inner.saver.wait();
        self.session().stop().await;
    }
}

fn snapshot(
    handle: &ManagedTorrentHandle,
    cfg: &TorrentConfig,
    state: &mut StateFile,
    now: u64,
) -> Snapshot {
    let stats = handle.stats();
    let hash = handle.info_hash().as_string();
    let live_state = matches!(stats.state, TorrentStatsState::Live);
    let known_state = live_state || matches!(stats.state, TorrentStatsState::Paused);
    let complete = known_state && stats.finished;

    let rec = state
        .torrents
        .entry(hash.clone())
        .or_insert_with(|| state::Record {
            added_at: now,
            ..Default::default()
        });
    let mut changed = false;
    if live_state {
        let live_up = stats.uploaded_bytes;
        let delta = if live_up >= rec.last_live {
            live_up - rec.last_live
        } else {
            live_up
        };
        rec.last_live = live_up;
        if delta > 0 {
            rec.uploaded += delta;
            changed = true;
        }
    } else {
        rec.last_live = 0;
    }
    if complete && rec.completed_at.is_none() {
        rec.completed_at = Some(now);
        changed = true;
        state.urgent = true;
    } else if known_state && !complete && rec.completed_at.is_some() {
        rec.completed_at = None;
        changed = true;
        state.urgent = true;
    }
    let uploaded = rec.uploaded;
    let completed_at = rec.completed_at;
    state.dirty |= changed;

    let (down_bps, up_bps) = stats.live.as_ref().map_or((0, 0), |l| {
        (l.download_speed.as_bytes(), l.upload_speed.as_bytes())
    });
    let peers = stats
        .live
        .as_ref()
        .map_or(0, |l| l.snapshot.peer_stats.live);
    // librqbit counts whole pieces, which spill into neighbouring unselected
    // files; per-file sizes and progress give exact selected bytes.
    let files = selected_files(handle);
    let (total, downloaded) = if stats.file_progress.is_empty() {
        (stats.total_bytes, stats.progress_bytes)
    } else {
        files.iter().fold((0, 0), |(t, d), f| {
            (
                t + f.size,
                d + stats
                    .file_progress
                    .get(f.index)
                    .copied()
                    .unwrap_or(0)
                    .min(f.size),
            )
        })
    };
    let progress = if total == 0 {
        if complete { 1.0 } else { 0.0 }
    } else {
        (downloaded as f64 / total as f64).clamp(0.0, 1.0) as f32
    };
    let eta = (!complete && down_bps > 0)
        .then(|| Duration::from_secs(total.saturating_sub(downloaded) / down_bps));

    let torrent_state = match stats.state {
        TorrentStatsState::Error => TorrentState::Error(stats.error.clone().unwrap_or_default()),
        TorrentStatsState::Initializing { paused: true } | TorrentStatsState::Paused => {
            TorrentState::Paused
        }
        TorrentStatsState::Initializing { paused: false } => TorrentState::Initializing,
        TorrentStatsState::Live if !complete => TorrentState::Downloading,
        TorrentStatsState::Live if cfg.no_seed => TorrentState::Finished,
        TorrentStatsState::Live => TorrentState::Seeding,
    };

    Snapshot {
        status: TorrentStatus {
            id: handle.id() as u64,
            name: handle.name().unwrap_or_else(|| hash.clone()),
            info_hash: hash,
            state: torrent_state,
            progress,
            down_bps,
            up_bps,
            downloaded,
            uploaded,
            total,
            eta,
            completed_at: completed_at.map(|s| UNIX_EPOCH + Duration::from_secs(s)),
            selected_files: files.into_iter().map(|f| f.path).collect(),
            peers,
        },
        complete,
        completed_age: completed_at.map(|c| Duration::from_secs(now.saturating_sub(c))),
    }
}

struct Selected {
    index: usize,
    path: PathBuf,
    size: u64,
}

fn selected_files(handle: &ManagedTorrentHandle) -> Vec<Selected> {
    let only: Option<HashSet<usize>> = handle.only_files().map(|v| v.into_iter().collect());
    let root = handle.output_folder();
    handle
        .with_metadata(|m| {
            m.file_infos
                .iter()
                .enumerate()
                .filter(|(i, f)| !f.attrs.padding && only.as_ref().is_none_or(|o| o.contains(i)))
                .map(|(index, f)| Selected {
                    index,
                    path: root.join(&f.relative_filename),
                    size: f.len,
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatcher_error_detection_matches_utp_and_dht_failures() {
        assert!(is_dispatcher_error("uTP error: DispatcherDead"));
        assert!(is_dispatcher_error("dispatcher dead while sending"));
        assert!(is_dispatcher_error("DHT framer failed: network unreachable"));
        assert!(is_dispatcher_error("session stopped"));
        assert!(!is_dispatcher_error("piece hash mismatch"));
    }

    #[tokio::test]
    async fn health_check_recovers_cancelled_session() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = TorrentConfig {
            downloads_dir: dir.path().join("downloads"),
            state_dir: dir.path().join("state"),
            no_seed: true,
            seed_ratio: 0.0,
            seed_days: 0,
            seed_limit_gb: 0,
            download_limit_kbps: 512,
            upload_limit_kbps: 128,
        };
        let net = NetOptions {
            dht: false,
            listen: false,
            upnp: false,
            local_discovery: false,
        };
        let client = TorrentClient::start_with(cfg, net).await.unwrap();
        let before = client.session();
        assert!(client.check_health().await);
        assert!(Arc::ptr_eq(&client.session(), &before));

        // Simulating a fatal dispatcher / session cancellation triggers recovery.
        before.cancellation_token().cancel();
        assert!(client.check_health().await);
        let after = client.session();
        assert!(!Arc::ptr_eq(&after, &before));
        assert!(!after.cancellation_token().is_cancelled());

        client.shutdown().await;
        assert!(!client.check_health().await);
    }
}
