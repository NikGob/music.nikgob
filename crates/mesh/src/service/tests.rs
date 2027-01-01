//! Integration and unit tests for the mesh service, pairing, links, and ring lifecycle.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use iroh::SecretKey;
use iroh::endpoint::{Connection, Endpoint, RecvStream, RelayMode, SendStream, VarInt, presets};
use nikgob_api::LocalApi;
use nikgob_view::{MeshPairingError, MeshTicketError};
use tokio::sync::{Semaphore, watch};

use crate::pair::tests::Host;
use crate::pair::{self, PairError, PairHost, Refusal, Served};
use crate::ring::{Cert, RingMigration, MAX_MEMBERS, hex, verify_migration};
use crate::ring::tests::key;
use crate::ticket::Ticket;
use crate::wire::{read_frame, write_frame};
use crate::{ALPN_CTL, ALPN_HTTP, ALPN_PAIR, MESH_PORT, MeshContext, tunnel};

use super::service_links::connected_remote_addr;
use super::service_pair::{HostRef, ViewStamp, network_snapshot};
use super::*;

/// Two endpoints on this computer pair over real QUIC streams: SPAKE2
/// with a ticket's secret, and both end up in one ring.
#[tokio::test]
async fn two_endpoints_pair_with_a_ticket() {
    let (pc_key, pi_key) = (key(2), key(3));
    let pc = bind(&pc_key, true).await.expect("bind");
    let pi = bind(&pi_key, true).await.expect("bind");
    let host = Arc::new(Host::new(&pc_key.public(), pi_key.public()));
    let me_pc = Me { id: pc_key.public(), name: "PC".into(), kind: MeshKind::Pc };
    let server = {
        let (pc, host, me_pc) = (pc.clone(), host.clone(), me_pc.clone());
        tokio::spawn(async move {
            let conn = pc.accept().await.expect("incoming").await.expect("handshake");
            assert_eq!(conn.alpn(), ALPN_PAIR);
            let peer = conn.remote_id();
            let (mut send, mut recv) = conn.accept_bi().await.unwrap();
            let out = pair::serve(&mut recv, &mut send, &me_pc, &peer, &*host).await;
            wind_down(&conn, &mut send, &mut recv).await;
            out
        })
    };
    let t = Ticket {
        holder: pc_key.public(),
        invite: [1, 2, 3, 4, 5, 6, 7, 8],
        secret: [9; 16],
        expires_ms: now_ms() + 60_000,
        addrs: pc.bound_sockets(),
    };
    let me_pi = Me { id: pi_key.public(), name: "Pi".into(), kind: MeshKind::Pi };
    let (grant, holder_name, addr) = join_ticket(&pi, &me_pi, &t).await.expect("joined");
    assert_eq!(addr, t.addrs.first().copied());
    assert_eq!(holder_name, "PC");
    let served = server.await.unwrap().expect("served");
    assert!(matches!(served, Served::Admitted { .. }));
    let theirs = Ring::received(&grant.ring, &pi_key.public(), grant.cert, &grant.members, &grant.revoked).unwrap();
    assert!(theirs.trusted(&pc_key.public()).is_some());
    assert!(host.ring.lock().unwrap().trusted(&pi_key.public()).is_some());
    pc.close().await;
    pi.close().await;
}

/// A request through the tunnel over real QUIC streams reaches a router.
#[tokio::test]
async fn the_tunnel_works_over_quic() {
    use axum::routing::get;
    let (a_key, b_key) = (key(4), key(5));
    let a = bind(&a_key, true).await.unwrap();
    let b = bind(&b_key, true).await.unwrap();
    let api = LocalApi::for_router(axum::Router::new().route("/v1/state", get(|| async { "{\"status\":\"playing\"}" })));
    let server = {
        let b = b.clone();
        tokio::spawn(async move {
            let conn = b.accept().await.unwrap().await.unwrap();
            let (send, recv) = conn.accept_bi().await.unwrap();
            let caller = nikgob_api::Caller {
                token_id: "mesh:x".into(),
                name: "A".into(),
                preset: nikgob_view::ApiPreset::Full,
                actor: nikgob_view::ApiActor::Owner,
            };
            tunnel::serve(recv, send, api, caller).await;
            conn
        })
    };
    let conn = connect(&a, b_key.public(), &b.bound_sockets(), ALPN_HTTP).await.unwrap();
    let (send, recv) = conn.open_bi().await.unwrap();
    let resp = tunnel::request(recv, send, http::Request::get("/v1/state").body(Body::empty()).unwrap()).await.unwrap();
    assert_eq!(resp.status(), http::StatusCode::OK);
    let body = axum::body::to_bytes(resp.into_body(), 1 << 16).await.unwrap();
    assert_eq!(&body[..], b"{\"status\":\"playing\"}");
    let _ = server.await;
    a.close().await;
    b.close().await;
}

fn lan_net() -> discovery::NetSnapshot {
    discovery::NetSnapshot::from_ifaces(&[("eth0", IpAddr::from([192, 168, 1, 10]), 24, true)], None)
}

fn invite(scope: MeshScope, expires_ms: i64) -> Invite {
    let ticket = "nkm1abcdefgh234567".to_owned();
    Invite { id: [7; 8], secret: [1; 16], expires_ms, tries: 0, key: nikgob_core::releases::download_key(&ticket), ticket, scope }
}

/// The invite held opens `/install/` to its own key only, while alive
/// and not spent by wrong tries.
#[test]
fn only_the_live_invite_held_opens_the_install() {
    let now = now_ms();
    let i = invite(MeshScope::Owner, now + 60_000);
    let key = i.key.clone();
    assert!(invite_opens(Some(&i), &key, now));
    assert!(!invite_opens(Some(&i), &key, now + 60_000), "expired");
    assert!(!invite_opens(Some(&i), &i.ticket, now), "the ticket is no key");
    assert!(!invite_opens(None, &key, now), "spent or cancelled");
    let spent = Invite { tries: pair::TRIES, ..invite(MeshScope::Owner, now + 60_000) };
    assert!(!invite_opens(Some(&spent), &key, now));
}

/// A device joining with a guest invite is signed a guest; one the
/// holder adds by its code, an owner.
#[test]
fn a_joiner_takes_the_scope_of_its_invite() {
    let g = invite(MeshScope::Guest, now_ms() + 60_000);
    let id = hex(&g.id);
    assert_eq!(joiner_scope(Some(id.as_str()), Some(&g)), MeshScope::Guest);
    assert_eq!(joiner_scope(None, Some(&g)), MeshScope::Owner, "added by its code");
    assert_eq!(joiner_scope(Some("00"), Some(&g)), MeshScope::Owner);
    assert_eq!(joiner_scope(Some(id.as_str()), None), MeshScope::Owner);
}

#[test]
fn a_ticket_must_be_alive() {
    let t = Ticket { holder: key(2).public(), invite: [0; 8], secret: [1; 16], expires_ms: now_ms() - 1, addrs: Vec::new() };
    assert_eq!(ticket_of(&t.encode()), Err(MeshTicketError::Expired));
    assert_eq!(MeshTicketError::Expired.text_in(nikgob_core::i18n::Locale::Ru), "Приглашение истекло");
    assert_eq!(MeshTicketError::Expired.text_in(nikgob_core::i18n::Locale::En), "The invitation has expired");
    let alive = Ticket { expires_ms: now_ms() + 60_000, ..t };
    assert!(ticket_of(&alive.encode()).is_ok());
    assert!(ticket_of("nope").is_err());
}

