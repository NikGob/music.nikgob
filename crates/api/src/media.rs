//! The files: a song's best local file as it is (HTTP Range: a player can
//! seek and resume), and an album's cover. Conversion to other formats
//! comes later (profiles).
//!
//! Only files inside the library, the masters folder and the folders the
//! host names ([`crate::ApiContext::media_roots`]) are served, with links
//! followed first: a library entry that is a link to a file elsewhere is
//! "not found", like a file the library does not have.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::Extension;
use axum::body::Body;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};

use nikgob_core::model::{ReleaseId, SourceId, SourceKind, TrackId};

use crate::Shared;
use crate::auth::Caller;
use crate::error::{ApiError, query_value};
use crate::library::{blocking, db};

/// The file's BLAKE3 (hex) as it is now, with `?hash=1` (or with the
/// `?hash=<blake3>` a paired owner device asks for exactly one file by): it
/// checks the copy it fetched by it.
pub const HASH_HEADER: &str = "x-nikgob-blake3";
/// The file's extension (`flac`, `opus`…), for the copy's name.
pub const EXT_HEADER: &str = "x-nikgob-ext";

/// What a `Range` header asks of a file `size` bytes long.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Span {
    /// The whole file (no header, one not understood, or several ranges).
    Full,
    /// Bytes `start..=end`.
    Part(u64, u64),
    /// Nothing of it can be given (416).
    Unsatisfiable,
}

/// Reads `Range: bytes=a-b`, `bytes=a-` and `bytes=-n` (the last n).
pub fn parse_range(header: Option<&str>, size: u64) -> Span {
    let Some(spec) = header.map(str::trim).and_then(|h| h.strip_prefix("bytes=")) else {
        return Span::Full;
    };
    if spec.contains(',') {
        return Span::Full;
    }
    let Some((a, b)) = spec.trim().split_once('-') else {
        return Span::Full;
    };
    let (a, b) = (a.trim(), b.trim());
    if size == 0 {
        return Span::Unsatisfiable;
    }
    let last = size - 1;
    match (a.is_empty(), b.is_empty()) {
        // The last n bytes.
        (true, false) => match b.parse::<u64>() {
            Ok(0) => Span::Unsatisfiable,
            Ok(n) => Span::Part(size.saturating_sub(n), last),
            Err(_) => Span::Full,
        },
        (false, _) => {
            let Ok(start) = a.parse::<u64>() else { return Span::Full };
            if start > last {
                return Span::Unsatisfiable;
            }
            let end = if b.is_empty() {
                last
            } else {
                match b.parse::<u64>() {
                    Ok(e) if e >= start => e.min(last),
                    _ => return Span::Full,
                }
            };
            Span::Part(start, end)
        }
        (true, true) => Span::Full,
    }
}

/// The content type of a file by its extension.
pub fn content_type(path: &FsPath) -> &'static str {
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default();
    match ext.as_str() {
        "flac" => "audio/flac",
        "opus" | "ogg" | "oga" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "m4a" | "mp4" | "aac" | "alac" => "audio/mp4",
        "wav" => "audio/wav",
        "aif" | "aiff" => "audio/aiff",
        "webm" => "audio/webm",
        "wv" => "audio/x-wavpack",
        "ape" => "audio/x-ape",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => "application/octet-stream",
    }
}

/// `path` with its links followed, if that is inside one of `roots`
/// (themselves with links followed).
pub fn inside(path: &FsPath, roots: &[PathBuf]) -> Option<PathBuf> {
    let real = std::fs::canonicalize(path).ok()?;
    roots.iter().any(|r| real.starts_with(r)).then_some(real)
}

/// The folders files are served from, links followed (a folder that is
/// not there is left out).
pub(crate) fn roots(shared: &Shared) -> Vec<PathBuf> {
    let (library, masters) = {
        let st = shared.rt.state();
        (st.prefs.library_dir.clone(), st.prefs.masters_dir.clone())
    };
    [library, masters]
        .into_iter()
        .chain(shared.media_roots.iter().cloned())
        .filter(|p| !p.as_os_str().is_empty())
        .filter_map(|p| std::fs::canonicalize(p).ok())
        .collect()
}

