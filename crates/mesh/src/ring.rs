//! The ring: the owner's set of devices. The device that made it holds
//! its Ed25519 key and signs a certificate for each member (`{node, name,
//! kind, scope, issued}`) and a revocation for each forgotten one. Every
//! member keeps the ring's public key, its own certificate, the others' and
//! the revocations (`ring.json`). Two devices trust each other when both
//! show a certificate of the same ring that no revocation came after.
//!
//! A ring keeps one revocation per forgotten device (the newest) and drops
//! the certificates they made void. The holder admits a device only while
//! every member could still be forgotten within [`MAX_REVOKED`], and every
//! member keeps the same limits, so nothing the holder signs is ever left
//! out somewhere on the way round.

use std::path::Path;
use std::str::FromStr;

use iroh::{PublicKey, SecretKey, Signature};
use nikgob_view::{MeshKind, MeshScope};
use serde::{Deserialize, Serialize};

use crate::keys::write_atomic;

/// Members a ring may have at once (the holder too)…
pub const MAX_MEMBERS: usize = 16;
/// …and forgotten devices it remembers (one revocation each). Both lists
/// in one control message stay well under its 256 KiB.
pub const MAX_REVOKED: usize = 512;

/// Lowercase hex.
pub(crate) fn hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(bytes)
}

pub(crate) fn unhex(s: &str) -> Option<Vec<u8>> {
    data_encoding::HEXLOWER_PERMISSIVE.decode(s.trim().as_bytes()).ok()
}

/// A node id from its hex (or z-base32) form.
pub fn parse_id(s: &str) -> Option<PublicKey> {
    PublicKey::from_str(s.trim()).ok()
}

/// The ring's short tag for mDNS: the first 8 hex digits of BLAKE3 of its
/// public key.
pub fn ring_tag(ring: &PublicKey) -> String {
    blake3::hash(ring.as_bytes()).to_hex()[..8].to_owned()
}

fn push_str(m: &mut Vec<u8>, s: &str) {
    m.extend_from_slice(&u32::try_from(s.len()).unwrap_or(u32::MAX).to_be_bytes());
    m.extend_from_slice(s.as_bytes());
}

fn signature(hex_sig: &str) -> Option<Signature> {
    let bytes = unhex(hex_sig)?;
    let arr: [u8; 64] = bytes.as_slice().try_into().ok()?;
    Some(Signature::from_bytes(&arr))
}

const MIGRATION_DOMAIN: &[u8] = b"nikgob-mesh-migrate-v1\0";
pub const MIGRATION_TTL_MS: i64 = 30 * 24 * 60 * 60 * 1000;

/// A signed, time-limited description of a Ring A → Ring B switch. The old
/// ring snapshot is retained so a holder can authenticate a sleeping member
/// after the active ring has changed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RingMigration {
    pub from_ring: String,
    pub to_ring: String,
    pub issued_ms: i64,
    pub expires_ms: i64,
    pub old_members: Vec<Cert>,
    pub old_revoked: Vec<Revocation>,
    pub sig_old_ring: String,
    #[serde(default)]
    pub to_addrs: Vec<String>,
}

fn migration_message(from_ring: &str, to_ring: &str, issued_ms: i64) -> Vec<u8> {
    let mut out = MIGRATION_DOMAIN.to_vec();
    out.extend_from_slice(from_ring.as_bytes());
    out.push(0);
    out.extend_from_slice(to_ring.as_bytes());
    out.push(0);
    out.extend_from_slice(issued_ms.to_string().as_bytes());
    out
}

/// Verifies the old-ring signature and the domain values of a migration
/// announcement before any target-ring state is accepted.
pub fn verify_migration(old_ring: &Ring, from_ring: &str, to_ring: &str, issued_ms: i64, sig_old_ring: &str) -> bool {
    if from_ring != old_ring.public.to_string() || to_ring == from_ring {
        return false;
    }
    if !parse_id(to_ring).is_some_and(|k| to_ring == k.to_string()) {
        return false;
    }
    signature(sig_old_ring).is_some_and(|sig| {
        sig_old_ring == hex(&sig.to_bytes())
            && old_ring.public.verify(&migration_message(from_ring, to_ring, issued_ms), &sig).is_ok()
    })
}

impl RingMigration {
    pub fn new(old_ring: &Ring, to_ring: &Ring, old_key: &SecretKey, issued_ms: i64, to_addrs: Vec<String>) -> Self {
        let from_ring = old_ring.public.to_string();
        let to_ring_id = to_ring.public.to_string();
        let sig_old_ring = hex(&old_key.sign(&migration_message(&from_ring, &to_ring_id, issued_ms)).to_bytes());
        Self {
            from_ring,
            to_ring: to_ring_id,
            issued_ms,
            expires_ms: issued_ms.saturating_add(MIGRATION_TTL_MS),
            old_members: old_ring.members.clone(),
            old_revoked: old_ring.revoked.clone(),
            sig_old_ring,
            to_addrs,
        }
    }

