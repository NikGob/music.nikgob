//! The [`Library`] handle: one writer connection plus a small pool of
//! read-only connections.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, RwLock};
use std::panic::Location;
use std::time::{Duration, Instant};

use nikgob_core::model::{DeviceId, Event, UnixMs};
use rusqlite::{Connection, OpenFlags, Transaction, TransactionBehavior};

use crate::error::Result;
use crate::migrations;
use crate::util::{meta_get, meta_set};

/// Maximum WAL file size retained after checkpoints (16 MiB).
const WAL_JOURNAL_SIZE_LIMIT: i64 = 16 * 1024 * 1024;
/// Auto-checkpoint threshold in pages (~4 MiB at 4 KiB pages).
const WAL_AUTOCHECKPOINT_PAGES: i64 = 1000;
/// Ephemeral `meta` key prefixes excluded from daily backups and pruned by TTL.
const EPHEMERAL_CACHE_PREFIXES: &[&str] = &[
    "cache.radio_new.",
    "cache.discography.",
    "cache.discover.",
    "cache.releases.",
    "cache.recs.",
    "cache.niche.",
];

/// SQLite connection pool profile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PoolProfile {
    /// Adapts reader count and per-connection page cache to system RAM.
    Adaptive,
    /// Compact fixed profile for headless daemons (2 readers x 4 MiB + 4 MiB writer).
    Headless,
}

/// Adaptive SQLite connection pool and page cache budget sized to system RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PoolTuning {
    readers: usize,
    writer_cache_kib: i64,
    reader_cache_kib: i64,
}

fn system_ram_mib() -> u64 {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:")
                && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
            {
                return kb / 1024;
            }
        }
    }
    // Desktop Windows/macOS fallback (8 GiB tier).
    8192
}

const fn pool_tuning_for(ram_mib: u64, is_android: bool) -> PoolTuning {
    if ram_mib <= 1024 {
        PoolTuning { readers: 1, writer_cache_kib: 4_000, reader_cache_kib: 4_000 }
    } else if ram_mib <= 2560 {
        PoolTuning { readers: 2, writer_cache_kib: 6_000, reader_cache_kib: 8_000 }
    } else if is_android {
        if ram_mib <= 4608 {
            PoolTuning { readers: 2, writer_cache_kib: 8_000, reader_cache_kib: 8_000 }
        } else {
            PoolTuning { readers: 2, writer_cache_kib: 8_000, reader_cache_kib: 12_000 }
        }
    } else if ram_mib <= 4608 {
        PoolTuning { readers: 2, writer_cache_kib: 8_000, reader_cache_kib: 12_000 }
    } else {
        PoolTuning { readers: 4, writer_cache_kib: 16_000, reader_cache_kib: 24_000 }
    }
}

fn pool_tuning() -> PoolTuning {
    pool_tuning_for(system_ram_mib(), cfg!(target_os = "android"))
}

fn pool_tuning_for_profile(profile: PoolProfile) -> PoolTuning {
    match profile {
        PoolProfile::Adaptive => pool_tuning(),
        PoolProfile::Headless => PoolTuning {
            readers: 2,
            writer_cache_kib: 4_000,
            reader_cache_kib: 4_000,
        },
    }
}

const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Pages one step of [`Library::backup_to`] copies (4 MB of 4 KB pages).
const BACKUP_STEP_PAGES: i32 = 1024;
/// The pause between two steps of a backup.
const BACKUP_PAUSE: Duration = Duration::from_millis(20);
/// Starts over (writes in between) a backup takes before it gives up: the
/// copy is tried again later, a step is never longer.
const BACKUP_RESTARTS: u32 = 20;
/// A read or a write that waits this long for its connection is logged…
const SLOW_WAIT: Duration = Duration::from_millis(250);
/// …and a write that keeps the writer this long.
const SLOW_WRITE: Duration = Duration::from_millis(500);

/// Cheap-to-clone handle to the library database.
///
/// Writes serialise through one connection. Reads use a pool of read-only
/// connections (WAL lets them run while a long import transaction is open), so
/// a UI query never waits behind a write. [`Library::open_in_memory`] has no
/// pool: reads share the writer connection.
#[derive(Clone)]
pub struct Library {
    inner: Arc<Inner>,
}

/// The listening events of a stamp ([`crate::events::stamp`]).
pub(crate) type KeptEvents = ((i64, i64, u64), Arc<Vec<Event>>);

struct Inner {
    writer: Mutex<Connection>,
    change_log_rev: AtomicU64,
    pending_changes: Arc<AtomicU64>,
    /// Where the last write that took the writer was asked from.
    writing: Mutex<Option<&'static Location<'static>>>,
    /// See [`Library::listening_events`].
    listening: Mutex<Option<KeptEvents>>,
    readers: Option<ReadPool>,
    device: RwLock<DeviceId>,
    /// The last [`Library::tick`] (wall-clock ms).
    last_ts: AtomicI64,
    /// The sync clock (see [`crate::sync`]); the change triggers read it
    /// through `sync_hlc()`.
    clock: Arc<AtomicI64>,
    /// Why syncing is off on this database (see [`Library::sync_blocked`]).
    sync_blocked: Option<String>,
    /// See [`Library::set_album_likes_tracks`]; the SQL reads it through
    /// `album_likes_tracks()`.
    album_likes_tracks: Arc<AtomicBool>,
    /// The database file (none in memory), for [`Library::backup_to`].
    path: Option<std::path::PathBuf>,
}

impl Drop for Inner {
    fn drop(&mut self) {
        // Close every read-only pooled connection BEFORE checkpointing so
        // SQLite can truncate `-wal` cleanly instead of leaving stale frames.
        drop(self.readers.take());
        if self.path.is_some() {
            let conn = lock(&self.writer);
            let _ = conn.execute_batch("PRAGMA optimize; PRAGMA wal_checkpoint(TRUNCATE);");
        }
    }
}

struct ReadPool {
    conns: Mutex<Vec<Connection>>,
    available: Condvar,
}

struct PooledConn<'a> {
    pool: &'a ReadPool,
    conn: Option<Connection>,
}

