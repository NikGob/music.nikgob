//! «Межсеть → Устройства» as the loop keeps it: `[mesh]` of settings.toml
//! (the switch, this device's name), the node table (the paired devices,
//! names given here, what each stores), a device being forgotten while its
//! snackbar's «Отменить» is up. The network is the mesh service's: what
//! needs it is passed on ([`MeshKeep::link`]), and what is live comes back
//! as [`Command::MeshUpdate`] and is merged here. Nothing here waits on the
//! network.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nikgob_core::i18n::activity::fmt_device_forgotten_in;
use nikgob_core::settings::{MeshPinsRecord, MeshSettings, Settings};
use nikgob_library::{NodeRow, OnlyCopy};
use nikgob_view::{
    Command, MeshForgetAsk, MeshKind, MeshNodeView, MeshPairing, MeshPairingError, MeshPins, MeshProfile, MeshScope,
    MeshSnapshot, MeshSyncChanges, MeshSyncView, MeshView,
};

use crate::{Later, Worker};

/// A device being forgotten goes for good no sooner than this after the
/// click (its snackbar gone).
const FORGET_AFTER_MS: i64 = 5_000;
/// A device's last-seen time is written at most this often.
const SEEN_SAVE_MS: i64 = 60_000;
/// How long the "Sync network key" action stays visibly busy before timing out.
const RING_KEY_SYNC_BUSY: Duration = Duration::from_secs(5);

/// What the loop keeps of the mesh between turns.
#[derive(Default)]
pub(crate) struct MeshKeep {
    pub(crate) reload_at: Option<Instant>,
    pending: MeshSyncChanges,
    pictures: bool,
    /// Passes a command on to the mesh service (set when it starts).
    pub(crate) link: Option<Arc<dyn Fn(Command) + Send + Sync>>,
    settings: MeshSettings,
    configurable: bool,
    rows: Vec<NodeRow>,
    /// The service's last report, once it made one.
    live: Option<MeshSnapshot>,
    /// Devices forgotten here, their «Отменить» up: (id, when).
    forgetting: Vec<(String, i64)>,
    /// Forgets passed to the mesh service: hidden until a report no longer
    /// lists the device (its row goes then) or the service says it failed.
    sent: Vec<String>,
    /// A pairing that could not even start here (no mesh service), as data.
    failed: Option<MeshPairingError>,
    /// Devices whose forget is being checked (the originals only they hold)
    /// on a thread.
    checking: Vec<String>,
    /// A forget the check stopped, waiting for the owner.
    ask: Option<MeshForgetAsk>,
    /// Devices whose transfer is paused here.
    paused: Vec<String>,
    /// The devices the library's sync is turned off with.
    sync_off: Vec<String>,
    /// The sync loop's last report per device.
    sync: HashMap<String, MeshSyncView>,
    /// Unix ms of the latest local profile/pins edit per remote node id.
    profile_updated: HashMap<String, i64>,
    /// Generation counter shared with explicit detail loads so stale background refreshes drop cleanly.
    pub(crate) detail_seq: u64,
    /// A background detail refresh is currently running.
    detail_in_flight: bool,
    /// Pending coalesced detail refresh requested while one was in flight (`bool` = full world rebuild).
    detail_again: Option<bool>,
    /// Monotonic sequence counter for QR / deep-link [`nikgob_view::PendingMeshJoin`] confirmations.
    pending_join_seq: u64,
    /// Deadline until which `MeshView::ring_key_sync_busy` stays true after an explicit `MeshSyncRingKey`.
    ring_key_sync_until: Option<Instant>,
}

/// The pins as the view shows them.
fn pins_view(r: Option<&MeshPinsRecord>) -> MeshPins {
    r.map(|r| MeshPins { liked: r.liked, playlists: r.playlists.clone() }).unwrap_or_default()
}

/// `pins` of device `node` laid into `all` (a record replaced, added, or
/// dropped when it keeps nothing). True when it changed anything.
pub(crate) fn set_pins(all: &mut Vec<MeshPinsRecord>, node: &str, pins: &MeshPins) -> bool {
    let record = MeshPinsRecord { node: node.to_owned(), liked: pins.liked, playlists: pins.playlists.clone() };
    let empty = !pins.liked && pins.playlists.is_empty();
    match all.iter().position(|p| p.node == node) {
        Some(i) if empty => {
            all.remove(i);
            true
        }
        Some(i) if all[i] != record => {
            all[i] = record;
            true
        }
        Some(_) => false,
        None if empty => false,
        None => {
            all.push(record);
            true
        }
    }
}

/// What a device newly paired stores until the owner chooses: a Raspberry
/// Pi or a server the whole library (what they are for), anything else
/// nothing, so pairing a laptop never fills its disk unasked.
pub(crate) fn first_profile(kind: MeshKind) -> MeshProfile {
    match kind {
        MeshKind::Pi | MeshKind::Server => MeshProfile::Full,
        MeshKind::Pc | MeshKind::Phone | MeshKind::Tv => MeshProfile::SoundOnly,
    }
}

impl MeshKeep {
    /// The devices being forgotten (their «Отменить» up, or passed to the
    /// mesh): their copies count for nothing.
    pub(crate) fn leaving(&self) -> Vec<String> {
        self.forgetting.iter().map(|(f, _)| f.clone()).chain(self.sent.iter().cloned()).collect()
    }

    /// The sync with `id` as the view shows it.
    fn sync_of(&self, id: &str) -> MeshSyncView {
        let mut s = self.sync.get(id).cloned().unwrap_or_default();
        s.off = self.sync_off.iter().any(|o| o == id);
        if s.off {
            s.running = false;
        }
        s
    }

    /// Online owner peers currently connected in the mesh (excluding this
    /// device), for on-demand audio streaming of tracks held on other devices.
    pub(crate) fn online_owners(&self) -> Vec<String> {
        let Some(live) = self.live.as_ref() else { return Vec::new() };
        let hidden = |id: &str| self.forgetting.iter().any(|(f, _)| f == id) || self.sent.iter().any(|f| f == id);
        live.nodes
            .iter()
            .filter(|n| n.view.online && n.view.scope == MeshScope::Owner && !hidden(&n.view.id))
            .map(|n| n.view.id.clone())
            .collect()
    }
}

fn row_view(r: &NodeRow) -> MeshNodeView {
    MeshNodeView {
        id: r.id.clone(),
        name: r.shown_name().to_owned(),
        kind: MeshKind::parse(&r.kind).unwrap_or_default(),
        scope: MeshScope::parse(&r.scope).unwrap_or_default(),
        online: false,
        last_seen_ms: r.last_seen,
        addr: r.addr.clone(),
        version: r.version.clone(),
        profile: MeshProfile::parse(&r.profile).unwrap_or_default(),
        ..MeshNodeView::default()
    }
}

fn with_sync(keep: &MeshKeep, mut v: MeshNodeView) -> MeshNodeView {
    v.sync = keep.sync_of(&v.id);
    v
}

/// The view: the service's report (when there is one) with what is kept
/// here over it — names given here, profiles, the devices being forgotten
/// left out; without a report, the devices as kept, offline.
pub(crate) fn merge(keep: &MeshKeep) -> MeshView {
    let hidden = |id: &str| keep.forgetting.iter().any(|(f, _)| f == id) || keep.sent.iter().any(|f| f == id);
    let mut nodes: Vec<MeshNodeView> = match &keep.live {
        Some(live) => live
            .nodes
            .iter()
            .filter(|n| !hidden(&n.view.id))
            .map(|n| {
                let mut v = n.view.clone();
                let local_ts = keep.profile_updated.get(&v.id).copied().unwrap_or(0);
                let peer_wins = (v.profile_updated_ms > 0 && v.profile_updated_ms > local_ts)
                    || (local_ts == 0 && v.holder && v.profile == MeshProfile::Full);
                if let Some(r) = keep.rows.iter().find(|r| r.id == v.id) {
                    if let Some(a) = r.alias.as_deref().filter(|a| !a.trim().is_empty()) {
                        v.name = a.to_owned();
                    }
                    if !peer_wins {
                        v.profile = MeshProfile::parse(&r.profile).unwrap_or_default();
                        v.profile_updated_ms = local_ts;
                    }
                    if v.addr.is_none() {
                        v.addr = r.addr.clone();
                    }
                    if v.last_seen_ms.is_none() {
                        v.last_seen_ms = r.last_seen;
                    }
                    if v.version.is_none() {
                        v.version = r.version.clone();
                    }
                }
                if !peer_wins {
                    v.pins = pins_view(keep.settings.pins_of(&v.id));
                }
                with_sync(keep, v)
            })
            .collect(),
        None => keep.rows.iter().filter(|r| !hidden(&r.id)).map(|r| {
            let mut v = with_sync(keep, row_view(r));
            v.pins = pins_view(keep.settings.pins_of(&v.id));
            v.profile_updated_ms = keep.profile_updated.get(&v.id).copied().unwrap_or(0);
            v
        }).collect(),
    };
    for n in &mut nodes {
        if let Some(t) = n.transfer.as_mut() {
            // Paused here, or by the device itself or another one.
            t.paused = t.paused || keep.paused.contains(&n.id);
        }
    }
    nodes.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then_with(|| a.id.cmp(&b.id)));
    let mut live = keep.live.clone().unwrap_or_default();
    // Apply this device's own local profile/pins from settings when newer
    // than (or equal to) what the replica snapshot reported.
    if keep.settings.profile_updated_ms >= live.this.profile_updated_ms {
        if let Some(p) = keep.settings.profile.as_deref().and_then(MeshProfile::parse) {
            live.this.profile = p;
        }
        if let Some(pins) = keep.settings.pins_of(&live.this.id) {
            live.this.pins = pins_view(Some(pins));
        }
        if keep.settings.profile_updated_ms > 0 {
            live.this.profile_updated_ms = keep.settings.profile_updated_ms;
        }
    }
    if let Some(t) = live.this.transfer.as_mut() {
        t.paused = t.paused || keep.paused.contains(&live.this.id);
    }
    let mut online_holders = Vec::new();
    let mut outdated_holders = Vec::new();
    let mut saw_visible_holder = false;
    for n in nodes.iter().filter(|n| n.online && n.holder) {
        saw_visible_holder = true;
        let raw_name = live
            .nodes
            .iter()
            .find(|raw| raw.view.id == n.id)
            .map(|raw| raw.view.name.as_str())
            .unwrap_or(n.name.as_str());
        let is_outdated = !live.online_holders.iter().any(|h| h == raw_name)
            && live.outdated_holders.iter().any(|h| h == raw_name);
        if is_outdated {
            outdated_holders.push(n.name.clone());
        } else {
            online_holders.push(n.name.clone());
        }
    }
    if !saw_visible_holder {
        online_holders = live.online_holders;
        outdated_holders = live.outdated_holders;
        // A fallback from an older snapshot must not reintroduce a peer
        // hidden by a pending forget, even when it was the last holder.
        for n in live.nodes.iter().filter(|n| hidden(&n.view.id) && n.view.online && n.view.holder) {
            if let Some(i) = online_holders.iter().position(|name| name == &n.view.name) {
                online_holders.swap_remove(i);
            }
            if let Some(i) = outdated_holders.iter().position(|name| name == &n.view.name) {
                outdated_holders.swap_remove(i);
            }
        }
    }
    online_holders.sort_by_key(|name| name.to_lowercase());
    outdated_holders.sort_by_key(|name| name.to_lowercase());
    let ring_key_sync_busy = live.awaiting_ring_key
        && keep.ring_key_sync_until.is_some_and(|until| Instant::now() < until);
    let pairing = match (&keep.failed, live.pairing) {
        (Some(why), MeshPairing::Idle) => MeshPairing::Failed(why.clone()),
        (_, p) => p,
    };
    MeshView {
        enabled: keep.settings.enabled,
        running: live.running,
        this: live.this,
        nodes,
        nearby: live.nearby,
        pairing,
        invite: live.invite,
        ring_holder: live.ring_holder,
        paired: live.paired,
        solo_empty: live.solo_empty,
        ring_tag: live.ring_tag,
        ring_loaded: live.ring_loaded,
        join_ticket: live.join_ticket,
        join_qr_url: live.join_qr_url,
        join_deep_link: live.join_deep_link,
        my_scope: live.my_scope,
        awaiting_ring_key: live.awaiting_ring_key,
        online_holders,
        outdated_holders,
        ring_key_sync_busy,
        code: live.code,
        error: live.error,
        name_setting: keep.settings.name.clone(),
        configurable: keep.configurable,
        keep_masters: keep.settings.keep_masters,
        forget_ask: keep.ask.clone(),
    }
}