/// Opens `path` if it is a file inside `roots`: by its real path, which is
/// checked again once open (a link put in between is refused).
pub(crate) fn open_inside(path: &FsPath, roots: &[PathBuf]) -> Option<(std::fs::File, PathBuf)> {
    let real = inside(path, roots)?;
    let file = std::fs::File::open(&real).ok()?;
    let still = std::fs::canonicalize(&real).ok()? == real;
    (still && file.metadata().ok()?.is_file()).then_some((file, real))
}

/// The open file `file` (named `path`, for its type) as the answer to
/// `headers` (its Range).
pub(crate) async fn serve_file(file: std::fs::File, path: &FsPath, headers: &HeaderMap) -> Result<Response, ApiError> {
    let gone = || ApiError::not_found("No such file");
    let mut file = tokio::fs::File::from_std(file);
    let size = file.metadata().await.map_err(|_| gone())?.len();
    let kind = HeaderValue::from_static(content_type(path));
    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, len) = match parse_range(range, size) {
        Span::Full => (StatusCode::OK, 0, size),
        Span::Part(a, b) => (StatusCode::PARTIAL_CONTENT, a, b - a + 1),
        Span::Unsatisfiable => {
            let mut r = Response::new(Body::empty());
            *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                r.headers_mut().insert(header::CONTENT_RANGE, v);
            }
            return Ok(r);
        }
    };
    if start > 0 {
        file.seek(std::io::SeekFrom::Start(start)).await.map_err(|e| ApiError::internal(e.to_string()))?;
    }
    let body = Body::from_stream(tokio_util::io::ReaderStream::with_capacity(file.take(len), 64 * 1024));
    let mut r = Response::new(body);
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, kind);
    h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
    if status == StatusCode::PARTIAL_CONTENT
        && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{size}", start + len - 1))
    {
        h.insert(header::CONTENT_RANGE, v);
    }
    Ok(r)
}

fn resolve_locator(root: &FsPath, locator: &str) -> PathBuf {
    let p = FsPath::new(locator);
    if p.is_absolute() { p.to_owned() } else { root.join(p) }
}

/// The song's best local file inside the served folders, open: own real file
/// first, else a linked twin's real file, else own temporary file, else a
/// linked twin's temporary file.
fn best_file(shared: &Shared, track: TrackId) -> Result<Option<(std::fs::File, PathBuf)>, ApiError> {
    let sources = shared.lib.sources_of_track(track).map_err(db)?;
    let root = shared.rt.state().prefs.library_dir.clone();
    let roots = roots(shared);
    let saved = nikgob_core::model::score::SAVED_STREAM;
    let mut local: Vec<_> = sources
        .into_iter()
        .filter(|s| s.kind == SourceKind::LocalFile && s.available && s.trashed_at.is_none())
        .collect();
    local.sort_by_key(|s| (std::cmp::Reverse(s.is_active), std::cmp::Reverse(s.quality_score)));
    if let Some(found) = local
        .iter()
        .filter(|s| s.quality_score > saved)
        .find_map(|s| open_inside(&resolve_locator(&root, &s.locator), &roots))
    {
        return Ok(Some(found));
    }
    let twin = shared.lib.recording_local_source(track).map_err(db)?;
    if let Some(found) = twin
        .as_ref()
        .filter(|s| s.quality_score > saved)
        .and_then(|s| open_inside(&resolve_locator(&root, &s.locator), &roots))
    {
        return Ok(Some(found));
    }
    if let Some(found) = local
        .iter()
        .filter(|s| s.quality_score <= saved)
        .find_map(|s| open_inside(&resolve_locator(&root, &s.locator), &roots))
    {
        return Ok(Some(found));
    }
    Ok(twin.and_then(|s| open_inside(&resolve_locator(&root, &s.locator), &roots)))
}

