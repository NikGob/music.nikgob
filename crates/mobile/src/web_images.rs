//! Streaming cover loader (`https://`) for the phone UI (PC `nikgob-phone` and
//! Android): bounded concurrency, disk cache, and Google/Deezer URL sizing so
//! thumbnails never download full-size artwork over mobile data.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError};

/// Un-decoded bytes kept in memory at once.
const BUDGET: usize = 8 << 20;
const DISK_LIMIT: u64 = 128 << 20;
const REPAINT_BATCH: Duration = Duration::from_millis(36);
/// Largest single cover accepted.
const MAX_BYTES: usize = 4 << 20;
/// Concurrent cover fetches (gentle on mobile radios).
const PARALLEL: usize = 6;
/// Retry delay after a transient failure.
const RETRY: Duration = Duration::from_secs(60);

enum Slot {
    Reading,
    Queued { seen: Instant },
    /// A download is running; `serial` says which one, so a result that arrives
    /// after the cover was asked anew is dropped instead of overwriting it.
    Fetching { serial: u64 },
    Ready { bytes: Arc<[u8]> },
    /// Uncached while the device is offline: returns an error without scheduling
    /// HTTP fetches or 60-second retry repaints until connectivity returns.
    Offline,
    Failed { error: String, at: Instant, gone: bool },
}

#[derive(Default)]
struct State {
    slots: HashMap<String, Slot>,
    order: VecDeque<String>,
    size: usize,
    queue: Vec<String>,
    running: usize,
    /// Counts the downloads started: a result is kept only by the download
    /// its slot still waits for.
    serial: u64,
    /// Covers asked anew while their download ran: their bytes are not
    /// written to the disk cache.
    stale: HashSet<String>,
}

struct Inner {
    state: Mutex<State>,
    http: reqwest::Client,
    cache_dir: Option<PathBuf>,
    // Initialized once by the first blocking worker to scan the directory.
    disk_size: OnceLock<Mutex<u64>>,
    wake: Arc<dyn Fn() + Send + Sync>,
    offline: Arc<AtomicBool>,
    on_stored: Option<Arc<dyn Fn() + Send + Sync>>,
    repaint_asked: AtomicBool,
}

pub struct WebImages {
    inner: Arc<Inner>,
    rt: tokio::runtime::Handle,
}

fn runtime() -> Option<&'static tokio::runtime::Runtime> {
    static RT: OnceLock<Option<tokio::runtime::Runtime>> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("mobile-web-images")
            .enable_all()
            .build()
            .map_err(|e| log::warn!("mobile web covers: no tokio runtime: {e}"))
            .ok()
    })
    .as_ref()
}

fn lock(m: &Mutex<State>) -> MutexGuard<'_, State> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl WebImages {
    pub const ID: &'static str = egui::generate_loader_id!(MobileWebImages);

    /// Installs the web cover loader and URL sizer on `ctx`.
    pub fn install(
        ctx: &egui::Context,
        cache_dir: PathBuf,
        wake: Arc<dyn Fn() + Send + Sync>,
        offline: Arc<AtomicBool>,
        on_stored: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        let Some(rt) = runtime() else { return };
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = match reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(8))
            .timeout(Duration::from_secs(20))
            .user_agent(concat!("nikgob-music/", env!("CARGO_PKG_VERSION")))
            .build()
        {
            Ok(c) => c,
            Err(e) => {
                log::warn!("mobile web covers: no http client: {e}");
                return;
            }
        };
        let inner = Arc::new(Inner {
            state: Mutex::default(),
            http,
            cache_dir: Some(cache_dir),
            disk_size: OnceLock::new(),
            wake,
            offline,
            on_stored,
            repaint_asked: AtomicBool::new(false),
        });
        let me = Arc::clone(&inner);
        rt.spawn_blocking(move || {
            if let Some(dir) = &me.cache_dir {
                me.disk_bytes(dir);
            }
        });
        nikgob_md3e::covers::set_web_sizer(ctx, sized_url);
        ctx.add_bytes_loader(Arc::new(Self { inner, rt: rt.handle().clone() }));
    }
}

impl Inner {
    fn is_offline(&self) -> bool {
        self.offline.load(Ordering::Acquire)
    }

