//! The mesh service: the endpoint and mDNS while the mesh is on, the links
//! to the paired devices (presence, heartbeats, the ring's news), pairing
//! both ways, the tunnel, and what it reports to the runtime.

use std::collections::HashSet;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use iroh::PublicKey;
use mdns_sd::ServiceDaemon;
use nikgob_core::i18n::Locale;
use nikgob_view::{
    Command, MeshCopy, MeshInvite, MeshKind, MeshNearbyView, MeshNodeView, MeshPairing, MeshPeerUpdate, MeshScope,
    MeshServiceError, MeshSnapshot, MeshSnapshotNode,
};
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot, watch};

use crate::discovery::{self, Table};
use crate::keys;
use crate::pair::Me;
use crate::presence::{self, Presence};
use crate::ring::{Cert, Ring, clean_name, parse_id};
use crate::ticket::{self, JoinTicket};

/// The library's sync with the other devices (a child of this module: it
/// reads the ring and the links as they are here).
#[path = "../sync.rs"]
mod sync;

/// The library's files on this device by the profile the ring holder gives
/// it, and the copies this computer's masters have on the others (a child
/// of this module for the same reason).
#[path = "../replica.rs"]
mod replica;

/// The links to the paired devices: the control protocol, the dials, the
/// incoming connections, and the tunnel (a child of this module).
#[path = "../service_links.rs"]
mod service_links;

/// The pairing's side of the service and the view's stamp (a child of this
/// module).
#[path = "../service_pair.rs"]
mod service_pair;

mod pairing;
mod ring_ops;
mod state;

#[cfg(test)]
mod tests;

pub(in crate::service) use pairing::*;
pub(in crate::service) use state::*;

pub(crate) use pairing::{
    admit_offline, bind, hand_over_admit, hand_over_leave, hand_over_merging,
    hand_over_replacing, join_offline, leave_offline, merge_offline,
};
pub(crate) use state::Shared;

use service_links::{accept_loop, browse_loop, dial_loop, peer_supports_ring_key};
use service_pair::{ViewStamp, network_snapshot, sleep_opt};

impl Shared {
    pub(crate) fn kind(&self) -> MeshKind {
        self.state.lock().kind
    }

    pub(crate) fn set_backgrounded(&self, backgrounded: bool) {
        let was = self.backgrounded.swap(backgrounded, Ordering::AcqRel);
        if was && !backgrounded {
            self.dial_poke.notify_one();
        }
    }

    /// Signals an OS network change (e.g. Android Wi-Fi / Tailscale switch):
    /// resets disconnected-peer backoffs and immediately wakes `service::run`
    /// to refresh subnets, mDNS, dials, sync, and replication.
    pub(crate) fn network_changed(&self) {
        self.reset_peer_backoffs();
        self.net_poke.notify_one();
        self.dial_poke.notify_one();
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
    }

    /// Resets dial backoff and tie-wait timers for all disconnected peers so
    /// reconnecting onto home Wi-Fi or Tailscale dials immediately.
    pub(super) fn reset_peer_backoffs(&self) {
        let mut s = self.state.lock();
        for p in s.peers.values_mut() {
            if p.link.is_none() {
                p.retry_at = None;
                p.fails = 0;
                p.wanted_since = None;
                p.refused_away = false;
            }
        }
    }

    pub(crate) fn is_metered_or_low_bandwidth(&self) -> bool {
        let st = self.rt.state();
        st.network_metered || st.prefs.low_bandwidth || st.prefs.offline_mode
    }

    pub(crate) fn is_relaxed(&self) -> bool {
        self.backgrounded.load(Ordering::Acquire) || self.is_metered_or_low_bandwidth()
    }

