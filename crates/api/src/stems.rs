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

use std::io::{ErrorKind, Seek as _, SeekFrom, Write as _};
use std::path::{Path as FsPath, PathBuf};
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
use crate::media::{HASH_HEADER, open_inside, serve_file};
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

/// Returns `true` only when `path` is a real directory (never a symlink or
/// Windows NTFS junction/reparse point).
fn is_real_dir(path: &FsPath) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

/// Writes an uploaded raw stem audio payload into private
/// `<cache_dir>/stems-upload/` using `create_new(true)` so symlinks and
/// pre-existing files can never be overwritten.
fn write_private_upload(
    cache_dir: &FsPath,
    track: TrackId,
    payload: &[u8],
) -> Result<PathBuf, ApiError> {
    let upload_dir = cache_dir.join("stems-upload");
    std::fs::create_dir_all(&upload_dir)
        .map_err(|e| ApiError::internal(format!("upload dir: {e}")))?;
    if !is_real_dir(&upload_dir) {
        return Err(ApiError::internal("upload dir is not a real directory"));
    }
    let pid = std::process::id();
    for _ in 0..16 {
        let seq = UPLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
        let fname = format!("mesh-{pid}-{track}-{seq}.audio");
        let p = upload_dir.join(fname);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&p)
        {
            Ok(mut f) => {
                if let Err(e) = f.write_all(payload) {
                    drop(f);
                    let _ = std::fs::remove_file(&p);
                    return Err(ApiError::internal(format!("upload write: {e}")));
                }
                return Ok(p);
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(ApiError::internal(format!("upload write: {e}"))),
        }
    }
    Err(ApiError::internal("upload write: could not allocate unique filename"))
}

