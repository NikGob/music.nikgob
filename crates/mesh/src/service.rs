//! The mesh service: the endpoint and mDNS while the mesh is on, the links
//! to the paired devices (presence, heartbeats, the ring's news), pairing
//! both ways, the tunnel, and what it reports to the runtime.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, Endpoint, RecvStream, RelayMode, SendStream, VarInt, presets};
use iroh::{EndpointAddr, PublicKey, SecretKey};
use mdns_sd::ServiceDaemon;
use nikgob_api::LocalApi;
use nikgob_runtime::RuntimeHandle;
use nikgob_core::i18n::mesh::fmt_open_net_in;
use nikgob_core::i18n::{Locale, locale, mesh, mesh_in};
use nikgob_view::{
    Command, MeshCopy, MeshInvite, MeshKind, MeshNearbyView, MeshNodeView, MeshPairing, MeshPairingError, MeshRefusal,
    MeshScope, MeshServiceError, MeshSnapshot, MeshSnapshotNode, MeshTicketError,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore, mpsc, oneshot, watch};

use crate::discovery::{self, Table};
use crate::keys::{self, MeshPaths};
use crate::pair::{self, Grant, Me, PairError, PairHost, Refusal};
use crate::presence::{self, Presence};
use crate::ring::{Cert, Revocation, Ring, RingError, clean_name, hex, parse_id};
use crate::ticket::{self, Ticket};
use crate::wire::write_frame;
use crate::{ALPN_CTL, ALPN_HTTP, ALPN_PAIR, MESH_PORT, MeshContext};

/// The library's sync with the other devices (a child of this module: it
/// reads the ring and the links as they are here).
#[path = "sync.rs"]
mod sync;

/// The library's files on this device by the profile the ring holder gives
/// it, and the copies this computer's masters have on the others (a child
/// of this module for the same reason).
#[path = "replica.rs"]
mod replica;

/// The links to the paired devices: the control protocol, the dials, the
/// incoming connections, and the tunnel (a child of this module).
#[path = "service_links.rs"]
mod service_links;

/// The pairing's side of the service and the view's stamp (a child of this
/// module).
#[path = "service_pair.rs"]
mod service_pair;

use service_links::{accept_loop, browse_loop, dial_loop};
use service_pair::{HostRef, ViewStamp, network_snapshot, sleep_opt};

/// A link sends its presence at least this often to `0.2.4+` peers…
const HEARTBEAT: Duration = Duration::from_secs(25);
/// …and every 5 s to pre-`0.2.4` peers whose `OFFLINE_AFTER` is still 15 s.
const LEGACY_HEARTBEAT: Duration = Duration::from_secs(5);
/// …and a link that hears nothing for this long is dropped (offline).
const OFFLINE_AFTER: Duration = Duration::from_secs(75);
/// A control frame write must complete within this or the link is dropped.
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the devices without a link are dialled.
const DIAL_EVERY: Duration = Duration::from_secs(2);
/// Backed-off dial interval when offline (no subnets and no peers to dial/verify).
const DIAL_IDLE_MAX: Duration = Duration::from_secs(15);
/// Relaxed dial cadence while backgrounded, metered, or in low-bandwidth mode.
const DIAL_RELAXED: Duration = Duration::from_secs(30);
/// Upper bound for idle dial polling while relaxed.
const DIAL_RELAXED_MAX: Duration = Duration::from_secs(120);
const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// A failed dial waits 2^n seconds, at most this long, before the next.
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Maximum failed-dial backoff while backgrounded, metered, or in low-bandwidth mode.
const BACKOFF_RELAXED_MAX: Duration = Duration::from_secs(300);
/// The device with the greater id dials too once it waited this long for
/// the other to dial it.
const TIE_WAIT: Duration = Duration::from_secs(8);
const HANDSHAKE: Duration = Duration::from_secs(10);
const PAIR_TIMEOUT: Duration = Duration::from_secs(30);
/// An endpoint that could not be bound is tried again this often.
const RETRY: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_secs(2);
/// Relaxed tick interval when steady (no active invite and not headless).
const TICK_STEADY: Duration = Duration::from_secs(15);
/// Further relaxed tick interval while backgrounded, metered, or in low-bandwidth mode.
const TICK_RELAXED: Duration = Duration::from_secs(60);
/// Minimum interval between local `sync_rev` refreshes triggered by ViewState updates.
const SYNC_REV_GAP: Duration = Duration::from_secs(1);
/// Changes are reported to the runtime at most this often.
const PUBLISH_GAP: Duration = Duration::from_millis(150);
/// Incoming connections being set up at once (the QUIC handshake, then a
/// pairing or a link's hello); more are turned away.
const MAX_HANDSHAKES: usize = 16;
/// Tunnelled requests one device may have running here at once; the next
/// stream is taken when one ends.
const MAX_STREAMS: usize = 32;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// The control link's messages (ALPN `nikgob/ctl/1`).
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Ctl {
    /// The first message both ways: the ring, every certificate and
    /// revocation the sender knows, its presence.
    Hello { ring: String, certs: Vec<Cert>, revoked: Vec<Revocation>, presence: Presence },
    /// The link is refused; the revocations say why when this device was
    /// forgotten.
    Refuse { reason: String, revoked: Vec<Revocation> },
    Presence { presence: Presence },
    /// The ring changed (a device paired, renamed by the holder, forgotten).
    /// Optionally carries `ring_key` (hex of 32-byte Ed25519 secret) ONLY on
    /// targeted updates to an authenticated `Owner` peer that lacks `ring.key`.
    /// Older `0.2.3` peers ignore unknown JSON fields safely.
    Ring {
        certs: Vec<Cert>,
        revoked: Vec<Revocation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ring_key: Option<String>,
    },
}

impl std::fmt::Debug for Ctl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Hello { ring, certs, revoked, presence } => f
                .debug_struct("Hello")
                .field("ring", ring)
                .field("certs", &certs.len())
                .field("revoked", &revoked.len())
                .field("presence", presence)
                .finish(),
            Self::Refuse { reason, revoked } => f
                .debug_struct("Refuse")
                .field("reason", reason)
                .field("revoked", &revoked.len())
                .finish(),
            Self::Presence { presence } => f
                .debug_struct("Presence")
                .field("presence", presence)
                .finish(),
            Self::Ring { certs, revoked, ring_key } => f
                .debug_struct("Ring")
                .field("certs", &certs.len())
                .field("revoked", &revoked.len())
                .field("ring_key", &ring_key.as_ref().map(|_| "<redacted>"))
                .finish(),
        }
    }
}

/// Why pairing a nearby device failed: a wrong code (its window shakes,
/// no word) or the cause as data.
enum NearbyFail {
    WrongCode,
    Said(MeshPairingError),
}

/// A paired device as the links know it.
#[derive(Default)]
struct Peer {
    /// The current link: its number and whether this side dialled it.
    link: Option<(u64, bool)>,
    dialing: bool,
    presence: Option<Presence>,
    last_seen_ms: Option<i64>,
    /// The address it was last dialled at.
    addr: Option<SocketAddr>,
    /// Additional reachable addresses learned from presence / peer gossip
    /// (e.g. Tailscale IP alongside LAN IP).
    extra_addrs: Vec<SocketAddr>,
    fails: u32,
    retry_at: Option<Instant>,
    /// Since when a link is wanted (for [`TIE_WAIT`]).
    wanted_since: Option<Instant>,
}

struct Invite {
    id: [u8; 8],
    secret: [u8; 16],
    expires_ms: i64,
    tries: u32,
    ticket: String,
    /// The key that opens `/install/` while it lives
    /// ([`nikgob_core::releases::download_key`]).
    key: String,
    /// What a device that joins with it becomes.
    scope: MeshScope,
}

/// Whether the invite `held` opens `/install/` to `key` at `now` (unix ms):
/// alive, not spent by wrong tries, its download key (constant time).
fn invite_opens(held: Option<&Invite>, key: &str, now: i64) -> bool {
    held.is_some_and(|i| i.tries < pair::TRIES && now < i.expires_ms && nikgob_core::releases::same_secret(i.key.as_bytes(), key.as_bytes()))
}

/// What a joiner becomes: the scope of the invite `held` when it joins
/// with an invite (`invite`, its id: checked alive before), an owner when
/// the holder added it by its code.
fn joiner_scope(invite: Option<&str>, held: Option<&Invite>) -> MeshScope {
    match (invite, held) {
        (Some(id), Some(i)) if hex(&i.id) == id => i.scope,
        _ => MeshScope::Owner,
    }
}

struct Code {
    code: String,
    tries: u32,
    busy: bool,
}

/// A tunnel connection a device opened here, kept so that it can be closed
/// when the ring forgets the device or makes it a guest.
struct HttpIn {
    n: u64,
    peer: PublicKey,
    conn: Connection,
    /// The device's scope when the connection opened.
    scope: MeshScope,
}

struct State {
    name: String,
    kind: MeshKind,
    ring: Option<Ring>,
    ring_key: Option<SecretKey>,
    running: bool,
    port: Option<u16>,
    lan: Option<IpAddr>,
    /// This device's home network subnets: only addresses inside them are
    /// dialled or remembered.
    subnets: Vec<discovery::Subnet>,
    /// Cached reachable mesh addresses (LAN + Tailscale) refreshed in `tick()`
    /// and `start_node()` so `follow_view()` does zero OS interface queries.
    cached_mesh_addrs: Vec<IpAddr>,
    /// Peer ids currently marked sync-off in the view (change wakes `sync_poke`).
    sync_off: HashSet<String>,
    peers: HashMap<PublicKey, Peer>,
    table: Table,
    /// Addresses the runtime keeps for the paired devices.
    known: HashMap<PublicKey, SocketAddr>,
    pairing: MeshPairing,
    pairing_gen: u64,
    pairing_task: Option<tokio::task::JoinHandle<()>>,
    invite: Option<Invite>,
    code: Option<Code>,
    error: Option<MeshServiceError>,
    next_link: u64,
}

/// The endpoint and the announcement while the mesh is on.
struct Node {
    ep: Endpoint,
    mdns: Option<ServiceDaemon>,
    announced: Mutex<Option<String>>,
    /// The addresses announced (told in the log when they change).
    said: Mutex<Vec<IpAddr>>,
    stop: watch::Sender<bool>,
    port: u16,
}

