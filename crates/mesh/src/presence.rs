//! What a device tells the others of itself while they are connected: its
//! name, kind and version, its library disk, and what it plays with the
//! clock of the position (a remote extrapolates the progress itself); how
//! its copies of the library come along; the ring holder also what each
//! device is to store, and any device whose copies the owner paused there.

use nikgob_view::{
    ApiActor, MeshCopy, MeshKind, MeshPeerUpdate, MeshPlaying, MeshProfile, MeshScope, MeshStorage,
    MeshTransfer, PlaylistId, Status, SyncedGuestToken, TrackRow, ViewState,
};
use serde::{Deserialize, Serialize};

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Presence {
    pub name: String,
    pub kind: MeshKind,
    pub version: String,
    /// Remote self-update capability and status of this device (absent on older builds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update: Option<MeshPeerUpdate>,
    /// Accepts key requests, graceful disconnects and unknown control frames.
    #[serde(default, skip_serializing_if = "is_false")]
    pub ctl_ext: bool,
    /// Best-effort goodbye for peers without control extensions.
    #[serde(default, skip_serializing_if = "is_false")]
    pub leaving: bool,
    pub storage: Option<MeshStorage>,
    /// What this device's replica plan gives it and how much of that it
    /// holds now (none: it keeps no copies, or has no plan yet).
    #[serde(default)]
    pub copy: Option<MeshCopy>,
    pub playing: Option<MeshPlaying>,
    /// This device pulling the library's files (none: nothing to pull).
    #[serde(default)]
    pub transfer: Option<MeshTransfer>,
    /// This device holds the ring: what it gives the devices to store is
    /// what they store (subject to per-device Last-Write-Wins timestamps).
    #[serde(default)]
    pub holder: bool,
    /// What each owner's device stores (advertised by the holder for all
    /// owner devices, and by any owner device for itself).
    #[serde(default)]
    pub assign: Vec<Assigned>,
    /// The devices whose pulls the owner paused here.
    #[serde(default)]
    pub pause: Vec<String>,
    /// Reachable mesh addresses of this device (LAN + Tailscale) so peers
    /// can connect across VPNs / Tailscale.
    #[serde(default)]
    pub addrs: Vec<String>,
    /// Known reachable addresses of other owner devices gossiped across peers.
    #[serde(default)]
    pub peer_addrs: Vec<(String, Vec<String>)>,
    /// Revision hash of this device's local sync change log (absent on older
    /// builds or when sync is unavailable).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_rev: Option<u64>,
    /// Paired Guest TV tokens (hashes only, never plaintext secrets) gossiped
    /// among owner devices so a TV can seamlessly fail over across Pi, PC, and Phone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub guest_tokens: Vec<SyncedGuestToken>,
    /// True when this device runs local ONNX vocal separation and can serve
    /// `/v1/stems/...` offload jobs for paired owner devices (e.g. Android).
    #[serde(default, skip_serializing_if = "is_false")]
    pub stems: bool,
}

/// What a device stores: its profile, pins for «Избранное», and the unix ms
/// timestamp when this assignment was last modified (0 for legacy builds).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Assigned {
    pub node: String,
    pub profile: MeshProfile,
    #[serde(default)]
    pub liked: bool,
    #[serde(default)]
    pub playlists: Vec<PlaylistId>,
    #[serde(default)]
    pub updated_ms: i64,
}

/// A transfer's bytes that moved this far are told at once (the heartbeat
/// carries smaller steps).
pub const TRANSFER_STEP: u64 = 16 << 20;

/// A position that drifted further than this from where the last report
/// puts it is a change (a seek); closer, the clock says it.
pub const JUMP_MS: i64 = 1500;

/// Every credited name of a track (its display line when it has none).
fn artists_of(t: &TrackRow) -> Vec<String> {
    let mut artists: Vec<String> = t.artists.0.iter().map(|n| n.name.clone()).filter(|n| !n.trim().is_empty()).collect();
    if artists.is_empty() && !t.artist.trim().is_empty() {
        artists.push(t.artist.clone());
    }
    artists
}

