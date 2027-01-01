//! The library's files on the owner's devices.
//!
//! **Pulling** (a device with a storing profile): the ring holder tells
//! each device what it stores (its presence, [`Assigned`]; the last word is
//! kept in `mesh/replica.json` for when the holder is away). From the
//! synced catalog the device works out what it should hold — «Полная
//! копия»: every track's file and every lossless master; «Библиотека»:
//! every track's file; «Избранное»: «Любимые» and the pinned playlists up
//! to the cap — and pulls what it lacks from the owner's devices that have
//! it, through the tunnel: a song's best file by its hash from
//! `/v1/media/tracks/{id}/audio?hash=` (the original as it is:
//! [`nikgob_view::MeshFormat`]), a master from `/v1/replica/masters/{hash}`.
//! What it holds is what is on its disk now, not what rows say: a file
//! inside its folders (links resolved), the very file (what it hashed to
//! while its size and change time are the same, else read again, a few a
//! plan; one not read yet waits). At most [`AT_ONCE`] files at a time,
//! paced to [`RATE`], resumed from a part left by an earlier try (Range),
//! checked against its BLAKE3 before it is kept, paused by the owner
//! (here, or on the device that asks it in its presence; the pauses asked
//! here outlive a restart), never past [`MIN_FREE`] left on the disks it
//! writes to (the running pulls' bytes reserved, [`UNKNOWN_SIZE`] for a
//! file of a size not known; each write weighed against the free space
//! seen, looked at again every [`ROOM_STEP`]; each placement weighed on
//! the disk it goes to; a disk whose free space is not known gets
//! nothing). A new profile or new pins drop the old plan at once. The
//! parts wait in `<library>/.musiclib/replica` under names no one can
//! guess, found by listing the folder and opened never through a link; a
//! file lands as the library lays songs out (`Artist/YYYY - Album/NN -
//! Title.ext`, a master in the masters folder), only in folders inside
//! them, never over another file, checked again after a copy across disks,
//! and becomes this device's own (a source, a master row, a `replica` row).
//! The sending device writes nothing. What the plan gives the device and
//! what of it it holds (bytes) goes out in its presence
//! ([`crate::presence::Presence::copy`]): the cards show the device's own
//! word; the owner's computer counts only for a build that does not tell
//! it.
//!
//! **Copies of this computer's masters** (a device with a window): every
//! [`AUDIT_EVERY`] each owner device online is asked which of this
//! computer's masters it holds (`/v1/replica/check`) and the `replica`
//! rows follow its answer; right before masters go to the Trash the
//! devices read their copies again ([`recheck`]).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{Metadata, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Body;
use nikgob_core::model::{Codec, Source, SourceKind};
use nikgob_library::Library;
use nikgob_core::model::TrackId;
use nikgob_library::replica::{CheckAnswer, CheckAsk, Held, HeldFile, Keep, MasterItem, MastersPage, Offer, Want, best_offers_for, held_satisfies, held_satisfies_for, plan_tracks, plan_tracks_for};
use nikgob_view::{Command, MeshCopy, MeshKind, MeshProfile, MeshScope, MeshTransfer, Status};
use parking_lot::Mutex;
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::sync::Notify;
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::Shared;
use crate::connect::{clean_ext, clean_hash, range_starts_at};
use crate::presence::Assigned;

#[path = "replica/plan.rs"]
mod plan;
#[path = "replica/io.rs"]
mod io;
#[path = "replica/audit.rs"]
mod audit;

pub(crate) use audit::{audit, count_copies, recheck};
pub(crate) use plan::copy_stats;
#[cfg(test)]
use audit::confirmed;
#[cfg(test)]
use io::{Part, find_part, open_part, place_song, put_in_place, receive_paced, verify_part, write_note};
#[cfg(test)]
use plan::{Rehash, held_on_disk, masters_on_disk, plan_masters};
use io::{PullOutcome, pull};
use plan::replan;

#[cfg(all(test, unix))]
use io::blake3_plain;
#[cfg(test)]
use io::{place_master, read_note};
#[cfg(test)]
use plan::{masters_bytes, masters_plan, masters_progress, planned_bytes, songs_progress};

/// Files pulled at once per online LAN peer.
pub(crate) const AT_ONCE: usize = 2;
/// Files pulled at once over non-LAN / Tailscale tunnels.
pub(crate) const TUNNEL_AT_ONCE: usize = 1;
/// Upper cap on total concurrent pulls across all online owner peers.
pub(crate) const MAX_AT_ONCE: usize = 6;
/// How long a peer that failed a transfer is deprioritized behind healthy peers.
const PEER_COOL: Duration = Duration::from_secs(30);
/// Longest cooldown after repeated transport failures on a peer.
const PEER_COOL_MAX: Duration = Duration::from_secs(300);
/// How far ahead in the queue we scan to keep idle peers busy in parallel.
const PICK_WINDOW: usize = 32;
/// Bytes a second all pulls together take at most on LAN (the home network
/// and the music playing keep their room).
pub(crate) const RATE: f64 = (32u64 << 20) as f64;
/// Gentle rate limit when pulling over non-LAN / Tailscale peers so relays
/// and interactive streaming never get saturated.
pub(crate) const TUNNEL_RATE: f64 = (3u64 << 20) as f64;
/// What the pacing lets run ahead of it.
const BURST: Duration = Duration::from_millis(250);
/// What is left on the disk: a file that would go below waits.
pub(crate) const MIN_FREE: u64 = 2 << 30;
/// The pause between two files started.
const GAP: Duration = Duration::from_millis(200);
/// The whole library is planned again at most this often.
const PLAN_AGAIN: Duration = Duration::from_secs(120);
/// Fallback replan interval while completely idle and neither local catalog nor
/// any online owner peer's `sync_rev` has changed since the last clean plan.
const PLAN_IDLE_FALLBACK: Duration = Duration::from_secs(30 * 60);
/// A device's list of masters is asked again after this.
const MASTERS_AGAIN: Duration = Duration::from_secs(30 * 60);
/// Jobs kept from one plan (the next plan comes when they are done).
const QUEUE_MAX: usize = 5_000;
/// A file's head is waited for this long, then its bytes this long apart.
const HEAD_WAIT: Duration = Duration::from_secs(15);
const STALL: Duration = Duration::from_secs(30);
/// A file that failed waits this long, doubling, at most an hour.
const RETRY_MIN: Duration = Duration::from_secs(60);
const RETRY_MAX: Duration = Duration::from_secs(3_600);
/// The largest file pulled (a hi-res disc image fits).
const FILE_MAX: u64 = 8 << 30;
/// Failures remembered at most.
const FAILS_MAX: usize = 10_000;
/// Masters a page asks for, hashes a check asks about.
const PAGE: u32 = 500;
/// The least time between two small requests of a loop.
const PACE: Duration = Duration::from_millis(70);
/// The largest JSON answer taken.
const JSON_MAX: usize = 32 << 20;
/// A JSON request's answer is waited for this long (a check reads files).
const ASK_WAIT: Duration = Duration::from_secs(120);
/// The copies of this computer's masters are asked about this often per
/// device (sooner again after a failure).
const AUDIT_EVERY: Duration = Duration::from_secs(10 * 60);
const AUDIT_RETRY: Duration = Duration::from_secs(2 * 60);
const AUDIT_TICK: Duration = Duration::from_secs(60);
/// What each device holds of its plan is counted again this often (the
/// map's cards).
const COPIES_EVERY: Duration = Duration::from_secs(60);
/// The first count comes this soon after the mesh starts (the holder's
/// word is out by then).
const COPIES_FIRST: Duration = Duration::from_secs(10);
/// Masters a second look asks a device about at once, and how long it may
/// read them.
const RECHECK_BATCH: usize = 10;
const RECHECK_WAIT: Duration = Duration::from_secs(5 * 60);
/// Where the profile the holder gave is kept, in the mesh's folder.
const SAVED: &str = "replica.json";
/// Where the pauses asked here are kept, in the mesh's folder.
pub(crate) const PAUSED: &str = "replica-paused.json";
/// While a file is written, the disk's free space is looked at again each
/// time this much more came (each write is weighed against what was seen
/// then, less what came since).
const ROOM_STEP: u64 = 4 << 20;
/// What a file of a size not known keeps free for itself on the disks
/// while it is pulled.
const UNKNOWN_SIZE: u64 = 200 << 20;
/// A disk without room (or whose room is not known) is looked at again
/// after this.
const ROOM_WAIT: Duration = Duration::from_secs(60);
/// Files of «Избранное» whose size is not known are asked for it, at most
/// this many a plan.
const SIZE_ASKS: usize = 200;
/// Sizes learned (or asked for in vain) kept at most.
const SIZES_MAX: usize = 50_000;
/// Files here whose hash is not known for their size and change time are
/// read again, at most this many and this many bytes a plan (the first one
/// whatever its size); the others wait for the next plan.
const REHASH_FILES: usize = 200;
const REHASH_BYTES: u64 = 4 << 30;
/// The longest note of a part read.
const NOTE_MAX: u64 = 512;
/// Windows: open a link or another reparse point itself, not what it
/// points to; the attribute that tells one.
#[cfg(windows)]
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
#[cfg(windows)]
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

