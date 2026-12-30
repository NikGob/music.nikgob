//! `/v1/stems/…`: Mesh vocal-separation offload endpoints served by hosts with
//! local ONNX separation (`local_runtime == true`) to paired Owner devices
//! (e.g. Android phone). Never accessible to tokens or Guest peers.
//!
//! * `GET /v1/stems/capabilities` — whether this host can separate vocals;
//! * `POST /v1/stems/{id}/prepare` — check cache or start separation for track
//!   `id`; optionally accepts raw audio (`application/octet-stream`, <= 64 MiB)
//!   when the peer holds a stream/file not cached on this host;
//! * `GET /v1/stems/{id}/status` — poll preparation progress or readiness;
//! * `GET /v1/stems/{id}/inst.opus` and `/vocals.opus` — stream the cached
//!   Opus stem with `Range` support and `X-NikGob-Blake3` verification header.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::Extension;
use axum::body::Bytes;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use serde::{Deserialize, Serialize};

use nikgob_core::model::TrackId;
use nikgob_view::{Command, StemModelPref};

use crate::Shared;
use crate::auth::Caller;
use crate::error::{ApiError, Json, body, query_value};
use crate::library::blocking;
use crate::media::{HASH_HEADER, inside, open_inside, serve_file};
use crate::sync::peer_of;

/// Monotonic sequence counter for unique temporary stem audio upload names.
static UPLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

/// Hard cap for an optional raw audio upload from a paired phone (64 MiB).
pub(crate) const MAX_UPLOAD_BYTES: usize = 64 * 1024 * 1024;
/// How long an API handler waits for the runtime loop to inspect/enqueue a job.
const ASK_WAIT: Duration = Duration::from_secs(25);

#[derive(Debug, Serialize)]
pub struct Capabilities {
    pub available: bool,
    pub device: &'static str,
    pub models: Vec<&'static str>,
}

#[derive(Debug, Default, Deserialize)]
struct PrepareBody {
    #[serde(default)]
    pref: Option<StemModelPref>,
}

fn parse_track_id(raw: &str) -> Result<TrackId, ApiError> {
    raw.parse::<TrackId>()
        .map_err(|_| ApiError::bad_request("Invalid track id"))
}

fn parse_pref(raw: Option<&str>) -> StemModelPref {
    match raw.map(str::trim) {
        Some("ro_former_only" | "roformer") => StemModelPref::RoFormerOnly,
        Some("kim_only" | "kim") => StemModelPref::KimOnly,
        _ => StemModelPref::Auto,
    }
}

/// Strips internal local filesystem paths before returning JSON status over the network.
fn sanitize_status(mut val: serde_json::Value) -> serde_json::Value {
    if let Some(obj) = val.as_object_mut() {
        obj.remove("inst_path");
        obj.remove("vocals_path");
    }
    val
}

fn stems_root(sh: &Shared) -> Option<PathBuf> {
    let st = sh.rt.state();
    let fallback = st.prefs.library_dir.join(".musiclib").join("cache").join("stems");
    fallback.is_dir().then_some(fallback)
}

/// `GET /v1/stems/capabilities`.
pub async fn capabilities(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
) -> Result<Json<Capabilities>, ApiError> {
    peer_of(&caller, paired.is_some())?;
    let (available, gpu) = {
        let st = sh.rt.state();
        (st.karaoke.local_runtime, st.prefs.lyrics_gpu)
    };
    Ok(Json(Capabilities {
        available,
        device: if !available {
            "none"
        } else if gpu {
            "gpu"
        } else {
            "cpu"
        },
        models: if available {
            vec!["roformer", "kim_vocal_2"]
        } else {
            Vec::new()
        },
    }))
}

