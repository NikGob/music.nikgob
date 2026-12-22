//! The links to the paired devices: the control protocol's messages, the
//! dials, the incoming connections, and the tunnel (a child of the service
//! module: it reads the ring and the state as they are there).

use axum::body::Body;
use iroh::endpoint::IncomingAddr;
use mdns_sd::ServiceEvent;
use tokio::sync::OwnedSemaphorePermit;

use crate::discovery::Change;
use crate::pair::Served;
use crate::wire::{read_frame, write_frame};
use crate::{MeshError, tunnel};

use super::*;

impl Shared {
    // ------------------------------------------------------------ links

    pub(super) fn hello(&self, peer: &PublicKey) -> Option<Ctl> {
        let presence = self.presence_for(peer, self.presence.borrow().clone());
        let s = self.state.lock();
        let r = s.ring.as_ref()?;
        Some(Ctl::Hello { ring: r.public.to_string(), certs: r.members.clone(), revoked: r.revoked.clone(), presence })
    }

    pub(super) fn ring_msg(&self) -> Option<Ctl> {
        let s = self.state.lock();
        s.ring.as_ref().map(|r| Ctl::Ring { certs: r.members.clone(), revoked: r.revoked.clone() })
    }

    /// Takes a peer's news of the ring. Whether the link goes on (the peer
    /// still trusted, this device not forgotten).
    pub(super) fn ring_news(&self, peer: &PublicKey, certs: &[Cert], revoked: &[Revocation]) -> bool {
        let (changed, me_revoked, trusted) = {
            let mut s = self.state.lock();
            let Some(r) = s.ring.as_mut() else { return false };
            let changed = r.merge(certs, revoked);
            let out = (changed, r.me_revoked(), r.trusted(peer).is_some());
            // News from the ring counts even when it cannot be written (a
            // revocation must not wait for the disk); the others tell it
            // again after a restart.
            if changed && let Err(e) = self.save_ring(&s) {
                log::error!("mesh: cannot write ring.json: {e}");
            }
            out
        };
        if me_revoked {
            self.forgotten();
            return false;
        }
        if changed {
            self.bump_ring();
            self.sync_poke.notify_one();
            self.replica.poke.notify_one();
            self.dial_poke.notify_one();
            self.notify();
        }
        trusted
    }

