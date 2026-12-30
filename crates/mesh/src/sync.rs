//! The library's sync with the owner's other devices. Each turn, each
//! paired owner device that is online and not turned off is asked how far
//! its changes go (`/v1/sync/heads`) and, when it has new ones, they are
//! taken table by table in pages (`/v1/sync/changes`) and merged here
//! ([`nikgob_library::Library::sync_apply`], on the blocking pool, one short
//! transaction a page) — at most [`PAGES_PER_TURN`] pages a device a turn,
//! the devices in turn, so a long first sync of one holds up neither the
//! others nor the pictures; while any has more, the next turn comes soon.
//! Pushing is the other side pulling from here. A device whose database is
//! another one (its epoch) or went back is taken from the beginning again:
//! merged, never wiped. A page from a clock more than five minutes ahead is
//! not taken («часы устройства спешат»). Errors back off (5 s doubling to
//! 5 min). Every request to the devices, heads and pictures too, is paced
//! to [`PACE`] (under the API's rate limit, with room for the rest). When
//! syncing is off on this database (its epoch's copy could not be kept),
//! nothing is asked and each device's row says so.
//!
//! Each turn the kept rows that are due are tried again; their counts are
//! on the device's row ([`Command::MeshSyncReport`]) with how a pull goes:
//! artists, albums and streams this device has under another id are the
//! blocker shown («Не все изменения приняты: N»).
//!
//! Pictures: the covers and artist photos this device has are hashed
//! (BLAKE3) a few at a time; those the synced rows name and this device
//! lacks (no file, or its file gone) are fetched by hash from a device that
//! has them, checked, and kept in the library's own cache
//! (`.musiclib/covers/sync/<hash>.<ext>`, which has to resolve inside the
//! library folder): never into an album folder.
//!
//! This device's id in the library becomes its node id here (once).

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::body::{Body, Bytes};
use nikgob_library::{Library, SYNC_TABLES, SyncCategory, SyncHeads, SyncPage, SyncTable};
use nikgob_view::{Command, MeshScope, MeshSyncChanges, MeshSyncError, MeshSyncView};
use tokio::time::Instant;
use super::Shared;

/// How often legacy peers (without `sync_rev`) are polled when idle, and
/// minimum interval between upkeep passes during a long multi-page pull.
const EVERY: Duration = Duration::from_secs(5);
/// Safety fallback poll interval for peers advertising an unchanged `sync_rev`.
const IDLE_POLL: Duration = Duration::from_secs(90);
/// Idle sweep cadence for picture indexing/fetching, conflict retries, and conflict counts.
const IDLE_SWEEP: Duration = Duration::from_secs(5 * 60);
/// How long the loop sleeps when no owner peers are online.
const OFFLINE_WAIT: Duration = Duration::from_secs(60);
/// The next turn while a device has more to take.
const SOON: Duration = Duration::from_millis(250);
/// The longest wait after errors.
const BACKOFF_MAX: Duration = Duration::from_secs(300);
/// A running pull reports at most this often.
const REPORT_EVERY: Duration = Duration::from_millis(500);
/// The least time between two requests to the devices (about 14 a second;
/// the API lets a caller 20).
const PACE: Duration = Duration::from_millis(70);
/// Maximum wall-clock time for a single peer sync HTTP request (headers + body)
/// so one stalled or sleeping peer cannot wedge sync for other peers.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// Pages taken from one device in a turn, at most.
const PAGES_PER_TURN: u32 = 20;
/// The largest answer taken.
const MAX_BODY: usize = 16 << 20;
/// The largest picture hashed or taken.
const MAX_PICTURE: u64 = 20 << 20;
/// Total LRU disk cap for `.musiclib/covers/sync/` (64 MiB on Android, 256 MiB elsewhere).
const SYNC_COVERS_CAP: u64 = if cfg!(target_os = "android") { 64 << 20 } else { 256 << 20 };
/// Age after which a leftover `.part` file in `.musiclib/covers/sync/` is swept during runtime.
const SYNC_PART_STALE: Duration = Duration::from_secs(30 * 60);
/// Pictures of this device hashed a turn.
const INDEX_BATCH: u32 = 100;
/// A picture file that could not be read is read again after this.
const INDEX_AGAIN: Duration = Duration::from_secs(3_600);
/// Pictures fetched a turn.
const FETCH_BATCH: usize = 32;
/// Picture rows looked through for those to fetch, a turn.
const SCAN_ROWS: u32 = 2_000;
/// A picture no device gave is asked again after this.
const FETCH_AGAIN: Duration = Duration::from_secs(600);
/// Pictures remembered as not given, at most.
const MISSES_MAX: usize = 2_000;
/// What a device's row says when syncing is off on this database.
fn blocked() -> MeshSyncError {
    MeshSyncError::Blocked
}

/// What the loop keeps of a device.
struct Peer {
    next: Instant,
    fails: u32,
    was_online: bool,
    /// Last advertised `sync_rev` fully synced from this peer.
    synced_rev: Option<u64>,
    /// When `/v1/sync/heads` last completed against this peer.
    last_checked: Option<Instant>,
    view: MeshSyncView,
    sent: Option<MeshSyncView>,
    pending_changes: MeshSyncChanges,
    last_report: Instant,
}

impl Peer {
    fn new() -> Self {
        Self {
            next: Instant::now(),
            fails: 0,
            was_online: false,
            synced_rev: None,
            last_checked: None,
            view: MeshSyncView::default(),
            sent: None,
            pending_changes: MeshSyncChanges::default(),
            last_report: Instant::now(),
        }
    }
}

/// Result of one [`pull`] turn against a peer.
struct PullDone {
    /// More pages remain to be fetched in subsequent turns.
    more: bool,
    /// Rows were applied, conflicts resolved, or new conflicts recorded.
    applied: bool,
}

/// Computes a deterministic revision token from local [`SyncHeads`] (epoch +
/// every synced table's `change_log` head).
pub(crate) fn heads_rev(heads: &SyncHeads) -> u64 {
    let mut h = blake3::Hasher::new();
    h.update(heads.epoch.as_bytes());
    h.update(&[0]);
    for (tbl, seq) in &heads.tables {
        h.update(tbl.as_bytes());
        h.update(&[0]);
        h.update(&seq.to_le_bytes());
    }
    let out = h.finalize();
    let bytes: [u8; 8] = out.as_bytes()[..8].try_into().expect("32-byte blake3 digest");
    u64::from_le_bytes(bytes)
}

