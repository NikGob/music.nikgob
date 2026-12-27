//! Shared state types, control-wire frames, and timing constants for the mesh service.

use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, Endpoint};
use iroh::{PublicKey, SecretKey};
use mdns_sd::ServiceDaemon;
use nikgob_api::LocalApi;
use nikgob_runtime::RuntimeHandle;
use nikgob_view::{MeshCopy, MeshKind, MeshPairing, MeshPairingError, MeshScope, MeshServiceError};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, Semaphore, oneshot, watch};

use crate::discovery::{self, Table};
use crate::keys::MeshPaths;
use crate::pair;
use crate::presence::Presence;
use crate::ring::{Cert, Revocation, Ring, RingMigration, hex};
use crate::ticket;

use super::replica;

/// A link sends its presence at least this often to `0.2.4+` peers…
pub(super) const HEARTBEAT: Duration = Duration::from_secs(25);
/// …and every 5 s to pre-`0.2.4` peers whose `OFFLINE_AFTER` is still 15 s.
pub(super) const LEGACY_HEARTBEAT: Duration = Duration::from_secs(5);
/// …and a link that hears nothing for this long is dropped (offline).
pub(super) const OFFLINE_AFTER: Duration = Duration::from_secs(75);
/// A control frame write must complete within this or the link is dropped.
pub(super) const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How often the devices without a link are dialled.
pub(super) const DIAL_EVERY: Duration = Duration::from_secs(2);
/// Backed-off dial interval when offline (no subnets and no peers to dial/verify).
pub(super) const DIAL_IDLE_MAX: Duration = Duration::from_secs(15);
/// Relaxed dial cadence while backgrounded, metered, or in low-bandwidth mode.
pub(super) const DIAL_RELAXED: Duration = Duration::from_secs(30);
/// Upper bound for idle dial polling while relaxed.
pub(super) const DIAL_RELAXED_MAX: Duration = Duration::from_secs(120);
pub(super) const DIAL_TIMEOUT: Duration = Duration::from_secs(5);
/// A failed dial waits 2^n seconds, at most this long, before the next.
pub(super) const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Maximum failed-dial backoff while backgrounded, metered, or in low-bandwidth mode.
pub(super) const BACKOFF_RELAXED_MAX: Duration = Duration::from_secs(300);
/// The device with the greater id dials too once it waited this long for
/// the other to dial it.
pub(super) const TIE_WAIT: Duration = Duration::from_secs(8);
pub(super) const HANDSHAKE: Duration = Duration::from_secs(10);
pub(super) const PAIR_FIRST_MSG: Duration = Duration::from_secs(5);
pub(super) const PAIR_TIMEOUT: Duration = Duration::from_secs(30);
/// An endpoint that could not be bound is tried again this often.
pub(super) const RETRY: Duration = Duration::from_secs(30);
pub(super) const TICK: Duration = Duration::from_secs(2);
/// Relaxed tick interval when steady (no active invite and not headless).
pub(super) const TICK_STEADY: Duration = Duration::from_secs(15);
/// Further relaxed tick interval while backgrounded, metered, or in low-bandwidth mode.
pub(super) const TICK_RELAXED: Duration = Duration::from_secs(60);
/// Minimum interval between local `sync_rev` refreshes triggered by ViewState updates.
pub(super) const SYNC_REV_GAP: Duration = Duration::from_secs(1);
/// Changes are reported to the runtime at most this often.
pub(super) const PUBLISH_GAP: Duration = Duration::from_millis(150);
/// Incoming connections being set up at once (QUIC handshake + `ALPN_CTL` / `ALPN_HTTP`
/// hello); more are turned away. `ALPN_PAIR` uses its own bounded semaphore so it can
/// never starve authenticated `ALPN_CTL` or `ALPN_HTTP` traffic.
pub(super) const MAX_HANDSHAKES: usize = 16;
/// Maximum concurrent half-open incoming QUIC handshakes per source IP address
/// so one peer/attacker cannot exhaust all [`MAX_HANDSHAKES`] slots.
pub(super) const MAX_HANDSHAKES_PER_IP: usize = 2;
/// Concurrent incoming `ALPN_PAIR` sessions allowed at once (max 1 per peer).
pub(super) const MAX_PAIR_CONNS: usize = 4;
/// Tunnelled requests one owner device may have running here at once; the next
/// stream is taken when one ends.
pub(super) const MAX_STREAMS: usize = 32;
/// Tighter concurrent stream cap for Guest devices over `ALPN_HTTP`.
pub(super) const MAX_GUEST_STREAMS: usize = 8;
/// Maximum concurrent incoming `ALPN_HTTP` connections per owner peer.
pub(super) const MAX_HTTP_CONNS_PER_OWNER: usize = 8;
/// Maximum concurrent incoming `ALPN_HTTP` connections per guest peer.
pub(super) const MAX_HTTP_CONNS_PER_GUEST: usize = 2;
/// Forward clock-skew tolerance for signed ring migrations (`accept_migration`).
pub(super) const MAX_CLOCK_SKEW_MS: i64 = 60_000;

