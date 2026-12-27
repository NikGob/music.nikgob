//! Album covers: a loader that decodes `file://` JPEG/PNG/WebP covers and web
//! covers on a few worker threads, downscaled to the size they are drawn at,
//! and an LRU that forgets the textures of covers that have scrolled away.
//!
//! Draw covers through [`texture`]. It picks a size tier (`#128` to `#2048`
//! after the URI, or the full file), marks the cover as used in this
//! frame and, while the wanted tier decodes, shows a tier of the same file
//! that is already loaded. At the end of every frame (the last pass of it:
//! a pass egui discards ends nothing) the covers that were not drawn in this
//! or the previous frame and are not [pinned](pin) or [held](hold) are
//! forgotten, oldest first, until the textures fit the
//! [budget](DEFAULT_BUDGET); egui frees
//! their textures after that frame is painted, so a texture is never freed
//! while a frame still draws it. The loader hands every decoded image to
//! egui's texture loader and keeps no copy, and it reads files itself, so a
//! cover costs only its texture. Decoding runs on a few threads and within
//! [`DECODE_BUDGET`] bytes of pixels at once. [`memory`] says what covers
//! hold; [`trim_to_current`] lets a window hidden in the tray keep only the
//! playing track's cover.
//!
//! Whatever keeps a painted shape across frames instead of drawing the cover
//! again (a still tile's kept shapes) must hold its texture itself (a
//! [`egui::TextureHandle`] of the id): the loader frees what is not drawn.
//!
//! Web covers (`https://`) are fetched by the app's bytes loader; with a
//! [web sizer](set_web_sizer) the url is asked at the size it is drawn at.
//! Their bytes are decoded here like files, at the same tiers (a 640 px
//! Spotify cover drawn on a card becomes a 128 or 256 px texture), and are
//! dropped from the bytes loader once decoded, so a web cover too costs only
//! its texture; they are forgotten off screen like files. A web cover has no
//! palette seed from an import, so its seed is taken from the pixels it is
//! decoded to ([`web_seed`]).
//!
//! A cover inside black bars (a video's picture of a song uploaded with its
//! art) is decoded without them (`nikgob_core::cover_frame`). A video's
//! thumbnail (`i.ytimg.com`) that is drawn is remembered for the app
//! ([`take_thumbnails`]) so it can look up the song's real art; once found
//! ([`set_real_covers`]) the art is drawn in the thumbnail's place.
//!
//! A cover file can be rewritten while its sizes are loaded (an import
//! replaces an album's `cover.jpg` with a larger one). Every size remembers
//! the modification time and length its file had when it was read; a size
//! read from the file as it is now forgets the sizes read from it before,
//! and [`refresh`] (after a library change, when the window comes back)
//! forgets every loaded size whose file changed. Both take effect at the end
//! of a pass, and a forgotten size that is still drawn is read again.
//! A file that could not be read (not there yet, or broken) is read again
//! after [`FAILED_RETRY`] while it stays drawn, not at every pass.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use egui::load::{
    BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint, SizedTexture, TexturePoll,
};
use egui::{ColorImage, Context, Id, Vec2};

/// Texture bytes all covers may take before off-screen ones are forgotten.
pub const DEFAULT_BUDGET: usize = 96 << 20;

/// Longest sides of the downscaled tiers, in pixels; larger draws get the
/// file (at most [`FULL`]). A big Now Playing cover drawn from a 3000 px
/// file kept 48 MB of texture for 600 px on screen; 1024 is enough for it.
const TIERS: [u32; 7] = [128, 192, 256, 384, 512, 1024, 2048];

/// [Held](hold) covers stay loaded off screen at the tiers up to this one
/// (the small pictures of a page's tiles, not a large copy drawn elsewhere).
pub const HELD_TIER: u32 = 512;

/// The longest side a cover is decoded at, even drawn larger.
const FULL: u32 = 4096;

/// Decoding threads at most on desktop.
const WORKERS: usize = 6;
/// Decoding threads at most on phone (keeps CPU headroom for 90/120 Hz UI).
const PHONE_WORKERS: usize = 3;
/// How long an idle decode worker stays parked before exiting.
#[cfg(not(test))]
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(4);
#[cfg(test)]
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_millis(120);
/// Per-frame GPU texture upload budgets for non-pinned covers so scrolling
/// never stalls uploading a burst of decoded covers in one frame.
const UPLOAD_BUDGET_SCROLL: usize = 2;
const UPLOAD_BUDGET_PHONE_SCROLL: usize = 1;
const UPLOAD_BUDGET_PHONE_IDLE: usize = 2;
const UPLOAD_BUDGET_DESKTOP: usize = 4;
/// Coalescing window for non-pinned cover decode worker repaint wakes.
const WORKER_WAKE_COALESCE: Duration = Duration::from_millis(16);
/// Touch fling speed (dp/s) above which phone GPU uploads pause completely
/// until kinetic scrolling slows down.
const FLING_PAUSE_SPEED: f32 = 1800.0;
/// Duration of the subtle fade-in when a cover first finishes loading (seconds).
const FADE_DURATION_S: f64 = 0.18;

/// Web cover seeds kept before the ones of covers no longer loaded go.
const MAX_SEEDS: usize = 512;

/// Bytes of pixels the decoding threads may hold at once (see
/// [`decode_cost`]); one decode runs whatever it costs.
pub const DECODE_BUDGET: usize = 64 << 20;

/// A cover file that failed to load is read again after this long while
/// it is drawn (an artist's photo downloaded again to the same path).
const FAILED_RETRY: Duration = Duration::from_secs(5);
/// Periodic fallback sweep interval (frames) when no cover state changed.
const EVICT_INTERVAL: u64 = 20;

/// What decoding a size at `tier` may hold at its peak: the decoded
/// picture, its RGBA copy and the image handed to egui.
fn decode_cost(tier: Option<u32>) -> usize {
    let side = tier.unwrap_or(FULL) as usize;
    side * side * 4 * 3
}

/// Texture bytes, loaded sizes and the budget at the end of the last frame,
/// and the pixel bytes being decoded now (for [`memory`]).
static TEXTURE_BYTES: AtomicUsize = AtomicUsize::new(0);
static SIZES: AtomicUsize = AtomicUsize::new(0);
static BUDGET: AtomicUsize = AtomicUsize::new(DEFAULT_BUDGET);
static DECODING: AtomicUsize = AtomicUsize::new(0);

/// What covers hold, for the app's memory line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Memory {
    /// Texture bytes of the loaded sizes (RGBA plus mipmaps, estimated).
    pub textures: usize,
    /// Sizes loaded or decoding.
    pub sizes: usize,
    /// The texture budget.
    pub budget: usize,
    /// Pixel bytes the decoding threads may hold right now.
    pub decoding: usize,
}

/// Covers handed to egui for upload since the start (the live perf HUD's
/// uploads per second).
static TOTAL_UPLOADS: AtomicU64 = AtomicU64::new(0);

/// Covers handed to egui for upload since the start, pinned ones too.
pub fn total_uploads() -> u64 {
    TOTAL_UPLOADS.load(Ordering::Relaxed)
}

/// What covers hold now (as of the last frame). Costs a few atomic reads.
pub fn memory() -> Memory {
    Memory {
        textures: TEXTURE_BYTES.load(Ordering::Relaxed),
        sizes: SIZES.load(Ordering::Relaxed),
        budget: BUDGET.load(Ordering::Relaxed),
        decoding: DECODING.load(Ordering::Relaxed),
    }
}

enum Slot {
    Pending,
    Ready(Arc<ColorImage>),
    /// The error, and when it was met.
    Failed(String, Instant),
}

/// Where a cover's bytes come from.
enum Source {
    File(PathBuf),
    /// A web cover's url (its bytes loader's key) and the fetched bytes.
    #[allow(dead_code)]
    Web(String, egui::load::Bytes),
}

struct Job {
    uri: String,
    source: Source,
    tier: Option<u32>,
    /// What decoding it holds at its peak, once its header was read
    /// ([`source_cost`]); until then the tier's [`decode_cost`].
    cost: Option<usize>,
}

/// What a cover file was when a size of it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    modified: Option<std::time::SystemTime>,
    len: u64,
}

fn file_stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some(Stamp { modified: meta.modified().ok(), len: meta.len() })
}

/// A [`refresh`] checking files, and whether another was asked meanwhile.
#[derive(Default)]
struct Check {
    running: bool,
    again: bool,
}

#[derive(Default)]
struct Jobs {
    queue: Vec<Job>,
    workers: usize,
    idle: usize,
    /// [`decode_cost`] of the decodes running now.
    in_flight: usize,
}

impl Jobs {
    /// Whether a decode costing `cost` may start now.
    fn fits(&self, cost: usize) -> bool {
        self.in_flight == 0 || self.in_flight + cost <= DECODE_BUDGET
    }