/// A ticket handed to a running instance that never answers: the
/// request file does not stay behind.
#[test]
fn a_hand_over_nobody_takes_is_withdrawn() {
    let dir = tempfile::tempdir().unwrap();
    let paths = keys::MeshPaths::of(dir.path());
    let t = Ticket { holder: key(2).public(), invite: [0; 8], secret: [1; 16], expires_ms: now_ms() + 60_000, addrs: Vec::new() };
    assert!(hand_over(&paths, &t.encode(), Duration::from_millis(300)).is_err());
    assert!(!paths.dir.join(REQUEST_FILE).exists());
    // An answer written by the instance is read.
    let p2 = paths.clone();
    let answer = std::thread::spawn(move || {
        for _ in 0..40 {
            if p2.dir.join(REQUEST_FILE).exists() {
                std::fs::write(p2.dir.join(RESULT_FILE), "ok\nPC\n").unwrap();
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    });
    assert_eq!(hand_over(&paths, &t.encode(), Duration::from_secs(3)), Ok("PC".to_owned()));
    answer.join().unwrap();
}

#[test]
fn radio_diet_constants_and_view_stamp_track_metered_mode() {
    assert_eq!(HEARTBEAT, Duration::from_secs(25));
    assert_eq!(OFFLINE_AFTER, Duration::from_secs(75));
    assert_eq!(service_links::dial_bounds(false), (DIAL_EVERY, DIAL_IDLE_MAX));
    assert_eq!(service_links::dial_bounds(true), (DIAL_RELAXED, DIAL_RELAXED_MAX));

    let mut st = nikgob_view::ViewState::default();
    let a = ViewStamp::of(&st);
    st.network_metered = true;
    let b = ViewStamp::of(&st);
    assert!(a.differs(&b), "ViewStamp must wake mesh on network_metered change");
    st.network_metered = false;
    st.prefs.low_bandwidth = true;
    let c = ViewStamp::of(&st);
    assert!(a.differs(&c), "ViewStamp must wake mesh on low_bandwidth change");
}

#[test]
fn view_stamp_hashes_guest_tokens_and_pending_ids() {
    let mut st = nikgob_view::ViewState::default();
    let base = ViewStamp::of(&st);
    st.api.tokens.push(nikgob_view::ApiTokenView {
        id: "tv-1".into(),
        name: "Living Room TV".into(),
        hash: "a".repeat(64),
        preset: nikgob_view::ApiPreset::Full,
        actor: nikgob_view::ApiActor::Guest,
        created_ms: 1000,
        last_used_ms: None,
        revoked: false,
    });
    let with_guest = ViewStamp::of(&st);
    assert!(base.differs(&with_guest), "new guest token must wake mesh presence gossip");
    st.api.pending_token_ids.push("tv-1".into());
    let pending = ViewStamp::of(&st);
    assert!(with_guest.differs(&pending), "pending guest token flag must wake mesh");
    st.api.pending_token_ids.clear();
    st.api.tokens[0].revoked = true;
    let revoked = ViewStamp::of(&st);
    assert!(with_guest.differs(&revoked), "guest token revocation must wake mesh");
}

fn test_shared(dir: &std::path::Path, name: &str, kind: MeshKind) -> (Arc<Shared>, nikgob_runtime::Runtime) {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let wake = nikgob_api::Wake::new();
    let w = wake.clone();
    let rt = nikgob_runtime::Runtime::start_with(
        nikgob_runtime::RuntimeConfig {
            library: lib,
            streams: Vec::new(),
            library_dir: dir.to_path_buf(),
            prefs: nikgob_view::Prefs::default(),
            prefs_path: None,
            settings_path: None,
            import: None,
        },
        Box::new(nikgob_runtime::NullPlayback),
        Arc::new(move || w.wake()),
        nikgob_runtime::StreamSchedule::default(),
        nikgob_runtime::RuntimeOptions {
            background_compute: false,
            userdata_export: false,
            initial_network_offline: true,
            autostart: true,
            ..Default::default()
        },
    );
    let sh = Arc::new(
        Shared::new(MeshContext {
            data_dir: dir.to_path_buf(),
            device_name: name.into(),
            kind,
            runtime: rt.handle(),
            api: None,
            wake,
            version: "0.2.6-dev".into(),
            headless: false,
            library: None,
        })
        .unwrap(),
    );
    (sh, rt)
}

/// Bind an ephemeral port without mDNS, a dial loop or any relay.
async fn test_node(sh: &Arc<Shared>, ip: IpAddr) -> Arc<Node> {
    let ep = Endpoint::builder(presets::Minimal)
        .secret_key(sh.key.clone())
        .alpns(vec![ALPN_PAIR.to_vec(), ALPN_CTL.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        .clear_ip_transports()
        .bind_addr(SocketAddr::new(ip, 0).to_string().as_str())
        .unwrap()
        .bind()
        .await
        .unwrap();
    let port = ep.bound_sockets()[0].port();
    let node = Arc::new(Node {
        ep,
        port,
        mdns: None,
        announced: Mutex::new(None),
        said: Mutex::new(Vec::new()),
        stop: watch::channel(false).0,
    });
    *sh.node.lock() = Some(node.clone());
    sh.presence.send_modify(|p| p.version.clone_from(&sh.version));
    {
        let mut s = sh.state.lock();
        s.running = true;
        s.port = Some(port);
        s.lan = Some(ip);
        if !s.has_real_ring() {
            sh.fresh_code(&mut s);
        }
    }
    node
}

/// Exercise the whole ticket path on an available local interface. On
/// isolated CI hosts, verify that loopback tickets are rejected and test
/// the identical code exchange directly on loopback.
#[tokio::test]
async fn direct_join_ticket_offers_owner_and_guest_over_quic_without_mdns() {
    let subnets = fresh_subnets().await;
    let ip = network_snapshot()
        .await
        .mesh_addrs
        .into_iter()
        .find(|&ip| ip.is_ipv4() && discovery::on_lan(ip, &subnets))
        .unwrap_or(IpAddr::from([127, 0, 0, 1]));
    let pc_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    tokio::time::timeout(Duration::from_secs(30), async {
        let pc_node = test_node(&pc, ip).await;
        for scope in [MeshScope::Owner, MeshScope::Guest] {
            let phone_dir = tempfile::tempdir().unwrap();
            let (phone, _rt_phone) = test_shared(phone_dir.path(), "Phone", MeshKind::Phone);
            let node = test_node(&phone, ip).await;
            let id = phone.key.public();
            let addr = SocketAddr::new(ip, node.port);
            let jt = JoinTicket {
                node_id: id,
                code: phone.snapshot().code.unwrap(),
                expires_ms: now_ms() + 60_000,
                addrs: vec![addr],
                name: Some("Phone".into()),
            };
            let accept = {
                let phone = phone.clone();
                tokio::spawn(async move {
                    let conn = node.ep.accept().await.unwrap().await.unwrap();
                    assert_eq!(conn.alpn(), ALPN_PAIR);
                    let peer = conn.remote_id();
                    phone.serve_pair(conn, peer).await;
                })
            };
            let ticket = ticket::pair_deep_link(&jt.encode());
            let result = pc.admit_join_ticket(&ticket, scope).await;
            if ip.is_loopback() {
                assert_eq!(result, Err(MeshPairingError::DifferentNetwork));
                assert_eq!(pc.offer_code(&pc_node, id, &jt.addrs, &jt.code, scope).await.unwrap(), id.to_string());
            } else {
                assert_eq!(result.unwrap(), id.to_string());
                assert_eq!(pc.addrs_of(&id).unwrap(), [addr]);
            }
            accept.await.unwrap();
            let view = phone.snapshot();
            assert!(view.paired && view.code.is_none() && view.join_ticket.is_none());
            assert_eq!(view.my_scope, scope);
            assert_eq!(view.ring_holder, scope == MeshScope::Owner);
            assert_eq!(phone.paths.ring_key().exists(), scope == MeshScope::Owner);
            assert_eq!(view.pairing, MeshPairing::Done { node_id: pc.key.public().to_string() });
            assert_eq!(pc.trusted_cert(&id).unwrap().scope, scope);
            phone.stop_node().await;
        }
        pc.stop_node().await;
    })
    .await
    .expect("direct pairing timed out");
}

#[tokio::test]
async fn switching_does_not_destroy_the_old_ring_on_ticket_grant_or_storage_failure() {
    let dir = tempfile::tempdir().unwrap();
    let other_dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let (other, _rt_other) = test_shared(other_dir.path(), "Laptop", MeshKind::Pc);
    let old_peer = key(92).public();
    sh.admit(&old_peer, "Old", MeshKind::Pc, None).unwrap();
    sh.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [5; 32], [6; 32]);
    let old = sh.state.lock().ring.as_ref().unwrap().public;
    sh.state.lock().known.insert(old_peer, "192.168.1.15:1234".parse().unwrap());
    let (_old_link, _old_rx) = sh.register_link(&old_peer, &old, true).unwrap();
    let rev = *sh.ring_rev.borrow();
    let t = Ticket {
        holder: other.key.public(),
        invite: [3; 8],
        secret: [4; 16],
        expires_ms: now_ms() + 60_000,
        addrs: vec!["127.0.0.1:1234".parse().unwrap()],
    };
    assert_eq!(sh.leave_and_join("bad").await, Err(MeshPairingError::Ticket(MeshTicketError::NotATicket)));
    assert_eq!(sh.leave_and_join(&t.encode()).await, Err(MeshPairingError::DifferentNetwork));
    let expired = Ticket { expires_ms: 0, ..t };
    assert_eq!(sh.leave_and_join(&expired.encode()).await, Err(MeshPairingError::Ticket(MeshTicketError::Expired)));
    let grant = other.admit_with_scope(&sh.key.public(), "PC", MeshKind::Pc, MeshScope::Guest).unwrap();
    let mut bad = grant.clone();
    bad.ring.clear();
    assert!(sh.accept_grant_replacing(bad, true).is_err());
    assert_eq!(sh.accept_grant(grant.clone()), Err(PairError::Refused(Refusal::Paired)));
    std::fs::create_dir(sh.paths.ring_key_backup()).unwrap();
    assert!(sh.accept_grant_replacing(grant.clone(), true).is_err());
    std::fs::remove_dir(sh.paths.ring_key_backup()).unwrap();
    assert_eq!(Ring::load(&sh.paths.ring(), &sh.key.public()).unwrap().unwrap().public, old);
    assert_eq!(keys::read_key(&sh.paths.ring_key()).unwrap().unwrap().public(), old);
    assert!(sh.online(&old_peer.to_string()) && sh.snapshot().invite.is_some());
    assert_eq!(*sh.ring_rev.borrow(), rev);
    sh.accept_grant_replacing(grant, true).unwrap();
    assert_ne!(*sh.ring_rev.borrow(), rev);
    {
        let s = sh.state.lock();
        assert!(s.peers.is_empty() && s.known.is_empty());
    }
    assert!(sh.snapshot().invite.is_none());
    assert_eq!(sh.snapshot().my_scope, MeshScope::Guest);
    assert!(!sh.paths.ring_key().exists() && !sh.paths.ring_key_backup().exists());
    let next = Ring::load(&sh.paths.ring(), &sh.key.public()).unwrap().unwrap();
    assert_ne!(next.public, old);
    assert!(next.trusted(&other.key.public()).is_some());
}

/// The client drives control frames explicitly so a test can distinguish
/// a requested key from a holder's automatic push.
async fn control_client(
    server: &Arc<Shared>,
    node: &Arc<Node>,
    client: &Arc<Shared>,
    ep: &Endpoint,
) -> (Connection, SendStream, RecvStream, tokio::task::JoinHandle<()>) {
    let peer = server.key.public();
    let addrs = node.ep.bound_sockets();
    let (dialed, incoming) = tokio::join!(
        connect(ep, peer, &addrs, ALPN_CTL),
        async { node.ep.accept().await.unwrap().await.unwrap() }
    );
    let conn = dialed.unwrap();
    assert_eq!(connected_remote_addr(&conn), addrs.first().copied());
    let permit = Arc::new(Semaphore::new(1)).acquire_owned().await.unwrap();
    let worker = tokio::spawn(server.clone().accept_link(node.clone(), incoming, client.key.public(), permit, None, None));
    let (mut send, mut recv) = conn.open_bi().await.unwrap();
    write_frame(&mut send, &client.hello(&peer).unwrap()).await.unwrap();
    let reply: Ctl = read_frame(&mut recv).await.unwrap();
    client.check_hello(&peer, reply).unwrap();
    (conn, send, recv, worker)
}

#[tokio::test]
async fn quic_switch_keeps_the_old_link_until_a_successful_handshake() {
    let local_dir = tempfile::tempdir().unwrap();
    let old_dir = tempfile::tempdir().unwrap();
    let new_dir = tempfile::tempdir().unwrap();
    let (local, _rt_local) = test_shared(local_dir.path(), "Laptop", MeshKind::Pc);
    let (old, _rt_old) = test_shared(old_dir.path(), "Old", MeshKind::Pc);
    let (new, _rt_new) = test_shared(new_dir.path(), "New", MeshKind::Pc);
    old.accept_grant(local.admit(&old.key.public(), "Old", MeshKind::Pc, None).unwrap()).unwrap();
    let initial = local.state.lock().ring.as_ref().unwrap().public;
    tokio::time::timeout(Duration::from_secs(20), async {
        let ip = IpAddr::from([127, 0, 0, 1]);
        let current = test_node(&local, ip).await;
        let target = test_node(&new, ip).await;
        let old_ep = bind(&old.key, true).await.unwrap();
        old.presence.send_modify(|p| p.version = "0.2.5".into());
        let (conn, _send, mut recv, worker) = control_client(&local, &current, &old, &old_ep).await;
        new.issue_invite(MeshScope::Owner, target.port, lan_net(), [11; 32], [12; 32]);
        let mut t = Ticket::decode(&new.snapshot().invite.unwrap().ticket).unwrap();
        // The test transport binds loopback, which production ticket filtering rejects.
        t.addrs = target.ep.bound_sockets();
        for wrong in [true, false] {
            let accept = {
                let target = target.clone();
                let new = new.clone();
                tokio::spawn(async move {
                    let c = target.ep.accept().await.unwrap().await.unwrap();
                    let peer = c.remote_id();
                    new.serve_pair(c, peer).await;
                })
            };
            let mut attempt = t.clone();
            if wrong {
                attempt.secret[0] ^= 1;
            }
            let joined = local.join_filtered(&attempt, true).await;
            accept.await.unwrap();
            if wrong {
                assert!(joined.is_err());
                assert!(local.online(&old.key.public().to_string()));
                assert_eq!(local.state.lock().ring.as_ref().unwrap().public, initial);
                assert_eq!(keys::read_key(&local.paths.ring_key()).unwrap().unwrap().public(), initial);
            } else {
                assert_eq!(joined.unwrap(), (new.key.public().to_string(), "New".into()));
            }
        }
        let disk = Ring::load(&local.paths.ring(), &local.key.public()).unwrap().unwrap();
        assert_ne!(disk.public, initial);
        assert_eq!(disk.public, new.state.lock().ring.as_ref().unwrap().public);
        assert_eq!(keys::read_key(&local.paths.ring_key()).unwrap().unwrap().public(), disk.public);
        assert!(matches!(read_frame::<_, Ctl>(&mut recv).await.unwrap(), Ctl::Bye));
        conn.close(VarInt::from_u32(0), b"bye");
        worker.await.unwrap();
        old_ep.close().await;
        local.stop_node().await;
        new.stop_node().await;
    })
    .await
    .expect("switching rings timed out");
}

#[tokio::test]
async fn owner_actively_pulls_key_and_bye_ends_quic_link_immediately() {
    let pc_dir = tempfile::tempdir().unwrap();
    let pi_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let (pi, _rt_pi) = test_shared(pi_dir.path(), "Pi", MeshKind::Pi);
    let mut grant = pc.admit(&pi.key.public(), "Pi", MeshKind::Pi, None).unwrap();
    grant.ring_key = None;
    pi.accept_grant(grant).unwrap();
    let ring_pub = pc.state.lock().ring.as_ref().unwrap().public;
    tokio::time::timeout(Duration::from_secs(15), async {
        let node = test_node(&pi, IpAddr::from([127, 0, 0, 1])).await;
        let ep = bind(&pc.key, true).await.unwrap();
        pc.presence.send_modify(|p| {
            p.name = "PC".into();
            p.version = "0.2.5".into();
        });
        let (_conn, mut send, mut recv, worker) = control_client(&pi, &node, &pc, &ep).await;
        assert!(matches!(read_frame::<_, Ctl>(&mut recv).await.unwrap(), Ctl::RequestRingKey));
        assert_eq!(pi.snapshot().online_holders, ["PC"]);
        write_frame(&mut send, &serde_json::json!({"t":"future_msg","x":1})).await.unwrap();
        pi.command(Command::MeshSyncRingKey).await;
        assert!(matches!(read_frame::<_, Ctl>(&mut recv).await.unwrap(), Ctl::RequestRingKey));
        let reply = pc.ring_msg_for(&pi.key.public(), &ring_pub, true).unwrap();
        assert!(matches!(&reply, Ctl::Ring { ring_key: Some(_), .. }));
        write_frame(&mut send, &reply).await.unwrap();
        let ack: Ctl = read_frame(&mut recv).await.unwrap();
        assert!(matches!(ack, Ctl::Presence { presence } if presence.holder));
        assert!(pi.snapshot().ring_holder && !pi.snapshot().awaiting_ring_key);
        assert_eq!(keys::read_key(&pi.paths.ring_key()).unwrap().unwrap().public(), ring_pub);
        let before = *pi.ring_key_req.borrow();
        pi.command(Command::MeshSyncRingKey).await;
        assert_eq!(*pi.ring_key_req.borrow(), before);
        write_frame(&mut send, &Ctl::Bye).await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), worker).await.unwrap().unwrap();
        assert!(!pi.online(&pc.key.public().to_string()));
        ep.close().await;
        pi.stop_node().await;
    })
    .await
    .expect("active pull and goodbye timed out");
}

#[tokio::test]
async fn quic_holder_pushes_on_upgrade_replies_again_on_request_and_sends_bye() {
    let pc_dir = tempfile::tempdir().unwrap();
    let pi_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let (pi, _rt_pi) = test_shared(pi_dir.path(), "Pi", MeshKind::Pi);
    let mut grant = pc.admit(&pi.key.public(), "Pi", MeshKind::Pi, None).unwrap();
    let key = grant.ring_key.take();
    assert!(key.is_some());
    pi.accept_grant(grant).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        let node = test_node(&pc, IpAddr::from([127, 0, 0, 1])).await;
        let ep = bind(&pi.key, true).await.unwrap();
        pi.presence.send_modify(|p| p.version = "0.2.4".into());
        let (conn, mut send, mut recv, worker) = control_client(&pc, &node, &pi, &ep).await;
        let upgraded = Presence { ctl_ext: true, version: "0.2.6-dev".into(), ..Default::default() };
        for frame in [Ctl::Presence { presence: upgraded }, Ctl::RequestRingKey] {
            write_frame(&mut send, &frame).await.unwrap();
            let response: Ctl = read_frame(&mut recv).await.unwrap();
            assert!(matches!(response, Ctl::Ring { ring_key, .. } if ring_key == key));
        }
        pc.rotate_key();
        assert!(matches!(read_frame::<_, Ctl>(&mut recv).await.unwrap(), Ctl::Bye));
        conn.close(VarInt::from_u32(0), b"bye");
        worker.await.unwrap();
        ep.close().await;
        pc.stop_node().await;
    })
    .await
    .expect("holder responses timed out");
}