pub(super) const REQUEST_FILE: &str = "join-request";
pub(super) const RESULT_FILE: &str = "join-result";

const CODE_BACKOFF_BASE: Duration = Duration::from_secs(1);
const CODE_BACKOFF_MAX: Duration = Duration::from_secs(300);
const CODE_GLOBAL_BACKOFF_MAX: Duration = Duration::from_secs(60);
const CODE_BACKOFF_PEERS_MAX: usize = 256;

pub(super) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(0))
}

/// The control link's messages (ALPN `nikgob/ctl/1`).
#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(super) enum Ctl {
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
    /// Signed Ring A → Ring B migration. Unknown to older peers, which safely
    /// deserialize it as `Unknown`.
    MigrateRing {
        from_ring: String,
        to_ring: String,
        issued_ms: i64,
        sig_old_ring: String,
        cert: Cert,
        members: Vec<Cert>,
        revoked: Vec<Revocation>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ring_key: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        addrs: Vec<String>,
    },
    /// An authenticated Owner asks a holder for the network key.
    RequestRingKey,
    /// Voluntary leave or key rotation.
    Bye,
    /// Ignore future frames without dropping the link.
    #[serde(other)]
    Unknown,
}

impl std::fmt::Debug for Ctl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::RequestRingKey => f.write_str("RequestRingKey"),
            Self::Bye => f.write_str("Bye"),
            Self::Unknown => f.write_str("Unknown"),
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
            Self::MigrateRing { from_ring, to_ring, issued_ms, sig_old_ring: _, cert, members, revoked, ring_key, addrs } => f
                .debug_struct("MigrateRing")
                .field("from_ring", from_ring)
                .field("to_ring", to_ring)
                .field("issued_ms", issued_ms)
                .field("cert", cert)
                .field("members", &members.len())
                .field("revoked", &revoked.len())
                .field("ring_key", &ring_key.as_ref().map(|_| "<redacted>"))
                .field("addrs", &addrs.len())
                .finish(),
        }
    }
}

/// Nearby code mismatches shake the dialog. Other failures have localized text.
pub(super) enum PairingFailure {
    WrongCode,
    Said(MeshPairingError),
}

/// A paired device as the links know it.
#[derive(Default)]
pub(super) struct Peer {
    /// The current link: its number, whether this side dialled it, and a
    /// oneshot sender dropped/signalled when a newer link supersedes it.
    pub(super) link: Option<(u64, bool, Option<oneshot::Sender<()>>)>,
    pub(super) dialing: bool,
    pub(super) presence: Option<Presence>,
    pub(super) last_seen_ms: Option<i64>,
    /// The address it was last dialled at.
    pub(super) addr: Option<SocketAddr>,
    /// Additional reachable addresses learned from presence / peer gossip
    /// (e.g. Tailscale IP alongside LAN IP).
    pub(super) extra_addrs: Vec<SocketAddr>,
    pub(super) fails: u32,
    pub(super) retry_at: Option<Instant>,
    /// Since when a link is wanted (for [`TIE_WAIT`]).
    pub(super) wanted_since: Option<Instant>,
    /// Suppressed from `to_dial` after `Ctl::Bye` / `Ctl::Refuse { reason: "in no ring" | "another ring" }`
    /// until mDNS, presence, ring update, or network change clears it.
    pub(super) refused_away: bool,
}