/// `POST /v1/stems/{id}/prepare`.
pub async fn prepare(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<serde_json::Value>, ApiError> {
    peer_of(&caller, paired.is_some())?;
    let track = parse_track_id(&id)?;
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");

    let (pref, audio_override) = if ct.starts_with("application/octet-stream") {
        if bytes.is_empty() {
            return Err(ApiError::bad_request("Empty audio upload"));
        }
        if bytes.len() > MAX_UPLOAD_BYTES {
            return Err(ApiError::of(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "Uploaded audio exceeds 64 MiB limit",
            ));
        }
        let pref = parse_pref(query_value(raw.as_deref(), "pref").as_deref());
        let upload_dir = std::env::temp_dir().join("nikgob-stems-upload");
        let payload = bytes;
        let path = blocking(move || {
            std::fs::create_dir_all(&upload_dir)
                .map_err(|e| ApiError::internal(format!("upload dir: {e}")))?;
            let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
            let fname = format!("mesh-{}-{}-{seq}.audio", std::process::id(), track);
            let p = upload_dir.join(fname);
            std::fs::write(&p, &payload)
                .map_err(|e| ApiError::internal(format!("upload write: {e}")))?;
            Ok(p)
        })
        .await?;
        (pref, Some(path))
    } else {
        let req: PrepareBody = if bytes.is_empty() {
            PrepareBody::default()
        } else {
            body(&bytes)?
        };
        let pref = req
            .pref
            .unwrap_or_else(|| parse_pref(query_value(raw.as_deref(), "pref").as_deref()));
        (pref, None)
    };

    let cleanup_on_err = audio_override.clone();
    let ans = match sh
        .ask(Some(caller.actor), ASK_WAIT, move |reply| {
            Command::ApiKaraokePrepare {
                track,
                pref,
                audio_override,
                reply,
            }
        })
        .await
    {
        Ok(ans) => ans,
        Err(err) => {
            if let Some(p) = cleanup_on_err {
                let _ = std::fs::remove_file(p);
            }
            return Err(err);
        }
    };
    Ok(Json(sanitize_status(ans)))
}

/// `GET /v1/stems/{id}/status`.
pub async fn status(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
) -> Result<Json<serde_json::Value>, ApiError> {
    peer_of(&caller, paired.is_some())?;
    let track = parse_track_id(&id)?;
    let pref = parse_pref(query_value(raw.as_deref(), "pref").as_deref());
    let ans = sh
        .ask(Some(caller.actor), ASK_WAIT, move |reply| {
            Command::ApiKaraokeStatus { track, pref, reply }
        })
        .await?;
    Ok(Json(sanitize_status(ans)))
}

async fn serve_stem_part(
    sh: Arc<Shared>,
    caller: Caller,
    paired: bool,
    id: String,
    raw: Option<String>,
    headers: HeaderMap,
    field: &'static str,
) -> Result<Response, ApiError> {
    peer_of(&caller, paired)?;
    let track = parse_track_id(&id)?;
    let pref = parse_pref(query_value(raw.as_deref(), "pref").as_deref());
    let ans = sh
        .ask(Some(caller.actor), ASK_WAIT, move |reply| {
            Command::ApiKaraokeStatus { track, pref, reply }
        })
        .await?;
    if ans.get("status").and_then(serde_json::Value::as_str) != Some("ready") {
        return Err(ApiError::not_found("Stems are not ready yet"));
    }
    let path_str = ans
        .get(field)
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| ApiError::not_found("Stem file path missing"))?;
    let stem_path = PathBuf::from(path_str);
    let expected_name = if field == "inst_path" {
        "inst.opus"
    } else {
        "vocals.opus"
    };
    if stem_path.file_name().and_then(|s| s.to_str()) != Some(expected_name) {
        return Err(ApiError::not_found("Invalid stem file"));
    }
    let allowed_root = stem_path
        .parent()
        .and_then(|p| p.parent())
        .filter(|grand| grand.file_name().and_then(|s| s.to_str()) == Some("stems"))
        .map(PathBuf::from)
        .or_else(|| stems_root(&sh));
    let Some(root) = allowed_root else {
        return Err(ApiError::not_found("Stems directory unavailable"));
    };
    let (file, real_path, hash) = blocking(move || {
        let roots = vec![std::fs::canonicalize(&root).map_err(|_| ApiError::not_found("Stem missing"))?];
        let (file, real) = open_inside(&stem_path, &roots)
            .ok_or_else(|| ApiError::not_found("Stem file not found"))?;
        if inside(&real, &roots).is_none() {
            return Err(ApiError::not_found("Stem file outside cache"));
        }
        let mut hasher = blake3::Hasher::new();
        hasher
            .update_reader(
                std::fs::File::open(&real)
                    .map_err(|_| ApiError::not_found("Cannot read stem file"))?,
            )
            .map_err(|_| ApiError::internal("Failed to hash stem file"))?;
        Ok((file, real, hasher.finalize().to_hex().to_string()))
    })
    .await?;

    let mut resp = serve_file(file, &real_path, &headers).await?;
    if let Ok(v) = HeaderValue::from_str(&hash) {
        resp.headers_mut().insert(HASH_HEADER, v);
    }
    Ok(resp)
}

/// `DELETE /v1/stems/{id}` — best-effort cancellation of an in-flight or queued
/// Mesh stem separation job when the requesting phone switches tracks or cancels.
pub async fn cancel(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    peer_of(&caller, paired.is_some())?;
    let track = parse_track_id(&id)?;
    sh.rt.send(Command::ApiKaraokeCancel(track));
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /v1/stems/{id}/inst.opus`.
pub async fn inst(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_stem_part(sh, caller, paired.is_some(), id, raw, headers, "inst_path").await
}

/// `GET /v1/stems/{id}/vocals.opus`.
pub async fn vocals(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    serve_stem_part(sh, caller, paired.is_some(), id, raw, headers, "vocals_path").await
}