impl ReadPool {
    fn checkout(&self) -> PooledConn<'_> {
        let mut conns = lock(&self.conns);
        loop {
            if let Some(conn) = conns.pop() {
                return PooledConn {
                    pool: self,
                    conn: Some(conn),
                };
            }
            conns = self
                .available
                .wait(conns)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl Drop for PooledConn<'_> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            lock(&self.pool.conns).push(conn);
            self.pool.available.notify_one();
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding a connection leaves SQLite itself consistent
    // (open transactions roll back on drop), so poisoning is ignored.
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The functions the library's SQL calls: `album_likes_tracks()`, the
/// mode of [`Library::set_album_likes_tracks`]; `various_artists(name)`,
/// a compilation's artist line ([`nikgob_core::names::is_various_artists`]);
/// `foreign_script(name)`, a name in a script the user may not read
/// ([`nikgob_core::names::foreign_script`]).
fn add_functions(conn: &Connection, album_likes_tracks: &Arc<AtomicBool>) -> Result<()> {
    use rusqlite::functions::FunctionFlags;
    let flag = Arc::clone(album_likes_tracks);
    conn.create_scalar_function("album_likes_tracks", 0, FunctionFlags::SQLITE_UTF8, move |_| {
        Ok(flag.load(Ordering::Relaxed))
    })?;
    conn.create_scalar_function(
        "various_artists",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(nikgob_core::names::is_various_artists(&ctx.get::<String>(0)?)),
    )?;
    conn.create_scalar_function(
        "foreign_script",
        1,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |ctx| Ok(nikgob_core::names::foreign_script(&ctx.get::<String>(0)?)),
    )?;
    Ok(())
}

/// What the connections share: the album likes mode and the sync clock.
struct Shared {
    album_likes_tracks: Arc<AtomicBool>,
    clock: Arc<AtomicI64>,
}

/// The writer's functions, before anything (a migration's write fires the
/// change triggers, which read the clock), and the clock where it was left.
fn prepare_writer(writer: &Connection) -> Result<Shared> {
    let shared = Shared { album_likes_tracks: Arc::new(AtomicBool::new(false)), clock: Arc::new(AtomicI64::new(0)) };
    add_functions(writer, &shared.album_likes_tracks)?;
    crate::sync::register_clock(writer, Arc::clone(&shared.clock))?;
    // No such table before the sync migration.
    if let Ok(hlc) = writer.query_row("SELECT hlc FROM sync_clock WHERE id = 1", [], |r| r.get::<_, i64>(0)) {
        shared.clock.fetch_max(hlc, Ordering::Relaxed);
    }
    Ok(shared)
}

/// The library's SQL functions on a connection of its own to a library
/// database (a tool, a test writing through it): without them a write
/// that fires the change triggers fails («no such function: sync_hlc»).
/// Its sync clock starts where the database's was left.
pub fn register_functions(conn: &Connection) -> Result<()> {
    prepare_writer(conn).map(|_| ())
}

fn configure(conn: &Connection, writer: bool, cache_kib: i64) -> Result<()> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    // Hot reads (queue rows, cards, likes) keep their statements prepared.
    conn.set_prepared_statement_cache_capacity(64);
    conn.pragma_update(None, "temp_store", "MEMORY")?;
    // Adaptive per-connection page cache sized by system RAM (LIFO checkout keeps
    // 1–2 readers hot without oversubscribing low-RAM devices like Pi/Android).
    // No memory mapping: on Windows a file mapped by readers cannot be truncated
    // by the writer's checkpoint, and an I/O error in a mapping aborts the process.
    conn.pragma_update(None, "cache_size", -cache_kib)?;
    if writer {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "journal_size_limit", WAL_JOURNAL_SIZE_LIMIT)?;
        conn.pragma_update(None, "wal_autocheckpoint", WAL_AUTOCHECKPOINT_PAGES)?;
    } else {
        conn.pragma_update(None, "query_only", "ON")?;
    }
    Ok(())
}