pub(super) struct Invite {
    pub(super) id: [u8; 8],
    pub(super) secret: [u8; 16],
    pub(super) expires_ms: i64,
    pub(super) tries: u32,
    pub(super) ticket: String,
    /// The key that opens `/install/` while it lives
    /// ([`nikgob_core::releases::download_key`]).
    pub(super) key: String,
    /// What a device that joins with it becomes.
    pub(super) scope: MeshScope,
}

/// Whether the invite `held` opens `/install/` to `key` at `now` (unix ms):
/// alive, not spent by wrong tries, its download key (constant time).
pub(super) fn invite_opens(held: Option<&Invite>, key: &str, now: i64) -> bool {
    held.is_some_and(|i| {
        i.tries < pair::TRIES
            && now < i.expires_ms
            && nikgob_core::releases::same_secret(i.key.as_bytes(), key.as_bytes())
    })
}

/// What a joiner becomes: the scope of the invite `held` when it joins
/// with an invite (`invite`, its id: checked alive before), an owner when
/// the holder added it by its code.
pub(super) fn joiner_scope(invite: Option<&str>, held: Option<&Invite>) -> MeshScope {
    match (invite, held) {
        (Some(id), Some(i)) if hex(&i.id) == id => i.scope,
        _ => MeshScope::Owner,
    }
}

pub(super) struct Code {
    pub(super) code: String,
    pub(super) ticket_expires_ms: i64,
    pub(super) tries: u32,
    pub(super) busy: bool,
}

/// Per-peer and global exponential backoff/lockout for SPAKE2 `Mode::Code`
/// failures to prevent online brute-force and rapid QR rotation DoS.
#[derive(Default)]
pub(super) struct CodeBackoff {
    pub(super) global_fails: u32,
    pub(super) global_until: Option<Instant>,
    pub(super) per_peer: HashMap<PublicKey, (u32, Instant)>,
}

impl CodeBackoff {
    pub(super) fn is_locked(&self, peer: &PublicKey, now: Instant) -> bool {
        if self.global_until.is_some_and(|t| now < t) {
            return true;
        }
        self.per_peer.get(peer).is_some_and(|(_, until)| now < *until)
    }

    pub(super) fn note_fail(&mut self, peer: PublicKey, rotated: bool, now: Instant) {
        self.global_fails = self.global_fails.saturating_add(1);
        if self.per_peer.len() >= CODE_BACKOFF_PEERS_MAX && !self.per_peer.contains_key(&peer) {
            self.per_peer.retain(|_, (_, until)| now < *until);
            if self.per_peer.len() >= CODE_BACKOFF_PEERS_MAX {
                self.per_peer.clear();
            }
        }
        let entry = self.per_peer.entry(peer).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        let peer_wait = CODE_BACKOFF_BASE
            .saturating_mul(1u32 << entry.0.saturating_sub(1).min(9))
            .min(CODE_BACKOFF_MAX);
        entry.1 = now + peer_wait;

        if rotated {
            let exp = self.global_fails.saturating_sub(pair::TRIES).min(5);
            let wait = Duration::from_secs(15)
                .saturating_mul(1u32 << exp)
                .min(CODE_GLOBAL_BACKOFF_MAX);
            self.global_until = Some(now + wait);
        } else if self.global_fails >= 3 {
            let exp = self.global_fails.saturating_sub(3).min(6);
            let wait = Duration::from_secs(2)
                .saturating_mul(1u32 << exp)
                .min(CODE_GLOBAL_BACKOFF_MAX);
            self.global_until = Some(now + wait);
        }
    }