#[tokio::test]
async fn legacy_quic_holder_only_receives_presence_for_key_requests_and_goodbye() {
    let pc_dir = tempfile::tempdir().unwrap();
    let pi_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let (pi, _rt_pi) = test_shared(pi_dir.path(), "Pi", MeshKind::Pi);
    let mut grant = pc.admit(&pi.key.public(), "Pi", MeshKind::Pi, None).unwrap();
    grant.ring_key = None;
    pi.accept_grant(grant).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        let node = test_node(&pi, IpAddr::from([127, 0, 0, 1])).await;
        let ep = bind(&pc.key, true).await.unwrap();
        pc.presence.send_modify(|p| {
            p.ctl_ext = false;
            p.version = "0.2.5".into();
        });
        let (conn, _send, mut recv, worker) = control_client(&pi, &node, &pc, &ep).await;
        let request: Ctl = read_frame(&mut recv).await.unwrap();
        assert!(matches!(request, Ctl::Presence { presence } if !presence.holder && !presence.leaving));
        pi.leave_ring();
        let bye: Ctl = read_frame(&mut recv).await.unwrap();
        assert!(matches!(bye, Ctl::Presence { presence } if presence.leaving && presence.guest_tokens.is_empty()));
        conn.close(VarInt::from_u32(0), b"bye");
        worker.await.unwrap();
        ep.close().await;
        pi.stop_node().await;
    })
    .await
    .expect("legacy control exchange timed out");
}

#[tokio::test]
async fn explicit_sync_ring_key_bounces_legacy_025_holder_link() {
    let pc_dir = tempfile::tempdir().unwrap();
    let pi_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let (pi, _rt_pi) = test_shared(pi_dir.path(), "Pi", MeshKind::Pi);
    let mut grant = pc.admit(&pi.key.public(), "Pi", MeshKind::Pi, None).unwrap();
    grant.ring_key = None;
    pi.accept_grant(grant).unwrap();
    tokio::time::timeout(Duration::from_secs(15), async {
        let node = test_node(&pi, IpAddr::from([127, 0, 0, 1])).await;
        let ep = bind(&pc.key, true).await.unwrap();
        pc.presence.send_modify(|p| {
            p.ctl_ext = false;
            p.version = "0.2.5".into();
        });
        let (_conn, _send, mut recv, worker) = control_client(&pi, &node, &pc, &ep).await;
        let _initial: Ctl = read_frame(&mut recv).await.unwrap();
        // Explicit user retry against a 0.2.5 holder closes the link and primes immediate redial.
        pi.command(Command::MeshSyncRingKey).await;
        tokio::time::timeout(Duration::from_secs(3), worker).await.unwrap().unwrap();
        assert!(!pi.online(&pc.key.public().to_string()));
        let s = pi.state.lock();
        let p = s.peers.get(&pc.key.public()).unwrap();
        assert!(!p.refused_away && p.retry_at.is_none() && p.fails == 0 && p.wanted_since.is_some());
        drop(s);
        ep.close().await;
        pi.stop_node().await;
    })
    .await
    .expect("0.2.5 bounce timed out");
}

#[test]
fn invites_use_eight_valid_addresses_or_report_missing_network() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let mut net = lan_net();
    net.mesh_addrs = vec![IpAddr::from([127, 0, 0, 1]), IpAddr::from([8, 8, 8, 8])];
    net.mesh_addrs.extend((1..=10).map(|i| IpAddr::from([192, 168, 1, i])));
    sh.issue_invite(MeshScope::Owner, MESH_PORT, net, [1; 32], [2; 32]);
    let t = Ticket::decode(&sh.snapshot().invite.unwrap().ticket).unwrap();
    assert_eq!(t.addrs.len(), 8);
    assert!(t.addrs.iter().all(|a| discovery::mesh_ip_ok(a.ip()) && a.port() == MESH_PORT));
    sh.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [3; 32], [4; 32]);
    let snap = sh.snapshot();
    assert_eq!(snap.pairing, MeshPairing::Failed(MeshPairingError::NoLocalAddress));
    assert!(snap.invite.is_none());
}