fn ms(d: std::time::Duration) -> i64 {
    i64::try_from(d.as_millis()).unwrap_or(i64::MAX)
}

/// This device's presence from its view at `now_ms`. While its window
/// drives another device, the view's player is that device's: this one
/// tells of its own zone, parked (paused).
pub fn of_view(st: &ViewState, name: &str, kind: MeshKind, version: &str, now_ms: i64) -> Presence {
    let p = &st.player;
    let playing = match (p.status, p.current.as_ref()) {
        _ if st.target.is_some() => st.parked.as_ref().and_then(|z| {
            z.current.as_ref().map(|t| MeshPlaying {
                title: t.title.clone(),
                artists: artists_of(t),
                paused: true,
                position_ms: ms(z.position),
                at_ms: now_ms,
                rate: 0.0,
                duration_ms: t.duration.map(ms),
            })
        }),
        (Status::Stopped, _) | (_, None) => None,
        (status, Some(t)) => {
            let playing = status == Status::Playing && p.rate > 0.0;
            Some(MeshPlaying {
                title: t.title.clone(),
                artists: artists_of(t),
                paused: !playing,
                position_ms: ms(p.position_now()),
                at_ms: now_ms,
                rate: if playing { p.rate.max(0.0) } else { 0.0 },
                duration_ms: p.duration.or(t.duration).map(ms),
            })
        }
    };
    let s = &st.downloads.storage;
    let storage = s.known.then(|| MeshStorage { used: s.music(), free: s.disks.first().map_or(0, |d| d.free) });
    let holder = st.mesh.ring_holder;
    let is_owner = st.mesh.paired && st.mesh.this.scope == MeshScope::Owner;
    let mut assign: Vec<Assigned> = if holder || is_owner {
        st.mesh
            .nodes
            .iter()
            .filter(|n| n.scope == MeshScope::Owner)
            .map(|n| Assigned {
                node: n.id.clone(),
                profile: n.profile,
                liked: n.pins.liked,
                playlists: n.pins.playlists.clone(),
                updated_ms: n.profile_updated_ms,
            })
            .collect()
    } else {
        Vec::new()
    };
    if !st.mesh.this.id.is_empty()
        && st.mesh.this.scope == MeshScope::Owner
        && !assign.iter().any(|a| a.node == st.mesh.this.id)
    {
        assign.push(Assigned {
            node: st.mesh.this.id.clone(),
            profile: st.mesh.this.profile,
            liked: st.mesh.this.pins.liked,
            playlists: st.mesh.this.pins.playlists.clone(),
            updated_ms: st.mesh.this.profile_updated_ms,
        });
    }
    let guest_tokens: Vec<SyncedGuestToken> = st
        .api
        .tokens
        .iter()
        .filter(|t| {
            t.actor == ApiActor::Guest
                && !nikgob_view::is_mcp_token(&t.name)
                && !t.id.is_empty()
                && !t.hash.is_empty()
                && !st.api.pending_token_ids.iter().any(|p| p == &t.id)
        })
        .map(|t| SyncedGuestToken {
            id: t.id.clone(),
            name: t.name.clone(),
            hash: t.hash.clone(),
            preset: t.preset,
            created_ms: t.created_ms,
            revoked: t.revoked,
        })
        .collect();
    Presence {
        name: name.to_owned(),
        kind,
        version: version.to_owned(),
        update: Some(st.update.peer_update()),
        ctl_ext: true,
        leaving: false,
        storage,
        copy: None,
        playing,
        transfer: None,
        holder,
        assign,
        pause: Vec::new(),
        addrs: Vec::new(),
        peer_addrs: Vec::new(),
        sync_rev: None,
        guest_tokens,
        stems: st.karaoke.local_runtime,
    }
}