    /// A peer's first message: the same ring, a member's certificate.
    pub(super) fn check_hello(&self, peer: &PublicKey, msg: Ctl) -> Result<(), Ctl> {
        let refuse = |reason: &str, revoked: Vec<Revocation>| Ctl::Refuse { reason: reason.to_owned(), revoked };
        let Ctl::Hello { ring, certs, revoked, presence } = msg else { return Err(refuse("protocol", Vec::new())) };
        {
            let s = self.state.lock();
            let Some(r) = s.ring.as_ref() else { return Err(refuse("in no ring", Vec::new())) };
            if parse_id(&ring) != Some(r.public) {
                return Err(refuse("another ring", Vec::new()));
            }
        }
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
            let p = s.peers.entry(*peer).or_default();
            p.presence = Some(presence);
            p.last_seen_ms = Some(now_ms());
        }
        self.replica.poke.notify_one();
        self.notify();
        Ok(())
    }

    /// A refusal's revocations: this device may have been forgotten.
    pub(super) fn refused(&self, revoked: &[Revocation]) {
        let (changed, me_revoked) = {
            let mut s = self.state.lock();
            let Some(r) = s.ring.as_mut() else { return };
            let changed = r.merge(&[], revoked);
            let me_revoked = r.me_revoked();
            if changed && let Err(e) = self.save_ring(&s) {
                log::error!("mesh: cannot write ring.json: {e}");
            }
            (changed, me_revoked)
        };
        if me_revoked {
            self.forgotten();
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

    /// A new link with `peer`: its number, or `None` when the link there is
    /// the one to keep (the one dialled by the smaller id).
    pub(super) fn register_link(&self, peer: &PublicKey, outgoing: bool) -> Option<u64> {
        let me = self.key.public();
        let preferred = |out: bool| if out { me < *peer } else { *peer < me };
        let mut s = self.state.lock();
        s.next_link += 1;
        let n = s.next_link;
        let p = s.peers.entry(*peer).or_default();
        if let Some((_, existing_out)) = p.link
            && preferred(existing_out)
            && !preferred(outgoing)
        {
            return None;
        }
        let replaced = p.link.is_some();
        p.link = Some((n, outgoing));
        p.dialing = false;
        p.fails = 0;
        p.retry_at = None;
        p.wanted_since = None;
        p.last_seen_ms = Some(now_ms());
        drop(s);
        if replaced {
            self.evict_http(peer);
        }
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.notify();
        Some(n)
    }

    pub(super) fn link_current(&self, peer: &PublicKey, n: u64) -> bool {
        self.state.lock().peers.get(peer).and_then(|p| p.link).is_some_and(|(m, _)| m == n)
    }

    pub(super) fn link_ended(&self, peer: &PublicKey, n: u64) {
        let ended = {
            let mut s = self.state.lock();
            match s.peers.get_mut(peer) {
                Some(p) if p.link.is_some_and(|(m, _)| m == n) => {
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
        let members: Vec<PublicKey> = {
            let s = self.state.lock();
            let Some(r) = s.ring.as_ref() else { return Vec::new() };
            r.others().filter_map(Cert::node_id).collect()
        };
        let mut out = Vec::new();
        for id in members {
            let Some(addrs) = self.addrs_of(&id) else { continue };
            let mut s = self.state.lock();
            let p = s.peers.entry(id).or_default();
            if p.link.is_some() || p.dialing {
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
            if p.addr.is_none() {
                p.addr = addrs.first().copied();
            }
            out.push((id, addrs));
        }
        out
    }

    pub(super) async fn dial(self: Arc<Self>, node: Arc<Node>, id: PublicKey, addrs: Vec<SocketAddr>) {
        let opened: Result<(Connection, SendStream, RecvStream), String> = async {
            let conn = connect(&node.ep, id, &addrs, ALPN_CTL).await?;
            let (mut send, mut recv) = conn.open_bi().await.map_err(|e| e.to_string())?;
            let hello = self.hello(&id).ok_or("in no ring")?;
            write_frame(&mut send, &hello).await.map_err(|e| e.to_string())?;
            let reply: Ctl = match tokio::time::timeout(HANDSHAKE, read_frame(&mut recv)).await {
                Ok(r) => r.map_err(|e| e.to_string())?,
                Err(_) => return Err("timed out".to_owned()),
            };
            match reply {
                Ctl::Refuse { reason, revoked } => {
                    self.refused(&revoked);
                    conn.close(VarInt::from_u32(0), b"refused");
                    return Err(format!("refused: {reason}"));
                }
                hello @ Ctl::Hello { .. } => {
                    if self.check_hello(&id, hello).is_err() {
                        conn.close(VarInt::from_u32(0), b"refused");
                        return Err("not a member".to_owned());
                    }
                }
                _ => return Err("protocol".to_owned()),
            }
            Ok((conn, send, recv))
        }
        .await;
        match opened {
            Ok((conn, send, recv)) => {
                if let Some(a) = addrs.first()
                    && let Some(p) = self.state.lock().peers.get_mut(&id)
                {
                    p.addr = Some(*a);
                }
                self.run_link(node, conn, id, send, recv, true).await;
            }
            Err(e) => {
                log::debug!("mesh: dialling {} failed: {e}", id.fmt_short());
                self.dial_failed(&id);
            }
        }
    }

    pub(super) async fn accept_link(self: Arc<Self>, node: Arc<Node>, conn: Connection, peer: PublicKey, permit: OwnedSemaphorePermit, from: Option<SocketAddr>) {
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
        if let Err(refusal) = self.check_hello(&peer, hello) {
            let _ = write_frame(&mut send, &refusal).await;
            wind_down(&conn, &mut send, &mut recv).await;
            return;
        }
        self.remember_addr(&peer, from);
        let Some(mine) = self.hello(&peer) else { return };
        if write_frame(&mut send, &mine).await.is_err() {
            return;
        }
        drop(permit);
        self.run_link(node, conn, peer, send, recv, false).await;
    }

    pub(super) async fn run_link(self: Arc<Self>, node: Arc<Node>, conn: Connection, peer: PublicKey, mut send: SendStream, mut recv: RecvStream, outgoing: bool) {
        let Some(n) = self.register_link(&peer, outgoing) else {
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
        let mut ring_rx = self.ring_rev.subscribe();
        let mut stop = node.stop.subscribe();
        let mut beat = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
        beat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut heard = Instant::now();
        loop {
            tokio::select! {
                f = rx.recv() => {
                    let Some(f) = f else { break };
                    heard = Instant::now();
                    self.peer_heard(&peer);
                    match f {
                        Ctl::Presence { presence } => self.peer_presence(&peer, presence),
                        Ctl::Ring { certs, revoked } => {
                            if !self.ring_news(&peer, &certs, &revoked) {
                                break;
                            }
                        }
                        _ => {}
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
                }
                r = ring_rx.changed() => {
                    if r.is_err() {
                        break;
                    }
                    ring_rx.borrow_and_update();
                    let Some(msg) = self.ring_msg() else { break };
                    if !write_ctl(&mut send, &msg).await {
                        break;
                    }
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
    }

    // ------------------------------------------------------------ incoming

    /// An incoming connection, set up; `permit` is its place among those
    /// being set up, held until its handshake is done.
    /// `from`: the address it came from (kept for a ring member as where
    /// it can be dialled).
    pub(super) async fn incoming(self: Arc<Self>, node: Arc<Node>, conn: Connection, permit: OwnedSemaphorePermit, from: Option<SocketAddr>) {
        let peer = conn.remote_id();
        let alpn = conn.alpn().to_vec();
        if alpn == ALPN_PAIR {
            self.clone().serve_pair(conn, peer).await;
            drop(permit);
            self.remember_addr(&peer, from);
        } else if alpn == ALPN_CTL {
            self.accept_link(node, conn, peer, permit, from).await;
        } else if alpn == ALPN_HTTP {
            self.remember_addr(&peer, from);
            self.serve_http(conn, peer, permit).await;
        } else {
            conn.close(VarInt::from_u32(1), b"alpn");
        }
    }

    pub(super) async fn serve_pair(self: Arc<Self>, conn: Connection, peer: PublicKey) {
        let Ok(Ok((mut send, mut recv))) = tokio::time::timeout(HANDSHAKE, conn.accept_bi()).await else {
            conn.close(VarInt::from_u32(0), b"timeout");
            return;
        };
        let me = self.me();
        let host = HostRef(self.clone());
        let out = match tokio::time::timeout(PAIR_TIMEOUT, pair::serve(&mut recv, &mut send, &me, &peer, &host)).await {
            Ok(r) => r,
            Err(_) => Err(PairError::Io("timed out".to_owned())),
        };
        wind_down(&conn, &mut send, &mut recv).await;
        match out {
            Ok(Served::Admitted { node, name, .. }) => {
                log::info!("mesh: {name} paired with a ticket");
                self.set_pairing(MeshPairing::Done { node_id: node.to_string() });
            }
            Ok(Served::Joined { holder, holder_name }) => {
                log::info!("mesh: joined the ring of {holder_name}");
                self.set_pairing(MeshPairing::Done { node_id: holder.to_string() });
            }
            Err(e) => log::info!("mesh: a pairing from {} failed: {e}", peer.fmt_short()),
        }
    }

    pub(super) async fn serve_http(self: Arc<Self>, conn: Connection, peer: PublicKey, permit: OwnedSemaphorePermit) {
        let Some(api) = self.api.clone() else {
            conn.close(VarInt::from_u32(2), b"no api");
            return;
        };
        let Some(first) = self.trusted_cert(&peer) else {
            conn.close(VarInt::from_u32(3), b"not a member");
            return;
        };
        drop(permit);
        let n = self.track_http(&peer, &conn, first.scope);
        let slots = self.stream_slots(&peer);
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
        let (sh, node) = (sh.clone(), node.clone());
        tokio::spawn(async move {
            match tokio::time::timeout(HANDSHAKE, incoming).await {
                Ok(Ok(conn)) => sh.incoming(node, conn, permit, from).await,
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
            discovery::apply(&mut s.table, ev, &me)
        };
        if change == Change::Changed {
            sh.dial_poke.notify_one();
            sh.notify();
        }
    }
}