    pub fn active(&self, now_ms: i64) -> bool {
        now_ms >= self.issued_ms && now_ms < self.expires_ms
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let text = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        write_atomic(path, &text, false)
    }

    pub fn load(path: &Path, active_ring: &PublicKey, now_ms: i64) -> std::io::Result<Option<Self>> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let m: Self = serde_json::from_slice(&bytes).map_err(std::io::Error::other)?;
        if !m.active(now_ms) || m.to_ring != active_ring.to_string() {
            let _ = crate::keys::remove_file_retry(path);
            return Ok(None);
        }
        Ok(Some(m))
    }
}

/// A member's certificate, signed by the ring's key.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Cert {
    /// The member's node id (hex).
    pub node: String,
    pub name: String,
    pub kind: MeshKind,
    pub scope: MeshScope,
    pub issued_ms: i64,
    /// Hex of the 64-byte signature.
    pub sig: String,
}

impl Cert {
    fn message(node: &PublicKey, name: &str, kind: MeshKind, scope: MeshScope, issued_ms: i64) -> Vec<u8> {
        let mut m = b"nikgob/cert/1\0".to_vec();
        m.extend_from_slice(node.as_bytes());
        push_str(&mut m, kind.key());
        push_str(&mut m, scope.key());
        m.extend_from_slice(&issued_ms.to_be_bytes());
        push_str(&mut m, name);
        m
    }

    /// A certificate for `node`, signed with the ring's key.
    pub fn issue(ring: &SecretKey, node: &PublicKey, name: &str, kind: MeshKind, scope: MeshScope, issued_ms: i64) -> Self {
        let name = clean_name(name);
        let sig = ring.sign(&Self::message(node, &name, kind, scope, issued_ms));
        Self { node: node.to_string(), name, kind, scope, issued_ms, sig: hex(&sig.to_bytes()) }
    }

    pub fn node_id(&self) -> Option<PublicKey> {
        parse_id(&self.node)
    }

    /// Signed by `ring`, as it says.
    pub fn verify(&self, ring: &PublicKey) -> bool {
        let (Some(node), Some(sig)) = (self.node_id(), signature(&self.sig)) else { return false };
        if self.node != node.to_string() || self.sig != hex(&sig.to_bytes()) {
            return false;
        }
        ring.verify(&Self::message(&node, &self.name, self.kind, self.scope, self.issued_ms), &sig).is_ok()
    }
}

/// A forgotten member: certificates of `node` issued up to `revoked_ms`
/// no longer count.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Revocation {
    pub node: String,
    pub revoked_ms: i64,
    pub sig: String,
}

impl Revocation {
    fn message(node: &PublicKey, revoked_ms: i64) -> Vec<u8> {
        let mut m = b"nikgob/revoke/1\0".to_vec();
        m.extend_from_slice(node.as_bytes());
        m.extend_from_slice(&revoked_ms.to_be_bytes());
        m
    }

    pub fn issue(ring: &SecretKey, node: &PublicKey, revoked_ms: i64) -> Self {
        let sig = ring.sign(&Self::message(node, revoked_ms));
        Self { node: node.to_string(), revoked_ms, sig: hex(&sig.to_bytes()) }
    }

    pub fn verify(&self, ring: &PublicKey) -> bool {
        let (Some(node), Some(sig)) = (parse_id(&self.node), signature(&self.sig)) else { return false };
        if self.node != node.to_string() || self.sig != hex(&sig.to_bytes()) {
            return false;
        }
        ring.verify(&Self::message(&node, self.revoked_ms), &sig).is_ok()
    }
}

/// A device name as certificates and mDNS carry it: trimmed, no control
/// characters, at most 63 bytes (an mDNS label).
pub fn clean_name(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars().filter(|c| !c.is_control()) {
        if out.len() + c.len_utf8() > 63 {
            break;
        }
        out.push(c);
    }
    out
}

/// `ring.json`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct RingFile {
    v: u32,
    ring: String,
    me: Cert,
    members: Vec<Cert>,
    revoked: Vec<Revocation>,
}

/// The ring as this member keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ring {
    pub public: PublicKey,
    /// This member's certificate.
    pub me: Cert,
    /// Every member's newest certificate, this one's too, each verified.
    pub members: Vec<Cert>,
    pub revoked: Vec<Revocation>,
}

/// Why a ring from a file or a grant is not taken.
#[derive(Debug, PartialEq, Eq)]
pub enum RingError {
    Unreadable(String),
    BadKey,
    /// The certificate is not this device's, or not the ring's.
    BadCert,
    Revoked,
    /// Verified, non-revoked membership exceeds [`MAX_MEMBERS`].
    TooManyMembers,
}

