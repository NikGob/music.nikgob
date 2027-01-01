//! The owner's devices find each other on the home network, pair once and
//! trust each other from then on (the ring of certificates), see each
//! other's state, and reach each other's API.
//!
//! [`start`] runs the mesh on a thread of its own with its own tokio
//! runtime, like the API. It follows the runtime's view: `[mesh] enabled`
//! turns it on and off; it reports what is live with
//! [`nikgob_view::Command::MeshUpdate`] and takes the network commands the
//! runtime passes on to it (pairing, invites, forgetting).
//!
//! On the network: one iroh (QUIC) endpoint per instance, its node id the
//! public half of `mesh/node.key`; relays and address lookups off (LAN
//! only); addresses come from mDNS. ALPNs: `nikgob/pair/1` (pairing, the
//! only thing that answers a device not in the ring, and only with
//! SPAKE2), `nikgob/ctl/1` (presence, heartbeats, the ring's updates) and
//! `nikgob/http/1` (the tunnel to the API). Playing on another device
//! goes through the tunnel (`connect`).

mod connect;
pub mod discovery;
pub mod keys;
pub mod pair;
pub mod presence;
pub mod ring;
mod service;
mod stems;
pub mod ticket;
pub mod tunnel;
mod wire;

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Body;
use nikgob_runtime::RuntimeHandle;
use nikgob_view::{Command, MeshKind};
use tokio::sync::{mpsc, oneshot};

pub use keys::{MeshPaths, read_join_ticket, read_pair_code};
pub use ticket::linux_command;

pub const ALPN_PAIR: &[u8] = b"nikgob/pair/1";
pub const ALPN_CTL: &[u8] = b"nikgob/ctl/1";
pub const ALPN_HTTP: &[u8] = b"nikgob/http/1";
/// The UDP port the endpoint tries first (another one is taken when it is
/// busy: a second instance on the same computer).
pub const MESH_PORT: u16 = 47220;
/// Standard mDNS UDP port used by LAN discovery.
pub const MDNS_PORT: u16 = 5353;

/// Platform callback invoked with the active local UDP ports (QUIC + mDNS)
/// right after the mesh binds sockets or when the host asks to rebind them
/// (e.g. Android binding LAN sockets directly to physical Wi-Fi while a VPN is active).
pub type SocketBinder = Arc<dyn Fn(&[u16]) + Send + Sync>;

static SOCKET_BINDER: std::sync::Mutex<Option<SocketBinder>> = std::sync::Mutex::new(None);
static ACTIVE_PORTS: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
static ACTIVE_SERVICES: std::sync::Mutex<Vec<std::sync::Weak<service::Shared>>> = std::sync::Mutex::new(Vec::new());

fn invoke_socket_binder() {
    let binder = SOCKET_BINDER
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let ports = ACTIVE_PORTS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    if let Some(f) = binder
        && !ports.is_empty()
    {
        f(&ports);
    }
}

/// Registers a platform socket binder and invokes it immediately if mesh
/// sockets are already open.
pub fn set_socket_binder(binder: SocketBinder) {
    *SOCKET_BINDER.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(binder);
    invoke_socket_binder();
}

/// Wakes every live mesh service after an OS network transition (e.g. Android
/// Wi-Fi / LTE / Tailscale switch) so subnets, mDNS, and disconnected peers
/// reconnect immediately.
pub fn notify_network_changed() {
    let mut services = ACTIVE_SERVICES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    services.retain(|w| match w.upgrade() {
        Some(sh) => {
            sh.network_changed();
            true
        }
        None => false,
    });
}

/// Re-invokes the registered socket binder on the currently open mesh UDP ports
/// and wakes live mesh services to re-probe subnets and reconnect peers.
pub fn rebind_sockets() {
    invoke_socket_binder();
    notify_network_changed();
}

pub(crate) fn record_bound_ports(ports: Vec<u16>) {
    *ACTIVE_PORTS.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ports;
    invoke_socket_binder();
}