/// What the service keeps of the copies (in [`Shared`]).
#[derive(Default)]
pub(crate) struct ReplicaShared {
    /// This device's pull now (none: nothing to pull).
    transfer: Mutex<Option<MeshTransfer>>,
    /// What this device's plan gives it and what of it it holds (none: no
    /// such plan).
    copy: Mutex<Option<MeshCopy>>,
    /// This device's effective storage assignment (local edit or latest from
    /// an owner peer, persisted in `mesh/replica.json`).
    assigned: Mutex<Option<Assigned>>,
    /// The devices whose pulls the owner paused here (this one's id: its
    /// own).
    paused: Mutex<HashSet<String>>,
    /// Wakes the loop (a pause, a resume, a local profile/pin change).
    pub(crate) poke: Notify,
    /// Where the pauses are kept (none: not kept).
    file: Option<PathBuf>,
    /// Where this device's storage assignment is kept (`mesh/replica.json`).
    assigned_file: Option<PathBuf>,
}

impl ReplicaShared {
    /// The pauses kept in `file` and this device's kept assignment in the
    /// sibling `replica.json`: restored before the pull loop starts.
    pub(crate) fn load(file: PathBuf) -> Self {
        let paused: HashSet<String> =
            std::fs::read(&file).ok().and_then(|b| serde_json::from_slice::<Vec<String>>(&b).ok()).unwrap_or_default().into_iter().collect();
        if !paused.is_empty() {
            log::info!("replica: {} devices' pulls paused here", paused.len());
        }
        let assigned_file = file.parent().map(|d| d.join(SAVED));
        let assigned = assigned_file
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<Assigned>(&b).ok());
        Self {
            paused: Mutex::new(paused),
            assigned: Mutex::new(assigned),
            file: Some(file),
            assigned_file,
            ..Self::default()
        }
    }

    pub(crate) fn transfer(&self) -> Option<MeshTransfer> {
        *self.transfer.lock()
    }

    pub(crate) fn copy(&self) -> Option<MeshCopy> {
        *self.copy.lock()
    }

    pub(crate) fn assigned(&self) -> Option<Assigned> {
        self.assigned.lock().clone()
    }

    pub(crate) fn set_assigned(&self, next: Assigned) {
        let changed = {
            let mut g = self.assigned.lock();
            if g.as_ref() == Some(&next) {
                false
            } else {
                *g = Some(next.clone());
                true
            }
        };
        if !changed {
            return;
        }
        if let Some(file) = &self.assigned_file {
            match serde_json::to_vec(&next) {
                Ok(bytes) => {
                    if let Err(e) = crate::keys::write_atomic(file, &bytes, false) {
                        log::warn!("replica: {}: {e}", file.display());
                    }
                }
                Err(e) => log::warn!("replica: the profile not kept: {e}"),
            }
        }
        log::info!("replica: this device stores «{}»", next.profile.label());
        self.poke.notify_one();
    }

    pub(crate) fn clear_assigned(&self) {
        let had = self.assigned.lock().take().is_some();
        if let Some(file) = &self.assigned_file {
            let _ = crate::keys::remove_file_retry(file);
        }
        if had {
            self.poke.notify_one();
        }
    }

    pub(crate) fn clear_paused(&self) {
        let had = {
            let mut p = self.paused.lock();
            let had = !p.is_empty();
            p.clear();
            had
        };
        if let Some(file) = &self.file {
            let _ = crate::keys::remove_file_retry(file);
        }
        if had {
            self.poke.notify_one();
        }
    }

    pub(crate) fn pause_list(&self) -> Vec<String> {
        let mut v: Vec<String> = self.paused.lock().iter().cloned().collect();
        v.sort();
        v
    }

    pub(crate) fn set_paused(&self, node: &str, on: bool) {
        {
            let mut p = self.paused.lock();
            if on {
                p.insert(node.to_owned());
            } else {
                p.remove(node);
            }
        }
        if let Some(file) = &self.file {
            let list = self.pause_list();
            match serde_json::to_vec(&list) {
                Ok(bytes) => {
                    if let Err(e) = crate::keys::write_atomic(file, &bytes, false) {
                        log::warn!("replica: the pauses not kept: {}: {e}", file.display());
                    }
                }
                Err(e) => log::warn!("replica: the pauses not kept: {e}"),
            }
        }
        self.poke.notify_one();
    }
}

struct PaceState {
    rate: f64,
    next: Option<Instant>,
}

/// Keeps the pulls' bytes under its active rate together.
pub(crate) struct Pace {
    state: Mutex<PaceState>,
}

impl Pace {
    pub(crate) fn new(rate: f64) -> Self {
        Self { state: Mutex::new(PaceState { rate: rate.max(1.0), next: None }) }
    }

    /// Updates the pacing rate live (e.g. LAN vs. non-LAN / Tailscale).
    pub(crate) fn set_rate(&self, rate: f64) {
        self.state.lock().rate = rate.max(1.0);
    }