    /// Whether the job just queued needs a thread of its own: more covers
    /// wait than there are parked workers to wake, and there is room for one
    /// more. A burst of covers enqueued in one frame is decoded by several
    /// threads, not one after another (a woken worker has not left `idle`
    /// yet when the next cover of the same frame arrives).
    fn needs_worker(&self, max_workers: usize, cost: usize) -> bool {
        self.queue.len() > self.idle && self.workers < max_workers && self.fits(cost)
    }
}

struct Use {
    /// The cover this is a size of: the file URI without its tier, or the
    /// web url before sizing.
    origin: String,
    /// The tier it is (`None`: the full file, or a web url as it is).
    tier: Option<u32>,
    /// Frame it was last drawn in ([`Shared::frame`]).
    last: u64,
    /// Texture bytes; 0 while decoding.
    bytes: usize,
}

struct Lru {
    used: HashMap<String, Use>,
    /// Files (URIs without a tier) kept loaded off screen.
    pinned: HashSet<String>,
    /// The first of them: the playing track's ([`trim_to_current`]).
    current: Option<String>,
    /// Files (URIs without a tier) kept loaded off screen at the small
    /// tiers ([`hold`]).
    held: HashSet<String>,
    budget: usize,
}

/// The url of a web cover for drawing at a tier (`None`: full size), or
/// `None` to draw the url as it is.
pub type WebSizer = fn(&str, Option<u32>) -> Option<String>;

struct Shared {
    slots: Mutex<HashMap<String, Slot>>,
    /// The colour-scheme seed of each web cover decoded so far, by its url
    /// (`None`: too grey for one).
    web_seeds: Mutex<HashMap<String, Option<u32>>>,
    /// Web cover origins whose colour-scheme seed was queried via [`web_seed`].
    seed_wanted: Mutex<HashSet<String>>,
    /// Web cover origins currently running a lazy background seed decode.
    seed_pending: Mutex<HashSet<String>>,
    web_sizer: Mutex<Option<WebSizer>>,
    jobs: Mutex<Jobs>,
    jobs_cv: Condvar,
    lru: Mutex<Lru>,
    /// The stamp of each loaded size of a cover file: by the file's URI,
    /// then by the size's URI.
    stamps: Mutex<HashMap<String, HashMap<String, Stamp>>>,
    /// Sizes read from a file that changed since; forgotten at the end of
    /// the pass.
    stale: Mutex<Vec<String>>,
    check: Mutex<Check>,
    /// A video thumbnail's url → the real art found for it.
    real: Mutex<Arc<HashMap<String, String>>>,
    /// Video thumbnails drawn lately with the frame each was last drawn
    /// in, and those not handed to the app yet.
    thumbnails: Mutex<(HashMap<String, u64>, Vec<String>)>,
    /// The frame being drawn: counts frames, not egui's passes (a frame
    /// whose first pass is discarded runs two), and moves on only at the end
    /// of a frame's last pass.
    frame: AtomicU64,
    /// Non-pinned GPU texture uploads accepted during the current frame.
    uploads: AtomicUsize,
    /// Large (`>= 1024`) pinned tier upgrades accepted during the current frame.
    large_pinned_uploads: AtomicUsize,
    /// Last time a non-pinned decode worker woke the UI (coalesces bursts).
    last_worker_wake: Mutex<Option<Instant>>,
    /// UI time (`InputState::time`) when a cover origin first finished loading,
    /// driving the subtle fade-in (`fade_alpha`).
    ready_at: Mutex<HashMap<String, f64>>,
    /// Fast check for [`fade_alpha`] to avoid allocating/locking when no cover is fading in.
    has_fades: AtomicBool,
    /// Set when any cover, pin, hold, budget, or stale state changes so the
    /// end-of-frame eviction pass runs immediately instead of waiting.
    evict_dirty: AtomicBool,
    /// True when the last eviction pass left pending decodes or over-budget
    /// textures that still need per-frame aging checks.
    evict_needed: AtomicBool,
    /// Fast check for [`take_thumbnails`] to avoid locking when empty.
    has_thumbnails: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The egui image loader for covers; [`install`] registers it.
pub struct CoverLoader(Arc<Shared>);

impl CoverLoader {
    pub const ID: &'static str = egui::generate_loader_id!(CoverLoader);
}

/// Handle kept in the context's temp data so painters find the LRU.
#[derive(Clone)]
struct Covers(Arc<Shared>);

fn data_id() -> Id {
    Id::new("md3e-covers")
}

/// Registers the cover loader (ahead of egui_extras' image loader) and the
/// end-of-pass eviction. Calling it again is harmless.
pub fn install(ctx: &Context) {
    if ctx.is_loader_installed(CoverLoader::ID) {
        return;
    }
    let shared = Arc::new(Shared {
        slots: Mutex::default(),
        web_seeds: Mutex::default(),
        seed_wanted: Mutex::default(),
        seed_pending: Mutex::default(),
        web_sizer: Mutex::default(),
        jobs: Mutex::default(),
        jobs_cv: Condvar::new(),
        lru: Mutex::new(Lru {
            used: HashMap::new(),
            pinned: HashSet::new(),
            current: None,
            held: HashSet::new(),
            budget: DEFAULT_BUDGET,
        }),
        stamps: Mutex::default(),
        stale: Mutex::default(),
        check: Mutex::default(),
        real: Mutex::default(),
        thumbnails: Mutex::default(),
        frame: AtomicU64::new(0),
        uploads: AtomicUsize::new(0),
        large_pinned_uploads: AtomicUsize::new(0),
        last_worker_wake: Mutex::default(),
        ready_at: Mutex::default(),
        has_fades: AtomicBool::new(false),
        evict_dirty: AtomicBool::new(false),
        evict_needed: AtomicBool::new(false),
        has_thumbnails: AtomicBool::new(false),
    });
    ctx.add_image_loader(Arc::new(CoverLoader(Arc::clone(&shared))));
    ctx.data_mut(|d| d.insert_temp(data_id(), Covers(Arc::clone(&shared))));
    ctx.on_end_pass("md3e-covers", Arc::new(move |ui| shared.evict(ui.ctx())));
}

fn shared(ctx: &Context) -> Option<Arc<Shared>> {
    ctx.data(|d| d.get_temp::<Covers>(data_id())).map(|c| c.0)
}

/// Sets how many texture bytes covers may take (see [`DEFAULT_BUDGET`]).
pub fn set_budget(ctx: &Context, bytes: usize) {
    if let Some(s) = shared(ctx) {
        lock(&s.lru).budget = bytes;
        s.mark_evict_dirty();
    }
}

/// How web cover urls are sized for the tier they are drawn at (the app
/// knows which services' urls can be resized).
pub fn set_web_sizer(ctx: &Context, sizer: WebSizer) {
    install(ctx);
    if let Some(s) = shared(ctx) {
        *lock(&s.web_sizer) = Some(sizer);
    }
}

/// Keeps every tier of these covers loaded while off screen (the current and
/// the next track, the current one first). Replaces the previous set.
pub fn pin<'a>(ctx: &Context, uris: impl IntoIterator<Item = &'a str>) {
    if let Some(s) = shared(ctx) {
        // A thumbnail's real art is what is drawn for it: kept too.
        let pinned: Vec<String> = uris
            .into_iter()
            .flat_map(|u| {
                let real = if is_web(u) && is_thumbnail(u) { s.real_of(u) } else { None };
                std::iter::once(base(u).to_owned()).chain(real.map(|r| base(&r).to_owned()))
            })
            .collect();
        let mut lru = lock(&s.lru);
        lru.current = pinned.first().cloned();
        lru.pinned = pinned.into_iter().collect();
        s.mark_evict_dirty();
    }
}

/// Keeps these covers loaded while off screen at the tiers up to
/// [`HELD_TIER`]: a few small pictures a page shows every time it is back
/// (Главная's quick access), so they are there at once instead of read
/// again after another page filled the budget. Replaces the previous set.
pub fn hold<'a>(ctx: &Context, uris: impl IntoIterator<Item = &'a str>) {
    if let Some(s) = shared(ctx) {
        let held: HashSet<String> = uris.into_iter().map(|u| base(u).to_owned()).collect();
        lock(&s.lru).held = held;
        s.mark_evict_dirty();
    }
}