impl std::fmt::Display for RingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unreadable(e) => write!(f, "ring file: {e}"),
            Self::BadKey => write!(f, "not a ring key"),
            Self::BadCert => write!(f, "the certificate is not this device's or not the ring's"),
            Self::Revoked => write!(f, "this device was forgotten by the ring"),
            Self::TooManyMembers => write!(f, "ring has more than {MAX_MEMBERS} members"),
        }
    }
}

impl Ring {
    /// A ring made here: `ring_key` signs this device's own certificate.
    pub fn create(ring_key: &SecretKey, me: &PublicKey, name: &str, kind: MeshKind, now_ms: i64) -> Self {
        let cert = Cert::issue(ring_key, me, name, kind, MeshScope::Owner, now_ms);
        Self { public: ring_key.public(), me: cert.clone(), members: vec![cert], revoked: Vec::new() }
    }

    /// A ring received: its key (hex), this device's certificate, the
    /// members and revocations as given (the invalid ones dropped). Rejects
    /// rings whose verified, non-revoked membership exceeds [`MAX_MEMBERS`].
    pub fn received(ring: &str, me: &PublicKey, cert: Cert, members: &[Cert], revoked: &[Revocation]) -> Result<Self, RingError> {
        let public = parse_id(ring).ok_or(RingError::BadKey)?;
        if !cert.verify(&public) || cert.node_id().as_ref() != Some(me) {
            return Err(RingError::BadCert);
        }
        let mut r = Self { public, me: cert.clone(), members: vec![cert], revoked: Vec::new() };
        for rev in revoked {
            r.take_revocation(rev);
        }
        let mut distinct = std::collections::HashSet::with_capacity(MAX_MEMBERS + 1);
        distinct.insert(r.me.node.as_str());
        for c in members {
            if c.verify(&public) && !r.is_revoked(&c.node, c.issued_ms) {
                distinct.insert(c.node.as_str());
                if distinct.len() > MAX_MEMBERS {
                    return Err(RingError::TooManyMembers);
                }
            }
        }
        r.merge(members, &[]);
        if r.me_revoked() {
            return Err(RingError::Revoked);
        }
        Ok(r)
    }

    /// Only this device remains and the ring has no revocations.
    pub fn is_solo_empty(&self) -> bool {
        self.members.len() == 1 && self.revoked.is_empty()
    }

    pub fn tag(&self) -> String {
        ring_tag(&self.public)
    }

    /// A certificate of `node` issued at `issued_ms` is revoked.
    pub fn is_revoked(&self, node: &str, issued_ms: i64) -> bool {
        self.revoked.iter().any(|r| r.node == node && r.revoked_ms >= issued_ms)
    }

    /// This device's certificate no longer counts.
    pub fn me_revoked(&self) -> bool {
        self.is_revoked(&self.me.node, self.me.issued_ms)
    }

    /// The certificate `id` is trusted by: a member's, not revoked.
    pub fn trusted(&self, id: &PublicKey) -> Option<&Cert> {
        let node = id.to_string();
        self.members.iter().find(|c| c.node == node && !self.is_revoked(&c.node, c.issued_ms))
    }

    /// The trusted members but this device.
    pub fn others(&self) -> impl Iterator<Item = &Cert> {
        self.members.iter().filter(|c| c.node != self.me.node && !self.is_revoked(&c.node, c.issued_ms))
    }

    /// Takes a revocation signed by the ring: the newest one per device
    /// stays. Past [`MAX_REVOKED`] only a member's is still taken (a holder
    /// keeps within it, so no member is ever left unforgettable). Whether it
    /// changed anything.
    fn take_revocation(&mut self, r: &Revocation) -> bool {
        if !r.verify(&self.public) {
            return false;
        }
        match self.revoked.iter_mut().find(|x| x.node == r.node) {
            Some(x) if r.revoked_ms > x.revoked_ms || (r.revoked_ms == x.revoked_ms && r.sig > x.sig) => {
                *x = r.clone();
                true
            }
            Some(_) => false,
            None => {
                if self.revoked.len() >= MAX_REVOKED && !self.members.iter().any(|m| m.node == r.node) {
                    return false;
                }
                self.revoked.push(r.clone());
                true
            }
        }
    }

    /// Drops the certificates a revocation made void (this device's own
    /// stays: [`Ring::me_revoked`] tells). Whether any went.
    fn prune(&mut self) -> bool {
        let before = self.members.len();
        let (revoked, me) = (std::mem::take(&mut self.revoked), self.me.node.clone());
        self.members.retain(|c| c.node == me || !revoked.iter().any(|r| r.node == c.node && r.revoked_ms >= c.issued_ms));
        self.revoked = revoked;
        self.members.len() != before
    }