/// Whether a peer is due for a `/v1/sync/heads` check at `now`.
///
/// Peers advertising `Some(rev)` skip `/v1/sync/heads` for up to [`IDLE_POLL`]
/// while `rev` matches `synced_rev`; legacy peers (`None`) keep [`EVERY`].
pub(crate) fn peer_due(
    advertised_rev: Option<u64>,
    synced_rev: Option<u64>,
    last_checked: Option<Instant>,
    next_retry: Instant,
    now: Instant,
) -> bool {
    if now < next_retry {
        return false;
    }
    match advertised_rev {
        Some(rev) if synced_rev == Some(rev) => {
            last_checked.is_none_or(|t| now.saturating_duration_since(t) >= IDLE_POLL)
        }
        Some(_) => true,
        None => last_checked.is_none_or(|t| now.saturating_duration_since(t) >= EVERY),
    }
}

/// Time until a peer becomes due for its next `/v1/sync/heads` poll.
pub(crate) fn next_peer_wait(
    advertised_rev: Option<u64>,
    synced_rev: Option<u64>,
    last_checked: Option<Instant>,
    next_retry: Instant,
    now: Instant,
) -> Duration {
    if now < next_retry {
        return next_retry.saturating_duration_since(now);
    }
    match advertised_rev {
        Some(rev) if synced_rev == Some(rev) => {
            last_checked.map_or(Duration::ZERO, |t| (t + IDLE_POLL).saturating_duration_since(now))
        }
        Some(_) => Duration::ZERO,
        None => last_checked.map_or(Duration::ZERO, |t| (t + EVERY).saturating_duration_since(now)),
    }
}

/// Why a pull did not go through.
#[derive(Debug, PartialEq, Eq)]
enum Failure {
    /// The device does not take sync (turned off there, not an owner).
    Refused,
    /// Its clock runs ahead: nothing of it is taken.
    Ahead,
    Other(String),
}

impl Failure {
    /// What the device's row shows, as data.
    fn shown(&self) -> MeshSyncError {
        match self {
            Self::Refused => MeshSyncError::Refused,
            Self::Ahead => MeshSyncError::ClockAhead,
            Self::Other(_) => MeshSyncError::Failed,
        }
    }
}

impl From<String> for Failure {
    fn from(e: String) -> Self {
        if e.starts_with("403") {
            Self::Refused
        } else if e.starts_with("409") {
            Self::Ahead
        } else {
            Self::Other(e)
        }
    }
}

/// Keeps the requests to the devices at least [`PACE`] apart.
struct Pacer {
    last: Option<Instant>,
}

impl Pacer {
    async fn wait(&mut self) {
        if let Some(last) = self.last {
            tokio::time::sleep_until(last + PACE).await;
        }
        self.last = Some(Instant::now());
    }
}

/// The wait after `fails` failures in a row.
pub(crate) fn backoff(fails: u32) -> Duration {
    EVERY.saturating_mul(1u32 << fails.min(6)).min(BACKOFF_MAX)
}

/// Classifies applied rows of `table` into `changes`.
pub(crate) fn record_table_changes(changes: &mut MeshSyncChanges, table: &SyncTable, applied_rows: u32) {
    if applied_rows == 0 {
        return;
    }
    match table.category {
        SyncCategory::Catalog => changes.catalog = true,
        SyncCategory::UserData => changes.user_data = true,
        SyncCategory::History => changes.history_events = changes.history_events.saturating_add(applied_rows),
        SyncCategory::Lyrics => changes.lyrics = true,
        SyncCategory::Sound => changes.sound = true,
        SyncCategory::Visuals => changes.visuals = true,
    }
}

/// Accumulates applied and conflict-resolved rows from a sync page of `table`.
pub(crate) fn record_page_applied(changes: &mut MeshSyncChanges, table: &str, taken: u32, resolved: u32) {
    if taken > 0
        && let Some(meta) = nikgob_library::sync_table(table)
    {
        record_table_changes(changes, meta, taken);
    }
    if resolved > 0 {
        let mut any_waiter = false;
        for waiter in SYNC_TABLES.iter().filter(|w| w.waits_on.contains(&table)) {
            record_table_changes(changes, waiter, resolved);
            any_waiter = true;
        }
        if let Some(meta) = nikgob_library::sync_table(table)
            && (!any_waiter || meta.identity != nikgob_library::sync::Identity::None)
        {
            record_table_changes(changes, meta, resolved);
        }
    }
}

/// Reports pull progress mid-turn without flushing accumulated `pending_changes`
/// (the end-of-turn [`report`] delivers them together).
fn report_progress(sh: &Shared, id: &str, p: &mut Peer) {
    if p.sent.as_ref() != Some(&p.view) {
        sh.rt.send(Command::MeshSyncReport {
            node_id: id.to_owned(),
            sync: p.view.clone(),
            changes: MeshSyncChanges::default(),
        });
        p.sent = Some(p.view.clone());
    }
    p.last_report = Instant::now();
}

fn report(sh: &Shared, id: &str, p: &mut Peer) {
    let changes = std::mem::take(&mut p.pending_changes);
    if p.sent.as_ref() != Some(&p.view) || !changes.is_empty() {
        sh.rt.send(Command::MeshSyncReport {
            node_id: id.to_owned(),
            sync: p.view.clone(),
            changes,
        });
        p.sent = Some(p.view.clone());
    }
    p.last_report = Instant::now();
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> nikgob_library::Result<T> + Send + 'static) -> Result<T, String> {
    tokio::task::spawn_blocking(f).await.map_err(|e| e.to_string())?.map_err(|e| e.to_string())
}

/// Awaits a response future and reads its bounded body within `timeout`.
async fn read_response_with_timeout<F, E>(
    fut: F,
    max: usize,
    timeout: Duration,
) -> Result<(http::StatusCode, Bytes), String>
where
    F: std::future::Future<Output = Result<http::Response<Body>, E>>,
    E: std::fmt::Display,
{
    tokio::time::timeout(timeout, async move {
        let resp = fut.await.map_err(|e| e.to_string())?;
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), max).await.map_err(|e| e.to_string())?;
        Ok((status, bytes))
    })
    .await
    .map_err(|_| "timed out".to_owned())?
}

