//! Session-only karaoke («Караоке») playback state and persisted stem-cache
//! preferences.
//!
//! Active playback state (`active`, `vocal_level`, `scope`, `phase`, `next`,
//! `streaming_progress`) is intentionally session-only and never persisted to
//! `prefs.json` or `session.json` — restarting the player always begins with
//! karaoke off and vocals at `1.0`.

use std::path::PathBuf;

use nikgob_core::model::TrackId;
use serde::{Deserialize, Serialize};

/// Disables persistent stem caching (temporary stems are cleared after playback).
pub const KARAOKE_CACHE_MB_OFF: u32 = 0;
/// Minimum allowed finite karaoke stem cache budget in MiB (`128 MiB`).
pub const KARAOKE_CACHE_MB_MIN: u32 = 128;
/// Maximum allowed finite karaoke stem cache budget in MiB (`8 GiB`).
pub const KARAOKE_CACHE_MB_MAX: u32 = 8192;
/// Unbounded karaoke stem cache (never evicts stems automatically).
pub const KARAOKE_CACHE_MB_UNLIMITED: u32 = u32::MAX;
/// Default karaoke stem cache budget in MiB (`1 GiB`).
pub const KARAOKE_CACHE_MB_DEFAULT: u32 = 1024;

/// Clamps a karaoke stem cache budget (in MiB) to the supported range,
/// preserving the explicit [`KARAOKE_CACHE_MB_OFF`] (`0`) and
/// [`KARAOKE_CACHE_MB_UNLIMITED`] (`u32::MAX`) sentinels.
pub const fn clamp_karaoke_cache_mb(mb: u32) -> u32 {
    if mb == KARAOKE_CACHE_MB_OFF || mb == KARAOKE_CACHE_MB_UNLIMITED {
        mb
    } else if mb < KARAOKE_CACHE_MB_MIN {
        KARAOKE_CACHE_MB_MIN
    } else if mb > KARAOKE_CACHE_MB_MAX {
        KARAOKE_CACHE_MB_MAX
    } else {
        mb
    }
}

/// How long an active karaoke session lasts across track changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KaraokeScope {
    /// Stays active across tracks in this session (pre-separating the next
    /// queued track in the background) until turned off or the app restarts.
    #[default]
    Session,
    /// Applies only to the currently playing track; resets to off automatically
    /// on the next track change.
    SingleTrack,
}

/// User preference for which neural vocal separator produces karaoke stems.
///
/// Mirrors `nikgob_align::stems::StemModelPref` without coupling `nikgob-view`
/// to the ONNX alignment crate.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemModelPref {
    /// Prefer Mel-Band RoFormer on GPU when downloaded and free VRAM allows;
    /// otherwise fall back to Kim Vocal 2 with an explicit [`StemFallbackReason`].
    #[default]
    Auto,
    /// Always use Mel-Band RoFormer (GPU when VRAM allows, else CPU).
    RoFormerOnly,
    /// Always use Kim Vocal 2.
    KimOnly,
}

/// Which neural vocal separator produced the active or cached stems.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemModelUsed {
    RoFormer,
    KimVocal2,
}

/// Neural vocal separator currently held warm in GPU VRAM or CPU RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LoadedStemModel {
    pub model: StemModelUsed,
    pub on_gpu: bool,
}

/// Explicit reason why separation did not run Mel-Band RoFormer on GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StemFallbackReason {
    LowVram,
    ModelNotDownloaded,
    CpuDevice,
    RoFormerFailed,
}

/// Separation / playback readiness phase for the currently playing track.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum KaraokePhase {
    #[default]
    Idle,
    /// Streaming track is still downloading into the local stream cache before
    /// vocal separation can start.
    WaitingBuffer,
    /// Required ONNX Runtime or neural separator model is downloading
    /// (`progress` in `0.0..=1.0`).
    DownloadingModel {
        progress: f32,
    },
    /// Neural vocal separation is running (`progress` in `0.0..=1.0`) while
    /// normal playback continues uninterrupted.
    Separating {
        progress: f32,
        model: StemModelUsed,
    },
    /// Dual-stem instrumental + vocal playback is attached and active.
    Ready {
        model: StemModelUsed,
        fallback: Option<StemFallbackReason>,
    },
    /// Track or platform cannot run neural vocal separation (e.g. external live
    /// player, stream cache disabled, or no ONNX Runtime on this architecture).
    Unavailable,
    /// Track has no locally cached stems and no paired Mesh processor peer is
    /// currently online to separate it (phone offline / PC unavailable state).
    NeedsPeer,
    /// Separation or model download failed with a user-facing message.
    Error(String),
}