    fn repaint(self: &Arc<Self>, rt: &tokio::runtime::Handle) {
        if !self.repaint_asked.swap(true, Ordering::AcqRel) {
            let me = Arc::clone(self);
            rt.spawn(async move {
                tokio::time::sleep(REPAINT_BATCH).await;
                me.repaint_asked.store(false, Ordering::Release);
                (me.wake)();
            });
        }
    }

    // A fast download may beat the startup worker. Serialize initialization
    // and writes so cleanup never sees an in-progress temporary file.
    fn disk_bytes(&self, dir: &Path) -> &Mutex<u64> {
        self.disk_size.get_or_init(|| {
            let _ = fs::create_dir_all(dir);
            Mutex::new(trim_cache(dir, DISK_LIMIT, true))
        })
    }

    fn cache_path(&self, uri: &str) -> Option<PathBuf> {
        let dir = self.cache_dir.as_ref()?;
        Some(dir.join(cache_key(uri)))
    }

    fn ready(&self, s: &mut State, uri: String, bytes: Arc<[u8]>) {
        s.size += bytes.len();
        s.order.push_back(uri.clone());
        s.slots.insert(uri, Slot::Ready { bytes });
        while s.size > BUDGET && s.order.len() > 1 {
            let Some(old) = s.order.pop_front() else { break };
            if let Some(Slot::Ready { bytes }) = s.slots.remove(&old) {
                s.size -= bytes.len();
            }
        }
    }

    fn pump(self: &Arc<Self>, rt: &tokio::runtime::Handle) {
        if self.is_offline() {
            return;
        }
        let mut to_start = Vec::new();
        {
            let mut s = lock(&self.state);
            while s.running < PARALLEL && !s.queue.is_empty() {
                // The cover drawn most recently first, so what is on screen
                // settles before what was scrolled past.
                let seen = |s: &State, u: &str| match s.slots.get(u) {
                    Some(Slot::Queued { seen }) => Some(*seen),
                    _ => None,
                };
                let Some(i) = (0..s.queue.len()).max_by_key(|&i| seen(&s, &s.queue[i])) else { break };
                let uri = s.queue.swap_remove(i);
                if seen(&s, &uri).is_none() {
                    continue;
                }
                s.serial += 1;
                let serial = s.serial;
                s.slots.insert(uri.clone(), Slot::Fetching { serial });
                s.running += 1;
                to_start.push((uri, serial));
            }
        }
        for (uri, serial) in to_start {
            let me = Arc::clone(self);
            let rt_handle = rt.clone();
            rt.spawn(async move {
                let res = me.fetch(&uri).await;
                let mut write = None;
                {
                    let mut s = lock(&me.state);
                    s.running = s.running.saturating_sub(1);
                    // Asked anew, or forgotten, while it ran: its bytes are
                    // not what is wanted any more.
                    let current = matches!(s.slots.get(&uri), Some(Slot::Fetching { serial: g }) if *g == serial);
                    let stale = s.stale.remove(&uri);
                    if current {
                        match res {
                            Ok(bytes) => {
                                if !stale {
                                    write = Some(Arc::clone(&bytes));
                                }
                                me.ready(&mut s, uri.clone(), bytes);
                            }
                            Err((error, gone)) => {
                                s.slots.insert(uri.clone(), Slot::Failed { error, at: Instant::now(), gone });
                            }
                        }
                    }
                }
                if let Some(bytes) = write {
                    // Off the async threads: the cover shows meanwhile.
                    let (me2, uri2) = (Arc::clone(&me), uri.clone());
                    rt_handle.spawn_blocking(move || me2.store(&uri2, &bytes, serial));
                }
                me.repaint(&rt_handle);
                me.pump(&rt_handle);
            });
        }
    }

    /// Writes the cover to the disk cache, off the async threads. The
    /// temporary name carries the download's generation, so two downloads of
    /// one cover never write the same file.
    fn store(&self, uri: &str, bytes: &[u8], serial: u64) {
        if !looks_like_image(bytes) {
            return;
        }
        let Some(path) = self.cache_path(uri) else { return };
        let tmp = path.with_extension(format!("{serial}.tmp"));
        let Some(dir) = path.parent() else { return };
        let mut size = self.disk_bytes(dir).lock().unwrap_or_else(PoisonError::into_inner);
        let old = fs::metadata(&path).map_or(0, |m| m.len());
        if fs::write(&tmp, bytes).and_then(|()| fs::rename(&tmp, &path)).is_err() {
            let _ = fs::remove_file(&tmp);
            return;
        }
        *size = size.saturating_sub(old) + bytes.len() as u64;
        if *size > DISK_LIMIT {
            *size = trim_cache(dir, DISK_LIMIT, false);
        }
        drop(size);
        if let Some(cb) = &self.on_stored {
            cb();
        }
    }

