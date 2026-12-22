//! Wire codes and payload encoding shared between `NativeBridge.kt` and
//! `crates/android`. Kept pure and platform-independent so every mapping is
//! verified by `cargo test` on the desktop.

use std::collections::{HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use nikgob_mobile::SafeInsets;
use nikgob_mobile::bridge::{MediaNotice, SystemEvent};
use nikgob_mobile::host::WebLoginError;

pub const ACTION_PLAY: i32 = 1;
pub const ACTION_PAUSE: i32 = 2;
pub const ACTION_TOGGLE_PLAY: i32 = 3;
pub const ACTION_STOP: i32 = 4;
pub const ACTION_NEXT: i32 = 5;
pub const ACTION_PREVIOUS: i32 = 6;
pub const ACTION_TOGGLE_LIKE: i32 = 7;
pub const ACTION_CYCLE_REPEAT: i32 = 8;

pub const FOCUS_GAIN: i32 = 1;
pub const FOCUS_LOSS: i32 = 2;
pub const FOCUS_LOSS_TRANSIENT: i32 = 3;
pub const FOCUS_LOSS_TRANSIENT_CAN_DUCK: i32 = 4;

pub const LOGIN_OK: i32 = 0;
pub const LOGIN_CLOSED: i32 = 1;
pub const LOGIN_REFUSED: i32 = 2;
pub const LOGIN_ERROR: i32 = 3;

/// One completion slot per WebView service, tagged by a monotonic attempt ID so
/// a late cancel/close callback from a superseded attempt never disturbs a new one.
pub struct LoginWait {
    state: Mutex<LoginWaitState>,
    cv: Condvar,
}

struct LoginWaitState {
    active_attempt: i64,
    result: Option<(i64, Result<String, WebLoginError>)>,
}

impl LoginWait {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(LoginWaitState {
                active_attempt: 0,
                result: None,
            }),
            cv: Condvar::new(),
        }
    }

    /// Starts a new sign-in attempt if `cancel` is not already set, superseding
    /// any earlier attempt and waking any lingering waiter. Returns `None` if
    /// already cancelled so a late worker thread cannot evict a newer attempt.
    pub fn begin(&self, cancel: &AtomicBool) -> Option<i64> {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if cancel.load(Ordering::Acquire) {
            return None;
        }
        st.active_attempt = if st.active_attempt == i64::MAX {
            1
        } else {
            st.active_attempt + 1
        };
        st.result = None;
        let id = st.active_attempt;
        self.cv.notify_all();
        Some(id)
    }

    /// Records a completion callback from the WebView if and only if `attempt_id`
    /// matches the currently active attempt. Returns `true` when accepted.
    pub fn finish(&self, attempt_id: i64, status: i32, cookies: Option<String>) -> bool {
        let outcome = match status {
            LOGIN_OK => cookies.ok_or(WebLoginError::NoCookies),
            LOGIN_CLOSED => Err(WebLoginError::Closed),
            LOGIN_REFUSED => Err(WebLoginError::Refused),
            _ => Err(WebLoginError::NoWebView),
        };
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if attempt_id <= 0 || st.active_attempt != attempt_id {
            return false;
        }
        st.result = Some((attempt_id, outcome));
        self.cv.notify_all();
        true
    }

    /// Blocks until `attempt_id` completes, is superseded, is cancelled via `cancel`,
    /// or `timeout` expires. Releases the internal lock before calling `on_close`.
    pub fn wait(
        &self,
        attempt_id: i64,
        cancel: &AtomicBool,
        timeout: Duration,
        on_close: impl FnOnce(i64),
    ) -> Result<String, WebLoginError> {
        let deadline = Instant::now() + timeout;
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if st.active_attempt != attempt_id {
                return Err(WebLoginError::Cancelled);
            }
            if st.result.as_ref().is_some_and(|(id, _)| *id == attempt_id) {
                let (_, res) = st.result.take().expect("just checked");
                return res;
            }
            if cancel.load(Ordering::Acquire) {
                drop(st);
                on_close(attempt_id);
                return Err(WebLoginError::Cancelled);
            }
            let now = Instant::now();
            if now >= deadline {
                drop(st);
                on_close(attempt_id);
                return Err(WebLoginError::TimedOut);
            }
            let step = (deadline - now).min(Duration::from_millis(100));
            let (next, _) = self.cv.wait_timeout(st, step).unwrap_or_else(PoisonError::into_inner);
            st = next;
        }
    }
}

