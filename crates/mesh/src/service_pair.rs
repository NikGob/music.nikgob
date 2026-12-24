//! The pairing's side of the service, the view's stamp, and the tests (a
//! child of the service module).

use std::hash::{DefaultHasher, Hash, Hasher};

use super::*;

/// The pairing's side of the service.
pub(super) struct HostRef(pub(super) Arc<Shared>);

impl PairHost for HostRef {
    fn invite_secret(&self, invite: &str) -> Result<Vec<u8>, Refusal> {
        let s = self.0.state.lock();
        if s.ring.is_some() && s.ring_key.is_none() {
            return Err(Refusal::NotHolder);
        }
        match &s.invite {
            Some(i) if hex(&i.id) == invite && i.tries < pair::TRIES && now_ms() < i.expires_ms => Ok(i.secret.to_vec()),
            _ => Err(Refusal::NoInvite),
        }
    }

    fn invite_failed(&self, invite: &str) {
        {
            let mut s = self.0.state.lock();
            let spent = match s.invite.as_mut() {
                Some(i) if hex(&i.id) == invite => {
                    i.tries += 1;
                    i.tries >= pair::TRIES
                }
                _ => false,
            };
            if spent {
                log::warn!("mesh: an invite spent by wrong tries");
                s.invite = None;
                s.pairing = MeshPairing::Failed(MeshPairingError::InviteCancelled);
            }
        }
        self.0.notify();
    }

    fn admit(&self, joiner: &PublicKey, name: &str, kind: MeshKind, invite: Option<&str>) -> Result<Grant, Refusal> {
        self.0.admit(joiner, name, kind, invite)
    }

    fn take_code(&self) -> Result<String, Refusal> {
        let mut s = self.0.state.lock();
        if s.ring.is_some() {
            return Err(Refusal::Paired);
        }
        match s.code.as_mut() {
            Some(c) if !c.busy => {
                c.busy = true;
                Ok(c.code.clone())
            }
            Some(_) => Err(Refusal::Busy),
            None => Err(Refusal::Internal),
        }
    }

    fn code_done(&self, ok: bool) {
        {
            let mut s = self.0.state.lock();
            let renew = match s.code.as_mut() {
                Some(c) => {
                    c.busy = false;
                    if !ok {
                        c.tries += 1;
                    }
                    !ok && c.tries >= pair::TRIES
                }
                None => false,
            };
            if renew {
                log::warn!("mesh: {} wrong codes: a new code", pair::TRIES);
                self.0.fresh_code(&mut s);
            }
        }
        self.0.write_code_file();
        self.0.notify();
    }

    fn accept(&self, grant: Grant, _holder: &PublicKey, _holder_name: &str) -> Result<(), PairError> {
        self.0.accept_grant(grant)
    }
}

pub(super) async fn sleep_opt(at: Option<tokio::time::Instant>) {
    match at {
        Some(t) => tokio::time::sleep_until(t).await,
        None => std::future::pending().await,
    }
}

pub(super) async fn network_snapshot() -> discovery::NetSnapshot {
    tokio::task::spawn_blocking(discovery::NetSnapshot::capture).await.unwrap_or_default()
}

/// Inputs to follow_view. Keep the playback clock separate so a seek is
/// advertised promptly while ordinary position notifications stay local.
#[derive(Default)]
pub(super) struct ViewStamp {
    fields: u64,
    clock: Option<(i64, i64, f32)>,
}

impl ViewStamp {
    pub(super) fn of(st: &nikgob_view::ViewState) -> Self {
        let mut h = DefaultHasher::new();
        let mesh = &st.mesh;
        (st.network_offline, st.prefs.offline_mode, st.network_metered, st.prefs.low_bandwidth, mesh.enabled, &mesh.name_setting, mesh.paired, mesh.ring_holder).hash(&mut h);
        for n in std::iter::once(&mesh.this).chain(&mesh.nodes) {
            (&n.id, &n.addr, n.sync.off, n.scope, n.profile, n.profile_updated_ms,
             n.pins.liked, &n.pins.playlists).hash(&mut h);
        }
        mesh.this.transfer.map(|t| (t.done, t.total, t.paused, t.speed)).hash(&mut h);
        mesh.this.copy.map(|c| (c.done, c.goal)).hash(&mut h);
        let storage = &st.downloads.storage;
        (storage.known, storage.music(), storage.disks.first().map(|d| d.free)).hash(&mut h);
        let p = &st.player;
        let (track, clock) = if let Some(target) = &st.target {
            target.node_id.hash(&mut h);
            let parked = st.parked.as_ref();
            parked.map(|z| z.position).hash(&mut h);
            (parked.and_then(|z| z.current.as_ref()), None)
        } else {
            (std::mem::discriminant(&p.status), p.rate.to_bits(), p.duration).hash(&mut h);
            let rate = if p.status == nikgob_view::Status::Playing { p.rate.max(0.0) } else { 0.0 };
            let clock = (p.status != nikgob_view::Status::Stopped && p.current.is_some())
                .then(|| (now_ms(), p.position_now().as_millis() as i64, rate));
            (p.current.as_ref(), clock)
        };
        if let Some(t) = track {
            (t.id, &t.title, &t.artist, t.duration).hash(&mut h);
            for artist in &t.artists.0 {
                artist.name.hash(&mut h);
            }
        }
        Self { fields: h.finish(), clock }
    }