/// Validates and opens a cached stem file (`inst.opus` or `vocals.opus`)
/// strictly inside the canonicalized authoritative `stems_dir`, covering both
/// flat (`<stems_dir>/<key>/<part>`) and generation-isolated
/// (`<stems_dir>/<key>/g_<pid>_<seq>/<part>`) layouts while rejecting
/// symlinks, path traversal, and wrong filenames. Computes BLAKE3 from the
/// validated open handle and rewinds it to byte 0.
fn open_stem_file(
    stem_path: &FsPath,
    expected_name: &str,
    stems_dir: &FsPath,
) -> Result<(std::fs::File, PathBuf, String), ApiError> {
    if stem_path.file_name().and_then(|s| s.to_str()) != Some(expected_name) {
        return Err(ApiError::not_found("Invalid stem file"));
    }
    let real_root = std::fs::canonicalize(stems_dir)
        .map_err(|_| ApiError::not_found("Stems directory unavailable"))?;
    let roots = [real_root];
    let (mut file, real) = open_inside(stem_path, &roots)
        .ok_or_else(|| ApiError::not_found("Stem file not found"))?;
    let mut hasher = blake3::Hasher::new();
    hasher
        .update_reader(&mut file)
        .map_err(|_| ApiError::internal("Failed to hash stem file"))?;
    file.seek(SeekFrom::Start(0))
        .map_err(|_| ApiError::internal("Failed to rewind stem file"))?;
    Ok((file, real, hasher.finalize().to_hex().to_string()))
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
        let cache_dir = match sh.resolved_cache_dir() {
            Some(d) => d,
            None => {
                let _ = sh.run(Vec::new()).await;
                sh.resolved_cache_dir()
                    .unwrap_or_else(|| sh.fallback_cache_dir())
            }
        };
        let payload = bytes;
        let path = blocking(move || write_private_upload(&cache_dir, track, &payload)).await?;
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
    let stems_dir = sh
        .resolved_stems_dir()
        .unwrap_or_else(|| sh.fallback_cache_dir().join("stems"));
    let (file, real_path, hash) =
        blocking(move || open_stem_file(&stem_path, expected_name, &stems_dir)).await?;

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

#[cfg(test)]
mod tests {
    use std::io::Read as _;

    use super::*;

    #[test]
    fn open_stem_file_accepts_flat_and_generation_layouts() {
        let tmp = tempfile::tempdir().unwrap();
        let stems_dir = tmp.path().join("cache").join("stems");
        let flat_dir = stems_dir.join("key_flat");
        let gen_dir = stems_dir.join("key_gen").join("g_4242_7");
        std::fs::create_dir_all(&flat_dir).unwrap();
        std::fs::create_dir_all(&gen_dir).unwrap();

        let flat_inst = flat_dir.join("inst.opus");
        let gen_inst = gen_dir.join("inst.opus");
        let gen_vocals = gen_dir.join("vocals.opus");
        std::fs::write(&flat_inst, b"flat-instrumental-bytes").unwrap();
        std::fs::write(&gen_inst, b"gen-instrumental-bytes").unwrap();
        std::fs::write(&gen_vocals, b"gen-vocals-bytes").unwrap();

        for (path, name, expected) in [
            (&flat_inst, "inst.opus", b"flat-instrumental-bytes".as_slice()),
            (&gen_inst, "inst.opus", b"gen-instrumental-bytes".as_slice()),
            (&gen_vocals, "vocals.opus", b"gen-vocals-bytes".as_slice()),
        ] {
            let (mut file, real, hash) = open_stem_file(path, name, &stems_dir).unwrap();
            assert_eq!(real, std::fs::canonicalize(path).unwrap());
            assert_eq!(hash, blake3::hash(expected).to_hex().to_string());
            let mut got = Vec::new();
            file.read_to_end(&mut got).unwrap();
            assert_eq!(got, expected, "returned handle must be rewound to offset 0");
        }
    }

    #[test]
    fn open_stem_file_rejects_traversal_wrong_name_other_stems_and_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let stems_dir = tmp.path().join("cache").join("stems");
        let key_dir = stems_dir.join("key1").join("g_1_1");
        let outside = tmp.path().join("outside");
        let decoy_stems = tmp.path().join("evil").join("stems").join("key1");
        std::fs::create_dir_all(&key_dir).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::create_dir_all(&decoy_stems).unwrap();

        let real_inst = key_dir.join("inst.opus");
        let meta_file = key_dir.join("meta.json");
        let outside_inst = outside.join("inst.opus");
        let decoy_inst = decoy_stems.join("inst.opus");
        std::fs::write(&real_inst, b"ok").unwrap();
        std::fs::write(&meta_file, b"{}").unwrap();
        std::fs::write(&outside_inst, b"secret").unwrap();
        std::fs::write(&decoy_inst, b"decoy").unwrap();

        // Wrong filename or mismatched part rejected.
        assert!(open_stem_file(&meta_file, "inst.opus", &stems_dir).is_err());
        assert!(open_stem_file(&real_inst, "vocals.opus", &stems_dir).is_err());

        // Path traversal out of stems_dir rejected.
        let traversal = key_dir
            .join("..")
            .join("..")
            .join("..")
            .join("..")
            .join("outside")
            .join("inst.opus");
        assert!(open_stem_file(&traversal, "inst.opus", &stems_dir).is_err());

        // Unrelated directory whose grandparent happens to be named `stems` is rejected.
        assert!(open_stem_file(&decoy_inst, "inst.opus", &stems_dir).is_err());

        // Direct outside path rejected.
        assert!(open_stem_file(&outside_inst, "inst.opus", &stems_dir).is_err());

        // Symlink inside stems_dir pointing outside stems_dir is rejected.
        #[cfg(unix)]
        {
            let link = key_dir.join("vocals.opus");
            std::os::unix::fs::symlink(&outside_inst, &link).unwrap();
            assert!(open_stem_file(&link, "vocals.opus", &stems_dir).is_err());
        }
    }

    #[test]
    fn write_private_upload_stores_under_cache_dir_with_unique_files() {
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("cache");
        let track = TrackId::new();

        let p1 = write_private_upload(&cache_dir, track, b"audio-one").unwrap();
        let p2 = write_private_upload(&cache_dir, track, b"audio-two").unwrap();
        assert_ne!(p1, p2);
        assert_eq!(p1.parent(), Some(cache_dir.join("stems-upload").as_path()));
        assert_eq!(std::fs::read(&p1).unwrap(), b"audio-one");
        assert_eq!(std::fs::read(&p2).unwrap(), b"audio-two");

        #[cfg(unix)]
        {
            let bad_cache = tmp.path().join("bad_cache");
            let outside = tmp.path().join("escape_target");
            std::fs::create_dir_all(&bad_cache).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            std::os::unix::fs::symlink(&outside, bad_cache.join("stems-upload")).unwrap();
            assert!(write_private_upload(&bad_cache, track, b"nope").is_err());
        }
    }
}