impl Default for LoginWait {
    fn default() -> Self {
        Self::new()
    }
}

const MAX_EARLY_EVENTS: usize = 64;

enum GateState<T> {
    Pending(VecDeque<SystemEvent>),
    Ready(Arc<T>),
}

/// Single-lock gate synchronizing early OS events with one-time host startup.
///
/// While pending, incoming events are buffered (capped at [`MAX_EARLY_EVENTS`],
/// dropping the oldest on overflow). [`Self::publish`] atomically transitions
/// to ready and drains all buffered events under the same mutex so no event
/// can ever be stranded during initialization.
pub struct EventGate<T> {
    state: Mutex<GateState<T>>,
}

impl<T> EventGate<T> {
    pub const fn new() -> Self {
        Self {
            state: Mutex::new(GateState::Pending(VecDeque::new())),
        }
    }

    pub fn get(&self) -> Option<Arc<T>> {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &*st {
            GateState::Ready(target) => Some(Arc::clone(target)),
            GateState::Pending(_) => None,
        }
    }

    /// Queues `event` while pending (returning `None`), or returns the ready
    /// target alongside `event` so the caller can deliver it outside the lock.
    pub fn push_or_get(&self, event: SystemEvent) -> Option<(Arc<T>, SystemEvent)> {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *st {
            GateState::Ready(target) => Some((Arc::clone(target), event)),
            GateState::Pending(q) => {
                if q.len() >= MAX_EARLY_EVENTS {
                    q.pop_front();
                }
                q.push_back(event);
                None
            }
        }
    }

    /// Atomically publishes `target` if still pending and returns all buffered
    /// events. If already ready, preserves the existing target with no drained
    /// events.
    pub fn publish(&self, target: Arc<T>) -> (Arc<T>, Vec<SystemEvent>) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *st {
            GateState::Ready(existing) => (Arc::clone(existing), Vec::new()),
            GateState::Pending(q) => {
                let drained: Vec<SystemEvent> = q.drain(..).collect();
                *st = GateState::Ready(Arc::clone(&target));
                (target, drained)
            }
        }
    }
}

impl<T> Default for EventGate<T> {
    fn default() -> Self {
        Self::new()
    }
}

/// Lock-free storage for the latest Android connectivity and metered flags
/// reported before or after `PhoneHost` starts (`0` = unknown, `1` = false, `2` = true).
pub struct ConnectivitySlot {
    online: AtomicU8,
    metered: AtomicU8,
}

impl ConnectivitySlot {
    pub const fn new() -> Self {
        Self {
            online: AtomicU8::new(0),
            metered: AtomicU8::new(0),
        }
    }

    /// Records the latest OS `(online, metered)` state, normalizing `metered`
    /// to `false` whenever `online` is `false`.
    pub fn record(&self, online: bool, metered: bool) -> (bool, bool) {
        let effective_metered = online && metered;
        self.online.store(if online { 2 } else { 1 }, Ordering::Release);
        self.metered.store(if effective_metered { 2 } else { 1 }, Ordering::Release);
        (online, effective_metered)
    }

    /// Initial `PhoneConfig::network_offline` value before host startup.
    pub fn initial_offline(&self) -> bool {
        self.online.load(Ordering::Acquire) == 1
    }

    /// Initial `PhoneConfig::network_metered` value before host startup.
    pub fn initial_metered(&self) -> bool {
        self.metered.load(Ordering::Acquire) == 2
    }