    /// Waits as long as `n` bytes take at the rate.
    pub(crate) async fn take(&self, n: usize) {
        let wait = {
            let now = Instant::now();
            let mut s = self.state.lock();
            let at = s.next.filter(|t| *t > now).unwrap_or(now) + Duration::from_secs_f64(n as f64 / s.rate);
            s.next = Some(at);
            at.saturating_duration_since(now).saturating_sub(BURST)
        };
        if !wait.is_zero() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// What the running pulls share.
pub(crate) struct Ctl {
    /// Stop between two pieces (paused, or nothing to pull any more): the
    /// part stays for the next try.
    pub(crate) stop: AtomicBool,
    /// The plan's number: a pull of an older plan stops between two
    /// pieces (a new profile or new pins).
    pub(crate) era: AtomicU64,
    /// Bytes pulled in this round (a resumed part counts whole).
    pub(crate) received: AtomicU64,
    /// Bytes the running pulls may still write: kept free on the disks
    /// ([`Reserve`]).
    pub(crate) reserved: AtomicU64,
    /// What the disks keep free besides ([`MIN_FREE`]).
    pub(crate) keep_free: u64,
    pub(crate) pace: Pace,
}

impl Ctl {
    pub(crate) fn new(rate: f64) -> Self {
        Self {
            stop: AtomicBool::new(false),
            era: AtomicU64::new(0),
            received: AtomicU64::new(0),
            reserved: AtomicU64::new(0),
            keep_free: MIN_FREE,
            pace: Pace::new(rate),
        }
    }

    /// Whether a pull of plan `era` stops now.
    fn halted(&self, era: u64) -> bool {
        self.stop.load(Ordering::Relaxed) || self.era.load(Ordering::Relaxed) != era
    }
}

/// A running pull's share of the room kept on the disks
/// ([`Ctl::reserved`]): what it may still write; what it did not write
/// goes back when it ends.
pub(crate) struct Reserve {
    ctl: Arc<Ctl>,
    left: u64,
}

impl Reserve {
    pub(crate) fn new(ctl: Arc<Ctl>, bytes: u64) -> Self {
        ctl.reserved.fetch_add(bytes, Ordering::Relaxed);
        Self { ctl, left: bytes }
    }

    /// `n` bytes written: that much less is kept for them.
    fn wrote(&mut self, n: u64) {
        let k = n.min(self.left);
        self.left -= k;
        self.ctl.reserved.fetch_sub(k, Ordering::Relaxed);
    }

    /// What the other running pulls keep.
    fn others(&self) -> u64 {
        self.ctl.reserved.load(Ordering::Relaxed).saturating_sub(self.left)
    }
}

impl Drop for Reserve {
    fn drop(&mut self) {
        self.ctl.reserved.fetch_sub(self.left, Ordering::Relaxed);
    }
}

/// What a placement must leave on the disk it writes to: the reserve and
/// what the other pulls keep.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Room {
    pub(crate) keep: u64,
    pub(crate) others: u64,
}

impl Room {
    /// Whether the disk of `dir` takes `size` more bytes and still keeps
    /// it; a disk whose free space is not known does not.
    fn fits(&self, dir: &Path, size: u64) -> bool {
        existing(dir).and_then(nikgob_runtime::free_bytes).is_some_and(|free| free >= size.saturating_add(self.others).saturating_add(self.keep))
    }
}

/// Why a pull did not end with the file kept.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Failed {
    /// Stopped between two pieces: its part stays, it goes on later.
    Stopped,
    /// The disk came near its reserve: its part stays, it waits for room.
    NoRoom,
    /// No device asked has it.
    NotThere,
    Bad(String),
}

/// A file to pull.
#[derive(Clone, Debug)]
enum Job {
    /// A song's file: from the devices of its offers.
    Track(Want),
    /// A lossless master, from the devices that list it.
    Master { item: MasterItem, from: Vec<String> },
}

impl Job {
    /// The name of its part (and of its failures).
    fn key(&self) -> String {
        match self {
            Self::Track(w) => format!("t-{}", w.track_id),
            Self::Master { item, .. } => format!("m-{}", item.hash),
        }
    }

    fn size(&self) -> u64 {
        match self {
            Self::Track(w) => w.size(),
            Self::Master { item, .. } => item.size,
        }
    }

    /// The very file it is (its BLAKE3).
    fn hash(&self) -> &str {
        match self {
            Self::Track(w) => &w.file_hash,
            Self::Master { item, .. } => &item.hash,
        }
    }

    /// The devices it may come from.
    fn holders(&self) -> Vec<String> {
        match self {
            Self::Track(w) => w.offers.iter().map(|o| o.node_id.clone()).collect(),
            Self::Master { from, .. } => from.clone(),
        }
    }
}

/// Where the files land: the library folder and the masters folder.
#[derive(Clone, Debug)]
pub(crate) struct Dirs {
    pub(crate) library: PathBuf,
    pub(crate) masters: PathBuf,
    /// Phone Opus-only mode: skip lossless masters and transcode lossless tracks to Opus.
    pub(crate) opus_only: bool,
    /// Target VBR bitrate when transcoding lossless tracks to Opus.
    pub(crate) opus_bitrate: u32,
}

/// A file that failed: how often, and when it is tried again.
struct Waiting {
    fails: u32,
    until: Instant,
}

/// Snapshot of local catalog and online owner peer sync revisions captured
/// when a clean replan produced an empty queue with no pending retries.
type IdleSig = (u64, Vec<(String, Option<u64>)>);

/// What the loop keeps between turns.
#[derive(Default)]
struct Puller {
    queue: VecDeque<Job>,
    /// When the queue was planned, and for what.
    planned_at: Option<Instant>,
    plan_for: Option<Assigned>,
    plan_opus_only: bool,
    /// `(local_change_log_rev, sorted (peer, peer_sync_rev))` captured when a
    /// clean replan produced an empty queue with no pending retries.
    idle_sig: Option<IdleSig>,
    /// The last plan was cut at [`QUEUE_MAX`]: the next comes as soon as
    /// it is done, the round goes on.
    cut: bool,
    failed: HashMap<String, Waiting>,
    /// The devices' lists of masters, and when each came.
    masters: HashMap<String, (Instant, Vec<MasterItem>)>,
    /// The sizes of files no device told, learned by asking (None: asked
    /// in vain; asked again once all the others were), by hash, for the
    /// session.
    sizes: HashMap<String, Option<u64>>,
    /// The ring public key this puller's saved profile/plan belongs to.
    ring_pub: Option<iroh::PublicKey>,
    /// The holder's last word (also kept on disk).
    saved: Option<Assigned>,
    /// Currently running pulls assigned to each primary peer.
    in_flight: HashMap<String, usize>,
    /// Per-peer start pacing so consecutive starts to the same peer stay `GAP` apart.
    peer_start: HashMap<String, Instant>,
    /// Recent transport failures per peer: `(consecutive_fails, cooldown_until)`.
    peer_fails: HashMap<String, (u32, Instant)>,
    /// Monotonic round-robin cursor for balanced tie-breaking across equal-load peers.
    rr_cursor: u64,
    /// No file starts before this (a disk without room).
    room_wait: Option<Instant>,
    /// The round's bytes in all (done ones included).
    total: u64,
    /// For the speed: the bytes and the time of the last turn.
    last: Option<(u64, Instant)>,
    speed: f64,
    /// What its plan gives it and what of it it holds (none: no plan).
    copy: Option<MeshCopy>,
}

impl Puller {
    fn waiting(&self, key: &str) -> bool {
        self.failed.get(key).is_some_and(|w| Instant::now() < w.until)
    }

    fn fail(&mut self, key: String) {
        if self.failed.len() >= FAILS_MAX && !self.failed.contains_key(&key) {
            self.failed.clear();
        }
        let w = self.failed.entry(key).or_insert(Waiting { fails: 0, until: Instant::now() });
        w.fails = w.fails.saturating_add(1);
        w.until = Instant::now() + retry_after(w.fails);
    }

