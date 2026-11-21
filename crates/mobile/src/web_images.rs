//! Streaming cover loader (`https://`) for the phone UI (PC `nikgob-phone` and
//! Android): bounded concurrency, disk cache, and Google/Deezer URL sizing so
//! thumbnails never download full-size artwork over mobile data.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError};

/// Un-decoded bytes kept in memory at once.
const BUDGET: usize = 6 << 20;
/// Largest single cover accepted.
const MAX_BYTES: usize = 4 << 20;
/// Concurrent cover fetches (gentle on mobile radios).
const PARALLEL: usize = 4;
/// Retry delay after a transient failure.
const RETRY: Duration = Duration::from_secs(60);

enum Slot {
    Reading,
    Queued { seen: Instant },
    Fetching,
    Ready { bytes: Arc<[u8]> },
    Failed { error: String, at: Instant, gone: bool },
}

#[derive(Default)]
struct State {
    slots: HashMap<String, Slot>,
    order: VecDeque<String>,
    size: usize,
    queue: Vec<String>,
    running: usize,
}

struct Inner {
    state: Mutex<State>,
    http: reqwest::Client,
    cache_dir: Option<PathBuf>,
    wake: Arc<dyn Fn() + Send + Sync>,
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
    pub fn install(ctx: &egui::Context, cache_dir: PathBuf, wake: Arc<dyn Fn() + Send + Sync>) {
        let Some(rt) = runtime() else { return };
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
        let cache_dir = std::fs::create_dir_all(&cache_dir).ok().map(|()| cache_dir);
        let inner = Arc::new(Inner {
            state: Mutex::default(),
            http,
            cache_dir,
            wake,
            repaint_asked: AtomicBool::new(false),
        });
        let me = Arc::clone(&inner);
        ctx.on_begin_pass("mobile-web-images", Arc::new(move |_| me.repaint_asked.store(false, Ordering::Relaxed)));
        nikgob_md3e::covers::set_web_sizer(ctx, sized_url);
        ctx.add_bytes_loader(Arc::new(Self { inner, rt: rt.handle().clone() }));
    }
}

impl Inner {
    fn repaint(&self) {
        if !self.repaint_asked.swap(true, Ordering::Relaxed) {
            (self.wake)();
        }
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
        let mut to_start = Vec::new();
        {
            let mut s = lock(&self.state);
            while s.running < PARALLEL && !s.queue.is_empty() {
                // Most recently drawn first (LIFO) so scrolling settles fast.
                let uri = s.queue.pop().unwrap();
                if matches!(s.slots.get(&uri), Some(Slot::Queued { .. })) {
                    s.slots.insert(uri.clone(), Slot::Fetching);
                    s.running += 1;
                    to_start.push(uri);
                }
            }
        }
        for uri in to_start {
            let me = Arc::clone(self);
            let rt_handle = rt.clone();
            rt.spawn(async move {
                let res = me.fetch(&uri).await;
                {
                    let mut s = lock(&me.state);
                    s.running = s.running.saturating_sub(1);
                    if matches!(s.slots.get(&uri), Some(Slot::Fetching)) {
                        match res {
                            Ok(bytes) => me.ready(&mut s, uri, bytes),
                            Err((error, gone)) => {
                                s.slots.insert(uri, Slot::Failed { error, at: Instant::now(), gone });
                            }
                        }
                    }
                }
                me.repaint();
                me.pump(&rt_handle);
            });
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
        if let Some(path) = self.cache_path(uri) {
            let tmp = path.with_extension("tmp");
            if std::fs::write(&tmp, &buf).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
        Ok(Arc::from(buf))
    }
}

impl BytesLoader for WebImages {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, _ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        if !uri.starts_with("https://") && !uri.starts_with("http://") {
            return Err(LoadError::NotSupported);
        }
        let now = Instant::now();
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
                Some(Slot::Reading | Slot::Fetching) => return Ok(BytesPoll::Pending { size: None }),
                Some(Slot::Queued { seen }) => {
                    *seen = now;
                    return Ok(BytesPoll::Pending { size: None });
                }
                Some(Slot::Failed { error, at, gone }) => {
                    if *gone || now.saturating_duration_since(*at) < RETRY {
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
                let hit = me.cache_path(&uri_owned).and_then(|p| std::fs::read(p).ok());
                let queued = {
                    let mut s = lock(&me.state);
                    if !matches!(s.slots.get(&uri_owned), Some(Slot::Reading)) {
                        false
                    } else if let Some(bytes) = hit.filter(|b| !b.is_empty() && b.len() <= MAX_BYTES) {
                        me.ready(&mut s, uri_owned, Arc::from(bytes));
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
                    me.repaint();
                }
            });
        } else {
            self.inner.pump(&self.rt);
        }
        Ok(BytesPoll::Pending { size: None })
    }

    fn forget(&self, uri: &str) {
        let mut s = lock(&self.inner.state);
        if let Some(Slot::Ready { bytes }) = s.slots.remove(uri) {
            s.size = s.size.saturating_sub(bytes.len());
            s.order.retain(|u| u != uri);
        }
    }

    fn forget_all(&self) {
        let mut s = lock(&self.inner.state);
        s.slots.clear();
        s.order.clear();
        s.queue.clear();
        s.size = 0;
    }

    fn byte_size(&self) -> usize {
        lock(&self.inner.state).size
    }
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
}
