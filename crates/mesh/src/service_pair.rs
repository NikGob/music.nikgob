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
        (st.network_offline, st.prefs.offline_mode, st.network_metered, st.prefs.low_bandwidth, mesh.enabled, &mesh.name_setting, mesh.ring_holder).hash(&mut h);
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
}
