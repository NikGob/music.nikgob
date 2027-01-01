//! Playing on another device (like Spotify Connect), as the loop keeps it.
//!
//! The window's target is this device's zone or another device's. While it
//! is another's, the player's commands go there ([`Worker::user_command`]),
//! the view's player and queue mirror that zone (its event stream, through
//! the mesh service: [`ConnectReport::State`]), and this zone is parked:
//! paused, its queue kept, shown as [`nikgob_view::ParkedView`]. The link's
//! state comes from the service too: buffering after 1.5 s without a word,
//! «Нет связи» after 3 s, and back by itself.
//!
//! Each target is a session with a generation of its own: what is sent for
//! a session (forwarded commands, a pause) carries it, and the service
//! drops work of a session that has ended; reports of an ended session are
//! ignored here. Transfers, attaches, detaches, undos and «Продолжить
//! здесь» go one at a time: one asked while another runs waits for it.
//!
//! The one rule: nothing here starts sound by itself to make up for
//! something. When it is not known what happened, things stay paused and
//! the owner acts.
//!
//! A transfer is done by the service with the API's snapshot and load
//! ([`ConnectJob::Move`]); the loop answers those two requests itself
//! ([`Worker::zone_snapshot`], [`Worker::zone_load`]). A zone given tracks
//! it has no file of fetches each from the device that sent them into a
//! cache of its own ([`ConnectJob::Pull`]), waiting for it as for a stream.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nikgob_core::i18n::activity::fmt_library_only_in;
use nikgob_core::i18n::activity_in;
use nikgob_core::model::{Codec, EventContext, EventOrigin, Source, SourceId, SourceKind, TrackId};
use nikgob_view::{
    ApiReply, Command, ConnectFail, ConnectJob, ConnectReport, MeshKind, ParkedView, RadioTitle, RemoteCommand, RemoteHow, RemoteLink, RemoteTarget, Repeat, Status,
    ToastKind, ZoneEntry, ZoneLoaded, ZoneRepeat, ZoneSnapshot, ZoneState, ZoneStatus, ZoneTrack,
};

use crate::Worker;
use crate::queue::{self, Entry};

/// How long «Отменить» of a transfer onto a playing device works (its
/// snackbar stays 8 s).
const UNDO_FOR: Duration = Duration::from_secs(9);
/// «Продолжить здесь» after a lost link starts this much before where the
/// remote was.
const CONTINUE_BACK: Duration = Duration::from_millis(1500);
/// The best-effort pause of a remote left by «Продолжить здесь» is dropped
/// when it has not got there in this long.
const PAUSE_FOR: Duration = Duration::from_secs(5);
/// After a volume set here, the remote's reports of its volume (perhaps
/// sent before it heard of the set) are not shown for this long.
const VOLUME_HOLD: Duration = Duration::from_millis(800);
/// Target changes waiting for the one that runs.
const WAITING_MAX: usize = 16;
/// Longest a single target change may hold `busy` before a subsequent command
/// treats it as stalled and clears it (exceeds snapshot + pause + load waits).
const BUSY_TIMEOUT: Duration = Duration::from_secs(30);
/// Files of the next tracks fetched ahead.
const PULL_AHEAD: usize = 2;
/// Maximum library track ids forwarded in a single remote `PlayTracks` payload
/// so 50k+ libraries stay well below the remote API's JSON body limit.
const REMOTE_LIBRARY_TRACKS_MAX: usize = 20_000;

/// Where the loop hands the network part to the mesh service; false when
/// the job could not be taken.
pub(crate) type ConnectLink = Arc<dyn Fn(ConnectJob) -> bool + Send + Sync>;

struct Target {
    node: String,
    name: String,
    kind: MeshKind,
    link: RemoteLink,
    how: RemoteHow,
}

/// The target's last state and when it was (this device's clock).
struct Mirror {
    state: ZoneState,
    at: Instant,
}

/// What runs now of the target changes.
enum Doing {
    /// A transfer from `from` (None: this device) to `to` (None: here).
    Move { from: Option<String> },
    /// The undo of a transfer; the target before it (None: this device).
    Undo { before: Option<String> },
    /// «Продолжить здесь».
    Here,
}

/// A target change sent to the service, waiting for its report.
struct Busy {
    seq: u64,
    /// The session it was asked in.
    sess: u64,
    doing: Doing,
    /// The API's request waiting for its end.
    reply: Option<ApiReply>,
    /// When the job was dispatched (for stalled-job recovery).
    started: Instant,
}

/// «Отменить» of a transfer onto a device that was playing.
struct Undo {
    /// The session it was raised for: another target since, no undo.
    sess: u64,
    node: String,
    previous: ZoneSnapshot,
    until: Instant,
    /// The target before the transfer (None: this device).
    before: Option<String>,
}

/// What the loop keeps of playing elsewhere.
#[derive(Default)]
pub(crate) struct ConnectKeep {
    pub(crate) link: Option<ConnectLink>,
    /// The target session's generation.
    sess: u64,
    target: Option<Target>,
    mirror: Option<Mirror>,
    /// The target's whole transferable state, as last fetched.
    full: Option<ZoneSnapshot>,
    /// The rows of the mirrored tracks (this library's), and the ids they
    /// were made for.
    rows: HashMap<TrackId, nikgob_view::TrackRow>,
    row_ids: Vec<TrackId>,
    /// The track whose lyrics and info the mirror shows.
    shown: Option<TrackId>,
    /// Where the display stopped while the link is not live.
    frozen: Option<Duration>,
    /// True after a link drop (`Reconnecting`/`Lost`) until a fresh `ZoneState`
    /// arrives; prevents `Link::Live` from unfreezing stale `Playing`.
    mirror_stale: bool,
    seq: u64,
    busy: Option<Busy>,
    /// Target changes asked while one runs, in order.
    waiting: VecDeque<Command>,
    undo: Option<Undo>,
    lost_toast: Option<u64>,
    volume_hold: Option<Instant>,
    /// The device files are fetched from: the last one that loaded or drove
    /// this zone.
    pull_from: Option<String>,
    /// The zone's loads, counted: a file asked for an earlier one is not
    /// this one's.
    load_gen: u64,
    /// Files another device sent for tracks this library has no file of.
    files: HashMap<TrackId, PathBuf>,
    pulling: HashSet<TrackId>,
    /// Tracks whose file could not be had (until the next load or peer reconnect).
    unpullable: HashSet<TrackId>,
    /// Per-track peers whose on-demand pull already failed in this load.
    failed_peers: HashMap<TrackId, HashSet<String>>,
}

impl ConnectKeep {
    /// The window shows another device's zone.
    pub(crate) fn remote(&self) -> bool {
        self.target.is_some()
    }

    /// True if a pulled file for `track` is currently present on disk.
    pub(crate) fn has_file(&self, track: TrackId) -> bool {
        self.files.get(&track).is_some_and(|p| p.is_file())
    }
}

/// The places of `s` as the queue keeps them.
fn queue_snapshot(s: &ZoneSnapshot) -> queue::Snapshot {
    queue::Snapshot {
        items: s.tracks.clone(),
        original: s.original.clone(),
        pos: s.index.filter(|&i| i < s.tracks.len()),
        shuffle: s.shuffle,
        repeat: match s.repeat {
            ZoneRepeat::Off => 0,
            ZoneRepeat::All => 1,
            ZoneRepeat::One => 2,
        },
        context: s.context.clone(),
        origin: s.origin.clone(),
        kind: s.kind,
    }
}