    /// Returns `(online, metered)` as `Option<bool>` (`None` if not yet reported).
    pub fn load(&self) -> (Option<bool>, Option<bool>) {
        let decode = |v: u8| match v {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
        (
            decode(self.online.load(Ordering::Acquire)),
            decode(self.metered.load(Ordering::Acquire)),
        )
    }
}

impl Default for ConnectivitySlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Number of completed frames before dismissing the native Android launch overlay
/// so `eglSwapBuffers` has presented `#FF141218` onto the `SurfaceView`.
pub const FIRST_FRAME_SETTLE_FRAMES: u8 = 2;

/// Notifies Android (`NativeBridge.onFirstFrameDrawn`) once initial GLES frames
/// have been presented so the native launch overlay can fade out cleanly.
pub fn notify_first_frame_drawn() {
    #[cfg(target_os = "android")]
    crate::android_entry::notify_first_frame_drawn();
}

/// Decodes a media button / notification action code from `NativeBridge.kt`.
pub fn decode_media_action(code: i32) -> Option<SystemEvent> {
    match code {
        ACTION_PLAY => Some(SystemEvent::Play),
        ACTION_PAUSE => Some(SystemEvent::Pause),
        ACTION_TOGGLE_PLAY => Some(SystemEvent::TogglePlay),
        ACTION_STOP => Some(SystemEvent::Stop),
        ACTION_NEXT => Some(SystemEvent::Next),
        ACTION_PREVIOUS => Some(SystemEvent::Previous),
        ACTION_TOGGLE_LIKE => Some(SystemEvent::ToggleLike),
        ACTION_CYCLE_REPEAT => Some(SystemEvent::CycleRepeat),
        _ => None,
    }
}

/// Decodes an Android `AudioManager` focus change code from `NativeBridge.kt`.
pub fn decode_audio_focus(code: i32) -> Option<SystemEvent> {
    match code {
        FOCUS_GAIN => Some(SystemEvent::AudioFocusGained),
        FOCUS_LOSS => Some(SystemEvent::AudioFocusLost { transient: false, can_duck: false }),
        FOCUS_LOSS_TRANSIENT => Some(SystemEvent::AudioFocusLost { transient: true, can_duck: false }),
        FOCUS_LOSS_TRANSIENT_CAN_DUCK => Some(SystemEvent::AudioFocusLost { transient: true, can_duck: true }),
        _ => None,
    }
}

/// Decodes a seek position in milliseconds (clamped to non-negative).
pub fn decode_seek_ms(position_ms: i64) -> SystemEvent {
    let clamped = position_ms.max(0) as u64;
    SystemEvent::SeekTo(Duration::from_millis(clamped))
}

/// Sanitizes window insets reported by Android `WindowInsetsCompat` (in dp).
pub fn decode_insets(top_dp: f32, bottom_dp: f32, ime_bottom_dp: f32) -> SafeInsets {
    let clean = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    SafeInsets {
        top: clean(top_dp),
        bottom: clean(bottom_dp),
        ime_bottom: clean(ime_bottom_dp),
    }
}

/// Serializes a [`MediaNotice`] to the JSON object consumed by
/// `MediaPlaybackService.applyNoticeJson`.
pub fn encode_media_notice(notice: &MediaNotice) -> Option<String> {
    serde_json::to_string(notice).ok()
}

/// Converts an Android `CookieManager.getCookie("https://music.youtube.com/")`
/// header (`name=value; name2=value2`) into a Netscape `cookies.txt` accepted
/// by `nikgob-youtube`. Returns `None` unless both `SAPISID` and `LOGIN_INFO`
/// are present.
pub fn cookie_header_to_netscape(header: &str) -> Option<String> {
    let mut pairs: Vec<(&str, &str)> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut has_sapisid = false;
    let mut has_login_info = false;

    for raw in header.split(';') {
        let Some((k, v)) = raw.split_once('=') else { continue };
        let name = k.trim();
        let value = v.trim();
        if name.is_empty()
            || name.contains(['\t', '\n', '\r'])
            || value.contains(['\t', '\n', '\r'])
            || !seen.insert(name)
        {
            continue;
        }
        if name == "SAPISID" && !value.is_empty() {
            has_sapisid = true;
        } else if name == "LOGIN_INFO" && !value.is_empty() {
            has_login_info = true;
        }
        pairs.push((name, value));
    }

    if !has_sapisid || !has_login_info {
        return None;
    }

    let mut out = String::from(
        "# Netscape HTTP Cookie File\n# Written by music.nikgob Android sign-in. Secret: do not share.\n\n",
    );
    for (name, value) in pairs {
        out.push_str(".youtube.com\tTRUE\t/\tTRUE\t0\t");
        out.push_str(name);
        out.push('\t');
        out.push_str(value);
        out.push('\n');
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_action_codes_round_trip() {
        assert_eq!(decode_media_action(ACTION_PLAY), Some(SystemEvent::Play));
        assert_eq!(decode_media_action(ACTION_PAUSE), Some(SystemEvent::Pause));
        assert_eq!(decode_media_action(ACTION_TOGGLE_PLAY), Some(SystemEvent::TogglePlay));
        assert_eq!(decode_media_action(ACTION_STOP), Some(SystemEvent::Stop));
        assert_eq!(decode_media_action(ACTION_NEXT), Some(SystemEvent::Next));
        assert_eq!(decode_media_action(ACTION_PREVIOUS), Some(SystemEvent::Previous));
        assert_eq!(decode_media_action(ACTION_TOGGLE_LIKE), Some(SystemEvent::ToggleLike));
        assert_eq!(decode_media_action(ACTION_CYCLE_REPEAT), Some(SystemEvent::CycleRepeat));
        assert_eq!(decode_media_action(999), None);
    }

    #[test]
    fn audio_focus_codes_map_precisely() {
        assert_eq!(decode_audio_focus(FOCUS_GAIN), Some(SystemEvent::AudioFocusGained));
        assert_eq!(
            decode_audio_focus(FOCUS_LOSS),
            Some(SystemEvent::AudioFocusLost { transient: false, can_duck: false })
        );
        assert_eq!(
            decode_audio_focus(FOCUS_LOSS_TRANSIENT),
            Some(SystemEvent::AudioFocusLost { transient: true, can_duck: false })
        );
        assert_eq!(
            decode_audio_focus(FOCUS_LOSS_TRANSIENT_CAN_DUCK),
            Some(SystemEvent::AudioFocusLost { transient: true, can_duck: true })
        );
        assert_eq!(decode_audio_focus(0), None);
    }

    #[test]
    fn insets_and_seek_sanitize_invalid_values() {
        assert_eq!(decode_seek_ms(-500), SystemEvent::SeekTo(Duration::ZERO));
        assert_eq!(decode_seek_ms(12_345), SystemEvent::SeekTo(Duration::from_millis(12_345)));
        assert_eq!(
            decode_insets(28.0, -4.0, f32::NAN),
            SafeInsets { top: 28.0, bottom: 0.0, ime_bottom: 0.0 }
        );
    }

    #[test]
    fn media_notice_encodes_expected_json_fields() {
        let notice = MediaNotice {
            active: true,
            playing: true,
            buffering: false,
            track_id: Some("t1".into()),
            title: "Группа крови".into(),
            artist: "Кино".into(),
            album: "Группа крови".into(),
            duration_ms: 284_000,
            position_ms: 15_000,
            speed: 1.0,
            can_prev: true,
            can_next: true,
            can_seek: true,
            liked: true,
            art_path: Some("/data/user/0/dev.nikgob.music/files/cover.jpg".into()),
            art_url: None,
            art_version: 3,
            sync_active: true,
            sync_done: 500,
            sync_total: 1000,
            sync_speed: 128_000,
        };
        let raw = encode_media_notice(&notice).expect("serialize");
        let parsed: serde_json::Value = serde_json::from_str(&raw).expect("valid json");
        assert_eq!(parsed["active"], true);
        assert_eq!(parsed["playing"], true);
        assert_eq!(parsed["title"], "Группа крови");
        assert_eq!(parsed["artist"], "Кино");
        assert_eq!(parsed["duration_ms"], 284_000);
        assert_eq!(parsed["position_ms"], 15_000);
        assert_eq!(parsed["can_next"], true);
        assert_eq!(parsed["art_path"], "/data/user/0/dev.nikgob.music/files/cover.jpg");
        assert!(parsed.get("art_url").is_none(), "None art_url omitted from JSON");
        assert_eq!(parsed["art_version"], 3);
        assert_eq!(parsed["sync_active"], true);
        assert_eq!(parsed["sync_done"], 500);
        assert_eq!(parsed["sync_total"], 1000);
        assert_eq!(parsed["sync_speed"], 128_000);
    }

    #[test]
    fn cookie_header_requires_auth_cookies_and_formats_netscape() {
        assert!(cookie_header_to_netscape("PREF=tz=Europe.Moscow").is_none());
        assert!(cookie_header_to_netscape("SAPISID=abc").is_none());

        let header = "PREF=hl=ru; SAPISID=123/xyz; LOGIN_INFO=AFmmF2sw; SAPISID=dup";
        let netscape = cookie_header_to_netscape(header).expect("valid auth cookies");
        assert!(netscape.starts_with("# Netscape HTTP Cookie File\n"));
        assert!(netscape.contains(".youtube.com\tTRUE\t/\tTRUE\t0\tSAPISID\t123/xyz\n"));
        assert!(netscape.contains(".youtube.com\tTRUE\t/\tTRUE\t0\tLOGIN_INFO\tAFmmF2sw\n"));
        assert_eq!(netscape.matches("\tSAPISID\t").count(), 1, "deduplicated");
    }

    #[test]
    fn login_wait_ignores_stale_attempts_and_wakes_superseded_waiter() {
        let slot = std::sync::Arc::new(LoginWait::new());
        let cancel_first = AtomicBool::new(false);
        let first = slot.begin(&cancel_first).expect("first attempt starts");
        assert_eq!(first, 1);

        // First attempt waiter runs on a background thread.
        let slot_bg = std::sync::Arc::clone(&slot);
        let h1 = std::thread::spawn(move || {
            slot_bg.wait(first, &cancel_first, Duration::from_secs(5), |_| {})
        });

        // Rapid restart begins attempt 2 while attempt 1 is still waiting.
        let cancel_second = AtomicBool::new(false);
        let second = slot.begin(&cancel_second).expect("second attempt starts");
        assert_eq!(second, 2);
        assert_eq!(h1.join().unwrap(), Err(WebLoginError::Cancelled));

        // Stale close/error callback from attempt 1 must be ignored.
        assert!(!slot.finish(first, LOGIN_CLOSED, None));
        assert!(!slot.finish(0, LOGIN_ERROR, None));

        // Attempt 2 completes cleanly with its own token.
        assert!(slot.finish(second, LOGIN_OK, Some("oauth_token=fresh".into())));
        let got = slot.wait(second, &cancel_second, Duration::from_secs(5), |_| {});
        assert_eq!(got, Ok("oauth_token=fresh".into()));
    }

    #[test]
    fn login_wait_rejects_already_cancelled_late_begin_without_evicting_newer() {
        let slot = LoginWait::new();
        let cancel_new = AtomicBool::new(false);
        let newer = slot.begin(&cancel_new).expect("new attempt starts");
        assert_eq!(newer, 1);

        // A delayed cancelled attempt arriving after `newer` started must not
        // allocate a higher attempt ID or evict `newer`.
        let cancel_old = AtomicBool::new(true);
        assert_eq!(slot.begin(&cancel_old), None);

        assert!(slot.finish(newer, LOGIN_OK, Some("oauth_token=still_active".into())));
        assert_eq!(
            slot.wait(newer, &cancel_new, Duration::from_secs(5), |_| {}),
            Ok("oauth_token=still_active".into())
        );
    }

    #[test]
    fn login_wait_calls_close_with_attempt_id_without_deadlock() {
        let slot = LoginWait::new();
        let cancel = AtomicBool::new(false);
        let attempt = slot.begin(&cancel).expect("attempt starts");
        cancel.store(true, Ordering::Release);
        let mut closed_id = 0;
        let res = slot.wait(attempt, &cancel, Duration::from_secs(5), |id| {
            closed_id = id;
            // Re-entering `finish` from inside `on_close` must not deadlock.
            let _ = slot.finish(id, LOGIN_CLOSED, None);
        });
        assert_eq!(closed_id, attempt);
        assert_eq!(res, Err(WebLoginError::Cancelled));
    }

    #[test]
    fn event_gate_buffers_fifo_and_caps_overflow() {
        let gate = EventGate::<u32>::new();
        assert!(gate.get().is_none());

        for i in 0..(MAX_EARLY_EVENTS + 5) {
            assert!(gate.push_or_get(SystemEvent::SeekTo(Duration::from_millis(i as u64))).is_none());
        }

        let (ready, drained) = gate.publish(Arc::new(42));
        assert_eq!(*ready, 42);
        assert_eq!(drained.len(), MAX_EARLY_EVENTS);
        assert_eq!(drained[0], SystemEvent::SeekTo(Duration::from_millis(5)));
        assert_eq!(
            drained[MAX_EARLY_EVENTS - 1],
            SystemEvent::SeekTo(Duration::from_millis((MAX_EARLY_EVENTS + 4) as u64))
        );

        // Second publish must keep the existing instance.
        let (again, drained2) = gate.publish(Arc::new(99));
        assert_eq!(*again, 42);
        assert!(drained2.is_empty());

        // Post-publish events return the ready target immediately.
        let (target, ev) = gate.push_or_get(SystemEvent::Play).expect("ready target");
        assert_eq!(*target, 42);
        assert_eq!(ev, SystemEvent::Play);
    }

    #[test]
    fn event_gate_concurrent_push_and_publish_never_strands_events() {
        for round in 0..32u64 {
            let gate = Arc::new(EventGate::<Mutex<Vec<u64>>>::new());
            let total_events = 48u64;
            let mut handles = Vec::new();

            for t in 0..4u64 {
                let g = Arc::clone(&gate);
                handles.push(std::thread::spawn(move || {
                    for k in 0..(total_events / 4) {
                        let id = round * 1000 + t * 100 + k;
                        if let Some((target, SystemEvent::SeekTo(d))) =
                            g.push_or_get(SystemEvent::SeekTo(Duration::from_millis(id)))
                        {
                            target.lock().unwrap().push(d.as_millis() as u64);
                        }
                        std::thread::yield_now();
                    }
                }));
            }

            let target = Arc::new(Mutex::new(Vec::new()));
            let (ready, drained) = gate.publish(target);
            {
                let mut dst = ready.lock().unwrap();
                for ev in drained {
                    if let SystemEvent::SeekTo(d) = ev {
                        dst.push(d.as_millis() as u64);
                    }
                }
            }

            for h in handles {
                h.join().unwrap();
            }

            let received = ready.lock().unwrap();
            assert_eq!(
                received.len() as u64,
                total_events,
                "every event pushed concurrently with publish must be delivered without stranding",
            );
        }
    }

    #[test]
    fn connectivity_slot_tracks_online_and_metered_transitions() {
        let slot = ConnectivitySlot::new();
        assert!(!slot.initial_offline());
        assert!(!slot.initial_metered());
        assert_eq!(slot.load(), (None, None));

        // Cellular online + metered.
        assert_eq!(slot.record(true, true), (true, true));
        assert!(!slot.initial_offline());
        assert!(slot.initial_metered());
        assert_eq!(slot.load(), (Some(true), Some(true)));

        // Switch to unmetered Wi-Fi.
        assert_eq!(slot.record(true, false), (true, false));
        assert!(!slot.initial_offline());
        assert!(!slot.initial_metered());
        assert_eq!(slot.load(), (Some(true), Some(false)));

        // Offline normalizes metered to false.
        assert_eq!(slot.record(false, true), (false, false));
        assert!(slot.initial_offline());
        assert!(!slot.initial_metered());
        assert_eq!(slot.load(), (Some(false), Some(false)));
    }
}