/// Ensures the auxiliary `lyrics_text_meta` and `lyrics_meta` index tables and
/// their sync triggers exist (without bumping `SCHEMA_VERSION`), backfilling
/// existing rows once so `track_facts()` and `lyrics_stamp()` never scan
/// `lyrics` or `lyrics_text` text/JSON overflow pages.
fn ensure_lyrics_text_meta(conn: &mut Connection) -> Result<()> {
    // v4 fires `_au` on all column updates (including `track_id` merges),
    // cleans up `OLD` keys on rename/merge, and evaluates `has_lines`/`has_words`
    // using JSON array/object `$.lines` + `$.weak = 0` checks so plain Genius
    // and weak recognized lyrics are not misclassified as synced.
    const TEXT_META_KEY: &str = "lyrics_text_meta.v4";
    if meta_get(conn, TEXT_META_KEY)?.is_none() {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "DROP TABLE IF EXISTS lyrics_text_meta;
             CREATE TABLE lyrics_text_meta (
                 track_id   TEXT NOT NULL,
                 source     TEXT NOT NULL,
                 has_words  INTEGER NOT NULL DEFAULT 0,
                 has_lines  INTEGER NOT NULL DEFAULT 0,
                 fetched_at INTEGER NOT NULL DEFAULT 0,
                 PRIMARY KEY (track_id, source)
             ) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS lyrics_text_meta_words
                 ON lyrics_text_meta(track_id) WHERE has_words = 1;
             CREATE INDEX IF NOT EXISTS lyrics_text_meta_lines
                 ON lyrics_text_meta(track_id) WHERE has_lines = 1;
             DROP TRIGGER IF EXISTS lyrics_text_meta_ai;
             DROP TRIGGER IF EXISTS lyrics_text_meta_au;
             DROP TRIGGER IF EXISTS lyrics_text_meta_ad;
             CREATE TRIGGER lyrics_text_meta_ai AFTER INSERT ON lyrics_text
             BEGIN
                 DELETE FROM lyrics_text_meta
                  WHERE track_id = NEW.track_id AND source = NEW.source;
                 INSERT INTO lyrics_text_meta(track_id, source, has_words, has_lines, fetched_at)
                 VALUES (
                     NEW.track_id,
                     NEW.source,
                     CASE WHEN NEW.body IS NOT NULL AND instr(NEW.body, '\"words\":[{') > 0
                               AND (NOT json_valid(NEW.body) OR json_type(NEW.body) != 'object'
                                    OR COALESCE(json_extract(NEW.body, '$.weak'), 0) = 0)
                          THEN 1 ELSE 0 END,
                     CASE WHEN NEW.body IS NOT NULL AND json_valid(NEW.body)
                               AND ((json_type(NEW.body) = 'array' AND json_array_length(NEW.body) > 0)
                                    OR (json_type(NEW.body) = 'object' AND json_array_length(NEW.body, '$.lines') > 0
                                        AND COALESCE(json_extract(NEW.body, '$.weak'), 0) = 0))
                          THEN 1 ELSE 0 END,
                     NEW.fetched_at
                 );
             END;
             CREATE TRIGGER lyrics_text_meta_au AFTER UPDATE ON lyrics_text
             BEGIN
                 DELETE FROM lyrics_text_meta
                  WHERE (track_id = OLD.track_id AND source = OLD.source)
                     OR (track_id = NEW.track_id AND source = NEW.source);
                 INSERT INTO lyrics_text_meta(track_id, source, has_words, has_lines, fetched_at)
                 VALUES (
                     NEW.track_id,
                     NEW.source,
                     CASE WHEN NEW.body IS NOT NULL AND instr(NEW.body, '\"words\":[{') > 0
                               AND (NOT json_valid(NEW.body) OR json_type(NEW.body) != 'object'
                                    OR COALESCE(json_extract(NEW.body, '$.weak'), 0) = 0)
                          THEN 1 ELSE 0 END,
                     CASE WHEN NEW.body IS NOT NULL AND json_valid(NEW.body)
                               AND ((json_type(NEW.body) = 'array' AND json_array_length(NEW.body) > 0)
                                    OR (json_type(NEW.body) = 'object' AND json_array_length(NEW.body, '$.lines') > 0
                                        AND COALESCE(json_extract(NEW.body, '$.weak'), 0) = 0))
                          THEN 1 ELSE 0 END,
                     NEW.fetched_at
                 );
             END;
             CREATE TRIGGER lyrics_text_meta_ad AFTER DELETE ON lyrics_text
             BEGIN
                 DELETE FROM lyrics_text_meta WHERE track_id = OLD.track_id AND source = OLD.source;
             END;",
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO lyrics_text_meta(track_id, source, has_words, has_lines, fetched_at)
             SELECT track_id,
                    source,
                    CASE WHEN body IS NOT NULL AND instr(body, '\"words\":[{') > 0
                              AND (NOT json_valid(body) OR json_type(body) != 'object'
                                   OR COALESCE(json_extract(body, '$.weak'), 0) = 0)
                         THEN 1 ELSE 0 END,
                    CASE WHEN body IS NOT NULL AND json_valid(body)
                              AND ((json_type(body) = 'array' AND json_array_length(body) > 0)
                                   OR (json_type(body) = 'object' AND json_array_length(body, '$.lines') > 0
                                       AND COALESCE(json_extract(body, '$.weak'), 0) = 0))
                         THEN 1 ELSE 0 END,
                    fetched_at
               FROM lyrics_text",
            [],
        )?;
        meta_set(&tx, TEXT_META_KEY, "1")?;
        tx.commit()?;
    }

    const LYRICS_META_KEY: &str = "lyrics_meta.v2";
    if meta_get(conn, LYRICS_META_KEY)?.is_none() {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "DROP TABLE IF EXISTS lyrics_meta;
             CREATE TABLE lyrics_meta (
                 track_id     TEXT PRIMARY KEY,
                 instrumental INTEGER NOT NULL DEFAULT 0,
                 has_synced   INTEGER NOT NULL DEFAULT 0,
                 has_plain    INTEGER NOT NULL DEFAULT 0,
                 fetched_at   INTEGER NOT NULL DEFAULT 0
             ) WITHOUT ROWID;
             DROP TRIGGER IF EXISTS lyrics_meta_ai;
             DROP TRIGGER IF EXISTS lyrics_meta_au;
             DROP TRIGGER IF EXISTS lyrics_meta_ad;
             CREATE TRIGGER lyrics_meta_ai AFTER INSERT ON lyrics
             BEGIN
                 DELETE FROM lyrics_meta WHERE track_id = NEW.track_id;
                 INSERT INTO lyrics_meta(track_id, instrumental, has_synced, has_plain, fetched_at)
                 VALUES (
                     NEW.track_id,
                     CASE WHEN NEW.instrumental != 0 THEN 1 ELSE 0 END,
                     CASE WHEN COALESCE(NEW.synced, '') != '' THEN 1 ELSE 0 END,
                     CASE WHEN COALESCE(NEW.plain, '') != '' THEN 1 ELSE 0 END,
                     NEW.fetched_at
                 );
             END;
             CREATE TRIGGER lyrics_meta_au AFTER UPDATE ON lyrics
             BEGIN
                 DELETE FROM lyrics_meta WHERE track_id = OLD.track_id OR track_id = NEW.track_id;
                 INSERT INTO lyrics_meta(track_id, instrumental, has_synced, has_plain, fetched_at)
                 VALUES (
                     NEW.track_id,
                     CASE WHEN NEW.instrumental != 0 THEN 1 ELSE 0 END,
                     CASE WHEN COALESCE(NEW.synced, '') != '' THEN 1 ELSE 0 END,
                     CASE WHEN COALESCE(NEW.plain, '') != '' THEN 1 ELSE 0 END,
                     NEW.fetched_at
                 );
             END;
             CREATE TRIGGER lyrics_meta_ad AFTER DELETE ON lyrics
             BEGIN
                 DELETE FROM lyrics_meta WHERE track_id = OLD.track_id;
             END;",
        )?;
        tx.execute(
            "INSERT OR REPLACE INTO lyrics_meta(track_id, instrumental, has_synced, has_plain, fetched_at)
             SELECT track_id,
                    CASE WHEN instrumental != 0 THEN 1 ELSE 0 END,
                    CASE WHEN COALESCE(synced, '') != '' THEN 1 ELSE 0 END,
                    CASE WHEN COALESCE(plain, '') != '' THEN 1 ELSE 0 END,
                    fetched_at
               FROM lyrics",
            [],
        )?;
        meta_set(&tx, LYRICS_META_KEY, "1")?;
        tx.commit()?;
    }

    // Idempotent hot-path indexes (no SCHEMA_VERSION bump).
    const INDEXES_KEY: &str = "perf_indexes.v1";
    if meta_get(conn, INDEXES_KEY)?.is_none() {
        let tx = conn.transaction()?;
        tx.execute_batch(
            "CREATE INDEX IF NOT EXISTS event_type_ts
                 ON event(type, ts, id);
             CREATE INDEX IF NOT EXISTS source_kind_trashed
                 ON source(kind, trashed_at, track_id);
             CREATE INDEX IF NOT EXISTS track_active_quality
                 ON track(active_quality, seq)
                 WHERE deleted_at IS NULL AND in_library = 1;
             CREATE INDEX IF NOT EXISTS source_quality_ok
                 ON source_quality(source_id)
                 WHERE failed IS NULL;
             CREATE INDEX IF NOT EXISTS track_release_live
                 ON track(release_id, in_library, has_local, active_quality)
                 WHERE deleted_at IS NULL;",
        )?;
        meta_set(&tx, INDEXES_KEY, "1")?;
        tx.commit()?;
    }
    Ok(())
}