    fn note_peer_fail(&mut self, peer: String, now: Instant) {
        let entry = self.peer_fails.entry(peer).or_insert((0, now));
        entry.0 = entry.0.saturating_add(1);
        let mult = 1u32 << entry.0.saturating_sub(1).min(4);
        entry.1 = now + PEER_COOL.saturating_mul(mult).min(PEER_COOL_MAX);
    }

    fn release_peer(&mut self, peer: &str) {
        if let Some(n) = self.in_flight.get_mut(peer) {
            *n = n.saturating_sub(1);
            if *n == 0 {
                self.in_flight.remove(peer);
            }
        }
    }

    /// Picks the next launchable job from the front [`PICK_WINDOW`] entries of
    /// `self.queue`, returning the job and its load-balanced peer order.
    #[cfg(test)]
    fn pick_next_job(&mut self, peers: &[String], now: Instant) -> Option<(Job, Vec<String>)> {
        self.pick_next_job_for(peers, None, now)
    }

    /// Like [`Self::pick_next_job`], enforcing [`TUNNEL_AT_ONCE`] for peers not
    /// in `lan_peers` and preferring direct LAN peers over tunnel peers.
    fn pick_next_job_for(
        &mut self,
        peers: &[String],
        lan_peers: Option<&HashSet<String>>,
        now: Instant,
    ) -> Option<(Job, Vec<String>)> {
        let non_lan_in_flight: usize = lan_peers.map_or(0, |lan| {
            self.in_flight.iter().filter(|(peer, _)| !lan.contains(*peer)).map(|(_, n)| *n).sum()
        });
        let mut idx = 0usize;
        let mut inspected = 0usize;
        while idx < self.queue.len() && inspected < PICK_WINDOW {
            let holders: Vec<String> = self.queue[idx].holders().into_iter().filter(|p| peers.contains(p)).collect();
            if holders.is_empty() || self.waiting(&self.queue[idx].key()) {
                self.queue.remove(idx);
                continue;
            }
            inspected += 1;
            let mut ordered = order_peers(&holders, &self.in_flight, &self.peer_fails, now, self.rr_cursor);
            if let Some(lan) = lan_peers {
                ordered.sort_by_key(|p| {
                    let cooling = self.peer_fails.get(p).is_some_and(|(_, until)| now < *until);
                    (cooling, !lan.contains(p))
                });
            }
            let any_healthy = ordered.iter().any(|p| !self.peer_fails.get(p).is_some_and(|(_, until)| now < *until));
            let chosen_pos = ordered.iter().position(|p| {
                let cooling = self.peer_fails.get(p).is_some_and(|(_, until)| now < *until);
                if any_healthy && cooling {
                    return false;
                }
                let is_lan = lan_peers.is_none_or(|lan| lan.contains(p));
                if !is_lan && non_lan_in_flight >= TUNNEL_AT_ONCE {
                    return false;
                }
                let cap = if is_lan { AT_ONCE } else { TUNNEL_AT_ONCE };
                let load = self.in_flight.get(p).copied().unwrap_or(0);
                let paced = self.peer_start.get(p).is_some_and(|t| now < *t);
                load < cap && !paced
            });
            if let Some(pos) = chosen_pos {
                if pos > 0 {
                    let p = ordered.remove(pos);
                    ordered.insert(0, p);
                }
                let job = self.queue.remove(idx)?;
                return Some((job, ordered));
            }
            idx += 1;
        }
        None
    }
}

/// Effective total concurrent pulls across `peer_count` online owner peers.
pub(crate) fn effective_limit(peer_count: usize) -> usize {
    peer_count.max(1).saturating_mul(AT_ONCE).min(MAX_AT_ONCE)
}

/// Effective total concurrent pulls given online `peers` and the subset on
/// direct LAN (`lan_peers`); non-LAN / Tailscale pulls are capped to [`TUNNEL_AT_ONCE`].
pub(crate) fn effective_limit_for(peers: &[String], lan_peers: &HashSet<String>) -> usize {
    let lan_count = peers.iter().filter(|p| lan_peers.contains(*p)).count();
    if lan_count == 0 {
        TUNNEL_AT_ONCE
    } else {
        effective_limit(lan_count)
    }
}

/// Orders online `holders` for balanced parallel pulling:
/// 1. Healthy peers come ahead of peers in transport-failure cooldown.
/// 2. Peers with fewer active pulls come first.
/// 3. Equal-load peers rotate deterministically by `rr`.
pub(crate) fn order_peers(
    holders: &[String],
    in_flight: &HashMap<String, usize>,
    peer_fails: &HashMap<String, (u32, Instant)>,
    now: Instant,
    rr: u64,
) -> Vec<String> {
    let mut unique: Vec<String> = Vec::with_capacity(holders.len());
    for h in holders {
        if !unique.contains(h) {
            unique.push(h.clone());
        }
    }
    if unique.len() <= 1 {
        return unique;
    }
    unique.sort();
    let len = unique.len();
    let shift = (rr as usize) % len;
    let mut ranked: Vec<(bool, usize, u32, usize, String)> = unique
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let (fail_count, cooling) = peer_fails.get(&p).map(|(n, until)| (*n, now < *until)).unwrap_or((0, false));
            let load = in_flight.get(&p).copied().unwrap_or(0);
            let rotated = (i + len - shift) % len;
            (cooling, load, if cooling { fail_count } else { 0 }, rotated, p)
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1, a.2, a.3).cmp(&(b.0, b.1, b.2, b.3)));
    ranked.into_iter().map(|(_, _, _, _, p)| p).collect()
}