/// Forgets every loaded size of every cover but the playing track's (the
/// first one [`pin`] was given), with the decodes still queued for them:
/// for a window hidden in the tray, which draws nothing until it is shown
/// and then reads its covers again. Call it before anything of the frame
/// is drawn (in the app's logic) or while the window draws nothing; a cover
/// drawn later in the same frame is read again, never drawn dead.
pub fn trim_to_current(ctx: &Context) {
    let Some(s) = shared(ctx) else { return };
    let forget: Vec<String> = {
        let mut lru = lock(&s.lru);
        let current = lru.current.clone();
        let mut gone = Vec::new();
        lru.used.retain(|uri, u| {
            let keep = current.as_deref() == Some(u.origin.as_str());
            if !keep {
                gone.push(uri.clone());
            }
            keep
        });
        TEXTURE_BYTES.store(lru.used.values().map(|u| u.bytes).sum(), Ordering::Relaxed);
        SIZES.store(lru.used.len(), Ordering::Relaxed);
        gone
    };
    lock(&s.thumbnails).0.clear();
    if forget.is_empty() {
        return;
    }
    {
        let gone: HashSet<&str> = forget.iter().map(String::as_str).collect();
        lock(&s.jobs).queue.retain(|j| !gone.contains(j.uri.as_str()));
    }
    let n = forget.len();
    s.forget_sizes(ctx, forget);
    s.mark_evict_dirty();
    log::debug!("covers: {n} sizes forgotten, the playing track's kept");
}

/// Looks at the files of every loaded cover again (on a thread) and forgets
/// the sizes of those that changed since they were read, so they are read
/// anew where they are drawn. Call it when cover files may have been
/// rewritten: after an import or a retag, when the window comes back.
pub fn refresh(ctx: &Context) {
    let Some(shared) = shared(ctx) else { return };
    if lock(&shared.stamps).is_empty() {
        return;
    }
    {
        let mut check = lock(&shared.check);
        if check.running {
            check.again = true;
            return;
        }
        check.running = true;
    }
    let (me, ctx) = (Arc::clone(&shared), ctx.clone());
    let spawned = std::thread::Builder::new()
        .name("md3e-covers-check".into())
        .spawn(move || me.check_files(&ctx));
    if spawned.is_err() {
        lock(&shared.check).running = false;
    }
}

/// Put before a web cover's url in a bytes loader's `forget`: what is kept
/// of it goes from the disk too, it is asked anew ([`refetch`]).
pub const REFETCH: &str = "refetch:";

/// The web cover at `url` is asked anew («Обновить обложку»): every size
/// of it held is forgotten at the end of the frame, and so is its seed; the
/// bytes loaders drop what they keep of each url it is asked at, on disk
/// too ([`REFETCH`]).
pub fn refetch(ctx: &Context, url: &str) {
    let Some(shared) = shared(ctx) else { return };
    let held: Vec<String> = lock(&shared.lru).used.iter().filter(|(_, u)| u.origin == url).map(|(k, _)| k.clone()).collect();
    lock(&shared.stale).extend(held);
    shared.mark_evict_dirty();
    lock(&shared.web_seeds).remove(url);
    lock(&shared.seed_wanted).remove(url);
    lock(&shared.seed_pending).remove(url);
    // Asked anew: it fades in again when it comes back.
    {
        let mut ready = lock(&shared.ready_at);
        ready.remove(url);
        if ready.is_empty() {
            shared.has_fades.store(false, Ordering::Release);
        }
    }
    let mut asked: Vec<String> = TIERS
        .iter()
        .map(|t| Some(*t))
        .chain([None])
        .map(|t| base(&sized(&shared, url, t).0).to_owned())
        .collect();
    asked.sort_unstable();
    asked.dedup();
    for l in ctx.loaders().bytes.lock().iter() {
        for a in &asked {
            l.forget(&format!("{REFETCH}{a}"));
        }
    }
    ctx.request_repaint();
}

/// The colour-scheme seed of the web cover at `url`, computed lazily when
/// queried (or during decode for pinned covers); `None` before it is ready or
/// for a cover too grey for one.
pub fn web_seed(ctx: &Context, url: &str) -> Option<u32> {
    let shared = shared(ctx)?;
    let url = shared.real_of(url).unwrap_or_else(|| url.to_owned());
    if let Some(found) = lock(&shared.web_seeds).get(&url).copied() {
        return found;
    }
    lock(&shared.seed_wanted).insert(url.clone());
    // If a size of this cover is already uploaded (e.g. browsed earlier while
    // not pinned and later played), derive its seed lazily from the bytes cache
    // on a background thread without blocking the UI or starting a network fetch.
    let cached_bytes_url = {
        let lru = lock(&shared.lru);
        lru.used
            .iter()
            .find(|(_, u)| u.bytes > 0 && u.origin == url)
            .map(|(uri, _)| base(uri).to_owned())
    };
    if let Some(bytes_url) = cached_bytes_url {
        let start = lock(&shared.seed_pending).insert(url.clone());
        if start {
            match ctx.try_load_bytes(&bytes_url) {
                Ok(BytesPoll::Ready { bytes, .. }) => {
                    let me = Arc::clone(&shared);
                    let ctx = ctx.clone();
                    let origin = url.clone();
                    let spawned = std::thread::Builder::new()
                        .name("md3e-cover-seed".into())
                        .spawn(move || {
                            if let Ok(img) = decode(&Source::Web(bytes_url, bytes), Some(128)) {
                                me.seed_web_origin(&origin, &img);
                                ctx.request_repaint();
                            }
                            lock(&me.seed_pending).remove(&origin);
                        });
                    if spawned.is_err() {
                        lock(&shared.seed_pending).remove(&url);
                    }
                }
                _ => {
                    lock(&shared.seed_pending).remove(&url);
                }
            }
        }
    }
    None
}

/// The real art found for video thumbnails (thumbnail url → art url): drawn
/// in their place from now on.
pub fn set_real_covers(ctx: &Context, real: &Arc<HashMap<String, String>>) {
    if let Some(s) = shared(ctx) {
        let mut held = lock(&s.real);
        if !Arc::ptr_eq(&held, real) {
            *held = Arc::clone(real);
        }
    }
}

/// The video thumbnails that came on screen since the last call (once
/// while they stay drawn): the app looks up their real art.
pub fn take_thumbnails(ctx: &Context) -> Vec<String> {
    let Some(s) = shared(ctx) else { return Vec::new() };
    if !s.has_thumbnails.load(Ordering::Acquire) {
        return Vec::new();
    }
    let mut t = lock(&s.thumbnails);
    let out = std::mem::take(&mut t.1);
    s.has_thumbnails.store(false, Ordering::Release);
    out
}

/// Whether `url` is a video's thumbnail rather than album art.
fn is_thumbnail(url: &str) -> bool {
    url.contains("i.ytimg.com/")
}

/// Texture filtering for cover uploads: linear without mipmaps for all
/// pre-tiered covers (and on phone), avoiding synchronous `glGenerateMipmap`
/// stalls on the UI thread since covers are already decoded to their exact
/// draw-size tier; full untiered desktop covers keep trilinear mipmaps.
fn texture_options(ctx: &Context, tiered: bool) -> egui::TextureOptions {
    if tiered || crate::is_phone(ctx) {
        egui::TextureOptions::LINEAR
    } else {
        crate::components::PHOTO_TEXTURE
    }
}

fn load(ctx: &Context, uri: &str) -> Result<Option<SizedTexture>, LoadError> {
    let tiered = base(uri).len() < uri.len();
    match ctx.try_load_texture(uri, texture_options(ctx, tiered), SizeHint::default()) {
        Ok(TexturePoll::Ready { texture }) => Ok(Some(texture)),
        Ok(TexturePoll::Pending { .. }) => Ok(None),
        Err(e) => Err(e),
    }
}

/// The URI of `uri` at `tier`, and the cover it is a size of. A web cover's
/// is its (sized) url with the tier after it, like a file's.
fn sized<'a>(shared: &Shared, uri: &'a str, tier: Option<u32>) -> (String, &'a str) {
    if is_web(uri) {
        let sizer = *lock(&shared.web_sizer);
        let url = sizer.and_then(|f| f(uri, tier));
        let wanted = match (url, tier) {
            (Some(u), Some(t)) => format!("{u}#{t}"),
            (Some(u), None) => u,
            (None, Some(t)) => format!("{uri}#{t}"),
            (None, None) => uri.to_owned(),
        };
        (wanted, uri)
    } else {
        let origin = base(uri);
        let wanted = match tier {
            Some(t) => format!("{origin}#{t}"),
            None => origin.to_owned(),
        };
        (wanted, origin)
    }
}

/// The cover at `uri` for drawing into `size` points, magnified `zoom` times.
/// `None` until it loads (or if it cannot be).
pub fn texture(ctx: &Context, uri: &str, size: Vec2, zoom: f32) -> Option<SizedTexture> {
    let shared = match shared(ctx) {
        Some(s) if ours(uri) => s,
        _ => return load(ctx, uri).ok().flatten(),
    };
    // A video's thumbnail: its real art once found (the thumbnail while
    // the art loads, so the swap does not blink), else it is asked for.
    if is_web(uri) && is_thumbnail(uri) {
        match shared.real_of(uri) {
            Some(real) => return sized_texture(ctx, &shared, &real, size, zoom).or_else(|| sized_texture(ctx, &shared, uri, size, zoom)),
            None => shared.thumbnail_drawn(uri, shared.frame()),
        }
    }
    sized_texture(ctx, &shared, uri, size, zoom)
}