/// Where the active track's karaoke stems came from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum KaraokeSource {
    /// Separated locally on this device (desktop ONNX).
    Local,
    /// Separated by a paired Mesh peer (e.g. desktop PC) and cached locally.
    MeshPeer { name: String },
    /// Loaded directly from this device's local offline stem cache without a peer.
    OfflineCache,
}

/// Request from the runtime (devices without local ONNX, e.g. Android) to the
/// mesh service to separate and fetch karaoke stems from an online paired peer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StemOffloadJob {
    pub gen_id: u64,
    pub entry_id: Option<u64>,
    pub track: TrackId,
    pub peer_id: String,
    pub peer_name: String,
    pub pref: StemModelPref,
    /// Optional local/cached audio file on this device to upload if the peer
    /// does not hold the audio locally (e.g. phone-cached YouTube/Spotify stream).
    pub audio_path: Option<PathBuf>,
    /// Target directory inside this device's `<cache_dir>/stems/<track_id>/`.
    pub dest_dir: PathBuf,
    pub save_after: bool,
    pub background: bool,
}

/// Progress or completion report sent from `nikgob-mesh` back to `nikgob-runtime`.
#[derive(Clone, Debug, PartialEq)]
pub enum StemOffloadReport {
    Progress {
        gen_id: u64,
        entry_id: Option<u64>,
        track: TrackId,
        peer_name: String,
        progress: f32,
        model: StemModelUsed,
    },
    Ready {
        gen_id: u64,
        entry_id: Option<u64>,
        track: TrackId,
        peer_name: String,
        model: StemModelUsed,
        fallback: Option<StemFallbackReason>,
        inst_path: PathBuf,
        vocals_path: PathBuf,
        size_bytes: u64,
        save_after: bool,
        background: bool,
    },
    Unavailable {
        gen_id: u64,
        entry_id: Option<u64>,
        track: TrackId,
        background: bool,
    },
    Failed {
        gen_id: u64,
        entry_id: Option<u64>,
        track: TrackId,
        message: String,
        background: bool,
    },
}

/// Background pre-separation status for the next queued track in
/// [`KaraokeScope::Session`] mode.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KaraokeNext {
    #[default]
    None,
    Preparing,
    Ready,
}

/// Snapshot of session-only karaoke («Караоке») playback and stem-cache
/// statistics published in [`crate::ViewState`].
#[derive(Clone, Debug, PartialEq)]
pub struct KaraokeView {
    /// Whether karaoke mode is currently turned on for this session.
    pub active: bool,
    /// Current real-time vocal level (`0.0` = pure instrumental .. `1.0` = full vocals).
    pub vocal_level: f32,
    /// Vocal-solo (acapella) mode: instrumental muted, vocals at `1.0` (session-only).
    pub solo_vocal: bool,
    /// Whether karaoke persists across track changes (`Session`) or resets on
    /// the next track (`SingleTrack`).
    pub scope: KaraokeScope,
    /// Separation / attachment status for the currently playing track.
    pub phase: KaraokePhase,
    /// Background pre-separation status for the next queued track.
    pub next: KaraokeNext,
    /// When progressive streaming is active (`phase` is `Ready` after the first
    /// chunk while remaining chunks finish in the background), tracks overall
    /// completion (`0.0..1.0`); `None` once fully cached on disk.
    pub streaming_progress: Option<f32>,
    /// Whether the currently playing track's karaoke stems are saved (pinned
    /// against automatic LRU cache eviction).
    pub saved: bool,
    /// Neural vocal separator currently loaded warm in GPU VRAM or CPU RAM.
    pub loaded_model: Option<LoadedStemModel>,
    /// Number of cached stem entries currently stored on disk (including saved).
    pub cache_entries: u32,
    /// Combined disk usage of cached stem entries in bytes (including saved).
    pub cache_bytes: u64,
    /// Number of saved (pinned against LRU eviction) stem entries on disk.
    pub saved_entries: u32,
    /// Disk usage of saved (pinned against LRU eviction) stem entries in bytes.
    pub saved_bytes: u64,
    /// Whether karaoke playback/controls are available on this device (either
    /// via local ONNX separation or Mesh stem offload + local offline cache).
    pub available: bool,
    /// Whether THIS host itself runs local ONNX vocal separation (advertised
    /// over Mesh presence so mobile devices can offload separation to it).
    pub local_runtime: bool,
    /// Origin of the currently active track's karaoke stems.
    pub source: Option<KaraokeSource>,
    /// Combined byte size on disk (`inst.opus + vocals.opus`) of the active track's stems.
    pub active_bytes: u64,
    /// Best online paired Mesh peer currently able to separate vocals (e.g. `"Desktop"`).
    pub peer_name: Option<String>,
}