pub(crate) struct Shared {
    paths: MeshPaths,
    key: SecretKey,
    rt: RuntimeHandle,
    api: Option<LocalApi>,
    wake: nikgob_api::Wake,
    version: String,
    headless: bool,
    default_name: String,
    state: Mutex<State>,
    changed: Notify,
    /// Wakes `sync::run` immediately when peers connect, mesh starts, or ring changes.
    sync_poke: Notify,
    /// Wakes `dial_loop` immediately when subnets, discovered peers, or links change.
    dial_poke: Notify,
    ring_rev: watch::Sender<u64>,
    presence: watch::Sender<Presence>,
    node: Mutex<Option<Arc<Node>>>,
    http: Mutex<HashMap<PublicKey, Connection>>,
    /// The tunnel connections other devices opened here (with a counter).
    http_in: Mutex<(u64, Vec<HttpIn>)>,
    /// Each device's room for running tunnelled requests.
    streams: Mutex<HashMap<PublicKey, Arc<Semaphore>>>,
    library: Option<nikgob_library::Library>,
    /// Local change-log revision used for the last advertised [`Presence::sync_rev`].
    heads_at: AtomicU64,
    refreshing_heads: tokio::sync::Mutex<()>,
    /// True while the host UI is off-screen / backgrounded (e.g. Android surface detached).
    backgrounded: AtomicBool,
    /// This device's pull of the library's files and the pauses asked here.
    replica: replica::ReplicaShared,
    /// What each device holds of the files the replica plan gives it, here
    /// for the devices that do not tell it themselves, counted by
    /// [`replica::count_copies`].
    copies: Mutex<HashMap<String, MeshCopy>>,
}

/// Binds an endpoint with `key`: LAN only, every ALPN of the mesh; on
/// [`MESH_PORT`] if it is free (`local`: 127.0.0.1, any port, for tests).
pub(crate) async fn bind(key: &SecretKey, local: bool) -> Result<Endpoint, String> {
    let alpns = vec![ALPN_PAIR.to_vec(), ALPN_CTL.to_vec(), ALPN_HTTP.to_vec()];
    let tries: Vec<String> = if local { vec!["127.0.0.1:0".to_owned()] } else { vec![format!("0.0.0.0:{MESH_PORT}"), "0.0.0.0:0".to_owned()] };
    let mut last = String::from("no address");
    for at in &tries {
        let builder = Endpoint::builder(presets::Minimal)
            .secret_key(key.clone())
            .alpns(alpns.clone())
            .relay_mode(RelayMode::Disabled)
            .clear_address_lookup()
            .clear_ip_transports();
        let builder = match builder.bind_addr(at.as_str()) {
            Ok(b) => b,
            Err(e) => {
                last = e.to_string();
                continue;
            }
        };
        match builder.bind().await {
            Ok(ep) => return Ok(ep),
            Err(e) => {
                log::info!("mesh: cannot bind {at}: {e}");
                last = e.to_string();
            }
        }
    }
    Err(last)
}

/// Dials `id` at `addrs` for `alpn`.
async fn connect(ep: &Endpoint, id: PublicKey, addrs: &[SocketAddr], alpn: &[u8]) -> Result<Connection, String> {
    if addrs.is_empty() {
        return Err("no address".to_owned());
    }
    let mut addr = EndpointAddr::new(id);
    for a in addrs {
        addr = addr.with_ip_addr(*a);
    }
    match tokio::time::timeout(DIAL_TIMEOUT, ep.connect(addr, alpn)).await {
        Ok(Ok(c)) => Ok(c),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("timed out".to_owned()),
    }
}

/// Writes one control frame with a bounded timeout so a stalled QUIC stream
/// cannot starve `OFFLINE_AFTER` or shutdown.
async fn write_ctl(send: &mut SendStream, msg: &Ctl) -> bool {
    matches!(tokio::time::timeout(WRITE_TIMEOUT, write_frame(send, msg)).await, Ok(Ok(())))
}

/// Ends an exchange on one stream: this side's end is sent, the other
/// side's awaited (so the last message is read before the close).
async fn wind_down(conn: &Connection, send: &mut SendStream, recv: &mut RecvStream) {
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(3), recv.read_to_end(4096)).await;
    conn.close(VarInt::from_u32(0), b"done");
}

/// Joins the ring of `t`'s holder from endpoint `ep`.
async fn join_ticket(ep: &Endpoint, me: &Me, t: &Ticket) -> Result<(Grant, String), PairError> {
    let conn = connect(ep, t.holder, &t.addrs, ALPN_PAIR).await.map_err(PairError::Io)?;
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| PairError::Io(e.to_string()))?;
    let out = match tokio::time::timeout(PAIR_TIMEOUT, pair::join(&mut recv, &mut send, me, &t.holder, &t.invite, &t.secret)).await {
        Ok(r) => r,
        Err(_) => Err(PairError::Io("timed out".to_owned())),
    };
    wind_down(&conn, &mut send, &mut recv).await;
    out
}

/// A ticket's text, checked, with only the addresses inside this device's
/// home network subnets (none left: nothing is dialled).
fn ticket_on_lan(text: &str) -> Result<Ticket, MeshTicketError> {
    let mut t = ticket_of(text)?;
    let subnets = discovery::lan_subnets();
    t.addrs.retain(|a| discovery::on_lan(a.ip(), &subnets));
    Ok(t)
}

/// A ticket's text, checked: decodes (directly or extracted from a pairing
/// URL / `nikgobd pair` command), not expired.
fn ticket_of(text: &str) -> Result<Ticket, MeshTicketError> {
    let t = match Ticket::decode(text) {
        Ok(t) => t,
        Err(ticket::TicketError::NotATicket) => {
            let extracted = ticket::extract(text).ok_or(MeshTicketError::NotATicket)?;
            Ticket::decode(&extracted).map_err(ticket_failure)?
        }
        Err(e) => return Err(ticket_failure(e)),
    };
    if t.expired(now_ms()) {
        return Err(MeshTicketError::Expired);
    }
    Ok(t)
}

/// [`ticket::TicketError`] as the view's data.
fn ticket_failure(e: ticket::TicketError) -> MeshTicketError {
    match e {
        ticket::TicketError::NotATicket => MeshTicketError::NotATicket,
        ticket::TicketError::Version => MeshTicketError::Version,
        ticket::TicketError::Expired => MeshTicketError::Expired,
    }
}

/// [`PairError`] as the view's data.
fn pair_failure(e: &PairError) -> MeshPairingError {
    match e {
        PairError::Wrong | PairError::Refused(Refusal::WrongCode) => MeshPairingError::Refused(MeshRefusal::WrongCode),
        PairError::Refused(r) => MeshPairingError::Refused(match r {
            Refusal::WrongCode => MeshRefusal::WrongCode,
            Refusal::NoInvite => MeshRefusal::NoInvite,
            Refusal::Busy => MeshRefusal::Busy,
            Refusal::Paired => MeshRefusal::Paired,
            Refusal::NotHolder => MeshRefusal::NotHolder,
            Refusal::Internal => MeshRefusal::Internal,
            Refusal::Full => MeshRefusal::Full,
        }),
        PairError::Protocol => MeshPairingError::Protocol,
        PairError::Io(_) => MeshPairingError::NoLink,
        PairError::Ring(_) => MeshPairingError::SaveFailed,
    }
}

/// Validates and persists `ring.key` from a pairing [`Grant`]:
/// - ONLY accepted when `ring.me.scope == MeshScope::Owner`,
/// - decoded to exact 32 bytes and verified against `ring.public`,
/// - written atomically with mode `0600`.
/// For non-Owner (Guest) or missing/invalid keys, deletes any stale local
/// `ring.key`. Never logs secret key material.
fn persist_grant_ring_key(paths: &MeshPaths, ring: &Ring, raw: Option<&str>) -> Option<SecretKey> {
    keys::remove_ring_key_backup(paths);
    if ring.me.scope != MeshScope::Owner {
        keys::remove_ring_key(paths);
        return None;
    }
    let Some(raw) = raw else {
        keys::remove_ring_key(paths);
        return None;
    };
    let Some(rk) = keys::decode_ring_key(raw, &ring.public) else {
        log::warn!("mesh: ignoring invalid ring key in pairing grant");
        keys::remove_ring_key(paths);
        return None;
    };
    if let Err(e) = keys::write_ring_key(paths, &rk) {
        log::error!("mesh: cannot write ring.key: {e}");
        return None;
    }
    Some(rk)
}

/// `nikgobd pair <ticket>` with no instance running.
pub(crate) async fn join_offline(paths: &MeshPaths, name: &str, kind: MeshKind, text: &str) -> Result<String, String> {
    let s = mesh();
    let key = keys::node_key(paths).map_err(|e| e.to_string())?;
    if let Ok(Some(_)) = Ring::load(&paths.ring(), &key.public()) {
        return Err(s.already_paired.to_owned());
    }
    let t = ticket_on_lan(text).map_err(|e| e.text_in(locale()))?;
    let ep = bind(&key, false).await.map_err(|e| fmt_open_net_in(locale(), &e))?;
    let me = Me { id: key.public(), name: clean_name(name), kind };
    let out = join_ticket(&ep, &me, &t).await;
    ep.close().await;
    let (grant, holder_name) = out.map_err(|e| e.user_message())?;
    let ring = Ring::received(&grant.ring, &key.public(), grant.cert, &grant.members, &grant.revoked).map_err(|e| e.to_string())?;
    ring.save(&paths.ring()).map_err(|e| e.to_string())?;
    let _ = persist_grant_ring_key(paths, &ring, grant.ring_key.as_deref());
    Ok(holder_name)
}

const REQUEST_FILE: &str = "join-request";
const RESULT_FILE: &str = "join-result";

