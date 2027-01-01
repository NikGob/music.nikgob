//! Pairing transport, ticket filtering, offline/headless daemon pairing commands,
//! and invite/join/admit orchestration.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iroh::endpoint::{Connection, ConnectionError, Endpoint, RecvStream, RelayMode, SendStream, VarInt, presets};
use iroh::{EndpointAddr, PublicKey, SecretKey};
use nikgob_core::i18n::mesh::fmt_open_net_in;
use nikgob_core::i18n::{locale, mesh};
use nikgob_view::{MeshKind, MeshPairing, MeshPairingError, MeshRefusal, MeshScope, MeshTicketError};

use crate::discovery;
use crate::keys::{self, MeshPaths};
use crate::pair::{self, Grant, Me, PairError, Refusal};
use crate::ring::{Cert, Ring, RingError, RingMigration, clean_name, hex, parse_id, MAX_MEMBERS};
use crate::ticket::{self, JoinTicket, Ticket};
use crate::wire::write_frame;
use crate::{ALPN_CTL, ALPN_HTTP, ALPN_PAIR, MESH_PORT};

use super::ring_ops::{persist_grant, recover_ring_key};
use super::service_links::connected_remote_addr;
use super::service_pair::network_snapshot;
use super::state::*;

/// Binds an endpoint with `key`: LAN only, every ALPN of the mesh; on
/// [`MESH_PORT`] if it is free (`local`: 127.0.0.1, any port, for tests).
pub(crate) async fn bind(key: &SecretKey, local: bool) -> Result<Endpoint, String> {
    let alpns = vec![ALPN_PAIR.to_vec(), ALPN_CTL.to_vec(), ALPN_HTTP.to_vec()];
    let tries: Vec<String> = if local {
        vec!["127.0.0.1:0".to_owned()]
    } else {
        vec![format!("0.0.0.0:{MESH_PORT}"), "0.0.0.0:0".to_owned()]
    };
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
pub(super) async fn connect(ep: &Endpoint, id: PublicKey, addrs: &[SocketAddr], alpn: &[u8]) -> Result<Connection, String> {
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
pub(super) async fn write_ctl(send: &mut SendStream, msg: &Ctl) -> bool {
    matches!(tokio::time::timeout(WRITE_TIMEOUT, write_frame(send, msg)).await, Ok(Ok(())))
}

/// Ends an exchange on one stream: this side's end is sent, the other
/// side's awaited (so the last message is read before the close), closing the
/// QUIC connection with application error code `code`.
pub(super) async fn wind_down_with(conn: &Connection, send: &mut SendStream, recv: &mut RecvStream, code: u32, reason: &[u8]) {
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(3), recv.read_to_end(4096)).await;
    conn.close(VarInt::from_u32(code), reason);
}

/// Ends an exchange cleanly with QUIC application error code `0`.
pub(super) async fn wind_down(conn: &Connection, send: &mut SendStream, recv: &mut RecvStream) {
    wind_down_with(conn, send, recv, 0, b"done").await;
}

/// Joins the ring of `t`'s holder from endpoint `ep`.
pub(super) async fn join_ticket(ep: &Endpoint, me: &Me, t: &Ticket) -> Result<(Grant, String, Option<SocketAddr>), PairError> {
    let conn = connect(ep, t.holder, &t.addrs, ALPN_PAIR).await.map_err(PairError::Io)?;
    let (mut send, mut recv) = conn.open_bi().await.map_err(|e| PairError::Io(e.to_string()))?;
    let out = match tokio::time::timeout(PAIR_TIMEOUT, pair::join(&mut recv, &mut send, me, &t.holder, &t.invite, &t.secret)).await {
        Ok(r) => r,
        Err(_) => Err(PairError::Io("timed out".to_owned())),
    };
    let actual = connected_remote_addr(&conn);
    wind_down(&conn, &mut send, &mut recv).await;
    out.map(|(grant, name)| (grant, name, actual))
}

/// Canonicalizes IPv4-mapped IPv6 addresses, rejects `port == 0`, filters to
/// reachable home-LAN / Tailscale subnets, and sorts LAN IPv4 before Tailscale.
pub(super) fn filter_addrs_on_lan(addrs: &mut Vec<SocketAddr>, subnets: &[discovery::Subnet]) -> Result<(), MeshPairingError> {
    if addrs.is_empty() {
        return Err(MeshPairingError::NoLink);
    }
    for a in addrs.iter_mut() {
        a.set_ip(a.ip().to_canonical());
    }
    addrs.retain(|a| a.port() != 0 && discovery::on_lan(a.ip(), subnets));
    addrs.sort_by_key(|a| (a.is_ipv6(), discovery::is_tailscale(a.ip()), a.ip().to_string()));
    addrs.dedup();
    if addrs.is_empty() {
        return Err(MeshPairingError::DifferentNetwork);
    }
    Ok(())
}

pub(super) fn ticket_on_lan_with(text: &str, subnets: &[discovery::Subnet]) -> Result<Ticket, MeshPairingError> {
    let mut t = ticket_of(text).map_err(MeshPairingError::Ticket)?;
    filter_addrs_on_lan(&mut t.addrs, subnets)?;
    Ok(t)
}

pub(super) async fn fresh_subnets() -> Vec<discovery::Subnet> {
    tokio::task::spawn_blocking(discovery::lan_subnets).await.unwrap_or_default()
}

pub(super) async fn ticket_on_lan(text: &str) -> Result<Ticket, MeshPairingError> {
    ticket_on_lan_with(text, &fresh_subnets().await)
}

/// A ticket's text, checked: decodes (directly or extracted from a pairing
/// URL / `nikgobd pair` command), not expired.
pub(super) fn ticket_of(text: &str) -> Result<Ticket, MeshTicketError> {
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

pub(super) fn join_ticket_of(text: &str) -> Result<JoinTicket, MeshTicketError> {
    let jt = match JoinTicket::decode(text) {
        Ok(jt) => jt,
        Err(ticket::TicketError::NotATicket) => {
            let extracted = ticket::extract_join(text).ok_or(MeshTicketError::NotATicket)?;
            JoinTicket::decode(&extracted).map_err(ticket_failure)?
        }
        Err(e) => return Err(ticket_failure(e)),
    };
    if jt.expired(now_ms()) {
        return Err(MeshTicketError::Expired);
    }
    Ok(jt)
}

/// [`ticket::TicketError`] as the view's data.
pub(super) fn ticket_failure(e: ticket::TicketError) -> MeshTicketError {
    match e {
        ticket::TicketError::NotATicket => MeshTicketError::NotATicket,
        ticket::TicketError::Version => MeshTicketError::Version,
        ticket::TicketError::Expired => MeshTicketError::Expired,
    }
}

/// [`PairError`] as the view's data.
pub(super) fn pair_failure(e: &PairError) -> MeshPairingError {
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
        PairError::Ring(RingError::TooManyMembers) => MeshPairingError::Refused(MeshRefusal::Full),
        PairError::Ring(_) => MeshPairingError::SaveFailed,
    }
}

/// Clears stale persisted replica profile & pause state when leaving or
/// switching rings offline (`nikgobd`).
fn clear_replica_files(paths: &MeshPaths) {
    let _ = keys::remove_file_retry(&paths.dir.join("replica.json"));
    let _ = keys::remove_file_retry(&paths.dir.join("replica-paused.json"));
}

/// `nikgobd pair [--replace] <ticket>` with no instance running.
pub(crate) async fn join_offline(
    paths: &MeshPaths,
    name: &str,
    kind: MeshKind,
    text: &str,
    replace: bool,
) -> Result<String, String> {
    let s = mesh();
    let key = keys::node_key(paths).map_err(|e| e.to_string())?;
    let previous = match Ring::load(&paths.ring(), &key.public()) {
        Ok(r) => r,
        Err(RingError::Revoked) => None,
        Err(e) => {
            log::warn!("mesh: ignoring unreadable ring.json during offline pair: {e}");
            None
        }
    };
    if !replace && previous.as_ref().is_some_and(|r| !r.is_solo_empty()) {
        return Err(s.already_paired.to_owned());
    }
    let t = ticket_on_lan(text).await.map_err(|e| e.text_in(locale()))?;
    if t.holder == key.public() {
        return Err(s.already_paired.to_owned());
    }
    let ep = bind(&key, false).await.map_err(|e| fmt_open_net_in(locale(), &e))?;
    let me = Me { id: key.public(), name: clean_name(name), kind };
    let out = join_ticket(&ep, &me, &t).await;
    ep.close().await;
    let (grant, holder_name, _) = out.map_err(|e| e.user_message())?;
    let ring = Ring::received(&grant.ring, &key.public(), grant.cert, &grant.members, &grant.revoked).map_err(|e| e.to_string())?;
    let old_key = previous.as_ref().and_then(|r| {
        keys::read_key(&paths.ring_key())
            .ok()
            .flatten()
            .filter(|k| k.public() == r.public)
            .or_else(|| {
                keys::read_key(&paths.ring_key_backup())
                    .ok()
                    .flatten()
                    .filter(|k| k.public() == r.public)
            })
    });
    persist_grant(paths, &ring, grant.ring_key.as_deref(), old_key.as_ref()).map_err(|e| e.to_string())?;
    let _ = keys::remove_file_retry(&paths.migration());
    clear_replica_files(paths);
    keys::write_code(paths, None);
    keys::write_join_ticket(paths, None);
    Ok(holder_name)
}

/// Offline counterpart of [`Shared::merge_into`]. The existing Ring A and
/// its key remain untouched until the target grant has passed every check.
pub(crate) async fn merge_offline(
    paths: &MeshPaths,
    name: &str,
    kind: MeshKind,
    text: &str,
) -> Result<String, String> {
    let key = keys::node_key(paths).map_err(|e| e.to_string())?;
    let old_ring = Ring::load(&paths.ring(), &key.public())
        .map_err(|e| e.to_string())?
        .ok_or_else(|| mesh().already_paired.to_owned())?;
    if old_ring.is_solo_empty() {
        return Err(mesh().merge_owner_required.to_owned());
    }
    if old_ring.me.scope != MeshScope::Owner {
        return Err(mesh().merge_owner_required.to_owned());
    }
    let old_key = recover_ring_key(paths, &old_ring.public).ok_or_else(|| mesh().merge_owner_required.to_owned())?;
    let t = ticket_on_lan(text).await.map_err(|e| e.text_in(locale()))?;
    if t.holder == key.public() {
        return Err(mesh().already_paired.to_owned());
    }
    let ep = bind(&key, false).await.map_err(|e| fmt_open_net_in(locale(), &e))?;
    let me = Me { id: key.public(), name: clean_name(name), kind };
    let out = join_ticket(&ep, &me, &t).await;
    ep.close().await;
    let (grant, holder_name, _) = out.map_err(|e| e.user_message())?;
    if grant.ring == old_ring.public.to_string() {
        return Ok(holder_name);
    }
    if grant.cert.scope != MeshScope::Owner || grant.ring_key.is_none() {
        return Err(mesh().merge_owner_required.to_owned());
    }
    let mut new_ring = Ring::received(&grant.ring, &key.public(), grant.cert.clone(), &grant.members, &grant.revoked)
        .map_err(|e| e.to_string())?;
    let new_key = grant
        .ring_key
        .as_deref()
        .and_then(|raw| keys::decode_ring_key(raw, &new_ring.public))
        .ok_or_else(|| mesh().merge_owner_required.to_owned())?;
    let mut to_admit = Vec::new();
    for old in old_ring.others() {
        if new_ring.is_revoked(&old.node, old.issued_ms)
            || new_ring.members.iter().any(|c| c.node == old.node && !new_ring.is_revoked(&c.node, c.issued_ms))
        {
            continue;
        }
        let Some(node) = old.node_id() else { continue };
        to_admit.push((node, old.clone()));
    }
    if new_ring.members.len().saturating_add(to_admit.len()) > MAX_MEMBERS {
        return Err(mesh().ring_full.to_owned());
    }
    let issued = now_ms();
    for (node, old) in &to_admit {
        new_ring.admit(Cert::issue(&new_key, node, &old.name, old.kind, old.scope, issued));
    }
    let migration = RingMigration::new(&old_ring, &new_ring, &old_key, issued, t.addrs.iter().map(ToString::to_string).collect());
    let prev_migration = std::fs::read(paths.migration()).ok();
    migration.save(&paths.migration()).map_err(|e| e.to_string())?;
    if let Err(e) = persist_grant(paths, &new_ring, grant.ring_key.as_deref(), Some(&old_key)) {
        match prev_migration {
            Some(bytes) => {
                let _ = keys::write_atomic(&paths.migration(), &bytes, false);
            }
            None => {
                let _ = keys::remove_file_retry(&paths.migration());
            }
        }
        return Err(e.to_string());
    }
    clear_replica_files(paths);
    keys::write_code(paths, None);
    keys::write_join_ticket(paths, None);
    Ok(holder_name)
}

/// `nikgobd leave` with no instance running.
pub(crate) fn leave_offline(paths: &MeshPaths) -> Result<bool, String> {
    let had_ring = paths.ring().exists() || paths.ring_key().exists() || paths.ring_key_backup().exists();
    keys::wipe_ring(paths, true).map_err(|e| e.to_string())?;
    clear_replica_files(paths);
    keys::write_code(paths, None);
    keys::write_join_ticket(paths, None);
    Ok(had_ring)
}

/// `nikgobd admit <nkj1> [owner|guest]` with no instance running.
pub(crate) async fn admit_offline(
    paths: &MeshPaths,
    name: &str,
    kind: MeshKind,
    text: &str,
    scope: MeshScope,
) -> Result<String, String> {
    let key = keys::node_key(paths).map_err(|e| e.to_string())?;
    let mut jt = join_ticket_of(text).map_err(|e| e.text_in(locale()))?;
    if jt.node_id == key.public() {
        return Err(mesh().already_paired.to_owned());
    }
    let subnets = fresh_subnets().await;
    filter_addrs_on_lan(&mut jt.addrs, &subnets).map_err(|e| e.text_in(locale()))?;

    let existing_ring = match Ring::load(&paths.ring(), &key.public()) {
        Ok(r) => r,
        Err(RingError::Revoked) => None,
        Err(e) => return Err(e.to_string()),
    };
    let existing_rk = existing_ring.as_ref().and_then(|r| {
        if r.me.scope == MeshScope::Owner && !r.me_revoked() {
            recover_ring_key(paths, &r.public)
        } else {
            None
        }
    });
    if existing_ring.as_ref().is_some_and(|r| !r.is_solo_empty()) && existing_rk.is_none() {
        return Err(mesh().only_holder_adds.to_owned());
    }

    let ep = bind(&key, false).await.map_err(|e| fmt_open_net_in(locale(), &e))?;
    let clean = clean_name(name);
    let me = Me { id: key.public(), name: clean.clone(), kind };
    let conn = connect(&ep, jt.node_id, &jt.addrs, ALPN_PAIR).await.map_err(|_| mesh().no_link.to_owned())?;
    let (mut send, mut recv) = conn.open_bi().await.map_err(|_| mesh().no_link.to_owned())?;

    let offer = pair::offer(&mut recv, &mut send, &me, &jt.node_id, &jt.code, |peer_name, peer_kind| {
        let (mut ring, rk) = match (&existing_ring, &existing_rk) {
            (Some(r), Some(k)) => (r.clone(), k.clone()),
            _ => {
                let rk = keys::new_key(&paths.ring_key()).map_err(|_| Refusal::Internal)?;
                let ring = Ring::create(&rk, &key.public(), &clean, kind, now_ms());
                (ring, rk)
            }
        };
        if !ring.can_admit(&jt.node_id) {
            return Err(Refusal::Full);
        }
        let node = jt.node_id.to_string();
        let after_rev = ring.revoked.iter().filter(|r| r.node == node).map(|r| r.revoked_ms + 1).max().unwrap_or(0);
        let after_cert = ring.members.iter().filter(|c| c.node == node).map(|c| c.issued_ms + 1).max().unwrap_or(0);
        let cert = Cert::issue(&rk, &jt.node_id, peer_name, peer_kind, scope, now_ms().max(after_rev).max(after_cert));
        ring.admit(cert.clone());
        ring.save(&paths.ring()).map_err(|_| Refusal::Internal)?;
        let ring_key = (cert.scope == MeshScope::Owner).then(|| hex(&rk.to_bytes()));
        Ok(Grant {
            ring: ring.public.to_string(),
            cert,
            members: ring.members.clone(),
            revoked: ring.revoked.clone(),
            ring_key,
        })
    });
    let out = tokio::time::timeout(PAIR_TIMEOUT, offer).await;
    let peer_failed = finish_offer_stream(&conn, &mut send, &mut recv).await;
    ep.close().await;
    let (peer_name, _) = out
        .map_err(|_| mesh().no_link.to_owned())?
        .map_err(|e| e.user_message())?;
    if peer_failed {
        return Err(mesh().pair_save_failed.to_owned());
    }
    keys::write_code(paths, None);
    keys::write_join_ticket(paths, None);
    Ok(if peer_name.trim().is_empty() { jt.node_id.to_string() } else { peer_name })
}

/// Finishes the caller's stream after `pair::offer`, checking whether the
/// joiner closed QUIC with a non-zero application error code (meaning
/// `host.accept(grant)` failed on the joiner). Backward-compatible with `0.2.4`/`0.2.5`.
async fn finish_offer_stream(conn: &Connection, send: &mut SendStream, recv: &mut RecvStream) -> bool {
    let _ = send.finish();
    let _ = tokio::time::timeout(Duration::from_secs(3), recv.read_to_end(4096)).await;
    let failed = match tokio::time::timeout(Duration::from_millis(500), conn.closed()).await {
        Ok(ConnectionError::ApplicationClosed(close)) => close.error_code != VarInt::from_u32(0),
        _ => false,
    };
    conn.close(VarInt::from_u32(0), b"done");
    failed
}

/// Structured command passed from `nikgobd` CLI to a running headless daemon via `REQUEST_FILE`.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum DaemonRequest {
    Pair { ticket: String, replace: bool, merge: bool },
    Leave,
    Admit { ticket: String, scope: MeshScope },
}