impl Default for KaraokeView {
    fn default() -> Self {
        Self {
            active: false,
            vocal_level: 1.0,
            solo_vocal: false,
            scope: KaraokeScope::Session,
            phase: KaraokePhase::Idle,
            next: KaraokeNext::None,
            streaming_progress: None,
            saved: false,
            loaded_model: None,
            cache_entries: 0,
            cache_bytes: 0,
            saved_entries: 0,
            saved_bytes: 0,
            available: false,
            local_runtime: false,
            source: None,
            active_bytes: 0,
            peer_name: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn karaoke_view_defaults_start_off_at_full_vocals_and_session_scope() {
        let v = KaraokeView::default();
        assert!(!v.active);
        assert_eq!(v.vocal_level, 1.0);
        assert!(!v.solo_vocal);
        assert_eq!(v.scope, KaraokeScope::Session);
        assert_eq!(v.phase, KaraokePhase::Idle);
        assert_eq!(v.next, KaraokeNext::None);
        assert_eq!(v.streaming_progress, None);
        assert!(!v.saved);
        assert_eq!(v.loaded_model, None);
        assert_eq!(v.cache_entries, 0);
        assert_eq!(v.cache_bytes, 0);
        assert_eq!(v.saved_entries, 0);
        assert_eq!(v.saved_bytes, 0);
        assert!(!v.available);
        assert!(!v.local_runtime);
        assert_eq!(v.source, None);
        assert_eq!(v.active_bytes, 0);
        assert_eq!(v.peer_name, None);
    }

    #[test]
    fn karaoke_cache_mb_clamp_and_model_pref_serde_round_trip() {
        assert_eq!(clamp_karaoke_cache_mb(0), KARAOKE_CACHE_MB_OFF);
        assert_eq!(clamp_karaoke_cache_mb(64), 128);
        assert_eq!(clamp_karaoke_cache_mb(1024), 1024);
        assert_eq!(clamp_karaoke_cache_mb(99_999), KARAOKE_CACHE_MB_MAX);
        assert_eq!(clamp_karaoke_cache_mb(KARAOKE_CACHE_MB_UNLIMITED), KARAOKE_CACHE_MB_UNLIMITED);

        for pref in [StemModelPref::Auto, StemModelPref::RoFormerOnly, StemModelPref::KimOnly] {
            let json = serde_json::to_string(&pref).unwrap();
            let back: StemModelPref = serde_json::from_str(&json).unwrap();
            assert_eq!(back, pref);
        }
        assert_eq!(serde_json::to_string(&StemModelPref::Auto).unwrap(), "\"auto\"");
        assert_eq!(serde_json::to_string(&StemModelPref::RoFormerOnly).unwrap(), "\"ro_former_only\"");
        assert_eq!(serde_json::to_string(&StemModelPref::KimOnly).unwrap(), "\"kim_only\"");
    }
}
