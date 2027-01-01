//! The links to the paired devices: the control protocol's messages, the
//! dials, the incoming connections, and the tunnel (a child of the service
//! module: it reads the ring and the state as they are there).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use iroh::endpoint::{Connection, IncomingAddr, RecvStream, SendStream, VarInt};
use iroh::{PublicKey, SecretKey};
use mdns_sd::ServiceEvent;
use nikgob_view::{Command, MeshScope};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::discovery::{self, Change};
use crate::keys;
use crate::pair::{self, PairError, Served};
use crate::presence::{self, Presence};
use crate::ring::{Cert, Revocation, Ring, RingMigration, hex, parse_id, verify_migration};
use crate::wire::{read_frame, write_frame};
use crate::{ALPN_CTL, ALPN_HTTP, ALPN_PAIR, MeshError, tunnel};

use super::service_pair::HostRef;
use super::*;

/// Prefer the path actually carrying application data. A relay or a
/// not-yet-selected path can still coexist with a usable direct address.
pub(super) fn connected_remote_addr(conn: &Connection) -> Option<SocketAddr> {
    let paths = conn.paths();
    let mut fallback = None;
    for path in paths.iter() {
        if let iroh::TransportAddr::Ip(addr) = path.remote_addr() {
            let addr = SocketAddr::new(addr.ip().to_canonical(), addr.port());
            if path.is_selected() {
                return Some(addr);
            }
            fallback.get_or_insert(addr);
        }
    }
    fallback
}

pub(super) fn supports_ring_key(version: &str) -> bool {
    matches!(parse_semver_triple(version), Some(v) if v >= (0, 2, 5))
}

pub(super) fn peer_supports_ring_key(pr: &Presence) -> bool {
    pr.ctl_ext || supports_ring_key(&pr.version)
}

enum DialErr {
    Other(String),
    RefusedAway(String),
}

struct PairPeerGuard {
    sh: Arc<Shared>,
    peer: PublicKey,
}

impl Drop for PairPeerGuard {
    fn drop(&mut self) {
        self.sh.pair_peers.lock().remove(&self.peer);
    }
}

pub(super) struct HandshakeIpGuard {
    sh: Arc<Shared>,
    ip: IpAddr,
}

impl Drop for HandshakeIpGuard {
    fn drop(&mut self) {
        let mut map = self.sh.handshake_ips.lock();
        if let Some(count) = map.get_mut(&self.ip) {
            *count = count.saturating_sub(1);
            if *count == 0 {
                map.remove(&self.ip);
            }
        }
    }
}

fn try_acquire_handshake_ip(sh: &Arc<Shared>, ip: IpAddr) -> Option<HandshakeIpGuard> {
    let ip = ip.to_canonical();
    let mut map = sh.handshake_ips.lock();
    let count = map.entry(ip).or_insert(0);
    if *count >= MAX_HANDSHAKES_PER_IP {
        return None;
    }
    *count += 1;
    Some(HandshakeIpGuard { sh: sh.clone(), ip })
}

fn migration_time_ok(issued_ms: i64, now: i64) -> bool {
    issued_ms <= now.saturating_add(MAX_CLOCK_SKEW_MS)
        && now.saturating_sub(issued_ms) <= crate::ring::MIGRATION_TTL_MS
}

impl Shared {
    // ------------------------------------------------------------ links

    fn peer_version(&self, peer: &PublicKey) -> String {
        self.state.lock().peers.get(peer).and_then(|p| p.presence.as_ref())
            .map(|pr| pr.version.clone()).unwrap_or_default()
    }

    fn peer_supports_ctl_ext(&self, peer: &PublicKey) -> bool {
        self.state.lock().peers.get(peer).and_then(|p| p.presence.as_ref()).is_some_and(|pr| pr.ctl_ext)
    }

    pub(super) fn hello(&self, peer: &PublicKey) -> Option<Ctl> {
        let presence = self.presence_for(peer, self.presence.borrow().clone());
        let s = self.state.lock();
        let r = s.ring.as_ref()?;
        Some(Ctl::Hello { ring: r.public.to_string(), certs: r.members.clone(), revoked: r.revoked.clone(), presence })
    }