impl Library {
    /// Opens (creating and migrating if needed) the database at `path` using
    /// the adaptive system-RAM connection pool profile.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with_profile(path, PoolProfile::Adaptive)
    }

    /// Opens (creating and migrating if needed) the database at `path` with an
    /// explicit [`PoolProfile`] (e.g. [`PoolProfile::Headless`] for compact
    /// daemon RSS).
    pub fn open_with_profile(path: impl AsRef<Path>, profile: PoolProfile) -> Result<Self> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let tuning = pool_tuning_for_profile(profile);
        let mut writer = Connection::open(path)?;
        // Set INCREMENTAL auto_vacuum before the first table on brand-new databases.
        if migrations::user_version(&writer)? == 0 {
            let _ = writer.pragma_update(None, "auto_vacuum", "INCREMENTAL");
        }
        configure(&writer, true, tuning.writer_cache_kib)?;
        let shared = prepare_writer(&writer)?;
        migrations::migrate(&mut writer)?;
        // Activate INCREMENTAL auto_vacuum once on existing databases before
        // opening pooled readers; otherwise reclaim a small slice of freelist pages.
        // Note: SQLite's `PRAGMA auto_vacuum` immediately reports the pending value
        // in memory after `pragma_update`, so check `av != 2` *before* updating and
        // run the one-time `VACUUM` directly to persist INCREMENTAL in the file header.
        let av: i64 = writer.query_row("PRAGMA auto_vacuum", [], |r| r.get(0)).unwrap_or(0);
        if av != 2 {
            let _ = writer.pragma_update(None, "auto_vacuum", "INCREMENTAL");
            if writer.query_row("PRAGMA page_count", [], |r| r.get::<_, i64>(0)).unwrap_or(0) > 0
                && let Err(e) = writer.execute_batch("VACUUM")
            {
                log::warn!("library: one-time VACUUM for INCREMENTAL auto_vacuum skipped: {e}");
            }
        } else {
            let _ = writer.execute_batch("PRAGMA incremental_vacuum(200)");
        }

        let mut readers = Vec::with_capacity(tuning.readers);
        for _ in 0..tuning.readers {
            let conn = Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )?;
            configure(&conn, false, tuning.reader_cache_kib)?;
            readers.push(conn);
        }
        Self::from_parts(
            writer,
            Some(ReadPool {
                conns: Mutex::new(readers),
                available: Condvar::new(),
            }),
            Some(path.to_path_buf()),
            shared,
        )
    }

    /// A private in-memory database (tests). Reads share the writer connection.
    pub fn open_in_memory() -> Result<Self> {
        let tuning = pool_tuning();
        let mut writer = Connection::open_in_memory()?;
        configure(&writer, true, tuning.writer_cache_kib)?;
        let shared = prepare_writer(&writer)?;
        migrations::migrate(&mut writer)?;
        Self::from_parts(writer, None, None, shared)
    }

    fn from_parts(
        mut writer: Connection,
        readers: Option<ReadPool>,
        path: Option<std::path::PathBuf>,
        shared: Shared,
    ) -> Result<Self> {
        let Shared { album_likes_tracks, clock } = shared;
        ensure_lyrics_text_meta(&mut writer)?;
        if let Some(pool) = &readers {
            for conn in pool.conns.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                add_functions(conn, &album_likes_tracks)?;
            }
        }
        if writer.execute_batch("PRAGMA optimize(0x10002)").is_err() {
            let _ = writer.execute_batch("PRAGMA optimize");
        }
        // Count local trigger writes, initial backfill and remote merges alike.
        // The trigger is private to this writer and never travels in backups.
        let pending_changes = Arc::new(AtomicU64::new(0));
        let pending = Arc::clone(&pending_changes);
        writer.create_scalar_function("note_change", 0, rusqlite::functions::FunctionFlags::SQLITE_UTF8, move |_| {
            pending.fetch_add(1, Ordering::Relaxed);
            Ok(0_i64)
        })?;
        writer.execute_batch(
            "CREATE TEMP TRIGGER count_change AFTER INSERT ON main.change_log
             BEGIN SELECT note_change(); END;"
        )?;
        let device = match meta_get(&writer, "device_id")? {
            Some(id) => DeviceId(id),
            None => {
                let id = DeviceId::random();
                meta_set(&writer, "device_id", id.as_str())?;
                id
            }
        };
        let epoch_file = path.as_deref().map(crate::sync::epoch_file_of);
        let crate::sync::Installed { hlc, blocked: sync_blocked } = crate::sync::install(&mut writer, device.as_str(), epoch_file.as_deref())?;
        clock.fetch_max(hlc, Ordering::Relaxed);
        Ok(Self {
            inner: Arc::new(Inner {
                change_log_rev: AtomicU64::new(pending_changes.swap(0, Ordering::Relaxed)),
                pending_changes,
                writer: Mutex::new(writer),
                writing: Mutex::new(None),
                listening: Mutex::new(None),
                readers,
                device: RwLock::new(device),
                last_ts: AtomicI64::new(crate::sync::ms_of(hlc)),
                clock,
                sync_blocked,
                album_likes_tracks,
                path,
            }),
        })
    }

    /// How an album like works: off (the default), it saves the album
    /// alone and the album reads as liked exactly while it is saved; on, it
    /// likes every track of the album too, and the album reads as liked
    /// while all of them are (see [`Self::like_release`]).
    pub fn set_album_likes_tracks(&self, on: bool) {
        self.inner.album_likes_tracks.store(on, Ordering::Relaxed);
    }

    pub fn album_likes_tracks(&self) -> bool {
        self.inner.album_likes_tracks.load(Ordering::Relaxed)
    }

    /// Identity stamped into `updated_by` / `Event::device`. Generated on first
    /// open and persisted.
    pub fn device_id(&self) -> DeviceId {
        self.inner
            .device
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Replaces the device id (e.g. with the node's public key once sync exists).
    pub fn set_device_id(&self, id: DeviceId) -> Result<()> {
        self.write(|tx| {
            meta_set(tx, "device_id", id.as_str())?;
            tx.execute("UPDATE sync_clock SET node = ?1 WHERE id = 1", [id.as_str()])?;
            Ok(())
        })?;
        *self
            .inner
            .device
            .write()
            .unwrap_or_else(PoisonError::into_inner) = id;
        Ok(())
    }

    /// Timestamp for a user-data write (`updated_at`, shown and ordered
    /// by): the wall clock in unix ms, but strictly increasing within this
    /// handle, so two quick edits never share a timestamp (they would tie
    /// in "recent" orderings), and never behind the sync clock. Which edit
    /// wins a merge is the change log's version, not this.
    pub(crate) fn tick(&self) -> UnixMs {
        let floor = crate::util::now_ms().max(crate::sync::ms_of(self.inner.clock.load(Ordering::Relaxed)));
        let mut prev = self.inner.last_ts.load(Ordering::Relaxed);
        loop {
            let next = floor.max(prev + 1);
            match self.inner.last_ts.compare_exchange_weak(prev, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(_) => return next,
                Err(actual) => prev = actual,
            }
        }
    }

    /// Why syncing is off on this database: the copy of its sync epoch
    /// beside the file could not be written (none: it is on).
    pub fn sync_blocked(&self) -> Option<String> {
        self.inner.sync_blocked.clone()
    }

    /// Another device's row of version `seen` was merged in: the clock
    /// never gives a version up to it again.
    pub(crate) fn observe_clock(&self, seen: i64) {
        crate::sync::hlc_observe(&self.inner.clock, seen);
    }

    pub(crate) fn set_device_in_memory(&self, id: DeviceId) {
        *self
            .inner
            .device
            .write()
            .unwrap_or_else(PoisonError::into_inner) = id;
    }

    /// Whether this handle wraps a private in-memory database (no read pool).
    pub fn is_in_memory(&self) -> bool {
        self.inner.readers.is_none()
    }

    /// Schema version of the open database.
    pub fn schema_version(&self) -> Result<u32> {
        self.read(migrations::user_version)
    }

    /// Writes one consistent copy of the whole database into `dest` (a new
    /// or empty file) with SQLite's online backup, from a connection of its
    /// own (read-only; the readers' pool is never taken), in short steps of
    /// [`BACKUP_STEP_PAGES`] with a pause between them, so no read snapshot
    /// is held for long and the writer and checkpoints go on. A write in
    /// between makes SQLite start the copy over; after
    /// [`BACKUP_RESTARTS`] of those it gives up with an error (tried again
    /// later), never taking one long step. Blocking: never
    /// call it from the player loop.
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        self.backup_in_steps(dest, BACKUP_STEP_PAGES)
    }

    pub(crate) fn backup_in_steps(&self, dest: &Path, step_pages: i32) -> Result<()> {
        use rusqlite::backup::{Backup, StepResult};
        let from = self
            .inner
            .path
            .clone()
            .ok_or_else(|| crate::error::LibraryError::Invalid("the library is in memory".into()))?;
        let src = Connection::open_with_flags(&from, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
        src.busy_timeout(BUSY_TIMEOUT)?;
        let mut dst = Connection::open(dest)?;
        {
            let backup = Backup::new(&src, &mut dst)?;
            let mut waits = 0;
            let mut restarts = 0;
            let mut left = i32::MAX;
            loop {
                if restarts >= BACKUP_RESTARTS {
                    return Err(crate::error::LibraryError::Invalid("the library kept changing during its copy".into()));
                }
                match backup.step(step_pages)? {
                    StepResult::Done => break,
                    StepResult::More => {
                        let now = backup.progress().remaining;
                        if now > left {
                            restarts += 1;
                        }
                        left = now;
                        std::thread::sleep(BACKUP_PAUSE);
                    }
                    StepResult::Busy | StepResult::Locked if waits < 50 => {
                        waits += 1;
                        std::thread::sleep(Duration::from_millis(100));
                    }
                    _ => return Err(crate::error::LibraryError::Invalid("the library stayed busy for its copy".into())),
                }
            }
        }
        // Strip ephemeral recommendation/discovery JSON caches from the backup
        // file so daily backups never duplicate megabytes of disposable caches.
        let mut stripped = 0usize;
        for prefix in EPHEMERAL_CACHE_PREFIXES {
            if let Ok(n) = dst.execute("DELETE FROM meta WHERE key LIKE ?1", [format!("{prefix}%")]) {
                stripped += n;
            }
        }
        if stripped > 0 {
            let _ = dst.execute_batch("PRAGMA incremental_vacuum;");
        }
        dst.close().map_err(|(_, e)| e)?;
        Ok(())
    }

    /// Returns `(total_bytes, reclaimable_bytes)` for the on-disk SQLite
    /// database files (`library.sqlite`, `-wal`, `-shm`). `reclaimable_bytes`
    /// estimates `-wal` plus unused freelist pages (`freelist_count * page_size`).
    /// Returns `(0, 0)` for in-memory databases.
    pub fn db_disk_usage(&self) -> (u64, u64) {
        let Some(path) = self.inner.path.as_deref() else {
            return (0, 0);
        };
        let main_len = std::fs::metadata(path).map_or(0, |m| m.len());
        let wal_path = {
            let mut s = path.as_os_str().to_os_string();
            s.push("-wal");
            std::path::PathBuf::from(s)
        };
        let shm_path = {
            let mut s = path.as_os_str().to_os_string();
            s.push("-shm");
            std::path::PathBuf::from(s)
        };
        let wal_len = std::fs::metadata(&wal_path).map_or(0, |m| m.len());
        let shm_len = std::fs::metadata(&shm_path).map_or(0, |m| m.len());
        let total = main_len.saturating_add(wal_len).saturating_add(shm_len);

        let freelist_bytes = self
            .read(|c| {
                let page_size: i64 = c.query_row("PRAGMA page_size", [], |r| r.get(0))?;
                let freelist: i64 = c.query_row("PRAGMA freelist_count", [], |r| r.get(0))?;
                Ok((page_size.max(0) as u64).saturating_mul(freelist.max(0) as u64))
            })
            .unwrap_or(0);
        // Only count WAL as reclaimable once it grows past a tiny active tail
        // so normal idle operation doesn't suggest optimization for a few KB.
        let wal_reclaim = if wal_len >= 256 * 1024 { wal_len } else { 0 };
        let free_reclaim = if freelist_bytes >= 256 * 1024 { freelist_bytes } else { 0 };
        (total, wal_reclaim.saturating_add(free_reclaim))
    }

    /// Reclaims disposable SQLite storage safely without stalling writers:
    /// prunes expired ephemeral `cache.*` meta rows, runs incremental vacuum
    /// and `PRAGMA optimize` BEFORE checkpointing (so relocated freelist pages
    /// are flushed and `-wal` is actually truncated), runs a nonblocking passive
    /// WAL checkpoint followed by a short bounded (`250 ms`) truncate attempt,
    /// and releases idle SQLite page-cache memory without re-growing `-wal`.
    /// Returns `(freed_bytes, partial)` where `partial` is `true` if a reader
    /// held the WAL busy during truncation.
    pub fn optimize_storage(&self) -> Result<(u64, bool)> {
        let before = self.db_disk_usage().0;
        let mut partial = false;
        if let Err(e) = self.prune_ephemeral_cache(14 * 86_400_000, 64) {
            log::warn!("db: prune_ephemeral_cache failed during optimize: {e}");
            partial = true;
        }
        {
            let conn = lock(&self.inner.writer);
            // Vacuum and optimize BEFORE checkpointing so WAL truncation
            // flushes the relocated pages and shrinks both `library.sqlite`
            // and `-wal` in one pass.
            conn.execute_batch("PRAGMA incremental_vacuum(1000); PRAGMA optimize;")?;
            let passive_busy: i64 = conn
                .query_row("PRAGMA wal_checkpoint(PASSIVE)", [], |r| r.get(0))
                .unwrap_or(1);
            // Briefly lower busy_timeout so TRUNCATE never stalls runtime
            // writes for the default 5-second timeout when a reader is active.
            let _ = conn.busy_timeout(std::time::Duration::from_millis(250));
            let trunc = conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?))
            });
            let _ = conn.busy_timeout(std::time::Duration::from_millis(5000));
            match trunc {
                Ok((busy, log_pages, checkpointed)) => {
                    if busy != 0 || (log_pages > 0 && checkpointed < log_pages) {
                        partial = true;
                    }
                }
                Err(e) => {
                    log::warn!("db: wal_checkpoint(TRUNCATE) failed: {e}");
                    if passive_busy != 0 {
                        return Err(e.into());
                    }
                    partial = true;
                }
            }
            let _ = conn.execute_batch("PRAGMA shrink_memory;");
        }
        *lock(&self.inner.listening) = None;
        if let Some(pool) = &self.inner.readers {
            let conns = lock(&pool.conns);
            for conn in conns.iter() {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
        }
        let after = self.db_disk_usage().0;
        Ok((before.saturating_sub(after), partial))
    }

    /// Releases idle SQLite page-cache memory (`PRAGMA shrink_memory`) across
    /// the writer and every idle pooled reader connection and clears cached
    /// listening events. Safe to call periodically from background daemon
    /// maintenance loops.
    pub fn release_memory(&self) {
        *lock(&self.inner.listening) = None;
        {
            let conn = lock(&self.inner.writer);
            let _ = conn.execute_batch("PRAGMA shrink_memory;");
        }
        if let Some(pool) = &self.inner.readers {
            let conns = lock(&pool.conns);
            for conn in conns.iter() {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
        }
    }

    /// Releases idle SQLite page-cache memory across the writer and every
    /// currently idle pooled reader connection (`PRAGMA shrink_memory`),
    /// reclaims a small slice of freelist pages, and clears cached listening
    /// events. Non-blocking on the writer if a write is in progress; safe to
    /// call from `LowMemory`, `detach_ui`, or tray-hide handlers.
    pub fn shrink_memory(&self) {
        *lock(&self.inner.listening) = None;
        if let Ok(conn) = self.inner.writer.try_lock() {
            let _ = conn.execute_batch("PRAGMA shrink_memory; PRAGMA incremental_vacuum(200);");
        }
        if let Some(pool) = &self.inner.readers {
            let conns = lock(&pool.conns);
            for conn in conns.iter() {
                let _ = conn.execute_batch("PRAGMA shrink_memory;");
            }
        }
    }

    /// Deletes expired or excess ephemeral `cache.*` rows from `meta`
    /// (`cache.radio_new.*`, `cache.discography.*`, `cache.discover.*`,
    /// `cache.releases.*`, `cache.recs.*`, `cache.niche.*`). Keeps entries
    /// newer than `max_age_ms` up to `max_per_prefix` newest entries per prefix.
    pub fn prune_ephemeral_cache(&self, max_age_ms: i64, max_per_prefix: usize) -> Result<usize> {
        let now = crate::util::now_ms();
        let cutoff = now.saturating_sub(max_age_ms.max(0));
        self.write(|tx| {
            let mut removed = 0usize;
            for prefix in EPHEMERAL_CACHE_PREFIXES {
                let mut rows: Vec<(String, i64)> = {
                    let mut stmt = tx.prepare_cached("SELECT key, value FROM meta WHERE key LIKE ?1")?;
                    let mapped = stmt.query_map([format!("{prefix}%")], |r| {
                        let key: String = r.get(0)?;
                        let val: String = r.get(1)?;
                        let ts = val
                            .split_once('|')
                            .and_then(|(t, _)| t.parse::<i64>().ok())
                            .unwrap_or(0);
                        Ok((key, ts))
                    })?;
                    mapped.collect::<rusqlite::Result<_>>()?
                };
                if rows.is_empty() {
                    continue;
                }
                rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                for (idx, (key, ts)) in rows.into_iter().enumerate() {
                    if ts < cutoff || idx >= max_per_prefix {
                        removed += tx.execute("DELETE FROM meta WHERE key = ?1", [key])?;
                    }
                }
            }
            Ok(removed)
        })
    }

    /// The listening events kept from the last read, with their stamp.
    pub(crate) fn listening_kept(&self) -> Option<KeptEvents> {
        lock(&self.inner.listening).clone()
    }

    pub(crate) fn keep_listening(&self, stamp: (i64, i64, u64), events: Arc<Vec<Event>>) {
        *lock(&self.inner.listening) = Some((stamp, events));
    }

    /// Runs `f` against a read-only snapshot.
    #[track_caller]
    pub(crate) fn read<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        self.read_one(|conn| {
            let tx = conn.unchecked_transaction()?;
            f(&tx)
        })
    }

    /// A single statement already holds its own consistent snapshot.
    #[track_caller]
    pub(crate) fn read_one<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        match &self.inner.readers {
            Some(pool) => {
                let me = Location::caller();
                let asked = Instant::now();
                let pooled = pool.checkout();
                let waited = asked.elapsed();
                if waited >= SLOW_WAIT {
                    log::warn!("library: the read at {me} waited {} ms for a connection", waited.as_millis());
                }
                f(pooled.conn.as_ref().expect("checked-out connection"))
            }
            None => f(&lock(&self.inner.writer)),
        }
    }

    /// Committed change-log inserts since this handle opened, shared by clones.
    pub fn change_log_rev(&self) -> u64 {
        self.inner.change_log_rev.load(Ordering::Acquire)
    }

    // Only publish after commit, so a reader cannot cache old heads at a new
    // revision. Reset at the start to discard a failed transaction's count.
    fn commit_write<T>(&self, conn: &mut Connection, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        self.inner.pending_changes.store(0, Ordering::Relaxed);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx)?;
        tx.commit()?;
        let n = self.inner.pending_changes.load(Ordering::Relaxed);
        if n != 0 {
            self.inner.change_log_rev.fetch_add(n, Ordering::Release);
        }
        Ok(out)
    }

    /// Like [`Self::write`], but the commit is on the disk when this returns
    /// (`synchronous = FULL` for this one transaction: the WAL is flushed,
    /// and with it every commit before): for a row a file is deleted on
    /// the strength of.
    pub(crate) fn write_durable<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = lock(&self.inner.writer);
        conn.pragma_update(None, "synchronous", "FULL")?;
        let out = self.commit_write(&mut conn, f);
        let back = conn.pragma_update(None, "synchronous", "NORMAL");
        let out = out?;
        back?;
        Ok(out)
    }

    /// Runs on the writer connection outside a transaction (VACUUM).
    pub(crate) fn with_writer<T>(&self, f: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        let conn = lock(&self.inner.writer);
        f(&conn)
    }

    /// Runs `f` inside one write transaction (committed if `f` succeeds).
    /// There is one writer: a write that waits long behind another, or
    /// holds the others up long itself, is logged with both places.
    #[track_caller]
    pub(crate) fn write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let me = Location::caller();
        let asked = Instant::now();
        let mut conn = match self.inner.writer.try_lock() {
            Ok(conn) => conn,
            Err(_) => {
                let holder = *lock(&self.inner.writing);
                let conn = lock(&self.inner.writer);
                let waited = asked.elapsed();
                if waited >= SLOW_WAIT {
                    let by = holder.map_or_else(|| "another write".to_owned(), |h| format!("the write at {h}"));
                    log::warn!("library: the write at {me} waited {} ms behind {by}", waited.as_millis());
                }
                conn
            }
        };
        *lock(&self.inner.writing) = Some(me);
        let began = Instant::now();
        let out = self.commit_write(&mut conn, f);
        let held = began.elapsed();
        if held >= SLOW_WRITE {
            log::warn!("library: the write at {me} held the writer for {} ms", held.as_millis());
        }
        out
    }

    /// Like [`Self::write`], but returns `Ok(None)` immediately without waiting
    /// when another thread currently holds the SQLite writer connection.
    pub(crate) fn try_write<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<Option<T>> {
        let Ok(mut conn) = self.inner.writer.try_lock() else {
            return Ok(None);
        };
        self.commit_write(&mut conn, f).map(Some)
    }

    /// [`Self::write`] whose transaction is rolled back whatever `f` returns.
    pub(crate) fn write_rolled_back<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut conn = lock(&self.inner.writer);
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let out = f(&tx);
        tx.rollback()?;
        out
    }
}