    fn remove_cached(&self, uri: &str) {
        let Some(path) = self.cache_path(uri) else { return };
        let Some(dir) = path.parent() else { return };
        let mut size = self.disk_bytes(dir).lock().unwrap_or_else(PoisonError::into_inner);
        if let Ok(meta) = fs::metadata(&path) && fs::remove_file(&path).is_ok() {
            *size = size.saturating_sub(meta.len());
        }
    }

    async fn fetch(&self, uri: &str) -> Result<Arc<[u8]>, (String, bool)> {
        let mut resp = self.http.get(uri).send().await.map_err(|e| (e.to_string(), false))?;
        let status = resp.status();
        if !status.is_success() {
            let gone = matches!(status.as_u16(), 404 | 410);
            return Err((format!("HTTP {}", status.as_u16()), gone));
        }
        if resp.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
            return Err(("too large".to_owned(), true));
        }
        let mut buf = Vec::new();
        while let Some(chunk) = resp.chunk().await.map_err(|e| (e.to_string(), false))? {
            if buf.len().saturating_add(chunk.len()) > MAX_BYTES {
                return Err(("too large".to_owned(), true));
            }
            buf.extend_from_slice(&chunk);
        }
        Ok(Arc::from(buf))
    }
}

impl BytesLoader for WebImages {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        if !uri.starts_with("https://") && !uri.starts_with("http://") {
            return Err(LoadError::NotSupported);
        }
        let now = Instant::now();
        let offline = self.inner.is_offline();
        let start_read = {
            let mut s = lock(&self.inner.state);
            match s.slots.get_mut(uri) {
                Some(Slot::Ready { bytes }) => {
                    return Ok(BytesPoll::Ready {
                        size: None,
                        bytes: Bytes::Shared(Arc::clone(bytes)),
                        mime: None,
                    });
                }
                Some(Slot::Reading | Slot::Fetching { .. }) => return Ok(BytesPoll::Pending { size: None }),
                Some(Slot::Queued { seen }) => {
                    if offline {
                        s.slots.insert(uri.to_owned(), Slot::Offline);
                        s.queue.retain(|u| u != uri);
                        return Err(LoadError::Loading("offline".to_owned()));
                    }
                    *seen = now;
                    return Ok(BytesPoll::Pending { size: None });
                }
                Some(Slot::Offline) => {
                    if offline {
                        return Err(LoadError::Loading("offline".to_owned()));
                    }
                    s.slots.insert(uri.to_owned(), Slot::Queued { seen: now });
                    s.queue.push(uri.to_owned());
                    false
                }
                Some(Slot::Failed { error, at, gone }) => {
                    if *gone {
                        return Err(LoadError::Loading(error.clone()));
                    }
                    if offline {
                        return Err(LoadError::Loading(error.clone()));
                    }
                    if now.saturating_duration_since(*at) < RETRY {
                        // Drawn now (only a drawn cover is loaded): a frame
                        // when it may be asked again, so an idle screen does
                        // not keep the placeholder after the network is back.
                        ctx.request_repaint_after(RETRY.saturating_sub(at.elapsed()));
                        return Err(LoadError::Loading(error.clone()));
                    }
                    s.slots.insert(uri.to_owned(), Slot::Queued { seen: now });
                    s.queue.push(uri.to_owned());
                    false
                }
                None => {
                    if self.inner.cache_dir.is_some() {
                        s.slots.insert(uri.to_owned(), Slot::Reading);
                        true
                    } else if offline {
                        s.slots.insert(uri.to_owned(), Slot::Offline);
                        return Err(LoadError::Loading("offline".to_owned()));
                    } else {
                        s.slots.insert(uri.to_owned(), Slot::Queued { seen: now });
                        s.queue.push(uri.to_owned());
                        false
                    }
                }
            }
        };