    /// Evaluate the version and trust checks under the same lock as the key.
    fn key_for_peer<'a>(s: &'a State, peer: &PublicKey) -> Option<&'a SecretKey> {
        let r = s.ring.as_ref()?;
        let pr = s.peers.get(peer)?.presence.as_ref()?;
        if pr.holder || !peer_supports_ring_key(pr) || !s.ring_holder() || r.trusted(peer)?.scope != MeshScope::Owner {
            return None;
        }
        s.ring_key.as_ref().filter(|rk| rk.public() == r.public)
    }

    pub(super) fn needs_ring_key(&self, peer: &PublicKey) -> bool {
        Self::key_for_peer(&self.state.lock(), peer).is_some()
    }

    pub(super) fn should_request_ring_key(&self, peer: &PublicKey) -> bool {
        let s = self.state.lock();
        s.awaiting_ring_key()
            && s.ring.as_ref().and_then(|r| r.trusted(peer)).is_some_and(|c| c.scope == MeshScope::Owner)
            && s.peers.get(peer).and_then(|p| p.presence.as_ref())
                .is_some_and(|pr| pr.holder && peer_supports_ring_key(pr))
    }

    /// Older holders understand the holder flag but would drop the link
    /// on an unknown frame. Keep the usual per-peer presence filtering.
    fn key_request(&self, peer: &PublicKey, ctl_ext: bool) -> Ctl {
        if ctl_ext {
            Ctl::RequestRingKey
        } else {
            let mut presence = self.presence_for(peer, self.presence.borrow().clone());
            presence.holder = false;
            Ctl::Presence { presence }
        }
    }

    async fn request_key_if_needed(&self, peer: &PublicKey, ctl_ext: bool, send: &mut SendStream) -> bool {
        !self.should_request_ring_key(peer) || write_ctl(send, &self.key_request(peer, ctl_ext)).await
    }

    async fn push_key_if_needed(
        &self, peer: &PublicKey, ring_pub: &PublicKey, send: &mut SendStream, sent: &mut bool,
    ) -> bool {
        if !*sent && self.needs_ring_key(peer)
            && let Some(msg) = self.ring_msg_for(peer, ring_pub, true)
        {
            if !write_ctl(send, &msg).await {
                return false;
            }
            *sent = matches!(msg, Ctl::Ring { ring_key: Some(_), .. });
        }
        true
    }

    async fn goodbye(&self, conn: &Connection, send: &mut SendStream, peer: &PublicKey, ctl_ext: bool) {
        let msg = if ctl_ext {
            Ctl::Bye
        } else {
            let mut presence = self.presence_for(peer, self.presence.borrow().clone());
            presence.leaving = true;
            Ctl::Presence { presence }
        };
        let _ = tokio::time::timeout(Duration::from_millis(500), write_frame(send, &msg)).await;
        let _ = send.finish();
        let _ = tokio::time::timeout(Duration::from_millis(300), conn.closed()).await;
    }

    /// Builds a `Ctl::Ring` frame for `peer` in `ring_pub`, attaching
    /// `ring_key` ONLY when `include_key_if_needed` is true and `peer` is a
    /// trusted `Owner` whose latest presence reports `!holder`.
    /// Returns `None` if this device left or rotated away from `ring_pub`.
    pub(super) fn ring_msg_for(&self, peer: &PublicKey, ring_pub: &PublicKey, include_key_if_needed: bool) -> Option<Ctl> {
        let s = self.state.lock();
        let r = s.ring.as_ref().filter(|r| r.public == *ring_pub)?;
        let ring_key = if include_key_if_needed {
            Self::key_for_peer(&s, peer).map(|rk| hex(&rk.to_bytes()))
        } else {
            None
        };
        Some(Ctl::Ring {
            certs: r.members.clone(),
            revoked: r.revoked.clone(),
            ring_key,
        })
    }

    /// Builds the migration frame for a member of the previous ring. The
    /// target key is included only for an authenticated Owner member.
    pub(super) fn migration_frame_for(&self, peer: &PublicKey, old_ring: &PublicKey) -> Option<Ctl> {
        let s = self.state.lock();
        let migration = s.migration.as_ref().filter(|m| m.active(now_ms()) && m.from_ring == old_ring.to_string())?;
        let old = migration.old_members.iter().find(|c| c.node_id().as_ref() == Some(peer))?;
        if migration.old_revoked.iter().any(|r| r.node == old.node && r.revoked_ms >= old.issued_ms) {
            return None;
        }
        let ring = s.ring.as_ref().filter(|r| r.public.to_string() == migration.to_ring)?;
        let cert = ring.members.iter().find(|c| c.node == old.node)?.clone();
        let ring_key = (old.scope == MeshScope::Owner && cert.scope == MeshScope::Owner)
            .then(|| s.ring_key.as_ref().filter(|k| k.public() == ring.public).map(|k| hex(&k.to_bytes())))
            .flatten();
        Some(Ctl::MigrateRing {
            from_ring: migration.from_ring.clone(),
            to_ring: migration.to_ring.clone(),
            issued_ms: migration.issued_ms,
            sig_old_ring: migration.sig_old_ring.clone(),
            cert,
            members: ring.members.clone(),
            revoked: ring.revoked.clone(),
            ring_key,
            addrs: migration.to_addrs.clone(),
        })
    }

    pub(super) fn migration_reply_for(&self, peer: &PublicKey, hello_ring: &str) -> Option<Ctl> {
        let old = parse_id(hello_ring)?;
        self.migration_frame_for(peer, &old)
    }

    /// Applies a signed migration received from the old ring holder. Guests
    /// deliberately discard the target secret before persistence.
    pub(super) fn accept_migration(&self, peer: &PublicKey, from_ring: &str, to_ring: &str, issued_ms: i64, sig_old_ring: &str, cert: Cert, members: &[Cert], revoked: &[Revocation], ring_key: Option<&str>, addrs: &[String]) -> bool {
        let (old_ring, receiver_scope) = {
            let s = self.state.lock();
            let Some(old) = s.ring.as_ref() else { return false };
            if old.trusted(peer).is_none() {
                return false;
            }
            (old.clone(), old.me.scope)
        };
        if !verify_migration(&old_ring, from_ring, to_ring, issued_ms, sig_old_ring) {
            log::warn!("mesh: rejected forged ring migration from {}", peer.fmt_short());
            return false;
        }
        let now = now_ms();
        if !migration_time_ok(issued_ms, now) {
            log::warn!("mesh: rejected expired or future ring migration from {}", peer.fmt_short());
            return false;
        }
        let target = match Ring::received(to_ring, &self.key.public(), cert.clone(), members, revoked) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("mesh: rejected invalid migrated ring: {e}");
                return false;
            }
        };
        // A migration preserves each member's scope. A target certificate with
        // a different scope is malformed and must not downgrade an Owner or
        // grant a Guest a key.
        if target.me.scope != receiver_scope {
            return false;
        }
        // The first member that was not in Ring A is the Ring B entrypoint
        // that issued this migration invite. Keep its addresses under that
        // node id so an offline peer can dial the new ring immediately.
        let entrypoint = target
            .members
            .iter()
            .find(|member| !old_ring.members.iter().any(|old| old.node == member.node))
            .and_then(Cert::node_id)
            .unwrap_or(*peer);
        let target_key = if receiver_scope == MeshScope::Owner {
            let Some(raw) = ring_key else { return false };
            let Some(key) = keys::decode_ring_key(raw, &target.public) else { return false };
            Some(key)
        } else {
            None
        };
        let migration = RingMigration {
            from_ring: from_ring.to_owned(),
            to_ring: to_ring.to_owned(),
            issued_ms,
            expires_ms: issued_ms.saturating_add(crate::ring::MIGRATION_TTL_MS),
            old_members: old_ring.members.clone(),
            old_revoked: old_ring.revoked.clone(),
            sig_old_ring: sig_old_ring.to_owned(),
            to_addrs: addrs.to_vec(),
        };
        let grant = crate::pair::Grant {
            ring: to_ring.to_owned(),
            cert,
            members: members.to_vec(),
            revoked: revoked.to_vec(),
            // Guests never receive K_B, even if a forged frame includes one.
            ring_key: target_key.as_ref().map(|key| hex(&key.to_bytes())),
        };
        if let Err(e) = self.accept_grant_migrating(grant, migration, old_ring.public) {
            log::warn!("mesh: cannot persist migrated ring: {e:?}");
            return false;
        }
        self.state.lock().peers.entry(*peer).or_default().refused_away = false;
        let parsed: Vec<_> = addrs.iter().filter_map(|a| a.parse::<SocketAddr>().ok()).collect();
        self.remember_pair_addrs(&entrypoint, parsed.first().copied(), &parsed);
        // `accept_grant_migrating` already installed `s.migration`, refreshed
        // presence, bumped the ring revision, reannounced with `prev=<Ring A>`,
        // and woke the dial/sync loops.
        true
    }

    /// Takes a peer's news of the ring. Whether the link goes on (the peer
    /// still trusted, this device not forgotten).
    pub(super) fn ring_news(&self, peer: &PublicKey, certs: &[Cert], revoked: &[Revocation]) -> bool {
        let (ring_pub, changed, me_revoked, trusted, demoted) = {
            let mut s = self.state.lock();
            let (ring_pub, changed, me_revoked, me_is_owner, trusted, trusted_ids) = {
                let Some(r) = s.ring.as_mut() else { return false };
                let ring_pub = r.public;
                let changed = r.merge(certs, revoked);
                let me_revoked = r.me_revoked();
                let me_is_owner = r.me.scope == MeshScope::Owner;
                let trusted = r.trusted(peer).is_some();
                let trusted_ids: Vec<PublicKey> = if changed {
                    r.others().filter_map(Cert::node_id).collect()
                } else {
                    Vec::new()
                };
                (ring_pub, changed, me_revoked, me_is_owner, trusted, trusted_ids)
            };
            let mut demoted = false;
            if !me_revoked && !me_is_owner {
                if s.ring_key.is_some() || s.invite.is_some() {
                    s.ring_key = None;
                    s.invite = None;
                    demoted = true;
                }
                if demoted || changed {
                    keys::remove_ring_key(&self.paths);
                }
            }
            for id in trusted_ids {
                if let Some(p) = s.peers.get_mut(&id) {
                    p.refused_away = false;
                }
            }
            // News from the ring counts even when it cannot be written (a
            // revocation must not wait for the disk); the others tell it
            // again after a restart.
            if changed && let Err(e) = self.save_ring(&s) {
                log::error!("mesh: cannot write ring.json: {e}");
            }
            (ring_pub, changed, me_revoked, trusted, demoted)
        };
        if me_revoked {
            self.forgotten(ring_pub);
            return false;
        }
        if demoted {
            log::warn!("mesh: demoted to guest; removed local ring.key");
            self.sync_presence_holder(false);
        }
        if changed || demoted {
            self.bump_ring();
            self.sync_poke.notify_one();
            self.replica.poke.notify_one();
            self.dial_poke.notify_one();
            self.notify();
        }
        trusted
    }

    /// Accepts a soft-migrated `ring_key` sent in `Ctl::Ring` after `ring_news`
    /// succeeded, enforcing all Owner / sender / key-match / mode-0600 checks.
    pub(super) fn accept_migrated_ring_key(&self, peer: &PublicKey, raw: &str) -> bool {
        let accepted = {
            let mut s = self.state.lock();
            let Some(r) = s.ring.as_ref() else { return false };
            if r.me.scope != MeshScope::Owner || r.me_revoked() {
                return false;
            }
            if !r.trusted(peer).is_some_and(|c| c.scope == MeshScope::Owner) {
                return false;
            }
            if s.ring_key.is_some() {
                return false;
            }
            let Some(rk) = keys::decode_ring_key(raw, &r.public) else {
                log::warn!("mesh: rejected invalid ring key from {}", peer.fmt_short());
                return false;
            };
            if let Err(e) = keys::write_ring_key(&self.paths, &rk) {
                log::error!("mesh: cannot write ring.key: {e}");
                return false;
            }
            s.ring_key = Some(rk);
            true
        };
        if accepted {
            log::info!("mesh: received ring key from owner peer {}", peer.fmt_short());
            self.sync_presence_holder(true);
            self.notify();
        }
        accepted
    }

    /// Processes an incoming `Ctl::Ring`: merges `certs` and `revoked` FIRST,
    /// then accepts an optional soft-migration `ring_key` if all guards pass.
    pub(super) fn handle_ring_msg(
        &self,
        peer: &PublicKey,
        certs: &[Cert],
        revoked: &[Revocation],
        ring_key: Option<&str>,
    ) -> bool {
        if !self.ring_news(peer, certs, revoked) {
            return false;
        }
        if let Some(raw) = ring_key {
            self.accept_migrated_ring_key(peer, raw);
        }
        true
    }

    /// A peer's first message: the same ring, a member's certificate.
    pub(super) fn check_hello(&self, peer: &PublicKey, msg: Ctl) -> Result<PublicKey, Ctl> {
        let refuse = |reason: &str, revoked: Vec<Revocation>| Ctl::Refuse { reason: reason.to_owned(), revoked };
        let Ctl::Hello { ring, certs, revoked, presence } = msg else { return Err(refuse("protocol", Vec::new())) };
        let ring_pub = {
            let s = self.state.lock();
            let Some(r) = s.ring.as_ref() else { return Err(refuse("in no ring", Vec::new())) };
            if parse_id(&ring) != Some(r.public) {
                return Err(refuse("another ring", Vec::new()));
            }
            r.public
        };
        if !self.ring_news(peer, &certs, &revoked) {
            let revoked = self.state.lock().ring.as_ref().map(|r| r.revoked.clone()).unwrap_or_default();
            return Err(refuse("not a member", revoked));
        }
        self.learn_presence_addrs(peer, &presence);
        if !presence.guest_tokens.is_empty()
            && self.trusted_cert(peer).is_some_and(|c| c.scope == MeshScope::Owner)
        {
            self.rt.send(Command::ApiSyncGuestTokens(presence.guest_tokens.clone()));
        }
        {
            let mut s = self.state.lock();
            if !s.ring.as_ref().is_some_and(|r| r.public == ring_pub) {
                return Err(refuse("another ring", Vec::new()));
            }
            let p = s.peers.entry(*peer).or_default();
            p.presence = Some(presence);
            p.last_seen_ms = Some(now_ms());
        }
        self.replica.poke.notify_one();
        self.notify();
        Ok(ring_pub)
    }

    /// A refusal's revocations: this device may have been forgotten.
    pub(super) fn refused(&self, revoked: &[Revocation]) {
        let (ring_pub, changed, me_revoked) = {
            let mut s = self.state.lock();
            let Some(r) = s.ring.as_mut() else { return };
            let ring_pub = r.public;
            let changed = r.merge(&[], revoked);
            let me_revoked = r.me_revoked();
            if changed && let Err(e) = self.save_ring(&s) {
                log::error!("mesh: cannot write ring.json: {e}");
            }
            (ring_pub, changed, me_revoked)
        };
        if me_revoked {
            self.forgotten(ring_pub);
        } else if changed {
            self.bump_ring();
            self.notify();
        }
    }

    /// Evicts and closes any cached outgoing `ALPN_HTTP` connection to `peer`.
    pub(super) fn evict_http(&self, peer: &PublicKey) {
        let conn = self.http.lock().remove(peer);
        if let Some(conn) = conn {
            conn.close(VarInt::from_u32(0), b"link reset");
        }
    }

    /// A new link with `peer`: its number and replacement receiver, or `None`
    /// when the link there is the one to keep (the one dialled by the smaller
    /// id) or the ring changed.
    pub(super) fn register_link(
        &self,
        peer: &PublicKey,
        ring_pub: &PublicKey,
        outgoing: bool,
    ) -> Option<(u64, oneshot::Receiver<()>)> {
        let me = self.key.public();
        let preferred = |out: bool| if out { me < *peer } else { *peer < me };
        let mut s = self.state.lock();
        if !s.ring.as_ref().is_some_and(|r| r.public == *ring_pub && !r.me_revoked() && r.trusted(peer).is_some()) {
            return None;
        }
        s.next_link += 1;
        let n = s.next_link;
        let p = s.peers.entry(*peer).or_default();
        if let Some((_, existing_out, _)) = &p.link
            && preferred(*existing_out)
            && !preferred(outgoing)
        {
            return None;
        }
        let (tx, rx) = oneshot::channel();
        // Signal any superseded link explicitly with `Ok(())` so `leave_local_ring` /
        // `rotate_key` / `accept_grant` clearing `s.peers` (dropping `tx` with `Err`)
        // still lets `ring_rx.changed()` deliver `Ctl::Bye` / `leaving` first.
        let replaced = if let Some((_, _, old_tx)) = p.link.replace((n, outgoing, Some(tx))) {
            if let Some(old_tx) = old_tx {
                let _ = old_tx.send(());
            }
            true
        } else {
            false
        };
        p.dialing = false;
        p.fails = 0;
        p.retry_at = None;
        p.wanted_since = None;
        p.refused_away = false;
        p.last_seen_ms = Some(now_ms());
        drop(s);
        if replaced {
            self.evict_http(peer);
        }
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.notify();
        Some((n, rx))
    }

    pub(super) fn link_current(&self, peer: &PublicKey, n: u64) -> bool {
        self.state.lock().peers.get(peer).and_then(|p| p.link.as_ref()).is_some_and(|(m, _, _)| *m == n)
    }

    pub(super) fn link_ended(&self, peer: &PublicKey, n: u64) {
        let ended = {
            let mut s = self.state.lock();
            match s.peers.get_mut(peer) {
                Some(p) if p.link.as_ref().is_some_and(|(m, _, _)| *m == n) => {
                    p.link = None;
                    true
                }
                _ => false,
            }
        };
        if ended {
            self.evict_http(peer);
            log::info!("mesh: {} disconnected", peer.fmt_short());
            self.dial_poke.notify_one();
            self.replica.poke.notify_one();
            self.notify();
        }
    }

    pub(super) fn peer_presence(&self, peer: &PublicKey, presence: Presence) {
        self.learn_presence_addrs(peer, &presence);
        if !presence.guest_tokens.is_empty()
            && self.trusted_cert(peer).is_some_and(|c| c.scope == MeshScope::Owner)
        {
            self.rt.send(Command::ApiSyncGuestTokens(presence.guest_tokens.clone()));
        }
        let (changed, sync_changed) = {
            let mut s = self.state.lock();
            let p = s.peers.entry(*peer).or_default();
            let prev_rev = p.presence.as_ref().and_then(|old| old.sync_rev);
            let sync_changed = presence.sync_rev.is_some_and(|rev| prev_rev != Some(rev));
            let changed = p.presence.as_ref().is_none_or(|old| presence::differs(old, &presence));
            p.presence = Some(presence);
            (changed, sync_changed)
        };
        if sync_changed {
            self.sync_poke.notify_one();
        }
        if changed {
            self.replica.poke.notify_one();
            self.notify();
        }
    }

    pub(super) fn peer_heard(&self, peer: &PublicKey) {
        if let Some(p) = self.state.lock().peers.get_mut(peer) {
            p.last_seen_ms = Some(now_ms());
        }
    }

    pub(super) fn dial_failed(&self, peer: &PublicKey) {
        let relaxed = self.is_relaxed();
        let cap = if relaxed { BACKOFF_RELAXED_MAX } else { BACKOFF_MAX };
        let mut s = self.state.lock();
        let p = s.peers.entry(*peer).or_default();
        p.dialing = false;
        p.fails = p.fails.saturating_add(1);
        let wait = Duration::from_secs(1u64 << p.fails.min(9)).min(cap);
        p.retry_at = Some(Instant::now() + wait);
    }

    /// The paired devices to dial now (each marked as being dialled).
    pub(super) fn to_dial(&self) -> Vec<(PublicKey, Vec<SocketAddr>)> {
        let me = self.key.public();
        let now = Instant::now();
        let (my_tag, members): (String, Vec<PublicKey>) = {
            let s = self.state.lock();
            let Some(r) = s.ring.as_ref() else { return Vec::new() };
            (r.tag(), r.others().filter_map(Cert::node_id).collect())
        };
        let mut out = Vec::new();
        for id in members {
            let Some(addrs) = self.addrs_of(&id) else { continue };
            let mut s = self.state.lock();
            let mdns_other_ring = s.table.by_id(&id).is_some_and(|x| {
                x.txt.ring.as_deref() != Some(my_tag.as_str())
                    && x.txt.prev.as_deref() != Some(my_tag.as_str())
            });
            let p = s.peers.entry(id).or_default();
            if p.link.is_some() || p.dialing || p.refused_away || mdns_other_ring {
                p.wanted_since = None;
                continue;
            }
            if p.retry_at.is_some_and(|t| now < t) {
                continue;
            }
            let since = *p.wanted_since.get_or_insert(now);
            if !(me < id || now.saturating_duration_since(since) >= TIE_WAIT) {
                continue;
            }
            p.dialing = true;
            out.push((id, addrs));
        }
        out
    }

    pub(super) async fn dial(self: Arc<Self>, node: Arc<Node>, id: PublicKey, addrs: Vec<SocketAddr>) {
        let opened: Result<(Connection, PublicKey, SendStream, RecvStream), DialErr> = async {
            let conn = connect(&node.ep, id, &addrs, ALPN_CTL).await.map_err(DialErr::Other)?;
            let (mut send, mut recv) = conn.open_bi().await.map_err(|e| DialErr::Other(e.to_string()))?;
            let hello = self.hello(&id).ok_or_else(|| DialErr::Other("in no ring".to_owned()))?;
            if !write_ctl(&mut send, &hello).await {
                return Err(DialErr::Other("write hello timed out".to_owned()));
            }
            let reply: Ctl = match tokio::time::timeout(HANDSHAKE, read_frame(&mut recv)).await {
                Ok(r) => r.map_err(|e| DialErr::Other(e.to_string()))?,
                Err(_) => return Err(DialErr::Other("timed out".to_owned())),
            };
            let ring_pub = match reply {
                Ctl::MigrateRing { from_ring, to_ring, issued_ms, sig_old_ring, cert, members, revoked, ring_key, addrs } => {
                    if self.accept_migration(&id, &from_ring, &to_ring, issued_ms, &sig_old_ring, cert, &members, &revoked, ring_key.as_deref(), &addrs) {
                        conn.close(VarInt::from_u32(0), b"migrated");
                        return Err(DialErr::RefusedAway("migrated".to_owned()));
                    }
                    return Err(DialErr::Other("invalid migration".to_owned()));
                }
                Ctl::Refuse { reason, revoked } => {
                    self.refused(&revoked);
                    conn.close(VarInt::from_u32(0), b"refused");
                    if reason == "in no ring" || reason == "another ring" {
                        return Err(DialErr::RefusedAway(reason));
                    }
                    return Err(DialErr::Other(format!("refused: {reason}")));
                }
                hello @ Ctl::Hello { .. } => match self.check_hello(&id, hello) {
                    Ok(pub_key) => pub_key,
                    Err(_) => {
                        conn.close(VarInt::from_u32(0), b"refused");
                        return Err(DialErr::Other("not a member".to_owned()));
                    }
                },
                _ => return Err(DialErr::Other("protocol".to_owned())),
            };
            Ok((conn, ring_pub, send, recv))
        }
        .await;
        match opened {
            Ok((conn, ring_pub, send, recv)) => {
                let actual = connected_remote_addr(&conn).or_else(|| (addrs.len() == 1).then(|| addrs[0]));
                self.remember_addr(&id, actual);
                self.run_link(node, conn, id, ring_pub, send, recv, true).await;
            }
            Err(DialErr::RefusedAway(reason)) => {
                log::info!("mesh: {} refused link ({reason}); pausing reconnect until discovery updates", id.fmt_short());
                let mut s = self.state.lock();
                let p = s.peers.entry(id).or_default();
                p.dialing = false;
                p.refused_away = reason != "migrated";
                p.retry_at = None;
                p.fails = 0;
                p.wanted_since = None;
                if reason == "migrated" {
                    p.wanted_since = Instant::now().checked_sub(TIE_WAIT);
                }
                drop(s);
                if reason == "migrated" {
                    self.dial_poke.notify_one();
                }
            }
            Err(DialErr::Other(e)) => {
                log::debug!("mesh: dialling {} failed: {e}", id.fmt_short());
                self.dial_failed(&id);
            }
        }
    }

    pub(super) async fn accept_link(
        self: Arc<Self>,
        node: Arc<Node>,
        conn: Connection,
        peer: PublicKey,
        permit: OwnedSemaphorePermit,
        ip_guard: Option<HandshakeIpGuard>,
        from: Option<SocketAddr>,
    ) {
        let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(HANDSHAKE, conn.accept_bi()).await else {
            conn.close(VarInt::from_u32(0), b"timeout");
            return;
        };
        let hello: Ctl = match tokio::time::timeout(HANDSHAKE, read_frame(&mut recv)).await {
            Ok(Ok(h)) => h,
            _ => {
                conn.close(VarInt::from_u32(0), b"protocol");
                return;
            }
        };
        let hello_ring = match &hello {
            Ctl::Hello { ring, .. } => Some(ring.clone()),
            _ => None,
        };
        let ring_pub = match self.check_hello(&peer, hello) {
            Ok(pub_key) => pub_key,
            Err(refusal) => {
                if matches!(&refusal, Ctl::Refuse { reason, .. } if reason == "another ring")
                    && let Some(ring) = hello_ring.as_deref()
                    && let Some(frame) = self.migration_reply_for(&peer, ring)
                {
                    let _ = write_ctl(&mut send, &frame).await;
                    wind_down(&conn, &mut send, &mut recv).await;
                    return;
                }
                let _ = write_ctl(&mut send, &refusal).await;
                wind_down(&conn, &mut send, &mut recv).await;
                return;
            }
        };
        self.remember_addr(&peer, from);
        let Some(mine) = self.hello(&peer) else { return };
        if !write_ctl(&mut send, &mine).await {
            return;
        }
        drop((permit, ip_guard));
        self.run_link(node, conn, peer, ring_pub, send, recv, false).await;
    }

    pub(super) async fn run_link(
        self: Arc<Self>,
        node: Arc<Node>,
        conn: Connection,
        peer: PublicKey,
        ring_pub: PublicKey,
        mut send: SendStream,
        mut recv: RecvStream,
        outgoing: bool,
    ) {
        // Subscribe before registration so even an immediate rotation wakes this link.
        let mut ring_rx = self.ring_rev.subscribe();
        let mut rk_req_rx = self.ring_key_req.subscribe();
        let Some((n, mut replaced_rx)) = self.register_link(&peer, &ring_pub, outgoing) else {
            conn.close(VarInt::from_u32(0), b"duplicate");
            return;
        };
        log::info!("mesh: connected to {}", peer.fmt_short());
        let (tx, mut rx) = mpsc::channel::<Ctl>(16);
        let reader = tokio::spawn(async move {
            while let Ok(f) = read_frame::<_, Ctl>(&mut recv).await {
                if tx.send(f).await.is_err() {
                    break;
                }
            }
        });
        let mut pres = self.presence.subscribe();
        let mut stop = node.stop.subscribe();
        let mut peer_ctl_ext = self.peer_supports_ctl_ext(&peer);
        let mut peer_ver = self.peer_version(&peer);
        let mut peer_rk_capable = peer_ctl_ext || supports_ring_key(&peer_ver);
        let mut peer_was_owner = self.trusted_cert(&peer).is_some_and(|c| c.scope == MeshScope::Owner);
        let mut sent_ring_key = false;
        let mut bounce_redial = false;
        let mut replaced_closed = false;
        let mut open = if self.needs_ring_key(&peer) {
            self.push_key_if_needed(&peer, &ring_pub, &mut send, &mut sent_ring_key).await
        } else {
            self.request_key_if_needed(&peer, peer_ctl_ext, &mut send).await
        };
        let mut beat_every = heartbeat_for_version(&peer_ver);
        let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + beat_every, beat_every);
        beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut heard = Instant::now();
        while open {
            tokio::select! {
                r = &mut replaced_rx, if !replaced_closed => {
                    if r.is_ok() {
                        break;
                    }
                    replaced_closed = true;
                }
                f = rx.recv() => {
                    let Some(f) = f else { break };
                    heard = Instant::now();
                    self.peer_heard(&peer);
                    match f {
                        Ctl::Presence { presence } => {
                            if presence.leaving {
                                log::info!("mesh: {} left cleanly", peer.fmt_short());
                                if let Some(p) = self.state.lock().peers.get_mut(&peer) {
                                    p.refused_away = true;
                                }
                                break;
                            }
                            peer_ctl_ext = presence.ctl_ext;
                            let now_rk_capable = peer_supports_ring_key(&presence);
                            if !peer_rk_capable && now_rk_capable {
                                sent_ring_key = false;
                            }
                            peer_rk_capable = now_rk_capable;
                            if peer_ver != presence.version {
                                peer_ver.clone_from(&presence.version);
                            }
                            let peer_is_holder = presence.holder;
                            let want_beat = heartbeat_for_version(&presence.version);
                            if want_beat != beat_every {
                                beat_every = want_beat;
                                beat = tokio::time::interval_at(tokio::time::Instant::now() + beat_every, beat_every);
                                beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                            }
                            self.peer_presence(&peer, presence);
                            if peer_is_holder {
                                sent_ring_key = false;
                                open = self.request_key_if_needed(&peer, peer_ctl_ext, &mut send).await;
                            } else {
                                open = self.push_key_if_needed(&peer, &ring_pub, &mut send, &mut sent_ring_key).await;
                            }
                        }
                        Ctl::RequestRingKey => {
                            sent_ring_key = false;
                            open = self.push_key_if_needed(&peer, &ring_pub, &mut send, &mut sent_ring_key).await;
                        }
                        Ctl::Bye => {
                            log::info!("mesh: {} left cleanly", peer.fmt_short());
                            if let Some(p) = self.state.lock().peers.get_mut(&peer) {
                                p.refused_away = true;
                            }
                            break;
                        }
                        Ctl::Unknown => {}
                        Ctl::Ring { certs, revoked, ring_key } => {
                            let had_key = ring_key.is_some();
                            if !self.handle_ring_msg(&peer, &certs, &revoked, ring_key.as_deref()) {
                                break;
                            }
                            if had_key && self.awaiting_ring_key() && !peer_ctl_ext {
                                // Writing ring.key failed transiently against a 0.2.5 holder whose
                                // `sent_ring_key` is now stuck true; bounce to let it resend cleanly.
                                bounce_redial = true;
                                break;
                            }
                        }
                        Ctl::MigrateRing { from_ring, to_ring, issued_ms, sig_old_ring, cert, members, revoked, ring_key, addrs } => {
                            let _ = self.accept_migration(&peer, &from_ring, &to_ring, issued_ms, &sig_old_ring, cert, &members, &revoked, ring_key.as_deref(), &addrs);
                            break;
                        }
                        Ctl::Hello { .. } | Ctl::Refuse { .. } => {}
                    }
                }
                r = rk_req_rx.changed() => {
                    if r.is_err() {
                        break;
                    }
                    rk_req_rx.borrow_and_update();
                    if self.should_request_ring_key(&peer) {
                        if peer_ctl_ext {
                            open = write_ctl(&mut send, &Ctl::RequestRingKey).await;
                        } else {
                            // 0.2.5 holders latch `sent_ring_key = true` per link and do not
                            // understand `Ctl::RequestRingKey`. Bounce the link and redial
                            // immediately so the 0.2.5 holder resets `sent_ring_key = false`
                            // and pushes `ring.key` right after `Hello`.
                            log::info!("mesh: bouncing link to legacy holder {} to re-sync ring key", peer.fmt_short());
                            bounce_redial = true;
                            break;
                        }
                    }
                }
                r = pres.changed() => {
                    if r.is_err() {
                        break;
                    }
                    let p = self.presence_for(&peer, pres.borrow_and_update().clone());
                    if !write_ctl(&mut send, &Ctl::Presence { presence: p }).await {
                        break;
                    }
                    // Transitive relay: if this device just acquired ring.key, push to awaiting Owners.
                    if !sent_ring_key && self.needs_ring_key(&peer) {
                        open = self.push_key_if_needed(&peer, &ring_pub, &mut send, &mut sent_ring_key).await;
                    }
                }
                r = ring_rx.changed() => {
                    if r.is_err() {
                        break;
                    }
                    ring_rx.borrow_and_update();
                    let Some(msg) = self.ring_msg_for(&peer, &ring_pub, !sent_ring_key) else {
                        if peer_ctl_ext
                            && let Some(frame) = self.migration_frame_for(&peer, &ring_pub)
                        {
                            let _ = write_ctl(&mut send, &frame).await;
                        }
                        self.goodbye(&conn, &mut send, &peer, peer_ctl_ext).await;
                        break;
                    };
                    if !write_ctl(&mut send, &msg).await {
                        break;
                    }
                    let peer_is_owner = self.trusted_cert(&peer).is_some_and(|c| c.scope == MeshScope::Owner);
                    if matches!(&msg, Ctl::Ring { ring_key: Some(_), .. }) {
                        sent_ring_key = true;
                    } else if !peer_is_owner {
                        sent_ring_key = false;
                    }
                    if !peer_was_owner && peer_is_owner {
                        // Peer was just promoted from Guest to Owner: immediately push full
                        // unfiltered Owner presence (assign/pause/peer_addrs/sync_rev/guest_tokens).
                        let p = self.presence_for(&peer, self.presence.borrow().clone());
                        if !write_ctl(&mut send, &Ctl::Presence { presence: p }).await {
                            break;
                        }
                    }
                    peer_was_owner = peer_is_owner;
                    if self.trusted_cert(&peer).is_none() {
                        // Forgotten: it hears of its revocation first.
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        break;
                    }
                }
                _ = beat.tick() => {
                    if heard.elapsed() > OFFLINE_AFTER {
                        log::info!("mesh: {} went quiet", peer.fmt_short());
                        break;
                    }
                    if !self.link_current(&peer, n) {
                        break;
                    }
                    let p = self.presence_for(&peer, self.presence.borrow().clone());
                    if !write_ctl(&mut send, &Ctl::Presence { presence: p }).await {
                        break;
                    }
                }
                _ = stop.changed() => break,
            }
        }
        reader.abort();
        conn.close(VarInt::from_u32(0), b"bye");
        self.link_ended(&peer, n);
        if bounce_redial {
            {
                let mut s = self.state.lock();
                let p = s.peers.entry(peer).or_default();
                p.retry_at = None;
                p.fails = 0;
                p.refused_away = false;
                p.wanted_since = Instant::now().checked_sub(TIE_WAIT);
            }
            self.dial_poke.notify_one();
        }
    }

    // ------------------------------------------------------------ incoming

    /// An incoming connection, set up; `permit` is its place among those
    /// being set up, held until its handshake is done.
    /// `from`: the address it came from (kept for a ring member as where
    /// it can be dialled).
    pub(super) async fn incoming(
        self: Arc<Self>,
        node: Arc<Node>,
        conn: Connection,
        permit: OwnedSemaphorePermit,
        ip_guard: Option<HandshakeIpGuard>,
        from: Option<SocketAddr>,
    ) {
        let peer = conn.remote_id();
        let alpn = conn.alpn().to_vec();
        if alpn == ALPN_PAIR {
            // Release the shared handshake permits immediately so unauthenticated
            // pairing traffic can never starve `ALPN_CTL` or `ALPN_HTTP`.
            drop((permit, ip_guard));
            self.clone().serve_pair(conn, peer).await;
            self.remember_addr(&peer, from);
        } else if alpn == ALPN_CTL {
            self.accept_link(node, conn, peer, permit, ip_guard, from).await;
        } else if alpn == ALPN_HTTP {
            self.remember_addr(&peer, from);
            self.serve_http(conn, peer, permit, ip_guard).await;
        } else {
            conn.close(VarInt::from_u32(1), b"alpn");
        }
    }

    pub(super) async fn serve_pair(self: Arc<Self>, conn: Connection, peer: PublicKey) {
        if !self.state.lock().accepts_incoming_pair(now_ms()) {
            conn.close(VarInt::from_u32(4), b"not pairing");
            return;
        }
        let Ok(_pair_permit) = self.pair_sem.clone().try_acquire_owned() else {
            log::debug!("mesh: pairing semaphore saturated; turning away {}", peer.fmt_short());
            conn.close(VarInt::from_u32(4), b"pair busy");
            return;
        };
        if !self.pair_peers.lock().insert(peer) {
            log::debug!("mesh: peer {} already has a pairing session in flight", peer.fmt_short());
            conn.close(VarInt::from_u32(4), b"pair peer busy");
            return;
        }
        let _peer_guard = PairPeerGuard { sh: self.clone(), peer };
        let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(PAIR_FIRST_MSG, conn.accept_bi()).await else {
            conn.close(VarInt::from_u32(1), b"timeout");
            return;
        };
        let me = self.me();
        let pair_gen = self.state.lock().pairing_gen;
        let host = HostRef(self.clone());
        let out = match tokio::time::timeout(PAIR_TIMEOUT, pair::serve(&mut recv, &mut send, &me, &peer, &host)).await {
            Ok(r) => r,
            Err(_) => Err(PairError::Io("timed out".to_owned())),
        };
        if out.is_ok() {
            wind_down_with(&conn, &mut send, &mut recv, 0, b"done").await;
        } else {
            wind_down_with(&conn, &mut send, &mut recv, 1, b"pair failed").await;
        }
        match out {
            Ok(Served::Admitted { node, name, .. }) => {
                log::info!("mesh: {name} paired with a ticket");
                self.finish_incoming_pairing(pair_gen, node.to_string());
            }
            Ok(Served::Joined { holder, holder_name }) => {
                log::info!("mesh: joined the ring of {holder_name}");
                self.finish_incoming_pairing(pair_gen, holder.to_string());
            }
            Err(e) => log::info!("mesh: a pairing from {} failed: {e}", peer.fmt_short()),
        }
    }

    pub(super) async fn serve_http(
        self: Arc<Self>,
        conn: Connection,
        peer: PublicKey,
        permit: OwnedSemaphorePermit,
        ip_guard: Option<HandshakeIpGuard>,
    ) {
        let Some(api) = self.api.clone() else {
            conn.close(VarInt::from_u32(2), b"no api");
            return;
        };
        let Some(first) = self.trusted_cert(&peer) else {
            conn.close(VarInt::from_u32(3), b"not a member");
            return;
        };
        drop((permit, ip_guard));
        let Some(n) = self.track_http(&peer, &conn, first.scope) else {
            log::debug!("mesh: too many HTTP tunnel connections from {}", peer.fmt_short());
            conn.close(VarInt::from_u32(4), b"too many http conns");
            return;
        };
        let slots = self.stream_slots(&peer, first.scope);
        loop {
            // A place among the device's running requests first: past
            // [`MAX_STREAMS`] its next stream waits (QUIC holds it back).
            let Ok(slot) = slots.clone().acquire_owned().await else { break };
            let Ok((send, recv)) = conn.accept_bi().await else { break };
            // The ring is asked at each request, not once per connection: a
            // device forgotten or made a guest since gets no more than the
            // ring allows now.
            let Some(cert) = self.trusted_cert(&peer) else {
                conn.close(VarInt::from_u32(3), b"not a member");
                break;
            };
            let api = api.clone();
            tokio::spawn(async move {
                tunnel::serve(recv, send, api, tunnel::caller_of(&cert)).await;
                drop(slot);
            });
        }
        self.untrack_http(n);
    }

    // ------------------------------------------------------------ tunnel

    pub(super) async fn http_conn(&self, node: &Node, id: PublicKey) -> Result<Connection, MeshError> {
        let cached = self.http.lock().get(&id).cloned();
        if let Some(c) = cached
            && c.close_reason().is_none()
        {
            return Ok(c);
        }
        let addrs = self.addrs_of(&id).ok_or_else(|| MeshError::Unreachable("no address".to_owned()))?;
        let c = connect(&node.ep, id, &addrs, ALPN_HTTP).await.map_err(MeshError::Unreachable)?;
        self.http.lock().insert(id, c.clone());
        Ok(c)
    }

    pub(crate) async fn request(self: &Arc<Self>, node_id: &str, req: http::Request<Body>) -> Result<http::Response<Body>, MeshError> {
        let id = parse_id(node_id).ok_or(MeshError::NotPaired)?;
        if self.trusted_cert(&id).is_none() {
            return Err(MeshError::NotPaired);
        }
        let node = self.node.lock().clone().ok_or(MeshError::Stopped)?;
        let conn = self.http_conn(&node, id).await?;
        let (send, recv) = match conn.open_bi().await {
            Ok(s) => s,
            Err(_) => {
                // The kept connection had gone: once more with a new one.
                self.http.lock().remove(&id);
                let conn = self.http_conn(&node, id).await?;
                conn.open_bi().await.map_err(|e| MeshError::Unreachable(e.to_string()))?
            }
        };
        tunnel::request(recv, send, req).await.map_err(MeshError::Http)
    }
}

