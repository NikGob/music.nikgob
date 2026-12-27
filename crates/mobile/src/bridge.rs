//! The boundary between the mobile OS and the pure-Rust player.
//!
//! Mobile platforms deliver system events asynchronously from OS threads:
//! lock-screen / Bluetooth AVRCP buttons, audio focus changes (calls,
//! navigation prompts, other media apps), headphone unplug (`BECOMING_NOISY`),
//! display cutout / gesture / IME insets, predictive back, foreground state
//! and low-memory warnings.
//!
//! Player and audio-focus events are translated into [`Command`]s right away
//! (via an attached runtime dispatcher when running in the background with the
//! screen off, or queued for [`SystemBridge::drain_commands`] in tests and
//! standalone hosts). UI-only state (insets, back gesture, reduced motion,
//! memory trim requests) is read once per frame through
//! [`SystemBridge::take_ui_events`].
//!
//! In the other direction, [`MediaNotice`] snapshots everything a lock-screen
//! media session and foreground notification need, with change suppression so
//! steady playback never floods the OS bridge.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use nikgob_view::{Command, LikeTarget, Repeat, Status, ViewState};
use serde::{Deserialize, Serialize};

use crate::SafeInsets;

/// Duck level while a transient prompt (navigation, notification) holds focus.
pub const DUCK_GAIN: f32 = 0.22;
/// Fade-down time when ducking starts.
pub const DUCK_FADE_IN_MS: u32 = 180;
/// Fade-up time when ducking clears.
pub const DUCK_FADE_OUT_MS: u32 = 350;
/// Safety ceiling on a single duck grant so sound never stays stuck quiet if
/// the OS misses a focus-gained callback.
pub const DUCK_TTL_MS: u32 = 60_000;

/// Position drift beyond which a steady-state playing notice is re-emitted
/// (catches seeks and rebuffers without spamming every tick).
const PLAYING_DRIFT_MS: u64 = 1_500;
/// Position delta while paused that warrants updating the OS seek bar.
const PAUSED_DRIFT_MS: u64 = 500;

/// Snapshot pushed to the OS media session (notification, lock screen,
/// Bluetooth AVRCP, Android Auto).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MediaNotice {
    /// A track is loaded and the media session should be active.
    pub active: bool,
    pub playing: bool,
    pub buffering: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub duration_ms: u64,
    pub position_ms: u64,
    pub speed: f32,
    pub can_prev: bool,
    pub can_next: bool,
    pub can_seek: bool,
    pub liked: bool,
    /// Local cover image path on disk, when available.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_path: Option<String>,
    /// Remote cover URL when playing from a streaming service without a local file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_url: Option<String>,
    /// Monotonic cover-file version (`ViewState::cover_files`) so rewritten
    /// cover files invalidate OS notification art caches.
    #[serde(default)]
    pub art_version: u64,
    /// True while this device is actively pulling library files over the mesh
    /// (used on Android to keep a `dataSync` foreground service alive).
    #[serde(default)]
    pub sync_active: bool,
    /// Bytes transferred so far in the current mesh library sync.
    #[serde(default)]
    pub sync_done: u64,
    /// Total bytes planned for the current mesh library sync.
    #[serde(default)]
    pub sync_total: u64,
    /// Current mesh library sync speed in bytes/sec.
    #[serde(default)]
    pub sync_speed: u64,
}

#[cfg(feature = "host")]
fn cached_web_cover(cache_dir: &Path, url: &str) -> Option<PathBuf> {
    crate::web_images::cached_file(cache_dir, url)
}

#[cfg(not(feature = "host"))]
fn cached_web_cover(_cache_dir: &Path, _url: &str) -> Option<PathBuf> {
    None
}

/// Owned notice fields so the watcher can release the runtime read lock
/// before checking local artwork and the disk cache.
pub(crate) struct NoticeSnapshot {
    notice: MediaNotice,
    local_cover: Option<PathBuf>,
    offline_url: Option<String>,
}