/// The song's local file whose BLAKE3 the library knows as `hash`, inside
/// the served folders, open.
fn file_of_hash(shared: &Shared, track: TrackId, hash: &str) -> Result<Option<(std::fs::File, PathBuf, SourceId)>, ApiError> {
    let sources = shared.lib.sources_of_track(track).map_err(db)?;
    let root = shared.rt.state().prefs.library_dir.clone();
    let roots = roots(shared);
    Ok(sources
        .into_iter()
        .filter(|s| s.kind == SourceKind::LocalFile && s.available && s.trashed_at.is_none())
        .filter(|s| s.file_hash.as_deref().is_some_and(|h| h.eq_ignore_ascii_case(hash)))
        .find_map(|s| open_inside(&resolve_locator(&root, &s.locator), &roots).map(|(f, p)| (f, p, s.id))))
}

/// The BLAKE3 (hex) of the file at `path`.
fn blake3_of(path: &FsPath) -> std::io::Result<String> {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(path)?)?;
    Ok(h.finalize().to_hex().to_string())
}

/// The BLAKE3 of the open `file` at `path`: the one noted when it was last
/// read, while its size and change time are still those of then; else
/// read now (and noted).
pub(crate) fn hash_of_file(shared: &Shared, file: &std::fs::File, path: &FsPath) -> Result<String, ApiError> {
    let meta = file.metadata().map_err(|e| ApiError::internal(e.to_string()))?;
    let size = meta.len();
    let mtime = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_millis() as i64);
    let key = path.to_string_lossy();
    if let Some(mtime) = mtime
        && let Ok(Some((s, m, h))) = shared.lib.file_stamp(&key)
        && s == size
        && m == mtime
    {
        return Ok(h);
    }
    let sum = blake3_of(path).map_err(|e| ApiError::internal(e.to_string()))?;
    if let Some(mtime) = mtime
        && let Err(e) = shared.lib.put_file_stamp(&key, size, mtime, &sum)
    {
        log::warn!("media: the hash of {} not noted: {e}", path.display());
    }
    Ok(sum)
}