/// `nikgobd pair <ticket>` with the instance running: the ticket goes to
/// it through a file of its data dir, the answer comes back the same way.
pub(crate) fn hand_over(paths: &MeshPaths, text: &str, wait: Duration) -> Result<String, String> {
    ticket_of(text).map_err(|e| e.text_in(locale()))?;
    let request = paths.dir.join(REQUEST_FILE);
    let result = paths.dir.join(RESULT_FILE);
    let _ = std::fs::remove_file(&result);
    keys::write_atomic(&request, text.trim().as_bytes(), true).map_err(|e| format!("{}: {e}", request.display()))?;
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if let Ok(answer) = std::fs::read_to_string(&result) {
            let _ = std::fs::remove_file(&result);
            let (status, rest) = answer.split_once('\n').unwrap_or((answer.as_str(), ""));
            return if status.trim() == "ok" { Ok(rest.trim().to_owned()) } else { Err(rest.trim().to_owned()) };
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = std::fs::remove_file(&request);
    Err(mesh().player_silent.to_owned())
}

impl Shared {
    pub(crate) fn new(ctx: MeshContext) -> std::io::Result<Self> {
        let paths = MeshPaths::of(&ctx.data_dir);
        let key = keys::node_key(&paths)?;
        let me = key.public();
        let ring = match Ring::load(&paths.ring(), &me) {
            Ok(r) => r,
            Err(RingError::Revoked) => {
                log::warn!("mesh: this device was forgotten by its ring");
                let _ = keys::wipe_ring(&paths);
                None
            }
            Err(e) => {
                log::warn!("mesh: {e}; in no ring until paired again");
                None
            }
        };
        let ring_key = match &ring {
            Some(r) if r.me.scope != MeshScope::Owner => {
                keys::remove_ring_key(&paths);
                keys::remove_ring_key_backup(&paths);
                None
            }
            Some(r) => match keys::read_key(&paths.ring_key()) {
                Ok(Some(k)) if k.public() == r.public => {
                    keys::remove_ring_key_backup(&paths);
                    Some(k)
                }
                Ok(other) => match keys::read_key(&paths.ring_key_backup()) {
                    Ok(Some(bak)) if bak.public() == r.public => {
                        log::warn!("mesh: recovering ring.key from interrupted rotation backup");
                        match keys::write_ring_key(&paths, &bak) {
                            Ok(()) => keys::remove_ring_key_backup(&paths),
                            Err(e) => log::error!("mesh: cannot restore ring.key from backup: {e}"),
                        }
                        Some(bak)
                    }
                    _ => {
                        if other.is_some() {
                            log::warn!("mesh: ring.key is not the ring's; not the ring holder");
                        }
                        None
                    }
                },
                Err(e) => {
                    log::warn!("mesh: ring.key: {e}");
                    match keys::read_key(&paths.ring_key_backup()) {
                        Ok(Some(bak)) if bak.public() == r.public => {
                            log::warn!("mesh: recovering ring.key from backup after read error");
                            if keys::write_ring_key(&paths, &bak).is_ok() {
                                keys::remove_ring_key_backup(&paths);
                            }
                            Some(bak)
                        }
                        _ => None,
                    }
                }
            },
            None => None,
        };
        if ring.is_some() {
            log::info!("mesh: in a ring{}", if ring_key.is_some() { " (its holder)" } else { "" });
        }
        let name = clean_name(&ctx.device_name);
        let state = State {
            name: if name.is_empty() { crate::default_name() } else { name.clone() },
            kind: ctx.kind,
            ring,
            ring_key,
            running: false,
            port: None,
            lan: None,
            subnets: Vec::new(),
            cached_mesh_addrs: Vec::new(),
            sync_off: HashSet::new(),
            peers: HashMap::new(),
            table: Table::default(),
            known: HashMap::new(),
            pairing: MeshPairing::Idle,
            pairing_gen: 0,
            pairing_task: None,
            invite: None,
            code: None,
            error: None,
            next_link: 0,
        };
        // The pauses asked here come back before the pull loop starts.
        let replica = replica::ReplicaShared::load(paths.dir.join(replica::PAUSED));
        if let Some(saved) = replica.assigned() {
            let clamped = replica::clamp_assigned(ctx.kind, saved.clone());
            if clamped != saved {
                replica.set_assigned(clamped);
            }
        }
        Ok(Self {
            paths,
            key,
            rt: ctx.runtime,
            api: ctx.api,
            wake: ctx.wake,
            version: ctx.version,
            headless: ctx.headless,
            default_name: if name.is_empty() { crate::default_name() } else { name },
            state: Mutex::new(state),
            changed: Notify::new(),
            sync_poke: Notify::new(),
            dial_poke: Notify::new(),
            ring_rev: watch::channel(0).0,
            presence: watch::channel(Presence::default()).0,
            node: Mutex::new(None),
            http: Mutex::new(HashMap::new()),
            http_in: Mutex::new((0, Vec::new())),
            streams: Mutex::new(HashMap::new()),
            library: ctx.library,
            heads_at: AtomicU64::new(u64::MAX),
            refreshing_heads: tokio::sync::Mutex::new(()),
            backgrounded: AtomicBool::new(false),
            replica,
            copies: Mutex::new(HashMap::new()),
        })
    }

    pub(crate) fn kind(&self) -> MeshKind {
        self.state.lock().kind
    }

    pub(crate) fn set_backgrounded(&self, backgrounded: bool) {
        let was = self.backgrounded.swap(backgrounded, Ordering::AcqRel);
        if was && !backgrounded {
            self.dial_poke.notify_one();
        }
    }

    pub(crate) fn is_metered_or_low_bandwidth(&self) -> bool {
        let st = self.rt.state();
        st.network_metered || st.prefs.low_bandwidth || st.prefs.offline_mode
    }

    pub(crate) fn is_relaxed(&self) -> bool {
        self.backgrounded.load(Ordering::Acquire) || self.is_metered_or_low_bandwidth()
    }

    fn notify(&self) {
        self.changed.notify_one();
    }

    pub(super) fn sync_presence_holder(&self, holder: bool) {
        self.presence.send_if_modified(|cur| {
            if cur.holder == holder {
                false
            } else {
                cur.holder = holder;
                true
            }
        });
    }

    /// The map's numbers of what each device holds of its plan: kept for
    /// the snapshot, the runtime told when they change.
    fn set_copies(&self, copies: HashMap<String, MeshCopy>) {
        let changed = {
            let mut c = self.copies.lock();
            if *c == copies {
                false
            } else {
                *c = copies;
                true
            }
        };
        if changed {
            self.notify();
        }
    }

    /// The ring changed: the links tell the others, and the tunnel
    /// connections of devices it no longer trusts as before are closed.
    fn bump_ring(&self) {
        self.ring_rev.send_modify(|n| *n = n.wrapping_add(1));
        self.recheck_http();
    }

    /// Closes the incoming tunnel connections of devices forgotten, or made
    /// guests since the connection opened (their running requests end too).
    fn recheck_http(&self) {
        let peers: Vec<PublicKey> = self.http_in.lock().1.iter().map(|h| h.peer).collect();
        if peers.is_empty() {
            return;
        }
        let now: HashMap<PublicKey, Option<MeshScope>> = {
            let s = self.state.lock();
            peers.iter().map(|p| (*p, s.ring.as_ref().and_then(|r| r.trusted(p)).map(|c| c.scope))).collect()
        };
        self.http_in.lock().1.retain(|h| {
            let keep = match now.get(&h.peer) {
                // Opened after the check: checked at its first request.
                None => true,
                Some(None) => false,
                Some(Some(scope)) => !(h.scope == MeshScope::Owner && *scope == MeshScope::Guest),
            };
            if !keep {
                log::info!("mesh: the tunnel of {} closed: the ring changed", h.peer.fmt_short());
                h.conn.close(VarInt::from_u32(3), b"ring changed");
            }
            keep
        });
    }

    fn track_http(&self, peer: &PublicKey, conn: &Connection, scope: MeshScope) -> u64 {
        let mut g = self.http_in.lock();
        g.0 += 1;
        let n = g.0;
        g.1.push(HttpIn { n, peer: *peer, conn: conn.clone(), scope });
        n
    }

    fn untrack_http(&self, n: u64) {
        self.http_in.lock().1.retain(|h| h.n != n);
    }

    fn stream_slots(&self, peer: &PublicKey) -> Arc<Semaphore> {
        self.streams.lock().entry(*peer).or_insert_with(|| Arc::new(Semaphore::new(MAX_STREAMS))).clone()
    }

    fn me(&self) -> Me {
        let s = self.state.lock();
        Me { id: self.key.public(), name: s.name.clone(), kind: s.kind }
    }

    pub(crate) fn online(&self, node_id: &str) -> bool {
        let Some(id) = parse_id(node_id) else { return false };
        self.state.lock().peers.get(&id).is_some_and(|p| p.link.is_some())
    }

    /// Last `sync_rev` advertised by peer `node_id` in its presence.
    pub(crate) fn peer_sync_rev(&self, node_id: &str) -> Option<u64> {
        let id = parse_id(node_id)?;
        self.state.lock().peers.get(&id).and_then(|p| p.presence.as_ref()).and_then(|pr| pr.sync_rev)
    }

    /// Whether connected peer `node_id` is reachable on a direct physical
    /// (non-Tailscale) LAN subnet vs. only over Tailscale / another tunnel.
    pub(crate) fn peer_on_lan(&self, node_id: &str) -> bool {
        let Some(id) = parse_id(node_id) else { return false };
        let s = self.state.lock();
        if s.table.by_id(&id).is_some_and(|x| x.addrs.iter().any(|a| discovery::is_direct_lan(a.ip(), &s.subnets))) {
            return true;
        }
        if let Some(p) = s.peers.get(&id) {
            if !p.extra_addrs.is_empty() {
                return p.extra_addrs.iter().any(|a| discovery::is_direct_lan(a.ip(), &s.subnets));
            }
            if let Some(a) = p.addr {
                return discovery::is_direct_lan(a.ip(), &s.subnets);
            }
        }
        s.known.get(&id).is_some_and(|a| discovery::is_direct_lan(a.ip(), &s.subnets))
    }

    fn heads_dirty(&self) -> bool {
        self.library.as_ref().is_some_and(|lib| self.heads_at.load(Ordering::Acquire) != lib.change_log_rev())
    }

    /// The sync loop and the view can notice the same write concurrently.
    /// Record the revision from before the snapshot, so a racing commit
    /// leaves the heads dirty for the next refresh.
    pub(crate) async fn refresh_sync_rev(&self) -> bool {
        if !self.heads_dirty() {
            return false;
        }
        let _guard = self.refreshing_heads.lock().await;
        let Some(lib) = self.library.clone() else { return false };
        let at = lib.change_log_rev();
        if self.heads_at.load(Ordering::Acquire) == at {
            return false;
        }
        let rev = if lib.sync_blocked().is_some() {
            None
        } else {
            let Ok(Ok(heads)) = tokio::task::spawn_blocking(move || lib.sync_heads()).await else {
                return false;
            };
            Some(sync::heads_rev(&heads))
        };
        let changed = self.presence.send_if_modified(|cur| {
            if cur.sync_rev == rev {
                return false;
            }
            cur.sync_rev = rev;
            true
        });
        self.heads_at.store(at, Ordering::Release);
        changed
    }

    fn trusted_cert(&self, id: &PublicKey) -> Option<Cert> {
        self.state.lock().ring.as_ref().and_then(|r| r.trusted(id).cloned())
    }

    /// Where `id` can be dialled, addresses inside this device's active
    /// home-LAN or Tailscale subnets only: mDNS first, then the last address
    /// that worked, then presence/gossip addresses, then the node row; sorted
    /// LAN IPv4 → Tailscale IPv4 → LAN IPv6 → Tailscale IPv6.
    fn addrs_of(&self, id: &PublicKey) -> Option<Vec<SocketAddr>> {
        let s = self.state.lock();
        let mut out: Vec<SocketAddr> = s.table.by_id(id).map(|x| x.addrs.clone()).unwrap_or_default();
        if let Some(p) = s.peers.get(id) {
            out.extend(p.addr);
            out.extend(p.extra_addrs.iter().copied());
        }
        out.extend(s.known.get(id).copied());
        out.retain(|a| discovery::on_lan(a.ip(), &s.subnets));
        out.sort_by_key(|a| (a.is_ipv6(), discovery::is_tailscale(a.ip())));
        let mut seen = HashSet::new();
        out.retain(|a| seen.insert(*a));
        (!out.is_empty()).then_some(out)
    }

    /// Learns LAN + Tailscale addresses advertised in `presence` (both the
    /// sender's own `addrs` and gossiped `peer_addrs` for other ring members).
    fn learn_presence_addrs(&self, peer: &PublicKey, presence: &Presence) {
        let me = self.key.public();
        let mut learned = false;
        {
            let mut s = self.state.lock();
            let parse_valid = |list: &[String]| -> Vec<SocketAddr> {
                let mut out: Vec<SocketAddr> = list
                    .iter()
                    .filter_map(|raw| raw.parse::<SocketAddr>().ok())
                    .map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()))
                    .filter(|a| a.port() != 0 && discovery::mesh_ip_ok(a.ip()))
                    .take(8)
                    .collect();
                out.sort_by_key(|a| (a.is_ipv6(), discovery::is_tailscale(a.ip()), a.ip().to_string()));
                out.dedup();
                out
            };
            let own_addrs = parse_valid(&presence.addrs);
            if !own_addrs.is_empty() {
                let p = s.peers.entry(*peer).or_default();
                if p.extra_addrs != own_addrs {
                    p.extra_addrs = own_addrs;
                    learned = true;
                }
            }
            let sender_is_owner = s.ring.as_ref().and_then(|r| r.trusted(peer)).is_some_and(|c| c.scope == MeshScope::Owner);
            if sender_is_owner && !presence.peer_addrs.is_empty() {
                let trusted_ids: HashSet<PublicKey> = s.ring.as_ref().map(|r| r.others().filter_map(Cert::node_id).collect()).unwrap_or_default();
                for (node_str, raw_addrs) in &presence.peer_addrs {
                    let Some(other_id) = parse_id(node_str) else { continue };
                    if other_id == me || other_id == *peer || !trusted_ids.contains(&other_id) {
                        continue;
                    }
                    let addrs = parse_valid(raw_addrs);
                    if addrs.is_empty() {
                        continue;
                    }
                    let entry = s.peers.entry(other_id).or_default();
                    for a in addrs {
                        if !entry.extra_addrs.contains(&a) && entry.extra_addrs.len() < 8 {
                            entry.extra_addrs.push(a);
                            learned = true;
                        }
                    }
                }
            }
        }
        if learned {
            self.dial_poke.notify_one();
        }
    }

    /// A ring member reached this device from `from`: kept as where it can
    /// be dialled when mDNS has nothing of it (the snapshot passes it to
    /// its node row). Only an address inside this device's home network
    /// subnets.
    fn remember_addr(&self, peer: &PublicKey, from: Option<SocketAddr>) {
        let Some(from) = from.map(|a| SocketAddr::new(a.ip().to_canonical(), a.port())) else { return };
        if self.trusted_cert(peer).is_none() {
            return;
        }
        let changed = {
            let mut s = self.state.lock();
            if !discovery::on_lan(from.ip(), &s.subnets) {
                return;
            }
            let p = s.peers.entry(*peer).or_default();
            let changed = p.addr != Some(from);
            p.addr = Some(from);
            changed
        };
        if changed {
            log::info!("mesh: {} reached this device from {from}", peer.fmt_short());
            self.notify();
        }
    }

    /// This device's presence as `peer` hears it: a guest's device hears
    /// nothing of what the owner's devices store, pause, or gossip.
    fn presence_for(&self, peer: &PublicKey, mut p: Presence) -> Presence {
        let owner = self.trusted_cert(peer).is_some_and(|c| c.scope == MeshScope::Owner);
        if !owner {
            p.holder = false;
            p.assign.clear();
            p.pause.clear();
            p.peer_addrs.clear();
            p.sync_rev = None;
            p.guest_tokens.clear();
        } else {
            let s = self.state.lock();
            if let Some(r) = s.ring.as_ref() {
                let mut gossip = Vec::new();
                for c in r.others() {
                    let Some(id) = c.node_id() else { continue };
                    if &id == peer {
                        continue;
                    }
                    let mut addrs: Vec<SocketAddr> = s.table.by_id(&id).map(|x| x.addrs.clone()).unwrap_or_default();
                    if let Some(pe) = s.peers.get(&id) {
                        addrs.extend(pe.addr);
                        addrs.extend(pe.extra_addrs.iter().copied());
                    }
                    addrs.extend(s.known.get(&id).copied());
                    addrs.retain(|a| discovery::mesh_ip_ok(a.ip()));
                    addrs.sort_by_key(|a| (a.is_ipv6(), discovery::is_tailscale(a.ip()), a.ip().to_string()));
                    addrs.dedup();
                    addrs.truncate(4);
                    if !addrs.is_empty() {
                        gossip.push((c.node.clone(), addrs.into_iter().map(|a| a.to_string()).collect()));
                    }
                }
                p.peer_addrs = gossip;
            }
        }
        p
    }

    fn finish_pairing(&self, pair_gen: u64, p: MeshPairing) {
        let updated = {
            let mut s = self.state.lock();
            if s.pairing_gen != pair_gen {
                false
            } else {
                s.pairing = p;
                s.pairing_task = None;
                true
            }
        };
        if updated {
            self.notify();
        }
    }

    #[allow(dead_code)]
    fn set_pairing(&self, p: MeshPairing) {
        self.state.lock().pairing = p;
        self.notify();
    }

    /// The code file of a headless instance, as the state is.
    fn write_code_file(&self) {
        if !self.headless {
            return;
        }
        let code = {
            let s = self.state.lock();
            (s.running && s.ring.is_none()).then(|| s.code.as_ref().map(|c| c.code.clone())).flatten()
        };
        keys::write_code(&self.paths, code.as_deref());
    }

    /// A new code to show (logged on a headless instance).
    fn fresh_code(&self, s: &mut State) {
        s.code = pair::new_code().map(|code| Code { code, tries: 0, busy: false });
        if self.headless
            && let Some(c) = &s.code
        {
            log::info!("mesh: pairing code {} (nikgobd pair-code shows it)", c.code);
        }
    }

    /// Makes the ring here when there is none (this device becomes its
    /// holder). Whether it was made now.
    fn ensure_ring(&self, s: &mut State) -> Result<bool, Refusal> {
        if s.ring.is_some() {
            return if s.ring_key.is_some() { Ok(false) } else { Err(Refusal::NotHolder) };
        }
        let rk = keys::new_key(&self.paths.ring_key()).map_err(|e| {
            log::error!("mesh: cannot write ring.key: {e}");
            Refusal::Internal
        })?;
        let ring = Ring::create(&rk, &self.key.public(), &s.name, s.kind, now_ms());
        if let Err(e) = ring.save(&self.paths.ring()) {
            log::error!("mesh: cannot write ring.json: {e}");
            return Err(Refusal::Internal);
        }
        log::info!("mesh: a new ring, this device holds it");
        s.ring = Some(ring);
        s.ring_key = Some(rk);
        s.code = None;
        Ok(true)
    }

    /// Writes the ring as it is now.
    fn save_ring(&self, s: &State) -> std::io::Result<()> {
        match &s.ring {
            Some(r) => r.save(&self.paths.ring()),
            None => Ok(()),
        }
    }

    /// Signs `joiner`'s certificate (holder).
    fn admit(&self, joiner: &PublicKey, name: &str, kind: MeshKind, invite: Option<&str>) -> Result<Grant, Refusal> {
        let mut made = false;
        let out = {
            let mut s = self.state.lock();
            self.admit_locked(&mut s, &mut made, joiner, name, kind, invite)
        };
        if made {
            self.write_code_file();
            self.sync_presence_holder(true);
            self.reannounce();
        }
        if out.is_ok() {
            self.bump_ring();
            self.sync_poke.notify_one();
            self.replica.poke.notify_one();
            self.dial_poke.notify_one();
            log::info!("mesh: {} ({}) joins the ring", clean_name(name), joiner.fmt_short());
        } else if made {
            self.bump_ring();
        }
        self.notify();
        out
    }

    /// Whether `key` opens `/install/` now: the download key of the invite
    /// held, alive and not spent, compared in constant time under the lock
    /// that spends it.
    pub(crate) fn install_key_ok(&self, key: &str) -> bool {
        invite_opens(self.state.lock().invite.as_ref(), key, now_ms())
    }

    fn admit_locked(&self, s: &mut State, made: &mut bool, joiner: &PublicKey, name: &str, kind: MeshKind, invite: Option<&str>) -> Result<Grant, Refusal> {
        if let Some(inv) = invite {
            // Checked again under the lock the grant is made under: an
            // exchange begun before the invite expired (or was spent) gets
            // nothing after.
            let live = s.invite.as_ref().is_some_and(|i| hex(&i.id) == inv && i.tries < pair::TRIES && now_ms() < i.expires_ms);
            if !live {
                return Err(Refusal::NoInvite);
            }
        }
        // The scope chosen when the invite was made, signed into the
        // certificate under the same lock: never an owner first and a guest
        // after.
        let scope = joiner_scope(invite, s.invite.as_ref());
        *made = self.ensure_ring(s)?;
        let Some(rk) = s.ring_key.clone() else { return Err(Refusal::NotHolder) };
        let Some(current) = s.ring.as_ref() else { return Err(Refusal::Internal) };
        if !current.can_admit(joiner) {
            log::warn!("mesh: the ring has no room for {}", joiner.fmt_short());
            return Err(Refusal::Full);
        }
        let mut ring = current.clone();
        let node = joiner.to_string();
        let after_rev = ring.revoked.iter().filter(|r| r.node == node).map(|r| r.revoked_ms + 1).max().unwrap_or(0);
        let after_cert = ring.members.iter().filter(|c| c.node == node).map(|c| c.issued_ms + 1).max().unwrap_or(0);
        let cert = Cert::issue(&rk, joiner, name, kind, scope, now_ms().max(after_rev).max(after_cert));
        ring.admit(cert.clone());
        // Granted only once the ring with it is on disk: never a certificate
        // the holder would no longer know after a restart.
        if let Err(e) = ring.save(&self.paths.ring()) {
            log::error!("mesh: cannot write ring.json: {e}");
            return Err(Refusal::Internal);
        }
        let ring_key = (cert.scope == MeshScope::Owner).then(|| hex(&rk.to_bytes()));
        let grant = Grant {
            ring: ring.public.to_string(),
            cert,
            members: ring.members.clone(),
            revoked: ring.revoked.clone(),
            ring_key,
        };
        s.ring = Some(ring);
        if invite.is_some() {
            // Spent; the window that showed it hears of the device at once
            // (it closes as a success, asks no new invite).
            s.invite = None;
            s.pairing = MeshPairing::Done { node_id: node };
        }
        Ok(grant)
    }

    /// Keeps the ring a holder gave this device. Holds `self.state.lock()`
    /// across the paired-check, disk writes, and state mutation so concurrent
    /// pairing/admit/leave calls can never overwrite the winning ring on disk.
    fn accept_grant(&self, grant: Grant) -> Result<(), PairError> {
        let ring = Ring::received(&grant.ring, &self.key.public(), grant.cert, &grant.members, &grant.revoked).map_err(PairError::Ring)?;
        let has_ring_key = {
            let mut s = self.state.lock();
            if s.ring.is_some() {
                return Err(PairError::Refused(Refusal::Paired));
            }
            ring.save(&self.paths.ring()).map_err(|e| PairError::Ring(RingError::Unreadable(e.to_string())))?;
            let accepted_ring_key = persist_grant_ring_key(&self.paths, &ring, grant.ring_key.as_deref());
            let has_ring_key = accepted_ring_key.is_some();
            s.ring = Some(ring);
            s.ring_key = accepted_ring_key;
            s.code = None;
            s.invite = None;
            has_ring_key
        };
        self.sync_presence_holder(has_ring_key);
        self.write_code_file();
        self.reannounce();
        self.bump_ring();
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.dial_poke.notify_one();
        self.notify();
        Ok(())
    }

    /// Closes all cached outgoing HTTP tunnel connections and clears per-peer
    /// stream slots.
    fn close_outgoing_http(&self, reason: &[u8]) {
        for (_, conn) in self.http.lock().drain() {
            conn.close(VarInt::from_u32(3), reason);
        }
        self.streams.lock().clear();
    }

    /// Wipes local ring files, drops all links, and generates a fresh 6-digit
    /// pairing code. Holds `self.state.lock()` across `keys::wipe_ring` and the
    /// state clear to prevent TOCTOU races with pairing/rotation.
    ///
    /// When `expected_ring` is `Some(pub_key)`, verifies under the lock that
    /// the currently active ring still matches `pub_key` (preventing a stale
    /// revocation from wiping a newly joined ring).
    /// When `strict_disk` is true (voluntary `MeshLeave`), aborts without
    /// clearing in-memory state if removing ring files fails, so the device
    /// never desyncs from disk across restarts.
    fn leave_local_ring(&self, strict_disk: bool, expected_ring: Option<PublicKey>) -> bool {
        {
            let mut s = self.state.lock();
            if let Some(expected) = expected_ring
                && !s.ring.as_ref().is_some_and(|r| r.public == expected)
            {
                return false;
            }
            if strict_disk && s.ring.is_none() {
                return false;
            }
            if let Err(e) = keys::wipe_ring(&self.paths)
                && strict_disk
            {
                if !self.paths.ring().exists()
                    && let Some(r) = s.ring.as_ref()
                {
                    let _ = r.save(&self.paths.ring());
                }
                if !self.paths.ring_key().exists()
                    && let Some(rk) = s.ring_key.as_ref()
                {
                    let _ = keys::write_ring_key(&self.paths, rk);
                }
                log::error!("mesh: cannot remove ring files; staying in ring: {e}");
                return false;
            }
            s.ring = None;
            s.ring_key = None;
            s.invite = None;
            s.peers.clear();
            s.known.clear();
            s.pairing_gen = s.pairing_gen.wrapping_add(1);
            if let Some(task) = s.pairing_task.take() {
                task.abort();
            }
            s.pairing = MeshPairing::Idle;
            self.fresh_code(&mut s);
        }
        self.close_outgoing_http(b"left ring");
        self.sync_presence_holder(false);
        self.replica.clear_assigned();
        self.write_code_file();
        self.bump_ring();
        self.reannounce();
        self.replica.poke.notify_one();
        self.sync_poke.notify_one();
        self.dial_poke.notify_one();
        self.notify();
        true
    }

    /// This device was forgotten by its ring: its files go, it shows a
    /// code again. Only wipes if the active ring still matches `expected_ring`.
    pub(super) fn forgotten(&self, expected_ring: PublicKey) {
        if self.leave_local_ring(false, Some(expected_ring)) {
            log::warn!("mesh: this device was forgotten by its ring");
        }
    }

    /// Cleanly leaves the current Mesh ring (works for both Owner and Guest).
    fn leave_ring(&self) {
        if self.leave_local_ring(true, None) {
            log::info!("mesh: left the ring");
        }
    }

    /// Generates a brand-new `ring.key` and single-member `Ring` on this Owner
    /// device, closing all active links and locking out all old peers.
    /// Writes a mode-0600 `ring.key.prev` backup before updating `ring.key` and
    /// `ring.json` so a crash mid-rotation is recoverable on next startup.
    fn rotate_key(&self) {
        let bytes = match keys::random32() {
            Ok(b) => b,
            Err(e) => {
                log::error!("mesh: cannot generate new ring key: {e}");
                return;
            }
        };
        let rotated = {
            let mut s = self.state.lock();
            let Some(old_rk) = s.ring_key.clone() else { return };
            let Some(old_ring) = s.ring.as_ref() else { return };
            if old_ring.me.scope != MeshScope::Owner || old_ring.me_revoked() {
                return;
            }
            let new_rk = SecretKey::from_bytes(&bytes);
            let new_ring = Ring::create(&new_rk, &self.key.public(), &s.name, s.kind, now_ms());
            if let Err(e) = keys::write_ring_key_backup(&self.paths, &old_rk) {
                log::error!("mesh: cannot back up previous ring.key: {e}");
                return;
            }
            if let Err(e) = keys::write_ring_key(&self.paths, &new_rk) {
                log::error!("mesh: cannot write rotated ring.key: {e}");
                keys::remove_ring_key_backup(&self.paths);
                return;
            }
            if let Err(e) = new_ring.save(&self.paths.ring()) {
                log::error!("mesh: cannot write rotated ring.json: {e}");
                match keys::write_ring_key(&self.paths, &old_rk) {
                    Ok(()) => keys::remove_ring_key_backup(&self.paths),
                    Err(re) => log::error!("mesh: cannot restore previous ring.key (backup kept): {re}"),
                }
                return;
            }
            keys::remove_ring_key_backup(&self.paths);
            s.ring = Some(new_ring);
            s.ring_key = Some(new_rk);
            s.invite = None;
            s.code = None;
            s.peers.clear();
            s.known.clear();
            s.pairing_gen = s.pairing_gen.wrapping_add(1);
            if let Some(task) = s.pairing_task.take() {
                task.abort();
            }
            s.pairing = MeshPairing::Idle;
            true
        };
        if rotated {
            log::info!("mesh: rotated ring key; all previously paired devices must re-pair");
            self.close_outgoing_http(b"ring rotated");
            self.sync_presence_holder(true);
            self.write_code_file();
            self.bump_ring();
            self.reannounce();
            self.replica.poke.notify_one();
            self.sync_poke.notify_one();
            self.dial_poke.notify_one();
            self.notify();
        }
    }

    fn reannounce(&self) {
        let node = self.node.lock().clone();
        if let Some(node) = node {
            self.announce(&node);
        }
    }

    fn announce(&self, node: &Node) {
        let ips = node.said.lock().clone();
        self.announce_with(node, &ips);
    }

    fn announce_with(&self, node: &Node, ips: &[IpAddr]) {
        let Some(d) = &node.mdns else { return };
        let (name, tag, kind) = {
            let s = self.state.lock();
            (s.name.clone(), s.ring.as_ref().map(Ring::tag), s.kind)
        };
        if let Some(old) = node.announced.lock().take() {
            let _ = d.unregister(&old);
        }
        // The home network's addresses only, told once when they change.
        {
            let mut said = node.said.lock();
            if said.as_slice() != ips {
                let list: Vec<String> = ips.iter().map(ToString::to_string).collect();
                log::info!("mesh: announced on the home network at {}", if list.is_empty() { "no address".to_owned() } else { list.join(", ") });
                *said = ips.to_vec();
            }
        }
        match discovery::announce(d, &name, &self.key.public(), tag.as_deref(), kind, node.port, ips) {
            Ok(full) => *node.announced.lock() = Some(full),
            Err(e) => log::warn!("mesh: cannot announce on the network: {e}"),
        }
    }

    /// Follows the view: the switch, this device's name, the addresses the
    /// runtime keeps, this device's presence. Whether the mesh is wanted.
    fn follow_view(&self, stamp: &mut ViewStamp) -> bool {
        let kind = self.state.lock().kind;
        let (enabled, name, known, sync_off, p) = {
            let st = self.rt.state();
            *stamp = ViewStamp::of(&st);
            let set = clean_name(&st.mesh.name_setting);
            let name = if set.is_empty() { self.default_name.clone() } else { set };
            let known: Vec<(PublicKey, SocketAddr)> = st
                .mesh
                .nodes
                .iter()
                .filter_map(|n| Some((parse_id(&n.id)?, n.addr.as_deref()?.parse().ok()?)))
                .collect();
            let sync_off: HashSet<String> = st.mesh.nodes.iter().filter(|n| n.sync.off).map(|n| n.id.clone()).collect();
            let p = presence::of_view(&st, &name, kind, &self.version, now_ms());
            (st.mesh.enabled, name, known, sync_off, p)
        };
        // The copies: this device's pull, what its own plan gives it and
        // holds, and the devices whose pulls the owner paused here.
        let mut p = p;
        p.transfer = self.replica.transfer();
        p.copy = self.replica.copy();
        p.pause = self.replica.pause_list();
        let (renamed, sync_off_changed, port, mesh_addrs, has_ring_key) = {
            let mut s = self.state.lock();
            s.known = known.into_iter().collect();
            let renamed = s.name != name;
            s.name = name;
            let sync_off_changed = s.sync_off != sync_off;
            s.sync_off = sync_off;
            let has_ring_key = s.ring.as_ref().is_some_and(|r| r.me.scope == MeshScope::Owner && !r.me_revoked())
                && s.ring_key.is_some();
            (renamed, sync_off_changed, s.port, s.cached_mesh_addrs.clone(), has_ring_key)
        };
        p.holder = has_ring_key;
        if let Some(port) = port {
            p.addrs = mesh_addrs
                .into_iter()
                .take(8)
                .map(|ip| SocketAddr::new(ip, port).to_string())
                .collect();
        }
        if sync_off_changed {
            self.sync_poke.notify_one();
        }
        if renamed {
            self.reannounce();
            self.notify();
        }
        if self.presence.send_if_modified(|cur| {
            p.sync_rev = cur.sync_rev;
            if presence::differs(cur, &p) {
                *cur = p;
                true
            } else {
                // The heartbeat carries the transfer's smaller steps.
                cur.transfer = p.transfer;
                false
            }
        }) {
            self.notify();
        }
        enabled
    }

    async fn start_node(self: &Arc<Self>) -> Result<(), String> {
        let ep = bind(&self.key, false).await?;
        let sockets = ep.bound_sockets();
        let port = sockets.iter().find(|a| a.is_ipv4()).or(sockets.first()).map_or(0, SocketAddr::port);
        let mdns = match ServiceDaemon::new() {
            Ok(d) => Some(d),
            Err(e) => {
                log::warn!("mesh: no mDNS: {e}");
                None
            }
        };
        // mDNS keeps quiet on the virtual adapters (VPNs, virtual machines'
        // and containers' switches).
        if let Some(d) = &mdns {
            let names = tokio::task::spawn_blocking(discovery::quiet_ifaces).await.unwrap_or_default();
            let quiet: Vec<mdns_sd::IfKind> = names.into_iter().map(mdns_sd::IfKind::Name).collect();
            if !quiet.is_empty()
                && let Err(e) = d.disable_interface(quiet)
            {
                log::warn!("mesh: mDNS on the virtual adapters not turned off: {e}");
            }
        }
        let node = Arc::new(Node { ep, mdns, announced: Mutex::new(None), said: Mutex::new(Vec::new()), stop: watch::channel(false).0, port });
        let mut bound_ports: Vec<u16> = sockets.iter().map(SocketAddr::port).collect();
        if node.mdns.is_some() {
            bound_ports.push(crate::MDNS_PORT);
        }
        bound_ports.sort_unstable();
        bound_ports.dedup();
        crate::record_bound_ports(bound_ports);
        let net = network_snapshot().await;
        {
            let mut s = self.state.lock();
            s.running = true;
            s.port = Some(port);
            s.lan = net.lan_ip;
            s.subnets = net.lan_subnets;
            s.cached_mesh_addrs = net.mesh_addrs;
            s.error = None;
            if s.ring.is_none() && s.code.is_none() {
                self.fresh_code(&mut s);
            }
        }
        *self.node.lock() = Some(node.clone());
        self.refresh_sync_rev().await;
        self.write_code_file();
        self.announce_with(&node, &net.lan_addrs);
        tokio::spawn(accept_loop(self.clone(), node.clone()));
        tokio::spawn(dial_loop(self.clone(), node.clone()));
        if let Some(d) = &node.mdns {
            match d.browse(discovery::SERVICE) {
                Ok(rx) => {
                    tokio::spawn(browse_loop(self.clone(), node.clone(), rx));
                }
                Err(e) => log::warn!("mesh: cannot browse the network: {e}"),
            }
        }
        log::info!("mesh: on, id {}, port {port}", self.key.public());
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.dial_poke.notify_one();
        self.notify();
        Ok(())
    }

    async fn stop_node(&self) {
        let node = self.node.lock().take();
        let Some(node) = node else { return };
        let _ = node.stop.send(true);
        if let Some(d) = &node.mdns {
            if let Some(full) = node.announced.lock().take() {
                let _ = d.unregister(&full);
            }
            let _ = d.shutdown();
        }
        self.http.lock().clear();
        let _ = tokio::time::timeout(Duration::from_secs(2), node.ep.close()).await;
        {
            let mut s = self.state.lock();
            s.running = false;
            s.port = None;
            s.cached_mesh_addrs.clear();
            s.table = Table::default();
            for p in s.peers.values_mut() {
                p.link = None;
                p.dialing = false;
            }
        }
        self.write_code_file();
        log::info!("mesh: off");
        self.replica.poke.notify_one();
        self.notify();
    }

    /// What the runtime shows.
    pub(crate) fn snapshot(&self) -> MeshSnapshot {
        let own = self.presence.borrow().clone();
        let own_assigned = self.replica.assigned();
        let s = self.state.lock();
        let copies = self.copies.lock().clone();
        let me = self.key.public();
        let this = MeshNodeView {
            id: me.to_string(),
            name: s.name.clone(),
            kind: s.kind,
            scope: s.ring.as_ref().map_or(MeshScope::Owner, |r| r.me.scope),
            online: s.running,
            last_seen_ms: None,
            addr: s.port.zip(s.lan).map(|(p, ip)| SocketAddr::new(ip, p).to_string()),
            version: Some(self.version.clone()),
            storage: own.storage,
            playing: own.playing,
            profile: replica::effective_profile_for(
                s.kind,
                own_assigned.as_ref().map_or_else(
                    || if own.holder { nikgob_view::MeshProfile::Full } else { Default::default() },
                    |a| a.profile,
                ),
            ),
            profile_updated_ms: own_assigned.as_ref().map_or(0, |a| a.updated_ms),
            holder: own.holder,
            transfer: self.replica.transfer(),
            copy: self.replica.copy(),
            pins: own_assigned
                .as_ref()
                .map(|a| nikgob_view::MeshPins { liked: a.liked, playlists: a.playlists.clone() })
                .unwrap_or_default(),
            ..MeshNodeView::default()
        };
        let members: Vec<Cert> = s.ring.as_ref().map(|r| r.others().cloned().collect()).unwrap_or_default();
        let ids: HashSet<String> = members.iter().map(|c| c.node.clone()).collect();
        let mut nodes = Vec::with_capacity(members.len());
        for c in members {
            let Some(id) = c.node_id() else { continue };
            let p = s.peers.get(&id);
            let pres = p.and_then(|p| p.presence.as_ref());
            let online = p.is_some_and(|p| p.link.is_some());
            let addr = s
                .table
                .by_id(&id)
                .and_then(|x| x.addrs.first().copied())
                .or_else(|| p.and_then(|p| p.addr))
                .or_else(|| p.and_then(|p| p.extra_addrs.iter().copied().find(|a| discovery::on_lan(a.ip(), &s.subnets))))
                .or_else(|| s.known.get(&id).copied())
                .filter(|a| discovery::on_lan(a.ip(), &s.subnets));
            let self_assigned = pres.and_then(|pr| pr.assign.iter().find(|a| a.node == c.node));
            let peer_profile = self_assigned
                .map(|a| a.profile)
                .unwrap_or_else(|| if pres.is_some_and(|p| p.holder) { nikgob_view::MeshProfile::Full } else { Default::default() });
            let view = MeshNodeView {
                id: c.node.clone(),
                name: pres.map(|p| p.name.clone()).filter(|n| !n.trim().is_empty()).unwrap_or_else(|| c.name.clone()),
                kind: pres.map_or(c.kind, |p| p.kind),
                scope: c.scope,
                online,
                // To the minute: the heartbeats do not make a change each.
                last_seen_ms: p.and_then(|p| p.last_seen_ms).map(|t| t - t.rem_euclid(60_000)),
                addr: addr.map(|a| a.to_string()),
                version: pres.map(|p| p.version.clone()).filter(|v| !v.is_empty()),
                storage: pres.and_then(|p| p.storage),
                playing: if online { pres.and_then(|p| p.playing.clone()) } else { None },
                profile: peer_profile,
                profile_updated_ms: self_assigned.map_or(0, |a| a.updated_ms),
                holder: pres.is_some_and(|p| p.holder),
                transfer: if online { pres.and_then(|p| p.transfer) } else { None },
                // What the device says of its plan wins; the count here is
                // for its older builds.
                copy: pres.and_then(|p| p.copy).or_else(|| copies.get(&c.node).copied()),
                pins: self_assigned
                    .map(|a| nikgob_view::MeshPins { liked: a.liked, playlists: a.playlists.clone() })
                    .unwrap_or_default(),
                ..MeshNodeView::default()
            };
            nodes.push(MeshSnapshotNode { view, cert: serde_json::to_string(&c).unwrap_or_default() });
        }
        let mut nearby: Vec<MeshNearbyView> = s
            .table
            .by_name
            .values()
            .filter(|x| x.txt.ring.is_none() && !ids.contains(&x.txt.id.to_string()))
            .map(|x| MeshNearbyView { id: x.txt.id.to_string(), name: x.name.clone(), kind: x.txt.kind, addr: x.addrs.first().map(ToString::to_string) })
            .collect();
        nearby.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
        MeshSnapshot {
            running: s.running,
            this,
            nodes,
            nearby,
            pairing: s.pairing.clone(),
            invite: s.invite.as_ref().map(|i| MeshInvite { ticket: i.ticket.clone(), expires_ms: i.expires_ms, scope: i.scope }),
            ring_holder: s.ring.as_ref().is_some_and(|r| r.me.scope == MeshScope::Owner && !r.me_revoked()) && s.ring_key.is_some(),
            paired: s.ring.is_some(),
            code: if s.running && s.ring.is_none() { s.code.as_ref().map(|c| c.code.clone()) } else { None },
            error: s.error.clone(),
        }
    }

    pub(crate) async fn command(self: &Arc<Self>, c: Command) {
        match c {
            Command::MeshCreateInvite { scope } => self.create_invite(scope).await,
            Command::MeshCancelInvite => {
                self.state.lock().invite = None;
                self.notify();
            }
            Command::MeshPairNearby { nearby_id, code } => {
                let pair_gen = {
                    let mut s = self.state.lock();
                    if s.pairing == MeshPairing::Working {
                        return;
                    }
                    s.pairing_gen = s.pairing_gen.wrapping_add(1);
                    s.pairing = MeshPairing::Working;
                    s.pairing_gen
                };
                self.notify();
                let sh = self.clone();
                let handle = tokio::spawn(async move {
                    let out = sh.pair_nearby(&nearby_id, &code).await;
                    sh.finish_pairing(
                        pair_gen,
                        match out {
                            Ok(id) => MeshPairing::Done { node_id: id },
                            Err(NearbyFail::WrongCode) => MeshPairing::FailedWrongCode,
                            Err(NearbyFail::Said(why)) => MeshPairing::Failed(why),
                        },
                    );
                });
                let mut s = self.state.lock();
                if s.pairing_gen == pair_gen {
                    s.pairing_task = Some(handle);
                } else {
                    handle.abort();
                }
            }
            Command::MeshJoin { ticket } => {
                let pair_gen = {
                    let mut s = self.state.lock();
                    if s.pairing == MeshPairing::Working {
                        return;
                    }
                    s.pairing_gen = s.pairing_gen.wrapping_add(1);
                    s.pairing = MeshPairing::Working;
                    s.pairing_gen
                };
                self.notify();
                let sh = self.clone();
                let handle = tokio::spawn(async move {
                    let out = sh.join(&ticket).await;
                    sh.finish_pairing(
                        pair_gen,
                        match out {
                            Ok((holder, _)) => MeshPairing::Done { node_id: holder },
                            Err(why) => MeshPairing::Failed(why),
                        },
                    );
                });
                let mut s = self.state.lock();
                if s.pairing_gen == pair_gen {
                    s.pairing_task = Some(handle);
                } else {
                    handle.abort();
                }
            }
            Command::MeshRotateKey => self.rotate_key(),
            Command::MeshLeave => self.leave_ring(),
            Command::MeshForget { node_id } => {
                if let Err(why) = self.forget(&node_id) {
                    log::warn!("mesh: forgetting {node_id} failed: {why}");
                    self.rt.send(Command::MeshForgetFailed { node_id, why });
                }
            }
            Command::MeshSetScope { node_id, scope } => self.set_scope(&node_id, scope),
            Command::MeshClearPairing => {
                {
                    let mut s = self.state.lock();
                    s.pairing_gen = s.pairing_gen.wrapping_add(1);
                    if let Some(task) = s.pairing_task.take() {
                        task.abort();
                    }
                    s.pairing = MeshPairing::Idle;
                }
                self.notify();
            }
            // The pause of a device's copies: this device's own, or told
            // to the other through the presence.
            Command::MeshPauseTransfer { node_id, paused } => {
                self.replica.set_paused(&node_id, paused);
                self.notify();
            }
            Command::MeshSetProfile { node_id, profile } => {
                let me = self.key.public().to_string();
                if node_id == me {
                    let prev = self.replica.assigned().unwrap_or_default();
                    let profile = replica::effective_profile_for(self.kind(), profile);
                    self.replica.set_assigned(crate::presence::Assigned {
                        node: me,
                        profile,
                        liked: prev.liked,
                        playlists: prev.playlists,
                        updated_ms: now_ms(),
                    });
                    self.notify();
                }
            }
            Command::MeshSetPins { node_id, pins } => {
                let me = self.key.public().to_string();
                if node_id == me {
                    let prev = self.replica.assigned().unwrap_or_default();
                    self.replica.set_assigned(crate::presence::Assigned {
                        node: me,
                        profile: prev.profile,
                        liked: pins.liked,
                        playlists: pins.playlists,
                        updated_ms: now_ms(),
                    });
                    self.notify();
                }
            }
            Command::ReplicaRecheck { card, hashes, need, leaving } => {
                tokio::spawn(replica::recheck(self.clone(), card, hashes, need, leaving));
            }
            other => log::debug!("mesh: not a command of the mesh: {other:?}"),
        }
    }

    async fn create_invite(&self, scope: MeshScope) {
        let node = self.node.lock().clone();
        let Some(node) = node else {
            self.set_pairing(MeshPairing::Failed(MeshPairingError::MeshOff));
            return;
        };
        let (Ok(a), Ok(b)) = (keys::random32(), keys::random32()) else {
            self.set_pairing(MeshPairing::Failed(MeshPairingError::InviteNotMade));
            return;
        };
        let net = network_snapshot().await;
        self.issue_invite(scope, node.port, net, a, b);
    }

    /// Issues an invite ticket without calling `ensure_ring()` so an unpaired
    /// device stays unpaired (keeping its 6-digit code alive) until a peer
    /// actually completes SPAKE2 in `admit_locked()`.
    fn issue_invite(&self, scope: MeshScope, port: u16, net: discovery::NetSnapshot, a: [u8; 32], b: [u8; 32]) {
        {
            let mut st = self.state.lock();
            if st.ring.is_some() && st.ring_key.is_none() {
                st.pairing = MeshPairing::Failed(MeshPairingError::OnlyHolderAdds);
                drop(st);
                self.notify();
                return;
            }
            let mut id = [0u8; 8];
            id.copy_from_slice(&a[..8]);
            let mut secret = [0u8; 16];
            secret.copy_from_slice(&b[..16]);
            st.lan = net.lan_ip;
            st.subnets = net.lan_subnets;
            st.cached_mesh_addrs = net.mesh_addrs;
            let mut ticket_addrs: Vec<SocketAddr> = st
                .cached_mesh_addrs
                .iter()
                .copied()
                .take(4)
                .map(|ip| SocketAddr::new(ip, port))
                .collect();
            if ticket_addrs.is_empty() {
                let ip = st.lan.unwrap_or(IpAddr::from([127, 0, 0, 1]));
                ticket_addrs.push(SocketAddr::new(ip, port));
            }
            let expires_ms = now_ms() + ticket::LIFETIME_MS;
            let t = Ticket { holder: self.key.public(), invite: id, secret, expires_ms, addrs: ticket_addrs };
            let ticket = t.encode();
            let key = nikgob_core::releases::download_key(&ticket);
            st.invite = Some(Invite { id, secret, expires_ms, tries: 0, ticket, key, scope });
            st.pairing = MeshPairing::Idle;
        }
        self.notify();
    }

    /// «Подключить» with the code a nearby device shows. Its id, or why it
    /// would not (a wrong code apart from the cause said).
    async fn pair_nearby(self: &Arc<Self>, nearby_id: &str, code: &str) -> Result<String, NearbyFail> {
        let node = self.node.lock().clone().ok_or(NearbyFail::Said(MeshPairingError::MeshOff))?;
        let id = parse_id(nearby_id).ok_or(NearbyFail::Said(MeshPairingError::NoSuchDevice))?;
        let code = code.trim();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(NearbyFail::Said(MeshPairingError::CodeSixDigits));
        }
        {
            let st = self.state.lock();
            if st.ring.is_some() && st.ring_key.is_none() {
                return Err(NearbyFail::Said(MeshPairingError::Refused(MeshRefusal::NotHolder)));
            }
        }
        let addrs = {
            let st = self.state.lock();
            let on_lan = |a: &&SocketAddr| discovery::on_lan(a.ip(), &st.subnets);
            st.table.by_id(&id).map(|x| x.addrs.iter().filter(on_lan).copied().collect::<Vec<SocketAddr>>()).filter(|a| !a.is_empty())
        }
        .ok_or(NearbyFail::Said(MeshPairingError::DeviceGone))?;
        let conn = connect(&node.ep, id, &addrs, ALPN_PAIR).await.map_err(|_| NearbyFail::Said(MeshPairingError::NoLink))?;
        let me = self.me();
        let (mut send, mut recv) = conn.open_bi().await.map_err(|_| NearbyFail::Said(MeshPairingError::NoLink))?;
        let host = HostRef(self.clone());
        let admit = |name: &str, kind: MeshKind| host.admit(&id, name, kind, None);
        let out = match tokio::time::timeout(PAIR_TIMEOUT, pair::offer(&mut recv, &mut send, &me, &id, code, admit)).await {
            Ok(r) => r,
            Err(_) => Err(PairError::Io("timed out".to_owned())),
        };
        wind_down(&conn, &mut send, &mut recv).await;
        match out {
            Ok((name, _)) => {
                log::info!("mesh: paired {name}");
                Ok(id.to_string())
            }
            Err(e) => {
                log::info!("mesh: pairing {} failed: {e}", id.fmt_short());
                Err(match e {
                    PairError::Wrong | PairError::Refused(Refusal::WrongCode) => NearbyFail::WrongCode,
                    other => NearbyFail::Said(pair_failure(&other)),
                })
            }
        }
    }

    /// Joins the ring of a ticket's holder: its id and name.
    async fn join(self: &Arc<Self>, text: &str) -> Result<(String, String), MeshPairingError> {
        let t = ticket_on_lan(text).map_err(MeshPairingError::Ticket)?;
        if self.state.lock().ring.is_some() {
            return Err(MeshPairingError::AlreadyPaired);
        }
        let node = self.node.lock().clone().ok_or(MeshPairingError::MeshOff)?;
        let me = self.me();
        let (grant, holder_name) = join_ticket(&node.ep, &me, &t).await.map_err(|e| {
            log::info!("mesh: joining failed: {e}");
            pair_failure(&e)
        })?;
        self.accept_grant(grant).map_err(|e| pair_failure(&e))?;
        log::info!("mesh: joined the ring of {holder_name}");
        Ok((t.holder.to_string(), holder_name))
    }

    /// «Забыть» (holder): a revocation every member hears of, on disk before
    /// it counts. Why it could not be done, in words.
    fn forget(&self, node_id: &str) -> Result<(), String> {
        let s = mesh_in(self.rt.state().prefs.resolved_locale());
        let id = parse_id(node_id).ok_or_else(|| s.forget_no_device.to_owned())?;
        {
            let mut st = self.state.lock();
            let Some(rk) = st.ring_key.clone() else { return Err(s.forget_only_holder.to_owned()) };
            let Some(current) = st.ring.as_ref() else { return Err(s.forget_not_linked.to_owned()) };
            let mut ring = current.clone();
            if !ring.revoke(&rk, &id, now_ms()) {
                // Not a member (forgotten already): nothing left to do.
                return Ok(());
            }
            if let Err(e) = ring.save(&self.paths.ring()) {
                log::error!("mesh: cannot write ring.json: {e}");
                return Err(s.forget_ring_disk.to_owned());
            }
            st.ring = Some(ring);
        }
        self.http.lock().remove(&id);
        log::info!("mesh: {} forgotten", id.fmt_short());
        self.bump_ring();
        self.notify();
        Ok(())
    }

    /// «Свой» / «Гость» (holder): the device's certificate signed anew.
    fn set_scope(&self, node_id: &str, scope: MeshScope) {
        let Some(id) = parse_id(node_id) else { return };
        let demoted_self = {
            let mut s = self.state.lock();
            let Some(rk) = s.ring_key.clone() else { return };
            let Some(current) = s.ring.as_ref() else { return };
            let Some(old) = current.trusted(&id).cloned() else { return };
            if old.scope == scope {
                return;
            }
            let mut ring = current.clone();
            ring.admit(Cert::issue(&rk, &id, &old.name, old.kind, scope, now_ms().max(old.issued_ms + 1)));
            if let Err(e) = ring.save(&self.paths.ring()) {
                log::error!("mesh: cannot write ring.json: {e}; the scope stays");
                return;
            }
            let demoted_self = ring.me.scope != MeshScope::Owner;
            if demoted_self {
                s.ring_key = None;
                s.invite = None;
                keys::remove_ring_key(&self.paths);
            }
            s.ring = Some(ring);
            demoted_self
        };
        if demoted_self {
            self.sync_presence_holder(false);
        }
        self.bump_ring();
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.notify();
    }

    /// The loop's tick: an invite that expired goes; on a headless
    /// instance, a ticket handed over by `nikgobd pair`.
    async fn tick(self: &Arc<Self>) {
        let running = self.state.lock().running;
        let net = if running { network_snapshot().await } else { discovery::NetSnapshot::default() };
        // The home network's addresses changed (another network, a new
        // lease): announced again.
        let node = self.node.lock().clone();
        if let Some(node) = node
            && *node.said.lock() != net.lan_addrs
        {
            self.announce_with(&node, &net.lan_addrs);
        }
        let (expired, subnets_changed, addrs_changed) = {
            let mut s = self.state.lock();
            let subnets_changed = s.subnets != net.lan_subnets;
            let addrs_changed = s.cached_mesh_addrs != net.mesh_addrs;
            s.lan = net.lan_ip;
            s.subnets = net.lan_subnets;
            s.cached_mesh_addrs = net.mesh_addrs;
            let expired = if s.invite.as_ref().is_some_and(|i| now_ms() >= i.expires_ms) {
                s.invite = None;
                true
            } else {
                false
            };
            (expired, subnets_changed, addrs_changed)
        };
        if running {
            self.refresh_sync_rev().await;
        }
        if subnets_changed {
            self.dial_poke.notify_one();
            self.replica.poke.notify_one();
        }
        if expired || addrs_changed {
            self.notify();
        }
        if !self.headless {
            return;
        }
        let request = self.paths.dir.join(REQUEST_FILE);
        let Ok(text) = std::fs::read_to_string(&request) else { return };
        let _ = std::fs::remove_file(&request);
        let sh = self.clone();
        tokio::spawn(async move {
            let answer = match sh.join(&text).await {
                Ok((_, name)) => format!("ok\n{name}\n"),
                Err(why) => format!("error\n{}\n", why.text_in(Locale::En)),
            };
            if let Err(e) = keys::write_atomic(&sh.paths.dir.join(RESULT_FILE), answer.as_bytes(), true) {
                log::warn!("mesh: cannot answer nikgobd pair: {e}");
            }
        });
    }
}