pub(super) async fn accept_loop(sh: Arc<Shared>, node: Arc<Node>) {
    let mut stop = node.stop.subscribe();
    let setting_up = Arc::new(Semaphore::new(MAX_HANDSHAKES));
    loop {
        let incoming = tokio::select! {
            i = node.ep.accept() => i,
            _ = stop.changed() => break,
        };
        let Some(incoming) = incoming else { break };
        // Too many half-open connections (a flood from the network): this
        // one is turned away (dropped unanswered) instead of waiting.
        let Ok(permit) = setting_up.clone().try_acquire_owned() else {
            log::debug!("mesh: too many connections being set up; one turned away");
            drop(incoming);
            continue;
        };
        let from = match incoming.remote_addr() {
            IncomingAddr::Ip(a) => Some(a),
            _ => None,
        };
        let ip_guard = match from {
            Some(addr) => match try_acquire_handshake_ip(&sh, addr.ip()) {
                Some(g) => Some(g),
                None => {
                    log::debug!("mesh: per-IP handshake cap reached for {}; turning away", addr.ip());
                    drop(permit);
                    drop(incoming);
                    continue;
                }
            },
            None => None,
        };
        let (sh, node) = (sh.clone(), node.clone());
        tokio::spawn(async move {
            match tokio::time::timeout(HANDSHAKE, incoming).await {
                Ok(Ok(conn)) => {
                    sh.incoming(node, conn, permit, ip_guard, from).await;
                }
                Ok(Err(e)) => log::debug!("mesh: an incoming connection failed: {e}"),
                Err(_) => log::debug!("mesh: an incoming connection timed out"),
            }
        });
    }
}