/// How long one cover flows into the next in a slot (seconds).
const SWAP_S: f64 = 0.34;
/// How long a slot keeps the old cover whole while the new one loads
/// before it fades to the placeholder anyway (seconds).
const SWAP_WAIT_S: f64 = 0.8;

/// What a cover slot draws while its cover changes ([`swap`]): the cover it
/// showed before, whole, and the new one over it at `k` (0..1).
pub struct Swap {
    pub under: Option<String>,
    pub k: f32,
}

#[derive(Clone, Default)]
struct SwapState {
    /// The cover the slot was last asked for.
    shown: Option<String>,
    /// The one before, while the new one comes in.
    under: Option<String>,
    /// When the slot was asked for another cover.
    changed: f64,
    /// When the new cover started coming in (it was ready).
    start: Option<f64>,
}

/// One cover slot (the player's, Now Playing's) changing its cover: the old
/// one stays until the new one is decoded, then the new one flows in over
/// it, instead of a cut or a blink through the placeholder. `size`: the
/// slot's size (the texture asked for).
pub fn swap(ctx: &Context, id: Id, uri: Option<&str>, size: Vec2) -> Swap {
    let id = id.with("cover-swap");
    if crate::Theme::get(ctx).reduced_motion {
        ctx.data_mut(|d| d.remove::<SwapState>(id));
        return Swap { under: None, k: 1.0 };
    }
    let now = ctx.input(|i| i.time);
    let mut st = ctx.data(|d| d.get_temp::<SwapState>(id)).unwrap_or_default();
    if st.shown.as_deref() != uri {
        let before = st.shown.take();
        // A cover that had barely come in gives way to the one under it.
        let mid = st.start.map_or(0.0, |s| (now - s) / SWAP_S);
        if before.is_some() && (st.under.is_none() || mid >= 0.5) {
            st.under = before;
        }
        st.shown = uri.map(str::to_owned);
        st.changed = now;
        st.start = None;
    }
    if st.under.is_some() && st.start.is_none() {
        let ready = uri.is_none_or(|u| texture(ctx, u, size, 1.0).is_some());
        if ready || now - st.changed >= SWAP_WAIT_S {
            st.start = Some(now);
        } else {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }
    let k = match (&st.under, st.start) {
        (None, _) => 1.0,
        (Some(_), None) => 0.0,
        (Some(_), Some(s)) => {
            let t = ((now - s) / SWAP_S).clamp(0.0, 1.0) as f32;
            // Ease in and out: no pop at either end.
            t * t * (3.0 - 2.0 * t)
        }
    };
    if st.under.is_some() && k >= 1.0 {
        st.under = None;
        st.start = None;
    } else if st.under.is_some() {
        ctx.request_repaint();
    }
    let out = Swap { under: st.under.clone(), k: if st.under.is_some() { k } else { 1.0 } };
    ctx.data_mut(|d| d.insert_temp(id, st));
    out
}

/// Alpha in `0.0..=1.0` for fading in a cover that just finished decoding.
/// Returns `1.0` once settled, when `reduced_motion` is active, or for covers
/// that only upgraded to a higher resolution tier.
pub fn fade_alpha(ctx: &Context, uri: &str) -> f32 {
    if crate::Theme::get(ctx).reduced_motion {
        return 1.0;
    }
    let Some(shared) = shared(ctx) else { return 1.0 };
    if !shared.has_fades.load(Ordering::Acquire) {
        return 1.0;
    }
    let real = if is_web(uri) && is_thumbnail(uri) { shared.real_of(uri) } else { None };
    let origin = real.as_deref().unwrap_or_else(|| base(uri));
    let started = { lock(&shared.ready_at).get(origin).copied() };
    let Some(started) = started else { return 1.0 };
    let now = ctx.input(|i| i.time);
    let elapsed = (now - started).max(0.0);
    if elapsed >= FADE_DURATION_S {
        let mut ready = lock(&shared.ready_at);
        ready.remove(origin);
        if ready.is_empty() {
            shared.has_fades.store(false, Ordering::Release);
        }
        return 1.0;
    }
    let t = (elapsed / FADE_DURATION_S) as f32;
    let eased = 1.0 - (1.0 - t).powi(3);
    ctx.request_repaint();
    eased.clamp(0.0, 1.0)
}

/// Per-frame GPU texture upload budget for non-pinned covers.
fn upload_budget(ctx: &Context) -> usize {
    let interacting = ctx.input(|i| {
        i.pointer.primary_down() || i.smooth_scroll_delta.length_sq() > 0.25
    });
    let scroll_speed = crate::scroll_speed_dp_s(ctx);
    if crate::is_phone(ctx) {
        if scroll_speed > FLING_PAUSE_SPEED {
            0
        } else if interacting || scroll_speed > 20.0 {
            UPLOAD_BUDGET_PHONE_SCROLL
        } else {
            UPLOAD_BUDGET_PHONE_IDLE
        }
    } else if interacting || scroll_speed > 20.0 {
        UPLOAD_BUDGET_SCROLL
    } else {
        UPLOAD_BUDGET_DESKTOP
    }
}

/// Picks the decode tier for drawing into `size` dp magnified `zoom` times.
fn pick_tier(ctx: &Context, size: Vec2, zoom: f32) -> Option<u32> {
    let phone = crate::is_phone(ctx);
    let px = size.max_elem() * ctx.pixels_per_point() * zoom.max(1.0);
    // On high-DPI phones (3×–3.5×), allow a small slack so list rows pick
    // `#192` and 2-col cards stay in `#384`/`#512` instead of jumping to `#1024`.
    let slack = if phone { 1.10 } else { 1.0 };
    let tier = TIERS.iter().find(|t| px <= (**t as f32) * slack).copied();
    if phone && size.max_elem() <= 210.0 {
        Some(tier.map_or(512, |t| t.min(512)))
    } else {
        tier
    }
}

/// [`texture`] of a cover the loader handles.
fn sized_texture(ctx: &Context, shared: &Shared, uri: &str, size: Vec2, zoom: f32) -> Option<SizedTexture> {
    let tier = pick_tier(ctx, size, zoom);
    let (wanted, origin) = sized(shared, uri, tier);
    let pass = shared.frame();
    match load(ctx, &wanted) {
        Ok(Some(texture)) => {
            shared.used(&wanted, origin, tier, pass, texture_bytes(ctx, texture.size));
            Some(texture)
        }
        Ok(None) => {
            shared.used(&wanted, origin, tier, pass, 0);
            // Another size of the cover meanwhile, so a growing cover does
            // not blink.
            let (other, other_tier) = shared.loaded_tier(origin)?;
            let texture = load(ctx, &other).ok().flatten()?;
            shared.used(&other, origin, other_tier, pass, texture_bytes(ctx, texture.size));
            Some(texture)
        }
        Err(_) => {
            // Kept while drawn so a broken file is not decoded every pass.
            shared.used(&wanted, origin, tier, pass, 0);
            None
        }
    }
}

/// Kicks off background decode into `Slot::Ready` for `uri` at its appropriate
/// tier for `size_dp` without forcing an immediate GPU texture upload this
/// frame (zero GL thread cost for scroll-ahead prefetching).
pub fn prefetch(ctx: &Context, uri: &str, size_dp: Vec2) {
    let Some(shared) = shared(ctx) else { return };
    if !ours(uri) {
        return;
    }
    let target = if is_web(uri) && is_thumbnail(uri) {
        match shared.real_of(uri) {
            Some(real) => real,
            None => {
                shared.thumbnail_drawn(uri, shared.frame());
                uri.to_owned()
            }
        }
    } else {
        uri.to_owned()
    };
    let tier = pick_tier(ctx, size_dp, 1.0);
    let (wanted, origin) = sized(&shared, &target, tier);
    let pass = shared.frame();
    {
        let mut lru = lock(&shared.lru);
        if let Some(u) = lru.used.get_mut(&wanted) {
            u.last = pass;
            if u.bytes > 0 {
                return;
            }
        } else {
            lru.used.insert(
                wanted.clone(),
                Use { origin: origin.to_owned(), tier, last: pass, bytes: 0 },
            );
            shared.mark_evict_dirty();
        }
    }
    let Some((parsed, parsed_tier)) = parse(&wanted) else { return };
    let file = matches!(parsed, Parsed::File(_));
    let mut slots = lock(&shared.slots);
    if file && matches!(slots.get(&wanted), Some(Slot::Failed(_, at)) if at.elapsed() >= FAILED_RETRY) {
        slots.remove(&wanted);
    }
    if slots.contains_key(&wanted) {
        return;
    }
    let source = match parsed {
        Parsed::File(path) => Source::File(path),
        Parsed::Web(url) => {
            drop(slots);
            let Ok(BytesPoll::Ready { bytes, .. }) = ctx.try_load_bytes(&url) else {
                return;
            };
            slots = lock(&shared.slots);
            if slots.contains_key(&wanted) {
                return;
            }
            Source::Web(url, bytes)
        }
    };
    slots.insert(wanted.clone(), Slot::Pending);
    drop(slots);
    shared.enqueue(ctx, Job { uri: wanted, source, tier: parsed_tier, cost: None });
}

/// Loads `next` at every size `current` is drawn at now (the next track's
/// cover in the player bar and Now Playing), so it is decoded and on the
/// GPU before its track starts, not in the frame the cover morph begins.
/// A video thumbnail counts as what [`texture`] draws for it: its real art
/// once found (the thumbnail too, drawn while the art decodes).
pub fn prefetch_like(ctx: &Context, current: &str, next: &str) {
    let _ = prefetch_like_ready(ctx, current, next);
}

/// Like [`prefetch_like`], returning `true` once every tier `current` is drawn
/// at has either finished uploading for `next` or failed, so callers can stop
/// polling during steady-state playback.
pub(crate) fn prefetch_like_ready(ctx: &Context, current: &str, next: &str) -> bool {
    let Some(shared) = shared(ctx) else { return true };
    let real = |u: &str| if is_web(u) && is_thumbnail(u) { shared.real_of(u) } else { None };
    let current = real(current).unwrap_or_else(|| current.to_owned());
    let next_real = real(next);
    let drawn = next_real.as_deref().unwrap_or(next);
    if base(&current) == base(drawn) || !ours(drawn) {
        return true;
    }
    let mut nexts = vec![drawn];
    if next_real.is_some() && ours(next) {
        nexts.push(next);
    }
    let pass = shared.frame();
    let (_, origin) = sized(&shared, &current, None);
    let tiers: Vec<Option<u32>> = {
        let lru = lock(&shared.lru);
        let mut tiers: Vec<Option<u32>> = lru
            .used
            .values()
            .filter(|u| u.origin == origin && u.last + 1 >= pass)
            .map(|u| u.tier)
            .collect();
        tiers.sort_unstable();
        tiers.dedup();
        tiers
    };
    let mut all_ready = true;
    for tier in tiers {
        for next in &nexts {
            let (wanted, origin) = sized(&shared, next, tier);
            let bytes = match load(ctx, &wanted) {
                Ok(Some(texture)) => texture_bytes(ctx, texture.size),
                Ok(None) => {
                    all_ready = false;
                    0
                }
                Err(_) => 0,
            };
            shared.used(&wanted, origin, tier, pass, bytes);
        }
    }
    all_ready
}

/// Pre-decodes and uploads `uri` at the tier it would be drawn at for
/// `size_dp` (e.g. Now Playing's large cover while the track plays in the bar),
/// returning `true` once the texture is ready on GPU or failed.
pub(crate) fn warm_ready(ctx: &Context, uri: &str, size_dp: Vec2) -> bool {
    let Some(shared) = shared(ctx) else { return true };
    if !ours(uri) {
        return true;
    }
    let target = if is_web(uri) && is_thumbnail(uri) {
        match shared.real_of(uri) {
            Some(real) => real,
            None => {
                shared.thumbnail_drawn(uri, shared.frame());
                uri.to_owned()
            }
        }
    } else {
        uri.to_owned()
    };
    let tier = pick_tier(ctx, size_dp, 1.0);
    let (wanted, origin) = sized(&shared, &target, tier);
    let pass = shared.frame();
    match load(ctx, &wanted) {
        Ok(Some(texture)) => {
            shared.used(&wanted, origin, tier, pass, texture_bytes(ctx, texture.size));
            true
        }
        Ok(None) => {
            shared.used(&wanted, origin, tier, pass, 0);
            false
        }
        Err(_) => {
            shared.used(&wanted, origin, tier, pass, 0);
            true
        }
    }
}

/// The next track's cover as if drawn: a video thumbnail without its real
/// art yet is handed to the app ([`take_thumbnails`], once while asked
/// for), so the art is looked up while the track waits, not after it
/// starts.
pub fn want_real_cover(ctx: &Context, uri: &str) {
    let Some(shared) = shared(ctx) else { return };
    if is_web(uri) && is_thumbnail(uri) && shared.real_of(uri).is_none() {
        shared.thumbnail_drawn(uri, shared.frame());
    }
}

fn is_web(uri: &str) -> bool {
    uri.starts_with("https://") || uri.starts_with("http://")
}

/// The URI without its tier suffix.
fn base(uri: &str) -> &str {
    match uri.rsplit_once('#') {
        Some((b, t)) if !t.is_empty() && t.bytes().all(|c| c.is_ascii_digit()) => b,
        _ => uri,
    }
}

/// RGBA texture memory (tiered covers skip mipmap chains on both desktop and phone).
fn texture_bytes(_ctx: &Context, size: Vec2) -> usize {
    (size.x.max(1.0) * size.y.max(1.0) * 4.0) as usize
}

/// What a cover URI is: a file or a web url.
enum Parsed {
    File(PathBuf),
    Web(String),
}

/// Fast allocation-free check for whether `uri` belongs to this loader.
fn ours(uri: &str) -> bool {
    let b = base(uri);
    if is_web(b) {
        return true;
    }
    let Some(path) = b.strip_prefix("file://") else {
        return false;
    };
    let Some(ext) = Path::new(path).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("webp")
}

/// What a cover URI is and its tier; `None` for URIs this loader leaves to
/// others.
fn parse(uri: &str) -> Option<(Parsed, Option<u32>)> {
    let b = base(uri);
    let tier = if b.len() < uri.len() { uri[b.len() + 1..].parse().ok() } else { None };
    if is_web(b) {
        return Some((Parsed::Web(b.to_owned()), tier));
    }
    let path = b.strip_prefix("file://")?;
    let ext = Path::new(path).extension()?.to_str()?;
    if !(ext.eq_ignore_ascii_case("jpg")
        || ext.eq_ignore_ascii_case("jpeg")
        || ext.eq_ignore_ascii_case("png")
        || ext.eq_ignore_ascii_case("webp"))
    {
        return None;
    }
    // Like egui_extras' file loader: `file:///C:/x` on Windows, else UNC.
    let path = if cfg!(windows) {
        match path.strip_prefix('/') {
            Some(p) => PathBuf::from(p),
            None => PathBuf::from(format!("\\\\{path}")),
        }
    } else {
        PathBuf::from(path)
    };
    Some((Parsed::File(path), tier))
}

/// Pixels a cover may have at most (8192 × 8192): a larger one is refused
/// before it is decoded.
const MAX_SOURCE_PIXELS: u64 = 1 << 26;
/// A cover file larger than this is not read.
const MAX_SOURCE_BYTES: u64 = 64 << 20;

/// What decoding `source` for `tier` holds at its peak, from its header
/// alone: the encoded bytes, the picture as decoded (a JPEG the DCT can
/// scale at 1/2, 1/4 or 1/8, see [`scaled_jpeg`]; anything else at its full
/// size) and the tier's own copies ([`decode_cost`]). An error for a source
/// too large to decode. Only the header is read: a JPEG's segments before
/// its frame header (an embedded thumbnail, a colour profile) are skipped,
/// not read.
fn source_cost(source: &Source, tier: Option<u32>) -> Result<usize, String> {
    let (encoded, header) = match source {
        Source::File(path) => {
            let mut f = std::fs::File::open(path).map_err(|e| e.to_string())?;
            let len = f.metadata().map_err(|e| e.to_string())?.len();
            (len, header_of(&mut f))
        }
        Source::Web(_, bytes) => (bytes.len() as u64, header_of(&mut std::io::Cursor::new(&bytes[..]))),
    };
    if encoded > MAX_SOURCE_BYTES {
        return Err(format!("cover file too large ({encoded} bytes)"));
    }
    // Not readable here: the decode says why.
    let Some(Header { width: w, height: h, scalable }) = header else {
        return Ok(usize::try_from(encoded).unwrap_or(usize::MAX).saturating_add(decode_cost(tier)));
    };
    let pixels = u64::from(w) * u64::from(h);
    if pixels > MAX_SOURCE_PIXELS {
        return Err(format!("cover too large ({w}×{h})"));
    }
    // As `scaled_jpeg` decides: at least twice the side wanted, and a pixel
    // format it scales.
    let side = u64::from(tier.unwrap_or(FULL));
    let long = u64::from(w.max(h));
    let scale = if scalable { [8, 4, 2].into_iter().find(|s| long / s >= side).unwrap_or(1) } else { 1 };
    let decoded = pixels / (scale * scale) * 4;
    Ok(usize::try_from(encoded + decoded).unwrap_or(usize::MAX).saturating_add(decode_cost(tier)))
}

/// What a picture's header says.
#[derive(Debug, PartialEq, Eq)]
struct Header {
    width: u32,
    height: u32,
    /// A JPEG [`scaled_jpeg`] can decode scaled (8-bit grey or colour).
    scalable: bool,
}

/// The header of the picture `r` reads from its start.
fn header_of(r: &mut (impl std::io::Read + std::io::Seek)) -> Option<Header> {
    use std::io::Read as _;
    let mut magic = [0u8; 3];
    r.read_exact(&mut magic).ok()?;
    if magic == [0xFF, 0xD8, 0xFF] {
        return jpeg_header(r);
    }
    r.seek(std::io::SeekFrom::Start(0)).ok()?;
    let mut head = Vec::new();
    r.take(64 << 10).read_to_end(&mut head).ok()?;
    let (width, height) =
        image::ImageReader::new(std::io::Cursor::new(&head)).with_guessed_format().ok()?.into_dimensions().ok()?;
    Some(Header { width, height, scalable: false })
}

/// A JPEG's frame header, `r` just past `FF D8 FF`: segments are skipped
/// by their lengths until a start-of-frame marker.
fn jpeg_header(r: &mut (impl std::io::Read + std::io::Seek)) -> Option<Header> {
    let byte = |r: &mut dyn std::io::Read| {
        let mut b = [0u8; 1];
        r.read_exact(&mut b).ok().map(|()| b[0])
    };
    let mut marker = byte(r)?;
    // At most a few hundred segments before the frame.
    for _ in 0..1024 {
        while marker == 0xFF {
            marker = byte(r)?;
        }
        let mut len = [0u8; 2];
        r.read_exact(&mut len).ok()?;
        let len = u16::from_be_bytes(len);
        if len < 2 {
            return None;
        }
        // SOF0..SOF15 but DHT (C4), JPG (C8) and DAC (CC).
        if (0xC0..=0xCF).contains(&marker) && !matches!(marker, 0xC4 | 0xC8 | 0xCC) {
            let mut f = [0u8; 6];
            r.read_exact(&mut f).ok()?;
            let (precision, height, width, components) =
                (f[0], u16::from_be_bytes([f[1], f[2]]), u16::from_be_bytes([f[3], f[4]]), f[5]);
            // Sequential and progressive Huffman, 8-bit, grey or colour:
            // what jpeg-decoder gives as L8 / RGB24 and scales.
            let scalable = matches!(marker, 0xC0..=0xC2) && precision == 8 && matches!(components, 1 | 3);
            return Some(Header { width: u32::from(width), height: u32::from(height), scalable });
        }
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        r.seek(std::io::SeekFrom::Current(i64::from(len) - 2)).ok()?;
        marker = match (byte(r)?, byte(r)?) {
            (0xFF, m) => m,
            _ => return None,
        };
    }
    None
}

fn decode(source: &Source, tier: Option<u32>) -> Result<ColorImage, String> {
    let file;
    let bytes: &[u8] = match source {
        Source::File(path) => {
            file = std::fs::read(path).map_err(|e| e.to_string())?;
            &file
        }
        Source::Web(_, bytes) => bytes,
    };
    let side = tier.unwrap_or(FULL);
    let img = match scaled_jpeg(bytes, side) {
        Some(img) => img,
        None => image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| e.to_string())?
            .decode()
            .map_err(|e| e.to_string())?,
    };
    let img = if img.width().max(img.height()) > side { img.thumbnail(side, side) } else { img };
    let mut rgba = img.to_rgba8();
    // The art inside a video's black bars (a song uploaded with its cover,
    // a letterboxed thumbnail): the bars are not the cover.
    if let Some((x, y, w, h)) = nikgob_core::cover_frame::content(rgba.width(), rgba.height(), rgba.as_raw()) {
        rgba = image::imageops::crop_imm(&rgba, x, y, w, h).to_image();
    }
    Ok(ColorImage::from_rgba_unmultiplied(
        [rgba.width() as usize, rgba.height() as usize],
        rgba.as_raw(),
    ))
}