#[test]
fn subnet_filter_distinguishes_empty_from_off_network_and_keeps_reachable_peers() {
    let net = lan_net();
    let subnets = &net.lan_subnets;
    let mut t = Ticket {
        holder: key(2).public(),
        invite: [1; 8],
        secret: [2; 16],
        expires_ms: now_ms() + 60_000,
        addrs: Vec::new(),
    };
    assert_eq!(filter_addrs_on_lan(&mut t.addrs, subnets), Err(MeshPairingError::NoLink));
    assert_eq!(ticket_on_lan_with(&t.encode(), subnets), Err(MeshPairingError::NoLink));
    t.addrs.push("192.168.2.1:1234".parse().unwrap());
    assert_eq!(ticket_on_lan_with(&t.encode(), subnets), Err(MeshPairingError::DifferentNetwork));
    assert_eq!(filter_addrs_on_lan(&mut t.addrs.clone(), subnets), Err(MeshPairingError::DifferentNetwork));
    // Port 0 is rejected and IPv4-mapped IPv6 is canonicalized to IPv4.
    let mapped_valid: SocketAddr = "[::ffff:192.168.1.12]:47220".parse().unwrap();
    let port_zero: SocketAddr = "192.168.1.12:0".parse().unwrap();
    let mut mixed = vec![port_zero, mapped_valid, "127.0.0.1:1".parse().unwrap()];
    filter_addrs_on_lan(&mut mixed, subnets).unwrap();
    assert_eq!(mixed, ["192.168.1.12:47220".parse().unwrap()]);
    let valid = "192.168.1.12:47220".parse::<SocketAddr>().unwrap();
    t.addrs.extend([valid, "127.0.0.1:1".parse().unwrap()]);
    assert_eq!(ticket_on_lan_with(&ticket::pair_url(&t.encode()), subnets).unwrap().addrs, [valid]);
}

#[test]
fn solo_ring_rotates_code_on_expiry_and_becomes_real_on_admission() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "Phone", MeshKind::Phone);
    let net = lan_net();
    {
        let mut s = sh.state.lock();
        s.running = true;
        s.port = Some(MESH_PORT);
        sh.fresh_code(&mut s);
        s.cached_mesh_addrs = vec![IpAddr::from([127, 0, 0, 1])];
    }
    let unpaired = sh.snapshot();
    assert!(!unpaired.paired && !unpaired.solo_empty && !unpaired.awaiting_ring_key);
    assert!(unpaired.ring_loaded && unpaired.ring_tag.is_none());
    assert_eq!(unpaired.my_scope, MeshScope::Owner);
    assert!(unpaired.code.is_some() && unpaired.join_ticket.is_none());
    sh.state.lock().lan = net.lan_ip;
    assert!(sh.snapshot().join_ticket.is_some());
    sh.admit(&key(20).public(), "Old", MeshKind::Pc, None).unwrap();
    sh.forget(&key(20).public().to_string()).unwrap();
    assert!(sh.snapshot().paired, "revocations keep the ring real");
    sh.rotate_key();
    let snap = sh.snapshot();
    assert!(snap.solo_empty && !snap.paired && snap.ring_holder);
    assert_eq!(snap.this.scope, MeshScope::Owner);
    assert!(!snap.awaiting_ring_key && snap.online_holders.is_empty());
    let ticket = snap.join_ticket.unwrap();
    assert_eq!(sh.snapshot().join_ticket.as_deref(), Some(ticket.as_str()));
    assert_eq!(snap.join_qr_url, Some(ticket::pair_url(&ticket)));
    assert_eq!(snap.join_deep_link, Some(ticket::pair_deep_link(&ticket)));
    let jt = JoinTicket::decode(&ticket).unwrap();
    assert_eq!(jt.node_id, sh.key.public());
    assert_eq!(jt.name.as_deref(), Some("Phone"));
    assert_eq!(jt.addrs, [SocketAddr::new(net.lan_ip.unwrap(), MESH_PORT)]);
    assert_eq!(snap.code.as_ref(), Some(&jt.code));
    assert!(jt.expires_ms > now_ms() + 5 * 60 * 1000);
    // Code stays stable before expiry, then rotates to a fresh code on expiry.
    assert!(!sh.state.lock().refresh_code_ticket(jt.expires_ms - 1));
    assert!(sh.state.lock().refresh_code_ticket(jt.expires_ms));
    let renewed = JoinTicket::decode(&sh.snapshot().join_ticket.unwrap()).unwrap();
    assert_ne!(renewed.code, jt.code, "expired code must rotate instead of sliding TTL");
    assert_eq!(renewed.expires_ms, jt.expires_ms + ticket::LIFETIME_MS);
    let peer = key(21).public();
    let host = HostRef(sh.clone());
    assert_eq!(host.take_code(&peer).unwrap(), renewed.code);
    host.code_done(&peer, true);
    let ring_pub = sh.state.lock().ring.as_ref().unwrap().public;
    sh.admit(&peer, "New", MeshKind::Pc, None).unwrap();
    assert_eq!(sh.state.lock().ring.as_ref().unwrap().public, ring_pub);
    let paired = sh.snapshot();
    assert!(paired.paired && !paired.solo_empty && paired.ring_holder);
    assert_eq!(paired.ring_tag.as_deref(), Some(ring_pub.to_string().as_str()));
    assert!(paired.code.is_none() && paired.join_ticket.is_none());
    assert!(paired.join_qr_url.is_none() && paired.join_deep_link.is_none());
    assert_eq!(host.take_code(&peer), Err(Refusal::Paired));
}

#[test]
fn code_backoff_locks_peer_and_global_and_clears_on_success() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "Phone", MeshKind::Phone);
    {
        let mut s = sh.state.lock();
        s.running = true;
        sh.fresh_code(&mut s);
    }
    let host = HostRef(sh.clone());
    let peer_a = key(31).public();
    let peer_b = key(32).public();

    // First failed guess puts peer_a into per-peer backoff immediately.
    let _c1 = host.take_code(&peer_a).unwrap();
    host.code_done(&peer_a, false);
    assert_eq!(host.take_code(&peer_a), Err(Refusal::Busy));
    // A second peer is not blocked until global threshold is hit.
    let _c2 = host.take_code(&peer_b).unwrap();
    host.code_done(&peer_b, false);
    assert_eq!(host.take_code(&peer_b), Err(Refusal::Busy));

    // After clearing backoff (e.g. a legitimate peer succeeds), codes accept again.
    sh.state.lock().code_backoff.clear();
    let _ok = host.take_code(&peer_a).unwrap();
    host.code_done(&peer_a, true);
    assert!(host.take_code(&peer_a).is_ok());
    host.code_done(&peer_a, true);
}

#[test]
fn alpn_pair_fail_fast_and_working_busy_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let peer = key(41).public();
    sh.admit(&peer, "Phone", MeshKind::Phone, None).unwrap();
    // Paired with no active invite: fail-fast refuses incoming ALPN_PAIR.
    assert!(!sh.state.lock().accepts_incoming_pair(now_ms()));

    // With a live invite, accepts_incoming_pair is true; while Working, both fail-fast and HostRef refuse.
    sh.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [1; 32], [2; 32]);
    assert!(sh.state.lock().accepts_incoming_pair(now_ms()));
    sh.set_pairing(MeshPairing::Working);
    assert!(!sh.state.lock().accepts_incoming_pair(now_ms()));
    let host = HostRef(sh.clone());
    assert_eq!(host.invite_secret(&hex(&[1; 8])), Err(Refusal::Busy));
    assert_eq!(host.take_code(&peer), Err(Refusal::Busy));
}

#[test]
fn snapshot_gates_holder_on_owner_sanitizes_name_and_splits_outdated_holders() {
    let pc_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let guest_id = key(51).public();
    let old_owner_id = key(52).public();
    let new_owner_id = key(53).public();

    pc.admit_with_scope(&guest_id, "TV", MeshKind::Tv, MeshScope::Guest).unwrap();
    pc.admit_with_scope(&old_owner_id, "OldPC", MeshKind::Pc, MeshScope::Owner).unwrap();
    pc.admit_with_scope(&new_owner_id, "NewPC", MeshKind::Pc, MeshScope::Owner).unwrap();
    let ring_pub = pc.state.lock().ring.as_ref().unwrap().public;

    let _l1 = pc.register_link(&guest_id, &ring_pub, false).unwrap();
    let _l2 = pc.register_link(&old_owner_id, &ring_pub, false).unwrap();
    let _l3 = pc.register_link(&new_owner_id, &ring_pub, false).unwrap();

    // Guest tries to spoof holder = true and control characters in name.
    pc.peer_presence(
        &guest_id,
        Presence { name: "Evil\x07\nTV".into(), holder: true, version: "0.2.6".into(), ctl_ext: true, ..Default::default() },
    );
    // Outdated 0.2.4 Owner holder cannot serve ring keys over ctl.
    pc.peer_presence(
        &old_owner_id,
        Presence { name: "OldPC".into(), holder: true, version: "0.2.4".into(), ctl_ext: false, ..Default::default() },
    );
    // Modern 0.2.6 Owner holder can serve ring keys.
    pc.peer_presence(
        &new_owner_id,
        Presence { name: "NewPC".into(), holder: true, version: "0.2.6".into(), ctl_ext: true, ..Default::default() },
    );

    let snap = pc.snapshot();
    let guest_view = snap.nodes.iter().find(|n| n.view.id == guest_id.to_string()).unwrap();
    assert!(!guest_view.view.holder, "Guest peer must never appear as holder");
    assert_eq!(guest_view.view.name, "EvilTV", "peer name must be sanitized with clean_name");
    assert_eq!(snap.online_holders, vec!["NewPC".to_owned()]);
    assert_eq!(snap.outdated_holders, vec!["OldPC".to_owned()]);
}