/// How many of `only` (originals one device alone holds a verified copy
/// of) this computer no longer has either: kept by name and that file gone,
/// kept flat and no `{hash}.<ext>` among `flat` (the stems of the masters
/// folder's files). `exists` says whether a path is a file.
pub(crate) fn lost_with(only: &[OnlyCopy], flat: &std::collections::HashSet<String>, exists: impl Fn(&str) -> bool) -> u64 {
    only.iter().filter(|o| !(o.paths.iter().any(|p| exists(p.as_str())) || (o.flat && flat.contains(&o.file_hash)))).count() as u64
}

/// The stems of the files right in the masters folder (`{hash}.flac`, not
/// the `.json` sidecars, not the cue sheets).
fn flat_masters(dir: &std::path::Path) -> std::collections::HashSet<String> {
    let Ok(rd) = std::fs::read_dir(dir) else { return Default::default() };
    rd.flatten()
        .map(|e| e.path())
        .filter(|p| !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("json") || e.eq_ignore_ascii_case("cue")))
        .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
        .collect()
}

/// The originals forgetting `node` would lose: those only it holds a
/// verified copy of among the trusted devices staying (`leaving` go too),
/// that this computer does not have either. Reads the library and the
/// masters folder: never on the loop.
fn lost_if_forgotten(lib: &nikgob_library::Library, node: &str, leaving: &[String], masters_dir: &std::path::Path) -> Result<u64, String> {
    let only = lib.flac_only_on(node, leaving).map_err(|e| e.to_string())?;
    if only.is_empty() {
        return Ok(0);
    }
    let flat = if only.iter().any(|o| o.flat) { flat_masters(masters_dir) } else { Default::default() };
    Ok(lost_with(&only, &flat, |p| std::path::Path::new(p).is_file()))
}

/// The rows a report brings: new devices, and kept ones whose own facts
/// changed (the last-seen time at most once a minute). `now` is unix ms.
pub(crate) fn rows_to_write(live: &MeshSnapshot, rows: &[NodeRow], now: i64) -> Vec<NodeRow> {
    let mut out = Vec::new();
    for n in &live.nodes {
        let v = &n.view;
        let old = rows.iter().find(|r| r.id == v.id);
        let row = NodeRow {
            id: v.id.clone(),
            name: v.name.clone(),
            alias: old.and_then(|o| o.alias.clone()),
            kind: v.kind.key().to_owned(),
            scope: v.scope.key().to_owned(),
            profile: old.map_or_else(
                || {
                    if v.profile_updated_ms > 0 || v.holder {
                        v.profile.key()
                    } else {
                        first_profile(v.kind).key()
                    }
                },
                |o| o.profile.clone(),
            ),
            last_seen: if v.online { Some(now) } else { v.last_seen_ms.or(old.and_then(|o| o.last_seen)) },
            addr: v.addr.clone().or_else(|| old.and_then(|o| o.addr.clone())),
            version: v.version.clone().or_else(|| old.and_then(|o| o.version.clone())),
            cert: Some(n.cert.clone()).filter(|c| !c.is_empty()).or_else(|| old.and_then(|o| o.cert.clone())),
            paired_at: old.and_then(|o| o.paired_at).or(Some(now)),
        };
        let changed = match old {
            None => true,
            Some(o) => {
                o.name != row.name
                    || o.kind != row.kind
                    || o.scope != row.scope
                    || o.addr != row.addr
                    || o.version != row.version
                    || o.cert != row.cert
                    || row.last_seen.unwrap_or(0) - o.last_seen.unwrap_or(0) >= SEEN_SAVE_MS
            }
        };
        if changed {
            out.push(row);
        }
    }
    out
}

/// The kept devices no longer in the ring (forgotten from another device):
/// only a report of a device in a ring says so.
pub(crate) fn rows_gone(live: &MeshSnapshot, rows: &[NodeRow], forgetting: &[(String, i64)]) -> Vec<String> {
    if !live.paired {
        return Vec::new();
    }
    rows.iter()
        .filter(|r| !live.nodes.iter().any(|n| n.view.id == r.id) && !forgetting.iter().any(|(f, _)| *f == r.id))
        .map(|r| r.id.clone())
        .collect()
}

impl Worker {
    /// `[mesh]` and the kept devices into the view at start.
    pub(crate) fn mesh_load(&mut self) {
        if let Some(path) = self.settings_path.clone() {
            match Settings::load(&path) {
                Ok(s) => {
                    self.mesh.profile_updated = s.mesh.profile_updated.iter().map(|(k, v)| (k.clone(), *v)).collect();
                    self.mesh.settings = s.mesh;
                    self.mesh.configurable = true;
                }
                Err(e) => log::warn!("mesh: settings.toml not read: {e}"),
            }
        }
        match self.lib.nodes() {
            Ok(rows) => self.mesh.rows = rows,
            Err(e) => log::warn!("mesh: the paired devices not read: {e}"),
        }
        match self.lib.sync_off_nodes() {
            Ok(off) => self.mesh.sync_off = off,
            Err(e) => log::warn!("mesh: the devices sync is off with not read: {e}"),
        }
        self.mesh_publish();
    }

    /// «Забыть»: first, on a thread, whether originals would go with the
    /// device (a fresh look at the library and the masters folder); the
    /// forget starts only on a clean answer, else it waits for the owner.
    fn mesh_check_forget(&mut self, node_id: String) {
        let known = self.state.read().mesh.node(&node_id).is_some();
        if !known || self.mesh.forgetting.iter().any(|(f, _)| *f == node_id) || self.mesh.checking.contains(&node_id) {
            return;
        }
        let leaving: Vec<String> = self.mesh.forgetting.iter().map(|(f, _)| f.clone()).chain(self.mesh.sent.iter().cloned()).collect();
        let masters_dir = self.state.read().prefs.masters_dir.clone();
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        self.mesh.checking.push(node_id.clone());
        let id = node_id.clone();
        let spawned = std::thread::Builder::new().name("nikgob-forget-check".into()).spawn(move || {
            let lost = lost_if_forgotten(&lib, &id, &leaving, &masters_dir);
            let _ = later.send(Later::new("a forget's originals", move |w| w.mesh_forget_checked(id, lost)));
        });
        if let Err(e) = spawned {
            self.mesh_forget_checked(node_id, Err(e.to_string()));
        }
    }

    /// What the check found: nothing to lose — the forget starts; some, or
    /// a check that failed — the owner is asked.
    fn mesh_forget_checked(&mut self, node_id: String, lost: Result<u64, String>) {
        self.mesh.checking.retain(|c| *c != node_id);
        let name = self.state.read().mesh.node(&node_id).map(|n| n.name.clone());
        let Some(name) = name else { return };
        match lost {
            Ok(0) => self.mesh_start_forget(node_id),
            Ok(n) => {
                self.mesh.ask = Some(MeshForgetAsk { node_id, name, originals: Some(n) });
                self.mesh_publish();
            }
            Err(e) => {
                log::warn!("mesh: the originals of a device being forgotten not checked: {e}");
                self.mesh.ask = Some(MeshForgetAsk { node_id, name, originals: None });
                self.mesh_publish();
            }
        }
    }

    /// The forget itself: hidden at once, its snackbar's «Отменить» up, for
    /// good when it is gone.
    fn mesh_start_forget(&mut self, node_id: String) {
        let name = {
            let st = self.state.read();
            st.mesh.node(&node_id).map(|n| n.name.clone())
        };
        let Some(name) = name else { return };
        if self.mesh.forgetting.iter().any(|(f, _)| *f == node_id) {
            return;
        }
        self.mesh.forgetting.push((node_id.clone(), nikgob_library::now_ms()));
        self.mesh_publish();
        let undo = self.undo_action(Command::MeshRestore { node_id });
        self.toast_info(fmt_device_forgotten_in(self.locale(), &name), Some(undo));
    }