    pub(super) fn notify(&self) {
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
    pub(super) fn set_copies(&self, copies: std::collections::HashMap<String, MeshCopy>) {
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

    pub(super) fn me(&self) -> Me {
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
        self.state
            .lock()
            .peers
            .get(&id)
            .and_then(|p| p.presence.as_ref())
            .and_then(|pr| pr.sync_rev)
    }

    /// Whether connected peer `node_id` is reachable on a direct physical
    /// (non-Tailscale) LAN subnet vs. only over Tailscale / another tunnel.
    /// When an active link exists, evaluates its actual connected remote
    /// address `p.addr` first so overlapping remote RFC-1918 `extra_addrs`
    /// never trigger LAN rates over Tailscale.
    pub(crate) fn peer_on_lan(&self, node_id: &str) -> bool {
        let Some(id) = parse_id(node_id) else { return false };
        let s = self.state.lock();
        if let Some(p) = s.peers.get(&id)
            && p.link.is_some()
            && let Some(a) = p.addr
        {
            return discovery::is_direct_lan(a.ip(), &s.subnets);
        }
        if s.table
            .by_id(&id)
            .is_some_and(|x| x.addrs.iter().any(|a| discovery::is_direct_lan(a.ip(), &s.subnets)))
        {
            return true;
        }
        if let Some(p) = s.peers.get(&id) {
            if let Some(a) = p.addr {
                return discovery::is_direct_lan(a.ip(), &s.subnets);
            }
            if !p.extra_addrs.is_empty() {
                return p.extra_addrs.iter().any(|a| discovery::is_direct_lan(a.ip(), &s.subnets));
            }
        }
        s.known.get(&id).is_some_and(|a| discovery::is_direct_lan(a.ip(), &s.subnets))
    }

    pub(crate) fn has_paired_owner_peers(&self) -> bool {
        self.state.lock().ring.as_ref().is_some_and(|r| {
            r.me.scope == MeshScope::Owner
                && !r.me_revoked()
                && r.others().any(|c| c.scope == MeshScope::Owner)
        })
    }

    pub(super) fn heads_dirty(&self) -> bool {
        self.has_paired_owner_peers()
            && self
                .library
                .as_ref()
                .is_some_and(|lib| self.heads_at.load(Ordering::Acquire) != lib.change_log_rev())
    }

    /// The sync loop and the view can notice the same write concurrently.
    /// Record the revision from before the snapshot, so a racing commit
    /// leaves the heads dirty for the next refresh.
    pub(crate) async fn refresh_sync_rev(&self) -> bool {
        if !self.has_paired_owner_peers() {
            return self.presence.send_if_modified(|cur| {
                if cur.sync_rev.is_none() {
                    false
                } else {
                    cur.sync_rev = None;
                    true
                }
            });
        }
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

    pub(super) fn trusted_cert(&self, id: &PublicKey) -> Option<Cert> {
        self.state.lock().ring.as_ref().and_then(|r| r.trusted(id).cloned())
    }

    /// Where `id` can be dialled, addresses inside this device's active
    /// home-LAN or Tailscale subnets only: mDNS first, then the last address
    /// that worked, then presence/gossip addresses, then the node row; sorted
    /// LAN IPv4 → Tailscale IPv4 → LAN IPv6 → Tailscale IPv6.
    pub(super) fn addrs_of(&self, id: &PublicKey) -> Option<Vec<SocketAddr>> {
        let s = self.state.lock();
        let mut out: Vec<SocketAddr> = s.table.by_id(id).map(|x| x.addrs.clone()).unwrap_or_default();
        if let Some(p) = s.peers.get(id) {
            out.extend(p.addr);
            out.extend(p.extra_addrs.iter().copied());
        }
        out.extend(s.known.get(id).copied());
        out.retain(|a| a.port() != 0 && discovery::on_lan(a.ip(), &s.subnets));
        out.sort_by_key(|a| (a.is_ipv6(), discovery::is_tailscale(a.ip())));
        let mut seen = HashSet::new();
        out.retain(|a| seen.insert(*a));
        (!out.is_empty()).then_some(out)
    }

    /// Learns LAN + Tailscale addresses advertised in `presence` (both the
    /// sender's own `addrs` and gossiped `peer_addrs` for other ring members).
    pub(super) fn learn_presence_addrs(&self, peer: &PublicKey, presence: &Presence) {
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
            let sender_is_owner = s
                .ring
                .as_ref()
                .and_then(|r| r.trusted(peer))
                .is_some_and(|c| c.scope == MeshScope::Owner);
            if sender_is_owner && !presence.peer_addrs.is_empty() {
                let trusted_ids: HashSet<PublicKey> = s
                    .ring
                    .as_ref()
                    .map(|r| r.others().filter_map(Cert::node_id).collect())
                    .unwrap_or_default();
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
    pub(super) fn remember_addr(&self, peer: &PublicKey, from: Option<SocketAddr>) {
        let Some(from) = from
            .map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()))
            .filter(|a| a.port() != 0)
        else {
            return;
        };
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
            self.dial_poke.notify_one();
            self.notify();
        }
    }

    /// This device's presence as `peer` hears it: a guest's device hears
    /// nothing of what the owner's devices store, pause, or gossip.
    pub(super) fn presence_for(&self, peer: &PublicKey, mut p: Presence) -> Presence {
        let owner = self.trusted_cert(peer).is_some_and(|c| c.scope == MeshScope::Owner);
        if !owner {
            p.update = None;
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
                    addrs.retain(|a| a.port() != 0 && discovery::mesh_ip_ok(a.ip()));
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

    pub(super) fn finish_pairing(&self, pair_gen: u64, p: MeshPairing) {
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

    pub(super) fn finish_incoming_pairing(&self, pair_gen: u64, node_id: String) {
        {
            let mut s = self.state.lock();
            if s.pairing_gen != pair_gen || s.pairing == MeshPairing::Working {
                return;
            }
            s.pairing = MeshPairing::Done { node_id };
        }
        self.notify();
    }

    pub(super) fn awaiting_ring_key(&self) -> bool {
        self.state.lock().awaiting_ring_key()
    }

    pub(super) fn set_pairing(&self, p: MeshPairing) {
        self.state.lock().pairing = p;
        self.notify();
    }

    /// Whether `key` opens `/install/` now: the download key of the invite
    /// held, alive and not spent, compared in constant time under the lock
    /// that spends it.
    pub(crate) fn install_key_ok(&self, key: &str) -> bool {
        invite_opens(self.state.lock().invite.as_ref(), key, now_ms())
    }

    pub(super) fn reannounce(&self) {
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
        let (name, tag, prev, kind) = {
            let s = self.state.lock();
            (
                s.name.clone(),
                s.ring.as_ref().filter(|r| !r.is_solo_empty()).map(Ring::tag),
                s.migration.as_ref().filter(|m| m.active(now_ms())).and_then(|m| parse_id(&m.from_ring)).map(|p| crate::ring::ring_tag(&p)),
                s.kind,
            )
        };
        if let Some(old) = node.announced.lock().take() {
            let _ = d.unregister(&old);
        }
        // The home network's addresses only, told once when they change.
        {
            let mut said = node.said.lock();
            if said.as_slice() != ips {
                let list: Vec<String> = ips.iter().map(ToString::to_string).collect();
                log::info!(
                    "mesh: announced on the home network at {}",
                    if list.is_empty() { "no address".to_owned() } else { list.join(", ") }
                );
                *said = ips.to_vec();
            }
        }
        match discovery::announce(d, &name, &self.key.public(), tag.as_deref(), prev.as_deref(), kind, node.port, ips) {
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
                .filter_map(|n| {
                    let id = parse_id(&n.id)?;
                    let addr: SocketAddr = n.addr.as_deref()?.parse().ok()?;
                    let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
                    (addr.port() != 0 && discovery::mesh_ip_ok(addr.ip())).then_some((id, addr))
                })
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
            let has_ring_key = s.ring_holder();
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
            self.write_code_file();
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
        // mDNS keeps quiet on virtual and cellular adapters.
        if let Some(d) = &mdns {
            let names = tokio::task::spawn_blocking(discovery::quiet_ifaces).await.unwrap_or_default();
            let quiet: Vec<mdns_sd::IfKind> = names.into_iter().map(mdns_sd::IfKind::Name).collect();
            if !quiet.is_empty()
                && let Err(e) = d.disable_interface(quiet)
            {
                log::warn!("mesh: mDNS on the virtual adapters not turned off: {e}");
            }
        }
        let node = Arc::new(Node {
            ep,
            mdns,
            announced: Mutex::new(None),
            said: Mutex::new(Vec::new()),
            stop: watch::channel(false).0,
            port,
        });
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
            if !s.has_real_ring() {
                if s.code.is_none() {
                    self.fresh_code(&mut s);
                } else {
                    s.refresh_code_ticket(now_ms());
                }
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

    pub(super) async fn stop_node(&self) {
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
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), node.ep.close()).await;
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
        let (snap, renewed) = {
            let mut s = self.state.lock();
            // Rotate expired pairing codes before building the snapshot.
            let renewed = s.refresh_code_ticket(now_ms());
            let copies = self.copies.lock().clone();
            let me = self.key.public();
            let paired = s.has_real_ring();
            let ring_tag = s.ring.as_ref().map(|r| r.public.to_string());
            let ring_loaded = s.ring_loaded;
            let my_scope = s.ring.as_ref().filter(|r| !r.is_solo_empty()).map_or(MeshScope::Owner, |r| r.me.scope);
            let ring_holder = s.ring_holder();
            let code = s.code.as_ref().filter(|_| s.running && !paired);
            let join_ticket = code.and_then(|c| {
                let addrs = s.ticket_addrs(s.port?);
                (!addrs.is_empty()).then(|| {
                    JoinTicket {
                        node_id: me,
                        code: c.code.clone(),
                        expires_ms: c.ticket_expires_ms,
                        addrs,
                        name: (!s.name.is_empty()).then(|| s.name.clone()),
                    }
                    .encode()
                })
            });
            let this = MeshNodeView {
                id: me.to_string(),
                name: s.name.clone(),
                kind: s.kind,
                scope: my_scope,
                online: s.running,
                last_seen_ms: None,
                addr: s.port.zip(s.lan).map(|(p, ip)| SocketAddr::new(ip, p).to_string()),
                version: Some(self.version.clone()),
                update: own.update,
                storage: own.storage,
                playing: own.playing,
                profile: replica::effective_profile_for(
                    s.kind,
                    own_assigned.as_ref().map_or_else(
                        || if ring_holder { nikgob_view::MeshProfile::Full } else { Default::default() },
                        |a| a.profile,
                    ),
                ),
                profile_updated_ms: own_assigned.as_ref().map_or(0, |a| a.updated_ms),
                holder: ring_holder,
                transfer: self.replica.transfer(),
                copy: self.replica.copy(),
                pins: own_assigned
                    .as_ref()
                    .map(|a| nikgob_view::MeshPins { liked: a.liked, playlists: a.playlists.clone() })
                    .unwrap_or_default(),
                stems: own.stems,
                ..MeshNodeView::default()
            };
            let members: Vec<Cert> = s.ring.as_ref().map(|r| r.others().cloned().collect()).unwrap_or_default();
            let ids: HashSet<String> = members.iter().map(|c| c.node.clone()).collect();
            let mut nodes = Vec::with_capacity(members.len());
            let mut online_holders = Vec::new();
            let mut outdated_holders = Vec::new();
            for c in members {
                let Some(id) = c.node_id() else { continue };
                let p = s.peers.get(&id);
                let pres = p.and_then(|p| p.presence.as_ref());
                let online = p.is_some_and(|p| p.link.is_some());
                let addr = p
                    .and_then(|p| p.addr)
                    .filter(|a| discovery::on_lan(a.ip(), &s.subnets))
                    .or_else(|| {
                        s.table
                            .by_id(&id)
                            .and_then(|x| x.addrs.iter().copied().find(|a| discovery::on_lan(a.ip(), &s.subnets)))
                    })
                    .or_else(|| {
                        p.and_then(|p| p.extra_addrs.iter().copied().find(|a| discovery::on_lan(a.ip(), &s.subnets)))
                    })
                    .or_else(|| s.known.get(&id).copied())
                    .filter(|a| discovery::on_lan(a.ip(), &s.subnets));
                // Gate holder flag on Owner scope so a Guest peer can never spoof holder = true.
                let is_holder = c.scope == MeshScope::Owner && pres.is_some_and(|pr| pr.holder);
                let self_assigned = pres.and_then(|pr| pr.assign.iter().find(|a| a.node == c.node));
                let peer_profile = self_assigned
                    .map(|a| a.profile)
                    .unwrap_or_else(|| if is_holder { nikgob_view::MeshProfile::Full } else { Default::default() });
                let clean_peer_name = pres
                    .map(|pr| clean_name(&pr.name))
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| clean_name(&c.name));
                if online && is_holder {
                    if pres.is_some_and(peer_supports_ring_key) {
                        online_holders.push(clean_peer_name.clone());
                    } else {
                        outdated_holders.push(clean_peer_name.clone());
                    }
                }
                let view = MeshNodeView {
                    id: c.node.clone(),
                    name: clean_peer_name,
                    kind: pres.map_or(c.kind, |pr| pr.kind),
                    scope: c.scope,
                    online,
                    // To the minute: the heartbeats do not make a change each.
                    last_seen_ms: p.and_then(|p| p.last_seen_ms).map(|t| t - t.rem_euclid(60_000)),
                    addr: addr.map(|a| a.to_string()),
                    version: pres.map(|pr| pr.version.clone()).filter(|v| !v.is_empty()),
                    update: pres.and_then(|pr| pr.update.clone()),
                    storage: pres.and_then(|pr| pr.storage),
                    playing: if online { pres.and_then(|pr| pr.playing.clone()) } else { None },
                    profile: peer_profile,
                    profile_updated_ms: self_assigned.map_or(0, |a| a.updated_ms),
                    holder: is_holder,
                    transfer: if online { pres.and_then(|pr| pr.transfer) } else { None },
                    // What the device says of its plan wins; the count here is
                    // for its older builds.
                    copy: pres.and_then(|pr| pr.copy).or_else(|| copies.get(&c.node).copied()),
                    pins: self_assigned
                        .map(|a| nikgob_view::MeshPins { liked: a.liked, playlists: a.playlists.clone() })
                        .unwrap_or_default(),
                    stems: pres.is_some_and(|pr| pr.stems),
                    ..MeshNodeView::default()
                };
                nodes.push(MeshSnapshotNode { view, cert: serde_json::to_string(&c).unwrap_or_default() });
            }
            // Show unpaired mDNS peers (`ring = "-"`) even if a stale cert remains
            // in `ring.members`, as long as that peer is not currently linked.
            let mut nearby: Vec<MeshNearbyView> = s
                .table
                .by_name
                .values()
                .filter(|x| {
                    x.txt.ring.is_none()
                        && (!ids.contains(&x.txt.id.to_string())
                            || s.peers.get(&x.txt.id).is_none_or(|p| p.link.is_none()))
                })
                .map(|x| MeshNearbyView {
                    id: x.txt.id.to_string(),
                    name: clean_name(&x.name),
                    kind: x.txt.kind,
                    addr: x.addrs.first().map(ToString::to_string),
                })
                .collect();
            nearby.sort_by(|a, b| a.name.cmp(&b.name).then_with(|| a.id.cmp(&b.id)));
            online_holders.sort_by_key(|name| name.to_lowercase());
            outdated_holders.sort_by_key(|name| name.to_lowercase());
            let snap = MeshSnapshot {
                running: s.running,
                this,
                nodes,
                nearby,
                pairing: s.pairing.clone(),
                invite: s.invite.as_ref().map(|i| MeshInvite { ticket: i.ticket.clone(), expires_ms: i.expires_ms, scope: i.scope }),
                ring_holder,
                paired,
                solo_empty: s.is_solo_empty(),
                ring_tag,
                ring_loaded,
                my_scope,
                awaiting_ring_key: paired && my_scope == MeshScope::Owner && !ring_holder,
                online_holders,
                outdated_holders,
                code: code.map(|c| c.code.clone()),
                join_qr_url: join_ticket.as_deref().map(ticket::pair_url),
                join_deep_link: join_ticket.as_deref().map(ticket::pair_deep_link),
                join_ticket,
                error: s.error.clone(),
            };
            (snap, renewed)
        };
        if renewed {
            self.write_code_file();
        }
        snap
    }

    async fn send_peer_update(self: Arc<Self>, node_id: String, body: serde_json::Value) {
        use crate::MeshError;
        use axum::body::{Body, to_bytes};
        use tokio::time::{Duration, timeout};

        if self.state.lock().ring.as_ref().is_some_and(|ring| ring.me.scope == MeshScope::Guest) {
            return;
        }
        let loc = { self.rt.state().prefs.resolved_locale() };
        let strings = nikgob_core::i18n::mesh_in(loc);
        let wait = Duration::from_secs(15);
        let failed = || strings.ask_request_failed.to_owned();
        let result = async {
            let req = http::Request::post("/v1/system/update")
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string()))
                .map_err(|_| failed())?;
            let response = timeout(wait, self.request(&node_id, req))
                .await
                .map_err(|_| strings.ask_no_answer.to_owned())?
                .map_err(|e| match e {
                    MeshError::Stopped => strings.mesh_off.to_owned(),
                    MeshError::NotPaired => strings.ask_not_in_ring.to_owned(),
                    MeshError::Unreachable(_) => strings.ask_unreachable.to_owned(),
                    MeshError::Http(_) => failed(),
                })?;
            let status = response.status();
            let bytes = timeout(wait, to_bytes(response.into_body(), 64 * 1024))
                .await
                .map_err(|_| strings.ask_no_answer.to_owned())?
                .map_err(|_| failed())?;
            if status != http::StatusCode::OK {
                let message = serde_json::from_slice::<serde_json::Value>(&bytes).ok()
                    .and_then(|v| v.get("message")?.as_str().map(|s| s.trim().chars().take(256).collect::<String>()))
                    .filter(|s| !s.is_empty());
                return Err(message.unwrap_or_else(failed));
            }
            serde_json::from_slice::<MeshPeerUpdate>(&bytes).map_err(|_| failed())
        }.await;
        let (update, error) = match result {
            Ok(update) => {
                if let Some(id) = parse_id(&node_id)
                    && let Some(p) = self.state.lock().peers.get_mut(&id)
                    && let Some(presence) = &mut p.presence
                {
                    presence.update = Some(update.clone());
                }
                self.notify();
                (Some(update), None)
            }
            Err(message) => (None, Some(message)),
        };
        self.rt.send(Command::MeshPeerUpdateResult { node_id, update, error });
    }

    pub(crate) async fn command(self: &Arc<Self>, c: Command) {
        match c {
            Command::MeshCreateInvite { scope } => self.create_invite(scope).await,
            Command::MeshCancelInvite => {
                self.state.lock().invite = None;
                self.notify();
            }
            Command::MeshPairNearby { nearby_id, code } => {
                self.start_pairing(|sh| async move { sh.pair_nearby(&nearby_id, &code).await })
            }
            Command::MeshJoin { ticket } => self.start_pairing(|sh| async move {
                sh.join(&ticket).await.map(|(id, _)| id).map_err(PairingFailure::Said)
            }),
            Command::MeshLeaveAndJoin { ticket } => self.start_pairing(|sh| async move {
                sh.leave_and_join(&ticket).await.map(|(id, _)| id).map_err(PairingFailure::Said)
            }),
            Command::MeshMergeInto { ticket } => self.start_pairing(|sh| async move {
                sh.merge_into(&ticket).await.map(|(id, _)| id).map_err(PairingFailure::Said)
            }),
            Command::MeshAdmitJoinTicket { ticket, scope } => self.start_pairing(|sh| async move {
                sh.admit_join_ticket(&ticket, scope).await.map_err(PairingFailure::Said)
            }),
            Command::MeshSyncRingKey => {
                if self.awaiting_ring_key() {
                    self.ring_key_req.send_modify(|n| *n = n.wrapping_add(1));
                    self.dial_poke.notify_one();
                }
            }
            Command::MeshRotateKey => self.rotate_key(),
            Command::MeshLeave => {
                self.leave_ring();
            }
            Command::MeshForget { node_id } => {
                if let Err(why) = self.forget(&node_id) {
                    log::warn!("mesh: forgetting {node_id} failed: {why}");
                    self.rt.send(Command::MeshForgetFailed { node_id, why });
                }
            }
            Command::MeshSetScope { node_id, scope } => self.set_scope(&node_id, scope),
            Command::MeshCheckPeerUpdate(node_id) => {
                tokio::spawn(self.clone().send_peer_update(node_id, serde_json::json!({"action": "check"})));
            }
            Command::MeshInstallPeerUpdate(node_id) => {
                tokio::spawn(self.clone().send_peer_update(node_id, serde_json::json!({"action": "install"})));
            }
            Command::MeshSetPeerAutoUpdate { node_id, enabled } => {
                tokio::spawn(self.clone().send_peer_update(node_id, serde_json::json!({"auto_update": enabled})));
            }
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

    /// The loop's tick: an invite that expired goes; code expiry rotates the
    /// pairing code; on a headless instance, handles `nikgobd` IPC requests.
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
        let (expired, migration_expired, subnets_changed, addrs_changed, renewed) = {
            let mut s = self.state.lock();
            let subnets_changed = s.subnets != net.lan_subnets;
            let addrs_changed = s.cached_mesh_addrs != net.mesh_addrs || s.lan != net.lan_ip;
            s.lan = net.lan_ip;
            s.subnets = net.lan_subnets;
            s.cached_mesh_addrs = net.mesh_addrs;
            let expired = if s.invite.as_ref().is_some_and(|i| now_ms() >= i.expires_ms) {
                s.invite = None;
                true
            } else {
                false
            };
            let migration_expired = s.migration.as_ref().is_some_and(|m| !m.active(now_ms()));
            if migration_expired {
                s.migration = None;
            }
            (expired, migration_expired, subnets_changed, addrs_changed, s.refresh_code_ticket(now_ms()))
        };
        if migration_expired {
            let _ = keys::remove_file_retry(&self.paths.migration());
            self.reannounce();
        }
        if running {
            self.refresh_sync_rev().await;
        }
        if subnets_changed {
            self.reset_peer_backoffs();
            self.dial_poke.notify_one();
            self.replica.poke.notify_one();
        }
        if addrs_changed || renewed {
            self.write_code_file();
        }
        if expired || migration_expired || addrs_changed || renewed {
            self.notify();
        }
        if !self.headless {
            return;
        }
        let request = self.paths.dir.join(REQUEST_FILE);
        let Ok(text) = std::fs::read_to_string(&request) else { return };
        let _ = std::fs::remove_file(&request);
        let Some(req) = parse_daemon_request(&text) else { return };
        let sh = self.clone();
        tokio::spawn(async move {
            let loc = sh.rt.state().prefs.resolved_locale();
            let answer = match req {
                DaemonRequest::Pair { ticket, replace, merge } => {
                    let res = if merge { sh.merge_into(&ticket).await } else if replace { sh.leave_and_join(&ticket).await } else { sh.join(&ticket).await };
                    match res {
                        Ok((_, name)) => format!("ok\n{name}\n"),
                        Err(why) => format!("error\n{}\n", why.text_in(loc)),
                    }
                }
                DaemonRequest::Leave => {
                    if sh.leave_ring() {
                        "ok\nleft\n".to_owned()
                    } else {
                        "ok\nnot paired\n".to_owned()
                    }
                }
                DaemonRequest::Admit { ticket, scope } => match sh.admit_join_ticket(&ticket, scope).await {
                    Ok(node_id) => format!("ok\n{node_id}\n"),
                    Err(why) => format!("error\n{}\n", why.text_in(Locale::En)),
                },
            };
            if let Err(e) = keys::write_atomic(&sh.paths.dir.join(RESULT_FILE), answer.as_bytes(), true) {
                log::warn!("mesh: cannot answer nikgobd request: {e}");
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
        if came_online || (!now_metered && metered_changed) {
            sh.reset_peer_backoffs();
            sh.tick().await;
            sh.dial_poke.notify_one();
            sh.sync_poke.notify_one();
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
            _ = sh.net_poke.notified() => {
                sh.reset_peer_backoffs();
                sh.tick().await;
                sh.dial_poke.notify_one();
                sh.sync_poke.notify_one();
                sh.replica.poke.notify_one();
                tick_wait = TICK;
                next_tick = tokio::time::Instant::now() + tick_wait;
            }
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
        if matches!(
            c,
            Command::MeshForget { .. } | Command::MeshSetScope { .. } | Command::MeshRotateKey | Command::MeshLeave
        ) {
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