/// A JPEG larger than `side` decoded with IDCT downscaling (so a 3000 px cover
/// for a small tile never allocates 36 MB of pixels). `None`: not a scalable
/// JPEG larger than `side` (CMYK, 12-bit, anything the decoder rejects); it is
/// decoded whole.
fn scaled_jpeg(bytes: &[u8], side: u32) -> Option<image::DynamicImage> {
    if !bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return None;
    }
    let mut d = jpeg_decoder::Decoder::new(bytes);
    d.read_info().ok()?;
    let info = d.info()?;
    let long = u32::from(info.width.max(info.height));
    if long <= side || !matches!(info.pixel_format, jpeg_decoder::PixelFormat::RGB24 | jpeg_decoder::PixelFormat::L8) {
        return None;
    }
    let req = u16::try_from(side).ok()?;
    let (w, h) = d.scale(req, req).ok()?;
    let pixels = d.decode().ok()?;
    let (w, h) = (u32::from(w), u32::from(h));
    match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => image::RgbImage::from_raw(w, h, pixels).map(Into::into),
        _ => image::GrayImage::from_raw(w, h, pixels).map(Into::into),
    }
}

impl Shared {
    #[inline]
    fn mark_evict_dirty(&self) {
        self.evict_dirty.store(true, Ordering::Release);
    }