    fn mesh_publish(&mut self) {
        let view = merge(&self.mesh);
        if self.state.read().mesh != view {
            self.publish(move |s| s.mesh = view);
            // A device driven from here that is gone from the list.
            self.connect_check_target();
            self.karaoke_mesh_changed();
        }
        // A forget or another choice reaches the masters' movers at once.
        self.replica_follow();
    }

    /// Changes `[mesh]` in settings.toml; a failure is a toast.
    fn mesh_edit(&mut self, edit: impl FnOnce(&mut MeshSettings) -> bool) {
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(path) = self.settings_path.clone() else {
            self.toast_err(err.no_settings_path, None);
            return;
        };
        let mut settings = match Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("loading settings: {e}");
                self.toast_err(err.settings_unreadable, None);
                return;
            }
        };
        if !edit(&mut settings.mesh) {
            return;
        }
        if let Err(e) = settings.save(&path) {
            log::error!("saving settings: {e}");
            self.toast_failed_save_prefs();
            return;
        }
        self.mesh.settings = settings.mesh;
        self.mesh.configurable = true;
        self.mesh_publish();
    }

    /// Writes changed rows into the node table and the kept list.
    fn mesh_put(&mut self, rows: Vec<NodeRow>) {
        if rows.is_empty() {
            return;
        }
        if let Err(e) = self.lib.put_nodes(&rows) {
            log::error!("mesh: the paired devices not saved: {e}");
        }
        for r in rows {
            match self.mesh.rows.iter_mut().find(|x| x.id == r.id) {
                Some(x) => *x = r,
                None => self.mesh.rows.push(r),
            }
        }
    }

    fn mesh_remove(&mut self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Err(e) = self.lib.remove_nodes(ids) {
            log::error!("mesh: the forgotten devices not removed: {e}");
        }
        self.mesh.rows.retain(|r| !ids.contains(&r.id));
        self.mesh.paused.retain(|p| !ids.contains(p));
        self.mesh.sync.retain(|k, _| !ids.contains(k));
        self.mesh.profile_updated.retain(|k, _| !ids.contains(k));
        if self.mesh.ask.as_ref().is_some_and(|a| ids.contains(&a.node_id)) {
            self.mesh.ask = None;
        }
        // What a forgotten device pinned goes with it.
        if self.mesh.settings.pins.iter().any(|p| ids.contains(&p.node)) {
            let gone = ids.to_vec();
            self.mesh_edit(move |m| {
                let before = m.pins.len();
                m.pins.retain(|p| !gone.contains(&p.node));
                m.pins.len() != before
            });
        }
    }

    /// Passes a command that needs the network on to the mesh service.
    fn mesh_forward(&mut self, c: Command) {
        match self.mesh.link.clone() {
            Some(f) => {
                self.mesh.failed = None;
                f(c);
            }
            None => {
                if matches!(
                    c,
                    Command::MeshPairNearby { .. }
                        | Command::MeshCreateInvite { .. }
                        | Command::MeshJoin { .. }
                        | Command::MeshAdmitJoinTicket { .. }
                        | Command::MeshLeaveAndJoin { .. }
                        | Command::MeshMergeInto { .. }
                ) {
                    self.mesh.failed = Some(MeshPairingError::NotRunning);
                    self.mesh_publish();
                } else if c == Command::MeshClearPairing && self.mesh.failed.take().is_some() {
                    self.mesh_publish();
                }
            }
        }
    }

    /// Stores a Mesh invite arrived via QR / deep link (`nikgob://pair...` or
    /// `https://music.nikgob.com/pair#...`) for explicit user confirmation.
    /// Never auto-joins silently.
    pub(crate) fn open_mesh_pair_ticket(&mut self, ticket: String) {
        let Some(info) = crate::streams::open_link::inspect_mesh_ticket(&ticket) else {
            self.toast_err(nikgob_core::i18n::mesh_in(self.locale()).not_a_ticket, None);
            return;
        };
        if nikgob_library::now_ms() >= info.expires_ms {
            self.toast_err(nikgob_core::i18n::mesh_in(self.locale()).invite_expired, None);
            return;
        }
        self.mesh.pending_join_seq = self.mesh.pending_join_seq.wrapping_add(1);
        let seq = self.mesh.pending_join_seq;
        self.publish(move |s| {
            s.pending_mesh_join = Some(nikgob_view::PendingMeshJoin {
                ticket: info.ticket,
                kind: info.kind,
                host_hint: info.host_hint,
                device_name: info.device_name,
                seq,
            });
        });
    }

    pub(crate) fn mesh_command(&mut self, c: Command) {
        match c {
            c @ (Command::MeshCheckPeerUpdate(_)
            | Command::MeshInstallPeerUpdate(_)
            | Command::MeshSetPeerAutoUpdate { .. }) => {
                if self.mesh.link.is_none() {
                    self.toast_err(nikgob_core::i18n::mesh_in(self.locale()).mesh_not_running, None);
                    return;
                }
                if self.state.read().mesh.is_guest() {
                    return;
                }
                self.mesh_forward(c);
            }
            Command::MeshPeerUpdateResult { node_id, update, error } => {
                if let Some(update) = update
                    && let Some(live) = &mut self.mesh.live
                    && let Some(node) = live.nodes.iter_mut().find(|n| n.view.id == node_id)
                {
                    node.view.update = Some(update);
                    self.mesh_publish();
                }
                if let Some(err) = error {
                    let name = self.state.read().mesh.node(&node_id).map(|n| n.name.clone());
                    let prefix = nikgob_core::i18n::update_in(self.locale()).failed_prefix;
                    let message = match name.filter(|s| !s.trim().is_empty()) {
                        Some(name) => format!("{prefix} ({name}): {err}"),
                        None => format!("{prefix}: {err}"),
                    };
                    self.toast_err(message, None);
                }
            }
            Command::MeshSetEnabled(on) => self.mesh_edit(|m| {
                let changed = m.enabled != on;
                m.enabled = on;
                changed
            }),
            Command::MeshRename { node_id: None, name } => {
                let name = name.trim().to_owned();
                self.mesh_edit(move |m| {
                    let changed = m.name != name;
                    m.name = name;
                    changed
                });
            }
            Command::MeshRename { node_id: Some(id), name } => {
                let Some(mut row) = self.mesh.rows.iter().find(|r| r.id == id).cloned() else { return };
                let name = name.trim();
                row.alias = (!name.is_empty() && name != row.name).then(|| name.to_owned());
                self.mesh_put(vec![row]);
                self.mesh_publish();
            }
            Command::MeshSetProfile { node_id, profile } => {
                let is_this = self.mesh.live.as_ref().is_some_and(|l| !l.this.id.is_empty() && l.this.id == node_id);
                let now = nikgob_library::now_ms();
                if is_this {
                    let key = profile.key();
                    self.mesh_edit(move |m| {
                        let changed = m.profile.as_deref() != Some(key.as_str()) || m.profile_updated_ms < now;
                        m.profile = Some(key);
                        m.profile_updated_ms = now;
                        changed
                    });
                    self.mesh_forward(Command::MeshSetProfile { node_id, profile });
                } else {
                    let Some(mut row) = self.mesh.rows.iter().find(|r| r.id == node_id).cloned() else { return };
                    row.profile = profile.key();
                    self.mesh.profile_updated.insert(node_id.clone(), now);
                    let id_for_edit = node_id;
                    self.mesh_edit(move |m| {
                        let prev = m.profile_updated.insert(id_for_edit, now);
                        prev != Some(now)
                    });
                    self.mesh_put(vec![row]);
                    self.mesh_publish();
                }
            }
            Command::MeshForget { node_id } => self.mesh_check_forget(node_id),
            Command::MeshForgetAnswer { node_id, forget } => {
                if self.mesh.ask.as_ref().is_some_and(|a| a.node_id == node_id) {
                    self.mesh.ask = None;
                    self.mesh_publish();
                    if forget {
                        self.mesh_start_forget(node_id);
                    }
                }
            }
            Command::MeshRestore { node_id } => {
                self.mesh.forgetting.retain(|(f, _)| *f != node_id);
                self.mesh_publish();
            }
            Command::MeshUpdate(snap) => {
                let now = nikgob_library::now_ms();
                let had_owners = self.mesh.online_owners();
                let was_paired = self.mesh.live.as_ref().is_some_and(|l| l.paired);
                let prev_ring_tag = self.mesh.live.as_ref().and_then(|l| l.ring_tag.clone());
                let was_awaiting_key = self.mesh.live.as_ref().is_some_and(|l| l.awaiting_ring_key);
                let prev_ring_holder = self.mesh.live.as_ref().is_some_and(|l| l.ring_holder);
                let ring_changed = prev_ring_tag.is_some() && prev_ring_tag != snap.ring_tag;
                let left_ring = was_paired && !snap.paired;
                let orphan_unpaired = snap.ring_loaded
                    && !snap.paired
                    && (!self.mesh.rows.is_empty()
                        || !self.mesh.forgetting.is_empty()
                        || !self.mesh.sent.is_empty()
                        || self.mesh.ask.is_some()
                        || !self.mesh.paused.is_empty()
                        || !self.mesh.sync.is_empty()
                        || !self.mesh.profile_updated.is_empty());

                if ring_changed || left_ring || orphan_unpaired {
                    self.mesh.forgetting.clear();
                    self.mesh.sent.clear();
                    self.mesh.ask = None;
                    self.mesh.sync.clear();
                    self.mesh.paused.clear();
                    self.mesh.profile_updated.clear();
                    self.mesh.ring_key_sync_until = None;
                    let reset_own_profile = ring_changed || left_ring;
                    let need_profile_reset = reset_own_profile
                        && (self.mesh.settings.profile.is_some() || self.mesh.settings.profile_updated_ms != 0);
                    if need_profile_reset
                        || !self.mesh.settings.profile_updated.is_empty()
                        || !self.mesh.settings.pins.is_empty()
                    {
                        if reset_own_profile {
                            self.mesh.settings.profile = None;
                            self.mesh.settings.profile_updated_ms = 0;
                        }
                        self.mesh.settings.pins.clear();
                        self.mesh.settings.profile_updated.clear();
                        if self.settings_path.is_some() {
                            self.mesh_edit(move |m| {
                                let mut changed = false;
                                if reset_own_profile && (m.profile.is_some() || m.profile_updated_ms != 0) {
                                    m.profile = None;
                                    m.profile_updated_ms = 0;
                                    changed = true;
                                }
                                if !m.pins.is_empty() {
                                    m.pins.clear();
                                    changed = true;
                                }
                                if !m.profile_updated.is_empty() {
                                    m.profile_updated.clear();
                                    changed = true;
                                }
                                changed
                            });
                        }
                    }
                    let all_ids: Vec<String> = self.mesh.rows.iter().map(|r| r.id.clone()).collect();
                    self.mesh_remove(&all_ids);
                }

                if snap.paired {
                    let mut write = rows_to_write(&snap, &self.mesh.rows, now);
                    let mut updated_peers: Vec<(String, i64)> = Vec::new();
                    let mut updated_pins: Vec<(String, MeshPins)> = Vec::new();
                    // Persist peer-chosen (or default ring-holder) profiles and pins reported via presence.
                    for n in &snap.nodes {
                        let v = &n.view;
                        let local_ts = self.mesh.profile_updated.get(&v.id).copied().unwrap_or(0);
                        let peer_wins = (v.profile_updated_ms > 0 && v.profile_updated_ms > local_ts)
                            || (local_ts == 0 && v.holder && v.profile == MeshProfile::Full);
                        if peer_wins {
                            if v.profile_updated_ms > 0 {
                                self.mesh.profile_updated.insert(v.id.clone(), v.profile_updated_ms);
                                updated_peers.push((v.id.clone(), v.profile_updated_ms));
                                set_pins(&mut self.mesh.settings.pins, &v.id, &v.pins);
                                updated_pins.push((v.id.clone(), v.pins.clone()));
                            }
                            let key = v.profile.key();
                            if let Some(w) = write.iter_mut().find(|r| r.id == v.id) {
                                w.profile = key;
                            } else if let Some(mut old) = self.mesh.rows.iter().find(|r| r.id == v.id).cloned()
                                && old.profile != key
                            {
                                old.profile = key;
                                write.push(old);
                            }
                        }
                    }
                    let gone = rows_gone(&snap, &self.mesh.rows, &self.mesh.forgetting);
                    if !updated_peers.is_empty() || !updated_pins.is_empty() || !gone.is_empty() {
                        let gone_set = gone.clone();
                        for g in &gone_set {
                            self.mesh.profile_updated.remove(g);
                            self.mesh.settings.pins.retain(|p| p.node != *g);
                        }
                        if self.settings_path.is_some() {
                            self.mesh_edit(move |m| {
                                let mut changed = false;
                                for (id, ts) in updated_peers {
                                    if m.profile_updated.get(&id).copied().unwrap_or(0) < ts {
                                        m.profile_updated.insert(id, ts);
                                        changed = true;
                                    }
                                }
                                for (id, pins) in updated_pins {
                                    if set_pins(&mut m.pins, &id, &pins) {
                                        changed = true;
                                    }
                                }
                                for g in gone_set {
                                    if m.profile_updated.remove(&g).is_some() {
                                        changed = true;
                                    }
                                    let before = m.pins.len();
                                    m.pins.retain(|p| p.node != g);
                                    if m.pins.len() != before {
                                        changed = true;
                                    }
                                }
                                changed
                            });
                        }
                    }
                    self.mesh_put(write);
                    self.mesh_remove(&gone);
                }

                self.mesh.sent.retain(|id| snap.nodes.iter().any(|n| n.view.id == *id));
                if snap.pairing != MeshPairing::Idle {
                    self.mesh.failed = None;
                }
                let got_ring_key = was_awaiting_key && !prev_ring_holder && snap.ring_holder;
                if !snap.awaiting_ring_key || got_ring_key {
                    self.mesh.ring_key_sync_until = None;
                }
                self.mesh.live = Some(*snap);
                let now_owners = self.mesh.online_owners();
                if now_owners.iter().any(|id| !had_owners.contains(id)) {
                    // A new owner peer came online: retry tracks that were previously unpullable.
                    self.connect_clear_unpullable();
                }
                self.mesh_publish();
                if got_ring_key {
                    self.toast_ok(nikgob_core::i18n::mesh_in(self.locale()).ring_key_synced_toast, None);
                }
            }
            Command::MeshSetKeepMasters(keep) => {
                self.mesh_edit(|m| {
                    let changed = m.keep_masters != keep;
                    m.keep_masters = keep;
                    changed
                });
                self.mesh_publish();
                // What may go is looked at again with the new choice.
                self.replica_soon();
            }
            Command::MeshSetPins { node_id, pins } => {
                let is_this = self.mesh.live.as_ref().is_some_and(|l| !l.this.id.is_empty() && l.this.id == node_id);
                let now = nikgob_library::now_ms();
                let id_for_edit = node_id.clone();
                let pins_for_edit = pins.clone();
                self.mesh_edit(move |m| {
                    let mut changed = set_pins(&mut m.pins, &id_for_edit, &pins_for_edit);
                    if is_this {
                        if changed || m.profile_updated_ms < now {
                            m.profile_updated_ms = now;
                            changed = true;
                        }
                    } else if m.profile_updated.insert(id_for_edit, now) != Some(now) {
                        changed = true;
                    }
                    changed
                });
                if is_this {
                    self.mesh_forward(Command::MeshSetPins { node_id, pins });
                } else {
                    self.mesh.profile_updated.insert(node_id, now);
                    self.mesh_publish();
                }
            }
            Command::MeshPauseTransfer { node_id, paused } => {
                self.mesh.paused.retain(|p| *p != node_id);
                if paused {
                    self.mesh.paused.push(node_id.clone());
                }
                self.mesh_publish();
                // The files' side (the replicas) hears it through the mesh.
                self.mesh_forward(Command::MeshPauseTransfer { node_id, paused });
            }
            Command::MeshForgetFailed { node_id, why } => {
                self.mesh.sent.retain(|f| *f != node_id);
                let name = self.mesh.live.as_ref().and_then(|l| l.nodes.iter().find(|n| n.view.id == node_id)).map(|n| {
                    self.mesh.rows.iter().find(|r| r.id == node_id).map_or_else(|| n.view.name.clone(), |r| r.shown_name().to_owned())
                });
                self.mesh_publish();
                let msg = nikgob_core::i18n::ErrorStrings::mesh_forget_failed_in(self.locale(), name.as_deref(), &why);
                self.toast_err(msg, None);
            }
            Command::MeshSetSync { node_id, on } => {
                if let Err(e) = self.lib.set_sync_off(&node_id, !on) {
                    log::error!("mesh: the sync switch not saved: {e}");
                    self.toast_err(nikgob_core::i18n::errors_in(self.locale()).save_setting_failed, None);
                    return;
                }
                self.mesh.sync_off.retain(|o| *o != node_id);
                if !on {
                    self.mesh.sync_off.push(node_id);
                }
                self.mesh_publish();
            }
            Command::MeshSyncReport { node_id, sync, changes } => {
                if !changes.is_empty() {
                    self.apply_mesh_sync_changes(changes);
                }
                if self.mesh.sync.get(&node_id) != Some(&sync) {
                    self.mesh.sync.insert(node_id, sync);
                    self.mesh_publish();
                }
            }
            Command::ClearPendingMeshJoin { seq } => {
                let matches = self.state.read().pending_mesh_join.as_ref().is_some_and(|p| p.seq == seq);
                if matches {
                    self.publish(move |s| {
                        if s.pending_mesh_join.as_ref().is_some_and(|p| p.seq == seq) {
                            s.pending_mesh_join = None;
                        }
                    });
                }
            }
            Command::MeshRotateKey => {
                if self.mesh.link.is_none() || !self.state.read().mesh.ring_holder {
                    return;
                }
                self.mesh.forgetting.clear();
                self.mesh.sent.clear();
                self.mesh.ask = None;
                self.mesh.sync.clear();
                self.mesh.profile_updated.clear();
                if !self.mesh.settings.profile_updated.is_empty() {
                    self.mesh_edit(|m| {
                        let had = !m.profile_updated.is_empty();
                        m.profile_updated.clear();
                        had
                    });
                }
                self.mesh_forward(Command::MeshRotateKey);
            }
            Command::MeshLeave => {
                let can_leave = {
                    let st = self.state.read();
                    st.mesh.paired || st.mesh.solo_empty
                };
                if self.mesh.link.is_none() || !can_leave {
                    return;
                }
                self.mesh.forgetting.clear();
                self.mesh.ask = None;
                self.mesh_forward(Command::MeshLeave);
            }
            Command::MeshSyncRingKey => {
                let loc = self.locale();
                let strings = nikgob_core::i18n::mesh_in(loc);
                if self.mesh.link.is_none() {
                    self.toast_err(strings.mesh_not_running, None);
                    return;
                }
                let view = self.state.read().mesh.clone();
                self.mesh_forward(Command::MeshSyncRingKey);
                if !view.awaiting_ring_key {
                    return;
                }
                if !view.online_holders.is_empty() {
                    self.mesh.ring_key_sync_until = Some(Instant::now() + RING_KEY_SYNC_BUSY);
                    self.mesh_publish();
                    self.toast_info(strings.ring_key_sync_requested, None);
                } else if let Some(outdated) = view.outdated_holder_name() {
                    self.toast_err(
                        nikgob_core::i18n::mesh::fmt_ring_key_holder_outdated_in(loc, outdated),
                        None,
                    );
                } else {
                    self.toast_info(strings.ring_key_holder_offline, None);
                }
            }
            c @ (Command::MeshPairNearby { .. }
            | Command::MeshCreateInvite { .. }
            | Command::MeshCancelInvite
            | Command::MeshJoin { .. }
            | Command::MeshAdmitJoinTicket { .. }
            | Command::MeshLeaveAndJoin { .. }
            | Command::MeshMergeInto { .. }
            | Command::MeshSetScope { .. }
            | Command::MeshClearPairing) => self.mesh_forward(c),
            other => log::warn!("mesh: not a mesh command {other:?}"),
        }
    }

    /// Applies scoped runtime refreshes for the categories actually modified by
    /// a mesh sync turn.
    fn apply_mesh_sync_changes(&mut self, changes: MeshSyncChanges) {
        if changes.is_history_only() {
            // Remote playback events mirror local playback: mark Home dirty lazily
            // and advance the recs play counter without invalidating covers or
            // triggering synchronous/full rebuilds.
            self.home_input_changed();
            let plays = changes.history_events.div_ceil(2).max(1);
            self.recs_played_many(plays);
            return;
        }

        self.mesh.pending.merge(changes);
        self.mesh.reload_at = Some(Instant::now() + Duration::from_millis(400));
    }

    /// The last page and picture batch share one refresh after a quiet interval.
    pub(crate) fn mesh_reload(&mut self) {
        self.mesh.reload_at = None;
        let changes = std::mem::take(&mut self.mesh.pending);
        let pictures = std::mem::take(&mut self.mesh.pictures);
        if changes.sound && !self.compute {
            let prefs = self.state.read().prefs.clone();
            self.analysis.load_synced(self.lib.clone(), prefs);
        }

        if changes.lyrics
            && let Some(active) = self.playing.or_else(|| self.queue.current()).map(|e| e.track)
        {
            let in_flight = self
                .import
                .as_ref()
                .is_some_and(|s| s.lyrics_asking.iter().any(|(t, _)| *t == active));
            if !in_flight && self.state.read().lyrics.track == Some(active) {
                if let Some(svc) = self.import.as_mut() {
                    svc.lyrics_cache.remove(&active);
                }
                self.track_details(active);
            }
        }

        if pictures {
            self.publish(|s| s.cover_files += 1);
        }
        if changes.affects_library() || changes.visuals || pictures {
            self.res.invalidate();
            self.res.invalidate_photos();
            self.publish_now_playing();
        }
        if changes.catalog {
            self.reconcile_same_release_live();
            self.quality.kick();
            self.storage_changed();
        }
        if changes.affects_library() || pictures {
            if self.headless_daemon {
                if changes.affects_library() {
                    self.recs_library_changed();
                }
            } else {
                self.load_library();
                self.load_home();
                if changes.affects_library() {
                    self.refresh_stream_page();
                }
                self.refresh_open_details_async(changes.affects_library());
            }
        }
        if !changes.affects_library() && changes.history_events > 0 {
            self.home_input_changed();
            self.recs_played_many(changes.history_events.div_ceil(2));
        }
    }

    pub(crate) fn on_mesh_pictures_synced(&mut self) {
        self.mesh.pictures = true;
        self.apply_mesh_sync_changes(MeshSyncChanges { visuals: true, ..Default::default() });
    }

    /// Rebuilds any currently populated detail views on a background thread so
    /// mesh sync bursts never stall the worker loop. Coalesces overlapping
    /// requests into at most one running job plus one pending follow-up.
    fn refresh_open_details_async(&mut self, rebuild_world: bool) {
        let (release_id, artist_id, playlist_id, world_view) = {
            let st = self.state.read();
            (
                st.release.as_ref().map(|r| r.card.id),
                st.artist.as_ref().map(|a| a.card.id),
                st.playlist.as_ref().map(|p| p.card.id),
                st.world.clone(),
            )
        };
        if release_id.is_none() && artist_id.is_none() && playlist_id.is_none() && world_view.is_none() {
            return;
        }
        if self.mesh.detail_in_flight {
            self.mesh.detail_again = Some(self.mesh.detail_again.unwrap_or(false) || rebuild_world);
            return;
        }
        self.mesh.detail_in_flight = true;
        self.mesh.detail_seq = self.mesh.detail_seq.wrapping_add(1);
        let seq = self.mesh.detail_seq;

        let loc = self.locale();
        let rules = self.album_rules();
        let kept_released = release_id.and_then(|id| self.kept_released(id));
        let playlist_sync = playlist_id.and_then(|id| self.playlist_sync_view(id));
        let world_job = if rebuild_world {
            world_view.as_ref().map(|w| {
                let visit = self.visit();
                let discover = (!visit.local_only).then(|| self.discover_input());
                (w.world.key.clone(), visit, discover)
            })
        } else {
            None
        };
        let world_covers_only = if rebuild_world { None } else { world_view };

        let lib = self.lib.clone();
        let mut res = self.res.fork();
        let later = self.later_tx.clone();

        let work = move || {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                let release = release_id.and_then(|id| {
                    let rel = lib.get_release(id).ok().flatten()?;
                    let listing = lib.release_listing(id).ok().flatten()?;
                    let liked = lib.release_liked(id).unwrap_or(false);
                    let mut detail = res.release_detail_in(&rel, &listing, liked, rules, loc);
                    detail.added_whole = lib.release_choice(id).is_ok_and(|(whole, _)| whole);
                    detail.released = kept_released
                        .as_deref()
                        .and_then(|d| nikgob_view::ReleaseDay::parse(d, rel.year));
                    detail.label = None;
                    Some((id, detail))
                });

                let artist = artist_id.and_then(|id| {
                    let art = lib.get_artist(id).ok().flatten()?;
                    let releases = lib.releases_of_artist(id).unwrap_or_default();
                    let tracks = crate::streams::discography::ranked_artist_tracks_in(&lib, id);
                    let top = &tracks[..tracks.len().min(5)];
                    let liked = lib.is_liked(id).unwrap_or(false);
                    let detail = res.artist_detail_in(&art, top, &releases, liked, loc);
                    Some((id, detail))
                });

                let playlist = playlist_id.and_then(|id| {
                    let rows: Vec<nikgob_library::TrackRow> = if id == nikgob_view::LIKED_PLAYLIST {
                        lib.liked_tracks(0, u32::MAX).unwrap_or_default()
                    } else {
                        lib.playlist_entries(id, 0, u32::MAX)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|e| e.track)
                            .collect()
                    };
                    let summary = lib
                        .list_playlists()
                        .unwrap_or_default()
                        .into_iter()
                        .find(|p| p.id.unwrap_or(nikgob_view::LIKED_PLAYLIST) == id)?;
                    let mut detail = res.playlist_detail_in(&summary, &rows, loc);
                    detail.sync = playlist_sync;
                    Some((id, detail))
                });

                let world_rebuilt = world_job.map(|(key, visit, discover)| {
                    let Some(w) = crate::home_v2::world(&lib, &visit, &key) else {
                        return (key, None, Vec::new());
                    };
                    let (releases, shown) = match discover {
                        Some(input) => {
                            let (_, rels, shown) = input.rows(&lib);
                            (rels, shown)
                        }
                        None => (Vec::new(), Vec::new()),
                    };
                    let new_album = crate::home_v2::world_release(&w.world, &releases).map(|i| releases[i].clone());
                    let view = res.world_view_in(&w, new_album, loc);
                    (key, Some(view), shown)
                });

                let world_covers = world_covers_only.map(|mut view| {
                    let key = view.world.key.clone();
                    view.world = res.world(&view.world);
                    for album in &mut view.albums {
                        album.card.cover = res.release_cover(album.card.id);
                    }
                    for track in &mut view.liked {
                        if let Some(rid) = track.release_id {
                            track.cover = res.release_cover(rid);
                        }
                    }
                    (key, view)
                });

                (release, artist, playlist, world_rebuilt, world_covers)
            }));

            let _ = later.send(Later::new("mesh detail refresh", move |w| {
                w.mesh.detail_in_flight = false;
                match built {
                    Ok((release, artist, playlist, world_rebuilt, world_covers)) if w.mesh.detail_seq == seq => {
                        let mut hd_stage = None;
                        let mut world_to_set: Option<(String, Option<nikgob_view::WorldView>)> = None;
                        if let Some((key, maybe_view, shown)) = world_rebuilt {
                            w.discover_shown(&shown);
                            let still_same = w.state.read().world.as_ref().is_some_and(|cur| cur.world.key == key);
                            if still_same {
                                let view = maybe_view.map(|mut view| {
                                    view.mixes = w.world_mix_cards(&view.world);
                                    hd_stage = view.world.release;
                                    view
                                });
                                world_to_set = Some((key, view));
                            }
                        } else if let Some((key, view)) = world_covers {
                            world_to_set = Some((key, Some(view)));
                        }

                        let rebuilt_popular = artist
                            .as_ref()
                            .filter(|(id, _)| w.state.read().artist.as_ref().is_some_and(|cur| cur.card.id == *id))
                            .and_then(|(id, _)| w.rebuild_artist_popular_tracks(*id));

                        w.publish(|s| {
                            if let Some((id, mut detail)) = release
                                && let Some(cur) = s.release.as_mut().filter(|r| r.card.id == id)
                            {
                                if detail.released.is_none() {
                                    detail.released = cur.released;
                                }
                                if detail.label.is_none() {
                                    detail.label = cur.label.take();
                                }
                                *cur = detail;
                            }
                            if let Some((id, mut detail)) = artist
                                && let Some(cur) = s.artist.as_mut().filter(|a| a.card.id == id)
                            {
                                detail.discography = std::mem::take(&mut cur.discography);
                                if let Some(popular) = rebuilt_popular {
                                    detail.popular_tracks = popular;
                                }
                                *cur = detail;
                            }
                            if let Some((id, detail)) = playlist
                                && let Some(cur) = s.playlist.as_mut().filter(|p| p.card.id == id)
                            {
                                *cur = detail;
                            }
                            if let Some((key, maybe_view)) = world_to_set
                                && s.world.as_ref().is_some_and(|cur| cur.world.key == key)
                            {
                                if let Some(mut view) = maybe_view {
                                    if !rebuild_world
                                        && let Some(cur) = s.world.as_mut()
                                    {
                                        view.mixes = std::mem::take(&mut cur.mixes);
                                    }
                                    s.world = Some(view);
                                } else {
                                    s.world = None;
                                }
                            }
                        });
                        if let Some(stage) = hd_stage {
                            w.kick_hd_covers(Some(stage));
                        }
                    }
                    Ok(_) => {}
                    Err(_) => log::error!("mesh: background detail refresh failed"),
                }
                if let Some(again_world) = w.mesh.detail_again.take() {
                    w.refresh_open_details_async(again_world);
                }
            }));
        };

        if let Some(svc) = &self.import {
            svc.spawn_blocking(work);
        } else if let Err(e) = std::thread::Builder::new().name("nikgob-mesh-detail".into()).spawn(work) {
            log::warn!("mesh: cannot spawn detail refresh thread: {e}");
            self.mesh.detail_in_flight = false;
        }
    }

    /// The loop's tick: expires `ring_key_sync_busy` and forwards forgets whose
    /// «Отменить» snackbar is gone.
    pub(crate) fn mesh_tick(&mut self) {
        if self.mesh.ring_key_sync_until.is_some_and(|until| Instant::now() >= until) {
            self.mesh.ring_key_sync_until = None;
            self.mesh_publish();
        }
        let now = nikgob_library::now_ms();
        if self.mesh.forgetting.is_empty() {
            return;
        }
        let due: Vec<String> = {
            let st = self.state.read();
            self.mesh
                .forgetting
                .iter()
                .filter(|(id, at)| {
                    let up = st.toasts.iter().any(|t| matches!(&t.action, Some((_, Command::MeshRestore { node_id })) if node_id == id));
                    now - at >= FORGET_AFTER_MS && !up
                })
                .map(|(id, _)| id.clone())
                .collect()
        };
        if due.is_empty() {
            return;
        }
        self.mesh.forgetting.retain(|(f, _)| !due.contains(f));
        self.mesh_send_forgets(due);
        self.mesh_publish();
    }

    /// Passes forgets to the mesh service; their rows go when its report no
    /// longer lists them. Without a service there is no ring to tell: the
    /// rows go now.
    fn mesh_send_forgets(&mut self, ids: Vec<String>) {
        if self.mesh.link.is_none() {
            self.mesh_remove(&ids);
            return;
        }
        for id in ids {
            self.mesh.sent.push(id.clone());
            self.mesh_forward(Command::MeshForget { node_id: id });
        }
    }

    /// The mesh is about to stop ([`crate::RuntimeHandle::flush_mesh`]): the
    /// devices still being forgotten go to it now (their «Отменить» ends
    /// with the run), so it revokes them before it stops.
    pub(crate) fn mesh_flush_now(&mut self) {
        let due: Vec<String> = self.mesh.forgetting.drain(..).map(|(id, _)| id).collect();
        if due.is_empty() {
            return;
        }
        self.mesh_send_forgets(due);
        self.mesh_publish();
    }

    /// At the end: what is left of the forgets (no mesh, or it stopped
    /// before) — the rows go, the command is passed on if anyone listens.
    pub(crate) fn mesh_flush(&mut self) {
        let due: Vec<String> = self.mesh.forgetting.drain(..).map(|(id, _)| id).collect();
        self.mesh_remove(&due);
        for id in due {
            self.mesh_forward(Command::MeshForget { node_id: id });
        }
    }
}