/// The wait after `fails` failures of a file.
pub(crate) fn retry_after(fails: u32) -> Duration {
    RETRY_MIN.saturating_mul(1u32 << fails.saturating_sub(1).min(10)).min(RETRY_MAX)
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> nikgob_library::Result<T> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

// ------------------------------------------------------------- the ring

/// The owner's devices online now, by node id (none when this device is
/// not an owner's).
fn owner_peers(sh: &Shared) -> Vec<String> {
    let s = sh.state.lock();
    let Some(r) = s.ring.as_ref() else { return Vec::new() };
    if r.me.scope != MeshScope::Owner {
        return Vec::new();
    }
    let mut out: Vec<String> = r
        .others()
        .filter(|c| c.scope == MeshScope::Owner)
        .filter(|c| c.node_id().and_then(|id| s.peers.get(&id)).is_some_and(|p| p.link.is_some()))
        .map(|c| c.node.clone())
        .collect();
    out.sort();
    out
}

/// The presences of the owner's devices online now.
fn owner_presences(sh: &Shared) -> Vec<crate::presence::Presence> {
    let s = sh.state.lock();
    let Some(r) = s.ring.as_ref() else { return Vec::new() };
    s.peers
        .iter()
        .filter(|(id, p)| p.link.is_some() && r.trusted(id).is_some_and(|c| c.scope == MeshScope::Owner))
        .filter_map(|(_, p)| p.presence.clone())
        .collect()
}

/// The presences of the owner's devices online now, paired with each
/// publisher's node id for deterministic LWW tie-breaking.
fn owner_presences_with_id(sh: &Shared) -> Vec<(String, crate::presence::Presence)> {
    let s = sh.state.lock();
    let Some(r) = s.ring.as_ref() else { return Vec::new() };
    s.peers
        .iter()
        .filter(|(id, p)| p.link.is_some() && r.trusted(id).is_some_and(|c| c.scope == MeshScope::Owner))
        .filter_map(|(id, p)| p.presence.clone().map(|pr| (id.to_string(), pr)))
        .collect()
}

/// Best remote storage assignment for `me` across owner `presences`:
/// highest `(updated_ms, holder, publisher_node_id)` wins (matching
/// `merge_assigns`); legacy entries (`updated_ms == 0`) are only accepted
/// from the ring holder.
pub(crate) fn assigned_by_with_id(presences: &[(String, crate::presence::Presence)], me: &str) -> Option<Assigned> {
    let mut best: Option<(Assigned, bool, &str)> = None;
    for (publisher, p) in presences {
        let Some(a) = p.assign.iter().find(|a| a.node == me) else { continue };
        if !p.holder && a.updated_ms <= 0 {
            continue;
        }
        let replace = match &best {
            None => true,
            Some((cur, cur_holder, cur_pub)) => {
                (a.updated_ms, p.holder, publisher.as_str()) > (cur.updated_ms, *cur_holder, *cur_pub)
            }
        };
        if replace {
            best = Some((a.clone(), p.holder, publisher.as_str()));
        }
    }
    best.map(|(a, _, _)| a)
}

#[cfg(test)]
pub(crate) fn assigned_by(presences: &[crate::presence::Presence], me: &str) -> Option<Assigned> {
    let tagged: Vec<(String, crate::presence::Presence)> = presences
        .iter()
        .enumerate()
        .map(|(i, p)| (format!("peer-{i:04}"), p.clone()))
        .collect();
    assigned_by_with_id(&tagged, me)
}

fn assign_tie_key(a: &Assigned) -> (String, bool, &[nikgob_core::model::PlaylistId]) {
    (a.profile.key(), a.liked, a.playlists.as_slice())
}

/// Whether a remote assignment `remote` should supersede `current`.
pub(crate) fn should_adopt(current: Option<&Assigned>, remote: &Assigned) -> bool {
    match current {
        None => true,
        Some(cur) if cur == remote => false,
        Some(cur) if remote.updated_ms > cur.updated_ms => true,
        Some(cur) if remote.updated_ms == cur.updated_ms && remote.updated_ms > 0 => {
            assign_tie_key(remote) > assign_tie_key(cur)
        }
        Some(cur) if remote.updated_ms == 0 && cur.updated_ms == 0 => true,
        Some(_) => false,
    }
}

/// Whether the pulls of `me` are paused: by the owner here (`here`), or by
/// a device that asks it in its presence.
pub(crate) fn paused_by(here: &HashSet<String>, presences: &[crate::presence::Presence], me: &str) -> bool {
    here.contains(me) || presences.iter().any(|p| p.pause.iter().any(|n| n == me))
}

/// Phones never store lossless FLAC masters, so any legacy or remote
/// `MeshProfile::Full` assignment is clamped down to `MeshProfile::Library`.
pub(crate) fn effective_profile_for(kind: MeshKind, profile: MeshProfile) -> MeshProfile {
    if kind == MeshKind::Phone && profile == MeshProfile::Full {
        MeshProfile::Library
    } else {
        profile
    }
}

/// Phones always replicate lossless tracks as Opus, regardless of legacy
/// `phone_opus_only = false` preferences.
pub(crate) fn effective_opus_only(kind: MeshKind, pref: bool) -> bool {
    pref || kind == MeshKind::Phone
}

/// Bulk replica pulls auto-pause while offline, metered (cellular/hotspot),
/// or in low-bandwidth mode so `.part` files stay resumable for Wi-Fi.
pub(crate) fn paused_by_network(network_offline: bool, offline_mode: bool, network_metered: bool, low_bandwidth: bool) -> bool {
    network_offline || offline_mode || network_metered || low_bandwidth
}

/// Returns `a` with its storage profile clamped for `kind`.
pub(crate) fn clamp_assigned(kind: MeshKind, mut a: Assigned) -> Assigned {
    a.profile = effective_profile_for(kind, a.profile);
    a
}

/// This device's effective storage assignment (local edit or latest from
/// any owner peer); cleared if this device leaves or switches rings.
fn assignment(sh: &Shared, me: &str, st: &mut Puller, ctl: &Ctl) -> Option<Assigned> {
    let kind = sh.kind();
    let ring_pub = {
        let s = sh.state.lock();
        s.ring
            .as_ref()
            .filter(|r| r.me.scope == MeshScope::Owner && !r.me_revoked())
            .map(|r| r.public)
    };
    let Some(ring_pub) = ring_pub else {
        st.ring_pub = None;
        if st.saved.is_some() || st.plan_for.is_some() || !st.queue.is_empty() {
            st.saved = None;
            st.masters.clear();
            st.failed.clear();
            st.peer_fails.clear();
            drop_plan(st, ctl);
        }
        sh.replica.clear_assigned();
        return None;
    };
    if st.ring_pub.is_some_and(|prev| prev != ring_pub) {
        log::info!("replica: ring changed; clearing previous ring profile and plan");
        st.saved = None;
        st.masters.clear();
        st.failed.clear();
        st.peer_fails.clear();
        drop_plan(st, ctl);
    }
    st.ring_pub = Some(ring_pub);
    // Sync with any local change made via `ReplicaShared::set_assigned` (or
    // drop stale in-memory state when `clear_assigned()` was called).
    match sh.replica.assigned() {
        Some(cur) => {
            let clamped = clamp_assigned(kind, cur.clone());
            if clamped != cur {
                sh.replica.set_assigned(clamped.clone());
                sh.notify();
            }
            if st.saved.as_ref() != Some(&clamped) {
                st.saved = Some(clamped);
            }
        }
        None => {
            if st.saved.is_some() {
                st.saved = None;
                drop_plan(st, ctl);
            }
        }
    }
    if let Some(remote) = assigned_by_with_id(&owner_presences_with_id(sh), me) {
        let remote = clamp_assigned(kind, remote);
        if should_adopt(st.saved.as_ref(), &remote) {
            sh.replica.set_assigned(remote.clone());
            st.saved = Some(remote);
            sh.notify();
        }
    }
    st.saved.clone().map(|a| clamp_assigned(kind, a))
}

/// The last word kept on disk.
fn load_saved(sh: &Shared) -> Option<Assigned> {
    let kind = sh.kind();
    sh.replica
        .assigned()
        .or_else(|| std::fs::read(sh.paths.dir.join(SAVED)).ok().and_then(|b| serde_json::from_slice(&b).ok()))
        .map(|a| clamp_assigned(kind, a))
}

// ------------------------------------------------------------ requests

async fn get_json<T: DeserializeOwned>(sh: &Arc<Shared>, peer: &str, uri: &str) -> Result<T, String> {
    let req = http::Request::get(uri).body(Body::empty()).map_err(|e| e.to_string())?;
    answer(sh, peer, req, ASK_WAIT).await
}

async fn post_json<T: DeserializeOwned>(sh: &Arc<Shared>, peer: &str, uri: &str, body: &impl Serialize, wait: Duration) -> Result<T, String> {
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let req = http::Request::post(uri)
        .header(http::header::CONTENT_TYPE, "application/json")
        .body(Body::from(bytes))
        .map_err(|e| e.to_string())?;
    answer(sh, peer, req, wait).await
}

/// `req` to device `peer`, its JSON answer, all of it within `wait`.
async fn answer<T: DeserializeOwned>(sh: &Arc<Shared>, peer: &str, req: http::Request<Body>, wait: Duration) -> Result<T, String> {
    let whole = async {
        let resp = sh.request(peer, req).await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), JSON_MAX).await.map_err(|e| e.to_string())?;
        if !status.is_success() {
            return Err(format!("{}: {}", status.as_u16(), String::from_utf8_lossy(&bytes[..bytes.len().min(200)])));
        }
        serde_json::from_slice(&bytes).map_err(|e| e.to_string())
    };
    tokio::time::timeout(wait, whole).await.unwrap_or_else(|_| Err("timed out".to_owned()))
}