        if start_read {
            let me = Arc::clone(&self.inner);
            let uri_owned = uri.to_owned();
            let rt_handle = self.rt.clone();
            self.rt.spawn_blocking(move || {
                let hit = me.cache_path(&uri_owned).and_then(|p| read_cover(&p));
                let queued = {
                    let mut s = lock(&me.state);
                    if !matches!(s.slots.get(&uri_owned), Some(Slot::Reading)) {
                        false
                    } else if let Some(bytes) = hit {
                        me.ready(&mut s, uri_owned, Arc::from(bytes));
                        false
                    } else if me.is_offline() {
                        s.slots.insert(uri_owned, Slot::Offline);
                        false
                    } else {
                        s.slots.insert(uri_owned.clone(), Slot::Queued { seen: Instant::now() });
                        s.queue.push(uri_owned);
                        true
                    }
                };
                if queued {
                    me.pump(&rt_handle);
                } else {
                    me.repaint(&rt_handle);
                }
            });
        } else {
            self.inner.pump(&self.rt);
        }
        Ok(BytesPoll::Pending { size: None })
    }

    /// A cover no longer drawn: its bytes leave memory (the disk keeps
    /// them), and if it still waits for a download it leaves the queue.
    fn forget(&self, uri: &str) {
        // Asked anew: gone from memory and the disk.
        if let Some(url) = uri.strip_prefix(nikgob_md3e::covers::REFETCH) {
            {
                let mut s = lock(&self.inner.state);
                if matches!(s.slots.get(url), Some(Slot::Fetching { .. })) {
                    // A download running: its result is dropped, and the
                    // cover is asked again once that one is back.
                    s.stale.insert(url.to_owned());
                    if self.inner.is_offline() {
                        s.slots.insert(url.to_owned(), Slot::Offline);
                    } else {
                        s.slots.insert(url.to_owned(), Slot::Queued { seen: Instant::now() });
                        s.queue.push(url.to_owned());
                    }
                } else {
                    if let Some(Slot::Ready { bytes }) = s.slots.remove(url) {
                        s.size = s.size.saturating_sub(bytes.len());
                    }
                    s.slots.remove(url);
                    s.order.retain(|u| u != url);
                    s.queue.retain(|u| u != url);
                }
            }
            // The disk off the UI thread.
            let (inner, url) = (Arc::clone(&self.inner), url.to_owned());
            self.rt.spawn_blocking(move || inner.remove_cached(&url));
            return;
        }
        let mut s = lock(&self.inner.state);
        match s.slots.get(uri) {
            Some(Slot::Ready { .. }) => {
                if let Some(Slot::Ready { bytes }) = s.slots.remove(uri) {
                    s.size = s.size.saturating_sub(bytes.len());
                    s.order.retain(|u| u != uri);
                }
            }
            Some(Slot::Queued { .. } | Slot::Reading | Slot::Offline) => {
                s.slots.remove(uri);
                s.queue.retain(|u| u != uri);
            }
            // A download running finishes and its bytes leave by the budget;
            // a cover gone for good stays gone (asking it again only fails).
            _ => {}
        }
    }

    fn forget_all(&self) {
        let mut s = lock(&self.inner.state);
        s.slots.retain(|_, x| matches!(x, Slot::Fetching { .. } | Slot::Failed { gone: true, .. }));
        s.order.clear();
        s.queue.clear();
        s.size = 0;
    }

    fn byte_size(&self) -> usize {
        lock(&self.inner.state).size
    }
}

fn read_cover(path: &Path) -> Option<Vec<u8>> {
    let metadata = fs::metadata(path).ok()?;
    let len = metadata.len();
    if len == 0 || len > MAX_BYTES as u64 {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    // Approximate recency with mtime, limiting flash writes on repeated hits.
    let now = SystemTime::now();
    let stale = metadata.modified().map_or(true, |modified| {
        now.duration_since(modified).is_ok_and(|age| age > Duration::from_secs(6 * 3600))
    });
    if stale && let Ok(file) = fs::File::options().write(true).open(path) {
        let _ = file.set_modified(now);
    }
    Some(bytes)
}

fn looks_like_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xFF\xD8\xFF")
        || bytes.starts_with(b"\x89PNG")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
        || bytes.starts_with(b"GIF8")
}

fn trim_cache(dir: &Path, limit: u64, startup: bool) -> u64 {
    let mut files = Vec::new();
    let mut total = 0;
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        match path.extension().and_then(|ext| ext.to_str()) {
            Some("tmp") if startup => {
                let _ = fs::remove_file(path);
            }
            Some("img") => {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_file() {
                    total += meta.len();
                    files.push((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len(), path));
                }
            }
            _ => {}
        }
    }
    if total > limit {
        files.sort_unstable();
        for (_, len, path) in files {
            if total <= limit * 4 / 5 {
                break;
            }
            if fs::remove_file(path).is_ok() {
                total -= len;
            }
        }
    }
    total
}

