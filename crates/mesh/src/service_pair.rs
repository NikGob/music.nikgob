//! The pairing's side of the service and the view's stamp (a child of the
//! service module).

use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use std::time::Instant;

use iroh::PublicKey;
use nikgob_view::{MeshKind, MeshPairing, MeshPairingError};

use crate::discovery;
use crate::pair::{self, Grant, PairError, PairHost, Refusal};
use crate::presence;
use crate::ring::hex;

use super::*;

/// The pairing's side of the service.
pub(super) struct HostRef(pub(super) Arc<Shared>);

impl PairHost for HostRef {
    fn invite_secret(&self, invite: &str) -> Result<Vec<u8>, Refusal> {
        let s = self.0.state.lock();
        if s.pairing == MeshPairing::Working {
            return Err(Refusal::Busy);
        }
        if s.has_real_ring() && !s.ring_holder() {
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
                if s.pairing != MeshPairing::Working {
                    s.pairing = MeshPairing::Failed(MeshPairingError::InviteCancelled);
                }
            }
        }
        self.0.notify();
    }

    fn admit(&self, joiner: &PublicKey, name: &str, kind: MeshKind, invite: Option<&str>) -> Result<Grant, Refusal> {
        self.0.admit(joiner, name, kind, invite)
    }

    fn take_code(&self, peer: &PublicKey) -> Result<String, Refusal> {
        let (out, rotated) = {
            let mut s = self.0.state.lock();
            if s.pairing == MeshPairing::Working {
                return Err(Refusal::Busy);
            }
            if s.has_real_ring() {
                return Err(Refusal::Paired);
            }
            if s.code_backoff.is_locked(peer, Instant::now()) {
                return Err(Refusal::Busy);
            }
            let rotated = s.refresh_code_ticket(now_ms());
            let out = match s.code.as_mut() {
                Some(c) if !c.busy => {
                    c.busy = true;
                    Ok(c.code.clone())
                }
                Some(_) => Err(Refusal::Busy),
                None => Err(Refusal::Internal),
            };
            (out, rotated)
        };
        if rotated {
            self.0.write_code_file();
            self.0.notify();
        }
        out
    }

    fn code_done(&self, peer: &PublicKey, ok: bool) {
        let now = Instant::now();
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
            if ok {
                s.code_backoff.clear();
            } else {
                if renew {
                    log::warn!("mesh: {} wrong codes: a new code", pair::TRIES);
                    self.0.fresh_code(&mut s);
                }
                s.code_backoff.note_fail(*peer, renew, now);
            }
        }
        self.0.write_code_file();
        self.0.notify();
    }

    fn accept(&self, grant: Grant, holder: &PublicKey, _holder_name: &str) -> Result<(), PairError> {
        self.0.accept_grant_replacing_with_done(grant, false, Some(holder.to_string()))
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
        st.api.pending_token_ids.hash(&mut h);
        st.update.peer_update().hash(&mut h);
        for t in st
            .api
            .tokens
            .iter()
            .filter(|t| t.actor == nikgob_view::ApiActor::Guest && !nikgob_view::is_mcp_token(&t.name))
        {
            (&t.id, &t.name, &t.hash, t.preset, t.created_ms, t.revoked).hash(&mut h);
        }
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