    /// The frame being drawn.
    fn frame(&self) -> u64 {
        self.frame.load(Ordering::Relaxed)
    }

    /// The real art found for the web cover `url`, if it is a thumbnail.
    fn real_of(&self, url: &str) -> Option<String> {
        lock(&self.real).get(url).cloned()
    }

    /// Remembers the thumbnail `url` drawn in frame `pass`: handed to the
    /// app when it was not drawn in the frame before (it came on screen).
    fn thumbnail_drawn(&self, url: &str, pass: u64) {
        let mut t = lock(&self.thumbnails);
        let before = t.0.insert(url.to_owned(), pass);
        if before.is_none_or(|p| p + 1 < pass) {
            t.1.push(url.to_owned());
            self.has_thumbnails.store(true, Ordering::Release);
        }
    }

    fn used(&self, uri: &str, origin: &str, tier: Option<u32>, pass: u64, bytes: usize) {
        let mut lru = lock(&self.lru);
        if let Some(u) = lru.used.get_mut(uri) {
            let changed = u.bytes != bytes;
            u.last = pass;
            u.bytes = bytes;
            if changed || bytes == 0 {
                self.mark_evict_dirty();
            }
            return;
        }
        lru.used.insert(
            uri.to_owned(),
            Use { origin: origin.to_owned(), tier, last: pass, bytes },
        );
        self.mark_evict_dirty();
    }

    /// The largest loaded size of the cover `origin`, and its tier.
    fn loaded_tier(&self, origin: &str) -> Option<(String, Option<u32>)> {
        let lru = lock(&self.lru);
        lru.used
            .iter()
            .filter(|(_, u)| u.bytes > 0 && u.origin == origin)
            .max_by_key(|(_, u)| u.bytes)
            .map(|(uri, u)| (uri.clone(), u.tier))
    }

    fn enqueue(self: &Arc<Self>, ctx: &Context, job: Job) {
        let max_workers = if crate::is_phone(ctx) { PHONE_WORKERS } else { WORKERS };
        let mut jobs = lock(&self.jobs);
        let cost = decode_cost(job.tier);
        jobs.queue.push(job);
        if jobs.idle > 0 {
            self.jobs_cv.notify_one();
        }
        if jobs.needs_worker(max_workers, cost) {
            jobs.workers += 1;
            let (me, ctx) = (Arc::clone(self), ctx.clone());
            let spawned = std::thread::Builder::new()
                .name("md3e-covers".into())
                .spawn(move || me.work(&ctx));
            if spawned.is_err() {
                jobs.workers -= 1;
            }
        }
    }