    /// Takes the certificates and revocations of another member (or of a
    /// grant): only the ring's own, newer ones; a certificate a revocation
    /// voids is not taken. Whether anything changed.
    pub fn merge(&mut self, certs: &[Cert], revoked: &[Revocation]) -> bool {
        let mut changed = false;
        for r in revoked {
            changed |= self.take_revocation(r);
        }
        changed |= self.prune();
        let mut added = false;
        let before_members: Option<Vec<(String, i64, String)>> = (self.members.len() + certs.len() > MAX_MEMBERS)
            .then(|| self.members.iter().map(|m| (m.node.clone(), m.issued_ms, m.sig.clone())).collect());
        for c in certs {
            if !c.verify(&self.public) || self.is_revoked(&c.node, c.issued_ms) {
                continue;
            }
            match self.members.iter().position(|m| m.node == c.node) {
                Some(i)
                    if c.issued_ms > self.members[i].issued_ms
                        || (c.issued_ms == self.members[i].issued_ms && c.sig > self.members[i].sig) =>
                {
                    self.members[i] = c.clone();
                    changed = true;
                }
                Some(_) => {}
                None => {
                    self.members.push(c.clone());
                    added = true;
                }
            }
        }
        if added {
            if self.members.len() > MAX_MEMBERS {
                self.members.sort_by(|a, b| (a.issued_ms, &a.node, &a.sig).cmp(&(b.issued_ms, &b.node, &b.sig)));
                if let Some(me_pos) = self.members.iter().position(|m| m.node == self.me.node)
                    && me_pos >= MAX_MEMBERS
                {
                    let me_cert = self.members.remove(me_pos);
                    self.members.truncate(MAX_MEMBERS - 1);
                    self.members.push(me_cert);
                } else {
                    self.members.truncate(MAX_MEMBERS);
                }
                if let Some(mut prev) = before_members {
                    let mut after: Vec<(String, i64, String)> =
                        self.members.iter().map(|m| (m.node.clone(), m.issued_ms, m.sig.clone())).collect();
                    prev.sort();
                    after.sort();
                    changed |= after != prev;
                } else {
                    changed = true;
                }
            } else {
                changed = true;
            }
        }
        if let Some(newer) = self.members.iter().find(|m| {
            m.node == self.me.node
                && (m.issued_ms > self.me.issued_ms
                    || (m.issued_ms == self.me.issued_ms && m.sig > self.me.sig))
        }) {
            self.me = newer.clone();
            changed = true;
        }
        changed
    }

    /// The holder may sign `node` a certificate: it is a member already, or
    /// there is room for one more member, and forgetting every member, the
    /// new one too, would still fit in [`MAX_REVOKED`].
    pub fn can_admit(&self, node: &PublicKey) -> bool {
        if self.trusted(node).is_some() {
            return true;
        }
        let id = node.to_string();
        let has_rev = |n: &str| self.revoked.iter().any(|r| r.node == n);
        let would = self.revoked.len()
            + self.members.iter().filter(|c| c.node != self.me.node && !has_rev(&c.node)).count()
            + usize::from(!has_rev(&id));
        self.members.len() < MAX_MEMBERS && would <= MAX_REVOKED
    }

    /// Forgets member `node` (holder): a revocation after every certificate
    /// it has, signed with `ring_key`; its certificate goes. Always taken
    /// for a member; `false` when `node` is not one (or is this device).
    pub fn revoke(&mut self, ring_key: &SecretKey, node: &PublicKey, now_ms: i64) -> bool {
        let id = node.to_string();
        if id == self.me.node {
            return false;
        }
        let Some(issued) = self.members.iter().filter(|c| c.node == id).map(|c| c.issued_ms).max() else { return false };
        let after = self.revoked.iter().filter(|r| r.node == id).map(|r| r.revoked_ms + 1).max().unwrap_or(i64::MIN);
        let rev = Revocation::issue(ring_key, node, now_ms.max(issued).max(after));
        let taken = self.take_revocation(&rev);
        self.prune();
        taken
    }

    /// Adds (or renews) a member's certificate signed here.
    pub fn admit(&mut self, cert: Cert) {
        match self.members.iter_mut().find(|m| m.node == cert.node) {
            Some(m) => *m = cert.clone(),
            None => self.members.push(cert.clone()),
        }
        if cert.node == self.me.node {
            self.me = cert;
        }
    }