/// What the mesh needs of its host.
pub struct MeshContext {
    /// The data dir: the mesh's files go to `<data_dir>/mesh`.
    pub data_dir: PathBuf,
    /// This device's name while `[mesh] name` is empty (the computer's
    /// name: [`default_name`]).
    pub device_name: String,
    pub kind: MeshKind,
    pub runtime: RuntimeHandle,
    /// The API's routes in this process, for the tunnel (`None`: the
    /// tunnel refuses).
    pub api: Option<nikgob_api::LocalApi>,
    /// The wake the runtime calls on every change.
    pub wake: nikgob_api::Wake,
    /// This player's version, told to the others.
    pub version: String,
    /// No window: the code is written to `mesh/pair-code` and logged, and
    /// `nikgobd pair` hands tickets over through `mesh/join-request`.
    pub headless: bool,
    /// The library, synced with the owner's other devices (`None`: no sync).
    pub library: Option<nikgob_library::Library>,
}

/// The computer's name, for a device named nothing else.
pub fn default_name() -> String {
    let host = gethostname::gethostname().to_string_lossy().trim().to_owned();
    let name = ring::clean_name(&host);
    if name.is_empty() { "nikgob".to_owned() } else { name }
}

/// Why a request to another device failed.
#[derive(Debug, PartialEq, Eq)]
pub enum MeshError {
    /// The mesh is off or stopping.
    Stopped,
    /// No such device in the ring.
    NotPaired,
    /// The device cannot be reached now.
    Unreachable(String),
    /// The request did not go through.
    Http(String),
}

impl std::fmt::Display for MeshError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Stopped => write!(f, "the mesh is off"),
            Self::NotPaired => write!(f, "no such paired device"),
            Self::Unreachable(e) => write!(f, "the device cannot be reached: {e}"),
            Self::Http(e) => write!(f, "the request failed: {e}"),
        }
    }
}

impl std::error::Error for MeshError {}

/// Requests to the other devices' APIs, for other parts of the player
/// (playing on another device, the copies).
#[derive(Clone)]
pub struct MeshClient {
    sh: Arc<service::Shared>,
    rt: tokio::runtime::Handle,
}