    /// Decodes queued covers, newest first (what was just scrolled to).
    /// Idle workers stay parked briefly so bursts of scrolling reuse threads
    /// instead of spawning new OS threads for every screen of covers.
    fn work(&self, ctx: &Context) {
        loop {
            let (mut job, mut cost) = {
                let mut jobs = lock(&self.jobs);
                let mut waited = false;
                loop {
                    if let Some(job) = jobs.queue.pop() {
                        let cost = job.cost.unwrap_or_else(|| decode_cost(job.tier));
                        if jobs.fits(cost) {
                            jobs.in_flight += cost;
                            DECODING.store(jobs.in_flight, Ordering::Relaxed);
                            break (job, cost);
                        }
                        jobs.queue.push(job);
                        if jobs.in_flight == 0 || waited {
                            jobs.workers -= 1;
                            return;
                        }
                    } else if waited {
                        jobs.workers -= 1;
                        return;
                    }
                    jobs.idle += 1;
                    let (g, res) = self
                        .jobs_cv
                        .wait_timeout(jobs, WORKER_IDLE_TIMEOUT)
                        .unwrap_or_else(PoisonError::into_inner);
                    jobs = g;
                    jobs.idle -= 1;
                    if res.timed_out() {
                        waited = true;
                    }
                }
            };
            let release = |cost: usize| {
                let mut jobs = lock(&self.jobs);
                jobs.in_flight -= cost;
                DECODING.store(jobs.in_flight, Ordering::Relaxed);
                if !jobs.queue.is_empty() && jobs.idle > 0 {
                    self.jobs_cv.notify_all();
                }
            };
            // Forgotten (scrolled away) before its turn.
            if !matches!(lock(&self.slots).get(&job.uri), Some(Slot::Pending)) {
                release(cost);
                continue;
            }
            // Before reading: a file rewritten in between is seen as changed
            // later and read again, never the other way round.
            let stamp = match &job.source {
                Source::File(path) => file_stamp(path),
                Source::Web(..) => None,
            };
            // What the source really takes to decode, from its header: upgrade
            // the reservation in place whenever budget allows instead of
            // re-queuing and re-statting every cover.
            let checked = match job.cost {
                Some(_) => Ok(()),
                None => source_cost(&job.source, job.tier).map(|real| {
                    job.cost = Some(real);
                }),
            };
            if checked.is_ok()
                && let Some(real) = job.cost
                && real > cost
            {
                let delta = real.saturating_sub(cost);
                let mut jobs = lock(&self.jobs);
                if jobs.in_flight == cost || jobs.in_flight + delta <= DECODE_BUDGET {
                    jobs.in_flight += delta;
                    cost = real;
                    DECODING.store(jobs.in_flight, Ordering::Relaxed);
                } else {
                    jobs.in_flight -= cost;
                    DECODING.store(jobs.in_flight, Ordering::Relaxed);
                    jobs.queue.push(job);
                    if jobs.idle > 0 {
                        self.jobs_cv.notify_all();
                    }
                    continue;
                }
            }
            let slot = match checked.and_then(|()| decode(&job.source, job.tier)) {
                Ok(img) => Slot::Ready(Arc::new(img)),
                Err(e) => Slot::Failed(e, Instant::now()),
            };
            release(cost);
            if let (Source::Web(..), Slot::Ready(img)) = (&job.source, &slot)
                && self.wants_web_seed(&job.uri)
            {
                self.seed_web(&job.uri, img);
            }
            let mut slots = lock(&self.slots);
            if let Some(s @ Slot::Pending) = slots.get_mut(&job.uri) {
                // Stamped before it can be drawn, so a refresh from then on
                // sees it.
                if let (Source::File(path), Some(stamp)) = (&job.source, stamp) {
                    self.stamped(&job.uri, path, stamp);
                }
                *s = slot;
                drop(slots);
                let is_pinned = {
                    let lru = lock(&self.lru);
                    let origin = lru.used.get(&job.uri).map_or_else(|| base(&job.uri), |u| u.origin.as_str());
                    lru.pinned.contains(origin)
                };
                if is_pinned {
                    ctx.request_repaint();
                } else {
                    let now = Instant::now();
                    let mut last = lock(&self.last_worker_wake);
                    if last.is_none_or(|t| now.duration_since(t) >= WORKER_WAKE_COALESCE) {
                        *last = Some(now);
                        drop(last);
                        ctx.request_repaint();
                    } else {
                        drop(last);
                        ctx.request_repaint_after(WORKER_WAKE_COALESCE);
                    }
                }
            }
        }
    }

    /// Records the stamp a size of a file was read with. If another size was
    /// read from a different file, the file changed in between: the sizes
    /// not read from it as it is now become stale.
    fn stamped(&self, uri: &str, path: &Path, stamp: Stamp) {
        let origin = base(uri);
        let mut stamps = lock(&self.stamps);
        let sizes = stamps.entry(origin.to_owned()).or_default();
        sizes.insert(uri.to_owned(), stamp);
        if sizes.values().all(|s| *s == stamp) {
            return;
        }
        let now = file_stamp(path);
        let stale: Vec<String> = sizes.iter().filter(|(_, s)| Some(**s) != now).map(|(u, _)| u.clone()).collect();
        for u in &stale {
            sizes.remove(u);
        }
        if sizes.is_empty() {
            stamps.remove(origin);
        }
        drop(stamps);
        lock(&self.stale).extend(stale);
        self.mark_evict_dirty();
    }

    /// [`refresh`]'s thread: stats every loaded file once a round, again
    /// while more refreshes were asked meanwhile.
    fn check_files(&self, ctx: &Context) {
        loop {
            let files: Vec<(String, Vec<(String, Stamp)>)> = lock(&self.stamps)
                .iter()
                .map(|(origin, sizes)| (origin.clone(), sizes.iter().map(|(u, s)| (u.clone(), *s)).collect()))
                .collect();
            let mut changed = Vec::new();
            for (origin, sizes) in files {
                let Some((Parsed::File(path), _)) = parse(&origin) else { continue };
                let now = file_stamp(&path);
                changed.extend(sizes.into_iter().filter(|(_, s)| Some(*s) != now).map(|(u, s)| (origin.clone(), u, s)));
            }
            let mut stale = Vec::new();
            if !changed.is_empty() {
                let mut stamps = lock(&self.stamps);
                for (origin, uri, stamp) in changed {
                    let Some(sizes) = stamps.get_mut(&origin) else { continue };
                    // A size read again meanwhile is already the new file.
                    if sizes.get(&uri) == Some(&stamp) {
                        sizes.remove(&uri);
                        stale.push(uri);
                    }
                    if sizes.is_empty() {
                        stamps.remove(&origin);
                    }
                }
            }
            if !stale.is_empty() {
                lock(&self.stale).extend(stale);
                self.mark_evict_dirty();
                ctx.request_repaint();
            }
            let mut check = lock(&self.check);
            if !check.again {
                check.running = false;
                return;
            }
            check.again = false;
        }
    }

    /// Keeps the seed of the web cover a decoded size `uri` is of: its first
    /// size decoded is enough, the seed is taken from 128 px anyway.
    fn seed_web(&self, uri: &str, img: &ColorImage) {
        let origin = lock(&self.lru).used.get(uri).map_or_else(|| base(uri).to_owned(), |u| u.origin.clone());
        self.seed_web_origin(&origin, img);
    }

    fn seed_web_origin(&self, origin: &str, img: &ColorImage) {
        let mut seeds = lock(&self.web_seeds);
        if !seeds.contains_key(origin) {
            let seed = crate::color::seed_from_image(img.as_raw(), img.width(), img.height());
            seeds.insert(origin.to_owned(), seed);
            self.mark_evict_dirty();
        }
        drop(seeds);
        lock(&self.seed_wanted).remove(origin);
    }

    /// True only when a web cover's palette seed is actually needed (pinned
    /// playback covers or explicitly requested via [`web_seed`]).
    fn wants_web_seed(&self, uri: &str) -> bool {
        let (origin, pinned) = {
            let lru = lock(&self.lru);
            let origin = lru.used.get(uri).map_or_else(|| base(uri).to_owned(), |u| u.origin.clone());
            let pinned = lru.pinned.contains(&origin);
            (origin, pinned)
        };
        if lock(&self.web_seeds).contains_key(&origin) {
            return false;
        }
        pinned || lock(&self.seed_wanted).contains(&origin)
    }