pub(super) fn dial_bounds(relaxed: bool) -> (Duration, Duration) {
    if relaxed {
        (DIAL_RELAXED, DIAL_RELAXED_MAX)
    } else {
        (DIAL_EVERY, DIAL_IDLE_MAX)
    }
}

pub(super) async fn dial_loop(sh: Arc<Shared>, node: Arc<Node>) {
    let mut stop = node.stop.subscribe();
    let mut wait = dial_bounds(sh.is_relaxed()).0;
    let mut first = true;
    loop {
        if !first {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = sh.dial_poke.notified() => {
                    wait = dial_bounds(sh.is_relaxed()).0;
                }
                _ = stop.changed() => break,
            }
        } else {
            first = false;
            if *stop.borrow() {
                break;
            }
        }
        let relaxed = sh.is_relaxed();
        let to_dial = sh.to_dial();
        let dialed = !to_dial.is_empty();
        for (id, addrs) in to_dial {
            tokio::spawn(sh.clone().dial(node.clone(), id, addrs));
        }
        // Entries not heard of for a while: asked whether they still exist
        // (skipped while backgrounded or metered to avoid multicast radio wakeups).
        if !relaxed {
            let stale = sh.state.lock().table.to_verify(Instant::now());
            if let Some(d) = &node.mdns {
                for full in stale {
                    let _ = d.verify(full, Duration::from_secs(3));
                }
            }
        }
        let (base_wait, max_wait) = dial_bounds(relaxed);
        let offline_idle = {
            let s = sh.state.lock();
            let offline_members = s.ring.as_ref().is_some_and(|r| {
                r.others()
                    .filter_map(Cert::node_id)
                    .any(|id| s.peers.get(&id).is_none_or(|p| p.link.is_none()))
            });
            !dialed && (s.subnets.is_empty() || !offline_members) && s.table.by_name.is_empty()
        };
        if offline_idle || (relaxed && !dialed) {
            wait = wait.max(base_wait).saturating_mul(2).min(max_wait);
        } else {
            wait = base_wait;
        }
    }
}