struct AbortOnDrop<T>(Option<tokio::task::JoinHandle<T>>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

impl MeshClient {
    /// Sends `req` (its path is what counts: `/v1/state`) to the API of
    /// paired device `node_id` and gives its answer, the body streaming
    /// (a `Range` request works).
    pub async fn request(&self, node_id: &str, req: http::Request<Body>) -> Result<http::Response<Body>, MeshError> {
        let sh = self.sh.clone();
        let id = node_id.to_owned();
        let mut guard = AbortOnDrop(Some(self.rt.spawn(async move { sh.request(&id, req).await })));
        let res = guard.0.as_mut().expect("join handle present").await;
        guard.0 = None;
        res.map_err(|_| MeshError::Stopped)?
    }

    /// Whether `node_id` is connected now.
    pub fn online(&self, node_id: &str) -> bool {
        self.sh.online(node_id)
    }
}

/// How long a stopping mesh waits for the runtime to pass on the forgets
/// still waiting for their snackbar.
const FLUSH_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// The running mesh; [`MeshHandle::stop`] (or dropping it) stops it. Stop it
/// before the runtime: the devices still being forgotten are revoked first.
pub struct MeshHandle {
    stop: Option<oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
    client: MeshClient,
    runtime: RuntimeHandle,
}

impl MeshHandle {
    pub fn client(&self) -> MeshClient {
        self.client.clone()
    }

    /// Updates whether the host UI is currently backgrounded so peer discovery
    /// and reconnect polling can relax while the app is off-screen.
    pub fn set_backgrounded(&self, backgrounded: bool) {
        self.client.sh.set_backgrounded(backgrounded);
    }

    /// Wakes the mesh after a host network change (e.g. Wi-Fi reconnect or VPN
    /// toggle) so subnets refresh and disconnected peers dial immediately.
    pub fn network_changed(&self) {
        self.client.sh.network_changed();
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        if let Some(s) = self.stop.take() {
            nikgob_api::set_install_check(None);
            // The forgets still waiting reach the mesh before the stop (at
            // most [`FLUSH_WAIT`]); it does what it was given, revocations
            // written, before its thread ends.
            if !self.runtime.flush_mesh(FLUSH_WAIT) {
                log::debug!("mesh: no forgets passed on before the stop (the runtime is gone or busy)");
            }
            let _ = s.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for MeshHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Starts the mesh's thread. The runtime passes the network commands to it
/// from now on ([`RuntimeHandle::link_mesh`]).
pub fn start(ctx: MeshContext) -> std::io::Result<MeshHandle> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("nikgob-mesh-io").enable_all().build()?;
    let (cmd_tx, cmd_rx) = mpsc::channel::<Command>(64);
    let runtime = ctx.runtime.clone();
    let (api, data_dir, headless) = (ctx.api.clone(), ctx.data_dir.clone(), ctx.headless);
    let sh = Arc::new(service::Shared::new(ctx)?);
    {
        let mut services = ACTIVE_SERVICES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        services.retain(|w| w.strong_count() > 0);
        services.push(Arc::downgrade(&sh));
    }
    let client = MeshClient { sh: sh.clone(), rt: rt.handle().clone() };
    // `/install/` asks the invite itself, not the view of it.
    let held = Arc::downgrade(&sh);
    nikgob_api::set_install_check(Some(Arc::new(move |key: &str| held.upgrade().is_some_and(|s| s.install_key_ok(key)))));
    // Playing on another device: its network part.
    connect::start(rt.handle(), client.clone(), api, runtime.clone(), &data_dir, headless);
    // Karaoke stem offload over Mesh for devices without local ONNX (e.g. phone).
    stems::start(rt.handle(), client.clone(), runtime.clone());
    let runtime_link = runtime.clone();
    runtime_link.link_mesh(move |c| {
        if cmd_tx.try_send(c).is_err() {
            log::warn!("mesh: a command dropped (the mesh is busy or stopped)");
        }
    });
    let (stop_tx, stop_rx) = oneshot::channel();
    let thread = std::thread::Builder::new().name("nikgob-mesh".into()).spawn(move || {
        rt.block_on(service::run(sh, cmd_rx, stop_rx));
        rt.shutdown_timeout(std::time::Duration::from_secs(1));
    })?;
    Ok(MeshHandle { stop: Some(stop_tx), thread: Some(thread), client, runtime })
}

/// `nikgobd pair <ticket>` while no instance of `data_dir` runs: joins the
/// ring of the ticket's holder with a short-lived endpoint and keeps the
/// ring in `data_dir` (the instance takes it at its next start). The
/// holder's name.
pub fn pair_offline(data_dir: &std::path::Path, name: &str, kind: MeshKind, ticket: &str) -> Result<String, String> {
    pair_offline_replacing(data_dir, name, kind, ticket, false)
}

/// Like [`pair_offline`], optionally replacing an existing paired ring when
/// `replace` is true (`nikgobd pair --replace <ticket>`).
pub fn pair_offline_replacing(
    data_dir: &std::path::Path,
    name: &str,
    kind: MeshKind,
    ticket: &str,
    replace: bool,
) -> Result<String, String> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| e.to_string())?;
    let paths = MeshPaths::of(data_dir);
    let out = rt.block_on(service::join_offline(&paths, name, kind, ticket, replace));
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    out
}

/// Like [`pair_offline_replacing`], merges the existing ring into the target
/// invite before switching this device. The old ring stays on disk until all
/// target eligibility checks pass.
pub fn pair_offline_merging(
    data_dir: &std::path::Path,
    name: &str,
    kind: MeshKind,
    ticket: &str,
) -> Result<String, String> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| e.to_string())?;
    let paths = MeshPaths::of(data_dir);
    let out = rt.block_on(service::merge_offline(&paths, name, kind, ticket));
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    out
}