    pub(super) fn clear(&mut self) {
        self.global_fails = 0;
        self.global_until = None;
        self.per_peer.clear();
    }
}

/// A tunnel connection a device opened here, kept so that it can be closed
/// when the ring forgets the device or makes it a guest.
pub(super) struct HttpIn {
    pub(super) n: u64,
    pub(super) peer: PublicKey,
    pub(super) conn: Connection,
    /// The device's scope when the connection opened.
    pub(super) scope: MeshScope,
}

pub(super) struct State {
    pub(super) name: String,
    pub(super) kind: MeshKind,
    pub(super) ring: Option<Ring>,
    pub(super) ring_key: Option<SecretKey>,
    /// True when `ring.json` was authoritatively loaded (absent, wiped on
    /// revocation, or parsed); false only on unreadable/corrupt disk error.
    pub(super) ring_loaded: bool,
    pub(super) running: bool,
    pub(super) port: Option<u16>,
    pub(super) lan: Option<IpAddr>,
    /// This device's home network subnets: only addresses inside them are
    /// dialled or remembered.
    pub(super) subnets: Vec<discovery::Subnet>,
    /// Cached reachable mesh addresses (LAN + Tailscale) refreshed in `tick()`
    /// and `start_node()` so `follow_view()` does zero OS interface queries.
    pub(super) cached_mesh_addrs: Vec<IpAddr>,
    /// Peer ids currently marked sync-off in the view (change wakes `sync_poke`).
    pub(super) sync_off: HashSet<String>,
    pub(super) peers: HashMap<PublicKey, Peer>,
    pub(super) table: Table,
    /// Addresses the runtime keeps for the paired devices.
    pub(super) known: HashMap<PublicKey, SocketAddr>,
    pub(super) pairing: MeshPairing,
    pub(super) pairing_gen: u64,
    pub(super) pairing_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) migration: Option<RingMigration>,
    pub(super) invite: Option<Invite>,
    pub(super) code: Option<Code>,
    pub(super) code_backoff: CodeBackoff,
    pub(super) error: Option<MeshServiceError>,
    pub(super) next_link: u64,
}

impl State {
    pub(super) fn has_real_ring(&self) -> bool {
        self.ring.as_ref().is_some_and(|r| !r.is_solo_empty())
    }

    pub(super) fn is_solo_empty(&self) -> bool {
        self.ring.as_ref().is_some_and(Ring::is_solo_empty)
    }

    pub(super) fn ring_holder(&self) -> bool {
        self.ring
            .as_ref()
            .is_some_and(|r| r.me.scope == MeshScope::Owner && !r.me_revoked())
            && self.ring_key.is_some()
    }

    pub(super) fn awaiting_ring_key(&self) -> bool {
        self.ring_key.is_none()
            && self
                .ring
                .as_ref()
                .is_some_and(|r| !r.is_solo_empty() && r.me.scope == MeshScope::Owner && !r.me_revoked())
    }

    pub(super) fn ticket_addrs(&self, port: u16) -> Vec<SocketAddr> {
        if port == 0 {
            return Vec::new();
        }
        let mut addrs: Vec<_> = self
            .cached_mesh_addrs
            .iter()
            .map(IpAddr::to_canonical)
            .filter(|&ip| discovery::mesh_ip_ok(ip))
            .take(ticket::MAX_ADDRS)
            .map(|ip| SocketAddr::new(ip, port))
            .collect();
        if addrs.is_empty()
            && let Some(ip) = self.lan.as_ref().map(IpAddr::to_canonical).filter(|&ip| discovery::mesh_ip_ok(ip))
        {
            addrs.push(SocketAddr::new(ip, port));
        }
        addrs
    }

    /// Rotates the 6-digit pairing code and resets its TTL once the previous
    /// ticket has expired (never sliding `ticket_expires_ms` on the same code).
    pub(super) fn refresh_code_ticket(&mut self, now: i64) -> bool {
        if let Some(c) = &mut self.code
            && !c.busy
            && now >= c.ticket_expires_ms
        {
            let mut next = pair::new_code();
            if next.as_deref() == Some(c.code.as_str()) {
                next = pair::new_code();
            }
            if let Some(code) = next {
                c.code = code;
                c.ticket_expires_ms = now + ticket::LIFETIME_MS;
                c.tries = 0;
                return true;
            }
        }
        false
    }