/// Reports the snapshot when it changed, at most every [`PUBLISH_GAP`].
async fn publish_loop(sh: Arc<Shared>) {
    let mut last: Option<MeshSnapshot> = None;
    loop {
        sh.changed.notified().await;
        tokio::time::sleep(PUBLISH_GAP).await;
        let snap = sh.snapshot();
        if last.as_ref() != Some(&snap) {
            sh.rt.send(Command::MeshUpdate(Box::new(snap.clone())));
            last = Some(snap);
        }
    }
}

/// The mesh's loop: on while the view says so, the commands, the tick.
pub(crate) async fn run(sh: Arc<Shared>, mut cmds: mpsc::Receiver<Command>, mut stop: oneshot::Receiver<()>) {
    let mut changes = sh.wake.subscribe();
    let publisher = tokio::spawn(publish_loop(sh.clone()));
    let syncer = tokio::spawn(sync::run(sh.clone()));
    let replicator = tokio::spawn(replica::run(sh.clone()));
    let auditor = tokio::spawn(replica::audit(sh.clone()));
    let copier = tokio::spawn(replica::count_copies(sh.clone()));
    let mut retry_at: Option<Instant> = None;
    let mut tick_wait = TICK;
    let mut next_tick = tokio::time::Instant::now() + tick_wait;
    let mut last_rev_check: Option<tokio::time::Instant> = None;
    let mut rev_dirty_at: Option<tokio::time::Instant> = None;
    let mut stamp = ViewStamp::default();
    let mut was_offline = sh.rt.state().network_offline;
    let mut was_metered = sh.is_metered_or_low_bandwidth();
    sh.notify();
    loop {
        let want = sh.follow_view(&mut stamp);
        let (now_offline, now_metered) = {
            let st = sh.rt.state();
            (st.network_offline, st.network_metered || st.prefs.low_bandwidth || st.prefs.offline_mode)
        };
        let came_online = was_offline && !now_offline;
        let offline_changed = was_offline != now_offline;
        let metered_changed = was_metered != now_metered;
        was_offline = now_offline;
        was_metered = now_metered;
        let running = sh.node.lock().is_some();
        if want && !running && retry_at.is_none_or(|t| Instant::now() >= t) {
            match sh.start_node().await {
                Ok(()) => {
                    retry_at = None;
                    let _ = sh.follow_view(&mut stamp);
                }
                Err(e) => {
                    log::warn!("mesh: cannot start: {e}");
                    sh.state.lock().error = Some(MeshServiceError::Network(e));
                    sh.notify();
                    retry_at = Some(Instant::now() + RETRY);
                }
            }
        } else if !want && running {
            sh.stop_node().await;
            retry_at = None;
        } else if !want && sh.state.lock().error.take().is_some() {
            sh.notify();
        }
        if came_online {
            sh.tick().await;
            sh.dial_poke.notify_one();
            tick_wait = TICK;
            next_tick = tokio::time::Instant::now() + tick_wait;
        }
        if metered_changed || offline_changed {
            sh.replica.poke.notify_one();
            if !now_metered && !now_offline {
                sh.dial_poke.notify_one();
                sh.sync_poke.notify_one();
            }
        }
        let running = sh.node.lock().is_some();
        tokio::select! {
            _ = &mut stop => break,
            r = async {
                loop {
                    changes.changed().await?;
                    if stamp.differs(&ViewStamp::of(&sh.rt.state()))
                        || (running && rev_dirty_at.is_none() && sh.heads_dirty())
                        || retry_at.is_some_and(|at| Instant::now() >= at)
                    {
                        return Ok::<(), tokio::sync::watch::error::RecvError>(());
                    }
                }
            } => {
                if r.is_err() {
                    break;
                }
                if running && sh.heads_dirty() {
                    let now = tokio::time::Instant::now();
                    if last_rev_check.is_none_or(|t| now.saturating_duration_since(t) >= SYNC_REV_GAP) {
                        sh.refresh_sync_rev().await;
                        last_rev_check = Some(tokio::time::Instant::now());
                        rev_dirty_at = None;
                    } else if let Some(last) = last_rev_check {
                        rev_dirty_at.get_or_insert(last + SYNC_REV_GAP);
                    }
                }
            }
            _ = sleep_opt(rev_dirty_at) => {
                rev_dirty_at = None;
                if running && sh.heads_dirty() {
                    sh.refresh_sync_rev().await;
                    last_rev_check = Some(tokio::time::Instant::now());
                }
            }
            c = cmds.recv() => match c {
                Some(c) => {
                    sh.command(c).await;
                    tick_wait = TICK;
                    next_tick = tokio::time::Instant::now() + tick_wait;
                }
                None => break,
            },
            _ = tokio::time::sleep_until(next_tick) => {
                sh.tick().await;
                let steady = {
                    let s = sh.state.lock();
                    !sh.headless && s.invite.is_none()
                };
                tick_wait = if !steady {
                    TICK
                } else if sh.is_relaxed() {
                    TICK_RELAXED
                } else {
                    TICK_STEADY
                };
                next_tick = tokio::time::Instant::now() + tick_wait;
            }
        }
    }
    // What the runtime passed on before the stop (the forgets of a player
    // closing, [`crate::MeshHandle::stop`]): done before the endpoint goes,
    // so their revocations are on disk; the others hear of them at the next
    // start.
    while let Ok(c) = cmds.try_recv() {
        if matches!(c, Command::MeshForget { .. } | Command::MeshSetScope { .. } | Command::MeshRotateKey | Command::MeshLeave) {
            sh.command(c).await;
        }
    }
    syncer.abort();
    replicator.abort();
    auditor.abort();
    copier.abort();
    sh.stop_node().await;
    publisher.abort();
    sh.rt.send(Command::MeshUpdate(Box::new(sh.snapshot())));
}