    pub(super) fn differs(&self, next: &Self) -> bool {
        self.fields != next.fields || match (self.clock, next.clock) {
            (Some((at, pos, rate)), Some((now, current, _))) => {
                let predicted = pos + ((now - at) as f64 * f64::from(rate)) as i64;
                predicted.abs_diff(current) > presence::JUMP_MS as u64
            }
            (None, None) => false,
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use crate::pair::Served;
    use crate::pair::tests::Host;
    use crate::ring::tests::key;
    use crate::tunnel;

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
        let (grant, holder_name) = join_ticket(&pi, &me_pi, &t).await.expect("joined");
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
        let paths = MeshPaths::of(dir.path());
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
                version: "0.2.4".into(),
                headless: false,
                library: None,
            })
            .unwrap(),
        );
        (sh, rt)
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

        sh.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [1u8; 32], [2u8; 32]);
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
        holder.issue_invite(MeshScope::Guest, MESH_PORT, discovery::NetSnapshot::default(), [3u8; 32], [4u8; 32]);
        let inv_id = hex(&[3u8; 8]);
        let guest_grant = holder.admit(&guest.key.public(), "TV", MeshKind::Tv, Some(&inv_id)).unwrap();
        assert_eq!(guest_grant.cert.scope, MeshScope::Guest);
        assert!(guest_grant.ring_key.is_none(), "Guest grant must never include ring_key");

        // Even if a rogue/buggy grant passed a ring_key to a Guest, Guest must ignore it and delete stale ring.key.
        let stale_rk = holder.state.lock().ring_key.clone().unwrap();
        keys::write_ring_key(&guest.paths, &stale_rk).unwrap();
        assert!(guest.paths.ring_key().exists());
        let mut forged_guest_grant = guest_grant.clone();
        forged_guest_grant.ring_key = Some(hex(&stale_rk.to_bytes()));
        guest.accept_grant(forged_guest_grant).unwrap();
        assert!(guest.state.lock().ring_key.is_none());
        assert!(!guest.paths.ring_key().exists(), "Guest must remove any stale ring.key on disk");

        // Guest cannot create invites.
        guest.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [5u8; 32], [6u8; 32]);
        assert_eq!(guest.state.lock().pairing, MeshPairing::Failed(MeshPairingError::OnlyHolderAdds));
        assert!(guest.state.lock().invite.is_none());

        // Owner2 joining with a pending local invite clears that invite and saves ring.key (0600).
        owner2.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [7u8; 32], [8u8; 32]);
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

        pc.issue_invite(MeshScope::Guest, MESH_PORT, discovery::NetSnapshot::default(), [9u8; 32], [10u8; 32]);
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

        // PC sees Pi's presence with holder == false -> needs_ring_key is true and ring_msg_for attaches key.
        pc.peer_presence(&pi.key.public(), Presence { holder: false, ..Presence::default() });
        assert!(pc.needs_ring_key(&pi.key.public()));
        let Ctl::Ring { certs, revoked, ring_key } = pc.ring_msg_for(&pi.key.public(), &ring_pub, true).unwrap() else {
            panic!("expected Ctl::Ring");
        };
        assert_eq!(ring_key.as_deref(), Some(real_rk_hex.as_str()));

        // PC never attaches ring_key for Guest TV even if !holder.
        pc.peer_presence(&tv.key.public(), Presence { holder: false, ..Presence::default() });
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

        // Demoting Pi (Owner -> Guest) immediately wipes Pi's ring.key and pending invite.
        pi.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [12u8; 32], [13u8; 32]);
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
        pc.peer_presence(&pi.key.public(), Presence { holder: false, ..Presence::default() });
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
    fn rotate_key_and_leave_ring_enforce_security_invariants() {
        let pc_dir = tempfile::tempdir().unwrap();
        let guest_dir = tempfile::tempdir().unwrap();
        let (pc, _rt_pc) = test_shared(pc_dir.path(), "PC", MeshKind::Pc);
        let (guest, _rt_g) = test_shared(guest_dir.path(), "TV", MeshKind::Tv);

        pc.issue_invite(MeshScope::Guest, MESH_PORT, discovery::NetSnapshot::default(), [21u8; 32], [22u8; 32]);
        let g = pc.admit(&guest.key.public(), "TV", MeshKind::Tv, Some(&hex(&[21u8; 8]))).unwrap();
        guest.accept_grant(g).unwrap();

        let old_pub = pc.state.lock().ring.as_ref().unwrap().public;
        assert_eq!(pc.state.lock().ring.as_ref().unwrap().others().count(), 1);
        pc.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [23u8; 32], [24u8; 32]);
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
        dual.issue_invite(MeshScope::Owner, MESH_PORT, discovery::NetSnapshot::default(), [31u8; 32], [32u8; 32]);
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
}