#[cfg(test)]
mod tests {
    use nikgob_view::MeshSnapshotNode;

    use super::*;

    fn node(id: &str, name: &str, online: bool) -> MeshSnapshotNode {
        MeshSnapshotNode {
            view: MeshNodeView { id: id.into(), name: name.into(), kind: MeshKind::Pi, online, addr: Some("192.168.0.157:47220".into()), ..MeshNodeView::default() },
            cert: "{\"node\":\"x\"}".into(),
        }
    }

    fn row(id: &str, name: &str) -> NodeRow {
        NodeRow { id: id.into(), name: name.into(), kind: "pi".into(), scope: "owner".into(), profile: "full".into(), ..NodeRow::default() }
    }

    #[test]
    fn without_a_report_the_kept_devices_show_offline() {
        let keep = MeshKeep { rows: vec![row("a", "Pi")], settings: MeshSettings::default(), ..MeshKeep::default() };
        let v = merge(&keep);
        assert!(v.enabled);
        assert!(!v.running);
        assert_eq!(v.nodes.len(), 1);
        assert!(!v.nodes[0].online);
        assert_eq!(v.nodes[0].kind, MeshKind::Pi);
    }

    #[test]
    fn the_report_shows_with_names_and_profiles_kept_here() {
        let mut r = row("a", "Raspberry Pi");
        r.alias = Some("Кухня".into());
        r.profile = "library".into();
        let live = MeshSnapshot { running: true, paired: true, nodes: vec![node("a", "Raspberry Pi", true), node("b", "TV", false)], ..MeshSnapshot::default() };
        let keep = MeshKeep { rows: vec![r], live: Some(live), forgetting: vec![("b".into(), 0)], ..MeshKeep::default() };
        let v = merge(&keep);
        assert_eq!(v.nodes.len(), 1, "the one being forgotten is left out");
        assert_eq!(v.nodes[0].name, "Кухня");
        assert_eq!(v.nodes[0].profile, MeshProfile::Library);
        assert!(v.nodes[0].online);
    }