impl std::fmt::Debug for Library {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Library")
            .field("pooled_reads", &self.inner.readers.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod hygiene_tests {
    use super::*;

    #[test]
    fn pool_tuning_scales_down_for_low_ram_and_android() {
        let pi = pool_tuning_for(1024, false);
        assert_eq!((pi.readers, pi.writer_cache_kib, pi.reader_cache_kib), (1, 4_000, 4_000));
        let android_4g = pool_tuning_for(4096, true);
        assert_eq!((android_4g.readers, android_4g.writer_cache_kib, android_4g.reader_cache_kib), (2, 8_000, 8_000));
        let android_8g = pool_tuning_for(8192, true);
        assert_eq!((android_8g.readers, android_8g.writer_cache_kib, android_8g.reader_cache_kib), (2, 8_000, 12_000));
        let desktop = pool_tuning_for(16384, false);
        assert_eq!((desktop.readers, desktop.writer_cache_kib, desktop.reader_cache_kib), (4, 16_000, 24_000));
    }

    #[test]
    fn db_enables_incremental_vacuum_truncates_wal_on_drop_and_prunes_ephemeral_cache() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("library.sqlite");
        {
            let lib = Library::open(&db_path).unwrap();
            let (av, limit): (i64, i64) = lib
                .with_writer(|c| {
                    Ok((
                        c.query_row("PRAGMA auto_vacuum", [], |r| r.get(0))?,
                        c.query_row("PRAGMA journal_size_limit", [], |r| r.get(0))?,
                    ))
                })
                .unwrap();
            assert_eq!(av, 2, "INCREMENTAL auto_vacuum must be active");
            assert_eq!(limit, WAL_JOURNAL_SIZE_LIMIT);

            // Populate ephemeral cache entries: 1 expired, 3 fresh (keep max 2).
            let now = crate::util::now_ms();
            let old = now - 30 * 86_400_000;
            lib.set_meta_value("cache.radio_new.expired", &format!("{old}|{{}}")).unwrap();
            lib.set_meta_value("cache.radio_new.fresh1", &format!("{}|{{}}", now - 3_000)).unwrap();
            lib.set_meta_value("cache.radio_new.fresh2", &format!("{}|{{}}", now - 2_000)).unwrap();
            lib.set_meta_value("cache.radio_new.fresh3", &format!("{}|{{}}", now - 1_000)).unwrap();
            lib.set_meta_value("keep.permanent", "1").unwrap();

            let pruned = lib.prune_ephemeral_cache(14 * 86_400_000, 2).unwrap();
            assert_eq!(pruned, 2);
            assert_eq!(lib.meta_value("cache.radio_new.expired").unwrap(), None);
            assert_eq!(lib.meta_value("cache.radio_new.fresh1").unwrap(), None);
            assert!(lib.meta_value("cache.radio_new.fresh2").unwrap().is_some());
            assert!(lib.meta_value("cache.radio_new.fresh3").unwrap().is_some());
            assert_eq!(lib.meta_value("keep.permanent").unwrap().as_deref(), Some("1"));

            // Online backup strips remaining ephemeral cache.* keys while keeping durable meta.
            let backup_path = dir.path().join("backup.sqlite");
            lib.backup_to(&backup_path).unwrap();
            let bconn = Connection::open(&backup_path).unwrap();
            let eph_left: i64 = bconn
                .query_row("SELECT COUNT(*) FROM meta WHERE key LIKE 'cache.radio_new.%'", [], |r| r.get(0))
                .unwrap();
            assert_eq!(eph_left, 0);
            let perm: Option<String> = meta_get(&bconn, "keep.permanent").unwrap();
            assert_eq!(perm.as_deref(), Some("1"));

            lib.shrink_memory();
            lib.release_memory();
        }
        // After dropping `Library`, pooled readers were closed first and WAL was truncated.
        let wal = dir.path().join("library.sqlite-wal");
        if wal.exists() {
            assert_eq!(std::fs::metadata(&wal).unwrap().len(), 0);
        }
    }

    #[test]
    fn headless_profile_uses_compact_pool_and_cache_budget() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("headless.sqlite");
        let lib = Library::open_with_profile(&db_path, PoolProfile::Headless).unwrap();
        let writer_cache: i64 = lib
            .with_writer(|c| Ok(c.query_row("PRAGMA cache_size", [], |r| r.get(0))?))
            .unwrap();
        let reader_cache: i64 = lib
            .read_one(|c| Ok(c.query_row("PRAGMA cache_size", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(writer_cache, -4_000);
        assert_eq!(reader_cache, -4_000);
        let reader_count = lib
            .inner
            .readers
            .as_ref()
            .map(|p| lock(&p.conns).len())
            .unwrap_or(0);
        assert_eq!(reader_count, 2);
        lib.release_memory();
    }

    #[test]
    fn lyrics_meta_updates_on_track_merge_and_rejects_plain_or_weak_json() {
        use nikgob_core::model::{ArtistCredit, Track};
        let lib = Library::open_in_memory().unwrap();
        let credit = ArtistCredit::single("Artist", None);
        let from = lib.upsert_track(&Track::new("Song A", credit.clone())).unwrap().id;
        let into = lib.upsert_track(&Track::new("Song B", credit)).unwrap().id;

        lib.put_lyrics(from, Some("[00:01.00] hello"), Some("hello"), false).unwrap();
        lib.put_lyrics_text(from, "genius", Some(r#"{"lines":[],"weak":false,"plain":"plain only"}"#)).unwrap();
        lib.put_lyrics_text(from, "whisper", Some(r#"{"lines":[{"text":"a","words":[{"text":"a"}]}],"weak":true}"#)).unwrap();
        lib.put_lyrics_text(from, "lrclib", Some(r#"[{"text":"synced line"}]"#)).unwrap();

        // Plain Genius and weak whisper JSON must not set has_lines/has_words; lrclib array must.
        let before: Vec<(String, i64, i64)> = lib
            .read(|c| {
                let mut stmt = c.prepare("SELECT source, has_words, has_lines FROM lyrics_text_meta WHERE track_id = ?1 ORDER BY source")?;
                let rows = stmt.query_map([from.to_string()], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
                Ok(rows.collect::<rusqlite::Result<_>>()?)
            })
            .unwrap();
        assert_eq!(
            before,
            vec![
                ("genius".into(), 0, 0),
                ("lrclib".into(), 0, 1),
                ("whisper".into(), 0, 0),
            ]
        );

        lib.merge_track_into(from, into).unwrap();

        // Merged `into` inherits lyrics_meta and lyrics_text_meta; `from` has zero orphan rows.
        let (old_lm, new_lm, old_tm, new_tm): (i64, i64, i64, i64) = lib
            .read(|c| {
                Ok((
                    c.query_row("SELECT COUNT(*) FROM lyrics_meta WHERE track_id = ?1", [from.to_string()], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM lyrics_meta WHERE track_id = ?1 AND has_synced = 1", [into.to_string()], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM lyrics_text_meta WHERE track_id = ?1", [from.to_string()], |r| r.get(0))?,
                    c.query_row("SELECT COUNT(*) FROM lyrics_text_meta WHERE track_id = ?1 AND has_lines = 1", [into.to_string()], |r| r.get(0))?,
                ))
            })
            .unwrap();
        assert_eq!((old_lm, new_lm, old_tm, new_tm), (0, 1, 0, 1));
    }
}