pub(super) async fn browse_loop(sh: Arc<Shared>, node: Arc<Node>, rx: mdns_sd::Receiver<ServiceEvent>) {
    let mut stop = node.stop.subscribe();
    let me = sh.key.public();
    loop {
        let ev = tokio::select! {
            e = rx.recv_async() => e,
            _ = stop.changed() => break,
        };
        let Ok(ev) = ev else { break };
        let change = {
            let mut s = sh.state.lock();
            let c = discovery::apply(&mut s.table, ev, &me);
            if c == Change::Changed
                && let Some(my_tag) = s.ring.as_ref().map(Ring::tag)
            {
                let matching: Vec<PublicKey> = s
                    .table
                    .by_name
                    .values()
                    .filter(|x| x.txt.ring.as_deref() == Some(my_tag.as_str()))
                    .map(|x| x.txt.id)
                    .collect();
                for id in matching {
                    if let Some(p) = s.peers.get_mut(&id) {
                        p.refused_away = false;
                    }
                }
            }
            c
        };
        if change == Change::Changed {
            sh.dial_poke.notify_one();
            sh.notify();
        }
    }
}

/// Parses a `major.minor.patch` prefix (ignoring an optional leading `v` and
/// any `-pre` / `+build` suffix).
fn parse_semver_triple(version: &str) -> Option<(u32, u32, u32)> {
    let core = version.trim().strip_prefix('v').unwrap_or(version.trim());
    let core = core.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next()?.parse::<u32>().ok()?;
    let patch = parts.next()?.parse::<u32>().ok()?;
    Some((major, minor, patch))
}

