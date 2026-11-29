//! Wire codes and payload encoding shared between `NativeBridge.kt` and
//! `crates/android`. Kept pure and platform-independent so every mapping is
//! verified by `cargo test` on the desktop.

use std::collections::HashSet;
use std::time::Duration;

use nikgob_mobile::SafeInsets;
use nikgob_mobile::bridge::{MediaNotice, SystemEvent};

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
}