/// `GET /v1/media/tracks/{id}/audio`.
#[utoipa::path(
    get,
    path = "/v1/media/tracks/{id}/audio",
    tag = "media",
    params(
        ("id" = String, Path, description = "the track's id"),
        ("hash" = Option<String>, Query, description = "1: the file's BLAKE3 in the `x-nikgob-blake3` header; it must be this very file (the owner's devices only)"),
        ("profile" = Option<String>, Query, description = "orig: the file as it is, other formats later (the owner's devices only)"),
    ),
    responses(
        (status = 200, description = "The file as it is"),
        (status = 206, description = "A part of the file by Range"),
        (status = 400, body = crate::error::ErrorBody),
        (status = 403, body = crate::error::ErrorBody),
        (status = 404, body = crate::error::ErrorBody),
        (status = 416, description = "Range past the end of the file"),
    ),
    security(("bearer" = []), ("token" = []))
)]
pub async fn audio(
    State(sh): State<Arc<Shared>>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    Path(id): Path<String>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let id: TrackId = id.parse().map_err(|_| ApiError::bad_request("Invalid id"))?;
    let raw = raw.as_deref();
    // `hash=1`: the file's hash in a header; `hash=<blake3>`: exactly that
    // file of the song, its hash in the header too.
    let (hash, select) = match query_value(raw, "hash").as_deref() {
        None => (false, None),
        Some("1") => (true, None),
        Some(h) if crate::sync::is_hash(&h.to_ascii_lowercase()) => (true, Some(h.to_ascii_lowercase())),
        Some(_) => return Err(ApiError::bad_request("Invalid hash")),
    };
    let profile = query_value(raw, "profile");
    // The selectors of a copy are the owner's devices' only; the plain
    // route stays as it is.
    if profile.is_some() || select.is_some() {
        crate::sync::peer_of(&caller, paired.is_some())?;
    }
    // The form the file is asked in: the original only, for now (the
    // phone's Opus and MP3 come with the phone).
    if let Some(p) = profile {
        match nikgob_view::MeshFormat::parse(&p) {
            Some(f) if f.ready() => {}
            _ => return Err(ApiError::bad_request("No such format yet")),
        }
    }
    let shared = sh.clone();
    let found = blocking(move || {
        let picked = match &select {
            Some(h) => file_of_hash(&shared, id, h)?.map(|(f, p, s)| (f, p, Some(s))),
            None => best_file(&shared, id)?.map(|(f, p)| (f, p, None)),
        };
        let Some((file, path, source)) = picked else {
            return Ok(None);
        };
        let sum = if hash { Some(hash_of_file(&shared, &file, &path)?) } else { None };
        // The file asked for changed since the library hashed it (its tags
        // or cover rewritten in place): not that file any more. The library
        // notes the file as it is, so the device asks for it again by its
        // new hash once the sync brings it.
        if let (Some(want), Some(sum)) = (&select, &sum)
            && want != sum
        {
            if let Some(source) = source {
                let size = file.metadata().map(|m| m.len()).unwrap_or(0);
                match shared.lib.refresh_source_file(source, want, sum, size) {
                    Ok(true) => log::info!("media: {} changed in place; its hash is noted anew", path.display()),
                    Ok(false) => {}
                    Err(e) => log::warn!("media: the new hash of {} not noted: {e}", path.display()),
                }
            }
            return Ok(None);
        }
        Ok(Some((file, path, sum)))
    })
    .await?;
    let (file, path, sum) = found.ok_or_else(|| ApiError::not_found("The song's file is not here"))?;
    let compat_wav = query_value(raw, "compat").as_deref() == Some("wav");
    if compat_wav && path.extension().and_then(|e| e.to_str()).is_none_or(|e| !e.eq_ignore_ascii_case("wav")) {
        let permit = sh
            .wav_streams
            .clone()
            .try_acquire_owned()
            .map_err(|_| ApiError::rate_limited())?;
        drop(file);
        let duration_ms = blocking({
            let shared = sh.clone();
            move || shared.lib.get_track(id).map_err(db).map(|t| t.and_then(|tr| tr.duration_ms))
        })
        .await
        .ok()
        .flatten();
        let allowed_roots = roots(&sh);
        return serve_wav_stream(path, allowed_roots, duration_ms.map(i64::from), &headers, permit).await;
    }
    let mut r = serve_file(file, &path, &headers).await?;
    if let Some(ext) = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase)
        && let Ok(v) = HeaderValue::from_str(&ext)
    {
        r.headers_mut().insert(EXT_HEADER, v);
    }
    if let Some(sum) = sum
        && let Ok(v) = HeaderValue::from_str(&sum)
    {
        r.headers_mut().insert(HASH_HEADER, v);
    }
    Ok(r)
}