    /// True if this node is willing to process an incoming `ALPN_PAIR` handshake
    /// right now (not busy with outgoing pairing, and either an active unexpired
    /// invite or an active unpaired 6-digit code exists).
    pub(super) fn accepts_incoming_pair(&self, now: i64) -> bool {
        if self.pairing == MeshPairing::Working {
            return false;
        }
        let has_invite = self
            .invite
            .as_ref()
            .is_some_and(|i| i.tries < pair::TRIES && now < i.expires_ms);
        let has_code = !self.has_real_ring() && self.code.is_some();
        has_invite || has_code
    }
}

/// The endpoint and the announcement while the mesh is on.
pub(super) struct Node {
    pub(super) ep: Endpoint,
    pub(super) mdns: Option<ServiceDaemon>,
    pub(super) announced: Mutex<Option<String>>,
    /// The addresses announced (told in the log when they change).
    pub(super) said: Mutex<Vec<IpAddr>>,
    pub(super) stop: watch::Sender<bool>,
    pub(super) port: u16,
}

pub(crate) struct Shared {
    pub(super) paths: MeshPaths,
    pub(super) key: SecretKey,
    pub(super) rt: RuntimeHandle,
    pub(super) api: Option<LocalApi>,
    pub(super) wake: nikgob_api::Wake,
    pub(super) version: String,
    pub(super) headless: bool,
    pub(super) default_name: String,
    pub(super) state: Mutex<State>,
    pub(super) changed: Notify,
    /// Wakes `sync::run` immediately when peers connect, mesh starts, or ring changes.
    pub(super) sync_poke: Notify,
    /// Wakes `dial_loop` immediately when subnets, discovered peers, or links change.
    pub(super) dial_poke: Notify,
    /// Wakes `service::run` immediately when platform networking changes (e.g. Android Wi-Fi/Tailscale).
    pub(super) net_poke: Notify,
    pub(super) ring_rev: watch::Sender<u64>,
    pub(super) ring_key_req: watch::Sender<u64>,
    pub(super) presence: watch::Sender<Presence>,
    pub(super) node: Mutex<Option<Arc<Node>>>,
    pub(super) http: Mutex<HashMap<PublicKey, Connection>>,
    /// The tunnel connections other devices opened here (with a counter).
    pub(super) http_in: Mutex<(u64, Vec<HttpIn>)>,
    /// Each device's room for running tunnelled requests.
    pub(super) streams: Mutex<HashMap<PublicKey, (MeshScope, Arc<Semaphore>)>>,
    /// Dedicated bounded semaphore for incoming `ALPN_PAIR` sessions.
    pub(super) pair_sem: Arc<Semaphore>,
    /// Peers currently holding an in-flight `ALPN_PAIR` slot (max 1 per peer).
    pub(super) pair_peers: Mutex<HashSet<PublicKey>>,
    /// Half-open incoming QUIC handshakes currently in flight per source IP.
    pub(super) handshake_ips: Mutex<HashMap<IpAddr, usize>>,
    pub(super) library: Option<nikgob_library::Library>,
    /// Local change-log revision used for the last advertised [`Presence::sync_rev`].
    pub(super) heads_at: AtomicU64,
    pub(super) refreshing_heads: tokio::sync::Mutex<()>,
    /// True while the host UI is off-screen / backgrounded (e.g. Android surface detached).
    pub(super) backgrounded: AtomicBool,
    /// This device's pull of the library's files and the pauses asked here.
    pub(super) replica: replica::ReplicaShared,
    /// What each device holds of the files the replica plan gives it, here
    /// for the devices that do not tell it themselves, counted by
    /// [`replica::count_copies`].
    pub(super) copies: Mutex<HashMap<String, MeshCopy>>,
}
