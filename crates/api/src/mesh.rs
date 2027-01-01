//! Mesh status, pinning, guest-scope control, playback speed/pitch (`track_fx`),
//! stored lyrics phrase search, and multi-source clue identification routes.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use utoipa::ToSchema;

use nikgob_core::model::{PlaylistId, TrackId};
use nikgob_core::settings::KeepMasters;
use nikgob_core::streaming::StreamTrack;
use nikgob_library::Library;
use nikgob_view::{
    ApiActor, ApiPreset, Command, FAVORITES_CAP_DEFAULT, LIKED_PLAYLIST, MeshNodeView, MeshPins,
    MeshProfile, MeshScope, MeshView, PrefPatch, SPEED_MAX, SPEED_MIN, SpeedVariant,
};

use crate::Shared;
use crate::auth::Caller;
use crate::discover::services_of;
use crate::error::{ApiError, Json, body, query_value};
use crate::library::{LIKED_ID, blocking, db};
use crate::mutate::{Destructive, DoneAnswer};
use crate::outputs::{self, NodePick};
use crate::state::PlayerState;

/// Timeout for each streaming service search during clue identification.
const IDENTIFY_WAIT: Duration = Duration::from_secs(12);
/// Maximum pinned playlists applied without interactive confirmation.
pub const PIN_PLAYLISTS_LIMIT: usize = 5;
/// Maximum playlist IDs accepted per array in a single `POST /v1/mesh/pins` request.
pub const MAX_PIN_PLAYLISTS_INPUT: usize = 100;
/// Fallback byte estimate per track without a known local file size (5 MB).
const EST_TRACK_BYTES: u64 = 5 * 1024 * 1024;