/// Builds a standard 44-byte RIFF/WAVE header for 16-bit signed little-endian PCM.
fn wav_header(sample_rate: u32, channels: u16, data_bytes: u32) -> [u8; 44] {
    let block_align = channels * 2;
    let byte_rate = sample_rate.saturating_mul(u32::from(block_align));
    let riff_size = if data_bytes == u32::MAX { u32::MAX } else { data_bytes.saturating_add(36) };
    let mut h = [0u8; 44];
    h[0..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&riff_size.to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    h[16..20].copy_from_slice(&16u32.to_le_bytes());
    h[20..22].copy_from_slice(&1u16.to_le_bytes()); // PCM
    h[22..24].copy_from_slice(&channels.to_le_bytes());
    h[24..28].copy_from_slice(&sample_rate.to_le_bytes());
    h[28..32].copy_from_slice(&byte_rate.to_le_bytes());
    h[32..34].copy_from_slice(&block_align.to_le_bytes());
    h[34..36].copy_from_slice(&16u16.to_le_bytes());
    h[36..40].copy_from_slice(b"data");
    h[40..44].copy_from_slice(&data_bytes.to_le_bytes());
    h
}

/// Streams decoded 16-bit PCM chunks into `tx`. On a mid-track decode error,
/// forwards `Err` immediately and aborts the stream rather than padding the
/// remaining `Content-Length` with silence.
fn pump_wav_pcm<F>(
    tx: &tokio::sync::mpsc::Sender<Result<axum::body::Bytes, std::io::Error>>,
    mut remaining: u64,
    total_known: bool,
    mut lead_skip: usize,
    mut read_chunk: F,
) where
    F: FnMut(&mut Vec<u8>) -> Result<bool, String>,
{
    let mut pcm_buf = Vec::with_capacity(64 * 1024);
    let mut out_chunk = Vec::with_capacity(32 * 1024);
    while remaining > 0 {
        pcm_buf.clear();
        match read_chunk(&mut pcm_buf) {
            Ok(true) => {
                let mut slice = pcm_buf.as_slice();
                if lead_skip > 0 {
                    if lead_skip >= slice.len() {
                        lead_skip -= slice.len();
                        continue;
                    }
                    slice = &slice[lead_skip..];
                    lead_skip = 0;
                }
                let take = (slice.len() as u64).min(remaining) as usize;
                out_chunk.extend_from_slice(&slice[..take]);
                remaining = remaining.saturating_sub(take as u64);
                if out_chunk.len() >= 32 * 1024 || remaining == 0 {
                    let bytes = axum::body::Bytes::from(std::mem::take(&mut out_chunk));
                    if tx.blocking_send(Ok(bytes)).is_err() {
                        return;
                    }
                }
            }
            Ok(false) => break,
            Err(e) => {
                log::warn!("media: wav stream decode error: {e}");
                let _ = tx.blocking_send(Err(std::io::Error::other(e)));
                return;
            }
        }
    }
    if !out_chunk.is_empty() && tx.blocking_send(Ok(axum::body::Bytes::from(out_chunk))).is_err() {
        return;
    }
    // Pad any tiny container frame-count rounding difference so Content-Length stays exact.
    if total_known {
        while remaining > 0 {
            let take = remaining.min(16 * 1024) as usize;
            if tx.blocking_send(Ok(axum::body::Bytes::from(vec![0u8; take]))).is_err() {
                return;
            }
            remaining -= take as u64;
        }
    }
}

/// Progressively decodes `path` (Opus/FLAC/MP3/AAC/...) into a 16-bit PCM WAV
/// stream with HTTP Range seek support so TV browsers (e.g. LG webOS) start
/// playback in <500ms without buffering or decoding the entire track in RAM.
pub(crate) async fn serve_wav_stream(
    path: PathBuf,
    allowed_roots: Vec<PathBuf>,
    fallback_duration_ms: Option<i64>,
    headers: &HeaderMap,
    permit: tokio::sync::OwnedSemaphorePermit,
) -> Result<Response, ApiError> {
    let mut decoder = tokio::task::spawn_blocking(move || -> Result<nikgob_audio::PcmDecoder, String> {
        let real = inside(&path, &allowed_roots).ok_or_else(|| "file outside allowed roots".to_owned())?;
        nikgob_audio::PcmDecoder::open(&real).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| ApiError::internal(e.to_string()))?
    .map_err(|e| ApiError::internal(format!("decode failed: {e}")))?;

    let sample_rate = decoder.sample_rate().max(8_000);
    let channels = decoder.channels().clamp(1, 2);
    let block_align = u64::from(channels) * 2;
    let total_frames = decoder.total_frames().or_else(|| {
        fallback_duration_ms
            .filter(|&ms| ms > 0)
            .map(|ms| (ms as u64).saturating_mul(u64::from(sample_rate)) / 1000)
    });

    let max_data = u64::from(u32::MAX - 36);
    let known_data_bytes = total_frames.map(|f| f.saturating_mul(block_align).min(max_data));
    let known_total_size = known_data_bytes.map(|d| 44 + d);

    let range = headers.get(header::RANGE).and_then(|v| v.to_str().ok());
    let (status, start, end, total_size) = if let Some(size) = known_total_size {
        match parse_range(range, size) {
            Span::Full => (StatusCode::OK, 0, size - 1, Some(size)),
            Span::Part(a, b) => (StatusCode::PARTIAL_CONTENT, a, b, Some(size)),
            Span::Unsatisfiable => {
                let mut r = Response::new(Body::empty());
                *r.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
                if let Ok(v) = HeaderValue::from_str(&format!("bytes */{size}")) {
                    r.headers_mut().insert(header::CONTENT_RANGE, v);
                }
                return Ok(r);
            }
        }
    } else {
        (StatusCode::OK, 0, u64::MAX, None)
    };

    let wav_hdr = wav_header(
        sample_rate,
        channels,
        known_data_bytes.map_or(u32::MAX, |d| d as u32),
    );
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Result<axum::body::Bytes, std::io::Error>>(8);

    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let mut remaining = if total_size.is_some() { end - start + 1 } else { u64::MAX };
        let mut cursor = start;

        // 1. Emit any requested slice of the 44-byte WAV header.
        if cursor < 44 && remaining > 0 {
            let take = ((44 - cursor).min(remaining)) as usize;
            let slice = wav_hdr[cursor as usize..cursor as usize + take].to_vec();
            if tx.blocking_send(Ok(axum::body::Bytes::from(slice))).is_err() {
                return;
            }
            cursor += take as u64;
            remaining = remaining.saturating_sub(take as u64);
        }

        if remaining == 0 {
            return;
        }

        // 2. Seek to exact requested PCM frame when starting mid-track.
        let pcm_offset = cursor.saturating_sub(44);
        let seek_frame = pcm_offset / block_align;
        let lead_skip = (pcm_offset % block_align) as usize;
        if seek_frame > 0 && let Err(e) = decoder.seek(seek_frame) {
            log::warn!("media: wav stream seek to frame {seek_frame} failed: {e}");
            let _ = tx.blocking_send(Err(std::io::Error::other(e.to_string())));
            return;
        }

        // 3. Stream decoded 16-bit PCM progressively in ~32 KiB chunks.
        pump_wav_pcm(&tx, remaining, total_size.is_some(), lead_skip, |buf| {
            decoder.read_i16_le(buf).map_err(|e| e.to_string())
        });
    });

    let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
    let mut r = Response::new(Body::from_stream(stream));
    *r.status_mut() = status;
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static("audio/wav"));
    if let Some(size) = total_size {
        let len = end - start + 1;
        h.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
        h.insert(header::CONTENT_LENGTH, HeaderValue::from(len));
        if status == StatusCode::PARTIAL_CONTENT
            && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{end}/{size}"))
        {
            h.insert(header::CONTENT_RANGE, v);
        }
    }
    Ok(r)
}