    /// Reads `ring.json`: `None` when there is none. A file this device's
    /// certificate is not valid in is an error.
    pub fn load(path: &Path, me: &PublicKey) -> Result<Option<Self>, RingError> {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(RingError::Unreadable(e.to_string())),
        };
        let f: RingFile = serde_json::from_str(&text).map_err(|e| RingError::Unreadable(e.to_string()))?;
        Self::received(&f.ring, me, f.me, &f.members, &f.revoked).map(Some)
    }

    /// Writes `ring.json` atomically.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let f = RingFile {
            v: 1,
            ring: self.public.to_string(),
            me: self.me.clone(),
            members: self.members.clone(),
            revoked: self.revoked.clone(),
        };
        let text = serde_json::to_vec_pretty(&f).map_err(std::io::Error::other)?;
        write_atomic(path, &text, false)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn key(n: u8) -> SecretKey {
        SecretKey::from_bytes(&[n; 32])
    }

    #[test]
    fn only_a_single_member_without_revocations_is_solo_empty() {
        let rk = key(1);
        let peer = key(3).public();
        let mut ring = Ring::create(&rk, &key(2).public(), "PC", MeshKind::Pc, 1);
        assert!(ring.is_solo_empty());
        ring.admit(Cert::issue(&rk, &peer, "Pi", MeshKind::Pi, MeshScope::Owner, 2));
        assert_eq!(ring.members.len(), 2);
        assert!(!ring.is_solo_empty());
        assert!(ring.revoke(&rk, &peer, 3));
        assert_eq!((ring.members.len(), ring.revoked.len()), (1, 1));
        assert!(!ring.is_solo_empty());
    }

    #[test]
    fn a_certificate_verifies_only_with_its_ring_and_as_issued() {
        let (ring, other, pi) = (key(1), key(2), key(3).public());
        let c = Cert::issue(&ring, &pi, "Raspberry Pi", MeshKind::Pi, MeshScope::Owner, 1000);
        assert!(c.verify(&ring.public()));
        assert!(!c.verify(&other.public()), "another ring");
        let mut renamed = c.clone();
        renamed.name = "Evil".into();
        assert!(!renamed.verify(&ring.public()), "a changed name breaks the signature");
        let mut guest = c.clone();
        guest.scope = MeshScope::Guest;
        assert!(!guest.verify(&ring.public()));
        let mut bad = c.clone();
        bad.sig = "00".into();
        assert!(!bad.verify(&ring.public()));
    }

    #[test]
    fn names_are_cleaned_and_cut() {
        assert_eq!(clean_name("  Pi\n "), "Pi");
        let long = "Я".repeat(40);
        let cut = clean_name(&long);
        assert!(cut.len() <= 63 && cut.chars().all(|c| c == 'Я'));
        assert_eq!(cut.chars().count(), 31);
    }

    #[test]
    fn a_revocation_counts_for_certificates_up_to_it() {
        let ring_key = key(1);
        let (pc, pi) = (key(2).public(), key(3).public());
        let mut ring = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        ring.admit(Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20));
        assert!(ring.trusted(&pi).is_some());
        assert_eq!(ring.others().count(), 1);
        let rev = Revocation::issue(&ring_key, &pi, 30);
        assert!(ring.merge(&[], std::slice::from_ref(&rev)));
        assert!(!ring.merge(&[], std::slice::from_ref(&rev)), "once");
        assert!(ring.trusted(&pi).is_none());
        assert_eq!(ring.others().count(), 0);
        // Paired again later: a newer certificate counts.
        assert!(ring.merge(&[Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 40)], &[]));
        assert!(ring.trusted(&pi).is_some());
        // A revocation not signed by the ring is ignored.
        let forged = Revocation::issue(&key(9), &pi, 50);
        assert!(!ring.merge(&[], &[forged]));
        assert!(ring.trusted(&pi).is_some());
    }

    /// The holder forgets the TV: the Pi hears of it from the holder's list,
    /// the TV from anyone's, and finds itself out of the ring.
    #[test]
    fn a_revocation_goes_round_the_ring() {
        let ring_key = key(1);
        let (pc, pi, tv) = (key(2).public(), key(3).public(), key(4).public());
        let mut holder = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let pi_cert = Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20);
        let tv_cert = Cert::issue(&ring_key, &tv, "TV", MeshKind::Tv, MeshScope::Guest, 30);
        holder.admit(pi_cert.clone());
        holder.admit(tv_cert.clone());
        let mut at_pi = Ring::received(&holder.public.to_string(), &pi, pi_cert, &holder.members, &holder.revoked).unwrap();
        let mut at_tv = Ring::received(&holder.public.to_string(), &tv, tv_cert, &holder.members, &holder.revoked).unwrap();
        assert!(at_pi.trusted(&tv).is_some() && at_tv.trusted(&pi).is_some());
        holder.merge(&[], &[Revocation::issue(&ring_key, &tv, 40)]);
        assert!(at_pi.merge(&holder.members, &holder.revoked));
        assert!(at_pi.trusted(&tv).is_none(), "the Pi no longer trusts the TV");
        assert!(at_tv.merge(&at_pi.members, &at_pi.revoked));
        assert!(at_tv.me_revoked(), "the TV learns it was forgotten");
        assert!(!at_pi.merge(&at_tv.members, &at_tv.revoked), "nothing new comes back");
    }

    /// One revocation per device, the newest; the certificate it voids goes
    /// and an old copy of it coming round again is not taken back.
    #[test]
    fn revocations_stay_one_per_device_and_void_certificates_go() {
        let ring_key = key(1);
        let (pc, pi) = (key(2).public(), key(3).public());
        let mut ring = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let old = Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20);
        ring.admit(old.clone());
        assert!(ring.revoke(&ring_key, &pi, 30));
        assert_eq!(ring.members.len(), 1, "the voided certificate went");
        assert!(!ring.merge(&[old.clone()], &[]), "an old copy is not taken back");
        // Paired again and forgotten again: still one revocation.
        ring.admit(Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 40));
        assert!(ring.trusted(&pi).is_some());
        assert!(ring.revoke(&ring_key, &pi, 35), "after its newest certificate even with a clock behind");
        assert_eq!(ring.revoked.len(), 1);
        assert!(ring.revoked[0].revoked_ms >= 40);
        assert!(ring.trusted(&pi).is_none());
        // An older revocation changes nothing.
        assert!(!ring.merge(&[], &[Revocation::issue(&ring_key, &pi, 30)]));
        assert!(!ring.revoke(&ring_key, &pc, 50), "the holder does not forget itself");
        assert!(!ring.revoke(&ring_key, &key(7).public(), 50), "nor a stranger");
    }

    fn many(i: usize) -> PublicKey {
        let mut b = [7u8; 32];
        b[0] = (i & 0xff) as u8;
        b[1] = (i >> 8) as u8;
        SecretKey::from_bytes(&b).public()
    }

    /// The holder admits only devices it could still forget, and forgetting
    /// a member is never refused, even with the list of revocations full.
    #[test]
    fn a_member_can_always_be_forgotten() {
        let ring_key = key(1);
        let (pc, pi, tv) = (key(2).public(), key(3).public(), key(4).public());
        let mut ring = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let strangers: Vec<Revocation> = (0..MAX_REVOKED - 1).map(|i| Revocation::issue(&ring_key, &many(i), 5)).collect();
        assert!(ring.merge(&[], &strangers));
        assert_eq!(ring.revoked.len(), MAX_REVOKED - 1);
        assert!(ring.can_admit(&pi));
        ring.admit(Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20));
        assert!(!ring.can_admit(&tv), "forgetting both would not fit");
        assert!(ring.can_admit(&pi), "a member is renewed");
        assert!(ring.revoke(&ring_key, &pi, 30));
        assert_eq!(ring.revoked.len(), MAX_REVOKED);
        assert!(ring.trusted(&pi).is_none());
        // Full: a stranger's revocation is not kept, a member's still is.
        assert!(!ring.merge(&[], &[Revocation::issue(&ring_key, &many(9999), 5)]));
        let mut other = ring.clone();
        other.members.push(Cert::issue(&ring_key, &tv, "TV", MeshKind::Tv, MeshScope::Guest, 40));
        assert!(other.merge(&[], &[Revocation::issue(&ring_key, &tv, 50)]));
        assert!(other.trusted(&tv).is_none());
    }

    #[test]
    fn merging_takes_only_the_rings_newer_certificates() {
        let ring_key = key(1);
        let (pc, pi, tv) = (key(2).public(), key(3).public(), key(4).public());
        let mut ring = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let old = Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20);
        let new = Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Guest, 25);
        let foreign = Cert::issue(&key(9), &tv, "TV", MeshKind::Tv, MeshScope::Guest, 30);
        assert!(ring.merge(&[new.clone(), foreign], &[]));
        assert!(!ring.merge(&[old], &[]), "an older one changes nothing");
        assert_eq!(ring.trusted(&pi).map(|c| c.scope), Some(MeshScope::Guest));
        assert!(ring.trusted(&tv).is_none());
    }

    #[test]
    fn a_received_ring_must_carry_this_devices_certificate() {
        let ring_key = key(1);
        let (pc, pi) = (key(2).public(), key(3).public());
        let holder = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let cert = Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20);
        let got = Ring::received(&holder.public.to_string(), &pi, cert.clone(), &holder.members, &[]).unwrap();
        assert!(got.trusted(&pc).is_some());
        assert_eq!(got.tag(), holder.tag());
        assert_eq!(Ring::received(&holder.public.to_string(), &pc, cert.clone(), &[], &[]), Err(RingError::BadCert));
        let wrong = Cert::issue(&key(9), &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 20);
        assert_eq!(Ring::received(&holder.public.to_string(), &pi, wrong, &[], &[]), Err(RingError::BadCert));
        let rev = Revocation::issue(&ring_key, &pi, 20);
        assert_eq!(Ring::received(&holder.public.to_string(), &pi, cert, &[], &[rev]), Err(RingError::Revoked));
    }

    #[test]
    fn a_received_ring_rejects_oversized_membership_instead_of_truncating() {
        let ring_key = key(1);
        let me = many(0);
        let me_cert = Cert::issue(&ring_key, &me, "Me", MeshKind::Pc, MeshScope::Owner, 10);
        let mut members: Vec<Cert> = (1..=MAX_MEMBERS)
            .map(|i| Cert::issue(&ring_key, &many(i), &format!("Node-{i}"), MeshKind::Pc, MeshScope::Owner, 10 + i as i64))
            .collect();
        // `me` + MAX_MEMBERS other verified non-revoked members = MAX_MEMBERS + 1 -> rejected.
        assert_eq!(
            Ring::received(&ring_key.public().to_string(), &me, me_cert.clone(), &members, &[]),
            Err(RingError::TooManyMembers)
        );
        // Revoking one extra member brings active count back to MAX_MEMBERS -> accepted.
        let rev = Revocation::issue(&ring_key, &many(MAX_MEMBERS), 100);
        let ok = Ring::received(&ring_key.public().to_string(), &me, me_cert.clone(), &members, &[rev]).unwrap();
        assert_eq!(ok.members.len(), MAX_MEMBERS);
        // Duplicate or forged certs do not falsely trigger TooManyMembers.
        members.pop();
        members.push(members[0].clone());
        members.push(Cert::issue(&key(99), &many(500), "Forged", MeshKind::Pc, MeshScope::Owner, 50));
        let ok2 = Ring::received(&ring_key.public().to_string(), &me, me_cert, &members, &[]).unwrap();
        assert_eq!(ok2.members.len(), MAX_MEMBERS);
    }

    #[test]
    fn the_ring_file_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh").join("ring.json");
        let ring_key = key(1);
        let pc = key(2).public();
        assert_eq!(Ring::load(&path, &pc), Ok(None));
        let mut ring = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        ring.admit(Cert::issue(&ring_key, &key(3).public(), "Pi", MeshKind::Pi, MeshScope::Owner, 20));
        ring.save(&path).unwrap();
        assert_eq!(Ring::load(&path, &pc).unwrap(), Some(ring.clone()));
        // Someone else's file is not taken.
        assert!(Ring::load(&path, &key(5).public()).is_err());
        std::fs::write(&path, "{").unwrap();
        assert!(matches!(Ring::load(&path, &pc), Err(RingError::Unreadable(_))));
    }

    #[test]
    fn the_tag_is_short_hex() {
        let t = ring_tag(&key(1).public());
        assert_eq!(t.len(), 8);
        assert!(t.bytes().all(|b| b.is_ascii_hexdigit()));
    }

    #[test]
    fn multi_owner_concurrent_admissions_converge_identically() {
        let ring_key = key(1);
        let (pc, laptop, pi, phone) = (key(2).public(), key(3).public(), key(4).public(), key(5).public());

        let mut at_pc = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let lap_cert = Cert::issue(&ring_key, &laptop, "Laptop", MeshKind::Pc, MeshScope::Owner, 20);
        at_pc.admit(lap_cert.clone());
        let mut at_laptop = Ring::received(&at_pc.public.to_string(), &laptop, lap_cert, &at_pc.members, &at_pc.revoked).unwrap();

        // Both owners independently admit different devices while offline from each other.
        at_pc.admit(Cert::issue(&ring_key, &pi, "Pi", MeshKind::Pi, MeshScope::Owner, 100));
        at_laptop.admit(Cert::issue(&ring_key, &phone, "Phone", MeshKind::Phone, MeshScope::Owner, 100));

        assert!(at_pc.merge(&at_laptop.members, &at_laptop.revoked));
        assert!(at_laptop.merge(&at_pc.members, &at_pc.revoked));
        assert!(!at_pc.merge(&at_laptop.members, &at_laptop.revoked), "converged");
        assert!(!at_laptop.merge(&at_pc.members, &at_pc.revoked), "converged");
        for node in [&pc, &laptop, &pi, &phone] {
            assert_eq!(at_pc.trusted(node), at_laptop.trusted(node));
            assert!(at_pc.trusted(node).is_some());
        }
    }

    #[test]
    fn concurrent_cert_and_revocation_ties_break_deterministically() {
        let ring_key = key(1);
        let (pc, laptop, tv) = (key(2).public(), key(3).public(), key(4).public());
        let base = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);

        // Two owners concurrently issue different certs for TV at the exact same timestamp.
        let c_owner = Cert::issue(&ring_key, &tv, "TV", MeshKind::Tv, MeshScope::Owner, 50);
        let c_guest = Cert::issue(&ring_key, &tv, "TV", MeshKind::Tv, MeshScope::Guest, 50);
        assert_ne!(c_owner.sig, c_guest.sig);
        let winner = if c_owner.sig > c_guest.sig { c_owner.clone() } else { c_guest.clone() };

        let mut a = base.clone();
        assert!(a.merge(&[c_owner.clone()], &[]));
        let changed_a = a.merge(&[c_guest.clone()], &[]);
        assert_eq!(changed_a, c_guest.sig > c_owner.sig);
        assert_eq!(a.trusted(&tv), Some(&winner));

        let mut b = base.clone();
        assert!(b.merge(&[c_guest.clone()], &[]));
        let changed_b = b.merge(&[c_owner.clone()], &[]);
        assert_eq!(changed_b, c_owner.sig > c_guest.sig);
        assert_eq!(b.trusted(&tv), Some(&winner));
        assert!(!a.merge(&b.members, &b.revoked));
        assert!(!b.merge(&a.members, &a.revoked));

        // Tie-breaking also updates `self.me` identically when the tied cert is this device's own.
        let me_a = Cert::issue(&ring_key, &laptop, "Lap", MeshKind::Pc, MeshScope::Owner, 60);
        let me_b = Cert::issue(&ring_key, &laptop, "Lap", MeshKind::Pc, MeshScope::Guest, 60);
        let me_winner = if me_a.sig > me_b.sig { me_a.clone() } else { me_b.clone() };
        let mut r1 = Ring::received(&base.public.to_string(), &laptop, me_a.clone(), &base.members, &[]).unwrap();
        let mut r2 = Ring::received(&base.public.to_string(), &laptop, me_b.clone(), &base.members, &[]).unwrap();
        r1.merge(&[me_b], &[]);
        r2.merge(&[me_a], &[]);
        assert_eq!(r1.me, me_winner);
        assert_eq!(r2.me, me_winner);

        // Same-timestamp revocation is deterministic and idempotent.
        let rev = Revocation::issue(&ring_key, &tv, 80);
        assert!(a.merge(&[], std::slice::from_ref(&rev)));
        assert!(!a.merge(&[], std::slice::from_ref(&rev)));
        assert!(b.merge(&[], std::slice::from_ref(&rev)));
        assert_eq!(a.revoked, b.revoked);
    }

    #[test]
    fn non_canonical_cert_revocation_and_migration_encodings_are_rejected() {
        let ring_key = key(1);
        let target_key = key(9);
        let (pc, tv) = (key(2).public(), key(4).public());
        let mut ring = Ring::create(&ring_key, &pc, "PC", MeshKind::Pc, 10);
        let cert = Cert::issue(&ring_key, &tv, "TV", MeshKind::Tv, MeshScope::Guest, 20);
        assert!(cert.verify(&ring_key.public()));
        assert!(ring.merge(&[cert.clone()], &[]));

        // Whitespace-padded or uppercase node/sig cannot bypass canonical equality
        // or dodge revocation/dedup lookups.
        let mut padded_node = cert.clone();
        padded_node.node = format!(" {} ", cert.node);
        assert!(!padded_node.verify(&ring_key.public()));
        assert!(!ring.merge(&[padded_node], &[]));

        let mut upper_node = cert.clone();
        upper_node.node = cert.node.to_ascii_uppercase();
        assert!(!upper_node.verify(&ring_key.public()));

        let mut padded_sig = cert.clone();
        padded_sig.sig = format!("{} ", cert.sig);
        assert!(!padded_sig.verify(&ring_key.public()));

        let mut upper_sig = cert.clone();
        upper_sig.sig = cert.sig.to_ascii_uppercase();
        assert!(!upper_sig.verify(&ring_key.public()));

        let rev = Revocation::issue(&ring_key, &tv, 30);
        assert!(rev.verify(&ring_key.public()));

        let mut padded_rev_node = rev.clone();
        padded_rev_node.node = format!(" {}", rev.node);
        assert!(!padded_rev_node.verify(&ring_key.public()));

        let mut upper_rev_sig = rev.clone();
        upper_rev_sig.sig = rev.sig.to_ascii_uppercase();
        assert!(!upper_rev_sig.verify(&ring_key.public()));

        // Migration rejects non-canonical to_ring or sig_old_ring.
        let target_ring = Ring::create(&target_key, &pc, "PC", MeshKind::Pc, 40);
        let mig = RingMigration::new(&ring, &target_ring, &ring_key, 50, Vec::new());
        assert!(verify_migration(&ring, &mig.from_ring, &mig.to_ring, mig.issued_ms, &mig.sig_old_ring));
        assert!(!verify_migration(
            &ring,
            &mig.from_ring,
            &format!("{} ", mig.to_ring),
            mig.issued_ms,
            &mig.sig_old_ring
        ));
        assert!(!verify_migration(
            &ring,
            &mig.from_ring,
            &mig.to_ring,
            mig.issued_ms,
            &mig.sig_old_ring.to_ascii_uppercase()
        ));
    }
}