impl NoticeSnapshot {
    fn resolve(mut self, covers_cache_dir: Option<&Path>) -> MediaNotice {
        let path = self.local_cover.filter(|p| p.is_file()).or_else(|| {
            let dir = covers_cache_dir?;
            self.notice
                .art_url
                .as_deref()
                .and_then(|url| cached_web_cover(dir, url))
                .or_else(|| cached_web_cover(dir, self.offline_url.as_deref()?))
        });
        self.notice.art_path = path.map(|p| p.display().to_string());
        self.notice
    }
}

impl MediaNotice {
    /// Builds a notice from the current runtime [`ViewState`], resolving
    /// upgraded real covers and checking `covers_cache_dir` for already-cached
    /// web covers so Android notifications work offline and instantaneously.
    pub fn from_view(state: &ViewState, covers_cache_dir: Option<&Path>) -> Self {
        Self::capture(state).resolve(covers_cache_dir)
    }

    pub(crate) fn capture(state: &ViewState) -> NoticeSnapshot {
        let (sync_active, sync_done, sync_total, sync_speed) = match state.mesh.this.transfer {
            Some(t) if !t.paused && t.total > 0 => (true, t.done, t.total, t.speed),
            _ => (false, 0, 0, 0),
        };
        let p = &state.player;
        let Some(track) = &p.current else {
            return NoticeSnapshot {
                notice: Self {
                    speed: 1.0,
                    sync_active,
                    sync_done,
                    sync_total,
                    sync_speed,
                    ..Self::default()
                },
                local_cover: None,
                offline_url: None,
            };
        };
        let duration_ms = p
            .duration
            .or(track.duration)
            .map_or(0, |d| d.as_millis() as u64);
        let position_ms = p.position_now().as_millis() as u64;
        let local_cover = track.cover.as_ref().and_then(|c| c.file()).map(Path::to_owned);
        let raw_url = track.cover.as_ref().and_then(|c| c.web_url());
        let art_url = raw_url.map(|u| {
            state
                .real_covers
                .get(u)
                .map_or_else(|| u.to_owned(), Clone::clone)
        });
        let offline_url = raw_url
            .filter(|&raw| state.network_offline && art_url.as_deref() != Some(raw))
            .map(str::to_owned);
        let notice = Self {
            active: p.status != Status::Stopped,
            playing: p.status == Status::Playing,
            buffering: p.status == Status::Buffering,
            track_id: Some(track.id.to_string()),
            title: track.title.clone(),
            artist: track.artist.clone(),
            album: track.album.clone().unwrap_or_default(),
            duration_ms,
            position_ms,
            speed: p.speed.max(0.1),
            can_prev: true,
            can_next: !state.queue.next.is_empty() || p.repeat != Repeat::Off,
            can_seek: duration_ms > 0,
            liked: track.liked,
            art_path: None,
            art_url,
            art_version: state.cover_files,
            sync_active,
            sync_done,
            sync_total,
            sync_speed,
        };
        NoticeSnapshot { notice, local_cover, offline_url }
    }

    /// Whether this notice differs meaningfully from `prev` (published
    /// `elapsed` ago) and should be pushed to the OS.
    pub fn should_publish(&self, prev: Option<&Self>, elapsed: Duration) -> bool {
        let Some(prev) = prev else {
            return true;
        };
        if self.active != prev.active
            || self.playing != prev.playing
            || self.buffering != prev.buffering
            || self.track_id != prev.track_id
            || self.title != prev.title
            || self.artist != prev.artist
            || self.album != prev.album
            || self.duration_ms != prev.duration_ms
            || (self.speed - prev.speed).abs() > 0.01
            || self.can_prev != prev.can_prev
            || self.can_next != prev.can_next
            || self.can_seek != prev.can_seek
            || self.liked != prev.liked
            || self.art_path != prev.art_path
            || self.art_url != prev.art_url
            || self.art_version != prev.art_version
            || self.sync_active != prev.sync_active
        {
            return true;
        }
        if self.sync_active
            && elapsed >= Duration::from_secs(2)
            && (self.sync_done != prev.sync_done || self.sync_total != prev.sync_total || self.sync_speed != prev.sync_speed)
        {
            return true;
        }
        if self.playing {
            let expected = prev
                .position_ms
                .saturating_add((elapsed.as_millis() as f64 * f64::from(prev.speed)).round() as u64);
            self.position_ms.abs_diff(expected) > PLAYING_DRIFT_MS
        } else {
            self.position_ms.abs_diff(prev.position_ms) > PAUSED_DRIFT_MS
        }
    }
}

