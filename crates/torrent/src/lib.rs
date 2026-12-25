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

/// Default cap on simultaneously active seeding torrents.
pub const DEFAULT_MAX_ACTIVE_SEEDS: usize = 3;

/// Per-torrent connected peer cap (librqbit defaults to 128).
const PEER_LIMIT: usize = 24;
/// Tighter peer cap when DHT is disabled (e.g. Data Saver / low-bandwidth mode).
const PEER_LIMIT_CALM: usize = 10;
/// Maximum concurrent incoming TCP handshakes awaiting info-hash matching.
const MAX_PENDING_INCOMING_HANDSHAKE_CHECKS: usize = 32;
/// Tracker announce interval applied to added torrents (30 minutes).
const FORCE_TRACKER_INTERVAL: Duration = Duration::from_secs(1800);
/// Maximum concurrent metadata resolves inside [`TorrentClient::inspect`].
const MAX_CONCURRENT_INSPECTS: usize = 2;
/// How long `inspect` waits for a magnet's metadata.
const INSPECT_TIMEOUT: Duration = Duration::from_secs(60);
/// How long `add` waits for a magnet's metadata.
const ADD_TIMEOUT: Duration = Duration::from_secs(120);
/// How often the background health task probes DHT / session liveness while downloading.
const HEALTH_INTERVAL: Duration = Duration::from_secs(30);
/// Health probe interval when all live torrents are finished seeds or idle.
const SEED_ONLY_HEALTH_INTERVAL: Duration = Duration::from_secs(120);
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
    /// Maximum completed torrents actively seeding at once; 0 = unlimited.
    pub max_active_seeds: usize,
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
            max_active_seeds: self.max_active_seeds,
        }
    }
}

/// Network knobs; the defaults are what the app wants. Tests turn them off.
#[derive(Debug, Clone, Copy)]
pub struct NetOptions {
    pub dht: bool,
    /// Accept incoming peer connections (TCP, random port).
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
            local_discovery: false,
        }
    }
}

impl NetOptions {
    /// Completely offline networking (no DHT, no listener, no UPnP, no LSD).
    pub const fn offline() -> Self {
        Self {
            dht: false,
            listen: false,
            upnp: false,
            local_discovery: false,
        }
    }

    /// Data-saver networking: trackers-only TCP with zero DHT UDP swarm,
    /// zero UPnP multicast, and no incoming listener port.
    pub const fn low_bandwidth() -> Self {
        Self::offline()
    }