/// Returns [`LEGACY_HEARTBEAT`] (5 s) for peers older than `0.2.4` (whose
/// `OFFLINE_AFTER` is still 15 s) or unknown versions, and [`HEARTBEAT`] (25 s)
/// for `0.2.4+` peers.
pub(super) fn heartbeat_for_version(version: &str) -> Duration {
    match parse_semver_triple(version) {
        Some(v) if v >= (0, 2, 4) => HEARTBEAT,
        _ => LEGACY_HEARTBEAT,
    }
}

#[cfg(test)]
mod heartbeat_tests {
    use super::*;

    #[test]
    fn control_extensions_are_forward_compatible() {
        for (frame, expected) in [(Ctl::RequestRingKey, "request_ring_key"), (Ctl::Bye, "bye")] {
            let value = serde_json::to_value(&frame).unwrap();
            assert_eq!(value["t"], expected);
            let back: Ctl = serde_json::from_value(value).unwrap();
            assert_eq!(std::mem::discriminant(&frame), std::mem::discriminant(&back));
        }
        let future: Ctl = serde_json::from_str(r#"{"t":"future_msg","x":1}"#).unwrap();
        assert!(matches!(future, Ctl::Unknown));
    }

    #[test]
    fn ring_keys_require_version_025_or_newer() {
        for v in ["", "bad", "0.2.3", "0.2.4", "0.2"] {
            assert!(!supports_ring_key(v), "{v}");
        }
        for v in ["0.2.5", "v0.2.5", "0.2.6-dev", "0.3.0", "1.0.0"] {
            assert!(supports_ring_key(v), "{v}");
        }
    }

    #[test]
    fn adaptive_heartbeat_keeps_legacy_peers_alive_and_relaxes_024_plus() {
        assert_eq!(heartbeat_for_version(""), LEGACY_HEARTBEAT);
        assert_eq!(heartbeat_for_version("0.2.3"), LEGACY_HEARTBEAT);
        assert_eq!(heartbeat_for_version("v0.2.3-rc1"), LEGACY_HEARTBEAT);
        assert_eq!(heartbeat_for_version("0.2.4"), HEARTBEAT);
        assert_eq!(heartbeat_for_version("0.2.4-dev"), HEARTBEAT);
        assert_eq!(heartbeat_for_version("0.3.0"), HEARTBEAT);
        assert_eq!(heartbeat_for_version("1.0.0"), HEARTBEAT);
    }

    #[test]
    fn migration_accepts_minor_forward_clock_skew_and_rejects_excessive_future_or_expired() {
        let now = 1_700_000_000_000i64;
        assert!(migration_time_ok(now, now));
        assert!(migration_time_ok(now + 15_000, now), "15 s forward NTP skew allowed");
        assert!(migration_time_ok(now + MAX_CLOCK_SKEW_MS, now));
        assert!(!migration_time_ok(now + MAX_CLOCK_SKEW_MS + 1, now), "past skew tolerance rejected");
        assert!(!migration_time_ok(now - crate::ring::MIGRATION_TTL_MS - 1, now), "expired rejected");
    }
}