/// A GET of the device's API (paced), its answer: the status and the body.
async fn get(sh: &Arc<Shared>, pace: &mut Pacer, id: &str, uri: &str, max: usize) -> Result<(http::StatusCode, Bytes), String> {
    pace.wait().await;
    let req = http::Request::get(uri).body(Body::empty()).map_err(|e| e.to_string())?;
    read_response_with_timeout(sh.request(id, req), max, REQUEST_TIMEOUT).await
}

/// A GET of the device's API, its JSON answer.
async fn get_json<T: serde::de::DeserializeOwned>(sh: &Arc<Shared>, pace: &mut Pacer, id: &str, uri: &str) -> Result<T, String> {
    let (status, bytes) = get(sh, pace, id, uri, MAX_BODY).await?;
    if !status.is_success() {
        let text = String::from_utf8_lossy(&bytes[..bytes.len().min(200)]).into_owned();
        return Err(format!("{}: {text}", status.as_u16()));
    }
    serde_json::from_slice(&bytes).map_err(|e| e.to_string())
}

/// What is left to take of each table: (table, from, up to).
pub(crate) fn pending(heads: &SyncHeads, cursors: &std::collections::BTreeMap<String, i64>) -> Vec<(&'static str, i64, i64)> {
    SYNC_TABLES
        .iter()
        .filter_map(|t| {
            let head = heads.tables.get(t.name).copied().unwrap_or(0);
            let at = cursors.get(t.name).copied().unwrap_or(0).min(head);
            (head > at).then_some((t.name, at, head))
        })
        .collect()
}

/// Takes what device `id` has new, at most `budget` pages.
async fn pull(sh: &Arc<Shared>, pace: &mut Pacer, lib: &Library, id: &str, p: &mut Peer, budget: u32) -> Result<PullDone, Failure> {
    let heads: SyncHeads = get_json(sh, pace, id, "/v1/sync/heads").await?;
    let cursors = {
        let (l, peer) = (lib.clone(), id.to_owned());
        blocking(move || l.sync_cursors(&peer)).await?
    };
    let mut at = cursors.tables;
    if cursors.epoch.as_deref() != Some(heads.epoch.as_str()) {
        // Met for the first time, or its database is another one now.
        let (l, peer, epoch) = (lib.clone(), id.to_owned(), heads.epoch.clone());
        blocking(move || l.sync_start_over(&peer, &epoch, &[])).await?;
        at.clear();
    }
    let back: Vec<&'static str> =
        SYNC_TABLES.iter().filter(|t| at.get(t.name).copied().unwrap_or(0) > heads.tables.get(t.name).copied().unwrap_or(0)).map(|t| t.name).collect();
    if !back.is_empty() {
        log::info!("sync: {id} went back in {}; taken again from the start", back.join(", "));
        let (l, peer, epoch, tables) = (lib.clone(), id.to_owned(), heads.epoch.clone(), back.clone());
        blocking(move || l.sync_start_over(&peer, &epoch, &tables)).await?;
        for t in &back {
            at.remove(*t);
        }
    }
    let todo = pending(&heads, &at);
    if todo.is_empty() {
        return Ok(PullDone { more: false, applied: false });
    }
    let left: u64 = todo.iter().map(|(_, from, to)| (to - from) as u64).sum();
    if p.view.running {
        // Going on from the last turn: the bar keeps what it had.
        p.view.total = p.view.done + left;
    } else {
        p.view.running = true;
        p.view.done = 0;
        p.view.total = left;
    }
    report_progress(sh, id, p);
    let (mut taken, mut resolved, mut conflicts, mut pages) = (0u64, 0u64, 0u64, 0u32);
    let mut more = false;
    'tables: for (table, from, head) in todo {
        let mut since = from;
        while since < head {
            if pages >= budget {
                more = true;
                break 'tables;
            }
            pages += 1;
            let uri = format!("/v1/sync/changes?table={table}&since={since}&limit={}", nikgob_library::sync::PAGE_ROWS);
            let page: SyncPage = get_json(sh, pace, id, &uri).await?;
            if page.table != table {
                return Err(Failure::Other(format!("asked for {table}, got {}", page.table)));
            }
            if nikgob_library::page_ahead(&page, nikgob_library::now_ms()) {
                log::warn!("sync: {id}'s clock runs more than five minutes ahead; nothing of it taken");
                return Err(Failure::Ahead);
            }
            let (next, page_more) = (page.next, page.more);
            let done = {
                let (l, peer) = (lib.clone(), id.to_owned());
                blocking(move || l.sync_apply(&page, &peer, true)).await?
            };
            if done.taken > 0 || done.resolved > 0 {
                record_page_applied(&mut p.pending_changes, table, done.taken, done.resolved);
            }
            taken += u64::from(done.taken);
            resolved += u64::from(done.resolved);
            conflicts += u64::from(done.held + done.waiting + done.identity);
            p.view.done += (next.min(head) - since).max(0) as u64;
            if next <= since {
                break;
            }
            since = next;
            if p.last_report.elapsed() >= REPORT_EVERY {
                report_progress(sh, id, p);
            }
            if !page_more {
                break;
            }
        }
    }
    let now = nikgob_library::now_ms();
    if !more {
        let (l, peer) = (lib.clone(), id.to_owned());
        blocking(move || l.sync_mark_ok(&peer, now)).await?;
    }
    if taken > 0 || resolved > 0 {
        p.view.last_ms = Some(now);
    }
    if taken > 0 || resolved > 0 || conflicts > 0 {
        if resolved > 0 {
            log::info!("sync: from {id}: {taken} rows applied, {resolved} conflicts resolved, {conflicts} conflicts");
        } else {
            log::info!("sync: from {id}: {taken} rows applied, {conflicts} conflicts");
        }
    }
    Ok(PullDone {
        more,
        applied: taken > 0 || resolved > 0 || conflicts > 0,
    })
}