/// Returns the disk-cached `.img` path for `url` if any rendered resolution
/// tier has already been stored in `cache_dir`.
pub fn cached_file(cache_dir: &Path, url: &str) -> Option<PathBuf> {
    let candidates = [
        sized_url(url, Some(544)),
        Some(url.to_owned()),
        sized_url(url, Some(256)),
        sized_url(url, None),
    ];
    for candidate in candidates.into_iter().flatten() {
        let path = cache_dir.join(cache_key(&candidate));
        if path.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
            return Some(path);
        }
    }
    None
}

/// Stable 128-bit FNV-1a hex filename for disk-caching `uri`.
fn cache_key(uri: &str) -> String {
    const OFFSET: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut h = OFFSET;
    for b in uri.as_bytes() {
        h ^= u128::from(*b);
        h = h.wrapping_mul(PRIME);
    }
    format!("{h:032x}.img")
}

/// Rewrites Google (YouTube Music) and Deezer cover URLs to the requested tier
/// so mobile screens fetch only the resolution they actually render.
pub fn sized_url(url: &str, tier: Option<u32>) -> Option<String> {
    google_sized(url, tier).or_else(|| deezer_sized(url, tier))
}

fn google_sized(url: &str, tier: Option<u32>) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split('/').next()?;
    if !host.ends_with(".googleusercontent.com") && !host.ends_with(".ggpht.com") {
        return None;
    }
    let (base, params) = url.rsplit_once('=')?;
    if params.contains('/') {
        return None;
    }
    let px = match tier {
        Some(t) if t <= 256 => 226,
        Some(t) if t <= 544 => 544,
        _ => 1200,
    };
    let mut parts = Vec::new();
    let mut saw_size = false;
    let mut already = false;
    for part in params.split('-') {
        if let Some(n) = part.strip_prefix('w').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            saw_size = true;
            if n.parse::<u32>().ok() == Some(px) {
                already = true;
            }
            parts.push(format!("w{px}"));
        } else if let Some(n) = part.strip_prefix('h').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            saw_size = true;
            if n.parse::<u32>().ok() == Some(px) {
                already = true;
            }
            parts.push(format!("h{px}"));
        } else if let Some(n) = part.strip_prefix('s').filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            saw_size = true;
            if n.parse::<u32>().ok() == Some(px) {
                already = true;
            }
            parts.push(format!("w{px}-h{px}"));
        } else {
            parts.push(part.to_owned());
        }
    }
    if !saw_size || already {
        return None;
    }
    Some(format!("{base}={}", parts.join("-")))
}