pub(super) fn parse_daemon_request(raw: &str) -> Option<DaemonRequest> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut lines = trimmed.lines().map(str::trim);
    match lines.next()? {
        "leave" => Some(DaemonRequest::Leave),
        "pair-replace" => {
            let ticket = lines.next()?.trim();
            (!ticket.is_empty()).then(|| DaemonRequest::Pair { ticket: ticket.to_owned(), replace: true, merge: false })
        }
        "pair-merge" => {
            let ticket = lines.next()?.trim();
            (!ticket.is_empty()).then(|| DaemonRequest::Pair { ticket: ticket.to_owned(), replace: false, merge: true })
        }
        "admit" => {
            let scope = MeshScope::parse(lines.next()?)?;
            let ticket = lines.next()?.trim();
            (!ticket.is_empty()).then(|| DaemonRequest::Admit { ticket: ticket.to_owned(), scope })
        }
        other => Some(DaemonRequest::Pair { ticket: other.to_owned(), replace: false, merge: false }),
    }
}

fn hand_over_payload(paths: &MeshPaths, payload: &str, wait: Duration) -> Result<String, String> {
    let request = paths.dir.join(REQUEST_FILE);
    let result = paths.dir.join(RESULT_FILE);
    let _ = std::fs::remove_file(&result);
    keys::write_atomic(&request, payload.as_bytes(), true).map_err(|e| format!("{}: {e}", request.display()))?;
    let until = Instant::now() + wait;
    while Instant::now() < until {
        if let Ok(answer) = std::fs::read_to_string(&result) {
            let _ = std::fs::remove_file(&result);
            let (status, rest) = answer.split_once('\n').unwrap_or((answer.as_str(), ""));
            return if status.trim() == "ok" {
                Ok(rest.trim().to_owned())
            } else {
                Err(rest.trim().to_owned())
            };
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    let _ = std::fs::remove_file(&request);
    Err(mesh().player_silent.to_owned())
}

/// `nikgobd pair <ticket>` with the instance running.
#[cfg(test)]
pub(super) fn hand_over(paths: &MeshPaths, text: &str, wait: Duration) -> Result<String, String> {
    hand_over_replacing(paths, text, false, wait)
}

/// `nikgobd pair [--replace] <ticket>` with the instance running.
pub(crate) fn hand_over_replacing(paths: &MeshPaths, text: &str, replace: bool, wait: Duration) -> Result<String, String> {
    let payload = pair_request_payload(text, replace, false)?;
    hand_over_payload(paths, &payload, wait)
}

pub(crate) fn hand_over_merging(paths: &MeshPaths, text: &str, wait: Duration) -> Result<String, String> {
    let payload = pair_request_payload(text, false, true)?;
    hand_over_payload(paths, &payload, wait)
}

/// `nikgobd leave` with the instance running.
pub(crate) fn hand_over_leave(paths: &MeshPaths, wait: Duration) -> Result<String, String> {
    hand_over_payload(paths, "leave\n", wait)
}

/// `nikgobd admit <nkj1> [owner|guest]` with the instance running.
pub(crate) fn hand_over_admit(paths: &MeshPaths, text: &str, scope: MeshScope, wait: Duration) -> Result<String, String> {
    let payload = admit_request_payload(text, scope)?;
    hand_over_payload(paths, &payload, wait)
}

fn pair_request_payload(text: &str, replace: bool, merge: bool) -> Result<String, String> {
    let ticket = ticket_of(text).map_err(|e| e.text_in(locale()))?.encode();
    Ok(if merge {
        format!("pair-merge\n{ticket}\n")
    } else if replace {
        format!("pair-replace\n{ticket}\n")
    } else {
        ticket
    })
}

fn admit_request_payload(text: &str, scope: MeshScope) -> Result<String, String> {
    let ticket = join_ticket_of(text).map_err(|e| e.text_in(locale()))?.encode();
    Ok(format!("admit\n{}\n{ticket}\n", scope.key()))
}

impl Shared {
    pub(super) fn start_pairing<F>(self: &Arc<Self>, run: impl FnOnce(Arc<Self>) -> F)
    where
        F: std::future::Future<Output = Result<String, PairingFailure>> + Send + 'static,
    {
        let mut s = self.state.lock();
        if s.pairing == MeshPairing::Working {
            return;
        }
        s.pairing_gen = s.pairing_gen.wrapping_add(1);
        let pair_gen = s.pairing_gen;
        s.pairing = MeshPairing::Working;
        let sh = self.clone();
        let task = run(self.clone());
        s.pairing_task = Some(tokio::spawn(async move {
            let result = match task.await {
                Ok(node_id) => MeshPairing::Done { node_id },
                Err(PairingFailure::WrongCode) => MeshPairing::FailedWrongCode,
                Err(PairingFailure::Said(why)) => MeshPairing::Failed(why),
            };
            sh.finish_pairing(pair_gen, result);
        }));
        drop(s);
        self.notify();
    }

    pub(super) async fn create_invite(&self, scope: MeshScope) {
        if self.state.lock().pairing == MeshPairing::Working {
            return;
        }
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
    pub(super) fn issue_invite(&self, scope: MeshScope, port: u16, net: discovery::NetSnapshot, a: [u8; 32], b: [u8; 32]) {
        {
            let mut st = self.state.lock();
            if st.pairing == MeshPairing::Working {
                return;
            }
            if st.has_real_ring() && !st.ring_holder() {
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
            let ticket_addrs = st.ticket_addrs(port);
            if ticket_addrs.is_empty() {
                st.invite = None;
                st.pairing = MeshPairing::Failed(MeshPairingError::NoLocalAddress);
                drop(st);
                self.notify();
                return;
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
    pub(super) async fn pair_nearby(self: &Arc<Self>, nearby_id: &str, code: &str) -> Result<String, PairingFailure> {
        let node = self.node.lock().clone().ok_or(PairingFailure::Said(MeshPairingError::MeshOff))?;
        let id = parse_id(nearby_id).ok_or(PairingFailure::Said(MeshPairingError::NoSuchDevice))?;
        let code = code.trim();
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(PairingFailure::Said(MeshPairingError::CodeSixDigits));
        }
        {
            let st = self.state.lock();
            if st.has_real_ring() && !st.ring_holder() {
                return Err(PairingFailure::Said(MeshPairingError::Refused(MeshRefusal::NotHolder)));
            }
        }
        let addrs = {
            let st = self.state.lock();
            let on_lan = |a: &&SocketAddr| a.port() != 0 && discovery::on_lan(a.ip(), &st.subnets);
            st.table
                .by_id(&id)
                .map(|x| x.addrs.iter().filter(on_lan).copied().collect::<Vec<SocketAddr>>())
                .filter(|a| !a.is_empty())
        }
        .ok_or(PairingFailure::Said(MeshPairingError::DeviceGone))?;
        match self.offer_code(&node, id, &addrs, code, MeshScope::Owner).await {
            Err(MeshPairingError::Refused(MeshRefusal::WrongCode)) => Err(PairingFailure::WrongCode),
            other => other.map_err(PairingFailure::Said),
        }
    }

    pub(super) async fn admit_join_ticket(&self, text: &str, scope: MeshScope) -> Result<String, MeshPairingError> {
        let mut jt = join_ticket_of(text).map_err(MeshPairingError::Ticket)?;
        if jt.node_id == self.key.public() {
            return Err(MeshPairingError::AlreadyPaired);
        }
        {
            let st = self.state.lock();
            if st.has_real_ring() && !st.ring_holder() {
                return Err(MeshPairingError::OnlyHolderAdds);
            }
        }
        let node = self.node.lock().clone().ok_or(MeshPairingError::MeshOff)?;
        let subnets = fresh_subnets().await;
        filter_addrs_on_lan(&mut jt.addrs, &subnets)?;
        self.state.lock().subnets = subnets;
        self.offer_code(&node, jt.node_id, &jt.addrs, &jt.code, scope).await
    }

    /// The same authenticated code exchange serves mDNS and direct tickets.
    pub(super) async fn offer_code(
        &self,
        node: &Node,
        id: PublicKey,
        addrs: &[SocketAddr],
        code: &str,
        scope: MeshScope,
    ) -> Result<String, MeshPairingError> {
        let conn = connect(&node.ep, id, addrs, ALPN_PAIR).await.map_err(|_| MeshPairingError::NoLink)?;
        let me = self.me();
        let (mut send, mut recv) = conn.open_bi().await.map_err(|_| MeshPairingError::NoLink)?;
        let offer = pair::offer(&mut recv, &mut send, &me, &id, code, |name, kind| {
            self.admit_with_scope(&id, name, kind, scope)
        });
        let out = tokio::time::timeout(PAIR_TIMEOUT, offer).await;
        let actual = connected_remote_addr(&conn);
        let peer_failed = finish_offer_stream(&conn, &mut send, &mut recv).await;
        let (name, _) = out.map_err(|_| MeshPairingError::NoLink)?.map_err(|e| pair_failure(&e))?;
        if peer_failed {
            log::warn!("mesh: peer {} rejected or failed to save grant after Mode::Code exchange", id.fmt_short());
            return Err(MeshPairingError::SaveFailed);
        }
        self.remember_pair_addrs(&id, actual, addrs);
        log::info!("mesh: paired {name}");
        Ok(id.to_string())
    }

    pub(super) fn remember_pair_addrs(&self, peer: &PublicKey, actual: Option<SocketAddr>, addrs: &[SocketAddr]) {
        let actual = actual.or_else(|| addrs.first().copied());
        self.remember_addr(peer, actual);
        {
            let mut s = self.state.lock();
            if s.ring.as_ref().and_then(|r| r.trusted(peer)).is_none() {
                return;
            }
            let extra: Vec<_> = addrs
                .iter()
                .copied()
                .map(|a| SocketAddr::new(a.ip().to_canonical(), a.port()))
                .filter(|a| Some(*a) != actual && a.port() != 0 && discovery::on_lan(a.ip(), &s.subnets))
                .take(ticket::MAX_ADDRS)
                .collect();
            let p = s.peers.entry(*peer).or_default();
            p.extra_addrs = extra;
            p.retry_at = None;
            p.fails = 0;
            p.refused_away = false;
            p.wanted_since = Instant::now().checked_sub(TIE_WAIT);
        }
        self.dial_poke.notify_one();
        self.notify();
    }

    pub(super) async fn join(&self, text: &str) -> Result<(String, String), MeshPairingError> {
        self.join_ring(text, false).await
    }

    pub(super) async fn leave_and_join(&self, text: &str) -> Result<(String, String), MeshPairingError> {
        self.join_ring(text, true).await
    }

    /// Dial before making any change to the existing ring or its links.
    async fn join_ring(&self, text: &str, replace: bool) -> Result<(String, String), MeshPairingError> {
        let subnets = fresh_subnets().await;
        let t = ticket_on_lan_with(text, &subnets)?;
        if t.holder == self.key.public() || (!replace && self.state.lock().has_real_ring()) {
            return Err(MeshPairingError::AlreadyPaired);
        }
        self.join_filtered(&t, replace).await
    }

    pub(super) async fn join_filtered(&self, t: &Ticket, replace: bool) -> Result<(String, String), MeshPairingError> {
        let node = self.node.lock().clone().ok_or(MeshPairingError::MeshOff)?;
        let me = self.me();
        let (grant, holder_name, actual) = join_ticket(&node.ep, &me, t).await.map_err(|e| {
            log::info!("mesh: joining failed: {e}");
            pair_failure(&e)
        })?;
        self.accept_grant_replacing(grant, replace).map_err(|e| pair_failure(&e))?;
        self.remember_pair_addrs(&t.holder, actual, &t.addrs);
        log::info!("mesh: joined the ring of {holder_name}");
        Ok((t.holder.to_string(), holder_name))
    }

    /// Performs only the authenticated SPAKE2 exchange. The caller decides how
    /// to apply the returned grant, which is required by two-ring merge so the
    /// old ring remains untouched until every eligibility check succeeds.
    pub(super) async fn join_grant_filtered(&self, t: &Ticket) -> Result<(Grant, String, Option<SocketAddr>), MeshPairingError> {
        let node = self.node.lock().clone().ok_or(MeshPairingError::MeshOff)?;
        let me = self.me();
        join_ticket(&node.ep, &me, t).await.map_err(|e| {
            log::info!("mesh: merge invite failed: {e}");
            pair_failure(&e)
        })
    }

    pub(super) async fn merge_into(&self, text: &str) -> Result<(String, String), MeshPairingError> {
        let subnets = fresh_subnets().await;
        let t = ticket_on_lan_with(text, &subnets)?;
        {
            let s = self.state.lock();
            let Some(r) = s.ring.as_ref() else { return Err(MeshPairingError::AlreadyPaired) };
            if !s.ring_holder() || r.is_solo_empty() {
                return Err(MeshPairingError::MergeOwnerRequired);
            }
        }
        let old_ring = self.state.lock().ring.clone().ok_or(MeshPairingError::AlreadyPaired)?;
        let old_key = self.state.lock().ring_key.clone().ok_or(MeshPairingError::MergeOwnerRequired)?;
        let (grant, holder_name, actual) = self.join_grant_filtered(&t).await?;
        if grant.ring == old_ring.public.to_string() {
            self.remember_pair_addrs(&t.holder, actual, &t.addrs);
            return Ok((t.holder.to_string(), holder_name));
        }
        if grant.cert.scope != MeshScope::Owner || grant.ring_key.is_none() {
            return Err(MeshPairingError::MergeOwnerRequired);
        }
        let mut new_ring = Ring::received(&grant.ring, &self.key.public(), grant.cert.clone(), &grant.members, &grant.revoked)
            .map_err(|e| match e {
                RingError::TooManyMembers => MeshPairingError::Refused(MeshRefusal::Full),
                _ => MeshPairingError::SaveFailed,
            })?;
        let new_key = grant.ring_key.as_deref().and_then(|raw| crate::keys::decode_ring_key(raw, &new_ring.public))
            .ok_or(MeshPairingError::MergeOwnerRequired)?;
        let mut to_admit = Vec::new();
        for old in old_ring.others().filter(|c| !old_ring.is_revoked(&c.node, c.issued_ms)) {
            if old.node == old_ring.me.node
                || new_ring.is_revoked(&old.node, old.issued_ms)
                || new_ring.members.iter().any(|c| c.node == old.node && !new_ring.is_revoked(&c.node, c.issued_ms))
            {
                continue;
            }
            let Some(node) = old.node_id() else { continue };
            to_admit.push((node, old.clone()));
        }
        if new_ring.members.len().saturating_add(to_admit.len()) > MAX_MEMBERS {
            return Err(MeshPairingError::Refused(nikgob_view::MeshRefusal::Full));
        }
        let issued = now_ms();
        for (node, old) in &to_admit {
            new_ring.admit(Cert::issue(&new_key, node, &old.name, old.kind, old.scope, issued));
        }
        let migration = RingMigration::new(&old_ring, &new_ring, &old_key, issued, t.addrs.iter().map(ToString::to_string).collect());
        {
            let mut s = self.state.lock();
            if !s.ring_holder() || !s.ring.as_ref().is_some_and(|r| r.public == old_ring.public) {
                return Err(MeshPairingError::AlreadyPaired);
            }
            migration.save(&self.paths.migration()).map_err(|_| MeshPairingError::SaveFailed)?;
            if let Err(e) = persist_grant(&self.paths, &new_ring, grant.ring_key.as_deref(), Some(&old_key)) {
                log::error!("mesh: cannot persist merged ring: {e}");
                if let Some(prev) = &s.migration {
                    let _ = prev.save(&self.paths.migration());
                } else {
                    let _ = keys::remove_file_retry(&self.paths.migration());
                }
                return Err(MeshPairingError::SaveFailed);
            }
            s.ring = Some(new_ring);
            s.ring_key = Some(new_key);
            s.migration = Some(migration);
            s.ring_loaded = true;
            s.invite = None;
            s.code = None;
            s.code_backoff.clear();
            for (node, _) in &to_admit {
                s.peers.entry(*node).or_default().refused_away = false;
            }
        }
        self.close_outgoing_http(b"merged ring");
        self.replica.clear_assigned();
        self.replica.clear_paused();
        self.remember_pair_addrs(&t.holder, actual, &t.addrs);
        self.sync_presence_holder(true);
        self.write_code_file();
        self.bump_ring();
        self.reannounce();
        self.dial_poke.notify_one();
        self.sync_poke.notify_one();
        self.replica.poke.notify_one();
        self.notify();
        Ok((t.holder.to_string(), holder_name))
    }
}

#[cfg(test)]
mod payload_tests {
    use super::*;

    #[test]
    fn multiline_tickets_canonicalize_to_single_line_daemon_requests() {
        let holder = SecretKey::from_bytes(&[11; 32]).public();
        let expires_ms = now_ms() + 600_000;
        let addr: SocketAddr = "192.168.1.42:47220".parse().unwrap();

        let t = Ticket {
            holder,
            invite: [1; 8],
            secret: [2; 16],
            expires_ms,
            addrs: vec![addr],
        };
        let encoded = t.encode();
        let multiline = format!("{}\n{}", &encoded[..24], &encoded[24..]);
        let payload = pair_request_payload(&multiline, true, false).unwrap();
        assert_eq!(
            parse_daemon_request(&payload),
            Some(DaemonRequest::Pair { ticket: encoded.clone(), replace: true, merge: false })
        );
        let merge_payload = pair_request_payload(&multiline, false, true).unwrap();
        assert_eq!(
            parse_daemon_request(&merge_payload),
            Some(DaemonRequest::Pair { ticket: encoded.clone(), replace: false, merge: true })
        );
        let plain_payload = pair_request_payload(&multiline, false, false).unwrap();
        assert_eq!(
            parse_daemon_request(&plain_payload),
            Some(DaemonRequest::Pair { ticket: encoded, replace: false, merge: false })
        );

        let jt = JoinTicket {
            node_id: holder,
            code: "123456".to_owned(),
            expires_ms,
            addrs: vec![addr],
            name: Some("Pi".to_owned()),
        };
        let j_encoded = jt.encode();
        let j_multiline = format!("{}\n{}", &j_encoded[..24], &j_encoded[24..]);
        let admit_payload = admit_request_payload(&j_multiline, MeshScope::Guest).unwrap();
        assert_eq!(
            parse_daemon_request(&admit_payload),
            Some(DaemonRequest::Admit { ticket: j_encoded.clone(), scope: MeshScope::Guest })
        );
        let j_url = format!("https://music.nikgob.com/pair#{j_encoded}");
        let admit_url_payload = admit_request_payload(&j_url, MeshScope::Owner).unwrap();
        assert_eq!(
            parse_daemon_request(&admit_url_payload),
            Some(DaemonRequest::Admit { ticket: j_encoded, scope: MeshScope::Owner })
        );
    }
}
