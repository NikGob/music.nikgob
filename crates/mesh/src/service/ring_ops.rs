//! Ring lifecycle mutations, crash-safe persistence, HTTP tunnel revocation,
//! and headless code/ticket files.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

use iroh::endpoint::{Connection, VarInt};
use iroh::{PublicKey, SecretKey};
use nikgob_core::i18n::mesh_in;
use nikgob_view::{MeshKind, MeshPairing, MeshScope};
use parking_lot::Mutex;
use tokio::sync::{Notify, Semaphore, watch};

use crate::discovery::Table;
use crate::keys::{self, MeshPaths};
use crate::pair::{self, Grant, PairError, Refusal};
use crate::presence::Presence;
use crate::ring::{Cert, Ring, RingError, RingMigration, clean_name, hex, parse_id};
use crate::ticket::{self, JoinTicket};
use crate::MeshContext;

use super::replica;
use super::state::*;

/// Commit the key first, using the same recovery file as rotation. Until
/// `ring.json` is replaced, a restart can still recover the old Owner key.
/// Never deletes an existing `ring.key.prev` before `ring.save` succeeds.
pub(super) fn persist_grant(
    paths: &MeshPaths,
    ring: &Ring,
    raw: Option<&str>,
    previous: Option<&SecretKey>,
) -> std::io::Result<Option<SecretKey>> {
    let next = if ring.me.scope == MeshScope::Owner {
        raw.and_then(|key| keys::decode_ring_key(key, &ring.public))
    } else {
        None
    };
    if let Some(old) = previous {
        keys::write_ring_key_backup(paths, old)?;
    }
    if let Some(key) = &next {
        keys::write_ring_key(paths, key)?;
    } else {
        keys::remove_ring_key(paths);
        if paths.ring_key().try_exists()? {
            return Err(std::io::Error::other("cannot remove previous ring.key"));
        }
    }
    if let Err(e) = ring.save(&paths.ring()) {
        if let Some(old) = previous {
            if let Err(err) = keys::write_ring_key(paths, old) {
                log::error!("mesh: cannot restore previous ring.key (backup kept): {err}");
                return Err(e);
            }
            keys::remove_ring_key_backup(paths);
        } else {
            keys::remove_ring_key(paths);
        }
        return Err(e);
    }
    keys::remove_ring_key_backup(paths);
    Ok(next)
}