    /// At the end of a frame: cancels covers no longer drawn that are still
    /// decoding, then forgets the least recently drawn ones off screen until
    /// the budget fits. A pass egui discards (another follows in the same
    /// frame) forgets nothing: only a frame that is painted ends.
    fn evict(&self, ctx: &Context) {
        if ctx.will_discard() {
            return;
        }
        self.uploads.store(0, Ordering::Relaxed);
        self.large_pinned_uploads.store(0, Ordering::Relaxed);
        let pass = self.frame.fetch_add(1, Ordering::Relaxed);
        let dirty = self.evict_dirty.swap(false, Ordering::AcqRel);
        if !dirty && !self.evict_needed.load(Ordering::Acquire) && pass % EVICT_INTERVAL != 0 {
            return;
        }
        let shown = |u: &Use| u.last + 1 >= pass;
        // Read from a file that changed: forgotten even on screen, so the
        // next pass reads it again.
        let mut forget = std::mem::take(&mut *lock(&self.stale));
        if !forget.is_empty() {
            // The files changed under the covers drawn: a frame now, so an
            // idle window shows them again instead of waiting for an event.
            ctx.request_repaint();
        }
        {
            let mut lru = lock(&self.lru);
            for uri in &forget {
                lru.used.remove(uri);
            }
            let Lru { used, pinned, held, budget, .. } = &mut *lru;
            let kept = |u: &Use| pinned.contains(&u.origin) || (u.tier.is_some_and(|t| t <= HELD_TIER) && held.contains(&u.origin));
            used.retain(|uri, u| {
                let keep = u.bytes > 0 || shown(u);
                if !keep {
                    forget.push(uri.clone());
                }
                keep
            });
            let mut total: usize = used.values().map(|u| u.bytes).sum();
            if total > *budget {
                let mut old: Vec<(u64, String, usize)> = used
                    .iter()
                    .filter(|(_, u)| !shown(u) && !kept(u))
                    .map(|(uri, u)| (u.last, uri.clone(), u.bytes))
                    .collect();
                old.sort_unstable();
                for (_, uri, bytes) in old {
                    if total <= *budget {
                        break;
                    }
                    total -= bytes;
                    used.remove(&uri);
                    forget.push(uri);
                }
            }
            TEXTURE_BYTES.store(total, Ordering::Relaxed);
            SIZES.store(used.len(), Ordering::Relaxed);
            BUDGET.store(*budget, Ordering::Relaxed);
            let has_pending = used.values().any(|u| u.bytes == 0);
            self.evict_needed.store(total > *budget || has_pending, Ordering::Release);
            // Seeds of web covers none of whose sizes is loaded any more
            // (and not the playing track's): a cover drawn again is seeded
            // again when it decodes.
            let mut seeds = lock(&self.web_seeds);
            if seeds.len() > MAX_SEEDS {
                let live: HashSet<&str> = used.values().map(|u| u.origin.as_str()).collect();
                seeds.retain(|url, _| live.contains(url.as_str()) || pinned.contains(url));
            }
            drop(seeds);
            let mut wanted = lock(&self.seed_wanted);
            if wanted.len() > 64 {
                wanted.retain(|url| pinned.contains(url));
            }
        }
        // Prune expired fade-in timestamps so covers scrolled past do not accumulate.
        {
            let mut ready = lock(&self.ready_at);
            if ready.len() > 64 {
                let now = ctx.input(|i| i.time);
                ready.retain(|_, started| now - *started < FADE_DURATION_S * 2.0);
            }
            if ready.is_empty() {
                self.has_fades.store(false, Ordering::Release);
            }
        }
        // Thumbnails not drawn lately: forgetting them changes nothing (one
        // drawn again is new on screen either way), and the map stays small.
        {
            let mut t = lock(&self.thumbnails);
            if t.0.len() > 256 {
                t.0.retain(|_, p| *p + 1 >= pass);
            }
        }
        self.forget_sizes(ctx, forget);
    }

    /// Forgets these sizes in egui's loaders (their textures are freed
    /// after the frame is painted); a web cover none of whose sizes is kept
    /// any more also leaves the bytes loader (and its download queue if it
    /// still waits there).
    fn forget_sizes(&self, ctx: &Context, forget: Vec<String>) {
        let mut urls: Vec<&str> =
            forget.iter().filter(|u| is_web(u) && base(u) != u.as_str()).map(|u| base(u)).collect();
        if !urls.is_empty() {
            let lru = lock(&self.lru);
            urls.retain(|url| !lru.used.keys().any(|k| base(k) == *url));
            urls.sort_unstable();
            urls.dedup();
        }
        for uri in &forget {
            ctx.forget_image(uri);
        }
        if !urls.is_empty() {
            for l in ctx.loaders().bytes.lock().iter() {
                for url in &urls {
                    l.forget(url);
                }
            }
        }
    }
}

impl ImageLoader for CoverLoader {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, ctx: &Context, uri: &str, _: SizeHint) -> ImageLoadResult {
        let Some((parsed, tier)) = parse(uri) else {
            return Err(LoadError::NotSupported);
        };
        let file = matches!(parsed, Parsed::File(_));
        let mut slots = lock(&self.0.slots);
        // A file that failed a while ago is read again (a web cover's
        // bytes stay what they were: its failure stands).
        if file && matches!(slots.get(uri), Some(Slot::Failed(_, at)) if at.elapsed() >= FAILED_RETRY) {
            slots.remove(uri);
        }
        match slots.remove(uri) {
            // The texture loader keeps the texture; no copy stays here.
            Some(Slot::Ready(image)) => {
                drop(slots);
                let (origin, pinned, already_has_tier) = {
                    let lru = lock(&self.0.lru);
                    let origin = lru
                        .used
                        .get(uri)
                        .map_or_else(|| base(uri).to_owned(), |u| u.origin.clone());
                    let pinned = lru.pinned.contains(&origin);
                    let already_has_tier = lru.used.values().any(|u| u.bytes > 0 && u.origin == origin);
                    (origin, pinned, already_has_tier)
                };
                let is_large_upgrade = pinned && already_has_tier && tier.is_none_or(|t| t >= 1024);
                if is_large_upgrade && self.0.large_pinned_uploads.load(Ordering::Relaxed) >= 1 {
                    lock(&self.0.slots).insert(uri.to_owned(), Slot::Ready(image));
                    ctx.request_repaint();
                    return Ok(ImagePoll::Pending { size: None });
                }
                if !pinned && self.0.uploads.load(Ordering::Relaxed) >= upload_budget(ctx) {
                    lock(&self.0.slots).insert(uri.to_owned(), Slot::Ready(image));
                    ctx.request_repaint();
                    return Ok(ImagePoll::Pending { size: None });
                }
                if is_large_upgrade {
                    self.0.large_pinned_uploads.fetch_add(1, Ordering::Relaxed);
                } else if !pinned {
                    self.0.uploads.fetch_add(1, Ordering::Relaxed);
                }
                TOTAL_UPLOADS.fetch_add(1, Ordering::Relaxed);
                if !already_has_tier {
                    // The cover itself just arrived (not a higher tier of one
                    // already drawn): it fades in from now, never from a
                    // timestamp kept from an earlier load.
                    let now = ctx.input(|i| i.time);
                    lock(&self.0.ready_at).insert(origin, now);
                    self.0.has_fades.store(true, Ordering::Release);
                }
                self.0.mark_evict_dirty();
                Ok(ImagePoll::Ready { image })
            }
            Some(slot) => {
                let r = match &slot {
                    Slot::Failed(e, at) => {
                        // Drawn now: a frame when it may be read again,
                        // so an idle window does not keep it missing.
                        if file {
                            ctx.request_repaint_after(FAILED_RETRY.saturating_sub(at.elapsed()));
                        }
                        Err(LoadError::Loading(e.clone()))
                    }
                    _ => Ok(ImagePoll::Pending { size: None }),
                };
                slots.insert(uri.to_owned(), slot);
                r
            }
            None => {
                let source = match parsed {
                    Parsed::File(path) => Source::File(path),
                    // Polled until the bytes are in; nothing is kept here
                    // meanwhile (the bytes loader remembers a failure).
                    Parsed::Web(url) => {
                        drop(slots);
                        let bytes = match ctx.try_load_bytes(&url)? {
                            BytesPoll::Ready { bytes, .. } => bytes,
                            BytesPoll::Pending { size } => return Ok(ImagePoll::Pending { size }),
                        };
                        slots = lock(&self.0.slots);
                        if slots.contains_key(uri) {
                            return Ok(ImagePoll::Pending { size: None });
                        }
                        Source::Web(url, bytes)
                    }
                };
                slots.insert(uri.to_owned(), Slot::Pending);
                drop(slots);
                self.0.mark_evict_dirty();
                self.0.enqueue(ctx, Job { uri: uri.to_owned(), source, tier, cost: None });
                Ok(ImagePoll::Pending { size: None })
            }
        }
    }

    fn forget(&self, uri: &str) {
        lock(&self.0.slots).remove(uri);
        let origin = base(uri);
        // Read again from now on: it fades in again when it comes back.
        lock(&self.0.ready_at).remove(origin);
        let mut stamps = lock(&self.0.stamps);
        if let Some(sizes) = stamps.get_mut(origin) {
            sizes.remove(uri);
            if sizes.is_empty() {
                stamps.remove(origin);
            }
        }
    }

    fn forget_all(&self) {
        lock(&self.0.slots).clear();
        lock(&self.0.stamps).clear();
        lock(&self.0.ready_at).clear();
    }

    fn byte_size(&self) -> usize {
        lock(&self.0.slots)
            .values()
            .map(|s| match s {
                Slot::Ready(img) => img.pixels.len() * 4,
                Slot::Failed(e, _) => e.len(),
                Slot::Pending => 0,
            })
            .sum()
    }

    fn has_pending(&self) -> bool {
        lock(&self.0.slots).values().any(|s| matches!(s, Slot::Pending | Slot::Ready(_)))
    }
}

#[cfg(test)]
#[path = "covers_tests.rs"]
mod tests;