/// The masters device `peer` lists, all pages.
async fn masters_of(sh: &Arc<Shared>, peer: &str) -> Result<Vec<MasterItem>, String> {
    let mut out = Vec::new();
    let mut after = String::new();
    loop {
        let uri = if after.is_empty() { format!("/v1/replica/masters?limit={PAGE}") } else { format!("/v1/replica/masters?after={after}&limit={PAGE}") };
        let page: MastersPage = get_json(sh, peer, &uri).await?;
        out.extend(page.masters.into_iter().filter(|m| clean_hash(&m.hash).as_deref() == Some(m.hash.as_str())));
        match page.next.as_deref().and_then(clean_hash) {
            Some(next) if next > after => after = next,
            _ => break,
        }
        tokio::time::sleep(PACE).await;
    }
    Ok(out)
}

// ------------------------------------------------------------- the loop

/// A pull's end: the job, the plan it was of, primary peer slot, and outcome.
type Done = (Job, u64, String, PullOutcome);

/// Active poll cadence while transfers are running or queued to start.
const ACTIVE_TICK: Duration = Duration::from_secs(1);

/// How long the loop sleeps when no pulls are running and the queue is empty:
/// until `interval` after `planned_at` (or woken earlier by `poke`).
pub(crate) fn idle_wait_for(planned_at: Option<Instant>, interval: Duration, paused: bool, now: Instant) -> Duration {
    if paused {
        return interval;
    }
    match planned_at {
        Some(t) => {
            let elapsed = now.saturating_duration_since(t);
            if elapsed >= interval {
                interval
            } else {
                interval - elapsed
            }
        }
        None => interval,
    }
}

/// How long the loop sleeps when no pulls are running and the queue is empty:
/// until [`PLAN_AGAIN`] (or woken earlier by `poke`).
#[cfg(test)]
pub(crate) fn idle_wait(planned_at: Option<Instant>, paused: bool, now: Instant) -> Duration {
    idle_wait_for(planned_at, PLAN_AGAIN, paused, now)
}

/// Pulls what this device should hold, until the mesh stops (it is aborted
/// then; the running pulls go with it, their parts stay).
pub(crate) async fn run(sh: Arc<Shared>) {
    let Some(lib) = sh.library.clone() else { return };
    let me = sh.key.public().to_string();
    let ctl = Arc::new(Ctl::new(RATE));
    let mut st = Puller { saved: load_saved(&sh), ..Puller::default() };
    {
        let lib_dir = sh.rt.state().prefs.library_dir.clone();
        let storing = st.saved.as_ref().is_some_and(|a| a.profile.stores());
        let _ = tokio::task::spawn_blocking(move || {
            let empty = HashSet::new();
            let keep = (!storing).then_some(&empty);
            io::sweep_stale_parts(&lib_dir, keep, io::PART_STALE);
        })
        .await;
    }
    let mut tasks: JoinSet<Done> = JoinSet::new();
    turn(&sh, &lib, &me, &ctl, &mut st, &mut tasks).await;
    loop {
        let paused = ctl.stop.load(Ordering::Relaxed);
        let wait = if tasks.is_empty() && st.queue.is_empty() {
            let interval = if st.idle_sig.is_some() { PLAN_IDLE_FALLBACK } else { PLAN_AGAIN };
            idle_wait_for(st.planned_at, interval, paused, Instant::now())
        } else if tasks.is_empty() && paused {
            PLAN_AGAIN
        } else {
            ACTIVE_TICK
        };
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = sh.replica.poke.notified() => {}
            Some(done) = tasks.join_next(), if !tasks.is_empty() => match done {
                Ok((job, era, primary, outcome)) => {
                    let now = Instant::now();
                    st.release_peer(&primary);
                    for bad in outcome.failed_peers {
                        st.note_peer_fail(bad, now);
                    }
                    if let Some(good) = outcome.served_by {
                        st.peer_fails.remove(&good);
                    }
                    match outcome.result {
                        Ok(bytes) => {
                            log::debug!("replica: {} kept ({bytes} bytes)", job.key());
                            st.failed.remove(&job.key());
                            // The plan's progress moves with each file kept (the
                            // next plan counts the disk again).
                            if era == ctl.era.load(Ordering::Relaxed)
                                && let Some(c) = st.copy.as_mut()
                            {
                                c.done = c.done.saturating_add(job.size()).min(c.goal);
                            }
                        }
                        // A pull of an older plan is dropped with it.
                        Err(Failed::Stopped) => {
                            if era == ctl.era.load(Ordering::Relaxed) {
                                st.queue.push_front(job);
                            }
                        }
                        Err(Failed::NoRoom) => {
                            log::info!("replica: the disk is near its reserve; {} waits", job.key());
                            st.room_wait = Some(now + ROOM_WAIT);
                            if era == ctl.era.load(Ordering::Relaxed) {
                                st.queue.push_front(job);
                            }
                        }
                        Err(e) => {
                            log::info!("replica: {} not pulled: {e:?}", job.key());
                            st.fail(job.key());
                        }
                    }
                }
                Err(e) => {
                    log::warn!("replica: a pull ended badly: {e}");
                    if tasks.is_empty() {
                        st.in_flight.clear();
                    }
                }
            },
        }
        turn(&sh, &lib, &me, &ctl, &mut st, &mut tasks).await;
    }
}

/// The nearest folder of `p` that exists (itself, or a parent).
fn existing(p: &Path) -> Option<&Path> {
    p.ancestors().find(|a| !a.as_os_str().is_empty() && a.exists())
}

/// Whether each disk of `dirs` keeps [`MIN_FREE`] after `need` more bytes
/// and the running pulls' `reserved` ones; a disk whose free space is not
/// known has no room.
pub(crate) fn has_room(dirs: &[&Path], need: u64, reserved: u64) -> bool {
    dirs.iter().all(|d| {
        existing(d).and_then(nikgob_runtime::free_bytes).is_some_and(|free| free >= need.saturating_add(reserved).saturating_add(MIN_FREE))
    })
}

/// The old plan goes: no more pulls of it, the running ones stop between
/// two pieces (their parts stay), the next plan comes at once.
fn drop_plan(st: &mut Puller, ctl: &Ctl) {
    ctl.era.fetch_add(1, Ordering::Relaxed);
    st.queue.clear();
    st.plan_for = None;
    st.planned_at = None;
    st.idle_sig = None;
    st.cut = false;
    st.copy = None;
    st.masters.clear();
    st.masters.shrink_to_fit();
}