/// Whether a transfer changed enough to tell at once: begun or ended, its
/// total, its pause, a stop or a start, or bytes past [`TRANSFER_STEP`]
/// (or a fiftieth of the whole).
pub fn transfer_differs(old: &Option<MeshTransfer>, new: &Option<MeshTransfer>) -> bool {
    match (old, new) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            a.total != b.total
                || a.paused != b.paused
                || (a.speed == 0) != (b.speed == 0)
                || a.done.abs_diff(b.done) >= (b.total / 50).max(TRANSFER_STEP)
        }
        _ => true,
    }
}

fn clean_rate(rate: f32) -> f64 {
    if rate.is_finite() { f64::from(rate.clamp(0.0, 4.0)) } else { 0.0 }
}

/// Where `p` puts the position at `now_ms`.
pub fn position_at(p: &MeshPlaying, now_ms: i64) -> i64 {
    let elapsed = now_ms.saturating_sub(p.at_ms) as f64;
    let delta = elapsed * clean_rate(p.rate);
    let delta_i64 = if delta.is_finite() {
        delta.clamp(i64::MIN as f64, i64::MAX as f64) as i64
    } else {
        0
    };
    p.position_ms.saturating_add(delta_i64)
}

/// Whether `new` says something `old` does not (the position moving on
/// with its clock is nothing new).
pub fn differs(old: &Presence, new: &Presence) -> bool {
    if old.name != new.name || old.kind != new.kind || old.version != new.version || old.storage != new.storage || old.copy != new.copy {
        return true;
    }
    if old.ctl_ext != new.ctl_ext
        || old.update != new.update
        || old.leaving != new.leaving
        || old.holder != new.holder
        || old.assign != new.assign
        || old.pause != new.pause
        || old.addrs != new.addrs
        || old.peer_addrs != new.peer_addrs
        || old.sync_rev != new.sync_rev
        || old.guest_tokens != new.guest_tokens
        || old.stems != new.stems
        || transfer_differs(&old.transfer, &new.transfer)
    {
        return true;
    }
    match (&old.playing, &new.playing) {
        (None, None) => false,
        (Some(a), Some(b)) => {
            a.title != b.title
                || a.artists != b.artists
                || a.paused != b.paused
                || (clean_rate(a.rate) - clean_rate(b.rate)).abs() > 0.01
                || a.duration_ms != b.duration_ms
                || position_at(a, b.at_ms).abs_diff(b.position_ms) > JUMP_MS as u64
        }
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_presence_is_optional_and_forward_compatible() {
        use nikgob_view::MeshPeerUpdateStatus as State;

        assert!(serde_json::to_value(Presence::default()).unwrap().get("update").is_none());
        let legacy = serde_json::json!({"name":"Pi", "kind":MeshKind::Pi, "version":"0.2.4"});
        let old: Presence = serde_json::from_value(legacy.clone()).unwrap();
        assert_eq!(old.update, None);
        let mut current = of_view(&ViewState::default(), "Pi", MeshKind::Pi, "0.2.9", 0);
        assert_eq!(current.update, Some(MeshPeerUpdate::default()));
        for status in [
            State::Idle, State::Checking, State::UpToDate,
            State::Available { version: "1".into() },
            State::Downloading { version: "1".into(), percent: None },
            State::Downloading { version: "1".into(), percent: Some(50) },
            State::Deferred { version: "1".into() },
            State::Installing { version: "1".into() },
            State::Error { message: "failed".into() },
        ] {
            let previous = current.clone();
            current.update = Some(MeshPeerUpdate { can_update: true, auto_update: true, status });
            assert!(differs(&previous, &current));
            let decoded: Presence = serde_json::from_value(serde_json::to_value(&current).unwrap()).unwrap();
            assert_eq!(decoded, current);
            assert!(!differs(&decoded, &current));
        }
        let mut future = legacy;
        future["update"] = serde_json::json!({"status":{"state":"verifying"}});
        let decoded: Presence = serde_json::from_value(future).unwrap();
        assert_eq!(decoded.update.unwrap().status, State::Unknown);
    }

    #[test]
    fn control_capabilities_are_optional_and_changes_are_published() {
        let legacy = serde_json::to_value(Presence::default()).unwrap();
        assert!(legacy.get("ctl_ext").is_none() && legacy.get("leaving").is_none());
        let old: Presence = serde_json::from_value(legacy).unwrap();
        assert!(!old.ctl_ext && !old.leaving);
        let current = of_view(&ViewState::default(), "PC", MeshKind::Pc, "0.2.6", 0);
        assert!(current.ctl_ext && !current.leaving);
        assert!(differs(&old, &Presence { ctl_ext: true, ..old.clone() }));
        let bye = Presence { leaving: true, ..current.clone() };
        assert!(differs(&current, &bye));
        let back: Presence = serde_json::from_slice(&serde_json::to_vec(&bye).unwrap()).unwrap();
        assert_eq!(back, bye);
    }

    fn playing(pos: i64, at: i64, rate: f32) -> Presence {
        Presence {
            name: "Pi".into(),
            playing: Some(MeshPlaying { title: "T".into(), artists: vec!["A".into()], paused: rate == 0.0, position_ms: pos, at_ms: at, rate, duration_ms: Some(200_000) }),
            ..Presence::default()
        }
    }

    #[test]
    fn the_clock_moving_on_is_no_change_but_a_seek_is() {
        let a = playing(10_000, 1_000_000, 1.0);
        assert!(!differs(&a, &playing(15_000, 1_005_000, 1.0)), "five seconds later, five seconds on");
        assert!(differs(&a, &playing(60_000, 1_005_000, 1.0)), "a seek");
        assert!(differs(&a, &playing(15_000, 1_005_000, 0.0)), "paused");
        assert!(differs(&a, &Presence { playing: None, ..a.clone() }), "stopped");
        assert!(differs(&a, &Presence { name: "Кухня".into(), ..a.clone() }));
        assert_eq!(position_at(a.playing.as_ref().unwrap(), 1_002_000), 12_000);
    }

    #[test]
    fn the_view_says_what_plays() {
        let mut st = ViewState::default();
        assert_eq!(of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).playing, None);
        st.player.status = Status::Paused;
        st.player.current = Some(nikgob_view::TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Band".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        });
        let p = of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).playing.unwrap();
        assert_eq!(p.title, "Song");
        assert_eq!(p.artists, vec!["Band".to_owned()]);
        assert!(p.paused);
        assert_eq!(p.rate, 0.0);

        // Driving another device: the player is that one's; this device
        // tells of its own zone, parked.
        st.player.status = Status::Playing;
        st.player.rate = 1.0;
        st.target = Some(nikgob_view::RemoteTarget {
            node_id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            link: nikgob_view::RemoteLink::Live,
            volume: 1.0,
            muted: false,
            how: nikgob_view::RemoteHow::Transferred,
        });
        assert_eq!(of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).playing, None, "nothing parked");
        let mut own = st.player.current.clone().unwrap();
        own.title = "Own".into();
        st.parked = Some(nikgob_view::ParkedView { current: Some(own), position: std::time::Duration::from_secs(7) });
        let p = of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).playing.unwrap();
        assert_eq!((p.title.as_str(), p.paused, p.position_ms, p.rate), ("Own", true, 7_000, 0.0));
    }

    #[test]
    fn stalled_playback_with_zero_rate_is_advertised_as_paused() {
        let mut st = ViewState::default();
        st.player.status = Status::Playing;
        st.player.rate = 0.0;
        st.player.current = Some(nikgob_view::ZoneTrack {
            id: nikgob_view::TrackId::new(),
            title: "Stalled".into(),
            artist: "Band".into(),
            album: None,
            duration_ms: Some(120_000),
            liked: false,
        }.row());
        let stalled = of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).playing.unwrap();
        assert!(stalled.paused);
        assert_eq!(stalled.rate, 0.0);

        st.player.rate = 1.0;
        let active = of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).playing.unwrap();
        assert!(!active.paused);
        assert_eq!(active.rate, 1.0);
    }

    /// The ring holder tells what each owner device stores (a guest
    /// nothing); another device tells nothing of that.
    #[test]
    fn the_holder_gives_the_devices_their_profiles() {
        let mut st = ViewState::default();
        let list = PlaylistId::new();
        st.mesh.nodes = vec![
            nikgob_view::MeshNodeView {
                id: "phone".into(),
                profile: MeshProfile::Favorites { cap_bytes: 8 << 30 },
                pins: nikgob_view::MeshPins { liked: true, playlists: vec![list] },
                ..nikgob_view::MeshNodeView::default()
            },
            nikgob_view::MeshNodeView { id: "tv".into(), scope: MeshScope::Guest, ..nikgob_view::MeshNodeView::default() },
        ];
        assert!(of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1).assign.is_empty(), "not the holder");
        st.mesh.ring_holder = true;
        let p = of_view(&st, "PC", MeshKind::Pc, "0.0.5", 1);
        assert!(p.holder);
        assert_eq!(
            p.assign,
            vec![Assigned { node: "phone".into(), profile: MeshProfile::Favorites { cap_bytes: 8 << 30 }, liked: true, playlists: vec![list], updated_ms: 0 }]
        );
        let back: Presence = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back, p);
        let old: Presence = serde_json::from_str(r#"{"name":"Pi","kind":"pi","version":"0.0.4","storage":null,"playing":null}"#).unwrap();
        assert!(old.assign.is_empty() && old.transfer.is_none() && old.copy.is_none(), "a device of an older version");
    }

    /// What a device's plan gives it and how much of it it holds goes out
    /// with its presence; a presence without it (an older build) still parses.
    #[test]
    fn a_devices_plan_progress_survives_json() {
        let p = Presence { copy: Some(MeshCopy { done: 14 << 30, goal: 16 << 30 }), ..Presence::default() };
        let back: Presence = serde_json::from_str(&serde_json::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.copy, Some(MeshCopy { done: 14 << 30, goal: 16 << 30 }));
        let old: Presence = serde_json::from_str(r#"{"name":"Pi","kind":"pi","version":"0.0.4","storage":null,"playing":null}"#).unwrap();
        assert_eq!(old.copy, None, "a device of an older version");
        assert!(differs(&Presence::default(), &p), "the progress is news");
    }

    #[test]
    fn a_transfer_is_told_when_it_moved_enough() {
        let t = |done: u64, speed: u64| Some(MeshTransfer { done, total: 10 << 30, paused: false, speed });
        assert!(!transfer_differs(&t(0, 5), &t(100 << 20, 5)), "under a fiftieth of ten gigabytes");
        assert!(transfer_differs(&t(0, 5), &t(300 << 20, 5)));
        assert!(transfer_differs(&t(0, 5), &t(0, 0)), "it stopped");
        assert!(transfer_differs(&None, &t(0, 0)));
        assert!(transfer_differs(&t(0, 0), &None));
        let p = Presence { transfer: t(0, 5), ..Presence::default() };
        assert!(differs(&p, &Presence { pause: vec!["pi".into()], ..p.clone() }));
    }

    #[test]
    fn sync_rev_is_optional_and_triggers_presence_diff() {
        let base = Presence::default();
        let json_none = serde_json::to_string(&base).unwrap();
        assert!(!json_none.contains("sync_rev"), "omitted when None: {json_none}");
        let with_rev = Presence { sync_rev: Some(42), ..base.clone() };
        let json_some = serde_json::to_string(&with_rev).unwrap();
        let back: Presence = serde_json::from_str(&json_some).unwrap();
        assert_eq!(back.sync_rev, Some(42));
        let legacy: Presence = serde_json::from_str(r#"{"name":"Pi","kind":"pi","version":"0.0.4","storage":null,"playing":null}"#).unwrap();
        assert_eq!(legacy.sync_rev, None);
        assert!(differs(&base, &with_rev));
        assert!(differs(&with_rev, &Presence { sync_rev: Some(43), ..base }));
        assert!(!differs(&with_rev, &with_rev));
    }

    #[test]
    fn any_paired_owner_broadcasts_assign_while_keeping_holder_flag_accurate() {
        let mut st = ViewState::default();
        st.mesh.paired = true;
        st.mesh.ring_holder = false;
        st.mesh.this.id = "laptop".into();
        st.mesh.this.scope = MeshScope::Owner;
        st.mesh.this.profile = MeshProfile::Library;
        st.mesh.this.profile_updated_ms = 200;
        st.mesh.nodes = vec![
            nikgob_view::MeshNodeView {
                id: "pi".into(),
                scope: MeshScope::Owner,
                profile: MeshProfile::Full,
                profile_updated_ms: 150,
                ..nikgob_view::MeshNodeView::default()
            },
            nikgob_view::MeshNodeView {
                id: "tv".into(),
                scope: MeshScope::Guest,
                ..nikgob_view::MeshNodeView::default()
            },
        ];
        let p = of_view(&st, "Laptop", MeshKind::Pc, "0.2.4", 1);
        assert!(!p.holder, "holder flag stays false for soft-migration detection");
        assert_eq!(p.assign.len(), 2);
        assert!(p.assign.iter().any(|a| a.node == "pi" && a.profile == MeshProfile::Full && a.updated_ms == 150));
        assert!(p.assign.iter().any(|a| a.node == "laptop" && a.profile == MeshProfile::Library && a.updated_ms == 200));

        // A paired Guest broadcasts no assignments at all.
        st.mesh.this.scope = MeshScope::Guest;
        let gp = of_view(&st, "TV", MeshKind::Tv, "0.2.4", 1);
        assert!(!gp.holder);
        assert!(gp.assign.is_empty());
    }

    #[test]
    fn localhost_mcp_guest_tokens_are_excluded_from_mesh_tv_gossip() {
        let mut st = ViewState::default();
        st.api.tokens = vec![
            nikgob_view::ApiTokenView {
                id: "tv_1".into(),
                name: "Living Room TV".into(),
                preset: nikgob_core::settings::ApiPreset::Full,
                actor: ApiActor::Guest,
                created_ms: 100,
                last_used_ms: None,
                revoked: false,
                hash: "aa".repeat(32),
            },
            nikgob_view::ApiTokenView {
                id: "mcp_1".into(),
                name: nikgob_view::mcp_token_name("Claude Desktop"),
                preset: nikgob_core::settings::ApiPreset::Control,
                actor: ApiActor::Guest,
                created_ms: 200,
                last_used_ms: None,
                revoked: false,
                hash: "bb".repeat(32),
            },
        ];
        let p = of_view(&st, "PC", MeshKind::Pc, "0.2.6", 1);
        let ids: Vec<&str> = p.guest_tokens.iter().map(|t| t.id.as_str()).collect();
        assert_eq!(ids, vec!["tv_1"]);
    }

    #[test]
    fn position_at_and_differs_survive_malicious_rates_and_extreme_timestamps() {
        let extreme = MeshPlaying {
            title: "T".into(),
            artists: vec!["A".into()],
            paused: false,
            position_ms: i64::MAX - 10,
            duration_ms: Some(180_000),
            at_ms: i64::MIN,
            rate: f32::INFINITY,
        };
        assert_eq!(position_at(&extreme, i64::MAX), i64::MAX - 10);

        let huge = MeshPlaying { rate: 1e38, ..extreme.clone() };
        let pos = position_at(&huge, i64::MAX);
        assert_eq!(pos, i64::MAX);

        let nan = MeshPlaying { rate: f32::NAN, position_ms: 5_000, at_ms: 1_000, ..extreme };
        assert_eq!(position_at(&nan, 2_000), 5_000);

        let mut p1 = Presence::default();
        p1.playing = Some(huge);
        let mut p2 = Presence::default();
        p2.playing = Some(MeshPlaying {
            title: "T".into(),
            artists: vec!["A".into()],
            paused: false,
            position_ms: i64::MIN,
            duration_ms: Some(180_000),
            at_ms: i64::MAX,
            rate: 1.0,
        });
        assert!(differs(&p1, &p2));
    }
}