/// The kept rows of `id` on its row; artists, albums and streams under
/// another id are the blocker shown.
async fn note_conflicts(lib: &Library, id: &str, p: &mut Peer) {
    let (l, peer) = (lib.clone(), id.to_owned());
    match blocking(move || l.sync_conflicts(&peer)).await {
        Ok(c) => {
            p.view.conflicts = c.identity;
            p.view.waiting = c.waiting;
            p.view.held = c.held;
            if c.identity > 0 && p.view.error.is_none() {
                p.view.error = Some(MeshSyncError::Conflicts(c.identity));
            }
        }
        Err(e) => log::warn!("sync: the kept rows of {id} not read: {e}"),
    }
}

// --------------------------------------------------------------- pictures

/// Where the picture a row names (`reference`) is: absolute, or in the
/// library folder.
pub(crate) fn picture_at(reference: &str, library: &Path) -> PathBuf {
    let p = Path::new(reference);
    if p.is_absolute() { p.to_owned() } else { library.join(p) }
}

/// The extension of a picture's bytes (none: not a picture).
pub(crate) fn picture_ext(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("jpg")
    } else if bytes.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("png")
    } else if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else if bytes.starts_with(b"GIF8") {
        Some("gif")
    } else {
        None
    }
}

/// The BLAKE3 hash of the picture in `bytes` (none: not a picture).
fn picture_hash(bytes: &[u8]) -> Option<String> {
    picture_ext(bytes)?;
    Some(blake3::hash(bytes).to_hex().to_string())
}

/// The bytes of the file at `path` (none: not a file, too big, not
/// readable).
fn read_picture(path: &Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_PICTURE {
        return None;
    }
    std::fs::read(path).ok()
}

/// Hashes a few covers and photos of this device (a reference is done only
/// once its file was read). Returns whether any picture rows were written.
async fn index_pictures(lib: &Library, library: PathBuf) -> bool {
    let l = lib.clone();
    let again = nikgob_library::now_ms() - INDEX_AGAIN.as_millis() as i64;
    let done = blocking(move || {
        let batch = l.pictures_to_index(INDEX_BATCH, again)?;
        let mut wrote = false;
        for (kind, id, reference) in batch {
            let path = picture_at(&reference, &library);
            let hash = read_picture(&path).and_then(|b| picture_hash(&b));
            if hash.is_some() {
                wrote = true;
            }
            l.put_picture(&kind, &id, &reference, hash.as_deref().map(|h| (h, path.as_path())))?;
        }
        Ok(wrote)
    })
    .await;
    match done {
        Ok(wrote) => wrote,
        Err(e) => {
            log::warn!("sync: pictures not hashed: {e}");
            false
        }
    }
}

/// Runs local picture indexing, tombstone pruning, and conflict retries.
/// Returns whether synced local tables changed.
async fn run_upkeep(lib: &Library, library: PathBuf) -> bool {
    let indexed = index_pictures(lib, library).await;
    let l = lib.clone();
    let resolved = match blocking(move || {
        let _ = l.sync_prune_tombstones();
        l.sync_retry()
    })
    .await
    {
        Ok(n) => n > 0,
        Err(e) => {
            log::warn!("sync: the kept rows not tried again: {e}");
            false
        }
    };
    indexed || resolved
}

/// The cache folder for pictures taken from devices, made if need be: its
/// real path, only when it is inside the library folder (a link out of it
/// is refused).
fn cache_dir(library: &Path) -> std::io::Result<PathBuf> {
    let dir = library.join(".musiclib").join("covers").join("sync");
    std::fs::create_dir_all(&dir)?;
    let real = std::fs::canonicalize(&dir)?;
    let root = std::fs::canonicalize(library)?;
    if !real.starts_with(&root) {
        return Err(std::io::Error::other(format!("{} is outside the library folder", real.display())));
    }
    Ok(real)
}

/// Sweeps stale `.part` files from the synced cover cache and enforces an LRU
/// total byte cap by evicting oldest-mtime image files first. Never follows
/// symlinks.
fn sweep_and_cap_sync_covers(dir: &Path, cap: u64, part_max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    let mut kept: Vec<(PathBuf, u64, SystemTime)> = Vec::new();
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
        if !meta.file_type().is_file() {
            continue;
        }
        let modified = meta.modified().unwrap_or(now);
        if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("part")) {
            if part_max_age.is_zero() || now.duration_since(modified).unwrap_or_default() >= part_max_age {
                let _ = std::fs::remove_file(&path);
            }
            continue;
        }
        let len = meta.len();
        total = total.saturating_add(len);
        kept.push((path, len, modified));
    }
    if total <= cap {
        return;
    }
    kept.sort_by_key(|(_, _, mtime)| *mtime);
    for (path, len, _) in kept {
        if total <= cap {
            break;
        }
        if std::fs::remove_file(&path).is_ok() {
            total = total.saturating_sub(len);
        }
    }
}

/// Writes `bytes` to `path` through a new `.part` beside it (never one
/// left from before: it is removed first).
fn write_through_part(dir: &Path, hash: &str, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let part = dir.join(format!("{hash}.part"));
    let open = || std::fs::OpenOptions::new().write(true).create_new(true).open(&part);
    let mut file = match open() {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(&part)?;
            open()?
        }
        Err(e) => return Err(e),
    };
    file.write_all(bytes)?;
    drop(file);
    std::fs::rename(&part, path)
}

/// Keeps picture `bytes` of `hash` in the cache of `library` and notes it.
/// Whether it is kept. A file already there under that name is used only
/// when it is that picture; else it is replaced (it is the cache's own).
fn keep_picture(lib: &Library, library: &Path, hash: &str, bytes: &[u8]) -> nikgob_library::Result<bool> {
    let Some(ext) = picture_ext(bytes) else { return Ok(false) };
    if blake3::hash(bytes).to_hex().as_str() != hash {
        return Ok(false);
    }
    let dir = cache_dir(library)?;
    let path = dir.join(format!("{hash}.{ext}"));
    let there = read_picture(&path).is_some_and(|b| blake3::hash(&b).to_hex().as_str() == hash);
    if !there {
        write_through_part(&dir, hash, &path, bytes)?;
    }
    lib.put_picture_file(hash, &path)?;
    Ok(true)
}