pub(super) fn idle_signature(sh: &Shared, lib: &Library, peers: &[String]) -> IdleSig {
    let peer_revs = peers.iter().map(|p| (p.clone(), sh.peer_sync_rev(p))).collect();
    (lib.change_log_rev(), peer_revs)
}

/// One turn: whether this device keeps copies now, a plan when due, the
/// next pulls started, the numbers shown.
async fn turn(sh: &Arc<Shared>, lib: &Library, me: &str, ctl: &Arc<Ctl>, st: &mut Puller, tasks: &mut JoinSet<Done>) {
    let running = sh.node.lock().is_some();
    let peers = if running { owner_peers(sh) } else { Vec::new() };
    let assigned = assignment(sh, me, st, ctl);
    let kind = sh.kind();
    let (dirs, buffering, net_paused) = {
        let st = sh.rt.state();
        let library = st.prefs.library_dir.clone();
        let masters = if st.prefs.masters_dir.as_os_str().is_empty() { library.join(".musiclib").join("masters") } else { st.prefs.masters_dir.clone() };
        let dirs = Dirs {
            library,
            masters,
            opus_only: effective_opus_only(kind, st.prefs.phone_opus_only),
            opus_bitrate: st.prefs.opus_bitrate.clamp(64, 320),
        };
        let buffering = st.player.status == Status::Buffering;
        let net_paused = paused_by_network(
            st.network_offline,
            st.prefs.offline_mode,
            st.network_metered,
            st.prefs.low_bandwidth,
        );
        (dirs, buffering, net_paused)
    };
    let keeps = assigned.as_ref().filter(|a| a.profile.stores() && a.profile.format().ready());
    let Some(a) = keeps.filter(|_| running && !dirs.library.as_os_str().is_empty()).cloned() else {
        ctl.stop.store(true, Ordering::Relaxed);
        let dropped = st.plan_for.is_some() || !st.queue.is_empty();
        if dropped {
            drop_plan(st, ctl);
        }
        if dropped && tasks.is_empty() && !dirs.library.as_os_str().is_empty() {
            let lib_dir = dirs.library.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let empty = HashSet::new();
                io::sweep_stale_parts(&lib_dir, Some(&empty), Duration::ZERO);
            })
            .await;
        }
        show(sh, st, ctl, tasks, false);
        return;
    };
    // A new profile, pins, or Opus-only mode: what the old plan still had to
    // pull goes at once (ignoring timestamp-only refreshes).
    let same_plan = |p: &Assigned, q: &Assigned| p.profile == q.profile && p.liked == q.liked && p.playlists == q.playlists;
    let plan_changed = st.plan_for.as_ref().is_some_and(|p| !same_plan(p, &a) || st.plan_opus_only != dirs.opus_only);
    if plan_changed {
        log::info!("replica: the profile, pins, or format mode changed; planned again");
        drop_plan(st, ctl);
        if tasks.is_empty() {
            let lib_dir = dirs.library.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let empty = HashSet::new();
                io::sweep_stale_parts(&lib_dir, Some(&empty), Duration::ZERO);
            })
            .await;
        }
    }
    let here = sh.replica.paused.lock().clone();
    let paused = paused_by(&here, &owner_presences(sh), me) || net_paused;
    ctl.stop.store(paused, Ordering::Relaxed);
    if paused {
        show(sh, st, ctl, tasks, true);
        return;
    }
    let sig = idle_signature(sh, lib, &peers);
    if st.idle_sig.as_ref() != Some(&sig) {
        st.idle_sig = None;
    }
    let interval = if st.idle_sig.is_some() { PLAN_IDLE_FALLBACK } else { PLAN_AGAIN };
    let due = st.planned_at.is_none_or(|t| t.elapsed() >= interval)
        || st.cut
        || st.plan_for.as_ref().is_none_or(|p| !same_plan(p, &a) || st.plan_opus_only != dirs.opus_only);
    if st.queue.is_empty() && tasks.is_empty() && due && !peers.is_empty() {
        replan(sh, lib, &dirs, &a, &peers, st, ctl).await;
    }
    if st.queue.is_empty() && tasks.is_empty() && !st.masters.is_empty() {
        st.masters.clear();
        st.masters.shrink_to_fit();
    }
    if tasks.is_empty() && !st.in_flight.is_empty() {
        st.in_flight.clear();
    }
    let lan_peers: HashSet<String> = peers.iter().filter(|p| sh.peer_on_lan(p)).cloned().collect();
    let using_tunnel = lan_peers.is_empty() || st.in_flight.keys().any(|p| !lan_peers.contains(p));
    ctl.pace.set_rate(if using_tunnel { TUNNEL_RATE } else { RATE });
    let era = ctl.era.load(Ordering::Relaxed);
    let limit = effective_limit_for(&peers, &lan_peers);
    if !buffering {
        while tasks.len() < limit && st.room_wait.is_none_or(|t| Instant::now() >= t) {
            let now = Instant::now();
            let Some((job, from)) = st.pick_next_job_for(&peers, Some(&lan_peers), now) else { break };
            let Some(primary) = from.first().cloned() else { continue };
            // The disks it writes to (the part's and the file's) keep their
            // reserve, the running pulls' bytes counted.
            let dest = match &job {
                Job::Track(_) => dirs.library.as_path(),
                Job::Master { .. } => dirs.masters.as_path(),
            };
            let need = match job.size() {
                0 => UNKNOWN_SIZE,
                n => n,
            };
            if !has_room(&[dirs.library.as_path(), dest], need, ctl.reserved.load(Ordering::Relaxed)) {
                log::info!("replica: no room kept on the disk (or its free space not known); the pulls wait");
                st.queue.push_front(job);
                st.room_wait = Some(now + ROOM_WAIT);
                break;
            }
            if !lan_peers.contains(&primary) {
                ctl.pace.set_rate(TUNNEL_RATE);
            }
            *st.in_flight.entry(primary.clone()).or_insert(0) += 1;
            st.peer_start.insert(primary.clone(), now + GAP);
            st.rr_cursor = st.rr_cursor.wrapping_add(1);
            let mut room = Reserve::new(ctl.clone(), need);
            let (sh, lib, me, dirs, ctl) = (sh.clone(), lib.clone(), me.to_owned(), dirs.clone(), ctl.clone());
            tasks.spawn(async move {
                let outcome = pull(&sh, &lib, &me, &dirs, &job, &from, era, &ctl, &mut room).await;
                drop(room);
                if outcome.result.is_ok() {
                    sh.rt.send(Command::ReplicaFileKept);
                }
                (job, era, primary, outcome)
            });
        }
    }
    show(sh, st, ctl, tasks, false);
}

/// The transfer as this device shows it (and tells the others), and what
/// its plan gives it and what of that it holds.
fn show(sh: &Shared, st: &mut Puller, ctl: &Ctl, tasks: &JoinSet<Done>, paused: bool) {
    let busy = !st.queue.is_empty() || !tasks.is_empty();
    let now = Instant::now();
    let received = ctl.received.load(Ordering::Relaxed);
    if let Some((bytes, at)) = st.last {
        let secs = now.saturating_duration_since(at).as_secs_f64();
        if secs > 0.2 {
            let rate = received.saturating_sub(bytes) as f64 / secs;
            st.speed = if st.speed == 0.0 { rate } else { st.speed * 0.7 + rate * 0.3 };
        }
    }
    st.last = Some((received, now));
    let t = busy.then(|| MeshTransfer {
        done: received.min(st.total),
        total: st.total.max(received),
        paused,
        speed: if paused || tasks.is_empty() { 0 } else { st.speed as u64 },
    });
    let changed = {
        let mut cur = sh.replica.transfer.lock();
        let changed = *cur != t;
        *cur = t;
        changed
    };
    let copy_changed = {
        let mut cur = sh.replica.copy.lock();
        let changed = *cur != st.copy;
        *cur = st.copy;
        changed
    };
    if changed || copy_changed {
        sh.notify();
    }
}