fn deezer_sized(url: &str, tier: Option<u32>) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let host = rest.split('/').next()?;
    if !host.ends_with(".dzcdn.net") {
        return None;
    }
    let (base, file) = url.rsplit_once('/')?;
    let (size, tail) = file.split_once('-')?;
    let (w, h) = size.split_once('x')?;
    if w.is_empty() || w != h || !w.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let px = match tier {
        Some(t) if t <= 256 => 250,
        Some(t) if t <= 544 => 500,
        _ => 1000,
    };
    if w.parse::<u32>().ok() == Some(px) {
        return None;
    }
    Some(format!("{base}/{px}x{px}-{tail}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_cleans_temps_and_evicts_least_recently_used_covers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let paths = ["a.img", "b.img", "c.img", "d.img"].map(|name| root.join(name));
        for (i, path) in paths.iter().enumerate() {
            fs::write(path, b"abc").expect("write");
            let file = fs::File::options().write(true).open(path).expect("open");
            file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000 + i as u64 * 60)).expect("mtime");
        }
        fs::write(root.join("a.1.tmp"), b"partial").expect("tmp");
        fs::write(root.join("keep.txt"), b"other").expect("other");
        assert!(read_cover(&paths[0]).is_some());
        // 12 exceeds 10. Evicting one would still leave 9, above the target of 8.
        assert_eq!(trim_cache(root, 10, true), 6);
        assert!(paths[0].exists() && paths[3].exists());
        assert!(!paths[1].exists() && !paths[2].exists());
        assert!(!root.join("a.1.tmp").exists());
        assert!(root.join("keep.txt").exists());
    }

    #[test]
    fn reading_a_recent_cover_preserves_its_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("recent.img");
        fs::write(&path, b"\xFF\xD8\xFF\xE0jpeg-data").unwrap();
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(3600)).unwrap();
        drop(file);
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(read_cover(&path).is_some());
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
    }

    fn test_inner(cache_dir: Option<PathBuf>) -> Inner {
        let _ = rustls::crypto::ring::default_provider().install_default();
        Inner {
            state: Mutex::default(),
            http: reqwest::Client::new(),
            cache_dir,
            disk_size: OnceLock::new(),
            wake: Arc::new(|| {}),
            offline: Arc::new(AtomicBool::new(false)),
            on_stored: None,
            repaint_asked: AtomicBool::new(false),
        }
    }

    fn loader() -> (WebImages, Arc<Inner>) {
        let inner = Arc::new(test_inner(None));
        let rt = runtime().expect("a runtime").handle().clone();
        (WebImages { inner: Arc::clone(&inner), rt }, inner)
    }

    /// Scrolling a cover off screen frees its bytes and drops it from the
    /// queue, but a download running finishes and a cover gone for good is
    /// not asked again.
    #[test]
    fn a_cover_scrolled_off_keeps_what_must_stay() {
        let (loader, inner) = loader();
        let (gone, running, ready) = ("https://x.invalid/gone.jpg", "https://x.invalid/running.jpg", "https://x.invalid/ready.jpg");
        {
            let mut s = lock(&inner.state);
            s.slots.insert(gone.to_owned(), Slot::Failed { error: "HTTP 404".to_owned(), at: Instant::now(), gone: true });
            s.slots.insert(running.to_owned(), Slot::Fetching { serial: 1 });
            s.slots.insert(ready.to_owned(), Slot::Ready { bytes: Arc::from(vec![0u8; 8]) });
            s.size = 8;
            s.order.push_back(ready.to_owned());
        }
        for uri in [gone, running, ready] {
            loader.forget(uri);
        }
        let s = lock(&inner.state);
        assert!(matches!(s.slots.get(gone), Some(Slot::Failed { gone: true, .. })), "gone for good stays gone");
        assert!(matches!(s.slots.get(running), Some(Slot::Fetching { .. })), "a download running is not dropped");
        assert!(s.slots.get(ready).is_none(), "bytes leave memory");
        assert_eq!(s.size, 0);
        assert!(s.order.is_empty());
    }

    /// «Обновить обложку» while the cover downloads: the result on its way is
    /// dropped (and not cached) and the cover is asked again.
    #[test]
    fn a_cover_asked_anew_while_it_downloads_is_asked_again() {
        let (loader, inner) = loader();
        let url = "https://x.invalid/refetch.jpg";
        {
            let mut s = lock(&inner.state);
            s.slots.insert(url.to_owned(), Slot::Fetching { serial: 7 });
            s.running = 1;
        }
        loader.forget(&format!("{}{url}", nikgob_md3e::covers::REFETCH));
        let s = lock(&inner.state);
        assert!(matches!(s.slots.get(url), Some(Slot::Queued { .. })), "asked again");
        assert!(s.queue.contains(&url.to_owned()));
        assert!(s.stale.contains(url), "the bytes on their way are not cached");
    }

    #[test]
    fn google_and_deezer_urls_resize_by_tier() {
        let yt = "https://lh3.googleusercontent.com/abc=w544-h544-l90-rj";
        assert_eq!(sized_url(yt, Some(128)).as_deref(), Some("https://lh3.googleusercontent.com/abc=w226-h226-l90-rj"));
        assert_eq!(sized_url(yt, Some(512)), None);
        assert_eq!(sized_url(yt, None).as_deref(), Some("https://lh3.googleusercontent.com/abc=w1200-h1200-l90-rj"));

        let dz = "https://cdn-images.dzcdn.net/images/cover/2e018122/1000x1000-000000-80-0-0.jpg";
        assert_eq!(
            sized_url(dz, Some(256)).as_deref(),
            Some("https://cdn-images.dzcdn.net/images/cover/2e018122/250x250-000000-80-0-0.jpg")
        );
        assert_eq!(sized_url(dz, None), None);
    }

    #[test]
    fn cache_keys_are_deterministic_and_distinct() {
        let a = cache_key("https://example.com/a.jpg");
        let b = cache_key("https://example.com/b.jpg");
        assert_eq!(a, cache_key("https://example.com/a.jpg"));
        assert_ne!(a, b);
        assert!(a.ends_with(".img"));
    }

    #[test]
    fn cached_file_checks_sized_and_exact_tiers_and_ignores_empty_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let yt = "https://lh3.googleusercontent.com/testcover=w1200-h1200-l90-rj";
        assert!(cached_file(dir.path(), yt).is_none());

        // Empty file is ignored.
        let p256 = dir.path().join(cache_key(&sized_url(yt, Some(256)).expect("256")));
        std::fs::write(&p256, b"").expect("write empty");
        assert!(cached_file(dir.path(), yt).is_none());

        // Non-empty 256 tier is found.
        std::fs::write(&p256, b"img256").expect("write 256");
        assert_eq!(cached_file(dir.path(), yt), Some(p256.clone()));

        // Higher-priority 544 tier wins when present.
        let p544 = dir.path().join(cache_key(&sized_url(yt, Some(544)).expect("544")));
        std::fs::write(&p544, b"img544").expect("write 544");
        assert_eq!(cached_file(dir.path(), yt), Some(p544));
    }

    #[test]
    fn disk_cache_rejects_html_and_preserves_existing_art() {
        let dir = tempfile::tempdir().unwrap();
        let inner = test_inner(Some(dir.path().to_owned()));
        let url = "https://example.com/cover.jpg";
        let html = b"<html>not an image</html>";
        inner.store(url, html, 1);
        assert!(cached_file(dir.path(), url).is_none());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        let image = b"\x89PNG\r\n\x1A\n";
        inner.store(url, image, 2);
        inner.store(url, html, 3);
        let path = cached_file(dir.path(), url).unwrap();
        assert_eq!(fs::read(path).unwrap().as_slice(), image);
        assert!(looks_like_image(b"GIF89a"));
        assert!(looks_like_image(b"RIFF....WEBP"));
        assert!(!looks_like_image(b"RIFF"));
        assert!(!looks_like_image(b"RIFF....WAVE"));
    }

    #[test]
    fn offline_mode_skips_http_queue_and_store_notifies_callback() {
        let dir = tempfile::tempdir().expect("tempdir");
        let stored = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let stored_cb = Arc::clone(&stored);
        let inner = Inner {
            on_stored: Some(Arc::new(move || {
                stored_cb.fetch_add(1, Ordering::Relaxed);
            })),
            ..test_inner(Some(dir.path().to_owned()))
        };
        inner.offline.store(true, Ordering::Release);
        let url = "https://example.com/offline-test.jpg";
        // Writing to disk invokes `on_stored` and makes `cached_file` hit.
        inner.store(url, b"\xFF\xD8\xFF\xE0jpeg-data", 1);
        assert_eq!(stored.load(Ordering::Relaxed), 1);
        assert!(cached_file(dir.path(), url).is_some());

        inner.store(url, b"<html>not an image</html>", 2);
        assert_eq!(stored.load(Ordering::Relaxed), 1);

        // When offline without a disk cache, `load` fails immediately without queueing HTTP.
        let (loader, loader_inner) = loader();
        loader_inner.offline.store(true, Ordering::Release);
        let ctx = egui::Context::default();
        assert!(loader.load(&ctx, "https://example.com/uncached.jpg").is_err());
        {
            let s = lock(&loader_inner.state);
            assert!(s.queue.is_empty(), "must not enqueue HTTP downloads while offline");
            assert!(matches!(s.slots.get("https://example.com/uncached.jpg"), Some(Slot::Offline)));
        }

        // Once back online (even with background enrichment off), the previously
        // offline visible cover immediately transitions out of `Slot::Offline`.
        loader_inner.offline.store(false, Ordering::Release);
        assert!(matches!(
            loader.load(&ctx, "https://example.com/uncached.jpg"),
            Ok(BytesPoll::Pending { .. })
        ));
        let s = lock(&loader_inner.state);
        assert!(
            matches!(
                s.slots.get("https://example.com/uncached.jpg"),
                Some(Slot::Queued { .. } | Slot::Fetching { .. } | Slot::Failed { .. })
            ),
            "online foreground load must leave Slot::Offline"
        );
    }
}