/// Up to [`FETCH_BATCH`] pictures to fetch: named by the synced rows, with
/// no file here or a file gone, not given lately (`skip`), looked for from
/// `cursor` on (in hash order, wrapping round). And where to look next turn.
fn pictures_to_fetch(lib: &Library, cursor: &str, skip: &HashSet<String>) -> nikgob_library::Result<(Vec<String>, String)> {
    let mut out = Vec::new();
    let mut at = cursor.to_owned();
    let mut scanned = 0u32;
    while out.len() < FETCH_BATCH && scanned < SCAN_ROWS {
        let rows = lib.pictures_wanted(&at, 200)?;
        if rows.is_empty() {
            // The end: round again from the start next turn.
            return Ok((out, String::new()));
        }
        scanned += rows.len() as u32;
        for (hash, file) in rows {
            at.clone_from(&hash);
            let lacking = file.is_none_or(|f| !f.is_file());
            if lacking && !skip.contains(&hash) {
                out.push(hash);
                if out.len() >= FETCH_BATCH {
                    break;
                }
            }
        }
    }
    Ok((out, at))
}

/// What the picture fetching keeps between turns.
#[derive(Default)]
struct Fetching {
    /// Hashes no device gave, and when.
    misses: HashMap<String, Instant>,
    /// Where the next look for pictures to fetch starts.
    cursor: String,
}

/// Fetches a few pictures this device lacks from `from` (devices that
/// answered this turn). Returns how many pictures were newly saved.
async fn fetch_pictures(sh: &Arc<Shared>, pace: &mut Pacer, lib: &Library, library: &Path, from: &[String], f: &mut Fetching) -> usize {
    if from.is_empty() {
        return 0;
    }
    let now = Instant::now();
    f.misses.retain(|_, at| now.duration_since(*at) < FETCH_AGAIN);
    let skip: HashSet<String> = f.misses.keys().cloned().collect();
    let wanted = {
        let (l, cursor) = (lib.clone(), f.cursor.clone());
        match blocking(move || pictures_to_fetch(&l, &cursor, &skip)).await {
            Ok((w, next)) => {
                f.cursor = next;
                w
            }
            Err(e) => {
                log::warn!("sync: the pictures to fetch not read: {e}");
                return 0;
            }
        }
    };
    let mut fetched = 0usize;
    let mut stalled_peers: HashSet<&str> = HashSet::new();
    for hash in wanted {
        let mut got = false;
        for id in from {
            if stalled_peers.contains(id.as_str()) {
                continue;
            }
            let uri = format!("/v1/sync/blob?hash={hash}");
            let (status, bytes) = match get(sh, pace, id, &uri, MAX_PICTURE as usize).await {
                Ok(ok) => ok,
                Err(e) => {
                    log::info!("sync: picture fetch from {id} failed ({e}); skipping peer for this turn");
                    stalled_peers.insert(id.as_str());
                    continue;
                }
            };
            if !status.is_success() {
                continue;
            }
            let (l, d, h) = (lib.clone(), library.to_path_buf(), hash.clone());
            match blocking(move || keep_picture(&l, &d, &h, &bytes)).await {
                Ok(true) => {
                    got = true;
                    fetched += 1;
                    break;
                }
                Ok(false) => log::info!("sync: the picture {hash} from {id} is not what it should be"),
                Err(e) => log::warn!("sync: the picture {hash} not kept: {e}"),
            }
        }
        if !got && stalled_peers.is_empty() {
            if f.misses.len() >= MISSES_MAX {
                f.misses.clear();
            }
            f.misses.insert(hash, Instant::now());
        }
        if stalled_peers.len() == from.len() {
            break;
        }
    }
    if fetched > 0 {
        let lib_dir = library.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || {
            if let Ok(dir) = cache_dir(&lib_dir) {
                sweep_and_cap_sync_covers(&dir, SYNC_COVERS_CAP, SYNC_PART_STALE);
            }
        })
        .await;
    }
    fetched
}

/// The devices in this turn's order: each turn starts one further, so none
/// is always last.
pub(crate) fn in_turn(mut members: Vec<String>, turn: usize) -> Vec<String> {
    members.sort();
    if !members.is_empty() {
        let n = turn % members.len();
        members.rotate_left(n);
    }
    members
}