    /// Selects calm networking options for the user's current preferences.
    pub const fn for_session(offline: bool, low_bandwidth: bool, no_seed: bool) -> Self {
        if offline || low_bandwidth {
            Self::low_bandwidth()
        } else if no_seed {
            Self {
                dht: true,
                listen: false,
                upnp: false,
                local_discovery: false,
            }
        } else {
            Self {
                dht: true,
                listen: true,
                upnp: true,
                local_discovery: false,
            }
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
    /// Caps concurrent magnet/torrent metadata resolves in `inspect`.
    inspect_sem: Arc<tokio::sync::Semaphore>,
    /// Consecutive missed localhost DHT probes.
    dht_misses: AtomicU32,
    /// When the last blocking localhost DHT probe ran.
    last_dht_probe: Mutex<Option<std::time::Instant>>,
    /// Wakes the background health task when a torrent becomes active.
    health_poke: Arc<tokio::sync::Notify>,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionActivity {
    /// Zero non-paused torrents in the session.
    Idle,
    /// At least one non-paused torrent, and all of them are finished seeds.
    SeedingOnly,
    /// At least one active downloading, initializing, or errored torrent.
    Active,
}

fn health_interval_for(activity: SessionActivity) -> Duration {
    match activity {
        SessionActivity::Active => HEALTH_INTERVAL,
        SessionActivity::SeedingOnly | SessionActivity::Idle => SEED_ONLY_HEALTH_INTERVAL,
    }
}

fn upnp_enabled(cfg: &TorrentConfig, net: NetOptions) -> bool {
    net.upnp && !cfg.no_seed
}

fn listen_enabled(cfg: &TorrentConfig, net: NetOptions) -> bool {
    net.listen && !cfg.no_seed
}

fn peer_limit_for(net: NetOptions) -> usize {
    if net.dht { PEER_LIMIT } else { PEER_LIMIT_CALM }
}

fn session_activity(session: &Session) -> (SessionActivity, bool) {
    session.with_torrents(|it| {
        let mut non_paused = 0usize;
        let mut active = false;
        let mut dispatcher_err = false;
        for (_, h) in it {
            let st = h.stats();
            if matches!(st.state, TorrentStatsState::Error)
                && st.error.as_deref().is_some_and(is_dispatcher_error)
            {
                dispatcher_err = true;
            }
            match st.state {
                TorrentStatsState::Paused | TorrentStatsState::Initializing { paused: true } => {}
                TorrentStatsState::Live if st.finished => {
                    non_paused += 1;
                }
                TorrentStatsState::Live
                | TorrentStatsState::Initializing { paused: false }
                | TorrentStatsState::Error => {
                    non_paused += 1;
                    active = true;
                }
            }
        }
        let activity = if non_paused == 0 {
            SessionActivity::Idle
        } else if active {
            SessionActivity::Active
        } else {
            SessionActivity::SeedingOnly
        };
        (activity, dispatcher_err)
    })
}

async fn start_session(cfg: &TorrentConfig, net: NetOptions) -> Result<Arc<Session>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dht = net.dht.then(|| DhtSessionConfig {
        persistence: Some(librqbit::dht::DhtPersistenceConfig {
            config_filename: Some(cfg.state_dir.join("dht.json")),
            ..Default::default()
        }),
        ..Default::default()
    });
    let listen = listen_enabled(cfg, net).then(|| ListenerOptions {
        mode: ListenerMode::TcpOnly,
        enable_upnp_port_forwarding: upnp_enabled(cfg, net),
        max_pending_incoming_handshake_checks: MAX_PENDING_INCOMING_HANDSHAKE_CHECKS,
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
        peer_limit: Some(peer_limit_for(net)),
        disable_local_service_discovery: !net.local_discovery,
        ..Default::default()
    };
    Session::new_with_opts(cfg.downloads_dir.clone(), opts)
        .await
        .map_err(engine)
}

/// A status plus what the policy needs, computed in one pass over a handle.
struct Snapshot {
    status: TorrentStatus,
    complete: bool,
    live: bool,
    auto_paused: bool,
    completed_age: Option<Duration>,
}

fn policy_items(snaps: &[Snapshot]) -> Vec<PolicyItem> {
    snaps
        .iter()
        .map(|s| PolicyItem {
            id: s.status.id,
            complete: s.complete,
            live: s.live,
            auto_paused: s.auto_paused,
            total: s.status.total,
            uploaded: s.status.uploaded,
            completed_age: s.completed_age,
        })
        .collect()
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
                inspect_sem: Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_INSPECTS)),
                dht_misses: AtomicU32::new(0),
                last_dht_probe: Mutex::new(None),
                health_poke: Arc::new(tokio::sync::Notify::new()),
                recovering: AtomicBool::new(false),
                stopped: AtomicBool::new(false),
                health_task: Mutex::new(None),
            }),
        };

        client.enforce_seed_slots_on_start().await;

        if net.dht || net.listen {
            let weak = Arc::downgrade(&client.inner);
            let poke = Arc::clone(&client.inner.health_poke);
            let handle = tokio::spawn(async move {
                let mut wait = HEALTH_INTERVAL;
                loop {
                    let woken = tokio::select! {
                        _ = tokio::time::sleep(wait) => false,
                        _ = poke.notified() => true,
                    };
                    let Some(inner) = weak.upgrade() else {
                        break;
                    };
                    let c = TorrentClient { inner };
                    if c.inner.stopped.load(Ordering::Acquire) {
                        break;
                    }
                    if !woken {
                        c.check_health().await;
                    }
                    wait = c.next_health_interval();
                }
            });
            *lock(&client.inner.health_task) = Some(handle);
        }

        Ok(client)
    }

    fn session(&self) -> Arc<Session> {
        Arc::clone(&lock(&self.inner.session))
    }

    fn next_health_interval(&self) -> Duration {
        let (activity, _) = session_activity(&self.session());
        health_interval_for(activity)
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
        let (activity, dispatcher_err) = session_activity(&session);
        if dispatcher_err {
            return self
                .recover("uTP/DHT dispatcher error", &session)
                .await
                .is_ok();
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
                    // Skip active localhost UDP pings when no non-paused torrents exist,
                    // and space probes to 120 s when all live torrents are finished seeds.
                    let should_probe = match activity {
                        SessionActivity::Idle => {
                            self.inner.dht_misses.store(0, Ordering::Relaxed);
                            false
                        }
                        SessionActivity::SeedingOnly => lock(&self.inner.last_dht_probe)
                            .is_none_or(|at| {
                                at.elapsed()
                                    >= SEED_ONLY_HEALTH_INTERVAL
                                        .saturating_sub(Duration::from_secs(1))
                            }),
                        SessionActivity::Active => true,
                    };
                    if should_probe {
                        *lock(&self.inner.last_dht_probe) = Some(std::time::Instant::now());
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
        *lock(&self.inner.last_dht_probe) = None;
        self.enforce_seed_slots_on_start().await;
        log::info!("torrent: session recovered");
        Ok(())
    }

    /// Lists a torrent's files without downloading. Magnets resolve metadata
    /// via DHT/trackers, giving up after 60 s ([`TorrentError::Timeout`]).
    pub async fn inspect(&self, payload: TorrentPayload) -> Result<TorrentMeta> {
        let deadline = tokio::time::Instant::now() + INSPECT_TIMEOUT;
        let permit = tokio::time::timeout_at(deadline, self.inner.inspect_sem.acquire())
            .await
            .map_err(|_| TorrentError::Timeout)?
            .map_err(|_| TorrentError::Engine("inspect semaphore closed".into()))?;
        let opts = AddTorrentOptions {
            list_only: true,
            ..Default::default()
        };
        let session = self.session();
        let fut = session.add_torrent(add_torrent(payload), Some(opts));
        let resp = match tokio::time::timeout_at(deadline, fut)
            .await
            .map_err(|_| TorrentError::Timeout)?
        {
            Ok(r) => {
                drop(permit);
                r
            }
            Err(e) => {
                drop(permit);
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
            force_tracker_interval: Some(FORCE_TRACKER_INTERVAL),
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
                self.inner.health_poke.notify_one();
                self.flush();
                Ok(id as u64)
            }
            AddTorrentResponse::AlreadyManaged(id, handle) => {
                let widened = self.widen_selection(&handle, only_files).await?;
                if handle.is_paused() && (widened || !handle.stats().finished) {
                    let hash = handle.info_hash().as_string();
                    {
                        let mut state = lock(&self.inner.state);
                        if let Some(rec) = state.torrents.get_mut(&hash)
                            && rec.auto_paused
                        {
                            rec.auto_paused = false;
                            state.dirty = true;
                        }
                    }
                    session.unpause(&handle).await.map_err(engine)?;
                    self.inner.health_poke.notify_one();
                }
                self.flush();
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
    ) -> Result<bool> {
        let Some(current) = handle.only_files() else {
            return Ok(false); // already everything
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
            return Ok(false);
        }
        tokio::time::timeout(Duration::from_secs(30), handle.wait_until_initialized())
            .await
            .map_err(|_| TorrentError::Timeout)?
            .map_err(engine)?;
        self.session()
            .update_only_files(handle, &merged)
            .await
            .map_err(engine)?;
        Ok(true)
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
        let hash = h.info_hash().as_string();
        if !h.is_paused() {
            self.session().pause(&h).await.map_err(engine)?;
        }
        self.set_auto_paused(&hash, false);
        Ok(())
    }

    pub async fn resume(&self, id: u64) -> Result<()> {
        let h = self.handle(id)?;
        let hash = h.info_hash().as_string();
        if !h.with_state(|s| matches!(s, ManagedTorrentState::Live(_))) {
            self.session().unpause(&h).await.map_err(engine)?;
        }
        self.set_auto_paused(&hash, false);
        self.inner.health_poke.notify_one();
        Ok(())
    }

    fn set_auto_paused(&self, hash: &str, auto_paused: bool) {
        let mut state = lock(&self.inner.state);
        let Some(rec) = state.torrents.get_mut(hash) else {
            return;
        };
        if rec.auto_paused == auto_paused {
            return;
        }
        rec.auto_paused = auto_paused;
        state.dirty = true;
        state.urgent = true;
        if let Err(e) = state.save(&self.inner.saver) {
            log::warn!("cannot save torrent state: {e}");
        }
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

    /// Enforces `max_active_seeds` right after session startup or recovery.
    /// Waits briefly for previously completed torrents to finish fastresume so
    /// excess restored seeds are paused before seeding freely.
    async fn enforce_seed_slots_on_start(&self) {
        let max_active_seeds = lock(&self.inner.cfg).max_active_seeds;
        if max_active_seeds > 0 {
            let completed_hashes: HashSet<String> = {
                let state = lock(&self.inner.state);
                state
                    .torrents
                    .iter()
                    .filter(|(_, r)| r.completed_at.is_some())
                    .map(|(h, _)| h.clone())
                    .collect()
            };
            if !completed_hashes.is_empty() {
                let waiting: Vec<ManagedTorrentHandle> = self.session().with_torrents(|it| {
                    it.filter(|(_, h)| {
                        completed_hashes.contains(&h.info_hash().as_string())
                            && matches!(
                                h.stats().state,
                                TorrentStatsState::Initializing { paused: false }
                            )
                    })
                    .map(|(_, h)| h.clone())
                    .collect()
                });
                if !waiting.is_empty() {
                    let _ = tokio::time::timeout(Duration::from_secs(2), async {
                        for h in &waiting {
                            let _ = h.wait_until_initialized().await;
                        }
                    })
                    .await;
                }
            }
        }
        self.enforce_seed_slots().await;
    }

    /// Pauses excess live seeds (marking `auto_paused = true`) and resumes
    /// `auto_paused` seeds when active slots open up.
    async fn enforce_seed_slots(&self) {
        let max_active_seeds = lock(&self.inner.cfg).max_active_seeds;
        let snaps = self.snapshots();
        let items = policy_items(&snaps);
        let actions = policy::seeds_to_pause_and_resume(&items, max_active_seeds);
        if actions.pause.is_empty() && actions.resume.is_empty() {
            return;
        }
        let session = self.session();
        for id in actions.pause {
            let Some(h) = usize::try_from(id)
                .ok()
                .and_then(|i| session.get(TorrentIdOrHash::Id(i)))
            else {
                continue;
            };
            let hash = h.info_hash().as_string();
            let st = h.stats();
            if !(matches!(st.state, TorrentStatsState::Live) && st.finished) {
                continue;
            }
            match session.pause(&h).await {
                Ok(()) => self.set_auto_paused(&hash, true),
                Err(e) => log::warn!("cannot auto-pause seed {id}: {e:#}"),
            }
        }
        for id in actions.resume {
            let Some(h) = usize::try_from(id)
                .ok()
                .and_then(|i| session.get(TorrentIdOrHash::Id(i)))
            else {
                continue;
            };
            let hash = h.info_hash().as_string();
            let still_auto_paused = lock(&self.inner.state)
                .torrents
                .get(&hash)
                .is_some_and(|r| r.auto_paused);
            if !still_auto_paused || !h.is_paused() {
                continue;
            }
            match session.unpause(&h).await {
                Ok(()) => self.set_auto_paused(&hash, false),
                Err(e) => log::warn!("cannot auto-resume seed {id}: {e:#}"),
            }
        }
    }

    /// Removes (keeping files) complete torrents that hit `no_seed`, the ratio,
    /// the day limit or the total-upload cap, enforces `max_active_seeds`, and
    /// returns the removed torrents. Call periodically.
    pub async fn enforce_seed_policy(&self) -> Vec<TorrentStatus> {
        let policy = lock(&self.inner.cfg).policy();
        let snaps = self.snapshots();
        let items = policy_items(&snaps);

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
        self.enforce_seed_slots().await;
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
    if (live_state || (known_state && !complete)) && rec.auto_paused {
        rec.auto_paused = false;
        changed = true;
        state.urgent = true;
    }
    let uploaded = rec.uploaded;
    let completed_at = rec.completed_at;
    let auto_paused = rec.auto_paused;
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
        live: live_state,
        auto_paused,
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

    #[test]
    fn net_options_defaults_disable_local_discovery() {
        let net = NetOptions::default();
        assert!(net.dht);
        assert!(net.listen);
        assert!(net.upnp);
        assert!(!net.local_discovery);
    }

    #[test]
    fn net_options_for_session_disables_dht_and_listen_when_calm() {
        let off = NetOptions::for_session(true, false, false);
        assert!(!off.dht && !off.listen && !off.upnp && !off.local_discovery);
        assert_eq!(peer_limit_for(off), PEER_LIMIT_CALM);

        let saver = NetOptions::for_session(false, true, false);
        assert!(!saver.dht && !saver.listen && !saver.upnp && !saver.local_discovery);
        assert_eq!(peer_limit_for(saver), PEER_LIMIT_CALM);

        let noseed = NetOptions::for_session(false, false, true);
        assert!(noseed.dht && !noseed.listen && !noseed.upnp && !noseed.local_discovery);
        assert_eq!(peer_limit_for(noseed), PEER_LIMIT);

        let full = NetOptions::for_session(false, false, false);
        assert!(full.dht && full.listen && full.upnp && !full.local_discovery);
    }

    #[test]
    fn upnp_disabled_when_no_seed_is_enabled() {
        let net = NetOptions::default();
        let mut cfg = TorrentConfig {
            downloads_dir: PathBuf::new(),
            state_dir: PathBuf::new(),
            no_seed: true,
            seed_ratio: 0.0,
            seed_days: 0,
            seed_limit_gb: 0,
            max_active_seeds: 0,
            download_limit_kbps: 0,
            upload_limit_kbps: 0,
        };
        assert!(!upnp_enabled(&cfg, net));
        assert!(!listen_enabled(&cfg, net));
        cfg.no_seed = false;
        assert!(upnp_enabled(&cfg, net));
        assert!(listen_enabled(&cfg, net));
        assert!(!upnp_enabled(&cfg, NetOptions { upnp: false, ..net }));
        assert!(!listen_enabled(&cfg, NetOptions { listen: false, ..net }));
    }

    #[test]
    fn health_interval_relaxes_when_idle_or_seeding_only() {
        assert_eq!(health_interval_for(SessionActivity::Active), HEALTH_INTERVAL);
        assert_eq!(
            health_interval_for(SessionActivity::SeedingOnly),
            SEED_ONLY_HEALTH_INTERVAL
        );
        assert_eq!(
            health_interval_for(SessionActivity::Idle),
            SEED_ONLY_HEALTH_INTERVAL
        );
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
            max_active_seeds: 0,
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