    /// A forget passed to the mesh stays hidden while reports still list the
    /// device (the ring has not taken it yet).
    #[test]
    fn a_forget_passed_on_stays_hidden() {
        let live = MeshSnapshot { running: true, paired: true, nodes: vec![node("a", "Pi", true), node("b", "TV", true)], ..MeshSnapshot::default() };
        let keep = MeshKeep { rows: vec![row("a", "Pi"), row("b", "TV")], live: Some(live.clone()), sent: vec!["b".into()], ..MeshKeep::default() };
        let v = merge(&keep);
        assert_eq!(v.nodes.len(), 1);
        assert_eq!(v.nodes[0].id, "a");
        // The report without it: its row goes (not kept back like one with
        // its snackbar still up).
        let after = MeshSnapshot { nodes: vec![node("a", "Pi", true)], ..live };
        assert_eq!(rows_gone(&after, &keep.rows, &[]), vec!["b".to_owned()]);
    }

    #[test]
    fn a_report_writes_new_and_changed_devices_and_the_last_seen_rarely() {
        let live = MeshSnapshot { paired: true, nodes: vec![node("a", "Pi", true)], ..MeshSnapshot::default() };
        let first = rows_to_write(&live, &[], 1_000_000);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].paired_at, Some(1_000_000));
        assert_eq!(first[0].last_seen, Some(1_000_000));
        let kept = first.clone();
        assert!(rows_to_write(&live, &kept, 1_030_000).is_empty(), "half a minute later: nothing");
        assert_eq!(rows_to_write(&live, &kept, 1_061_000).len(), 1, "a minute later: the last seen");
        let renamed = MeshSnapshot { paired: true, nodes: vec![node("a", "Кухня", true)], ..MeshSnapshot::default() };
        let w = rows_to_write(&renamed, &kept, 1_001_000);
        assert_eq!(w[0].name, "Кухня");
        assert_eq!(w[0].paired_at, Some(1_000_000), "paired once");
    }

    /// A Pi or a server keeps the whole library from its pairing on;
    /// anything else nothing until the owner chooses; a choice made stays.
    #[test]
    fn a_new_device_stores_by_its_kind() {
        let mut lap = node("l", "Ноутбук", true);
        lap.view.kind = MeshKind::Pc;
        let live = MeshSnapshot { paired: true, nodes: vec![node("a", "Pi", true), lap], ..MeshSnapshot::default() };
        let rows = rows_to_write(&live, &[], 1);
        assert_eq!(rows[0].profile, "full");
        assert_eq!(rows[1].profile, "sound");
        let mut chosen = rows[1].clone();
        chosen.profile = "library".into();
        let again = rows_to_write(&live, &[rows[0].clone(), chosen], 100_000);
        assert!(again.iter().all(|r| r.id != "l" || r.profile == "library"));
        assert_eq!(first_profile(MeshKind::Server), MeshProfile::Full);
        assert_eq!(first_profile(MeshKind::Phone), MeshProfile::SoundOnly);
    }

    #[test]
    fn devices_leave_the_table_only_when_a_ring_says_so() {
        let rows = vec![row("a", "Pi"), row("b", "TV"), row("c", "Phone")];
        let live = MeshSnapshot { paired: true, nodes: vec![node("a", "Pi", true)], ..MeshSnapshot::default() };
        assert_eq!(rows_gone(&live, &rows, &[("c".into(), 0)]), vec!["b".to_owned()]);
        let unpaired = MeshSnapshot { paired: false, ..MeshSnapshot::default() };
        assert!(rows_gone(&unpaired, &rows, &[]).is_empty());
    }

    /// The view carries each device's pins, a transfer's pause, the choice
    /// of the originals and a forget waiting for the owner.
    #[test]
    fn pins_pauses_and_a_forget_asked_show_in_the_view() {
        let mut settings = MeshSettings { keep_masters: nikgob_core::settings::KeepMasters::AfterOne, ..MeshSettings::default() };
        let list = nikgob_view::PlaylistId::new();
        assert!(set_pins(&mut settings.pins, "a", &MeshPins { liked: true, playlists: vec![list] }));
        let mut live_a = node("a", "Pi", true);
        live_a.view.transfer = Some(nikgob_view::MeshTransfer { done: 1, total: 2, paused: false, speed: 0 });
        let live = MeshSnapshot { running: true, paired: true, nodes: vec![live_a, node("b", "TV", true)], ..MeshSnapshot::default() };
        let ask = MeshForgetAsk { node_id: "a".into(), name: "Pi".into(), originals: Some(4) };
        let keep = MeshKeep {
            rows: vec![row("a", "Pi"), row("b", "TV")],
            live: Some(live),
            settings,
            ask: Some(ask.clone()),
            paused: vec!["a".into()],
            ..MeshKeep::default()
        };
        let v = merge(&keep);
        assert_eq!(v.keep_masters, nikgob_core::settings::KeepMasters::AfterOne);
        assert_eq!(v.forget_ask, Some(ask));
        let a = v.node("a").unwrap();
        assert_eq!(a.pins, MeshPins { liked: true, playlists: vec![list] });
        assert!(a.transfer.as_ref().unwrap().paused);
        assert_eq!(v.node("b").unwrap().pins, MeshPins::default());
    }

    /// An original only the device holds is lost with it unless this
    /// computer still has its file: by name, that path; flat, its hash in
    /// the masters folder.
    #[test]
    fn an_original_is_lost_only_when_this_computer_lacks_it_too() {
        let only = |hash: &str, paths: &[&str], flat: bool| OnlyCopy { file_hash: hash.into(), paths: paths.iter().map(|p| (*p).to_owned()).collect(), flat };
        let list = [
            only("h1", &[], true),
            only("h2", &[], true),
            only("h3", &["/m/a.flac"], false),
            only("h4", &["/m/gone.flac"], false),
            only("h5", &["/m/gone.flac"], true),
        ];
        let flat: std::collections::HashSet<String> = ["h1".to_owned(), "h5".to_owned()].into();
        let exists = |p: &str| p == "/m/a.flac";
        // h2 (flat, not there) and h4 (by name, gone) go; h5 is still flat.
        assert_eq!(lost_with(&list, &flat, exists), 2);
        assert_eq!(lost_with(&[], &flat, exists), 0);
    }

    /// The check over a real library and masters folder: of two originals
    /// only the Pi holds, the one whose file this computer still has does
    /// not count; the sidecar of the other is no file of it.
    #[test]
    fn a_forget_checks_the_library_and_the_masters_folder() {
        use nikgob_core::model::{Codec, DeviceId, Master, Replica, TrackId};
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        lib.put_nodes(&[row("pi", "Pi")]).unwrap();
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("h1.flac"), b"x").unwrap();
        std::fs::write(dir.path().join("h2.json"), b"{}").unwrap();
        for h in ["h1", "h2"] {
            let replica = Replica { file_hash: h.into(), node_id: DeviceId("pi".into()), verified_at: Some(1) };
            let m = Master {
                track_id: TrackId::new(),
                codec: Codec::Flac,
                file_hash: h.into(),
                size_bytes: 10,
                origin: None,
                file_path: None,
                replicas: vec![replica],
            };
            lib.put_master(&m).unwrap();
        }
        assert_eq!(lost_if_forgotten(&lib, "pi", &[], dir.path()), Ok(1), "h2 only");
        assert_eq!(lost_if_forgotten(&lib, "tv", &[], dir.path()), Ok(0), "holds nothing");
        let gone = dir.path().join("nowhere");
        assert_eq!(lost_if_forgotten(&lib, "pi", &[], &gone), Ok(2), "no masters folder: both would go");
    }

    #[test]
    fn pins_are_replaced_and_an_empty_choice_leaves_no_record() {
        let mut all = Vec::new();
        assert!(!set_pins(&mut all, "a", &MeshPins::default()), "nothing to keep, nothing written");
        assert!(set_pins(&mut all, "a", &MeshPins { liked: true, playlists: vec![] }));
        assert!(!set_pins(&mut all, "a", &MeshPins { liked: true, playlists: vec![] }), "the same again");
        assert!(set_pins(&mut all, "b", &MeshPins { liked: true, playlists: vec![] }));
        assert_eq!(all.len(), 2);
        assert!(set_pins(&mut all, "a", &MeshPins::default()));
        assert_eq!(all.iter().map(|p| p.node.as_str()).collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn a_pairing_that_could_not_start_says_why() {
        let keep = MeshKeep { failed: Some(MeshPairingError::NotRunning), ..MeshKeep::default() };
        assert_eq!(merge(&keep).pairing, MeshPairing::Failed(MeshPairingError::NotRunning));
    }

    #[test]
    fn the_sync_switch_and_reports_show_per_device() {
        let live = MeshSnapshot { running: true, paired: true, nodes: vec![node("a", "Pi", true)], ..MeshSnapshot::default() };
        let mut keep = MeshKeep { live: Some(live), ..MeshKeep::default() };
        keep.sync.insert("a".into(), MeshSyncView { running: true, done: 5, total: 10, ..MeshSyncView::default() });
        let v = merge(&keep);
        assert!(v.nodes[0].sync.running && !v.nodes[0].sync.off);
        assert!((v.nodes[0].sync.fraction() - 0.5).abs() < 1e-6);
        keep.sync_off.push("a".into());
        let v = merge(&keep);
        assert!(v.nodes[0].sync.off && !v.nodes[0].sync.running, "off: nothing runs");
        // Without a report from the service, the kept rows show the switch too.
        let keep = MeshKeep { rows: vec![row("b", "Pi")], sync_off: vec!["b".into()], ..MeshKeep::default() };
        assert!(merge(&keep).nodes[0].sync.off);
    }

    #[test]
    fn ring_holder_pc_shows_full_even_with_stale_sound_row() {
        let mut pc = node("pc", "Desktop", true);
        pc.view.kind = MeshKind::Pc;
        pc.view.holder = true;
        pc.view.profile = MeshProfile::Full;
        let mut stale = row("pc", "Desktop");
        stale.kind = "pc".into();
        stale.profile = "sound".into();
        let live = MeshSnapshot { running: true, paired: true, nodes: vec![pc], ..MeshSnapshot::default() };
        let keep = MeshKeep { rows: vec![stale], live: Some(live.clone()), ..MeshKeep::default() };
        assert_eq!(merge(&keep).nodes[0].profile, MeshProfile::Full);
        let fresh = rows_to_write(&live, &[], 1_000);
        assert_eq!(fresh[0].profile, "full");
    }

    #[test]
    fn history_only_sync_report_skips_library_home_and_immediate_recs_rebuilds() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let state = Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default()));
        let (internal_tx, _internal_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new(
            crate::RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            state,
            Arc::new(|| {}),
            internal_tx,
        );

        w.recs.clear_due();
        let lib_before = w.library_load.seq();
        let home_asked_before = w.home_build.asked_seq();
        let home_gen_before = w.home_build.generation();

        // Empty changes: updates sync status only, touches nothing else.
        w.mesh_command(Command::MeshSyncReport {
            node_id: "pi".into(),
            sync: MeshSyncView { last_ms: Some(1_000), ..MeshSyncView::default() },
            changes: MeshSyncChanges::default(),
        });
        assert_eq!(w.library_load.seq(), lib_before);
        assert_eq!(w.home_build.asked_seq(), home_asked_before);
        assert_eq!(w.home_build.generation(), home_gen_before);
        assert_eq!(w.recs.plays_count(), 0);
        assert!(!w.recs.has_due());

        // History-only report (2 events = 1 play): marks Home dirty lazily and
        // increments recs play counter, without rebuilding library, Home, or recs.
        w.mesh_command(Command::MeshSyncReport {
            node_id: "pi".into(),
            sync: MeshSyncView { last_ms: Some(2_000), ..MeshSyncView::default() },
            changes: MeshSyncChanges { history_events: 2, ..MeshSyncChanges::default() },
        });
        assert_eq!(w.library_load.seq(), lib_before, "history-only sync must not reload library");
        assert_eq!(w.home_build.asked_seq(), home_asked_before, "history-only sync must not rebuild Home");
        assert_eq!(w.home_build.generation(), home_gen_before + 1, "history-only sync marks Home dirty lazily");
        assert_eq!(w.recs.plays_count(), 1);
        assert!(!w.recs.has_due(), "1 play must not trigger immediate recs rebuild");

        // Reaching PLAYS_PER_BUILD (20) via history-only sync schedules a debounced recs build.
        w.mesh_command(Command::MeshSyncReport {
            node_id: "pi".into(),
            sync: MeshSyncView { last_ms: Some(3_000), ..MeshSyncView::default() },
            changes: MeshSyncChanges { history_events: 38, ..MeshSyncChanges::default() },
        });
        assert_eq!(w.library_load.seq(), lib_before);
        assert_eq!(w.home_build.asked_seq(), home_asked_before);
        assert_eq!(w.recs.plays_count(), 0);
        assert!(w.recs.has_due());

        // Catalog or user-data sync DOES reload library and Home.
        w.mesh_command(Command::MeshSyncReport {
            node_id: "pi".into(),
            sync: MeshSyncView { last_ms: Some(4_000), ..MeshSyncView::default() },
            changes: MeshSyncChanges { user_data: true, ..MeshSyncChanges::default() },
        });
        w.on_mesh_pictures_synced();
        w.apply_mesh_sync_changes(MeshSyncChanges { catalog: true, ..Default::default() });
        assert!(w.mesh.reload_at.is_some());
        assert_eq!(w.library_load.seq(), lib_before);
        w.mesh_reload();
        assert!(w.mesh.reload_at.is_none());
        assert_eq!(w.library_load.seq(), lib_before + 1);
        assert_eq!(w.home_build.asked_seq(), home_asked_before + 1);
    }

    #[test]
    fn merge_exposes_join_links_and_uses_visible_holder_aliases() {
        let mut keep = MeshKeep {
            live: Some(MeshSnapshot {
                running: true,
                solo_empty: true,
                join_ticket: Some("nkj1abc".into()),
                join_qr_url: Some("https://music.nikgob.com/pair#nkj1abc".into()),
                join_deep_link: Some("nikgob://pair?t=nkj1abc".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let v = merge(&keep);
        assert!(v.solo_empty && !v.paired && v.can_pair());
        assert_eq!(v.join_ticket.as_deref(), Some("nkj1abc"));
        assert_eq!(v.join_qr_url.as_deref(), Some("https://music.nikgob.com/pair#nkj1abc"));
        assert_eq!(v.join_deep_link.as_deref(), Some("nikgob://pair?t=nkj1abc"));

        let mut peers = vec![node("a", "Phone", true), node("b", "PC", true), node("c", "TV", true), node("d", "Pi", false)];
        for n in &mut peers {
            n.view.holder = true;
        }
        let mut alias = row("a", "Phone");
        alias.alias = Some("Desk".into());
        keep.rows.push(alias);
        keep.forgetting.push(("c".into(), 1));
        keep.live = Some(MeshSnapshot {
            paired: true,
            my_scope: MeshScope::Owner,
            awaiting_ring_key: true,
            online_holders: vec!["Phone".into(), "PC".into(), "TV".into()],
            nodes: peers,
            ..Default::default()
        });
        let v = merge(&keep);
        assert!(v.awaiting_ring_key && !v.is_guest());
        assert_eq!(v.online_holders, ["Desk", "PC"]);
        keep.sent.extend(["a".to_owned(), "b".to_owned()]);
        assert!(merge(&keep).online_holders.is_empty());
        keep.live = Some(MeshSnapshot {
            paired: true, my_scope: MeshScope::Guest, online_holders: vec!["PC".into()], ..Default::default()
        });
        let v = merge(&keep);
        assert!(v.is_guest() && !v.awaiting_ring_key);
        assert_eq!(v.online_holder_name(), Some("PC"));
    }

    #[test]
    fn mesh_rotate_key_and_leave_forward_and_clean_stale_rows() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let state = Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default()));
        let (internal_tx, _internal_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            state.clone(),
            Arc::new(|| {}),
            internal_tx,
        );
        let sent = Arc::new(parking_lot::Mutex::new(Vec::<Command>::new()));
        let sent_ref = sent.clone();
        let admit = Command::MeshAdmitJoinTicket { ticket: "nkj1abc".into(), scope: MeshScope::Guest };
        let switch = Command::MeshLeaveAndJoin { ticket: "nkm1abc".into() };
        let merge = Command::MeshMergeInto { ticket: "nkm1merge".into() };
        w.mesh_command(Command::MeshSyncRingKey);
        assert!(w.mesh.failed.is_none());
        for cmd in [admit.clone(), switch.clone(), merge.clone()] {
            w.mesh_command(cmd);
            assert_eq!(w.mesh.failed, Some(MeshPairingError::NotRunning));
            w.mesh_command(Command::MeshClearPairing);
        }
        w.mesh.link = Some(Arc::new(move |c| sent_ref.lock().push(c)));
        let commands = vec![admit, Command::MeshSyncRingKey, switch, merge];
        for cmd in &commands {
            w.mesh_command(cmd.clone());
        }
        assert_eq!(*sent.lock(), commands);
        sent.lock().clear();
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot { solo_empty: true, ..Default::default() })));
        w.mesh_command(Command::MeshLeave);
        assert_eq!(*sent.lock(), vec![Command::MeshLeave]);
        sent.lock().clear();

        // Pair with one peer as ring holder.
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_holder: true,
            nodes: vec![node("pi", "Living Room Pi", true)],
            ..MeshSnapshot::default()
        })));
        assert_eq!(lib.nodes().unwrap().len(), 1);
        assert_eq!(state.read().mesh.nodes.len(), 1);

        // MeshRotateKey forwards to the service; the rotated snapshot clears old rows.
        w.mesh_command(Command::MeshRotateKey);
        assert_eq!(*sent.lock(), vec![Command::MeshRotateKey]);
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_holder: true,
            nodes: Vec::new(),
            ..MeshSnapshot::default()
        })));
        assert!(lib.nodes().unwrap().is_empty(), "rotated ring drops old peers from DB");
        assert!(state.read().mesh.nodes.is_empty());

        // Re-add a peer, then MeshLeave clears DB rows even though paired becomes false.
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_holder: false,
            nodes: vec![node("pc", "Desktop", true)],
            ..MeshSnapshot::default()
        })));
        assert_eq!(lib.nodes().unwrap().len(), 1);

        // Non-holder cannot rotate key.
        sent.lock().clear();
        w.mesh_command(Command::MeshRotateKey);
        assert!(sent.lock().is_empty(), "non-holder must not forward MeshRotateKey");

        // MeshLeave while service link is absent must NOT wipe rows or view (prevents disk desync).
        let saved_link = w.mesh.link.take();
        w.mesh_command(Command::MeshLeave);
        assert!(sent.lock().is_empty());
        assert_eq!(lib.nodes().unwrap().len(), 1, "DB rows must stay intact when service is down");
        assert!(state.read().mesh.paired);
        w.mesh.link = saved_link;

        // Leave works for any paired device (Owner or Guest) once the service confirms `paired: false`.
        w.mesh_command(Command::MeshLeave);
        assert_eq!(*sent.lock(), vec![Command::MeshLeave]);
        // Before service confirms disk wipe, rows remain intact (if disk wipe fails, state stays consistent).
        assert_eq!(lib.nodes().unwrap().len(), 1);
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: false,
            ring_holder: false,
            nodes: Vec::new(),
            ..MeshSnapshot::default()
        })));
        assert!(lib.nodes().unwrap().is_empty(), "confirmed leave must clear persisted peer rows");
        assert!(!state.read().mesh.paired);
        assert!(state.read().mesh.nodes.is_empty());
    }

    #[test]
    fn ring_switch_resets_ring_state_cleans_orphans_and_sync_ring_key_gives_feedback() {
        let dir = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let state = Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default()));
        let (internal_tx, _internal_rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            state.clone(),
            Arc::new(|| {}),
            internal_tx,
        );
        let sent = Arc::new(parking_lot::Mutex::new(Vec::<Command>::new()));
        let sent_ref = sent.clone();
        w.mesh.link = Some(Arc::new(move |c| sent_ref.lock().push(c)));

        // Cold startup with orphan DB row + ring_loaded=true & paired=false cleans orphan row.
        lib.put_nodes(&[row("orphan", "Old Pi")]).unwrap();
        w.mesh.rows = lib.nodes().unwrap();
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: false,
            ring_loaded: true,
            ..Default::default()
        })));
        assert!(lib.nodes().unwrap().is_empty(), "orphan node rows must be cleared on authoritative unpaired snapshot");

        // Join Ring A awaiting ring key, with only an outdated 0.2.4 holder online -> update toast.
        let mut old_pc = node("old-pc", "Old PC", true);
        old_pc.view.holder = true;
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_tag: Some("ring-a".into()),
            ring_loaded: true,
            my_scope: MeshScope::Owner,
            awaiting_ring_key: true,
            outdated_holders: vec!["Old PC".into()],
            nodes: vec![old_pc],
            ..Default::default()
        })));
        assert_eq!(state.read().mesh.outdated_holders, vec!["Old PC"]);
        assert!(state.read().mesh.online_holders.is_empty());
        w.mesh_command(Command::MeshSyncRingKey);
        assert!(!state.read().mesh.ring_key_sync_busy);
        assert!(state.read().toasts.iter().any(|t| t.text.contains("Old PC")));

        // Modern holder comes online -> MeshSyncRingKey marks busy and toasts request.
        let mut new_pc = node("new-pc", "New PC", true);
        new_pc.view.holder = true;
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_tag: Some("ring-a".into()),
            ring_loaded: true,
            my_scope: MeshScope::Owner,
            awaiting_ring_key: true,
            online_holders: vec!["New PC".into()],
            nodes: vec![new_pc.clone()],
            ..Default::default()
        })));
        w.mesh_command(Command::MeshSyncRingKey);
        assert!(state.read().mesh.ring_key_sync_busy);

        // Ring key arrives -> clears busy and shows success toast.
        let toasts_before = state.read().toasts.len();
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_tag: Some("ring-a".into()),
            ring_loaded: true,
            ring_holder: true,
            my_scope: MeshScope::Owner,
            awaiting_ring_key: false,
            online_holders: vec!["New PC".into()],
            nodes: vec![new_pc],
            ..Default::default()
        })));
        assert!(!state.read().mesh.ring_key_sync_busy);
        assert!(state.read().toasts.len() > toasts_before);

        // Direct Ring A -> Ring B switch wipes Ring A's paused/rows and inserts Ring B's peer cleanly.
        w.mesh.paused.push("new-pc".into());
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_tag: Some("ring-b".into()),
            ring_loaded: true,
            ring_holder: true,
            my_scope: MeshScope::Owner,
            nodes: vec![node("ring-b-pi", "New Pi", true)],
            ..Default::default()
        })));
        assert!(w.mesh.paused.is_empty(), "direct ring switch must clear previous ring's paused state");
        let db_ids: Vec<String> = lib.nodes().unwrap().into_iter().map(|r| r.id).collect();
        assert_eq!(db_ids, vec!["ring-b-pi"]);
    }

    #[test]
    fn newer_remote_peer_pins_and_unpins_overwrite_stale_local_settings() {
        use crate::{NullPlayback, RuntimeConfig};
        use nikgob_library::Library;
        use nikgob_view::{Prefs, ViewState};
        use parking_lot::RwLock;

        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.toml");
        let lib = Library::open_in_memory().unwrap();
        let pl = lib.create_playlist("Pinned").unwrap().id;
        let state = Arc::new(RwLock::new(ViewState::default()));
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new(
            RuntimeConfig {
                library: lib,
                library_dir: dir.path().to_path_buf(),
                prefs: Prefs::default(),
                prefs_path: None,
                settings_path: Some(settings_path.clone()),
                import: None,
                streams: Vec::new(),
            },
            Box::new(NullPlayback),
            state.clone(),
            Arc::new(|| {}),
            tx,
        );

        // Seed local stale pin for peer "pi" at T1 = 100.
        w.mesh.profile_updated.insert("pi".into(), 100);
        set_pins(&mut w.mesh.settings.pins, "pi", &MeshPins { liked: true, playlists: vec![pl] });
        let mut s = Settings::default();
        s.mesh.profile_updated.insert("pi".into(), 100);
        set_pins(&mut s.mesh.pins, "pi", &MeshPins { liked: true, playlists: vec![pl] });
        s.save(&settings_path).unwrap();

        // Remote peer unpins everything at T2 = 200 > T1.
        let mut pi = node("pi", "Pi", true);
        pi.view.profile = MeshProfile::Favorites { cap_bytes: 16 << 30 };
        pi.view.profile_updated_ms = 200;
        pi.view.pins = MeshPins::default();
        w.mesh_command(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_tag: Some("ring-a".into()),
            ring_loaded: true,
            ring_holder: true,
            my_scope: MeshScope::Owner,
            nodes: vec![pi],
            ..Default::default()
        })));

        let view_pins = state.read().mesh.node("pi").unwrap().pins.clone();
        assert_eq!(view_pins, MeshPins::default(), "remote unpin must propagate to view state");
        let saved = Settings::load(&settings_path).unwrap();
        assert_eq!(
            pins_view(saved.mesh.pins.iter().find(|p| p.node == "pi")),
            MeshPins::default(),
            "remote unpin must persist to settings.toml"
        );
        assert_eq!(saved.mesh.profile_updated.get("pi").copied(), Some(200));
    }
}