/// The loop, until the mesh stops (it is aborted then).
pub(crate) async fn run(sh: Arc<Shared>) {
    let Some(lib) = sh.library.clone() else { return };
    let me = sh.key.public().to_string();
    {
        let (l, id) = (lib.clone(), me.clone());
        if let Err(e) = blocking(move || l.adopt_node_id(&id)).await {
            log::warn!("sync: this device's id not changed to its node id: {e}");
        }
    }
    {
        let lib_dir = sh.rt.state().prefs.library_dir.clone();
        if !lib_dir.as_os_str().is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                let dir = lib_dir.join(".musiclib").join("covers").join("sync");
                if dir.is_dir()
                    && let Ok(real) = std::fs::canonicalize(&dir)
                    && let Ok(root) = std::fs::canonicalize(&lib_dir)
                    && real.starts_with(&root)
                {
                    sweep_and_cap_sync_covers(&real, SYNC_COVERS_CAP, Duration::ZERO);
                }
            })
            .await;
        }
    }
    sh.refresh_sync_rev().await;
    let mut peers: HashMap<String, Peer> = HashMap::new();
    let mut pace = Pacer { last: None };
    let mut fetching = Fetching::default();
    let mut last_sweep: Option<Instant> = None;
    let mut last_active_upkeep: Option<Instant> = None;
    let mut recording_enabled: Option<bool> = None;
    let mut fetch_more = false;
    let mut wait = EVERY;
    for turn in 0usize.. {
        let mut poked = false;
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = sh.sync_poke.notified() => {
                poked = true;
            }
        }
        let (owner, members) = {
            let s = sh.state.lock();
            match s.ring.as_ref() {
                Some(r) => (
                    r.me.scope == MeshScope::Owner,
                    r.others().filter(|c| c.scope == MeshScope::Owner).map(|c| c.node.clone()).collect::<Vec<String>>(),
                ),
                None => (false, Vec::new()),
            }
        };
        let want_recording = owner && !members.is_empty();
        if recording_enabled != Some(want_recording) {
            let l = lib.clone();
            if let Err(e) = blocking(move || l.set_sync_recording(want_recording)).await {
                log::warn!("sync: recording mode ({want_recording}) update failed: {e}");
            } else {
                recording_enabled = Some(want_recording);
                if want_recording {
                    sh.refresh_sync_rev().await;
                }
            }
        }
        if sh.node.lock().is_none() {
            wait = OFFLINE_WAIT;
            continue;
        }
        if !want_recording {
            peers.clear();
            wait = OFFLINE_WAIT;
            continue;
        }
        peers.retain(|id, _| members.contains(id));
        if lib.sync_blocked().is_some() {
            for id in members {
                let p = peers.entry(id.clone()).or_insert_with(Peer::new);
                p.view.running = false;
                p.view.error = Some(blocked());
                report(&sh, &id, p);
            }
            wait = OFFLINE_WAIT;
            continue;
        }
        let any_online = members.iter().any(|id| sh.online(id));
        if !any_online {
            for id in &members {
                if let Some(p) = peers.get_mut(id) {
                    p.was_online = false;
                    if p.view.running {
                        p.view.running = false;
                        report(&sh, id, p);
                    }
                }
            }
            // Run picture indexing and conflict retry once on startup even when offline,
            // then stay quiet until a peer connects or the long offline fallback fires.
            if last_sweep.is_none() {
                let library = sh.rt.state().prefs.library_dir.clone();
                last_sweep = Some(Instant::now());
                if run_upkeep(&lib, library).await {
                    sh.refresh_sync_rev().await;
                }
            }
            wait = OFFLINE_WAIT;
            continue;
        }
        let off = {
            let l = lib.clone();
            blocking(move || l.sync_off_nodes()).await.unwrap_or_default()
        };
        let mut any_more = false;
        let mut any_applied = false;
        let mut picture_peers = Vec::new();
        let mut online_active = Vec::new();
        let mut pulled_ids: HashSet<String> = HashSet::new();
        let sweep_due = last_sweep.is_none_or(|at| at.elapsed() >= IDLE_SWEEP);
        for id in in_turn(members, turn) {
            let p = peers.entry(id.clone()).or_insert_with(Peer::new);
            let is_online = sh.online(&id);
            if off.contains(&id) || !is_online {
                if !is_online {
                    p.was_online = false;
                }
                if p.view.running {
                    p.view.running = false;
                    report(&sh, &id, p);
                }
                continue;
            }
            if !p.was_online {
                p.was_online = true;
                if p.fails > 0 {
                    p.fails = 0;
                    p.synced_rev = None;
                    p.last_checked = None;
                }
                p.next = Instant::now();
            }
            online_active.push(id.clone());
            let adv_rev = sh.peer_sync_rev(&id);
            let now = Instant::now();
            if !peer_due(adv_rev, p.synced_rev, p.last_checked, p.next, now) {
                if p.fails == 0 {
                    picture_peers.push(id.clone());
                }
                continue;
            }
            pulled_ids.insert(id.clone());
            match pull(&sh, &mut pace, &lib, &id, p, PAGES_PER_TURN).await {
                Ok(done) => {
                    p.fails = 0;
                    p.next = Instant::now();
                    p.view.error = None;
                    p.view.running = done.more;
                    if done.more {
                        any_more = true;
                        p.synced_rev = None;
                        p.last_checked = None;
                    } else {
                        p.synced_rev = adv_rev;
                        p.last_checked = Some(Instant::now());
                    }
                    if done.applied {
                        any_applied = true;
                    }
                    picture_peers.push(id.clone());
                }
                Err(e) => {
                    p.fails += 1;
                    p.next = Instant::now() + backoff(p.fails);
                    log::info!("sync: with {id} failed ({} in a row): {e:?}", p.fails);
                    p.view.error = Some(e.shown());
                    p.view.running = false;
                }
            }
        }
        // Upkeep (picture hashing + conflict retries), conflict counts, and cover
        // scans run only on startup, after rows are applied / sync_poke (throttled
        // during multi-page pulls), or on the periodic idle sweep.
        let run_maintenance = sweep_due
            || ((!any_more || last_active_upkeep.is_none_or(|at| at.elapsed() >= EVERY))
                && (any_applied || poked));
        let library = if run_maintenance || fetch_more {
            Some(sh.rt.state().prefs.library_dir.clone())
        } else {
            None
        };
        let mut upkeep_changed = false;
        if run_maintenance
            && let Some(dir) = library.clone()
        {
            upkeep_changed = run_upkeep(&lib, dir).await;
            let now = Instant::now();
            last_active_upkeep = Some(now);
            last_sweep = Some(now);
        }
        for id in &online_active {
            let Some(p) = peers.get_mut(id) else { continue };
            let check_conflicts = run_maintenance || p.sent.is_none() || (pulled_ids.contains(id) && p.fails > 0);
            if check_conflicts {
                note_conflicts(&lib, id, p).await;
            }
            report(&sh, id, p);
        }
        if (run_maintenance || fetch_more)
            && !picture_peers.is_empty()
            && !sh.is_metered_or_low_bandwidth()
            && let Some(dir) = library
        {
            let fetched = fetch_pictures(&sh, &mut pace, &lib, &dir, &picture_peers, &mut fetching).await;
            if fetched > 0 {
                sh.rt.send(Command::MeshPicturesSynced);
            }
            fetch_more = fetched >= FETCH_BATCH;
        } else {
            fetch_more = false;
        }
        if any_applied || upkeep_changed {
            sh.refresh_sync_rev().await;
        }
        let now = Instant::now();
        wait = if any_more || fetch_more {
            SOON
        } else {
            let mut next_wake = last_sweep.map_or(Duration::ZERO, |t| (t + IDLE_SWEEP).saturating_duration_since(now));
            for id in &online_active {
                let Some(p) = peers.get(id) else { continue };
                let adv = sh.peer_sync_rev(id);
                let due_in = next_peer_wait(adv, p.synced_rev, p.last_checked, p.next, now);
                next_wake = next_wake.min(due_in);
            }
            next_wake.clamp(SOON, IDLE_SWEEP)
        };
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    #[test]
    fn errors_back_off_up_to_five_minutes() {
        assert_eq!(backoff(1), Duration::from_secs(10));
        assert_eq!(backoff(2), Duration::from_secs(20));
        assert_eq!(backoff(5), Duration::from_secs(160));
        assert_eq!(backoff(6), BACKOFF_MAX);
        assert_eq!(backoff(40), BACKOFF_MAX);
    }

    #[test]
    fn only_tables_with_news_are_taken_in_their_order() {
        let mut heads = SyncHeads { epoch: "e".into(), tables: BTreeMap::new() };
        heads.tables.insert("track".into(), 50);
        heads.tables.insert("artist".into(), 40);
        heads.tables.insert("likes".into(), 7);
        let mut at = BTreeMap::new();
        at.insert("likes".to_owned(), 7);
        at.insert("artist".to_owned(), 10);
        let todo = pending(&heads, &at);
        assert_eq!(todo, vec![("artist", 10, 40), ("track", 0, 50)], "parents first, nothing for likes");
    }

    #[test]
    fn failures_show_what_went_wrong() {
        assert_eq!(Failure::from("403: off".to_owned()), Failure::Refused);
        let ahead = Failure::from("409: clock".to_owned()).shown();
        assert_eq!(ahead, MeshSyncError::ClockAhead);
        assert_eq!(ahead.text_in(nikgob_core::i18n::Locale::Ru), "Часы устройства спешат");
        assert_eq!(ahead.text_in(nikgob_core::i18n::Locale::En), "The device's clock is ahead");
        assert!(matches!(Failure::from("timed out".to_owned()), Failure::Other(_)));
    }

    #[test]
    fn the_devices_take_turns() {
        let m = || vec!["c".to_owned(), "a".to_owned(), "b".to_owned()];
        assert_eq!(in_turn(m(), 0), ["a", "b", "c"]);
        assert_eq!(in_turn(m(), 1), ["b", "c", "a"]);
        assert_eq!(in_turn(m(), 5), ["c", "a", "b"]);
        assert!(in_turn(Vec::new(), 3).is_empty());
    }

    /// Requests go at most about fourteen a second.
    #[tokio::test(start_paused = true)]
    async fn requests_are_paced() {
        let mut pace = Pacer { last: None };
        let start = Instant::now();
        for _ in 0..15 {
            pace.wait().await;
        }
        assert!(start.elapsed() >= PACE * 14);
        assert!(PACE * 15 >= Duration::from_secs(1));
    }

    #[test]
    fn pictures_are_known_by_their_bytes() {
        assert_eq!(picture_ext(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("jpg"));
        assert_eq!(picture_ext(b"\x89PNG\r\n"), Some("png"));
        assert_eq!(picture_ext(b"RIFF\0\0\0\0WEBPVP8 "), Some("webp"));
        assert_eq!(picture_ext(b"fLaC"), None);
        assert_eq!(picture_at("Кино/cover.jpg", Path::new("/music")), Path::new("/music").join("Кино/cover.jpg"));
    }

    /// A picture taken from a device lands in the cache under its hash,
    /// only when it is the picture asked for; a wrong file already there
    /// under that name is replaced, a right one is used.
    #[test]
    fn a_picture_is_kept_by_its_hash_in_the_cache() {
        let lib = Library::open_in_memory().unwrap();
        let library = tempfile::tempdir().unwrap();
        let bytes = [0xFF, 0xD8, 0xFF, 1, 2, 3];
        let hash = blake3::hash(&bytes).to_hex().to_string();
        assert!(!keep_picture(&lib, library.path(), &hash, b"\xFF\xD8\xFFother").unwrap(), "not the one asked for");
        assert!(!keep_picture(&lib, library.path(), &blake3::hash(b"text").to_hex(), b"text").unwrap(), "not a picture");
        let dir = cache_dir(library.path()).unwrap();
        let path = dir.join(format!("{hash}.jpg"));
        std::fs::write(&path, b"\xFF\xD8\xFFstale").unwrap();
        std::fs::write(dir.join(format!("{hash}.part")), b"left over").unwrap();
        assert!(keep_picture(&lib, library.path(), &hash, &bytes).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), bytes, "the wrong file replaced");
        assert_eq!(lib.picture_file(&hash).unwrap(), Some(path.clone()));
        assert!(keep_picture(&lib, library.path(), &hash, &bytes).unwrap(), "again: the file stays");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no part left");
    }

    /// The pictures to fetch: those whose file is not here, not those
    /// given up on lately.
    #[test]
    fn pictures_to_fetch_skip_what_is_here_and_what_was_not_given() {
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().join("here.jpg");
        std::fs::write(&here, b"\xff\xd8\xff").unwrap();
        let gone = dir.path().join("gone.jpg");
        for (i, h) in ["h1", "h2", "h3", "h4"].into_iter().enumerate() {
            let id = lib.upsert_artist(&nikgob_core::model::Artist::new(format!("A {i}"))).unwrap().id.to_string();
            lib.put_picture("artist", &id, &format!("{h}.jpg"), Some((h, here.as_path()))).unwrap();
            if h != "h1" {
                lib.put_picture_file(h, &gone).unwrap();
            }
        }
        let skip: HashSet<String> = ["h3".to_owned()].into();
        let (out, next) = pictures_to_fetch(&lib, "", &skip).unwrap();
        assert_eq!(out, ["h2", "h4"]);
        assert_eq!(next, "", "the end: round again");
    }

    #[test]
    fn every_synced_table_classifies_into_sync_changes() {
        for table in SYNC_TABLES {
            let mut zero = MeshSyncChanges::default();
            record_table_changes(&mut zero, table, 0);
            assert!(zero.is_empty(), "{} with 0 rows must stay empty", table.name);

            let mut one = MeshSyncChanges::default();
            record_table_changes(&mut one, table, 3);
            assert!(!one.is_empty(), "{} must map to a change flag", table.name);
            let expected = match table.name {
                "artist"
                | "release"
                | "track"
                | "release_artist"
                | "track_artist"
                | "artist_alias"
                | "track_alias"
                | "source"
                | "node_file"
                | "external_id" => MeshSyncChanges { catalog: true, ..MeshSyncChanges::default() },
                "playlist"
                | "playlist_entry"
                | "likes"
                | "release_selection"
                | "release_track_selection"
                | "track_put"
                | "rec_feedback"
                | "recording_link"
                | "recording_apart"
                | "track_fx"
                | "unwanted" => MeshSyncChanges { user_data: true, ..MeshSyncChanges::default() },
                "event" => MeshSyncChanges { history_events: 3, ..MeshSyncChanges::default() },
                "lyrics_pick"
                | "lyrics_show"
                | "lyrics"
                | "lyrics_text"
                | "lyrics_align"
                | "lyrics_align_done" => MeshSyncChanges { lyrics: true, ..MeshSyncChanges::default() },
                "analysis" | "sound_embedding" | "sound_sketch" => {
                    MeshSyncChanges { sound: true, ..MeshSyncChanges::default() }
                }
                "artist_photo" | "palette" | "picture" => {
                    MeshSyncChanges { visuals: true, ..MeshSyncChanges::default() }
                }
                other => panic!("untested synced table {other}"),
            };
            assert_eq!(one, expected, "table {}", table.name);
        }

        // Page-level helper accumulates event counts and ignores zero rows.
        let mut acc = MeshSyncChanges::default();
        record_page_applied(&mut acc, "event", 2, 0);
        record_page_applied(&mut acc, "event", 4, 0);
        assert!(acc.is_history_only());
        assert_eq!(acc.history_events, 6);
    }

    #[test]
    fn heads_rev_tracks_epoch_and_table_heads() {
        let mut a = SyncHeads { epoch: "e1".into(), tables: BTreeMap::new() };
        a.tables.insert("track".into(), 10);
        a.tables.insert("likes".into(), 3);
        assert_eq!(heads_rev(&a), heads_rev(&a));
        let mut b = a.clone();
        b.tables.insert("likes".into(), 4);
        assert_ne!(heads_rev(&a), heads_rev(&b));
        let mut c = a.clone();
        c.epoch = "e2".into();
        assert_ne!(heads_rev(&a), heads_rev(&c));
    }

    #[test]
    fn peer_due_skips_unchanged_sync_rev_until_idle_poll() {
        let t0 = Instant::now();
        // Matching sync_rev skips for 90 s, then runs safety fallback poll.
        assert!(!peer_due(Some(7), Some(7), Some(t0), t0, t0 + Duration::from_secs(5)));
        assert!(!peer_due(Some(7), Some(7), Some(t0), t0, t0 + IDLE_POLL - Duration::from_secs(1)));
        assert!(peer_due(Some(7), Some(7), Some(t0), t0, t0 + IDLE_POLL));
        assert_eq!(
            next_peer_wait(Some(7), Some(7), Some(t0), t0, t0 + Duration::from_secs(10)),
            IDLE_POLL - Duration::from_secs(10),
        );
        // Changed sync_rev polls immediately unless in error backoff.
        assert!(peer_due(Some(8), Some(7), Some(t0), t0, t0 + Duration::from_secs(1)));
        assert_eq!(next_peer_wait(Some(8), Some(7), Some(t0), t0, t0 + Duration::from_secs(1)), Duration::ZERO);
        assert!(!peer_due(Some(8), Some(7), Some(t0), t0 + Duration::from_secs(20), t0 + Duration::from_secs(5)));
        // Legacy peer (None) keeps the 5 s fallback cadence.
        assert!(!peer_due(None, None, Some(t0), t0, t0 + Duration::from_secs(4)));
        assert!(peer_due(None, None, Some(t0), t0, t0 + EVERY));
        assert_eq!(next_peer_wait(None, None, Some(t0), t0, t0 + Duration::from_secs(2)), Duration::from_secs(3));
    }

    #[test]
    fn sync_cover_cache_sweeps_parts_and_evicts_lru_over_cap() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("abc.part");
        std::fs::write(&part, b"partial").unwrap();

        let old = dir.path().join("old.jpg");
        let mid = dir.path().join("mid.jpg");
        let newest = dir.path().join("new.jpg");
        std::fs::write(&old, vec![1u8; 60]).unwrap();
        std::fs::write(&mid, vec![2u8; 60]).unwrap();
        std::fs::write(&newest, vec![3u8; 60]).unwrap();

        let now = SystemTime::now();
        let _ = std::fs::File::options().write(true).open(&old).unwrap().set_modified(now - Duration::from_secs(300));
        let _ = std::fs::File::options().write(true).open(&mid).unwrap().set_modified(now - Duration::from_secs(120));
        let _ = std::fs::File::options().write(true).open(&newest).unwrap().set_modified(now - Duration::from_secs(10));

        sweep_and_cap_sync_covers(dir.path(), 120, Duration::ZERO);
        assert!(!part.exists(), "startup sweep removes leftover .part files");
        assert!(!old.exists(), "oldest cover evicted to stay within cap");
        assert!(mid.exists());
        assert!(newest.exists());
    }

    #[tokio::test(start_paused = true)]
    async fn sync_request_timeout_unblocks_stalled_headers_and_bodies() {
        use futures_util::StreamExt as _;

        // Fast healthy response succeeds cleanly.
        let ok = read_response_with_timeout(
            async { Ok::<_, &'static str>(http::Response::new(Body::from("ok"))) },
            MAX_BODY,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(ok.0, http::StatusCode::OK);
        assert_eq!(&ok.1[..], b"ok");

        // Stalled request future (peer never responds) fails at REQUEST_TIMEOUT.
        let started = Instant::now();
        let err = read_response_with_timeout(
            std::future::pending::<Result<http::Response<Body>, &'static str>>(),
            MAX_BODY,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "timed out");
        assert!(started.elapsed() >= REQUEST_TIMEOUT);

        // Headers arrive immediately, then body stalls mid-stream -> still times out.
        let started = Instant::now();
        let stalled_body = Body::from_stream(
            futures_util::stream::once(async { Ok::<Bytes, std::io::Error>(Bytes::from_static(b"partial")) })
                .chain(futures_util::stream::pending()),
        );
        let err = read_response_with_timeout(
            async move { Ok::<_, &'static str>(http::Response::new(stalled_body)) },
            MAX_BODY,
            REQUEST_TIMEOUT,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "timed out");
        assert!(started.elapsed() >= REQUEST_TIMEOUT);
    }
}