/// `nikgobd pair <ticket>` while the instance of `data_dir` runs: hands the
/// ticket to it and waits (at most `wait`) for what came of it. The
/// holder's name.
pub fn pair_through_running(data_dir: &std::path::Path, ticket: &str, wait: std::time::Duration) -> Result<String, String> {
    pair_through_running_replacing(data_dir, ticket, false, wait)
}

/// Like [`pair_through_running`], optionally replacing an existing ring when
/// `replace` is true (`nikgobd pair --replace <ticket>`).
pub fn pair_through_running_replacing(
    data_dir: &std::path::Path,
    ticket: &str,
    replace: bool,
    wait: std::time::Duration,
) -> Result<String, String> {
    service::hand_over_replacing(&MeshPaths::of(data_dir), ticket, replace, wait)
}

/// Like [`pair_through_running_replacing`], but migrates the existing ring's
/// eligible members into the target ring before switching this device.
pub fn pair_through_running_merging(data_dir: &std::path::Path, ticket: &str, wait: std::time::Duration) -> Result<String, String> {
    service::hand_over_merging(&MeshPaths::of(data_dir), ticket, wait)
}

/// `nikgobd leave` while no instance of `data_dir` runs: removes local ring
/// files and cached replica state so the daemon starts unpaired.
pub fn leave_offline(data_dir: &std::path::Path) -> Result<bool, String> {
    service::leave_offline(&MeshPaths::of(data_dir))
}

/// `nikgobd leave` while the instance of `data_dir` runs: asks the live mesh
/// service to leave its ring cleanly.
pub fn leave_through_running(data_dir: &std::path::Path, wait: std::time::Duration) -> Result<String, String> {
    service::hand_over_leave(&MeshPaths::of(data_dir), wait)
}

/// `nikgobd admit <nkj1> [owner|guest]` while no instance of `data_dir` runs.
pub fn admit_offline(
    data_dir: &std::path::Path,
    name: &str,
    kind: MeshKind,
    ticket: &str,
    scope: nikgob_view::MeshScope,
) -> Result<String, String> {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().map_err(|e| e.to_string())?;
    let paths = MeshPaths::of(data_dir);
    let out = rt.block_on(service::admit_offline(&paths, name, kind, ticket, scope));
    rt.shutdown_timeout(std::time::Duration::from_secs(1));
    out
}

/// `nikgobd admit <nkj1> [owner|guest]` while the instance of `data_dir` runs.
pub fn admit_through_running(
    data_dir: &std::path::Path,
    ticket: &str,
    scope: nikgob_view::MeshScope,
    wait: std::time::Duration,
) -> Result<String, String> {
    service::hand_over_admit(&MeshPaths::of(data_dir), ticket, scope, wait)
}

#[cfg(test)]
mod abort_on_drop_tests {
    use super::AbortOnDrop;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    #[tokio::test]
    async fn dropping_guarded_request_aborts_spawned_task() {
        let dropped = Arc::new(AtomicBool::new(false));
        struct Flag(Arc<AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        let flag = Flag(dropped.clone());
        let pending = async move {
            let mut guard = AbortOnDrop(Some(tokio::spawn(async move {
                let _flag = flag;
                std::future::pending::<()>().await;
            })));
            let _ = guard.0.as_mut().expect("join handle present").await;
            guard.0 = None;
        };
        let timed_out = tokio::time::timeout(Duration::from_millis(20), pending).await;
        assert!(timed_out.is_err());

        let deadline = Instant::now() + Duration::from_secs(2);
        while !dropped.load(Ordering::SeqCst) && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(dropped.load(Ordering::SeqCst), "spawned task should abort when caller drops");
    }
}