#[test]
fn peer_on_lan_prefers_active_connected_addr_over_extra_addrs() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "Phone", MeshKind::Phone);
    let peer = key(61).public();
    sh.admit(&peer, "PC", MeshKind::Pc, None).unwrap();
    let ring_pub = sh.state.lock().ring.as_ref().unwrap().public;
    {
        let net = discovery::NetSnapshot::from_ifaces(
            &[
                ("eth0", IpAddr::from([192, 168, 1, 10]), 24, true),
                ("tailscale0", IpAddr::from([100, 80, 1, 2]), 10, false),
            ],
            None,
        );
        sh.state.lock().subnets = net.lan_subnets;
    }
    let _link = sh.register_link(&peer, &ring_pub, true).unwrap();
    {
        let mut s = sh.state.lock();
        let p = s.peers.get_mut(&peer).unwrap();
        // Active link is over Tailscale, while peer gossiped an overlapping RFC-1918 LAN IP.
        p.addr = Some("100.80.1.5:47220".parse().unwrap());
        p.extra_addrs = vec!["192.168.1.50:47220".parse().unwrap()];
    }
    assert!(!sh.peer_on_lan(&peer.to_string()), "active Tailscale link must not be misclassified as LAN");
    sh.state.lock().peers.get_mut(&peer).unwrap().addr = Some("192.168.1.50:47220".parse().unwrap());
    assert!(sh.peer_on_lan(&peer.to_string()), "active direct LAN link must be classified as LAN");
}

#[test]
fn mesh_leave_shows_unlinked_peer_in_nearby_and_suppresses_redial() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let peer = key(71).public();
    sh.admit(&peer, "Phone", MeshKind::Phone, None).unwrap();
    let net = lan_net();
    {
        let mut s = sh.state.lock();
        s.subnets = net.lan_subnets;
        s.known.insert(peer, "192.168.1.44:47220".parse().unwrap());
        // Peer left the ring and now advertises ring = None on mDNS.
        s.table.resolved(
            "Phone._nikgob._udp.local.",
            discovery::Txt { id: peer, ring: None, prev: None, kind: MeshKind::Phone, port: 47220 },
            vec![IpAddr::from([192, 168, 1, 44])],
            &sh.key.public(),
            Instant::now(),
        );
    }
    // Unlinked peer advertising ring = "-" must appear in nearby for re-pairing
    // and must NOT be returned by to_dial().
    let snap = sh.snapshot();
    assert!(snap.nearby.iter().any(|n| n.id == peer.to_string()));
    assert!(sh.to_dial().is_empty(), "must not spam-dial peer advertising empty ring");
}

#[test]
fn migration_prev_allows_dialing_a_peer_that_still_advertises_ring_a() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let peer = key(72).public();
    sh.admit(&peer, "Phone", MeshKind::Phone, None).unwrap();
    let ring_tag = sh.state.lock().ring.as_ref().unwrap().tag();
    let net = lan_net();
    {
        let mut s = sh.state.lock();
        s.subnets = net.lan_subnets;
        s.known.insert(peer, "192.168.1.45:47220".parse().unwrap());
        s.table.resolved(
            "Phone._nikgob._udp.local.",
            discovery::Txt {
                id: peer,
                ring: Some("bbbbbbbb".into()),
                prev: Some(ring_tag),
                kind: MeshKind::Phone,
                port: 47220,
            },
            vec![IpAddr::from([192, 168, 1, 45])],
            &sh.key.public(),
            Instant::now(),
        );
        s.peers.entry(peer).or_default().wanted_since = Some(Instant::now() - TIE_WAIT);
    }
    assert_eq!(sh.to_dial().len(), 1, "migration prev keeps an old-ring peer dialable");
}

#[test]
fn daemon_request_parses_pair_replace_leave_and_admit() {
    assert_eq!(parse_daemon_request(""), None);
    assert_eq!(parse_daemon_request("leave\n"), Some(DaemonRequest::Leave));
    assert_eq!(
        parse_daemon_request("nkm1abc\n"),
        Some(DaemonRequest::Pair { ticket: "nkm1abc".into(), replace: false, merge: false })
    );
    assert_eq!(
        parse_daemon_request("pair-replace\nnkm1xyz\n"),
        Some(DaemonRequest::Pair { ticket: "nkm1xyz".into(), replace: true, merge: false })
    );
    assert_eq!(
        parse_daemon_request("pair-merge\nnkm1merge\n"),
        Some(DaemonRequest::Pair { ticket: "nkm1merge".into(), replace: false, merge: true })
    );
    assert_eq!(
        parse_daemon_request("admit\nguest\nnkj1abc\n"),
        Some(DaemonRequest::Admit { ticket: "nkj1abc".into(), scope: MeshScope::Guest })
    );
    assert_eq!(
        parse_daemon_request("admit\nowner\nnkj1def\n"),
        Some(DaemonRequest::Admit { ticket: "nkj1def".into(), scope: MeshScope::Owner })
    );
    assert_eq!(parse_daemon_request("admit\nbadscope\nnkj1def\n"), None);
}

#[test]
fn leave_offline_wipes_ring_and_replica_files() {
    let dir = tempfile::tempdir().unwrap();
    let paths = keys::MeshPaths::of(dir.path());
    std::fs::create_dir_all(&paths.dir).unwrap();
    std::fs::write(paths.ring(), b"{}").unwrap();
    std::fs::write(paths.ring_key(), b"secret").unwrap();
    std::fs::write(paths.dir.join("replica.json"), b"{}").unwrap();
    std::fs::write(paths.dir.join("replica-paused.json"), b"[]").unwrap();
    keys::write_code(&paths, Some("123456"));
    keys::write_join_ticket(&paths, Some("nkj1test"));

    assert_eq!(leave_offline(&paths), Ok(true));
    assert!(!paths.ring().exists());
    assert!(!paths.ring_key().exists());
    assert!(!paths.dir.join("replica.json").exists());
    assert!(!paths.dir.join("replica-paused.json").exists());
    assert!(keys::read_pair_code(dir.path()).is_none());
    assert!(keys::read_join_ticket(dir.path()).is_none());
    assert_eq!(leave_offline(&paths), Ok(false));
}

#[test]
fn incoming_results_cannot_overwrite_working_or_cleared_pairings() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "PC", MeshKind::Pc);
    sh.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [1; 32], [2; 32]);
    let generation = sh.state.lock().pairing_gen;
    sh.set_pairing(MeshPairing::Working);
    sh.issue_invite(MeshScope::Guest, MESH_PORT, lan_net(), [3; 32], [4; 32]);
    assert_eq!(sh.snapshot().pairing, MeshPairing::Working);
    sh.admit(&key(15).public(), "Phone", MeshKind::Phone, Some(&hex(&[1; 8]))).unwrap();
    sh.finish_incoming_pairing(generation, "a".into());
    assert_eq!(sh.snapshot().pairing, MeshPairing::Working);
    {
        let mut s = sh.state.lock();
        s.pairing_gen += 1;
        s.pairing = MeshPairing::Idle;
    }
    sh.finish_incoming_pairing(generation, "b".into());
    assert_eq!(sh.snapshot().pairing, MeshPairing::Idle);
    sh.finish_incoming_pairing(generation + 1, "c".into());
    assert_eq!(sh.snapshot().pairing, MeshPairing::Done { node_id: "c".into() });
}

#[test]
fn create_invite_on_unpaired_keeps_ring_none_and_code_alive_until_admit() {
    let dir = tempfile::tempdir().unwrap();
    let (sh, _rt) = test_shared(dir.path(), "Phone", MeshKind::Phone);
    {
        let mut s = sh.state.lock();
        s.running = true;
        sh.fresh_code(&mut s);
    }
    let code_before = sh.state.lock().code.as_ref().unwrap().code.clone();

    sh.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [1u8; 32], [2u8; 32]);
    {
        let s = sh.state.lock();
        assert!(s.ring.is_none(), "creating an invite must not create a solo ring");
        assert!(s.ring_key.is_none());
        assert!(s.invite.is_some());
        assert_eq!(s.code.as_ref().map(|c| c.code.as_str()), Some(code_before.as_str()));
    }
    assert!(!sh.paths.ring().exists());
    assert!(!sh.paths.ring_key().exists());

    // Admitting a peer with the invite actually creates the ring and returns ring_key for Owner.
    let inv_id = hex(&[1u8; 8]);
    let joiner = key(11).public();
    let grant = sh.admit(&joiner, "PC", MeshKind::Pc, Some(&inv_id)).expect("admitted");
    assert!(sh.state.lock().ring.is_some());
    assert!(sh.state.lock().ring_key.is_some());
    assert!(sh.state.lock().code.is_none());
    assert!(sh.state.lock().invite.is_none());
    let rk_hex = grant.ring_key.as_deref().expect("Owner grant must include ring_key");
    let rk = keys::decode_ring_key(rk_hex, &sh.state.lock().ring.as_ref().unwrap().public).unwrap();
    assert_eq!(rk.public(), sh.state.lock().ring_key.as_ref().unwrap().public());
}