#[cfg(test)]
#[path = "replica/tests.rs"]
mod tests;

#[cfg(test)]
mod tuning_tests {
    use super::*;

    #[test]
    fn idle_wait_sleeps_until_plan_again_without_spinning() {
        let t0 = Instant::now();
        assert_eq!(idle_wait(None, false, t0), PLAN_AGAIN);
        assert_eq!(idle_wait(Some(t0), false, t0), PLAN_AGAIN);
        assert_eq!(idle_wait(Some(t0), false, t0 + Duration::from_secs(40)), PLAN_AGAIN - Duration::from_secs(40));
        assert_eq!(idle_wait(Some(t0), false, t0 + PLAN_AGAIN), PLAN_AGAIN);
        assert_eq!(idle_wait(Some(t0), true, t0 + Duration::from_secs(10)), PLAN_AGAIN);
        assert_eq!(
            idle_wait_for(Some(t0), PLAN_IDLE_FALLBACK, false, t0 + Duration::from_secs(60)),
            PLAN_IDLE_FALLBACK - Duration::from_secs(60)
        );
    }

    #[test]
    fn tunnel_peers_cap_concurrency_to_one_and_prefer_lan() {
        let now = Instant::now();
        let peers = vec!["ts1".to_owned(), "ts2".to_owned()];
        let no_lan: HashSet<String> = HashSet::new();
        assert_eq!(effective_limit_for(&peers, &no_lan), TUNNEL_AT_ONCE);

        let mut st = Puller::default();
        let m1 = MasterItem { hash: "a".repeat(64), codec: "flac".into(), size: 100, tracks: Vec::new() };
        let m2 = MasterItem { hash: "b".repeat(64), codec: "flac".into(), size: 100, tracks: Vec::new() };
        st.queue.push_back(Job::Master { item: m1, from: vec!["ts1".into()] });
        st.queue.push_back(Job::Master { item: m2, from: vec!["ts2".into()] });
        st.in_flight.insert("ts1".into(), 1);
        assert!(st.pick_next_job_for(&peers, Some(&no_lan), now).is_none(), "tunnel cap is 1 total");

        let mixed = vec!["ts1".to_owned(), "lan1".to_owned()];
        let lan: HashSet<String> = ["lan1".to_owned()].into();
        assert_eq!(effective_limit_for(&mixed, &lan), AT_ONCE);
        let mut st2 = Puller::default();
        let m3 = MasterItem { hash: "c".repeat(64), codec: "flac".into(), size: 100, tracks: Vec::new() };
        st2.queue.push_back(Job::Master { item: m3, from: vec!["ts1".into(), "lan1".into()] });
        let (_, order) = st2.pick_next_job_for(&mixed, Some(&lan), now).expect("LAN peer picked");
        assert_eq!(order[0], "lan1", "direct LAN peer preferred ahead of Tailscale peer");
    }

    #[tokio::test(start_paused = true)]
    async fn pace_rate_adjusts_live() {
        let pace = Pace::new(RATE);
        pace.set_rate(TUNNEL_RATE);
        let start = Instant::now();
        // 6 MiB in 1.5 MiB chunks at 3 MiB/s takes exactly 2 s (minus 250 ms burst).
        for _ in 0..4 {
            pace.take(3 << 19).await;
        }
        assert!(start.elapsed() >= Duration::from_secs(2) - BURST);
    }

    #[test]
    fn should_adopt_breaks_equal_timestamp_ties_deterministically_without_oscillation() {
        use nikgob_core::model::{PlaylistId, Uuid};

        let ts = 1_700_000_000_000;
        let a = Assigned {
            node: "pi".into(),
            profile: MeshProfile::Full,
            liked: false,
            playlists: Vec::new(),
            updated_ms: ts,
        };
        let b = Assigned {
            node: "pi".into(),
            profile: MeshProfile::Library,
            liked: false,
            playlists: Vec::new(),
            updated_ms: ts,
        };
        assert!(should_adopt(Some(&a), &b));
        assert!(!should_adopt(Some(&b), &a));
        assert!(!should_adopt(Some(&b), &b));

        let fav_unliked = Assigned {
            node: "phone".into(),
            profile: MeshProfile::Favorites { cap_bytes: 16 << 30 },
            liked: false,
            playlists: vec![PlaylistId::from_uuid(Uuid::from_u128(1))],
            updated_ms: ts,
        };
        let fav_liked = Assigned {
            liked: true,
            ..fav_unliked.clone()
        };
        assert!(should_adopt(Some(&fav_unliked), &fav_liked));
        assert!(!should_adopt(Some(&fav_liked), &fav_unliked));

        let fav_pl2 = Assigned {
            playlists: vec![PlaylistId::from_uuid(Uuid::from_u128(2))],
            ..fav_liked.clone()
        };
        assert!(should_adopt(Some(&fav_liked), &fav_pl2));
        assert!(!should_adopt(Some(&fav_pl2), &fav_liked));

        let older_b = Assigned { updated_ms: ts - 1, ..b.clone() };
        assert!(!should_adopt(Some(&a), &older_b));
        assert!(should_adopt(Some(&older_b), &a));
    }

    #[test]
    fn sweep_stale_parts_cleans_opus_orphans_aged_and_dropped_plan_parts() {
        let lib = tempfile::tempdir().unwrap();
        let dir = lib.path().join(".musiclib").join("replica");
        std::fs::create_dir_all(&dir).unwrap();
        let tok1 = "a".repeat(32);
        let tok2 = "b".repeat(32);
        let tok3 = "c".repeat(32);

        let opus = dir.join(format!("t-1.{tok1}.opus.part"));
        let orphan_meta = dir.join(format!("t-2.{tok2}.meta"));
        let active_part = dir.join(format!("t-3.{tok3}.part"));
        let active_meta = dir.join(format!("t-3.{tok3}.meta"));
        std::fs::write(&opus, b"partial-opus").unwrap();
        std::fs::write(&orphan_meta, b"hash\nflac").unwrap();
        std::fs::write(&active_part, b"audio-bytes").unwrap();
        std::fs::write(&active_meta, b"hash\nflac").unwrap();

        // Startup sweep with PART_STALE removes .opus.part and orphan .meta, keeps fresh active .part/.meta.
        io::sweep_stale_parts(lib.path(), None, io::PART_STALE);
        assert!(!opus.exists());
        assert!(!orphan_meta.exists());
        assert!(active_part.exists());
        assert!(active_meta.exists());

        // Plan change sweep with empty keep set removes unneeded active parts too.
        let empty = HashSet::new();
        io::sweep_stale_parts(lib.path(), Some(&empty), Duration::ZERO);
        assert!(!active_part.exists());
        assert!(!active_meta.exists());
    }
}