fn ms(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// The answer of the API's transfer: done, or why not.
fn answer(reply: Option<ApiReply>, result: Result<(), String>) {
    let Some(r) = reply else { return };
    r.send(Ok(match result {
        Ok(()) => serde_json::json!({ "done": true }),
        Err(message) => serde_json::json!({ "done": false, "message": message }),
    }));
}

impl Worker {
    /// Hands `job` to the mesh service; false when there is none (or it
    /// could not take it).
    fn connect_send(&self, job: ConnectJob) -> bool {
        match self.connect.link.clone() {
            Some(f) => f(job),
            None => false,
        }
    }

    /// Background/system commands that should not wake a cold `--autostart`
    /// session out of its lightweight tray-only state.
    fn is_passive_autostart_command(c: &Command) -> bool {
        matches!(
            c,
            Command::WindowState { .. }
                | Command::SetNetworkOnline(_)
                | Command::SetNetworkMetered(_)
                | Command::ApiStatus { .. }
                | Command::ApiTokensUsed(_)
                | Command::MeshUpdate(_)
                | Command::MeshSyncReport { .. }
                | Command::MeshPicturesSynced
                | Command::MeshForgetFailed { .. }
                | Command::ReplicaCopiesChanged
                | Command::ReplicaFileKept
                | Command::ReplicaRechecked { .. }
                | Command::ConnectReport(_)
        )
    }

    /// A command of the window or the API: while the target is another
    /// device, the player's commands go there.
    pub(crate) fn user_command(&mut self, c: Command) {
        if self.autostart_deferred && !Self::is_passive_autostart_command(&c) {
            let load_library = !matches!(c, Command::LoadLibrary);
            let load_home = !matches!(c, Command::LoadHome);
            self.wake_from_autostart_with(load_library, load_home);
        }
        if let Some(c) = self.connect_intercept(c) {
            self.command(c);
        }
    }

    /// `c` to run here, or None when it went to the target (or cannot be
    /// done there).
    fn connect_intercept(&mut self, c: Command) -> Option<Command> {
        let Some((node, name)) = self.connect.target.as_ref().map(|t| (t.node.clone(), t.name.clone())) else {
            return Some(c);
        };
        if let Command::PlayLibraryTracks { start, sort, filter, shuffle } = c {
            let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;
            let mut ids: Vec<TrackId> = match filter.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
                Some(q) => self
                    .log_err(nikgob_core::i18n::LibOp::TrackFilter.label_in(self.locale()), self.lib.search(q, 10_000))
                    .map(|r| r.tracks)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|t| t.is_downloaded() || !only_local)
                    .map(|t| t.id)
                    .collect(),
                None => {
                    let key = match sort {
                        nikgob_view::TrackSort::Artist => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Artist),
                        nikgob_view::TrackSort::Title => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Title),
                        nikgob_view::TrackSort::Album => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Album),
                        nikgob_view::TrackSort::Added => nikgob_library::Sort::desc(nikgob_library::TrackSortKey::Added),
                        nikgob_view::TrackSort::Duration => nikgob_library::Sort::asc(nikgob_library::TrackSortKey::Duration),
                    };
                    self.log_err(
                        nikgob_core::i18n::LibOp::Tracks.label_in(self.locale()),
                        self.lib.track_ids_filtered(key, crate::track_filter(only_local)),
                    )
                    .unwrap_or_default()
                }
            };
            if ids.is_empty() {
                if self.effective_offline() {
                    self.toast_err(nikgob_core::i18n::mobile_in(self.locale()).offline_cannot_play_toast, None);
                } else {
                    self.toast_nothing_to_play();
                }
                return None;
            }
            let mut start_idx = start.and_then(|s| ids.iter().position(|&id| id == s));
            if ids.len() > REMOTE_LIBRARY_TRACKS_MAX {
                let center = start_idx.unwrap_or(0);
                let half = REMOTE_LIBRARY_TRACKS_MAX / 2;
                let begin = center.saturating_sub(half).min(ids.len() - REMOTE_LIBRARY_TRACKS_MAX);
                ids = ids[begin..begin + REMOTE_LIBRARY_TRACKS_MAX].to_vec();
                start_idx = start_idx.map(|i| i - begin);
            }
            let origin = nikgob_view::QueueOrigin::Library;
            let context = origin.legacy_text().unwrap_or_default();
            let play = match start_idx {
                Some(idx) => RemoteCommand::PlayTracks {
                    tracks: ids,
                    start: idx,
                    context,
                    origin: Some(origin),
                },
                None => RemoteCommand::PlayAll {
                    tracks: ids,
                    context,
                    origin: Some(origin),
                },
            };
            let mut commands = Vec::with_capacity(2);
            if shuffle {
                commands.push(RemoteCommand::Shuffle { on: true });
            }
            commands.push(play);
            let sess = self.connect.sess;
            if !self.connect_send(ConnectJob::Run { sess, node, commands }) {
                log::warn!("connect: a command for the target dropped: no mesh service");
            }
            return None;
        }
        if let Some(rc) = RemoteCommand::of(&c) {
            self.connect_optimistic(&rc);
            let sess = self.connect.sess;
            if !self.connect_send(ConnectJob::Run { sess, node, commands: vec![rc] }) {
                log::warn!("connect: a command for the target dropped: no mesh service");
            }
            return None;
        }
        if nikgob_view::starts_service_music(&c) {
            self.toast_info(fmt_library_only_in(self.locale(), &name), None);
            return None;
        }
        Some(c)
    }

    /// Maximum allowed player volume under the active volume boost preference (`1.0`..=`2.0`).
    pub(crate) fn volume_cap(&self) -> f32 {
        self.state.read().prefs.volume_boost.max_volume()
    }

    /// The volume and the mute show at once (the wheel), before the target
    /// says them.
    fn connect_optimistic(&mut self, rc: &RemoteCommand) {
        let (now, muted) = {
            let st = self.state.read();
            (st.player.volume, st.player.muted)
        };
        let (volume, muted) = match rc {
            RemoteCommand::SetVolume { volume } => {
                let max_vol = self.volume_cap();
                let v = if volume.is_finite() { volume.clamp(0.0, max_vol) } else { 0.0 };
                (v, false)
            }
            RemoteCommand::ToggleMute => (now, !muted),
            _ => return,
        };
        self.connect.volume_hold = Some(Instant::now() + VOLUME_HOLD);
        self.publish(move |s| {
            s.player.volume = volume;
            s.player.muted = muted;
            if let Some(t) = s.target.as_mut() {
                t.volume = volume;
                t.muted = muted;
            }
        });
    }

    pub(crate) fn connect_command(&mut self, c: Command) {
        match c {
            c @ (Command::OutputTransfer { .. }
            | Command::OutputAttach { .. }
            | Command::OutputPull { .. }
            | Command::OutputDetach
            | Command::OutputContinueHere
            | Command::OutputUndoTransfer
            | Command::ApiTransfer { .. }) => {
                self.connect_clear_stale_busy();
                if self.connect.busy.is_none() {
                    self.connect_op(c);
                } else if self.connect.waiting.len() < WAITING_MAX {
                    self.connect.waiting.push_back(c);
                } else {
                    log::warn!("connect: too many target changes waiting, one dropped");
                    if let Command::ApiTransfer { reply, .. } = c {
                        answer(Some(reply), Err(activity_in(self.locale()).too_many_moves.to_owned()));
                    }
                }
            }
            Command::ApiSnapshot { reply } => {
                let s = self.zone_snapshot();
                reply.send(serde_json::to_value(s).map_err(|e| e.to_string()));
            }
            Command::ApiLoad { snapshot, from, reply } => {
                let previous = self.zone_load(*snapshot, from);
                reply.send(Ok(serde_json::json!({ "previous": previous })));
            }
            Command::ConnectRun { from, commands } => {
                if from.is_some() {
                    self.connect.pull_from = from;
                }
                // Run here as they are, never passed on again.
                for c in commands {
                    self.command(c);
                }
            }
            Command::ConnectReport(r) => self.connect_report(*r),
            other => log::warn!("connect: not a command of playing elsewhere {other:?}"),
        }
    }

    /// A target change, with none running.
    fn connect_op(&mut self, c: Command) {
        match c {
            Command::OutputTransfer { node_id } => self.connect_transfer(node_id, None),
            Command::OutputAttach { node_id } => {
                let _ = self.connect_attach(node_id);
            }
            Command::OutputPull { node_id } => self.connect_pull_node(node_id),
            Command::OutputDetach => self.connect_detach(),
            Command::OutputContinueHere => self.connect_continue_here(),
            Command::OutputUndoTransfer => self.connect_undo(),
            Command::ApiTransfer { node_id, attach: false, reply } => self.connect_transfer(node_id, Some(reply)),
            Command::ApiTransfer { node_id: Some(node), attach: true, reply } => answer(Some(reply), self.connect_attach(node)),
            Command::ApiTransfer { node_id: None, attach: true, reply } => {
                self.connect_detach();
                answer(Some(reply), Ok(()));
            }
            other => log::warn!("connect: not a target change {other:?}"),
        }
    }

    /// Clears a stalled `busy` slot if the mesh never delivered a report within
    /// [`BUSY_TIMEOUT`], so subsequent attach/detach/transfer actions cannot wedge.
    fn connect_clear_stale_busy(&mut self) {
        if self.connect.busy.as_ref().is_some_and(|b| b.started.elapsed() >= BUSY_TIMEOUT)
            && let Some(b) = self.connect.busy.take()
        {
            log::warn!("connect: target change {} stalled past {} s, clearing busy", b.seq, BUSY_TIMEOUT.as_secs());
            answer(b.reply, Err(activity_in(self.locale()).move_back_failed.to_owned()));
            self.connect_next();
        }
    }

    /// The next target change waiting, now that none runs.
    fn connect_next(&mut self) {
        while self.connect.busy.is_none() {
            let Some(c) = self.connect.waiting.pop_front() else { break };
            self.connect_op(c);
        }
    }

    /// A paired device's name, kind and whether it is online.
    fn node_view(&self, id: &str) -> Option<(String, MeshKind, bool)> {
        let st = self.state.read();
        st.mesh.node(id).map(|n| (n.name.clone(), n.kind, n.online))
    }

    /// A new target session: what was sent for the one before is dropped.
    fn connect_session(&mut self, follow: Option<String>) {
        self.connect.sess += 1;
        let sess = self.connect.sess;
        if !self.connect_send(ConnectJob::Session { sess, follow }) {
            log::warn!("connect: no mesh service for the target's session");
        }
    }

    fn connect_transfer(&mut self, to: Option<String>, reply: Option<ApiReply>) {
        let from = self.connect.target.as_ref().map(|t| t.node.clone());
        match to {
            Some(node) => {
                // While attached as a remote to `node`, transferring to `node`
                // means moving THIS device's parked queue onto `node` (not a
                // no-op transfer from `node` to `node`).
                let attached_same = self.connect.target.as_ref().is_some_and(|t| t.node == node && t.how == RemoteHow::Attached);
                if from.as_deref() == Some(node.as_str()) && !attached_same {
                    answer(reply, Ok(()));
                    return;
                }
                let Some((name, _, online)) = self.node_view(&node) else {
                    answer(reply, Err(activity_in(self.locale()).no_such_device.to_owned()));
                    return;
                };
                if !online {
                    let m = format!("{name} {}", activity_in(self.locale()).offline);
                    self.toast_err(m.clone(), None);
                    answer(reply, Err(m));
                    return;
                }
                let move_from = if attached_same { None } else { from };
                // Nothing here to move: that device is the target as it is.
                if move_from.is_none() && self.queue.current().is_none() {
                    if attached_same {
                        answer(reply, Ok(()));
                    } else {
                        answer(reply, self.connect_attach(node));
                    }
                    return;
                }
                self.connect_move(move_from, Some(node), reply);
            }
            // Here already.
            None if from.is_none() => answer(reply, Ok(())),
            None => {
                let offline = from.as_deref().is_some_and(|n| self.node_view(n).is_none_or(|(_, _, online)| !online));
                if offline {
                    if let Some(reply) = reply {
                        let name = from.as_deref().and_then(|n| self.node_view(n)).map(|v| v.0).unwrap_or_default();
                        let m = format!("{name} {}", activity_in(self.locale()).offline);
                        self.toast_err(m.clone(), None);
                        answer(Some(reply), Err(m));
                    } else {
                        log::info!("connect: target is offline, detaching back to this device");
                        self.connect_detach();
                    }
                    return;
                }
                self.connect_move(from, None, reply);
            }
        }
    }

    /// `node`'s music here ([`Command::OutputPull`]): what it plays moves
    /// into this zone and goes on playing here. A pull asked twice (one
    /// waited while the first ran) finds this zone playing what came from
    /// that device already and leaves it so.
    fn connect_pull_node(&mut self, node: String) {
        let Some((name, _, online)) = self.node_view(&node) else {
            self.toast_err(activity_in(self.locale()).no_such_device, None);
            return;
        };
        if !online {
            let m = format!("{name} {}", activity_in(self.locale()).offline);
            self.toast_err(m, None);
            return;
        }
        if self.connect.target.is_none()
            && matches!(self.status, Status::Playing | Status::Buffering)
            && self.connect.pull_from.as_deref() == Some(node.as_str())
        {
            log::info!("connect: a pull of what plays here already, left as it is");
            return;
        }
        self.connect_move(Some(node), None, None);
    }

    fn connect_move(&mut self, from: Option<String>, to: Option<String>, reply: Option<ApiReply>) {
        self.connect.seq += 1;
        let (seq, sess) = (self.connect.seq, self.connect.sess);
        if !self.connect_send(ConnectJob::Move { seq, sess, from: from.clone(), to }) {
            let off = activity_in(self.locale()).mesh_off;
            self.toast_err(off, None);
            answer(reply, Err(off.to_owned()));
            return;
        }
        self.connect.busy = Some(Busy { seq, sess, doing: Doing::Move { from }, reply, started: Instant::now() });
    }

    /// `node` becomes the target as it is (nothing moves); why not.
    fn connect_attach(&mut self, node: String) -> Result<(), String> {
        if self.connect.target.as_ref().is_some_and(|t| t.node == node) {
            return Ok(());
        }
        let Some((name, kind, online)) = self.node_view(&node) else { return Err(activity_in(self.locale()).no_such_device.to_owned()) };
        if !online {
            let m = format!("{name} {}", activity_in(self.locale()).offline);
            self.toast_err(m.clone(), None);
            return Err(m);
        }
        log::info!("connect: attached remote to {name}");
        self.connect_target(node, name, kind, RemoteHow::Attached);
        Ok(())
    }

    /// What this zone holds now, for the parked view.
    fn parked_now(&mut self) -> ParkedView {
        let shown = self.playing.or_else(|| self.resume_at.and(self.queue.current()));
        let row = shown.and_then(|e| self.lib.get_track_row(e.track).ok().flatten());
        let loc = self.locale();
        let current = row.map(|r| self.res.track_in(&r, loc));
        ParkedView { current, position: self.position_now() }
    }

    /// While the window drives another device: this zone into the parked
    /// view (the player shows the remote's).
    pub(crate) fn publish_parked(&mut self) {
        let parked = self.parked_now();
        if self.state.read().parked.as_ref() == Some(&parked) {
            return;
        }
        self.publish(move |s| s.parked = Some(parked));
    }

    /// `node` becomes the target (a new session): this zone parks
    /// (paused), the window follows that device's zone.
    fn connect_target(&mut self, node: String, name: String, kind: MeshKind, how: RemoteHow) {
        let first = self.connect.target.is_none();
        if first && matches!(self.status, Status::Playing | Status::Buffering) {
            self.pause();
        }
        let parked = first.then(|| self.parked_now());
        self.connect.target = Some(Target { node: node.clone(), name: name.clone(), kind, link: RemoteLink::Live, how });
        self.connect.mirror = None;
        self.connect.full = None;
        self.connect.rows.clear();
        self.connect.row_ids.clear();
        self.connect.shown = None;
        self.connect.frozen = None;
        self.connect.mirror_stale = false;
        self.connect.undo = None;
        self.connect_drop_lost_toast();
        let follow = node.clone();
        self.publish(move |s| {
            let (volume, muted) = (s.player.volume, s.player.muted);
            s.target = Some(RemoteTarget { node_id: node, name, kind, link: RemoteLink::Live, volume, muted, how });
            if let Some(p) = parked {
                s.parked = Some(p);
            }
            // Until its first state: buffering where it is.
            s.player.position = s.player.position_now();
            s.player.at = Instant::now();
            s.player.status = Status::Buffering;
            s.player.rate = 0.0;
        });
        self.connect_session(Some(follow));
    }

    fn connect_detach(&mut self) {
        let Some(name) = self.connect.target.as_ref().map(|t| t.name.clone()) else {
            return;
        };
        log::info!("connect: detached remote from {name}");
        self.connect_leave();
        self.connect_show_local();
    }

    /// The target is this device again (a new session; the mirror
    /// forgotten; the view's player is put back by
    /// [`Self::connect_show_local`] or a load).
    fn connect_leave(&mut self) {
        self.connect.target = None;
        self.connect.mirror = None;
        self.connect.full = None;
        self.connect.rows.clear();
        self.connect.row_ids.clear();
        self.connect.shown = None;
        self.connect.frozen = None;
        self.connect.mirror_stale = false;
        self.connect.volume_hold = None;
        self.connect.undo = None;
        self.connect_session(None);
        let lost = self.connect.lost_toast.take();
        self.publish(move |s| {
            s.target = None;
            s.parked = None;
            if let Some(id) = lost {
                s.toasts.retain(|t| t.id != id);
            }
        });
    }

    /// This zone back in the view: its track (lyrics and info), queue,
    /// volume, duck and timer.
    fn connect_show_local(&mut self) {
        self.publish_now_playing();
        self.publish_volume();
        let duck = self.duck.view();
        self.publish(move |s| s.player.duck = duck);
        self.sleep_publish();
    }

    /// The device driven is no longer one of the owner's (forgotten,
    /// revoked, gone from the ring): the window is this device's again,
    /// its zone as it was (paused).
    pub(crate) fn connect_check_target(&mut self) {
        let Some(node) = self.connect.target.as_ref().map(|t| t.node.clone()) else { return };
        if self.state.read().mesh.node(&node).is_some() {
            return;
        }
        log::info!("connect: the device driven is no longer paired: back to this one");
        self.connect_leave();
        self.connect_show_local();
    }

    /// «Продолжить здесь»: the target's music plays here, from the state
    /// last known of it (a little before, after a lost link), only what
    /// this device can play. The target's session ends first (what was
    /// sent there and not done is dropped); the remote gets a pause if it
    /// still hears within a few seconds. With this device the target, its
    /// own paused zone goes on.
    fn connect_continue_here(&mut self) {
        let Some((node, live)) = self.connect.target.as_ref().map(|t| (t.node.clone(), t.link == RemoteLink::Live)) else {
            if self.status == Status::Paused {
                self.resume();
            }
            return;
        };
        let shown = self.state.read().player.position_now();
        let at = ms(if live { shown } else { shown.saturating_sub(CONTINUE_BACK) });
        let mirrored = self.connect.mirror.as_ref().map(|m| m.state.current.as_ref().map(|c| c.id));
        let snapshot = match (&self.connect.full, &self.connect.mirror) {
            (Some(f), Some(_)) if f.current().is_some() && Some(f.current()) == mirrored => Some(f.clone()),
            (_, Some(m)) => Some(m.state.snapshot(at)),
            (Some(f), None) => Some(f.clone()),
            (None, None) => None,
        }
        .map(|s| ZoneSnapshot {
            position_ms: at,
            paused: false,
            // The remote may not answer: only files of this library.
            files: Vec::new(),
            ..s
        });
        self.connect_leave();
        self.connect_show_local();
        let sess = self.connect.sess;
        if let Some(snapshot) = snapshot.filter(|s| s.index.is_some()) {
            self.connect.seq += 1;
            let seq = self.connect.seq;
            if self.connect_send(ConnectJob::Here { seq, sess, snapshot: Box::new(snapshot) }) {
                self.connect.busy = Some(Busy { seq, sess, doing: Doing::Here, reply: None, started: Instant::now() });
            }
        }
        self.connect_send(ConnectJob::Pause { sess, node, until: Instant::now() + PAUSE_FOR });
    }

    /// «Отменить» of a transfer: the device's music before it comes back
    /// (it was playing: that is the point), and the target before it; only
    /// while the target is still the one the transfer made.
    fn connect_undo(&mut self) {
        let Some(u) = self.connect.undo.take() else { return };
        if Instant::now() > u.until || u.sess != self.connect.sess {
            log::info!("connect: the undo came too late (or the target changed)");
            return;
        }
        self.connect.seq += 1;
        let seq = self.connect.seq;
        if self.connect_send(ConnectJob::Undo { seq, sess: u.sess, node: u.node, snapshot: Box::new(u.previous) }) {
            self.connect.busy = Some(Busy { seq, sess: u.sess, doing: Doing::Undo { before: u.before }, reply: None, started: Instant::now() });
        }
    }

    fn connect_report(&mut self, r: ConnectReport) {
        match r {
            ConnectReport::State { sess, node, state, at } => {
                if sess == self.connect.sess {
                    self.connect_state(&node, *state, at);
                }
            }
            ConnectReport::Link { sess, node, link } => {
                if sess == self.connect.sess {
                    self.connect_link(&node, link);
                }
            }
            ConnectReport::Snapshot { sess, node, snapshot } => {
                if sess == self.connect.sess && self.connect.target.as_ref().is_some_and(|t| t.node == node) {
                    self.connect.full = Some(*snapshot);
                }
            }
            ConnectReport::Moved { seq, to, result } => self.connect_moved(seq, to, result),
            ConnectReport::Undone { seq, result, .. } => self.connect_undone(seq, result),
            ConnectReport::Here { seq, result } => self.connect_here_done(seq, result),
            ConnectReport::Pulled { track, from, load, result } => self.connect_pulled(track, &from, load, result),
            ConnectReport::RunFailed { node, why, .. } => {
                let short: String = node.chars().take(10).collect();
                log::info!("connect: commands for {short}… did not get there: {why}");
            }
        }
    }

    /// The busy change `seq`, when it is that one.
    fn connect_done(&mut self, seq: u64) -> Option<Busy> {
        self.connect.busy.take_if(|b| b.seq == seq)
    }

    fn connect_moved(&mut self, seq: u64, to: Option<String>, result: Result<ZoneLoaded, ConnectFail>) {
        let Some(b) = self.connect_done(seq) else { return };
        let from = match b.doing {
            Doing::Move { from } => from,
            _ => None,
        };
        let same = b.sess == self.connect.sess;
        let name = to.as_deref().and_then(|n| self.node_view(n)).map(|v| v.0).unwrap_or_default();
        let loc = self.locale();
        let s = activity_in(loc);
        let failed = match &to {
            Some(_) => format!("{} {name}", s.move_failed),
            None => s.move_back_failed.to_owned(),
        };
        let outcome = match result {
            Ok(_) if !same => {
                log::info!("connect: a transfer ended after the target changed: left as it is");
                Ok(())
            }
            Ok(loaded) => {
                match to {
                    Some(node) => self.connect_moved_to(node, from, loaded),
                    // The load here made this device the target already.
                    None => {
                        if self.connect.target.is_some() {
                            self.connect_leave();
                            self.connect_show_local();
                        }
                    }
                }
                Ok(())
            }
            Err(ConnectFail::Stale) => Err(s.device_changed.to_owned()),
            Err(ConnectFail::NothingDone(why)) => {
                log::warn!("connect: {failed}: {why}");
                self.toast_err(failed.clone(), None);
                Err(failed)
            }
            Err(ConnectFail::NotLoaded(why)) => {
                // The source is paused and stays so: the owner chooses.
                log::warn!("connect: {failed}: {why}");
                self.connect_toast_long(ToastKind::Error, failed.clone(), Some((s.continue_here.to_owned(), Command::OutputContinueHere)));
                Err(failed)
            }
        };
        answer(b.reply, outcome);
        self.connect_next();
    }

    /// `node` took the music: it is the target; onto a device that was
    /// playing, its music can come back for a while.
    fn connect_moved_to(&mut self, node: String, from: Option<String>, loaded: ZoneLoaded) {
        let Some((name, kind, _)) = self.node_view(&node) else { return };
        // What moved stops here (the service paused it; a play since too).
        if from.is_none() && matches!(self.status, Status::Playing | Status::Buffering) {
            self.pause();
        }
        self.connect_target(node.clone(), name.clone(), kind, RemoteHow::Transferred);
        if let Some(previous) = loaded.previous.filter(|prev| prev.index.is_some()) {
            self.connect.undo = Some(Undo { sess: self.connect.sess, node, previous, until: Instant::now() + UNDO_FOR, before: from });
            let undo = self.undo_action(Command::OutputUndoTransfer);
            self.connect_toast_long(ToastKind::Info, format!("{} {name}", activity_in(self.locale()).queue_moved), Some(undo));
        }
    }

    fn connect_undone(&mut self, seq: u64, result: Result<ZoneLoaded, ConnectFail>) {
        let Some(b) = self.connect_done(seq) else { return };
        let before = match b.doing {
            Doing::Undo { before } => before,
            _ => None,
        };
        if b.sess == self.connect.sess {
            match result {
                Ok(_) => match before.and_then(|n| self.node_view(&n).map(|(name, kind, _)| (n, name, kind))) {
                    // The target before, as it is (paused by the transfer).
                    Some((n, name, kind)) => self.connect_target(n, name, kind, RemoteHow::Transferred),
                    None => self.connect_detach(),
                },
                Err(ConnectFail::Stale) => {}
                Err(ConnectFail::NothingDone(why) | ConnectFail::NotLoaded(why)) => {
                    log::warn!("connect: the undo failed: {why}");
                    self.toast_err(activity_in(self.locale()).undo_failed, None);
                }
            }
        }
        self.connect_next();
    }

    fn connect_here_done(&mut self, seq: u64, result: Result<ZoneLoaded, ConnectFail>) {
        if self.connect_done(seq).is_none() {
            return;
        }
        match result {
            Ok(loaded) => {
                if !loaded.skipped.is_empty() {
                    let ids: Vec<String> = loaded.skipped.iter().map(ToString::to_string).collect();
                    log::info!("connect: not here, left out: {}", ids.join(", "));
                }
            }
            Err(ConnectFail::Stale) => {}
            Err(ConnectFail::NothingDone(why) | ConnectFail::NotLoaded(why)) => {
                log::warn!("connect: «Продолжить здесь» failed: {why}");
                let text = format!("{}: {why}", activity_in(self.locale()).continue_here_failed);
                self.toast_err(text, None);
            }
        }
        self.connect_next();
    }

    /// A toast that stays 8 s; its id.
    fn connect_toast_long(&mut self, kind: ToastKind, text: String, action: Option<(String, Command)>) -> u64 {
        self.push_toast(kind, text, action, None, true)
    }

    fn connect_drop_lost_toast(&mut self) {
        if let Some(id) = self.connect.lost_toast.take() {
            self.publish(move |s| s.toasts.retain(|t| t.id != id));
        }
    }

    /// The target's state: into the view's player and queue (its tracks as
    /// this library has them).
    fn connect_state(&mut self, node: &str, state: ZoneState, at: Instant) {
        let Some(t) = self.connect.target.as_mut().filter(|t| t.node == node) else { return };
        let was = t.link;
        t.link = RemoteLink::Live;
        self.connect.frozen = None;
        self.connect.mirror_stale = false;
        if was != RemoteLink::Live {
            self.connect_drop_lost_toast();
        }
        let ids = state.track_ids();
        if ids != self.connect.row_ids {
            let found = self.lib.get_track_rows(&ids).unwrap_or_default();
            let loc = self.locale();
            let mut rows = HashMap::new();
            for id in &ids {
                if let Some(r) = found.get(id)
                    && !rows.contains_key(id)
                {
                    rows.insert(*id, self.res.track_in(r, loc));
                }
            }
            self.connect.rows = rows;
            self.connect.row_ids = ids;
        }
        self.connect.mirror = Some(Mirror { state, at });
        self.connect_publish_mirror();
    }

    fn connect_link(&mut self, node: &str, link: RemoteLink) {
        let Some(t) = self.connect.target.as_mut().filter(|t| t.node == node) else { return };
        if t.link == link {
            return;
        }
        t.link = link;
        let name = t.name.clone();
        match link {
            RemoteLink::Live => {
                // Keep `frozen` and `mirror_stale` intact until a fresh
                // `ConnectReport::State` arrives so stale `Playing` is never resurrected.
                self.connect_drop_lost_toast();
            }
            RemoteLink::Reconnecting => {
                if self.connect.mirror.is_some() {
                    self.connect.mirror_stale = true;
                }
            }
            RemoteLink::Lost => {
                if self.connect.mirror.is_some() {
                    self.connect.mirror_stale = true;
                }
                if self.connect.lost_toast.is_none() {
                    let s = activity_in(self.locale());
                    let text = format!("{} {name}", s.no_link);
                    let id = self.connect_toast_long(ToastKind::Error, text, Some((s.continue_here.to_owned(), Command::OutputContinueHere)));
                    self.connect.lost_toast = Some(id);
                }
            }
        }
        if self.connect.mirror.is_some() {
            self.connect_publish_mirror();
        } else {
            self.publish(move |s| {
                if let Some(tv) = s.target.as_mut() {
                    tv.link = link;
                }
                match link {
                    RemoteLink::Lost => {
                        s.player.position = s.player.position_now();
                        s.player.at = Instant::now();
                        s.player.status = Status::Paused;
                        s.player.rate = 0.0;
                    }
                    RemoteLink::Reconnecting | RemoteLink::Live => {
                        s.player.status = Status::Buffering;
                        s.player.rate = 0.0;
                    }
                }
            });
        }
    }

    /// The mirror into the view: live, it runs from the state's clock;
    /// otherwise it stands where it got to (buffering, then paused).
    fn connect_publish_mirror(&mut self) {
        let (Some(m), Some(t)) = (self.connect.mirror.as_ref(), self.connect.target.as_ref()) else { return };
        let now = Instant::now();
        let st = &m.state;
        let rows = &self.connect.rows;
        let row_of = |z: &ZoneTrack| rows.get(&z.id).cloned().unwrap_or_else(|| z.row());
        let entry = |e: &ZoneEntry| nikgob_view::QueueEntry { entry: e.entry, track: row_of(&e.track), why: None };
        let current = st.current.as_ref().map(|z| row_of(z));
        let prev: Vec<nikgob_view::QueueEntry> = st.prev.iter().map(entry).collect();
        let next: Vec<nikgob_view::QueueEntry> = st.next.iter().map(entry).collect();
        let duration = st
            .duration_ms
            .or_else(|| st.current.as_ref().and_then(|z| z.duration_ms))
            .map(Duration::from_millis)
            .or_else(|| current.as_ref().and_then(|c| c.duration));
        let link = t.link;
        let clean_rate = if st.rate.is_finite() { st.rate.clamp(0.0, 4.0) } else { 0.0 };
        let anchor = Duration::from_millis(st.position_ms);
        let (status, position, at, rate) = if link == RemoteLink::Live && !self.connect.mirror_stale {
            (st.status.status(), anchor, m.at, clean_rate)
        } else {
            let ran = if st.status == ZoneStatus::Playing {
                now.saturating_duration_since(m.at).mul_f32(clean_rate)
            } else {
                Duration::ZERO
            };
            let advanced = anchor.saturating_add(ran);
            let stood = self.connect.frozen.unwrap_or_else(|| duration.map_or(advanced, |d| advanced.min(d)));
            let status = match link {
                RemoteLink::Lost => Status::Paused,
                RemoteLink::Reconnecting => Status::Buffering,
                RemoteLink::Live => match st.status {
                    ZoneStatus::Playing | ZoneStatus::Buffering => Status::Buffering,
                    ZoneStatus::Paused => Status::Paused,
                    ZoneStatus::Stopped => Status::Stopped,
                },
            };
            (status, stood, now, 0.0)
        };
        let speed = if st.speed.is_finite() && st.speed > 0.0 { st.speed.clamp(0.25, 4.0) } else { 1.0 };
        let (volume, muted) = (if st.volume.is_finite() { st.volume.clamp(0.0, 2.0) } else { 0.0 }, st.muted);
        let (shuffle, repeat): (bool, Repeat) = (st.shuffle, st.repeat.into());
        let origin = st.origin.clone().unwrap_or_else(|| nikgob_view::QueueOrigin::from_legacy(st.context.as_deref()));
        let page = st.page.as_deref().and_then(nikgob_view::page_route);
        let duck = st.duck;
        let loc = self.locale();
        let radio = st.radio.as_ref().map(|r| {
            nikgob_view::RadioView {
                title: r.kind.clone().unwrap_or_else(|| RadioTitle::from_legacy(&r.title)),
                extending: r.extending,
                autoplay: r.autoplay,
                ..Default::default()
            }
            .with_locale(loc)
        });
        let current_entry = st.current_entry;
        let current_id = current.as_ref().map(|c| c.id);
        let target = RemoteTarget { node_id: t.node.clone(), name: t.name.clone(), kind: t.kind, link, volume, muted, how: t.how };
        if link != RemoteLink::Live || self.connect.mirror_stale {
            self.connect.frozen = Some(position);
        }
        let hold = self.connect.volume_hold.is_some_and(|h| now < h);
        self.publish(move |s| {
            let p = &mut s.player;
            p.status = status;
            p.current = current.clone();
            p.position = position;
            p.at = at;
            p.rate = rate;
            p.speed = speed;
            p.duration = duration;
            if !hold {
                p.volume = volume;
                p.muted = muted;
            }
            p.shuffle = shuffle;
            p.repeat = repeat;
            p.set_context(origin, page, loc);
            p.audio_service = None;
            p.audio_quality = None;
            p.soloist = false;
            p.sleep = None;
            p.duck = duck;
            let mut target = target;
            if hold {
                target.volume = p.volume;
                target.muted = p.muted;
            }
            s.target = Some(target);
            let q = &mut s.queue;
            q.current = current;
            q.current_entry = current_entry;
            q.current_why = None;
            q.prev = prev;
            q.next = next;
            q.radio = radio;
        });
        if current_id != self.connect.shown {
            self.connect.shown = current_id;
            self.connect_show_track(current_id);
        }
    }

    /// The lyrics and the info of the target's track, when this library has
    /// it (none otherwise).
    fn connect_show_track(&mut self, track: Option<TrackId>) {
        let row = track.and_then(|t| self.lib.get_track_row(t).ok().flatten());
        match (track, row) {
            (Some(t), Some(row)) => {
                let src = self.lib.active_source(t).ok().flatten();
                let loc = self.locale();
                let info = self.res.info_in(Some(&row), src.as_ref(), loc);
                self.publish(move |s| s.info = info);
                self.track_details(t);
            }
            _ => self.publish(|s| {
                s.info = nikgob_view::TrackInfo::default();
                s.lyrics = nikgob_view::LyricsView::default();
            }),
        }
    }

    // ------------------------------------------------------------ this zone

    /// This zone as a snapshot to play elsewhere (`GET /v1/player/snapshot`;
    /// the API adds the tracks with a file of the library).
    pub(crate) fn zone_snapshot(&mut self) -> ZoneSnapshot {
        let q = self.queue.snapshot();
        let position = if self.queue.current().is_some() { self.position_now() } else { Duration::ZERO };
        let radio = self.radio_save().and_then(|r| serde_json::to_value(r).ok());
        let page = self.context_page_id().map(str::to_owned);
        let mut files: Vec<TrackId> = Vec::new();
        for t in &q.items {
            if self.connect.files.contains_key(t) && !files.contains(t) {
                files.push(*t);
            }
        }
        ZoneSnapshot {
            tracks: q.items,
            original: q.original,
            index: q.pos,
            position_ms: ms(position),
            paused: !matches!(self.status, Status::Playing | Status::Buffering),
            speed: self.speed as f32,
            shuffle: q.shuffle,
            repeat: match q.repeat {
                1 => ZoneRepeat::All,
                2 => ZoneRepeat::One,
                _ => ZoneRepeat::Off,
            },
            context: q.context,
            origin: q.origin,
            page,
            kind: q.kind,
            radio,
            autoplay_at: self.autoplay_save(),
            files,
        }
    }

    /// `POST /v1/player/load`: this zone's queue becomes `snap` (its tracks
    /// checked by the API), playing from its place unless it says paused;
    /// `from` is the device that sent it (files missing here come from
    /// it). What the zone held before, for an undo.
    pub(crate) fn zone_load(&mut self, snap: ZoneSnapshot, from: Option<String>) -> Option<ZoneSnapshot> {
        // The music plays here now: the window shows this device.
        let was_remote = self.connect.target.is_some();
        if was_remote {
            self.connect_leave();
        }
        let previous = (!self.queue.is_empty()).then(|| self.zone_snapshot());
        if from.is_some() {
            self.connect.pull_from = from;
        }
        // Files asked for the queue before are not this one's.
        self.connect.load_gen += 1;
        self.connect.pulling.clear();
        self.connect.unpullable.clear();
        self.connect.failed_peers.clear();
        self.user_switch(EventOrigin::Manual);
        self.playback.stop();
        self.playing = None;
        self.playing_source = None;
        self.failover = None;
        self.resume_at = None;
        self.queue.restore(&queue_snapshot(&snap));
        self.play_context = EventContext::Other;
        self.play_context_id = snap.page.clone();
        self.restored_page = None;
        self.autoplay_restore(&snap.autoplay_at);
        if let Some(radio) = snap.radio.clone().and_then(|v| serde_json::from_value::<crate::recs::RadioSave>(v).ok()) {
            self.radio_restore(radio);
        }
        if self.queue.repeat != Repeat::Off {
            self.autoplay_on_repeat_changed();
        }
        if self.queue.current().is_some() {
            let at = Duration::from_millis(snap.position_ms);
            self.resume_at = Some(at);
            self.position = at;
            self.position_at = Instant::now();
            self.status = Status::Paused;
            if snap.paused {
                self.publish_now_playing();
            } else {
                self.start_restored();
            }
        } else {
            self.status = Status::Stopped;
            self.position = Duration::ZERO;
            self.publish_now_playing();
        }
        if was_remote {
            self.publish_volume();
            let duck = self.duck.view();
            self.publish(move |s| s.player.duck = duck);
            self.sleep_publish();
        }
        self.connect_prefetch();
        log::info!("connect: a queue of {} tracks loaded here{}", snap.tracks.len(), if snap.paused { ", paused" } else { "" });
        previous
    }

    // ------------------------------------------------------------ files

    /// A file another device sent for `track` as a source to play; its id
    /// is the track's, so one that failed is skipped once tried. A file
    /// gone from the cache is forgotten (and fetched again when it plays).
    pub(crate) fn connect_source(&mut self, track: TrackId, skip: &[SourceId]) -> Option<Source> {
        let path = self.connect.files.get(&track)?.clone();
        let id = SourceId::from_uuid(*track.as_uuid());
        if skip.contains(&id) {
            return None;
        }
        if !path.is_file() {
            self.connect.files.remove(&track);
            return None;
        }
        let mut s = Source::new(track, SourceKind::LocalFile, path.to_string_lossy().into_owned(), Codec::Other(String::new()));
        s.id = id;
        Some(s)
    }

    /// Whether `e` waits for its file from another device (asked for now if
    /// it was not): the player shows it buffering meanwhile, as a stream
    /// being looked up.
    pub(crate) fn wait_for_pull(&mut self, e: Entry) -> bool {
        if !self.connect_pull(e.track) {
            return false;
        }
        self.playback.stop();
        self.playing = Some(e);
        self.playing_source = None;
        self.restarted = None;
        self.status = Status::Buffering;
        self.position = self.failover.filter(|(id, _)| *id == e.id).map_or(Duration::ZERO, |(_, at)| at);
        self.position_at = Instant::now();
        self.rate = 1.0;
        self.publish_now_playing();
        true
    }

    /// Clears failed pull records when a new owner peer comes online so
    /// undownloaded library tracks can stream from it immediately.
    pub(crate) fn connect_clear_unpullable(&mut self) {
        self.connect.unpullable.clear();
        self.connect.failed_peers.clear();
    }

    /// Picks the best online owner peer that holds a file of `track` in
    /// `node_file` (excluding peers that already failed for `track`).
    fn mesh_peer_for(&self, track: TrackId) -> Option<String> {
        let owners = self.mesh.online_owners();
        if owners.is_empty() {
            return None;
        }
        let failed = self.connect.failed_peers.get(&track);
        let candidates: Vec<String> = owners
            .into_iter()
            .filter(|id| failed.is_none_or(|f| !f.contains(id)))
            .collect();
        if candidates.is_empty() {
            return None;
        }
        self.lib.peers_with_track(track, &candidates).ok()?.into_iter().next()
    }

    /// True when `track` is held by an online owner peer in `node_file` and
    /// can be pulled on demand (so mesh playback beats falling back to streams).
    pub(crate) fn has_mesh_peer_file(&self, track: TrackId) -> bool {
        self.connect.link.is_some()
            && !self.connect.files.contains_key(&track)
            && !self.connect.unpullable.contains(&track)
            && (self.connect.pulling.contains(&track) || self.mesh_peer_for(track).is_some())
    }

    /// Chooses which peer to pull `track` from: Connect's `pull_from` first
    /// (unless it already failed), otherwise any online owner peer holding
    /// `track` in `node_file`.
    fn pull_peer_for(&self, track: TrackId) -> Option<String> {
        if let Some(from) = &self.connect.pull_from {
            let failed = self.connect.failed_peers.get(&track).is_some_and(|f| f.contains(from));
            if !failed {
                return Some(from.clone());
            }
        }
        self.mesh_peer_for(track)
    }

    /// Asks for `track`'s file from the device that drives this zone or any
    /// online owner peer holding it, unless one is kept, on its way, or could
    /// not be had. Whether it is on its way.
    fn connect_pull(&mut self, track: TrackId) -> bool {
        if self.connect.files.contains_key(&track) || self.connect.unpullable.contains(&track) {
            return false;
        }
        if self.connect.pulling.contains(&track) {
            return true;
        }
        let Some(from) = self.pull_peer_for(track) else { return false };
        let (load, keep) = (self.connect.load_gen, self.connect_keep());
        if !self.connect_send(ConnectJob::Pull { track, from, load, keep }) {
            return false;
        }
        self.connect.pulling.insert(track);
        true
    }

    /// The cached files in use: the playing track's, the next ones'.
    fn connect_keep(&self) -> Vec<PathBuf> {
        let mut tracks: Vec<TrackId> = self.playing.iter().map(|e| e.track).collect();
        tracks.extend(self.queue.peek_auto_next().map(|e| e.track));
        tracks.extend(self.queue.ahead(PULL_AHEAD).into_iter().map(|e| e.track));
        let mut keep: Vec<PathBuf> = Vec::new();
        for t in tracks {
            if let Some(p) = self.connect.files.get(&t)
                && !keep.contains(p)
            {
                keep.push(p.clone());
            }
        }
        keep
    }

    /// The files of the next tracks fetched ahead (either from Connect's
    /// source device or from online owner peers in the mesh).
    pub(crate) fn connect_prefetch(&mut self) {
        if self.effective_low_bandwidth() {
            return;
        }
        if self.connect.pull_from.is_none() && self.mesh.online_owners().is_empty() {
            return;
        }
        for e in self.queue.ahead(PULL_AHEAD) {
            let t = e.track;
            if self.connect.files.contains_key(&t) || self.connect.pulling.contains(&t) || self.connect.unpullable.contains(&t) {
                continue;
            }
            let local = self
                .lib
                .sources_of_track(t)
                .unwrap_or_default()
                .iter()
                .any(|s| s.kind == SourceKind::LocalFile && s.available && s.trashed_at.is_none());
            if !local {
                self.connect_pull(t);
            }
        }
    }

    /// A file came (or did not) from `from`, asked for load `load`.
    fn connect_pulled(&mut self, track: TrackId, from: &str, load: u64, result: Result<PathBuf, String>) {
        // Asked for a queue before this one: not this one's.
        if load != self.connect.load_gen {
            return;
        }
        self.connect.pulling.remove(&track);
        let current_source = self.connect.pull_from.as_deref() == Some(from);
        match result {
            Ok(path) => {
                self.connect.files.insert(track, path);
            }
            // A Connect source that changed mid-flight: retry from the new one.
            Err(why) if self.connect.pull_from.is_some() && !current_source => {
                log::info!("connect: no file of {track} from a device left: {why}");
            }
            Err(why) => {
                log::warn!("connect: no file of {track} from {from}: {why}");
                self.connect.failed_peers.entry(track).or_default().insert(from.to_owned());
                if self.pull_peer_for(track).is_none() {
                    self.connect.unpullable.insert(track);
                }
            }
        }
        let have = self.connect.files.contains_key(&track);
        let waiting = self.playing.filter(|e| e.track == track && self.playing_source.is_none());
        if let Some(e) = waiting {
            if !have && self.connect_pull(track) {
                return;
            }
            let paused = self.status == Status::Paused;
            if paused {
                // Kept for an explicit resume (it starts it from the
                // queue's current entry): nothing starts while paused.
                self.connect_keep_paused(e, have);
            } else {
                // If the peer pull succeeded, plays the pulled file; if it
                // failed, falls back to any available streaming source before
                // skipping.
                match self.request_skipping(e, &[]) {
                    // (A place it is to go on from: `start_with` seeks there.)
                    Some((req, source, kind)) => self.start_with(e, req, source, kind),
                    None => self.skip_after_async_failure(e.id, false),
                }
            }
        } else if self.queue.peek_auto_next().is_some_and(|n| n.track == track) {
            self.preload_next();
        }
        self.connect_prefetch();
    }

    /// The waiting entry `e`, paused meanwhile: it (with its file) or the
    /// next one (without) waits paused for a resume, as a restored queue
    /// does, nothing opened.
    fn connect_keep_paused(&mut self, e: Entry, have: bool) {
        let at = if have {
            self.position
        } else {
            match self.queue.skip_forward() {
                Some(n) if n.id != e.id => Duration::ZERO,
                _ => {
                    self.stop();
                    return;
                }
            }
        };
        self.playback.stop();
        self.playing = None;
        self.playing_source = None;
        self.resume_at = Some(at);
        self.position = at;
        self.position_at = Instant::now();
        self.status = Status::Paused;
        self.publish_now_playing();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_becomes_the_queues_own() {
        let t: Vec<TrackId> = (0..3).map(|_| TrackId::new()).collect();
        let s = ZoneSnapshot { tracks: t.clone(), original: vec![2, 1, 0], index: Some(5), repeat: ZoneRepeat::One, ..ZoneSnapshot::default() };
        let q = queue_snapshot(&s);
        assert_eq!(q.items, t);
        assert_eq!(q.pos, None, "a place past the end is none");
        assert_eq!(q.repeat, 2);
        let mut back = crate::queue::Queue::default();
        back.restore(&queue_snapshot(&ZoneSnapshot { index: Some(1), ..s }));
        assert_eq!(back.current().map(|e| e.track), Some(t[1]));
        assert_eq!(back.repeat, Repeat::One);
    }

    type Jobs = Arc<std::sync::Mutex<Vec<ConnectJob>>>;

    fn test_runtime_with(lib: nikgob_library::Library) -> (crate::Runtime, tempfile::TempDir, Jobs) {
        let dir = tempfile::tempdir().unwrap();
        let rt = crate::Runtime::start(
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
            Arc::new(|| {}),
        );
        let jobs: Jobs = Arc::default();
        let j = jobs.clone();
        rt.handle().link_connect(move |job| {
            j.lock().unwrap().push(job);
            true
        });
        let pi = nikgob_view::MeshNodeView { id: "pi".into(), name: "Pi".into(), kind: MeshKind::Pi, online: true, ..Default::default() };
        rt.send(Command::MeshUpdate(Box::new(nikgob_view::MeshSnapshot {
            running: true,
            paired: true,
            nodes: vec![nikgob_view::MeshSnapshotNode { view: pi, cert: String::new() }],
            ..Default::default()
        })));
        wait_state(&rt, "online node", |s| s.mesh.node("pi").is_some_and(|n| n.online));
        (rt, dir, jobs)
    }

    fn test_runtime() -> (crate::Runtime, tempfile::TempDir, Jobs) {
        test_runtime_with(nikgob_library::Library::open_in_memory().unwrap())
    }

    fn wait_state(rt: &crate::Runtime, what: &str, pred: impl Fn(&nikgob_view::ViewState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let ok = {
                let st = rt.state();
                pred(&st)
            };
            if ok {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn last_session(jobs: &Jobs, node: &str) -> Option<u64> {
        jobs.lock().unwrap().iter().rev().find_map(|j| match j {
            ConnectJob::Session { sess, follow: Some(n) } if n == node => Some(*sess),
            _ => None,
        })
    }

    #[test]
    fn lost_to_live_does_not_unfreeze_stale_playing_before_fresh_state() {
        let (rt, _dir, jobs) = test_runtime();
        rt.send(Command::OutputAttach { node_id: "pi".into() });
        wait_state(&rt, "target", |s| s.target.is_some());
        let deadline = Instant::now() + Duration::from_secs(10);
        let sess = loop {
            if let Some(s) = last_session(&jobs, "pi") {
                break s;
            }
            assert!(Instant::now() < deadline, "timed out waiting for session");
            std::thread::sleep(Duration::from_millis(5));
        };

        let playing = ZoneState {
            status: ZoneStatus::Playing,
            position_ms: 10_000,
            rate: 1.0,
            speed: 1.0,
            current: Some(ZoneTrack { id: TrackId::new(), title: "Song".into(), artist: "A".into(), album: None, duration_ms: Some(180_000), liked: false }),
            ..ZoneState::default()
        };
        rt.send(Command::ConnectReport(Box::new(ConnectReport::State { sess, node: "pi".into(), state: Box::new(playing.clone()), at: Instant::now() })));
        wait_state(&rt, "playing", |s| s.player.status == Status::Playing);

        rt.send(Command::ConnectReport(Box::new(ConnectReport::Link { sess, node: "pi".into(), link: RemoteLink::Lost })));
        wait_state(&rt, "lost", |s| s.target.as_ref().is_some_and(|t| t.link == RemoteLink::Lost));
        {
            let st = rt.state();
            assert_eq!(st.player.status, Status::Paused);
            assert_eq!(st.player.rate, 0.0);
        }

        // Link::Live alone must drop the toast and update link, but must NOT
        // unfreeze the stale Playing mirror before a fresh ZoneState arrives.
        rt.send(Command::ConnectReport(Box::new(ConnectReport::Link { sess, node: "pi".into(), link: RemoteLink::Live })));
        wait_state(&rt, "live link", |s| s.target.as_ref().is_some_and(|t| t.link == RemoteLink::Live));
        {
            let st = rt.state();
            assert_eq!(st.player.status, Status::Buffering);
            assert_eq!(st.player.rate, 0.0);
            assert!(!st.toasts.iter().any(|t| matches!(&t.action, Some((_, Command::OutputContinueHere)))));
        }

        // A fresh Paused state shows Paused; a fresh Playing state resumes Playing.
        let paused = ZoneState { status: ZoneStatus::Paused, rate: 0.0, ..playing.clone() };
        rt.send(Command::ConnectReport(Box::new(ConnectReport::State { sess, node: "pi".into(), state: Box::new(paused), at: Instant::now() })));
        wait_state(&rt, "fresh paused", |s| s.player.status == Status::Paused);

        rt.send(Command::ConnectReport(Box::new(ConnectReport::State { sess, node: "pi".into(), state: Box::new(playing), at: Instant::now() })));
        wait_state(&rt, "fresh playing", |s| s.player.status == Status::Playing && s.player.rate > 0.0);
    }

    #[test]
    fn lost_without_mirror_clears_buffering_to_paused() {
        let (rt, _dir, jobs) = test_runtime();
        rt.send(Command::OutputAttach { node_id: "pi".into() });
        wait_state(&rt, "buffering attach", |s| s.target.is_some() && s.player.status == Status::Buffering);
        let deadline = Instant::now() + Duration::from_secs(10);
        let sess = loop {
            if let Some(s) = last_session(&jobs, "pi") {
                break s;
            }
            assert!(Instant::now() < deadline, "timed out waiting for session");
            std::thread::sleep(Duration::from_millis(5));
        };

        rt.send(Command::ConnectReport(Box::new(ConnectReport::Link { sess, node: "pi".into(), link: RemoteLink::Lost })));
        wait_state(&rt, "lost clears buffering", |s| {
            s.target.as_ref().is_some_and(|t| t.link == RemoteLink::Lost) && s.player.status == Status::Paused
        });
        assert_eq!(rt.state().player.rate, 0.0);
    }

    #[test]
    fn play_library_tracks_forwards_to_remote_target() {
        use nikgob_core::model::{Artist, ArtistCredit, Track};
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let a = lib.upsert_artist(&Artist::new("Artist")).unwrap();
        let credit = ArtistCredit::single("Artist", Some(a.id));
        let mut ids = Vec::new();
        for title in ["Alpha", "Beta", "Gamma"] {
            let t = lib.upsert_track(&Track::new(title, credit.clone())).unwrap();
            lib.add_source(&Source::new(t.id, SourceKind::LocalFile, format!("{title}.flac"), Codec::Flac))
                .unwrap();
            ids.push(t.id);
        }
        let (rt, _dir, jobs) = test_runtime_with(lib);
        rt.send(Command::OutputAttach { node_id: "pi".into() });
        wait_state(&rt, "target attached", |s| s.target.is_some());

        rt.send(Command::PlayLibraryTracks {
            start: Some(ids[1]),
            sort: nikgob_view::TrackSort::Title,
            filter: None,
            shuffle: true,
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        let forwarded = loop {
            let found = jobs.lock().unwrap().iter().find_map(|j| match j {
                ConnectJob::Run { node, commands, .. } if node == "pi" => Some(commands.clone()),
                _ => None,
            });
            if let Some(cmds) = found {
                break cmds;
            }
            assert!(Instant::now() < deadline, "timed out waiting for forwarded PlayLibraryTracks");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(forwarded.len(), 2);
        assert_eq!(forwarded[0], RemoteCommand::Shuffle { on: true });
        match &forwarded[1] {
            RemoteCommand::PlayTracks { tracks, start, origin, .. } => {
                assert_eq!(tracks, &ids);
                assert_eq!(*start, 1);
                assert_eq!(*origin, Some(nikgob_view::QueueOrigin::Library));
            }
            other => panic!("expected RemoteCommand::PlayTracks, got {other:?}"),
        }
        assert!(rt.state().player.current.is_none(), "must not start local playback when remote target is active");
    }

    #[test]
    fn connect_mirror_clamps_malicious_remote_rate_and_position() {
        let (rt, _dir, jobs) = test_runtime();
        rt.send(Command::OutputAttach { node_id: "pi".into() });
        wait_state(&rt, "target attached", |s| s.target.is_some());
        let deadline = Instant::now() + Duration::from_secs(10);
        let sess = loop {
            if let Some(s) = last_session(&jobs, "pi") {
                break s;
            }
            assert!(Instant::now() < deadline, "timed out waiting for watch session");
            std::thread::sleep(Duration::from_millis(5));
        };

        let evil = ZoneState {
            status: ZoneStatus::Playing,
            rate: 1e38,
            speed: f32::NAN,
            position_ms: u64::MAX,
            duration_ms: Some(180_000),
            volume: f32::INFINITY,
            ..ZoneState::default()
        };
        rt.send(Command::ConnectReport(Box::new(ConnectReport::Link {
            sess,
            node: "pi".into(),
            link: RemoteLink::Live,
        })));
        rt.send(Command::ConnectReport(Box::new(ConnectReport::State {
            sess,
            node: "pi".into(),
            state: Box::new(evil),
            at: Instant::now(),
        })));
        wait_state(&rt, "live state mirrored", |s| s.player.status == Status::Playing);
        {
            let st = rt.state();
            assert!((st.player.rate - 4.0).abs() < 1e-6);
            assert!((st.player.speed - 1.0).abs() < 1e-6);
            assert_eq!(st.player.volume, 0.0);
            assert!(st.player.position_now() <= Duration::from_millis(180_000));
        }

        // Transitioning to Reconnecting/Lost with clamped rate must not panic on Duration::mul_f32/add.
        rt.send(Command::ConnectReport(Box::new(ConnectReport::Link {
            sess,
            node: "pi".into(),
            link: RemoteLink::Reconnecting,
        })));
        wait_state(&rt, "reconnecting mirrored", |s| s.player.status == Status::Buffering);
        assert_eq!(rt.state().player.rate, 0.0);
    }
}