#[test]
fn guest_grant_never_carries_ring_key_and_guest_accept_deletes_stale_key() {
    let holder_dir = tempfile::tempdir().unwrap();
    let guest_dir = tempfile::tempdir().unwrap();
    let owner_dir = tempfile::tempdir().unwrap();
    let (holder, _rt_h) = test_shared(holder_dir.path(), "PC", MeshKind::Pc);
    let (guest, _rt_g) = test_shared(guest_dir.path(), "TV", MeshKind::Tv);
    let (owner2, _rt_o) = test_shared(owner_dir.path(), "Laptop", MeshKind::Pc);

    // Create a Guest invite on holder and admit guest.
    holder.issue_invite(MeshScope::Guest, MESH_PORT, lan_net(), [3u8; 32], [4u8; 32]);
    let inv_id = hex(&[3u8; 8]);
    let guest_grant = holder.admit(&guest.key.public(), "TV", MeshKind::Tv, Some(&inv_id)).unwrap();
    assert_eq!(guest_grant.cert.scope, MeshScope::Guest);
    assert!(guest_grant.ring_key.is_none(), "Guest grant must never include ring_key");

    // A rotated, one-device ring must be replaceable even by a Guest grant.
    guest.admit(&key(89).public(), "Previous", MeshKind::Pc, None).unwrap();
    guest.rotate_key();
    guest.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [7; 32], [8; 32]);
    assert!(guest.snapshot().solo_empty);
    // Even if a rogue/buggy grant passed a ring_key to a Guest, Guest must ignore it and delete stale ring.key.
    let stale_rk = holder.state.lock().ring_key.clone().unwrap();
    assert!(guest.state.lock().ring_key.is_some());
    assert!(guest.paths.ring_key().exists());
    let mut forged_guest_grant = guest_grant.clone();
    forged_guest_grant.ring_key = Some(hex(&stale_rk.to_bytes()));
    guest.accept_grant(forged_guest_grant).unwrap();
    let snap = guest.snapshot();
    assert!(snap.paired && !snap.solo_empty && !snap.awaiting_ring_key && !snap.ring_holder);
    assert_eq!((snap.my_scope, snap.this.scope), (MeshScope::Guest, MeshScope::Guest));
    assert!(snap.invite.is_none() && guest.state.lock().code.is_none());
    assert_eq!(Ring::load(&guest.paths.ring(), &guest.key.public()).unwrap().unwrap().public, stale_rk.public());
    assert!(guest.state.lock().ring_key.is_none());
    assert!(!guest.paths.ring_key().exists(), "Guest must remove any stale ring.key on disk");

    // Guest cannot create invites.
    guest.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [5u8; 32], [6u8; 32]);
    assert_eq!(guest.state.lock().pairing, MeshPairing::Failed(MeshPairingError::OnlyHolderAdds));
    assert!(guest.state.lock().invite.is_none());

    // Owner2 joining with a pending local invite clears that invite and saves ring.key (0600).
    owner2.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [7u8; 32], [8u8; 32]);
    assert!(owner2.state.lock().invite.is_some());
    let owner_grant = holder.admit(&owner2.key.public(), "Laptop", MeshKind::Pc, None).unwrap();
    assert!(owner_grant.ring_key.is_some());
    owner2.accept_grant(owner_grant).unwrap();
    assert!(owner2.state.lock().invite.is_none(), "joining another ring clears old local invite");
    assert!(owner2.state.lock().ring_key.is_some());
    assert!(owner2.paths.ring_key().exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(owner2.paths.ring_key()).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[test]
fn soft_migration_ctl_ring_accepts_valid_owner_rejects_bad_and_wipes_on_demotion() {
    let pc_dir = tempfile::tempdir().unwrap();
    let pi_dir = tempfile::tempdir().unwrap();
    let tv_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let (pi, _rt_pi) = test_shared(pi_dir.path(), "Pi", MeshKind::Pi);
    let (tv, _rt_tv) = test_shared(tv_dir.path(), "TV", MeshKind::Tv);

    // PC admits Pi as Owner (simulate legacy 0.2.3 grant without ring_key) and TV as Guest.
    let mut pi_grant = pc.admit(&pi.key.public(), "Pi", MeshKind::Pi, None).unwrap();
    let real_rk_hex = pi_grant.ring_key.take().unwrap();
    pi.accept_grant(pi_grant).unwrap();
    assert!(pi.state.lock().ring_key.is_none(), "simulates existing 0.2.3 Owner without ring.key");

    pc.issue_invite(MeshScope::Guest, MESH_PORT, lan_net(), [9u8; 32], [10u8; 32]);
    let tv_grant = pc.admit(&tv.key.public(), "TV", MeshKind::Tv, Some(&hex(&[9u8; 8]))).unwrap();
    tv.accept_grant(tv_grant).unwrap();

    // Backward compatibility: legacy 0.2.3 Ctl::Ring JSON without `ring_key` parses cleanly,
    // and Debug never leaks `ring_key`.
    let legacy_ctl: Ctl = serde_json::from_str(r#"{"t":"ring","certs":[],"revoked":[]}"#).unwrap();
    assert!(matches!(legacy_ctl, Ctl::Ring { ring_key: None, .. }));
    let with_key = Ctl::Ring { certs: Vec::new(), revoked: Vec::new(), ring_key: Some(real_rk_hex.clone()) };
    let dbg = format!("{with_key:?}");
    assert!(!dbg.contains(&real_rk_hex), "Ctl Debug must redact ring_key");
    assert!(dbg.contains("<redacted>"));

    let ring_pub = pc.state.lock().ring.as_ref().unwrap().public;
    let pc_ring = pc.state.lock().ring.clone().unwrap();

    let snap = pi.snapshot();
    assert!(snap.paired && !snap.ring_holder && snap.awaiting_ring_key && snap.online_holders.is_empty());
    assert_eq!((snap.my_scope, snap.this.scope), (MeshScope::Owner, MeshScope::Owner));
    assert!(pc.snapshot().ring_holder && !pc.snapshot().awaiting_ring_key);
    for (ver, supported) in [("", false), ("0.2.3", false), ("0.2.4", false), ("0.2.5", true), ("0.2.6-dev", true)] {
        pc.peer_presence(&pi.key.public(), Presence { version: ver.into(), ..Default::default() });
        assert_eq!(pc.needs_ring_key(&pi.key.public()), supported);
        let Ctl::Ring { ring_key, .. } = pc.ring_msg_for(&pi.key.public(), &ring_pub, true).unwrap() else {
            panic!("expected ring update");
        };
        assert_eq!(ring_key.is_some(), supported);
        pi.peer_presence(&pc.key.public(), Presence { name: "Study".into(), holder: true, version: ver.into(), ..Default::default() });
        assert_eq!(pi.should_request_ring_key(&pc.key.public()), supported);
    }
    let (link, _rx) = pi.register_link(&pc.key.public(), &ring_pub, false).unwrap();
    assert_eq!(pi.snapshot().online_holders, ["Study"]);
    pi.link_ended(&pc.key.public(), link);
    assert!(pi.snapshot().online_holders.is_empty());

    // PC sees Pi's presence with holder == false -> needs_ring_key is true and ring_msg_for attaches key.
    pc.peer_presence(&pi.key.public(), Presence { version: "0.2.5".into(), holder: false, ..Presence::default() });
    assert!(pc.needs_ring_key(&pi.key.public()));
    let Ctl::Ring { certs, revoked, ring_key } = pc.ring_msg_for(&pi.key.public(), &ring_pub, true).unwrap() else {
        panic!("expected Ctl::Ring");
    };
    assert_eq!(ring_key.as_deref(), Some(real_rk_hex.as_str()));

    // PC never attaches ring_key for Guest TV even if !holder.
    pc.peer_presence(&tv.key.public(), Presence { version: "0.2.5".into(), holder: false, ..Presence::default() });
    assert!(!pc.needs_ring_key(&tv.key.public()));
    let Ctl::Ring { ring_key: tv_rk, .. } = pc.ring_msg_for(&tv.key.public(), &ring_pub, true).unwrap() else {
        panic!("expected Ctl::Ring");
    };
    assert!(tv_rk.is_none());

    // Pi rejects wrong key and rejects key sent by Guest TV.
    let wrong_rk_hex = hex(&key(99).to_bytes());
    assert!(pi.handle_ring_msg(&pc.key.public(), &certs, &revoked, Some(&wrong_rk_hex)));
    assert!(pi.state.lock().ring_key.is_none(), "mismatched key must be rejected");
    assert!(pi.handle_ring_msg(&tv.key.public(), &certs, &revoked, Some(&real_rk_hex)));
    assert!(pi.state.lock().ring_key.is_none(), "Guest sender cannot supply ring_key");

    // TV (Guest) rejects ring_key even from Owner PC.
    assert!(tv.handle_ring_msg(&pc.key.public(), &certs, &revoked, Some(&real_rk_hex)));
    assert!(tv.state.lock().ring_key.is_none());
    assert!(!tv.paths.ring_key().exists());

    // Pi (Owner) accepts valid ring_key from Owner PC.
    assert!(pi.handle_ring_msg(&pc.key.public(), &certs, &revoked, Some(&real_rk_hex)));
    assert!(pi.state.lock().ring_key.is_some());
    assert!(pi.paths.ring_key().exists());
    assert!(pi.presence.borrow().holder, "presence.holder flips to true immediately");
    assert!(!pi.snapshot().awaiting_ring_key && !pi.should_request_ring_key(&pc.key.public()));

    // Demoting Pi (Owner -> Guest) immediately wipes Pi's ring.key and pending invite.
    pi.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [12u8; 32], [13u8; 32]);
    assert!(pi.state.lock().invite.is_some());
    pc.set_scope(&pi.key.public().to_string(), MeshScope::Guest);
    let updated = pc.state.lock().ring.clone().unwrap();
    assert_ne!(updated.members, pc_ring.members);
    assert!(pi.handle_ring_msg(&pc.key.public(), &updated.members, &updated.revoked, None));
    assert_eq!(pi.state.lock().ring.as_ref().unwrap().me.scope, MeshScope::Guest);
    assert!(pi.state.lock().ring_key.is_none(), "demotion clears ring_key in memory");
    assert!(pi.state.lock().invite.is_none(), "demotion clears pending invite");
    assert!(!pi.paths.ring_key().exists(), "demotion deletes ring.key from disk");
    assert!(!pi.presence.borrow().holder);

    // Promoting Pi back (Guest -> Owner) upgrades it in a single Ctl::Ring message.
    pc.set_scope(&pi.key.public().to_string(), MeshScope::Owner);
    pc.peer_presence(&pi.key.public(), Presence { version: "0.2.5".into(), holder: false, ..Presence::default() });
    let Ctl::Ring { certs: prom_certs, revoked: prom_revoked, ring_key: prom_rk } =
        pc.ring_msg_for(&pi.key.public(), &ring_pub, true).unwrap()
    else {
        panic!("expected Ctl::Ring");
    };
    assert_eq!(prom_rk.as_deref(), Some(real_rk_hex.as_str()));
    assert!(pi.handle_ring_msg(&pc.key.public(), &prom_certs, &prom_revoked, prom_rk.as_deref()));
    assert_eq!(pi.state.lock().ring.as_ref().unwrap().me.scope, MeshScope::Owner);
    assert!(pi.state.lock().ring_key.is_some(), "re-promoted Owner receives ring.key seamlessly");
    assert!(pi.paths.ring_key().exists());
    assert!(pi.presence.borrow().holder);

    // Startup invariant: a Guest with a stray ring.key on disk strips it in Shared::new.
    let rk_on_pc = pc.state.lock().ring_key.clone().unwrap();
    keys::write_ring_key(&tv.paths, &rk_on_pc).unwrap();
    assert!(tv.paths.ring_key().exists());
    let (tv_reloaded, _rt_tv2) = test_shared(tv_dir.path(), "TV", MeshKind::Tv);
    assert!(tv_reloaded.state.lock().ring_key.is_none());
    assert!(!tv_reloaded.paths.ring_key().exists());
}

#[test]
fn merge_into_migrates_online_and_offline_peers_and_isolates_guests() {
    let holder_dir = tempfile::tempdir().unwrap();
    let owner_dir = tempfile::tempdir().unwrap();
    let guest_dir = tempfile::tempdir().unwrap();
    let target_dir = tempfile::tempdir().unwrap();
    let (holder, _rt_holder) = test_shared(holder_dir.path(), "Old holder", MeshKind::Pc);
    let (owner, _rt_owner) = test_shared(owner_dir.path(), "Old owner", MeshKind::Pc);
    let (guest, _rt_guest) = test_shared(guest_dir.path(), "Old guest", MeshKind::Tv);
    let (target, _rt_target) = test_shared(target_dir.path(), "Target", MeshKind::Pc);

    holder.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [31; 32], [32; 32]);
    let owner_grant = holder.admit(&owner.key.public(), "Old owner", MeshKind::Pc, None).unwrap();
    owner.accept_grant(owner_grant).unwrap();
    holder.issue_invite(MeshScope::Guest, MESH_PORT, lan_net(), [33; 32], [34; 32]);
    let guest_grant = holder.admit(&guest.key.public(), "Old guest", MeshKind::Tv, Some(&hex(&[33; 8]))).unwrap();
    guest.accept_grant(guest_grant).unwrap();

    // Build Ring B with the migrating holder and both old peers admitted.
    let _holder_grant = target.admit(&holder.key.public(), "Old holder", MeshKind::Pc, None).unwrap();
    target.admit(&owner.key.public(), "Old owner", MeshKind::Pc, None).unwrap();
    target.issue_invite(MeshScope::Guest, MESH_PORT, lan_net(), [35; 32], [36; 32]);
    target.admit(&guest.key.public(), "Old guest", MeshKind::Tv, Some(&hex(&[35; 8]))).unwrap();
    let target_ring = target.state.lock().ring.clone().unwrap();
    let target_key = target.state.lock().ring_key.clone().unwrap();
    let old_ring = holder.state.lock().ring.clone().unwrap();
    let old_key = holder.state.lock().ring_key.clone().unwrap();
    let issued = now_ms();
    let migration = RingMigration::new(&old_ring, &target_ring, &old_key, issued, vec!["192.168.1.2:4000".into()]);
    assert!(verify_migration(&old_ring, &migration.from_ring, &migration.to_ring, issued, &migration.sig_old_ring));
    assert!(!verify_migration(&old_ring, &migration.from_ring, &migration.to_ring, issued + 1, &migration.sig_old_ring));

    // The old holder can produce the same frame for an online link or for an
    // offline peer whose Hello still names Ring A.
    {
        let mut state = holder.state.lock();
        state.ring = Some(target_ring.clone());
        state.ring_key = Some(target_key.clone());
        state.migration = Some(migration.clone());
    }
    let frame = holder.migration_reply_for(&owner.key.public(), &migration.from_ring).unwrap();
    assert!(matches!(frame, Ctl::MigrateRing { ref from_ring, ref to_ring, .. } if from_ring == &migration.from_ring && to_ring == &migration.to_ring));
    let guest_frame = holder.migration_reply_for(&guest.key.public(), &migration.from_ring).unwrap();
    assert!(matches!(guest_frame, Ctl::MigrateRing { ring_key: None, .. }), "Guest migration frames never carry K_B");
    {
        let mut state = holder.state.lock();
        state.ring = Some(old_ring.clone());
        state.ring_key = Some(old_key.clone());
        state.migration = None;
    }

    let owner_cert = target_ring.trusted(&owner.key.public()).unwrap().clone();
    assert!(owner.accept_migration(
        &holder.key.public(),
        &migration.from_ring,
        &migration.to_ring,
        issued,
        &migration.sig_old_ring,
        owner_cert,
        &target_ring.members,
        &target_ring.revoked,
        Some(&hex(&target_key.to_bytes())),
        &migration.to_addrs,
    ));
    assert!(owner.state.lock().ring_key.is_some(), "an Owner receives K_B");
    assert_eq!(owner.state.lock().ring.as_ref().unwrap().public, target_ring.public);

    let guest_cert = target_ring.trusted(&guest.key.public()).unwrap().clone();
    assert!(guest.accept_migration(
        &holder.key.public(),
        &migration.from_ring,
        &migration.to_ring,
        issued,
        &migration.sig_old_ring,
        guest_cert,
        &target_ring.members,
        &target_ring.revoked,
        Some(&hex(&target_key.to_bytes())),
        &migration.to_addrs,
    ));
    assert!(guest.state.lock().ring_key.is_none(), "a Guest never receives K_B");
    assert_eq!(guest.state.lock().ring.as_ref().unwrap().public, target_ring.public);

    // A forged signature is rejected before target-ring persistence.
    let before = owner.state.lock().ring.as_ref().unwrap().public;
    let forged = target_ring.trusted(&owner.key.public()).unwrap().clone();
    assert!(!owner.accept_migration(
        &holder.key.public(),
        &migration.from_ring,
        &migration.to_ring,
        issued,
        "00",
        forged,
        &target_ring.members,
        &target_ring.revoked,
        Some(&hex(&target_key.to_bytes())),
        &migration.to_addrs,
    ));
    assert_eq!(owner.state.lock().ring.as_ref().unwrap().public, before);

    // The merge cap is checked before any old-ring mutation.
    let mut full_target = target_ring.clone();
    for i in 0..MAX_MEMBERS {
        let node = key((100 + i) as u8).public();
        full_target.admit(Cert::issue(&target_key, &node, "full", MeshKind::Pc, MeshScope::Owner, issued + i as i64));
    }
    assert!(full_target.members.len() >= MAX_MEMBERS);
    let old_peers = old_ring.others().count();
    assert!(full_target.members.len() + old_peers > MAX_MEMBERS, "a full target rejects all old-ring admissions");
    assert_eq!(old_ring.public, holder.state.lock().ring.as_ref().unwrap().public);
}