/// Tracks the last published [`MediaNotice`] and suppresses redundant updates.
#[derive(Default)]
pub struct NoticeTracker {
    last: Option<(MediaNotice, Instant)>,
    covers_cache_dir: Option<PathBuf>,
}

impl NoticeTracker {
    /// Creates a tracker that also checks `covers_cache_dir` for disk-cached
    /// web covers when building notices.
    pub fn with_covers_cache_dir(covers_cache_dir: PathBuf) -> Self {
        Self { last: None, covers_cache_dir: Some(covers_cache_dir) }
    }

    /// Returns `Some(notice)` only when the OS media session should be updated.
    pub fn update(&mut self, state: &ViewState, now: Instant) -> Option<MediaNotice> {
        self.update_snapshot(MediaNotice::capture(state), now)
    }

    pub(crate) fn update_snapshot(&mut self, snapshot: NoticeSnapshot, now: Instant) -> Option<MediaNotice> {
        let next = snapshot.resolve(self.covers_cache_dir.as_deref());
        let should = match &self.last {
            Some((prev, at)) => next.should_publish(Some(prev), now.saturating_duration_since(*at)),
            None => true,
        };
        if should {
            self.last = Some((next.clone(), now));
            Some(next)
        } else {
            None
        }
    }

    /// Forces the next [`Self::update`] to emit even if nothing changed
    /// (for example when the OS service restarts and requests current state).
    pub fn invalidate(&mut self) {
        self.last = None;
    }
}

/// Events delivered from the mobile OS to the Rust player.
#[derive(Clone, Debug, PartialEq)]
pub enum SystemEvent {
    Play,
    Pause,
    TogglePlay,
    Stop,
    Next,
    Previous,
    SeekTo(Duration),
    SeekBy(i64),
    ToggleLike,
    SetShuffle(bool),
    CycleRepeat,
    /// OS audio focus lost (`transient`: temporary interruption like a call or
    /// voice prompt; `can_duck`: lowering volume is enough).
    AudioFocusLost {
        transient: bool,
        can_duck: bool,
    },
    /// OS audio focus returned after a loss.
    AudioFocusGained,
    /// Audio output became noisy (headphones unplugged / Bluetooth dropped).
    AudioBecomingNoisy,
    /// Status bar, display cutout, gesture bar, or IME insets changed (in dp).
    InsetsChanged(SafeInsets),
    /// System back gesture / hardware back button pressed.
    BackPressed,
    /// Activity entered or left the foreground.
    AppForeground(bool),
    /// System accessibility reduced-motion preference changed.
    ReducedMotion(bool),
    /// OS asked the app to release non-essential memory (onTrimMemory).
    LowMemory,
    /// Deep link / custom protocol URI opened from the OS (`nikgob://…`).
    OpenUrl(String),
}

/// UI-side events consumed once per frame by the mobile shell.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UiEvents {
    pub insets: SafeInsets,
    pub back_pressed: bool,
    pub reduced_motion: bool,
    pub foreground: bool,
    pub trim_memory: bool,
}

/// Lightweight subset of [`ViewState`] needed to translate OS playback and
/// audio-focus events into [`Command`]s without cloning the entire library state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerSnapshot {
    pub status: Status,
    pub shuffle: bool,
    pub current: Option<(nikgob_view::TrackId, bool)>,
}

impl PlayerSnapshot {
    pub fn from_view(state: &ViewState) -> Self {
        Self {
            status: state.player.status,
            shuffle: state.player.shuffle,
            current: state.player.current.as_ref().map(|t| (t.id, t.liked)),
        }
    }
}

/// Direct runtime hook allowing player & audio-focus events to execute even
/// when the UI surface is suspended (screen off / app in background).
pub trait RuntimeDispatch: Send + Sync {
    fn snapshot(&self) -> PlayerSnapshot;
    fn send_all(&self, commands: Vec<Command>);
}

#[derive(Default)]
struct AudioFocusState {
    ducked: bool,
    paused_by_focus: bool,
}