/// Where an album's cover is: a file (open), or a service's url.
enum CoverAt {
    File(std::fs::File, PathBuf),
    Web(String),
}

/// Validates that a cover redirect target uses `http(s)://` and is a valid
/// HTTP `Location` header value (preventing `Redirect::temporary` panics on
/// malformed or control-character-bearing strings).
fn valid_redirect_url(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://"))
        && HeaderValue::from_str(url).is_ok()
}

/// `GET /v1/media/albums/{id}/cover`.
#[utoipa::path(
    get,
    path = "/v1/media/albums/{id}/cover",
    tag = "media",
    params(("id" = String, Path, description = "the album's id")),
    responses(
        (status = 200, description = "The picture"),
        (status = 307, description = "The service's cover: its address"),
        (status = 404, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []), ("token" = []))
)]
pub async fn cover(State(sh): State<Arc<Shared>>, Path(id): Path<String>, headers: HeaderMap) -> Result<Response, ApiError> {
    let id: ReleaseId = id.parse().map_err(|_| ApiError::bad_request("Invalid id"))?;
    let shared = sh.clone();
    let at = blocking(move || {
        let roots = roots(&shared);
        Ok(shared.resolve_release_cover(id).and_then(|c| match c.web_url() {
            Some(url) => Some(CoverAt::Web(url.to_owned())),
            None => c.file().and_then(|p| open_inside(p, &roots)).map(|(f, p)| CoverAt::File(f, p)),
        }))
    })
    .await?;
    match at {
        Some(CoverAt::File(f, p)) => serve_file(f, &p, &headers).await,
        Some(CoverAt::Web(url)) if valid_redirect_url(&url) => Ok(Redirect::temporary(&url).into_response()),
        Some(CoverAt::Web(_)) | None => Err(ApiError::not_found("No cover")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        assert_eq!(parse_range(None, 1000), Span::Full);
        assert_eq!(parse_range(Some("bytes=0-499"), 1000), Span::Part(0, 499));
        assert_eq!(parse_range(Some("bytes=500-"), 1000), Span::Part(500, 999));
        assert_eq!(parse_range(Some("bytes=-100"), 1000), Span::Part(900, 999));
        assert_eq!(parse_range(Some("bytes=-5000"), 1000), Span::Part(0, 999));
        assert_eq!(parse_range(Some("bytes=900-5000"), 1000), Span::Part(900, 999));
        assert_eq!(parse_range(Some("bytes=999-999"), 1000), Span::Part(999, 999));
        assert_eq!(parse_range(Some("bytes=1000-"), 1000), Span::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=-0"), 1000), Span::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=0-"), 0), Span::Unsatisfiable);
        assert_eq!(parse_range(Some("bytes=5-1"), 1000), Span::Full, "backwards: ignored");
        assert_eq!(parse_range(Some("bytes=0-1,5-6"), 1000), Span::Full, "several: the whole file");
        assert_eq!(parse_range(Some("items=0-1"), 1000), Span::Full);
        assert_eq!(parse_range(Some("bytes=x-"), 1000), Span::Full);
        assert_eq!(parse_range(Some("bytes=-"), 1000), Span::Full);
        assert_eq!(parse_range(Some(" bytes= 10 - 20 "), 1000), Span::Part(10, 20));
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type(FsPath::new("a/b.FLAC")), "audio/flac");
        assert_eq!(content_type(FsPath::new("x.opus")), "audio/ogg");
        assert_eq!(content_type(FsPath::new("x.mp3")), "audio/mpeg");
        assert_eq!(content_type(FsPath::new("x.m4a")), "audio/mp4");
        assert_eq!(content_type(FsPath::new("cover.jpg")), "image/jpeg");
        assert_eq!(content_type(FsPath::new("noext")), "application/octet-stream");
    }

    #[test]
    fn cover_redirect_url_validation_rejects_bad_schemes_and_control_chars() {
        assert!(valid_redirect_url("https://cdn.example.com/cover.jpg"));
        assert!(valid_redirect_url("http://192.168.1.10/cover.png"));
        assert!(!valid_redirect_url("javascript:alert(1)"));
        assert!(!valid_redirect_url("file:///etc/passwd"));
        assert!(!valid_redirect_url("https://cdn.example.com/cover.jpg\r\nX-Injected: 1"));
        assert!(!valid_redirect_url(""));
    }

    /// A file is served whole, or the part asked for with its headers.
    #[tokio::test]
    async fn a_file_is_served_by_range() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.flac");
        std::fs::write(&path, (0u8..100).collect::<Vec<u8>>()).unwrap();
        let mut h = HeaderMap::new();
        let open = || std::fs::File::open(&path).unwrap();
        let full = serve_file(open(), &path, &h).await.unwrap();
        assert_eq!(full.status(), StatusCode::OK);
        assert_eq!(full.headers()[header::CONTENT_LENGTH], "100");
        assert_eq!(full.headers()[header::CONTENT_TYPE], "audio/flac");
        h.insert(header::RANGE, "bytes=10-19".parse().unwrap());
        let part = serve_file(open(), &path, &h).await.unwrap();
        assert_eq!(part.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(part.headers()[header::CONTENT_RANGE], "bytes 10-19/100");
        assert_eq!(part.headers()[header::CONTENT_LENGTH], "10");
        let bytes = axum::body::to_bytes(part.into_body(), 1024).await.unwrap();
        assert_eq!(bytes.as_ref(), &(10u8..20).collect::<Vec<u8>>()[..]);
        h.insert(header::RANGE, "bytes=200-".parse().unwrap());
        let none = serve_file(open(), &path, &h).await.unwrap();
        assert_eq!(none.status(), StatusCode::RANGE_NOT_SATISFIABLE);
        assert_eq!(none.headers()[header::CONTENT_RANGE], "bytes */100");
        // The hash a paired device checks its copy by is the whole file's.
        assert_eq!(blake3_of(&path).unwrap(), blake3::hash(&(0u8..100).collect::<Vec<u8>>()).to_hex().to_string());
    }

    /// Only files inside the served folders, links followed: a link in the
    /// library to a file outside is not served, `..` does not get out.
    #[test]
    fn only_files_inside_the_folders_are_served() {
        let lib = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let song = lib.path().join("a.flac");
        std::fs::write(&song, b"x").unwrap();
        let secret = outside.path().join("secret.txt");
        std::fs::write(&secret, b"s").unwrap();
        let roots = vec![std::fs::canonicalize(lib.path()).unwrap()];
        assert!(open_inside(&song, &roots).is_some());
        assert!(open_inside(&secret, &roots).is_none());
        assert!(open_inside(&lib.path().join("..").join(outside.path().file_name().unwrap()).join("secret.txt"), &roots).is_none());
        assert!(open_inside(&lib.path().join("missing.flac"), &roots).is_none());
        assert!(open_inside(lib.path(), &roots).is_none(), "a folder is not a file");
        #[cfg(unix)]
        {
            let link = lib.path().join("b.flac");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            assert!(open_inside(&link, &roots).is_none(), "a link to outside");
        }
    }

    #[tokio::test]
    async fn wav_stream_aborts_with_error_instead_of_padding_silence_on_decode_error() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let worker = tokio::task::spawn_blocking(move || {
            let mut step = 0usize;
            pump_wav_pcm(&tx, 1024 * 1024, true, 0, |buf| {
                step += 1;
                if step == 1 {
                    buf.extend_from_slice(&vec![0x55u8; 32 * 1024]);
                    Ok(true)
                } else {
                    Err("corrupt audio frame".to_owned())
                }
            });
        });
        let first = rx.recv().await.expect("first decoded chunk");
        assert_eq!(first.expect("first chunk ok").len(), 32 * 1024);
        let second = rx.recv().await.expect("decode error must propagate");
        assert!(second.is_err(), "mid-track decode error must fail stream instead of zero-padding");
        assert!(rx.recv().await.is_none(), "no silence padding after decode error");
        worker.await.unwrap();
    }

    #[tokio::test]
    async fn wav_stream_pads_small_clean_eof_rounding_slack() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        let worker = tokio::task::spawn_blocking(move || {
            let mut step = 0usize;
            pump_wav_pcm(&tx, 16, true, 0, |buf| {
                step += 1;
                if step == 1 {
                    buf.extend_from_slice(&[1, 2, 3, 4]);
                    Ok(true)
                } else {
                    Ok(false)
                }
            });
        });
        let mut out = Vec::new();
        while let Some(item) = rx.recv().await {
            out.extend_from_slice(&item.unwrap());
        }
        worker.await.unwrap();
        assert_eq!(out, vec![1, 2, 3, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    }
}