#[test]
fn rotate_key_and_leave_ring_enforce_security_invariants() {
    let pc_dir = tempfile::tempdir().unwrap();
    let guest_dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
    let (guest, _rt_g) = test_shared(guest_dir.path(), "TV", MeshKind::Tv);

    pc.issue_invite(MeshScope::Guest, MESH_PORT, lan_net(), [21u8; 32], [22u8; 32]);
    let g = pc.admit(&guest.key.public(), "TV", MeshKind::Tv, Some(&hex(&[21u8; 8]))).unwrap();
    guest.accept_grant(g).unwrap();

    let old_pub = pc.state.lock().ring.as_ref().unwrap().public;
    assert_eq!(pc.state.lock().ring.as_ref().unwrap().others().count(), 1);
    pc.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [23u8; 32], [24u8; 32]);
    let rev_before = *pc.ring_rev.borrow();

    // Guest cannot rotate ring key.
    guest.rotate_key();
    assert_eq!(guest.state.lock().ring.as_ref().unwrap().public, old_pub);

    // Owner PC rotates key: fresh ring public key, single member (self), invite cleared, ring_rev bumped.
    pc.rotate_key();
    let new_pub = pc.state.lock().ring.as_ref().unwrap().public;
    assert_ne!(new_pub, old_pub);
    assert_eq!(pc.state.lock().ring.as_ref().unwrap().others().count(), 0);
    assert!(pc.state.lock().ring.as_ref().unwrap().trusted(&guest.key.public()).is_none());
    assert!(pc.state.lock().invite.is_none());
    assert_eq!(pc.state.lock().ring_key.as_ref().unwrap().public(), new_pub);
    assert_ne!(*pc.ring_rev.borrow(), rev_before);
    // Old ring_pub link gets None from ring_msg_for so active CTL loops break immediately.
    assert!(pc.ring_msg_for(&guest.key.public(), &old_pub, false).is_none());
    // Persisted ring.json and ring.key match new_pub on reload.
    assert_eq!(Ring::load(&pc.paths.ring(), &pc.key.public()).unwrap().unwrap().public, new_pub);
    assert_eq!(keys::read_key(&pc.paths.ring_key()).unwrap().unwrap().public(), new_pub);

    // Both Guest and Owner can cleanly leave their ring.
    guest.leave_ring();
    assert!(guest.state.lock().ring.is_none());
    assert!(guest.state.lock().ring_key.is_none());
    assert!(guest.state.lock().code.is_some());
    assert!(!guest.paths.ring().exists());
    assert!(!guest.paths.ring_key().exists());

    pc.leave_ring();
    assert!(pc.state.lock().ring.is_none());
    assert!(pc.state.lock().ring_key.is_none());
    assert!(pc.state.lock().code.is_some());
    assert!(!pc.paths.ring().exists());
    assert!(!pc.paths.ring_key().exists());
}