struct BridgeInner {
    pending_player: VecDeque<SystemEvent>,
    focus: AudioFocusState,
    insets: SafeInsets,
    back_pressed: bool,
    reduced_motion: bool,
    foreground: bool,
    trim_memory: bool,
    dispatcher: Option<Arc<dyn RuntimeDispatch>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl Default for BridgeInner {
    fn default() -> Self {
        Self {
            pending_player: VecDeque::new(),
            focus: AudioFocusState::default(),
            insets: SafeInsets::default(),
            back_pressed: false,
            reduced_motion: false,
            foreground: true,
            trim_memory: false,
            dispatcher: None,
            wake: None,
        }
    }
}

/// Thread-safe bridge between OS callbacks and the Rust player & UI.
pub struct SystemBridge {
    inner: Mutex<BridgeInner>,
}

impl Default for SystemBridge {
    fn default() -> Self {
        Self::new()
    }
}

fn lock(m: &Mutex<BridgeInner>) -> MutexGuard<'_, BridgeInner> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SystemBridge {
    pub fn new() -> Self {
        Self { inner: Mutex::new(BridgeInner::default()) }
    }

    /// Registers a wake callback (typically repaints the UI window) triggered
    /// whenever an OS event arrives.
    pub fn set_wake(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        lock(&self.inner).wake = Some(wake);
    }

    /// Connects a live runtime dispatcher so media buttons, headphone unplug
    /// and audio focus work immediately even when the UI is suspended.
    /// Any player events queued before attachment are flushed immediately.
    pub fn attach_runtime(&self, dispatcher: Arc<dyn RuntimeDispatch>) {
        let pending = {
            let mut g = lock(&self.inner);
            g.dispatcher = Some(Arc::clone(&dispatcher));
            std::mem::take(&mut g.pending_player)
        };
        if !pending.is_empty() {
            let state = if pending.iter().any(event_needs_snapshot) {
                dispatcher.snapshot()
            } else {
                PlayerSnapshot::default()
            };
            let mut cmds = Vec::new();
            {
                let mut g = lock(&self.inner);
                for ev in pending {
                    apply_player_event(&mut g.focus, ev, state, &mut cmds);
                }
            }
            if !cmds.is_empty() {
                dispatcher.send_all(cmds);
            }
        }
    }

    /// Pushes an OS event from any thread (Binder, AudioManager, UI).
    pub fn push(&self, event: SystemEvent) {
        let wake = match event {
            SystemEvent::InsetsChanged(insets) => {
                let mut g = lock(&self.inner);
                if g.insets == insets {
                    return;
                }
                g.insets = insets;
                g.wake.clone()
            }
            SystemEvent::BackPressed => {
                let mut g = lock(&self.inner);
                g.back_pressed = true;
                g.wake.clone()
            }
            SystemEvent::ReducedMotion(on) => {
                let mut g = lock(&self.inner);
                if g.reduced_motion == on {
                    return;
                }
                g.reduced_motion = on;
                g.wake.clone()
            }
            SystemEvent::LowMemory => {
                let mut g = lock(&self.inner);
                g.trim_memory = true;
                g.wake.clone()
            }
            other => {
                let mut g = lock(&self.inner);
                if let SystemEvent::AppForeground(fg) = other {
                    g.foreground = fg;
                }
                let wake = g.wake.clone();
                if let Some(d) = g.dispatcher.clone() {
                    drop(g);
                    let state = if event_needs_snapshot(&other) {
                        d.snapshot()
                    } else {
                        PlayerSnapshot::default()
                    };
                    let mut cmds = Vec::new();
                    {
                        let mut g = lock(&self.inner);
                        apply_player_event(&mut g.focus, other, state, &mut cmds);
                    }
                    if !cmds.is_empty() {
                        d.send_all(cmds);
                    }
                } else {
                    g.pending_player.push_back(other);
                }
                wake
            }
        };
        if let Some(w) = wake {
            w();
        }
    }

    /// Drains any queued player/audio-focus events into `out` (used when no
    /// [`RuntimeDispatch`] is attached, e.g. in tests or lightweight hosts).
    pub fn drain_commands(&self, state: &ViewState, out: &mut Vec<Command>) {
        let state = PlayerSnapshot::from_view(state);
        let mut g = lock(&self.inner);
        while let Some(ev) = g.pending_player.pop_front() {
            apply_player_event(&mut g.focus, ev, state, out);
        }
    }