/// Recovers the active `ring.key` matching `ring_pub`, checking `ring.key`
/// first and falling back to `ring.key.prev` after an interrupted switch/rotation.
pub(super) fn recover_ring_key(paths: &MeshPaths, ring_pub: &PublicKey) -> Option<SecretKey> {
    match keys::read_key(&paths.ring_key()) {
        Ok(Some(k)) if k.public() == *ring_pub => {
            keys::remove_ring_key_backup(paths);
            Some(k)
        }
        Ok(other) => match keys::read_key(&paths.ring_key_backup()) {
            Ok(Some(bak)) if bak.public() == *ring_pub => {
                log::warn!("mesh: recovering ring.key from interrupted rotation backup");
                match keys::write_ring_key(paths, &bak) {
                    Ok(()) => keys::remove_ring_key_backup(paths),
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
                Ok(Some(bak)) if bak.public() == *ring_pub => {
                    log::warn!("mesh: recovering ring.key from backup after read error");
                    if keys::write_ring_key(paths, &bak).is_ok() {
                        keys::remove_ring_key_backup(paths);
                    }
                    Some(bak)
                }
                _ => None,
            }
        }
    }
}

impl Shared {
    pub(crate) fn new(ctx: MeshContext) -> std::io::Result<Self> {
        let paths = MeshPaths::of(&ctx.data_dir);
        let key = keys::node_key(&paths)?;
        let me = key.public();
        let (ring, ring_loaded) = match Ring::load(&paths.ring(), &me) {
            Ok(r) => (r, true),
            Err(RingError::Revoked) => {
                log::warn!("mesh: this device was forgotten by its ring");
                let _ = keys::wipe_ring(&paths, false);
                (None, true)
            }
            Err(e) => {
                log::warn!("mesh: {e}; in no ring until paired again");
                (None, false)
            }
        };
        let ring_key = match &ring {
            Some(r) if r.me.scope != MeshScope::Owner => {
                keys::remove_ring_key(&paths);
                keys::remove_ring_key_backup(&paths);
                None
            }
            Some(r) => recover_ring_key(&paths, &r.public),
            None => None,
        };
        if ring.is_some() {
            log::info!("mesh: in a ring{}", if ring_key.is_some() { " (its holder)" } else { "" });
        }
        let migration = match &ring {
            Some(r) => RingMigration::load(&paths.migration(), &r.public, now_ms()).unwrap_or_else(|e| {
                log::warn!("mesh: migration.json: {e}");
                None
            }),
            None => None,
        };
        let name = clean_name(&ctx.device_name);
        let state = State {
            name: if name.is_empty() { crate::default_name() } else { name.clone() },
            kind: ctx.kind,
            ring,
            ring_key,
            ring_loaded,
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
            migration,
            invite: None,
            code: None,
            code_backoff: CodeBackoff::default(),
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
            net_poke: Notify::new(),
            ring_rev: watch::channel(0).0,
            ring_key_req: watch::channel(0).0,
            presence: watch::channel(Presence { ctl_ext: true, ..Presence::default() }).0,
            node: Mutex::new(None),
            http: Mutex::new(HashMap::new()),
            http_in: Mutex::new((0, Vec::new())),
            streams: Mutex::new(HashMap::new()),
            pair_sem: Arc::new(Semaphore::new(MAX_PAIR_CONNS)),
            pair_peers: Mutex::new(HashSet::new()),
            handshake_ips: Mutex::new(HashMap::new()),
            library: ctx.library,
            heads_at: AtomicU64::new(u64::MAX),
            refreshing_heads: tokio::sync::Mutex::new(()),
            backgrounded: AtomicBool::new(false),
            replica,
            copies: Mutex::new(HashMap::new()),
        })
    }

    /// The ring changed: the links tell the others, and the tunnel
    /// connections of devices it no longer trusts as before are closed.
    pub(super) fn bump_ring(&self) {
        self.ring_rev.send_modify(|n| *n = n.wrapping_add(1));
        self.recheck_http();
    }

    /// Closes the incoming tunnel connections of devices forgotten, or made
    /// guests since the connection opened (their running requests end too).
    pub(super) fn recheck_http(&self) {
        let peers: Vec<PublicKey> = self.http_in.lock().1.iter().map(|h| h.peer).collect();
        if peers.is_empty() {
            return;
        }
        let now: HashMap<PublicKey, Option<MeshScope>> = {
            let s = self.state.lock();
            peers
                .iter()
                .map(|p| (*p, s.ring.as_ref().and_then(|r| r.trusted(p)).map(|c| c.scope)))
                .collect()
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

    pub(super) fn track_http(&self, peer: &PublicKey, conn: &Connection, scope: MeshScope) -> Option<u64> {
        let mut g = self.http_in.lock();
        let cap = if scope == MeshScope::Owner {
            MAX_HTTP_CONNS_PER_OWNER
        } else {
            MAX_HTTP_CONNS_PER_GUEST
        };
        let active = g.1.iter().filter(|h| &h.peer == peer).count();
        if active >= cap {
            return None;
        }
        g.0 += 1;
        let n = g.0;
        g.1.push(HttpIn { n, peer: *peer, conn: conn.clone(), scope });
        Some(n)
    }

    pub(super) fn untrack_http(&self, n: u64) {
        self.http_in.lock().1.retain(|h| h.n != n);
    }

    pub(super) fn stream_slots(&self, peer: &PublicKey, scope: MeshScope) -> Arc<Semaphore> {
        let limit = if scope == MeshScope::Owner { MAX_STREAMS } else { MAX_GUEST_STREAMS };
        let mut map = self.streams.lock();
        match map.entry(*peer) {
            std::collections::hash_map::Entry::Occupied(mut e) => {
                if e.get().0 != scope {
                    e.insert((scope, Arc::new(Semaphore::new(limit))));
                }
                e.get().1.clone()
            }
            std::collections::hash_map::Entry::Vacant(e) => e.insert((scope, Arc::new(Semaphore::new(limit)))).1.clone(),
        }
    }

    /// The code and Join-Me ticket files of a headless instance, as the state is.
    pub(super) fn write_code_file(&self) {
        if !self.headless {
            return;
        }
        let me = self.key.public();
        let (code, join_ticket) = {
            let s = self.state.lock();
            if s.running && !s.has_real_ring() {
                if let Some(c) = s.code.as_ref() {
                    let jt = s.port.and_then(|port| {
                        let addrs = s.ticket_addrs(port);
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
                    (Some(c.code.clone()), jt)
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            }
        };
        keys::write_code(&self.paths, code.as_deref());
        keys::write_join_ticket(&self.paths, join_ticket.as_deref());
    }

    /// Generates a new 6-digit code without logging its plaintext digits.
    pub(super) fn fresh_code(&self, s: &mut State) {
        s.code = pair::new_code().map(|code| Code {
            code,
            ticket_expires_ms: now_ms() + ticket::LIFETIME_MS,
            tries: 0,
            busy: false,
        });
        if self.headless && s.code.is_some() {
            log::info!("mesh: new pairing code ready (run `nikgobd pair-code` or `nikgobd join-ticket`)");
        }
    }

    /// Ensure a signing key before the first admission.
    pub(super) fn ensure_ring(&self, s: &mut State) -> Result<(), Refusal> {
        if s.ring_holder() {
            return Ok(());
        }
        if s.has_real_ring() {
            return Err(Refusal::NotHolder);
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
        s.ring_loaded = true;
        Ok(())
    }

    /// Writes the ring as it is now.
    pub(super) fn save_ring(&self, s: &State) -> std::io::Result<()> {
        match &s.ring {
            Some(r) => r.save(&self.paths.ring()),
            None => Ok(()),
        }
    }

    /// Signs `joiner`'s certificate (holder).
    pub(super) fn admit(&self, joiner: &PublicKey, name: &str, kind: MeshKind, invite: Option<&str>) -> Result<Grant, Refusal> {
        self.admit_peer(joiner, name, kind, invite, MeshScope::Owner)
    }

    pub(super) fn admit_with_scope(&self, joiner: &PublicKey, name: &str, kind: MeshKind, scope: MeshScope) -> Result<Grant, Refusal> {
        self.admit_peer(joiner, name, kind, None, scope)
    }

    pub(super) fn admit_peer(
        &self,
        joiner: &PublicKey,
        name: &str,
        kind: MeshKind,
        invite: Option<&str>,
        code_scope: MeshScope,
    ) -> Result<Grant, Refusal> {
        let (out, made) = {
            let mut s = self.state.lock();
            let was_real = s.has_real_ring();
            let held = s.ring_holder();
            let scope = if invite.is_some() { joiner_scope(invite, s.invite.as_ref()) } else { code_scope };
            let out = self.admit_locked(&mut s, joiner, name, kind, invite, scope);
            if out.is_ok()
                && let Some(p) = s.peers.get_mut(joiner)
            {
                p.refused_away = false;
                p.retry_at = None;
                p.fails = 0;
            }
            (out, (!was_real && s.has_real_ring()) || (!held && s.ring_holder()))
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

    pub(super) fn admit_locked(
        &self,
        s: &mut State,
        joiner: &PublicKey,
        name: &str,
        kind: MeshKind,
        invite: Option<&str>,
        scope: MeshScope,
    ) -> Result<Grant, Refusal> {
        if let Some(inv) = invite {
            // Checked again under the lock the grant is made under: an
            // exchange begun before the invite expired (or was spent) gets
            // nothing after.
            let live = s
                .invite
                .as_ref()
                .is_some_and(|i| hex(&i.id) == inv && i.tries < pair::TRIES && now_ms() < i.expires_ms);
            if !live {
                return Err(Refusal::NoInvite);
            }
        }
        let was_real = s.has_real_ring();
        self.ensure_ring(s)?;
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
        s.ring_loaded = true;
        if !was_real && s.has_real_ring() {
            s.code = None;
            s.code_backoff.clear();
        }
        if invite.is_some() {
            // Only serve_pair may publish incoming success, after checking
            // the generation captured before the exchange.
            s.invite = None;
        }
        Ok(grant)
    }

    /// Keeps the ring a holder gave this device. Holds `self.state.lock()`
    /// across the paired-check, disk writes, and state mutation so concurrent
    /// pairing/admit/leave calls can never overwrite the winning ring on disk.
    #[cfg(test)]
    pub(super) fn accept_grant(&self, grant: Grant) -> Result<(), PairError> {
        self.accept_grant_replacing_with_done(grant, false, None)
    }

    pub(super) fn accept_grant_replacing(&self, grant: Grant, replace: bool) -> Result<(), PairError> {
        self.accept_grant_replacing_with_done(grant, replace, None)
    }

    /// Like [`Self::accept_grant_replacing`], atomically setting
    /// `s.pairing = MeshPairing::Done { node_id }` before publishing when
    /// `done_node` is `Some` (incoming `nkj1` / `Mode::Code` acceptance so UI
    /// never flashes an intermediate `(paired = true, pairing = Idle)` frame
    /// during `wind_down`).
    pub(super) fn accept_grant_replacing_with_done(
        &self,
        grant: Grant,
        replace: bool,
        done_node: Option<String>,
    ) -> Result<(), PairError> {
        self.accept_grant_inner(grant, replace, done_node, None, None)
    }

    /// Commits a signed Ring A → Ring B migration atomically under
    /// `self.state.lock()`, staging `migration.json` BEFORE overwriting
    /// `ring.json` / `ring.key` so a disk failure or crash never leaves Ring B
    /// active without its grace record.
    pub(super) fn accept_grant_migrating(
        &self,
        grant: Grant,
        migration: RingMigration,
        expected_old_ring: PublicKey,
    ) -> Result<(), PairError> {
        self.accept_grant_inner(grant, true, None, Some(migration), Some(expected_old_ring))
    }

    fn accept_grant_inner(
        &self,
        grant: Grant,
        replace: bool,
        done_node: Option<String>,
        migration: Option<RingMigration>,
        expected_old_ring: Option<PublicKey>,
    ) -> Result<(), PairError> {
        let ring = Ring::received(&grant.ring, &self.key.public(), grant.cert, &grant.members, &grant.revoked)
            .map_err(PairError::Ring)?;
        let has_ring_key = {
            let mut s = self.state.lock();
            if let Some(expected) = expected_old_ring
                && !s.ring.as_ref().is_some_and(|r| r.public == expected)
            {
                return Err(PairError::Refused(Refusal::Paired));
            }
            if !replace && s.has_real_ring() {
                return Err(PairError::Refused(Refusal::Paired));
            }
            if let Some(mig) = &migration {
                mig.save(&self.paths.migration())
                    .map_err(|e| PairError::Ring(RingError::Unreadable(e.to_string())))?;
            }
            let accepted_ring_key = match persist_grant(&self.paths, &ring, grant.ring_key.as_deref(), s.ring_key.as_ref()) {
                Ok(key) => key,
                Err(e) => {
                    if migration.is_some() {
                        if let Some(prev) = &s.migration {
                            let _ = prev.save(&self.paths.migration());
                        } else {
                            let _ = keys::remove_file_retry(&self.paths.migration());
                        }
                    }
                    return Err(PairError::Ring(RingError::Unreadable(e.to_string())));
                }
            };
            s.peers.clear();
            s.known.clear();
            let has_ring_key = accepted_ring_key.is_some();
            s.ring = Some(ring);
            s.ring_key = accepted_ring_key;
            if migration.is_none() {
                let _ = keys::remove_file_retry(&self.paths.migration());
            }
            s.migration = migration;
            s.ring_loaded = true;
            s.code = None;
            s.code_backoff.clear();
            s.invite = None;
            if let Some(node_id) = done_node
                && s.pairing != MeshPairing::Working
            {
                s.pairing = MeshPairing::Done { node_id };
            }
            has_ring_key
        };
        self.close_outgoing_http(b"joined ring");
        self.replica.clear_assigned();
        self.replica.clear_paused();
        self.sync_presence_holder(has_ring_key);
        self.write_code_file();
        self.bump_ring();
        self.reannounce();
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.dial_poke.notify_one();
        self.notify();
        Ok(())
    }

    /// Closes all cached outgoing HTTP tunnel connections and clears per-peer
    /// stream slots.
    pub(super) fn close_outgoing_http(&self, reason: &[u8]) {
        for (_, conn) in self.http.lock().drain() {
            conn.close(VarInt::from_u32(3), reason);
        }
        self.streams.lock().clear();
    }

    /// Wipes local ring files, drops all links, and generates a fresh 6-digit
    /// pairing code. Holds `self.state.lock()` across `keys::wipe_ring` and the
    /// state clear to prevent TOCTOU races with pairing/rotation.
    pub(super) fn leave_local_ring(&self, strict_disk: bool, expected_ring: Option<PublicKey>) -> bool {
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
            if let Err(e) = keys::wipe_ring(&self.paths, strict_disk)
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
            s.migration = None;
            let _ = keys::remove_file_retry(&self.paths.migration());
            s.ring_loaded = true;
            s.invite = None;
            s.peers.clear();
            s.known.clear();
            s.pairing_gen = s.pairing_gen.wrapping_add(1);
            if let Some(task) = s.pairing_task.take() {
                task.abort();
            }
            s.pairing = MeshPairing::Idle;
            s.code_backoff.clear();
            self.fresh_code(&mut s);
        }
        self.close_outgoing_http(b"left ring");
        self.sync_presence_holder(false);
        self.replica.clear_assigned();
        self.replica.clear_paused();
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
    pub(super) fn leave_ring(&self) -> bool {
        if self.leave_local_ring(true, None) {
            log::info!("mesh: left the ring");
            true
        } else {
            false
        }
    }

    /// Generates a brand-new `ring.key` and single-member `Ring` on this Owner
    /// device, closing all active links and locking out all old peers.
    pub(super) fn rotate_key(&self) {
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
            s.migration = None;
            let _ = keys::remove_file_retry(&self.paths.migration());
            s.ring_loaded = true;
            s.invite = None;
            s.code_backoff.clear();
            self.fresh_code(&mut s);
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
            self.replica.clear_assigned();
            self.replica.clear_paused();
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

    /// «Забыть» (holder): a revocation every member hears of, on disk before
    /// it counts. Why it could not be done, in words.
    pub(super) fn forget(&self, node_id: &str) -> Result<(), String> {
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
        self.evict_http(&id);
        log::info!("mesh: {} forgotten", id.fmt_short());
        self.bump_ring();
        self.notify();
        Ok(())
    }

    /// «Свой» / «Гость» (holder): the device's certificate signed anew.
    pub(super) fn set_scope(&self, node_id: &str, scope: MeshScope) {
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
}