// ---------------------------------------------------------------- lyrics search

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct LyricsHit {
    pub track_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub album_id: Option<String>,
    pub duration_ms: Option<i64>,
    pub liked: bool,
    pub local: bool,
    pub source: String,
    pub snippet: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct LyricsSearchAnswer {
    pub query: String,
    pub total: usize,
    pub hits: Vec<LyricsHit>,
}

fn row_artists(r: &nikgob_library::TrackRow) -> Vec<String> {
    let names: Vec<String> = r
        .credit
        .0
        .iter()
        .map(|p| p.name.clone())
        .filter(|n| !n.trim().is_empty())
        .collect();
    if names.is_empty() && !r.artist.trim().is_empty() {
        vec![r.artist.clone()]
    } else {
        names
    }
}

/// Searches locally stored lyrics by phrase.
#[utoipa::path(
    get,
    path = "/v1/lyrics/search",
    operation_id = "lyrics_search_phrase",
    tag = "library",
    params(
        ("q" = String, Query, description = "Lyric phrase or line fragment to find"),
        ("limit" = Option<u32>, Query, description = "Maximum matches, 1–50, 10 by default"),
    ),
    responses((status = 200, body = LyricsSearchAnswer), (status = 400, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn lyrics_search(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    RawQuery(raw): RawQuery,
) -> Result<Json<LyricsSearchAnswer>, ApiError> {
    let raw = raw.as_deref();
    let guest = caller.actor == nikgob_view::ApiActor::Guest;
    let q = query_value(raw, "q")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("The q parameter is required"))?;
    let limit = query_value(raw, "limit")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(10)
        .clamp(1, 50);
    let lib = sh.lib.clone();
    let q_for_db = q.clone();
    let hits = blocking(move || {
        let found = lib.search_lyrics_phrase(&q_for_db, limit).map_err(db)?;
        let ids: Vec<TrackId> = found.iter().map(|h| h.track_id).collect();
        let rows = lib.get_track_rows(&ids).map_err(db)?;
        let mut out = Vec::with_capacity(found.len());
        for h in found {
            if let Some(r) = rows.get(&h.track_id) {
                out.push(LyricsHit {
                    track_id: r.id.to_string(),
                    title: r.title.clone(),
                    artists: row_artists(r),
                    album: r.album.clone(),
                    album_id: r.release_id.map(|id| id.to_string()),
                    duration_ms: r.duration_ms.map(i64::from),
                    liked: if guest { false } else { r.liked },
                    local: r.has_local,
                    source: h.source,
                    snippet: h.snippet,
                });
            }
        }
        Ok(out)
    })
    .await?;
    let total = hits.len();
    Ok(Json(LyricsSearchAnswer { query: q, total, hits }))
}

// ---------------------------------------------------------------- identify by clue

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IdentifyCandidate {
    /// Library track id (when in library) or `service:id`.
    pub id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: Option<String>,
    pub duration_ms: Option<i64>,
    /// Where the clue matched: `local_lyrics`, `library`, or `service:<name>`.
    pub match_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    pub in_library: bool,
    pub library_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IdentifyServiceError {
    pub service: String,
    pub error: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct IdentifyAnswer {
    pub clue: String,
    pub candidates: Vec<IdentifyCandidate>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub service_errors: Vec<IdentifyServiceError>,
}

fn candidate_dedup_key(title: &str, artists: &[String]) -> (String, String) {
    let norm = |s: &str| {
        s.chars()
            .flat_map(char::to_lowercase)
            .map(|c| if c == 'ё' { 'е' } else if c.is_alphanumeric() { c } else { ' ' })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let a = artists.first().map(|s| norm(s)).unwrap_or_default();
    (norm(title), a)
}

/// Identifies candidate tracks from a loose clue using local lyrics, local
/// library search, and connected streaming services.
#[utoipa::path(
    get,
    path = "/v1/discover/identify",
    operation_id = "discover_identify_by_clue",
    tag = "discover",
    params(
        ("clue" = String, Query, description = "Remembered lyrics fragment, partial title, artist hint, or mood clue"),
        ("services" = Option<String>, Query, description = "Comma-separated streaming services to also query"),
        ("limit" = Option<u32>, Query, description = "Maximum candidates, 1–20, 8 by default"),
    ),
    responses((status = 200, body = IdentifyAnswer), (status = 400, body = crate::error::ErrorBody), (status = 429, body = crate::error::ErrorBody)),
    security(("bearer" = []))
)]
pub async fn discover_identify(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    RawQuery(raw): RawQuery,
) -> Result<Json<IdentifyAnswer>, ApiError> {
    let raw = raw.as_deref();
    let clue = query_value(raw, "clue")
        .or_else(|| query_value(raw, "q"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("The clue parameter is required"))?;
    let limit = query_value(raw, "limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(8)
        .clamp(1, 20);
    let asked_services = services_of(query_value(raw, "services").as_deref())?;

    // 1) Local lyrics + local library lookup first (fast, offline-capable).
    let lib = sh.lib.clone();
    let clue_local = clue.clone();
    let local_limit = limit as u32;
    let mut candidates = blocking(move || {
        let mut out: Vec<IdentifyCandidate> = Vec::new();
        let mut seen_ids: HashSet<TrackId> = HashSet::new();

        let lyric_hits = lib.search_lyrics_phrase(&clue_local, local_limit).map_err(db)?;
        let lyric_ids: Vec<TrackId> = lyric_hits.iter().map(|h| h.track_id).collect();
        let lyric_rows = lib.get_track_rows(&lyric_ids).map_err(db)?;
        for h in lyric_hits {
            if let Some(r) = lyric_rows.get(&h.track_id)
                && seen_ids.insert(r.id)
            {
                out.push(IdentifyCandidate {
                    id: r.id.to_string(),
                    title: r.title.clone(),
                    artists: row_artists(r),
                    album: r.album.clone(),
                    duration_ms: r.duration_ms.map(i64::from),
                    match_kind: "local_lyrics".to_owned(),
                    snippet: Some(h.snippet),
                    in_library: true,
                    library_id: Some(r.id.to_string()),
                });
            }
        }

        let search = lib.search(&clue_local, local_limit).map_err(db)?;
        for r in search.tracks {
            if out.len() >= limit {
                break;
            }
            if seen_ids.insert(r.id) {
                out.push(IdentifyCandidate {
                    id: r.id.to_string(),
                    title: r.title.clone(),
                    artists: row_artists(&r),
                    album: r.album.clone(),
                    duration_ms: r.duration_ms.map(i64::from),
                    match_kind: "library".to_owned(),
                    snippet: None,
                    in_library: true,
                    library_id: Some(r.id.to_string()),
                });
            }
        }
        Ok(out)
    })
    .await?;

    // 2) Connected streaming services (best effort: never fails if offline/unconnected).
    let mut service_errors = Vec::new();
    let ready: Vec<_> = asked_services
        .iter()
        .filter_map(|s| sh.rt.service(*s).map(|svc| (*s, svc)))
        .collect();
    if !ready.is_empty() && candidates.len() < limit {
        let mut allowed_svcs = Vec::new();
        for item in ready {
            if sh.lookup_allowed(&caller).is_ok() {
                allowed_svcs.push(item);
            } else {
                service_errors.push(IdentifyServiceError {
                    service: item.0.as_str().to_owned(),
                    error: "rate_limited".to_owned(),
                });
            }
        }
        if !allowed_svcs.is_empty() {
            let asks = allowed_svcs.into_iter().map(|(service, svc)| {
                let q = clue.clone();
                async move {
                    let r = match tokio::time::timeout(IDENTIFY_WAIT, svc.search(&q)).await {
                        Ok(Ok(r)) => Ok(r),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err("no answer in time".to_owned()),
                    };
                    (service, r)
                }
            });
            let answers = futures_util::future::join_all(asks).await;
            let mut seen_stream: Vec<StreamTrack> = Vec::new();
            for (_, res) in &answers {
                if let Ok(found) = res {
                    seen_stream.extend(found.tracks.iter().take(limit).cloned());
                }
            }
            if !seen_stream.is_empty() {
                {
                    let mut seen = sh.seen.lock();
                    for t in &seen_stream {
                        seen.keep(t);
                    }
                }
                let _ = sh.run(vec![Command::ApiKnow(seen_stream)]).await;
            }
            let lib = sh.lib.clone();
            let online = blocking(move || {
                let mut rows = Vec::new();
                let mut errs = Vec::new();
                for (service, res) in answers {
                    match res {
                        Ok(found) => {
                            for t in found.tracks.into_iter().take(limit) {
                                let lib_id = lib.track_for_stream(&t).ok().flatten();
                                let in_library =
                                    lib_id.is_some_and(|id| lib.track_in_library(id).ok().flatten().unwrap_or(false));
                                let artists: Vec<String> = t
                                    .artists
                                    .iter()
                                    .map(|a| a.name.clone())
                                    .filter(|n| !n.trim().is_empty())
                                    .collect();
                                rows.push(IdentifyCandidate {
                                    id: t.id.to_string(),
                                    title: t.title,
                                    artists,
                                    album: t.album.map(|a| a.title),
                                    duration_ms: t.duration_ms.and_then(|d| i64::try_from(d).ok()),
                                    match_kind: format!("service:{}", service.as_str()),
                                    snippet: None,
                                    in_library,
                                    library_id: lib_id.map(|id| id.to_string()),
                                });
                            }
                        }
                        Err(error) => errs.push(IdentifyServiceError {
                            service: service.as_str().to_owned(),
                            error,
                        }),
                    }
                }
                Ok((rows, errs))
            })
            .await?;
            service_errors.extend(online.1);
            let mut seen_keys: HashSet<(String, String)> = candidates
                .iter()
                .map(|c| candidate_dedup_key(&c.title, &c.artists))
                .collect();
            let mut seen_lib_ids: HashSet<String> = candidates
                .iter()
                .filter_map(|c| c.library_id.clone())
                .collect();
            for cand in online.0 {
                if candidates.len() >= limit {
                    break;
                }
                if cand.library_id.as_ref().is_some_and(|id| seen_lib_ids.contains(id)) {
                    continue;
                }
                let key = candidate_dedup_key(&cand.title, &cand.artists);
                if !seen_keys.insert(key) {
                    continue;
                }
                if let Some(id) = &cand.library_id {
                    seen_lib_ids.insert(id.clone());
                }
                candidates.push(cand);
            }
        }
    }

    candidates.truncate(limit);
    Ok(Json(IdentifyAnswer {
        clue,
        candidates,
        service_errors,
    }))
}

// ---------------------------------------------------------------- mesh status

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshStorageOut {
    pub used_bytes: u64,
    pub free_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshCopyOut {
    pub done_bytes: u64,
    pub goal_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshTransferOut {
    pub done_bytes: u64,
    pub total_bytes: u64,
    pub paused: bool,
    pub speed_bps: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshPlayingOut {
    pub title: String,
    pub artists: Vec<String>,
    pub paused: bool,
    pub position_ms: i64,
    pub duration_ms: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshPinsOut {
    pub liked: bool,
    pub playlists: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshNodeOut {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub scope: String,
    pub online: bool,
    pub last_seen_ms: Option<i64>,
    pub addr: Option<String>,
    pub version: Option<String>,
    pub profile: String,
    pub storage: Option<MeshStorageOut>,
    pub copy: Option<MeshCopyOut>,
    pub transfer: Option<MeshTransferOut>,
    pub pins: MeshPinsOut,
    pub playing: Option<MeshPlayingOut>,
    pub sync_off: bool,
    pub sync_running: bool,
    pub sync_last_ms: Option<i64>,
    pub sync_conflicts: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshNearbyOut {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub addr: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshStatusAnswer {
    pub enabled: bool,
    pub running: bool,
    pub paired: bool,
    pub solo_empty: bool,
    pub ring_holder: bool,
    pub awaiting_ring_key: bool,
    pub online_holders: Vec<String>,
    pub keep_masters: String,
    pub target_node_id: Option<String>,
    pub this: MeshNodeOut,
    pub nodes: Vec<MeshNodeOut>,
    pub nearby: Vec<MeshNearbyOut>,
}

fn keep_masters_key(k: KeepMasters) -> &'static str {
    match k {
        KeepMasters::Always => "always",
        KeepMasters::AfterOne => "after1",
        KeepMasters::AfterTwo => "after2",
    }
}

fn node_out(n: &MeshNodeView, now_ms: i64) -> MeshNodeOut {
    MeshNodeOut {
        id: n.id.clone(),
        name: n.name.clone(),
        kind: n.kind.key().to_owned(),
        scope: n.scope.key().to_owned(),
        online: n.online,
        last_seen_ms: n.last_seen_ms,
        addr: n.addr.clone(),
        version: n.version.clone(),
        profile: n.profile.key(),
        storage: n.storage.map(|s| MeshStorageOut {
            used_bytes: s.used,
            free_bytes: s.free,
        }),
        copy: n.copy.map(|c| MeshCopyOut {
            done_bytes: c.done,
            goal_bytes: c.goal,
        }),
        transfer: n.transfer.map(|t| MeshTransferOut {
            done_bytes: t.done,
            total_bytes: t.total,
            paused: t.paused,
            speed_bps: t.speed,
        }),
        pins: MeshPinsOut {
            liked: n.pins.liked,
            playlists: n.pins.playlists.iter().map(ToString::to_string).collect(),
        },
        playing: n.playing.as_ref().map(|p| MeshPlayingOut {
            title: p.title.clone(),
            artists: p.artists.clone(),
            paused: p.paused,
            position_ms: p.position_at(now_ms),
            duration_ms: p.duration_ms,
        }),
        sync_off: n.sync.off,
        sync_running: n.sync.running,
        sync_last_ms: n.sync.last_ms,
        sync_conflicts: n.sync.conflicts,
    }
}

/// Returns the home mesh network status: this device, paired devices, and nearby unpaired instances.
#[utoipa::path(
    get,
    path = "/v1/mesh",
    operation_id = "mesh_status",
    tag = "outputs",
    responses((status = 200, body = MeshStatusAnswer)),
    security(("bearer" = []))
)]
pub async fn status(State(sh): State<Arc<Shared>>) -> Json<MeshStatusAnswer> {
    let (mesh, target_node_id) = {
        let st = sh.rt.state();
        (st.mesh.clone(), st.target.as_ref().map(|t| t.node_id.clone()))
    };
    let now = nikgob_library::now_ms();
    Json(MeshStatusAnswer {
        enabled: mesh.enabled,
        running: mesh.running,
        paired: mesh.paired,
        solo_empty: mesh.solo_empty,
        ring_holder: mesh.ring_holder,
        awaiting_ring_key: mesh.awaiting_ring_key,
        online_holders: mesh.online_holders.clone(),
        keep_masters: keep_masters_key(mesh.keep_masters).to_owned(),
        target_node_id,
        this: node_out(&mesh.this, now),
        nodes: mesh.nodes.iter().map(|n| node_out(n, now)).collect(),
        nearby: mesh
            .nearby
            .iter()
            .map(|nb| MeshNearbyOut {
                id: nb.id.clone(),
                name: nb.name.clone(),
                kind: nb.kind.key().to_owned(),
                addr: nb.addr.clone(),
            })
            .collect(),
    })
}

/// Resolves a mesh node by `this`, `node:<id>`, raw id/prefix (>= 8 chars), or
/// device name, accepting offline paired nodes too.
fn resolve_mesh_node(query: &str, mesh: &MeshView) -> Result<MeshNodeView, ApiError> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(mesh.this.clone());
    }
    let mut offline_name = None;
    match outputs::node_pick(q, &mesh.this.id, &mesh.nodes) {
        NodePick::This => return Ok(mesh.this.clone()),
        NodePick::Node(id) => {
            if let Some(n) = mesh.node(&id) {
                return Ok(n.clone());
            }
        }
        NodePick::Offline(name) => {
            offline_name = Some(name);
        }
        NodePick::NoNode | NodePick::Unknown => {}
    }
    let raw_id = q.strip_prefix(outputs::NODE_PREFIX).map(str::trim).unwrap_or(q);
    if raw_id == mesh.this.id || (raw_id.len() >= 8 && mesh.this.id.starts_with(raw_id)) {
        return Ok(mesh.this.clone());
    }
    if let Some(n) = mesh.nodes.iter().find(|n| n.id == raw_id) {
        return Ok(n.clone());
    }
    if raw_id.len() >= 8 {
        let mut matches = mesh.nodes.iter().filter(|n| n.id.starts_with(raw_id));
        if let (Some(n), None) = (matches.next(), matches.next()) {
            return Ok(n.clone());
        }
    }
    if let Some(name) = offline_name
        && let Some(n) = mesh.nodes.iter().find(|n| n.name == name)
    {
        return Ok(n.clone());
    }
    Err(ApiError::not_found(format!("No such mesh device: {q}")))
}

// ---------------------------------------------------------------- mesh pins

#[derive(Clone, Debug, Default, Deserialize, Serialize, ToSchema)]
pub struct MeshPinsBody {
    /// Device (`node:<id>`, raw id, name, or `this`; defaults to `this`).
    pub node_id: Option<String>,
    /// Whether to pin Liked Songs (keeps existing choice when omitted).
    pub liked: Option<bool>,
    /// Replaces pinned playlist ids (supports `"liked"` too).
    pub playlist_ids: Option<Vec<String>>,
    /// Adds playlist ids to the current pinned list.
    #[serde(default)]
    pub add_playlist_ids: Vec<String>,
    /// Removes playlist ids from the current pinned list.
    #[serde(default)]
    pub remove_playlist_ids: Vec<String>,
    /// Confirmation token required when the resulting pins exceed the limit (CLI/headless).
    pub confirm_token: Option<String>,
    /// In-player approval id required when the resulting pins exceed the limit (AI agents).
    pub approval_id: Option<String>,
}

fn parse_pin_playlist(raw: &str) -> Result<Option<PlaylistId>, ApiError> {
    let s = raw.trim();
    if s.eq_ignore_ascii_case(LIKED_ID) {
        return Ok(None);
    }
    s.parse::<PlaylistId>()
        .map(Some)
        .map_err(|_| ApiError::bad_request(format!("Invalid playlist id: {s}")))
}

fn estimate_pins(lib: &Library, pins: &MeshPins) -> Result<(usize, u64, Vec<Value>), ApiError> {
    let mut track_ids: HashSet<TrackId> = HashSet::new();
    let mut playlist_summaries = Vec::new();
    if pins.liked {
        for r in lib.liked_tracks(0, u32::MAX).map_err(db)? {
            track_ids.insert(r.id);
        }
    }
    for &pid in &pins.playlists {
        let Some(pl) = lib.get_playlist(pid).map_err(db)? else {
            return Err(ApiError::not_found(format!("Playlist not found: {pid}")));
        };
        let entries = lib.playlist_entries(pid, 0, u32::MAX).map_err(db)?;
        let count = entries.len();
        for e in entries {
            track_ids.insert(e.track.id);
        }
        playlist_summaries.push(json!({"id": pid.to_string(), "name": pl.name, "tracks": count}));
    }
    let mut sizes: HashMap<TrackId, (i32, u64)> = HashMap::new();
    for f in lib.replica_held_files().map_err(db)? {
        if f.size == 0 || !track_ids.contains(&f.track_id) {
            continue;
        }
        sizes
            .entry(f.track_id)
            .and_modify(|(q, s)| {
                if f.quality_score > *q || (f.quality_score == *q && f.size > *s) {
                    *q = f.quality_score;
                    *s = f.size;
                }
            })
            .or_insert((f.quality_score, f.size));
    }
    let mut bytes = 0u64;
    for tid in &track_ids {
        let sz = sizes.get(tid).map_or(EST_TRACK_BYTES, |(_, s)| *s);
        bytes = bytes.saturating_add(sz);
    }
    Ok((track_ids.len(), bytes, playlist_summaries))
}

/// Pins Liked Songs and/or playlists onto a mesh device. When exceeding the
/// safe limit (> 5 playlists or exceeding the device's storage cap), returns a
/// confirmation plan and one-time `confirm_token` first.
#[utoipa::path(
    post,
    path = "/v1/mesh/pins",
    operation_id = "mesh_pin_items",
    tag = "outputs",
    request_body(content = MeshPinsBody, content_type = "application/json"),
    responses(
        (status = 200, body = Destructive),
        (status = 400, body = crate::error::ErrorBody),
        (status = 404, body = crate::error::ErrorBody),
        (status = 409, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []))
)]
pub async fn set_pins(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    bytes: Bytes,
) -> Result<Json<Destructive>, ApiError> {
    let b: MeshPinsBody = body(&bytes)?;
    if b.liked.is_none()
        && b.playlist_ids.is_none()
        && b.add_playlist_ids.is_empty()
        && b.remove_playlist_ids.is_empty()
    {
        return Err(ApiError::bad_request(
            "Give at least one of liked, playlist_ids, add_playlist_ids, or remove_playlist_ids",
        ));
    }
    if b.playlist_ids.as_ref().is_some_and(|v| v.len() > MAX_PIN_PLAYLISTS_INPUT)
        || b.add_playlist_ids.len() > MAX_PIN_PLAYLISTS_INPUT
        || b.remove_playlist_ids.len() > MAX_PIN_PLAYLISTS_INPUT
    {
        return Err(ApiError::bad_request(format!(
            "No more than {MAX_PIN_PLAYLISTS_INPUT} playlist_ids per request"
        )));
    }
    let node = {
        let st = sh.rt.state();
        resolve_mesh_node(b.node_id.as_deref().unwrap_or("this"), &st.mesh)?
    };
    let mut liked = b.liked.unwrap_or(node.pins.liked);
    let mut playlists: Vec<PlaylistId> = match &b.playlist_ids {
        Some(list) => {
            let mut next = Vec::new();
            for raw in list {
                match parse_pin_playlist(raw)? {
                    None => liked = true,
                    Some(pid) if pid == LIKED_PLAYLIST => liked = true,
                    Some(pid) if !next.contains(&pid) => next.push(pid),
                    Some(_) => {}
                }
            }
            next
        }
        None => node.pins.playlists.clone(),
    };
    for raw in &b.add_playlist_ids {
        match parse_pin_playlist(raw)? {
            None => liked = true,
            Some(pid) if pid == LIKED_PLAYLIST => liked = true,
            Some(pid) if !playlists.contains(&pid) => playlists.push(pid),
            Some(_) => {}
        }
    }
    for raw in &b.remove_playlist_ids {
        match parse_pin_playlist(raw)? {
            None => liked = false,
            Some(pid) if pid == LIKED_PLAYLIST => liked = false,
            Some(pid) => playlists.retain(|p| *p != pid),
        }
    }

    let pins = MeshPins { liked, playlists };
    let lib = sh.lib.clone();
    let pins_for_db = pins.clone();
    let (track_count, est_bytes, playlist_summaries) = blocking(move || estimate_pins(&lib, &pins_for_db)).await?;

    let cap_bytes = match node.profile {
        MeshProfile::Favorites { cap_bytes } if cap_bytes > 0 => cap_bytes,
        _ => FAVORITES_CAP_DEFAULT,
    };
    let exceeds = pins.playlists.len() > PIN_PLAYLISTS_LIMIT || est_bytes > cap_bytes;
    if exceeds {
        let plan_val = json!({
            "node_id": node.id,
            "node_name": node.name,
            "liked": pins.liked,
            "playlists": playlist_summaries,
            "playlist_count": pins.playlists.len(),
            "playlist_limit": PIN_PLAYLISTS_LIMIT,
            "estimated_tracks": track_count,
            "estimated_bytes": est_bytes,
            "cap_bytes": cap_bytes,
        });
        let args = serde_json::to_value(MeshPinsBody {
            confirm_token: None,
            approval_id: None,
            ..b.clone()
        })
        .unwrap_or_default();
        let affected = pins.playlists.len() + usize::from(pins.liked);
        let preview: Vec<String> = playlist_summaries
            .iter()
            .take(5)
            .filter_map(|v| v.get("name").and_then(Value::as_str).map(str::to_owned))
            .collect();
        let summary = format!("Pin {affected} items ({track_count} tracks) on «{}»", node.name);
        let plan = crate::mutate::Plan {
            action: "mesh_pin_items",
            summary,
            items_preview: preview,
            affected,
            plan: plan_val,
            reversible: true,
        };
        if let Some(answer) = crate::mutate::destructive_gate(
            &sh,
            &caller,
            "POST /v1/mesh/pins",
            &args,
            b.confirm_token.as_deref(),
            b.approval_id.as_deref(),
            plan,
        )? {
            return Ok(Json(answer));
        }
    }

    let node_id = node.id.clone();
    let out_playlists: Vec<String> = pins.playlists.iter().map(ToString::to_string).collect();
    let out_liked = pins.liked;
    sh.run_by(
        Some(caller.actor),
        vec![Command::MeshSetPins {
            node_id: node_id.clone(),
            pins,
        }],
    )
    .await?;
    Ok(Json(Destructive::Done(DoneAnswer {
        status: "done".to_owned(),
        result: json!({
            "node_id": node_id,
            "node_name": node.name,
            "liked": out_liked,
            "playlists": out_playlists,
            "estimated_tracks": track_count,
            "estimated_bytes": est_bytes,
        }),
    })))
}

// ---------------------------------------------------------------- mesh guest scope

#[derive(Clone, Debug, Default, Deserialize, ToSchema)]
pub struct MeshScopeBody {
    /// Device (`node:<id>`, raw id, name, or `this`; defaults to `this`).
    pub target: Option<String>,
    /// `true` switches the device to Guest mode, `false` restores Owner mode.
    pub guest: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct MeshScopeAnswer {
    pub node_id: String,
    pub name: String,
    pub scope: String,
    pub guest: bool,
}

/// Switches a mesh device (paired or `this`) between Owner and Guest mode.
/// Requires `Right::Library` (Full non-Guest token).
#[utoipa::path(
    put,
    path = "/v1/mesh/scope",
    operation_id = "mesh_set_scope",
    tag = "outputs",
    request_body(content = MeshScopeBody, content_type = "application/json"),
    responses(
        (status = 200, body = MeshScopeAnswer),
        (status = 400, body = crate::error::ErrorBody),
        (status = 404, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []))
)]
pub async fn set_scope(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    bytes: Bytes,
) -> Result<Json<MeshScopeAnswer>, ApiError> {
    if caller.actor != ApiActor::Owner || caller.preset != ApiPreset::Full {
        return Err(ApiError::of(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Changing device scope requires an owner with full access",
        ));
    }
    let b: MeshScopeBody = body(&bytes)?;
    let guest = b.guest.ok_or_else(|| ApiError::bad_request("guest (boolean) is required"))?;
    let (node, self_demote_holder) = {
        let st = sh.rt.state();
        let node = resolve_mesh_node(b.target.as_deref().unwrap_or("this"), &st.mesh)?;
        let self_demote_holder = guest && node.id == st.mesh.this.id && st.mesh.ring_holder;
        (node, self_demote_holder)
    };
    if self_demote_holder {
        return Err(ApiError::of(
            StatusCode::FORBIDDEN,
            "forbidden",
            "Cannot demote the local ring holder to guest via API",
        ));
    }
    let scope = if guest { MeshScope::Guest } else { MeshScope::Owner };
    sh.run_by(
        Some(caller.actor),
        vec![Command::MeshSetScope {
            node_id: node.id.clone(),
            scope,
        }],
    )
    .await?;
    Ok(Json(MeshScopeAnswer {
        node_id: node.id,
        name: node.name,
        scope: scope.key().to_owned(),
        guest,
    }))
}

// ---------------------------------------------------------------- playback speed / pitch (track_fx)

#[derive(Clone, Debug, Default, Deserialize, ToSchema)]
pub struct SpeedBody {
    /// Preset (`normal`, `slow`, `slow_echo`, `fast`, `nightcore`, `x115`) or numeric factor `0.5..=2.0`.
    #[schema(value_type = Option<Object>)]
    pub speed: Option<Value>,
    /// Keep original pitch when speed changes (`false` shifts pitch with speed).
    pub keep_timbre: Option<bool>,
    /// Optional library track id; defaults to the currently playing track.
    pub track_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
pub struct SpeedAnswer {
    pub speed: String,
    pub percent: u16,
    pub factor: f32,
    pub keep_timbre: bool,
    pub track_id: Option<String>,
    pub state: PlayerState,
}

pub fn parse_speed(v: &Value) -> Result<SpeedVariant, ApiError> {
    let bad = || {
        ApiError::bad_request(
            "speed must be a preset (normal, slow, slow_echo, fast, nightcore, x50..x200) or a number in 0.5..=2.0",
        )
    };
    match v {
        Value::String(s) => {
            let key = s.trim().to_ascii_lowercase();
            if let Some(variant) = SpeedVariant::from_key(&key) {
                return Ok(variant);
            }
            let num_str = key.trim_start_matches(['x', '×']).trim_end_matches(['x', '×']);
            let factor: f64 = num_str.parse().map_err(|_| bad())?;
            factor_to_variant(factor).ok_or_else(bad)
        }
        Value::Number(n) => {
            let factor = n.as_f64().ok_or_else(bad)?;
            factor_to_variant(factor).ok_or_else(bad)
        }
        _ => Err(bad()),
    }
}

fn factor_to_variant(factor: f64) -> Option<SpeedVariant> {
    if !factor.is_finite() {
        return None;
    }
    let min = f64::from(SPEED_MIN) / 100.0;
    let max = f64::from(SPEED_MAX) / 100.0;
    if factor < min - 1e-6 || factor > max + 1e-6 {
        return None;
    }
    let percent = (factor * 100.0).round() as u16;
    Some(SpeedVariant::at(percent))
}

/// Sets playback speed (`track_fx`) and/or pitch preservation (`keep_timbre`).
#[utoipa::path(
    put,
    path = "/v1/player/speed",
    operation_id = "player_speed",
    tag = "player",
    request_body(content = SpeedBody, content_type = "application/json"),
    responses(
        (status = 200, body = SpeedAnswer),
        (status = 400, body = crate::error::ErrorBody),
        (status = 409, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []))
)]
pub async fn set_speed(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    bytes: Bytes,
) -> Result<Json<SpeedAnswer>, ApiError> {
    let b: SpeedBody = body(&bytes)?;
    if b.speed.is_none() && b.keep_timbre.is_none() {
        return Err(ApiError::bad_request("Give speed and/or keep_timbre"));
    }
    let variant = match &b.speed {
        Some(v) => Some(parse_speed(v)?),
        None => None,
    };
    let explicit_track = match b.track_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => Some(s.parse::<TrackId>().map_err(|_| ApiError::bad_request("Invalid track_id"))?),
        None => None,
    };
    let (before_prefs, current_track) = {
        let st = sh.rt.state();
        (st.prefs.clone(), st.player.current.as_ref().map(|t| t.id))
    };
    let target_track = explicit_track.or(current_track);
    if variant.is_some() && target_track.is_none() {
        return Err(ApiError::nothing_to_play());
    }
    let mut cmds = Vec::new();
    let mut after_prefs = before_prefs.clone();
    if let Some(kt) = b.keep_timbre {
        after_prefs.keep_timbre = kt;
    }
    if variant.is_some_and(|v| v != SpeedVariant::Normal) {
        after_prefs.speed_enabled = true;
    }
    if after_prefs != before_prefs {
        cmds.push(Command::SetPref(PrefPatch::Edit {
            before: Box::new(before_prefs),
            after: Box::new(after_prefs),
        }));
    }
    if let (Some(track), Some(v)) = (target_track, variant) {
        cmds.push(Command::SetTrackSpeed { track, variant: v });
    }
    if !cmds.is_empty() {
        sh.run_by(Some(caller.actor), cmds).await?;
    }
    let (resolved_variant, keep_timbre, state) = {
        let st = sh.rt.state();
        let v = target_track.map_or(SpeedVariant::Normal, |t| st.speeds.of(t));
        (v, st.prefs.keep_timbre, crate::state::PlayerState::of(&st, nikgob_library::now_ms()))
    };
    Ok(Json(SpeedAnswer {
        speed: resolved_variant.key().into_owned(),
        percent: resolved_variant.percent(),
        factor: resolved_variant.speed(),
        keep_timbre,
        track_id: target_track.map(|t| t.to_string()),
        state,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use nikgob_core::model::{ArtistCredit, Codec, Source, SourceKind, Track};
    use nikgob_view::{MeshKind, MeshSnapshot, MeshSnapshotNode};

    fn owner_caller() -> Caller {
        Caller {
            token_id: "mesh:owner00000".into(),
            name: "PC".into(),
            preset: ApiPreset::Full,
            actor: ApiActor::Owner,
        }
    }

    async fn read_json(r: axum::response::Response) -> (StatusCode, Value) {
        let status = r.status();
        let bytes = axum::body::to_bytes(r.into_body(), 1 << 24).await.unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    #[test]
    fn speed_parser_accepts_presets_and_numeric_factors() {
        assert_eq!(parse_speed(&json!("normal")).unwrap(), SpeedVariant::Normal);
        assert_eq!(parse_speed(&json!("slow_echo")).unwrap(), SpeedVariant::SlowEcho);
        assert_eq!(parse_speed(&json!("nightcore")).unwrap(), SpeedVariant::Nightcore);
        assert_eq!(parse_speed(&json!("x115")).unwrap(), SpeedVariant::Custom(115));
        assert_eq!(parse_speed(&json!(1.25)).unwrap(), SpeedVariant::Custom(125));
        assert_eq!(parse_speed(&json!(1.2)).unwrap(), SpeedVariant::Fast);
        assert_eq!(parse_speed(&json!("0.85x")).unwrap(), SpeedVariant::Slow);
        assert!(parse_speed(&json!(0.2)).is_err());
        assert!(parse_speed(&json!(3.0)).is_err());
        assert!(parse_speed(&json!("warp")).is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mesh_lyrics_identify_speed_and_scope_routes_work() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let t = lib
            .upsert_track(&Track::new("Группа крови", ArtistCredit::single("Кино", None)))
            .unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "music/blood.flac", Codec::Flac))
            .unwrap();
        lib.put_lyrics(t.id, Some("[00:10.00]Тёплое место, но улицы ждут"), None, false)
            .unwrap();

        let wake = crate::Wake::new();
        let w = wake.clone();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(move || w.wake()),
        );
        let node_id = "abcdef0123456789abcdef0123456789";
        let this_id = "11111111222222223333333344444444";
        rt.send(Command::MeshUpdate(Box::new(MeshSnapshot {
            running: true,
            paired: true,
            ring_holder: true,
            this: MeshNodeView {
                id: this_id.into(),
                name: "Desktop".into(),
                kind: MeshKind::Pc,
                scope: MeshScope::Owner,
                online: true,
                ..Default::default()
            },
            nodes: vec![MeshSnapshotNode {
                view: MeshNodeView {
                    id: node_id.into(),
                    name: "Living Room Pi".into(),
                    kind: MeshKind::Pi,
                    scope: MeshScope::Owner,
                    online: true,
                    ..Default::default()
                },
                cert: String::new(),
            }],
            ..Default::default()
        })));
        for _ in 0..200 {
            if rt.state().mesh.node(node_id).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let ctx = crate::ApiContext {
            runtime: rt.handle(),
            library: lib.clone(),
            wake,
            media_roots: Vec::new(),
        };
        let local = crate::LocalApi::new(Arc::new(Shared::new(ctx)));

        // 1. Lyrics phrase search
        let q1: String = form_urlencoded::byte_serialize("теплое место".as_bytes()).collect();
        let (st, v) = read_json(
            local
                .call(owner_caller(), Request::get(format!("/v1/lyrics/search?q={q1}")).body(Body::empty()).unwrap())
                .await,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["total"], 1);
        assert_eq!(v["hits"][0]["track_id"], t.id.to_string());

        // 2. Discover identify by clue (matches local lyrics offline)
        let q2: String = form_urlencoded::byte_serialize("улицы ждут".as_bytes()).collect();
        let (st, v) = read_json(
            local
                .call(owner_caller(), Request::get(format!("/v1/discover/identify?clue={q2}")).body(Body::empty()).unwrap())
                .await,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["candidates"][0]["match_kind"], "local_lyrics");
        assert_eq!(v["candidates"][0]["library_id"], t.id.to_string());

        // 3. Mesh status
        let (st, v) = read_json(local.call(owner_caller(), Request::get("/v1/mesh").body(Body::empty()).unwrap()).await).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["this"]["id"], this_id);
        assert_eq!(v["nodes"][0]["id"], node_id);
        assert_eq!(v["solo_empty"], false);
        assert_eq!(v["awaiting_ring_key"], false);
        assert!(v["online_holders"].is_array());

        // 4. Mesh pins: exceeds limit (> 5 playlists) -> requires confirm_token first
        let mut pids = Vec::new();
        for i in 0..6 {
            pids.push(lib.create_playlist(&format!("P{i}")).unwrap().id.to_string());
        }
        let pin_req = |body_val: Value| {
            Request::post("/v1/mesh/pins")
                .header("content-type", "application/json")
                .body(Body::from(body_val.to_string()))
                .unwrap()
        };
        let (st, plan) = read_json(
            local
                .call(owner_caller(), pin_req(json!({"node_id": format!("node:{node_id}"), "playlist_ids": pids})))
                .await,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{plan}");
        assert_eq!(plan["status"], "needs_confirmation");
        let token = plan["confirm_token"].as_str().unwrap().to_owned();
        let (st, done) = read_json(
            local
                .call(
                    owner_caller(),
                    pin_req(json!({"node_id": format!("node:{node_id}"), "playlist_ids": pids, "confirm_token": token})),
                )
                .await,
        )
        .await;
        assert_eq!(st, StatusCode::OK, "{done}");
        assert_eq!(done["status"], "done");

        // 4b. Mesh pins rejects oversized playlist_ids arrays.
        let too_many: Vec<String> = (0..=MAX_PIN_PLAYLISTS_INPUT).map(|_| pids[0].clone()).collect();
        let (st, _) = read_json(
            local
                .call(owner_caller(), pin_req(json!({"node_id": format!("node:{node_id}"), "playlist_ids": too_many})))
                .await,
        )
        .await;
        assert_eq!(st, StatusCode::BAD_REQUEST);

        // 5. Mesh guest scope toggle: Guest, Agent, Assistant, and non-Full callers blocked;
        //    ring-holder self-demotion blocked; Owner+Full on remote node succeeds.
        for blocked in [
            Caller { token_id: "tok_guest".into(), name: "Guest".into(), preset: ApiPreset::Full, actor: ApiActor::Guest },
            Caller { token_id: "tok_agent".into(), name: "MCP".into(), preset: ApiPreset::Full, actor: ApiActor::Agent },
            Caller { token_id: "tok_assist".into(), name: "Voice".into(), preset: ApiPreset::Full, actor: ApiActor::Assistant },
            Caller { token_id: "tok_ctrl".into(), name: "Ctrl".into(), preset: ApiPreset::Control, actor: ApiActor::Owner },
        ] {
            let scope_req = Request::put("/v1/mesh/scope")
                .header("content-type", "application/json")
                .body(Body::from(json!({"target": format!("node:{node_id}"), "guest": true}).to_string()))
                .unwrap();
            let (st, _) = read_json(local.call(blocked, scope_req).await).await;
            assert_eq!(st, StatusCode::FORBIDDEN);
        }

        let self_demote = Request::put("/v1/mesh/scope")
            .header("content-type", "application/json")
            .body(Body::from(json!({"target": "this", "guest": true}).to_string()))
            .unwrap();
        let (st, _) = read_json(local.call(owner_caller(), self_demote).await).await;
        assert_eq!(st, StatusCode::FORBIDDEN);

        let scope_req = Request::put("/v1/mesh/scope")
            .header("content-type", "application/json")
            .body(Body::from(json!({"target": format!("node:{node_id}"), "guest": true}).to_string()))
            .unwrap();
        let (st, v) = read_json(local.call(owner_caller(), scope_req).await).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["scope"], "guest");
        assert_eq!(v["guest"], true);

        // 6. Player speed / pitch control
        let speed_req = Request::put("/v1/player/speed")
            .header("content-type", "application/json")
            .body(Body::from(
                json!({"track_id": t.id.to_string(), "speed": "slow_echo", "keep_timbre": true}).to_string(),
            ))
            .unwrap();
        let (st, v) = read_json(local.call(owner_caller(), speed_req).await).await;
        assert_eq!(st, StatusCode::OK, "{v}");
        assert_eq!(v["speed"], "slow_echo");
        assert_eq!(v["keep_timbre"], true);

        drop(rt);
    }
}