    /// Reads the current UI state and consumes one-shot flags (`back_pressed`,
    /// `trim_memory`) for the frame being drawn.
    pub fn take_ui_events(&self) -> UiEvents {
        let mut g = lock(&self.inner);
        UiEvents {
            insets: g.insets,
            back_pressed: std::mem::take(&mut g.back_pressed),
            reduced_motion: g.reduced_motion,
            foreground: g.foreground,
            trim_memory: std::mem::take(&mut g.trim_memory),
        }
    }

    /// Current insets without consuming one-shot UI flags.
    pub fn insets(&self) -> SafeInsets {
        lock(&self.inner).insets
    }

    /// Whether the app activity is currently in the foreground.
    pub fn is_foreground(&self) -> bool {
        lock(&self.inner).foreground
    }
}

fn event_needs_snapshot(event: &SystemEvent) -> bool {
    matches!(
        event,
        SystemEvent::TogglePlay
            | SystemEvent::ToggleLike
            | SystemEvent::SetShuffle(_)
            | SystemEvent::AudioFocusLost { .. }
            | SystemEvent::AudioBecomingNoisy
    )
}

fn apply_player_event(
    focus: &mut AudioFocusState,
    event: SystemEvent,
    state: PlayerSnapshot,
    out: &mut Vec<Command>,
) {
    let is_active_play = matches!(state.status, Status::Playing | Status::Buffering);
    match event {
        SystemEvent::Play => {
            focus.paused_by_focus = false;
            if focus.ducked {
                focus.ducked = false;
                out.push(Command::ClearDuck { fade_ms: DUCK_FADE_OUT_MS });
            }
            out.push(Command::Play);
        }
        SystemEvent::Pause | SystemEvent::Stop => {
            focus.paused_by_focus = false;
            if focus.ducked {
                focus.ducked = false;
                out.push(Command::ClearDuck { fade_ms: DUCK_FADE_OUT_MS });
            }
            out.push(Command::Pause);
        }
        SystemEvent::TogglePlay => {
            focus.paused_by_focus = false;
            if focus.ducked && !is_active_play {
                focus.ducked = false;
                out.push(Command::ClearDuck { fade_ms: DUCK_FADE_OUT_MS });
            }
            out.push(Command::TogglePlay);
        }
        SystemEvent::Next => out.push(Command::Next),
        SystemEvent::Previous => out.push(Command::Previous),
        SystemEvent::SeekTo(pos) => out.push(Command::Seek(pos)),
        SystemEvent::SeekBy(ms) => out.push(Command::SeekBy(ms)),
        SystemEvent::ToggleLike => {
            if let Some((id, liked)) = state.current {
                out.push(Command::Like(LikeTarget::Track(id), !liked));
            }
        }
        SystemEvent::SetShuffle(on) => {
            if on != state.shuffle {
                out.push(Command::ToggleShuffle);
            }
        }
        SystemEvent::CycleRepeat => out.push(Command::CycleRepeat),
        SystemEvent::AudioFocusLost { transient: true, can_duck: true } => {
            if is_active_play {
                focus.ducked = true;
                out.push(Command::SetDuck {
                    gain: DUCK_GAIN,
                    fade_ms: DUCK_FADE_IN_MS,
                    ttl_ms: DUCK_TTL_MS,
                });
            }
        }
        SystemEvent::AudioFocusLost { transient: true, can_duck: false } => {
            if is_active_play {
                focus.paused_by_focus = true;
                out.push(Command::Pause);
            }
        }
        SystemEvent::AudioFocusLost { transient: false, .. } => {
            focus.paused_by_focus = false;
            if focus.ducked {
                focus.ducked = false;
                out.push(Command::ClearDuck { fade_ms: DUCK_FADE_OUT_MS });
            }
            if is_active_play {
                out.push(Command::Pause);
            }
        }
        SystemEvent::AudioFocusGained => {
            if focus.ducked {
                focus.ducked = false;
                out.push(Command::ClearDuck { fade_ms: DUCK_FADE_OUT_MS });
            }
            if focus.paused_by_focus {
                focus.paused_by_focus = false;
                out.push(Command::Play);
            }
        }
        SystemEvent::AudioBecomingNoisy => {
            // Never auto-resume after headphones unplug.
            focus.paused_by_focus = false;
            if is_active_play {
                out.push(Command::Pause);
            }
        }
        SystemEvent::AppForeground(visible) => {
            out.push(Command::WindowState { visible, focused: visible });
        }
        SystemEvent::OpenUrl(url) => {
            if !url.trim().is_empty() {
                out.push(Command::OpenUrl(url));
            }
        }
        SystemEvent::InsetsChanged(_)
        | SystemEvent::BackPressed
        | SystemEvent::ReducedMotion(_)
        | SystemEvent::LowMemory => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_view::{ArtistLinks, Cover, QueueEntry, TrackId, TrackRow};
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn sample_track(title: &str, liked: bool) -> TrackRow {
        TrackRow {
            id: TrackId::new(),
            title: title.to_owned(),
            artist: "Кино".to_owned(),
            album: Some("Группа крови".to_owned()),
            release_id: None,
            artists: ArtistLinks::default(),
            disc_no: 1,
            track_no: 1,
            duration: Some(Duration::from_secs(240)),
            quality: None,
            source: None,
            has_local: true, recording_local: false,
            liked,
            cover: Some(Cover { path: PathBuf::from("/music/cover.jpg"), seed: None, ambient: None }),
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    fn playing_state(track: TrackRow) -> ViewState {
        let mut s = ViewState::default();
        s.player.status = Status::Playing;
        s.player.duration = track.duration;
        s.player.position = Duration::from_secs(10);
        s.player.at = Instant::now();
        s.player.current = Some(track);
        s
    }

    #[test]
    fn transient_duck_lowers_and_restores_without_pausing() {
        let bridge = SystemBridge::new();
        let state = playing_state(sample_track("Звезда по имени Солнце", false));
        let mut cmds = Vec::new();

        bridge.push(SystemEvent::AudioFocusLost { transient: true, can_duck: true });
        bridge.drain_commands(&state, &mut cmds);
        assert_eq!(
            cmds,
            vec![Command::SetDuck { gain: DUCK_GAIN, fade_ms: DUCK_FADE_IN_MS, ttl_ms: DUCK_TTL_MS }]
        );

        cmds.clear();
        bridge.push(SystemEvent::AudioFocusGained);
        bridge.drain_commands(&state, &mut cmds);
        assert_eq!(cmds, vec![Command::ClearDuck { fade_ms: DUCK_FADE_OUT_MS }]);
    }

    #[test]
    fn transient_loss_pauses_and_auto_resumes_on_gain() {
        let bridge = SystemBridge::new();
        let mut state = playing_state(sample_track("Пачка сигарет", false));
        let mut cmds = Vec::new();

        bridge.push(SystemEvent::AudioFocusLost { transient: true, can_duck: false });
        bridge.drain_commands(&state, &mut cmds);
        assert_eq!(cmds, vec![Command::Pause]);

        state.player.status = Status::Paused;
        cmds.clear();
        bridge.push(SystemEvent::AudioFocusGained);
        bridge.drain_commands(&state, &mut cmds);
        assert_eq!(cmds, vec![Command::Play]);
    }

    #[test]
    fn permanent_loss_and_becoming_noisy_never_auto_resume() {
        for event in [
            SystemEvent::AudioFocusLost { transient: false, can_duck: false },
            SystemEvent::AudioBecomingNoisy,
        ] {
            let bridge = SystemBridge::new();
            let mut state = playing_state(sample_track("Перемен", false));
            let mut cmds = Vec::new();

            bridge.push(event);
            bridge.drain_commands(&state, &mut cmds);
            assert_eq!(cmds, vec![Command::Pause]);

            state.player.status = Status::Paused;
            cmds.clear();
            bridge.push(SystemEvent::AudioFocusGained);
            bridge.drain_commands(&state, &mut cmds);
            assert!(cmds.is_empty(), "must not auto-resume after permanent loss or unplug");
        }
    }

    #[test]
    fn explicit_pause_cancels_pending_focus_auto_resume() {
        let bridge = SystemBridge::new();
        let mut state = playing_state(sample_track("Спокойная ночь", false));
        let mut cmds = Vec::new();

        bridge.push(SystemEvent::AudioFocusLost { transient: true, can_duck: false });
        bridge.drain_commands(&state, &mut cmds);
        assert_eq!(cmds, vec![Command::Pause]);

        state.player.status = Status::Paused;
        cmds.clear();
        bridge.push(SystemEvent::Pause);
        bridge.push(SystemEvent::AudioFocusGained);
        bridge.drain_commands(&state, &mut cmds);
        assert_eq!(cmds, vec![Command::Pause], "explicit pause suppresses auto-resume");
    }

    #[test]
    fn attached_runtime_handles_background_events_immediately() {
        struct MockRuntime {
            state: PlayerSnapshot,
            snapshots: AtomicUsize,
            sent: Mutex<Vec<Command>>,
        }
        impl RuntimeDispatch for MockRuntime {
            fn snapshot(&self) -> PlayerSnapshot {
                self.snapshots.fetch_add(1, Ordering::Relaxed);
                self.state
            }
            fn send_all(&self, commands: Vec<Command>) {
                self.sent.lock().unwrap().extend(commands);
            }
        }

        let track = sample_track("Кукушка", false);
        let tid = track.id;
        let mock = Arc::new(MockRuntime {
            state: PlayerSnapshot::from_view(&playing_state(track)),
            snapshots: AtomicUsize::new(0),
            sent: Mutex::new(Vec::new()),
        });
        let wakes = Arc::new(AtomicUsize::new(0));
        let wakes2 = Arc::clone(&wakes);

        let bridge = SystemBridge::new();
        bridge.set_wake(Arc::new(move || {
            wakes2.fetch_add(1, Ordering::Relaxed);
        }));
        bridge.push(SystemEvent::Next);
        bridge.attach_runtime(mock.clone());
        assert_eq!(mock.snapshots.load(Ordering::Relaxed), 0);
        bridge.push(SystemEvent::ToggleLike);
        bridge.push(SystemEvent::SeekTo(Duration::from_secs(42)));
        bridge.push(SystemEvent::OpenUrl("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fs%2FsAfDzH0d".into()));

        assert_eq!(mock.snapshots.load(Ordering::Relaxed), 1);
        let sent = mock.sent.lock().unwrap().clone();
        assert_eq!(
            sent,
            vec![
                Command::Next,
                Command::Like(LikeTarget::Track(tid), true),
                Command::Seek(Duration::from_secs(42)),
                Command::OpenUrl("nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fs%2FsAfDzH0d".into()),
            ]
        );
        assert!(wakes.load(Ordering::Relaxed) >= 3);

        let pending = SystemBridge::new();
        pending.push(SystemEvent::SetShuffle(true));
        pending.push(SystemEvent::AudioBecomingNoisy);
        pending.attach_runtime(mock.clone());
        assert_eq!(mock.snapshots.load(Ordering::Relaxed), 2);
        assert!(mock.sent.lock().unwrap().ends_with(&[Command::ToggleShuffle, Command::Pause]));
    }

    #[test]
    fn notice_tracker_suppresses_steady_playback_and_catches_seeks_and_changes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cover_file = dir.path().join("cover.jpg");
        std::fs::write(&cover_file, b"fake-jpeg").expect("write cover");

        let t0 = Instant::now();
        let mut track = sample_track("Группа крови", false);
        track.cover = Some(Cover { path: cover_file.clone(), seed: None, ambient: None });
        let mut state = playing_state(track);
        state.player.at = t0;
        state.queue.next.push(QueueEntry {
            entry: 1,
            track: sample_track("Закрой за мной дверь", false),
            why: None,
        });

        let mut tracker = NoticeTracker::default();
        let first = tracker.update(&state, t0).expect("initial notice");
        assert!(first.active && first.playing && first.can_next && first.can_seek);
        assert_eq!(first.art_path.as_deref(), Some(cover_file.to_string_lossy().as_ref()));

        // Steady playback 500ms later: suppressed.
        state.player.position = Duration::from_millis(10_500);
        state.player.at = t0 + Duration::from_millis(500);
        assert!(tracker.update(&state, t0 + Duration::from_millis(500)).is_none());

        // User seeks +30s: published immediately.
        state.player.position = Duration::from_secs(40);
        state.player.at = t0 + Duration::from_secs(1);
        assert!(tracker.update(&state, t0 + Duration::from_secs(1)).is_some());

        // Like toggled: published immediately.
        state.player.current.as_mut().unwrap().liked = true;
        assert!(tracker.update(&state, t0 + Duration::from_secs(2)).is_some());

        // Cover files version bumped: published immediately.
        state.cover_files = 4;
        let bumped = tracker.update(&state, t0 + Duration::from_secs(3)).expect("art_version change");
        assert_eq!(bumped.art_version, 4);
    }

    #[test]
    fn media_notice_filters_missing_art_and_upgrades_real_covers() {
        let mut track = sample_track("Звезда по имени Солнце", false);
        // Nonexistent local file path is omitted so Android never tries to open it.
        track.cover = Some(Cover { path: PathBuf::from("/nonexistent/desktop/cover.jpg"), seed: None, ambient: None });
        let mut state = playing_state(track);
        let notice = MediaNotice::from_view(&state, None);
        assert_eq!(notice.art_path, None);
        assert_eq!(notice.art_url, None);

        // Video thumbnail upgrades through `real_covers` to real square art.
        let thumb = "https://i.ytimg.com/vi/abc123/hqdefault.jpg";
        let real = "https://lh3.googleusercontent.com/realart=w544-h544-l90-rj";
        state.player.current.as_mut().unwrap().cover =
            Some(Cover { path: PathBuf::from(thumb), seed: None, ambient: None });
        state.real_covers = Arc::new(std::collections::HashMap::from([(thumb.to_owned(), real.to_owned())]));
        let upgraded = MediaNotice::from_view(&state, None);
        assert_eq!(upgraded.art_path, None);
        assert_eq!(upgraded.art_url.as_deref(), Some(real));
    }

    #[cfg(feature = "host")]
    #[test]
    fn media_notice_uses_cached_web_cover_path_for_offline_art() {
        let dir = tempfile::tempdir().expect("tempdir");
        let url = "https://lh3.googleusercontent.com/cachedart=w1200-h1200-l90-rj";
        let sized = crate::web_images::sized_url(url, Some(544)).expect("sized url");
        // Write a cached .img file matching web_images' exact hash key.
        let inner_key = {
            const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
            const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
            let mut h = OFFSET;
            for b in sized.as_bytes() {
                h ^= u128::from(*b);
                h = h.wrapping_mul(PRIME);
            }
            format!("{h:032x}.img")
        };
        let cached_path = dir.path().join(inner_key);
        std::fs::write(&cached_path, b"jpeg-bytes").expect("write cached art");

        let mut track = sample_track("Пачка сигарет", false);
        track.cover = Some(Cover { path: PathBuf::from(url), seed: None, ambient: None });
        let state = playing_state(track);
        let notice = MediaNotice::from_view(&state, Some(dir.path()));
        assert_eq!(notice.art_url.as_deref(), Some(url));
        assert_eq!(notice.art_path.as_deref(), Some(cached_path.to_string_lossy().as_ref()));
    }

    #[test]
    fn ui_events_coalesce_insets_and_consume_one_shots() {
        let bridge = SystemBridge::new();
        let insets = SafeInsets { top: 28.0, bottom: 24.0, ime_bottom: 300.0 };
        bridge.push(SystemEvent::InsetsChanged(insets));
        bridge.push(SystemEvent::BackPressed);
        bridge.push(SystemEvent::ReducedMotion(true));
        bridge.push(SystemEvent::AppForeground(false));

        let ev1 = bridge.take_ui_events();
        assert_eq!(ev1.insets, insets);
        assert!(ev1.back_pressed);
        assert!(ev1.reduced_motion);
        assert!(!ev1.foreground);
        assert!(!ev1.trim_memory, "normal backgrounding keeps cover textures warm");

        bridge.push(SystemEvent::LowMemory);
        let ev_mem = bridge.take_ui_events();
        assert!(ev_mem.trim_memory, "explicit low-memory pressure trims textures");

        let ev2 = bridge.take_ui_events();
        assert_eq!(ev2.insets, insets);
        assert!(!ev2.back_pressed, "back is one-shot");
        assert!(!ev2.trim_memory, "trim is one-shot");
    }
}