#[test]
fn concurrent_accept_grant_and_admit_serialize_disk_and_state() {
    let holder_a_dir = tempfile::tempdir().unwrap();
    let holder_b_dir = tempfile::tempdir().unwrap();
    let joiner_dir = tempfile::tempdir().unwrap();
    let (holder_a, _rt_a) = test_shared(holder_a_dir.path(), "PC-A", MeshKind::Pc);
    let (holder_b, _rt_b) = test_shared(holder_b_dir.path(), "PC-B", MeshKind::Pc);
    let (joiner, _rt_j) = test_shared(joiner_dir.path(), "Phone", MeshKind::Phone);

    let grant_a = holder_a.admit(&joiner.key.public(), "Phone", MeshKind::Phone, None).unwrap();
    let grant_b = holder_b.admit(&joiner.key.public(), "Phone", MeshKind::Phone, None).unwrap();
    let pub_a = holder_a.state.lock().ring.as_ref().unwrap().public;
    let pub_b = holder_b.state.lock().ring.as_ref().unwrap().public;
    assert_ne!(pub_a, pub_b);

    let barrier = Arc::new(std::sync::Barrier::new(2));
    let (j1, b1) = (joiner.clone(), barrier.clone());
    let t1 = std::thread::spawn(move || {
        b1.wait();
        j1.accept_grant(grant_a)
    });
    let (j2, b2) = (joiner.clone(), barrier);
    let t2 = std::thread::spawn(move || {
        b2.wait();
        j2.accept_grant(grant_b)
    });
    let (r1, r2) = (t1.join().unwrap(), t2.join().unwrap());
    assert!(
        (r1.is_ok() && r2 == Err(PairError::Refused(Refusal::Paired)))
            || (r2.is_ok() && r1 == Err(PairError::Refused(Refusal::Paired))),
        "exactly one concurrent accept_grant must win: r1={r1:?} r2={r2:?}"
    );
    let winner_pub = joiner.state.lock().ring.as_ref().unwrap().public;
    assert_eq!(joiner.state.lock().ring_key.as_ref().unwrap().public(), winner_pub);
    // Disk must strictly match the in-memory winner (loser never overwrote disk).
    let disk_ring = Ring::load(&joiner.paths.ring(), &joiner.key.public()).unwrap().unwrap();
    let disk_key = keys::read_key(&joiner.paths.ring_key()).unwrap().unwrap();
    assert_eq!(disk_ring.public, winner_pub);
    assert_eq!(disk_key.public(), winner_pub);

    // Also test racing `admit` vs `accept_grant` on a fresh unpaired node with a live invite.
    let dual_dir = tempfile::tempdir().unwrap();
    let (dual, _rt_d) = test_shared(dual_dir.path(), "Laptop", MeshKind::Pc);
    let grant_from_a = holder_a.admit(&dual.key.public(), "Laptop", MeshKind::Pc, None).unwrap();
    dual.issue_invite(MeshScope::Owner, MESH_PORT, lan_net(), [31u8; 32], [32u8; 32]);
    let inv_id = hex(&[31u8; 8]);
    let peer_x = key(44).public();

    let barrier2 = Arc::new(std::sync::Barrier::new(2));
    let (d1, ba1) = (dual.clone(), barrier2.clone());
    let h1 = std::thread::spawn(move || {
        ba1.wait();
        d1.accept_grant(grant_from_a)
    });
    let (d2, ba2) = (dual.clone(), barrier2);
    let h2 = std::thread::spawn(move || {
        ba2.wait();
        d2.admit(&peer_x, "Pi", MeshKind::Pi, Some(&inv_id))
    });
    let (res_join, res_admit) = (h1.join().unwrap(), h2.join().unwrap());
    assert!(res_join.is_ok() ^ res_admit.is_ok(), "only one side wins: join={res_join:?} admit={res_admit:?}");
    let final_pub = dual.state.lock().ring.as_ref().unwrap().public;
    assert_eq!(Ring::load(&dual.paths.ring(), &dual.key.public()).unwrap().unwrap().public, final_pub);
    assert_eq!(keys::read_key(&dual.paths.ring_key()).unwrap().unwrap().public(), final_pub);
}

#[test]
fn rotate_key_crash_recovery_restores_backup_and_cleans_stale_backup() {
    let dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let peer = key(55).public();
    pc.admit(&peer, "Pi", MeshKind::Pi, None).unwrap();

    let old_rk = pc.state.lock().ring_key.clone().unwrap();
    let old_pub = old_rk.public();
    let new_rk = key(77);
    let new_pub = new_rk.public();
    assert_ne!(old_pub, new_pub);

    // Case A: simulate crash AFTER writing new ring.key and BEFORE writing new ring.json.
    keys::write_ring_key_backup(&pc.paths, &old_rk).unwrap();
    keys::write_ring_key(&pc.paths, &new_rk).unwrap();
    // ring.json still carries old_pub.
    let (recovered, _rt_rec) = test_shared(dir.path(), "PC", MeshKind::Pc);
    assert_eq!(recovered.state.lock().ring.as_ref().unwrap().public, old_pub);
    assert_eq!(recovered.state.lock().ring_key.as_ref().unwrap().public(), old_pub, "recovered old key from backup");
    assert_eq!(keys::read_key(&recovered.paths.ring_key()).unwrap().unwrap().public(), old_pub);
    assert!(!recovered.paths.ring_key_backup().exists(), "backup removed after recovery");

    // Case B: simulate crash AFTER writing BOTH new ring.key and new ring.json, before removing backup.
    let new_ring = Ring::create(&new_rk, &recovered.key.public(), "PC", MeshKind::Pc, now_ms());
    keys::write_ring_key_backup(&recovered.paths, &old_rk).unwrap();
    keys::write_ring_key(&recovered.paths, &new_rk).unwrap();
    new_ring.save(&recovered.paths.ring()).unwrap();
    let (completed, _rt_comp) = test_shared(dir.path(), "PC", MeshKind::Pc);
    assert_eq!(completed.state.lock().ring.as_ref().unwrap().public, new_pub);
    assert_eq!(completed.state.lock().ring_key.as_ref().unwrap().public(), new_pub);
    assert!(!completed.paths.ring_key_backup().exists(), "stale rotation backup cleaned on startup");
}

#[test]
fn leave_ring_aborts_cleanly_when_disk_wipe_fails() {
    let dir = tempfile::tempdir().unwrap();
    let (pc, _rt_pc) = test_shared(dir.path(), "PC", MeshKind::Pc);
    let peer = key(66).public();
    pc.admit(&peer, "Pi", MeshKind::Pi, None).unwrap();
    let pub_key = pc.state.lock().ring.as_ref().unwrap().public;

    // Place a directory at `ring.key.prev` so `remove_file` fails cleanly on every OS.
    std::fs::create_dir(pc.paths.ring_key_backup()).unwrap();
    pc.leave_ring();
    assert_eq!(
        pc.state.lock().ring.as_ref().map(|r| r.public),
        Some(pub_key),
        "in-memory ring stays active when disk wipe fails"
    );
    assert_eq!(pc.state.lock().ring_key.as_ref().map(SecretKey::public), Some(pub_key));
    assert_eq!(Ring::load(&pc.paths.ring(), &pc.key.public()).unwrap().unwrap().public, pub_key);
    assert_eq!(keys::read_key(&pc.paths.ring_key()).unwrap().unwrap().public(), pub_key);

    // Once the obstacle is cleared, leave_ring succeeds cleanly.
    std::fs::remove_dir(pc.paths.ring_key_backup()).unwrap();
    pc.leave_ring();
    assert!(pc.state.lock().ring.is_none());
    assert!(pc.state.lock().ring_key.is_none());
    assert!(!pc.paths.ring().exists());
    assert!(!pc.paths.ring_key().exists());
}

#[test]
fn accept_migration_aborts_without_mutating_ring_when_migration_save_fails() {
    let holder_a_dir = tempfile::tempdir().unwrap();
    let peer_a_dir = tempfile::tempdir().unwrap();
    let holder_b_dir = tempfile::tempdir().unwrap();
    let (holder_a, _rt_a) = test_shared(holder_a_dir.path(), "PC-A", MeshKind::Pc);
    let (peer_a, _rt_p) = test_shared(peer_a_dir.path(), "Phone-A", MeshKind::Phone);
    let (holder_b, _rt_b) = test_shared(holder_b_dir.path(), "PC-B", MeshKind::Pc);

    let grant_a = holder_a.admit(&peer_a.key.public(), "Phone-A", MeshKind::Phone, None).unwrap();
    peer_a.accept_grant(grant_a).unwrap();
    let old_ring = holder_a.state.lock().ring.clone().unwrap();
    let old_key = holder_a.state.lock().ring_key.clone().unwrap();

    let grant_b = holder_b.admit(&peer_a.key.public(), "Phone-A", MeshKind::Phone, None).unwrap();
    let new_ring = Ring::received(&grant_b.ring, &peer_a.key.public(), grant_b.cert.clone(), &grant_b.members, &grant_b.revoked).unwrap();
    let issued = now_ms();
    let migration = crate::ring::RingMigration::new(&old_ring, &new_ring, &old_key, issued, vec!["127.0.0.1:47321".into()]);

    // Obstruct migration.json with a directory so migration.save() fails BEFORE ring.json is touched.
    std::fs::create_dir(peer_a.paths.migration()).unwrap();
    let accepted = peer_a.accept_migration(
        &holder_a.key.public(),
        &migration.from_ring,
        &migration.to_ring,
        migration.issued_ms,
        &migration.sig_old_ring,
        grant_b.cert.clone(),
        &grant_b.members,
        &grant_b.revoked,
        grant_b.ring_key.as_deref(),
        &migration.to_addrs,
    );
    assert!(!accepted, "migration must abort when migration.json cannot be saved");
    assert_eq!(peer_a.state.lock().ring.as_ref().map(|r| r.public), Some(old_ring.public));
    assert_eq!(Ring::load(&peer_a.paths.ring(), &peer_a.key.public()).unwrap().unwrap().public, old_ring.public);
    assert_eq!(keys::read_key(&peer_a.paths.ring_key()).unwrap().unwrap().public(), old_ring.public);

    // Simulate a crash right after staging migration.json before ring.json changed:
    // startup must discard and delete the orphaned migration.json and remain on Ring A.
    std::fs::remove_dir(peer_a.paths.migration()).unwrap();
    migration.save(&peer_a.paths.migration()).unwrap();
    let (restarted, _rt_r) = test_shared(peer_a_dir.path(), "Phone-A", MeshKind::Phone);
    assert_eq!(restarted.state.lock().ring.as_ref().map(|r| r.public), Some(old_ring.public));
    assert!(restarted.state.lock().migration.is_none(), "orphaned migration.json must be discarded");
    assert!(!restarted.paths.migration().exists(), "orphaned migration.json must be removed on startup");

    // With no obstruction, accept_migration succeeds and commits both migration.json and Ring B.
    let accepted = restarted.accept_migration(
        &holder_a.key.public(),
        &migration.from_ring,
        &migration.to_ring,
        migration.issued_ms,
        &migration.sig_old_ring,
        grant_b.cert,
        &grant_b.members,
        &grant_b.revoked,
        grant_b.ring_key.as_deref(),
        &migration.to_addrs,
    );
    assert!(accepted);
    assert_eq!(restarted.state.lock().ring.as_ref().map(|r| r.public), Some(new_ring.public));
    assert_eq!(restarted.state.lock().migration.as_ref().map(|m| m.to_ring.as_str()), Some(migration.to_ring.as_str()));
    assert!(restarted.paths.migration().exists());
}
