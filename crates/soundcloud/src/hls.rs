//! SoundCloud's sound: AAC in HLS, as fragmented MP4 (an `init.mp4` and
//! about ten-second `dataNNN.m4s` segments), read by the audio engine as
//! one seekable MP4 file.
//!
//! **The file.** [`HlsStream`] lays the init segment and every media
//! segment end to end; Symphonia's MP4 reader plays such a fragmented file
//! (moov + moof/mdat pairs) as it is, and seeks in it by walking the moof
//! boxes up to the wanted time (checked with a real track on 2026-11-06:
//! the whole track decodes, seeks forward and back land on the sample).
//! Two things are patched on the way, without moving a byte:
//!
//! * each segment's `sidx` box is renamed `free`: the reader would take the
//!   first segment's index (ten seconds) for the length of the track;
//! * the init segment's `mdhd` duration (0 in fragmented files) is set to
//!   the playlist's total, so the track has its length from the start.
//!
//! **Downloading.** Nothing happens until the first read. Then a task on
//! the service's runtime resolves the stream (the track's transcoding to a
//! signed playlist url, then the playlist), fetches the init segment and
//! the first [`HEAD`] bytes of every segment (16 at a time: their sizes from
//! `Content-Range`, and their moof boxes, so a seek walks the boxes without
//! waiting for whole segments), and then whole segments in order from the
//! one being read, on to the end of a window of [`KEEP_AHEAD`] seconds.
//! Whole segments farther than [`KEEP_BEHIND`] seconds behind the reader
//! (or [`KEEP_AHEAD`] ahead of it) are dropped again, so a long track is
//! never all in memory; the heads stay (8 KB a segment), and a seek into
//! a dropped segment fetches it again. Reads block only while their bytes
//! are not there yet.
//!
//! **Expired urls.** The urls are signed for a limited time (CloudFront
//! `Policy`/`Signature`, about an hour). A 403 or 410 of a segment
//! resolves the stream again (a new playlist with new signatures; the
//! segments are the same files, so their sizes still hold) and continues
//! at the same segment; a resolve is also done ahead of time when the
//! playlist says it expires within a minute.

use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use nikgob_core::streaming::{
    AudioStream, BoxFuture, StreamError, StreamInterrupter, format, interrupted_read,
};
use tokio::runtime::Handle;
use tokio::sync::{Notify, Semaphore};

/// Bytes of each segment fetched up front (styp, sidx and moof are about
/// 2 KB for ten seconds of AAC).
const HEAD: u64 = 8 * 1024;
/// Segment heads fetched at once.
const HEADS_IN_FLIGHT: usize = 6;
/// Initial segment heads probed before publishing the layout so long mixes
/// start immediately instead of waiting for hundreds of HEAD/range requests.
const INITIAL_HEADS: usize = 4;
/// Extra segment heads kept probed ahead of the active playback window.
const HEAD_AHEAD: usize = 4;
/// Sentinel length returned for `SeekFrom::End(0)` while later segment sizes
/// are still unprobed, so fragmented MP4 demuxers do not truncate at the
/// initial probed prefix.
const UNKNOWN_END: u64 = i64::MAX as u64;
/// Maximum accepted byte length of a single HLS segment (64 MiB).
const MAX_SEGMENT_LEN: u64 = 64 * 1024 * 1024;
/// Attempts without progress before a network error is final.
const MAX_ATTEMPTS: u32 = 5;
/// Re-resolves without progress before a refusal is final.
const MAX_RESOLVES: u32 = 3;
/// Longest wait of a read for its bytes.
const READ_TIMEOUT: Duration = Duration::from_secs(60);
/// A playlist expiring within this is resolved again before a segment.
const EXPIRY_MARGIN: u64 = 60;
/// Seconds of whole segments kept behind the reader, and downloaded and
/// kept ahead of it.
const KEEP_BEHIND: f64 = 60.0;
const KEEP_AHEAD: f64 = 40.0;
/// Rounds of retries of one segment head before the stream fails.
const HEAD_ROUNDS: u32 = 3;
/// How often the idle download looks at the reader again.
const IDLE_TICK: Duration = Duration::from_secs(2);
/// Whole segments are asked again this often while the network is gone,
/// and for this long at most.
const OUTAGE_RETRY: Duration = Duration::from_secs(5);
const OUTAGE_MAX: Duration = Duration::from_secs(120);
/// A media 429 asking to wait up to this long is waited out; a longer one
/// fails the stream at once (its `Retry-After` goes with the error).
const MEDIA_WAIT_MAX: Duration = Duration::from_secs(10);

fn finite_secs(d: f64) -> f64 {
    if d.is_finite() && d > 0.0 { d } else { 0.0 }
}

/// The segments `[lo, hi]` kept around segment `want` (by their seconds).
fn window(durations: &[f64], want: usize) -> (usize, usize) {
    let last = durations.len().saturating_sub(1);
    let want = want.min(last);
    let mut lo = want;
    let mut sum = 0.0;
    while lo > 0 && sum + finite_secs(durations[lo - 1]) <= KEEP_BEHIND {
        lo -= 1;
        sum += finite_secs(durations[lo]);
    }
    let mut hi = want;
    let mut sum = durations.get(want).copied().map_or(0.0, finite_secs);
    while hi < last && sum < KEEP_AHEAD {
        hi += 1;
        sum += finite_secs(durations[hi]);
    }
    (lo, hi)
}

/// Where the stream's pieces are, as the playlist says.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Plan {
    pub(crate) init: String,
    /// Segment urls and their lengths in seconds.
    pub(crate) segments: Vec<(String, f64)>,
    /// Unix seconds the urls are signed until (`expires=`), if they say.
    pub(crate) expires: Option<u64>,
}

impl Plan {
    pub(crate) fn duration(&self) -> Duration {
        let secs: f64 = self.segments.iter().map(|(_, d)| finite_secs(*d)).sum();
        if secs.is_finite() && secs > 0.0 {
            Duration::from_secs_f64(secs.min(1e12))
        } else {
            Duration::ZERO
        }
    }
}

/// Parses a media playlist. An encrypted one (`#EXT-X-KEY` with a method)
/// is DRM: never played here.
pub(crate) fn parse_playlist(text: &str) -> Result<Plan, StreamError> {
    if !text.trim_start().starts_with("#EXTM3U") {
        return Err(StreamError::Parse("not an HLS playlist".into()));
    }
    let mut init = None;
    let mut segments = Vec::new();
    let mut pending: Option<f64> = None;
    for line in text.lines().map(str::trim) {
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            if !rest.contains("METHOD=NONE") {
                return Err(StreamError::Drm);
            }
        } else if let Some(rest) = line.strip_prefix("#EXT-X-MAP:") {
            init = attr(rest, "URI");
        } else if let Some(rest) = line.strip_prefix("#EXTINF:") {
            pending = rest
                .split(',')
                .next()
                .and_then(|d| d.trim().parse::<f64>().ok())
                .filter(|d| d.is_finite() && *d >= 0.0);
        } else if !line.is_empty() && !line.starts_with('#') {
            segments.push((line.to_owned(), pending.take().unwrap_or(0.0)));
        }
    }
    let init = init.ok_or_else(|| StreamError::Parse("HLS playlist without an init segment".into()))?;
    if segments.is_empty() {
        return Err(StreamError::Parse("HLS playlist without segments".into()));
    }
    let expires = query_param(&init, "expires").and_then(|e| e.parse().ok());
    Ok(Plan { init, segments, expires })
}

/// `URI="…"` of an attribute list.
fn attr(list: &str, name: &str) -> Option<String> {
    let at = list.find(&format!("{name}="))? + name.len() + 1;
    let rest = &list[at..];
    if let Some(q) = rest.strip_prefix('"') {
        q.split('"').next().map(str::to_owned)
    } else {
        rest.split(',').next().map(str::to_owned)
    }
}

pub(crate) fn query_param<'a>(url: &'a str, name: &str) -> Option<&'a str> {
    let (_, q) = url.split_once('?')?;
    q.split('&').filter_map(|kv| kv.split_once('=')).find(|(k, _)| *k == name).map(|(_, v)| v)
}

/// Renames the top-level `sidx` boxes before the first `moof` of a
/// segment's start to `free` (see the module docs). `buf` may be cut short.
pub(crate) fn patch_segment(buf: &mut [u8]) {
    let mut at = 0usize;
    while buf.len().saturating_sub(at) >= 8 {
        let size = u32::from_be_bytes([buf[at], buf[at + 1], buf[at + 2], buf[at + 3]]) as usize;
        match &buf[at + 4..at + 8] {
            b"moof" | b"mdat" => return,
            b"sidx" => buf[at + 4..at + 8].copy_from_slice(b"free"),
            _ => {}
        }
        if size < 8 {
            return;
        }
        let Some(next) = at.checked_add(size) else { return };
        at = next;
    }
}

/// Sets the `mdhd` duration of an init segment to `total` (see the module
/// docs). Returns false when there is no such box.
pub(crate) fn patch_init(buf: &mut [u8], total: Duration) -> bool {
    let Some(i) = buf.windows(4).position(|w| w == b"mdhd") else { return false };
    let Some(&version) = buf.get(i + 4) else { return false };
    let read32 = |b: &[u8], at: usize| b.get(at..at + 4).map(|s| u32::from_be_bytes([s[0], s[1], s[2], s[3]]));
    if version == 0 {
        let Some(scale) = read32(buf, i + 16) else { return false };
        let ticks = (total.as_secs_f64() * f64::from(scale)).round() as u64;
        let Some(slot) = buf.get_mut(i + 20..i + 24) else { return false };
        slot.copy_from_slice(&u32::try_from(ticks).unwrap_or(u32::MAX).to_be_bytes());
    } else {
        let Some(scale) = read32(buf, i + 24) else { return false };
        let ticks = (total.as_secs_f64() * f64::from(scale)).round() as u64;
        let Some(slot) = buf.get_mut(i + 28..i + 36) else { return false };
        slot.copy_from_slice(&ticks.to_be_bytes());
    }
    true
}

/// SoundCloud's media CDN asked to wait (a 429 with a long `Retry-After`):
/// until then no stream asks it anything, whichever track it plays. Shared
/// by the service's streams; apart from the API's pause ([`crate::limit`]).
#[derive(Clone, Default)]
pub(crate) struct MediaCooldown(Arc<Mutex<Option<std::time::Instant>>>);

impl MediaCooldown {
    /// How long media requests must still wait.
    pub(crate) fn left(&self) -> Option<Duration> {
        let until = (*self.0.lock().unwrap_or_else(PoisonError::into_inner))?;
        until.checked_duration_since(std::time::Instant::now()).filter(|d| !d.is_zero())
    }

    /// No media request for `wait` (a later end already set stays).
    pub(crate) fn hold(&self, wait: Duration) {
        let until = std::time::Instant::now() + wait.min(crate::limit::MAX_SERVER_PAUSE);
        let mut at = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if at.is_none_or(|a| a < until) {
            *at = Some(until);
        }
    }
}

/// Resolves (again) where the stream is. Called on the download task.
pub(crate) type ResolveFn = Arc<dyn Fn() -> BoxFuture<'static, Result<Plan, StreamError>> + Send + Sync>;

struct Segment {
    /// Offset in the virtual file.
    start: u64,
    len: u64,
    /// The first bytes (patched).
    head: Vec<u8>,
    /// The whole segment (patched), once downloaded.
    data: Option<Vec<u8>>,
}

struct Layout {
    init: Vec<u8>,
    /// Contiguous prefix `[0..segments.len()]` of segments whose heads and
    /// byte lengths have been probed so far.
    segments: Vec<Segment>,
    /// Total segment count from the playlist.
    count: usize,
    /// Byte offset at the end of the last probed segment (`init.len() + sum(len)`).
    known_end: u64,
}

impl Layout {
    fn all_probed(&self) -> bool {
        self.segments.len() >= self.count
    }

    /// The segment holding `pos` (`None`: the init segment or past the probed prefix).
    fn segment_at(&self, pos: u64) -> Option<usize> {
        if pos < self.init.len() as u64 || pos >= self.known_end {
            return None;
        }
        let i = self.segments.partition_point(|s| s.start <= pos);
        i.checked_sub(1)
    }
}

#[derive(Default)]
struct State {
    layout: Option<Layout>,
    error: Option<StreamError>,
    /// The segment the reader waits for or reads.
    want: usize,
    /// Minimum number of contiguous segment heads the reader needs probed.
    want_heads: usize,
    closed: bool,
    /// The engine interrupted the reader (see [`StreamInterrupter`]): a
    /// read that would wait returns at once instead.
    interrupted: bool,
}

struct Shared {
    state: Mutex<State>,
    ready: Condvar,
    wake: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fail(&self, e: StreamError) {
        self.lock().error.get_or_insert(e);
        self.ready.notify_all();
    }
}

/// The [`AudioStream`] of one SoundCloud track (see the module docs).
pub(crate) struct HlsStream {
    shared: Arc<Shared>,
    pos: u64,
    started: bool,
    handle: Handle,
    http: reqwest::Client,
    resolve: Option<ResolveFn>,
    /// The bitrate of the stream the resolve picked.
    kbps: Arc<AtomicU64>,
    duration: Arc<Mutex<Option<Duration>>>,
    cooldown: MediaCooldown,
    /// Longest wait of a read for its bytes ([`READ_TIMEOUT`]; shorter in
    /// tests), through a network outage too.
    read_timeout: Duration,
    /// Spawned background download task; aborted when the stream is dropped.
    task: Option<tokio::task::JoinHandle<()>>,
}

impl HlsStream {
    pub(crate) fn new(
        handle: Handle,
        http: reqwest::Client,
        resolve: ResolveFn,
        kbps: Arc<AtomicU64>,
        cooldown: MediaCooldown,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State::default()),
                ready: Condvar::new(),
                wake: Notify::new(),
            }),
            pos: 0,
            started: false,
            handle,
            http,
            resolve: Some(resolve),
            kbps,
            duration: Arc::new(Mutex::new(None)),
            cooldown,
            read_timeout: READ_TIMEOUT,
            task: None,
        }
    }

    fn start(&mut self) {
        if self.started {
            return;
        }
        self.started = true;
        let Some(resolve) = self.resolve.take() else { return };
        let task = Download {
            shared: Arc::clone(&self.shared),
            http: self.http.clone(),
            resolve,
            duration: Arc::clone(&self.duration),
            cooldown: self.cooldown.clone(),
        };
        self.task = Some(self.handle.spawn(task.run()));
    }

    /// Waits until the layout is known (or the download failed).
    fn layout_wait(&mut self) -> io::Result<MutexGuard<'_, State>> {
        self.start();
        let shared = &self.shared;
        let mut st = shared.lock();
        let deadline = std::time::Instant::now() + self.read_timeout;
        while st.layout.is_none() {
            if let Some(e) = &st.error {
                return Err(io_error(e.clone()));
            }
            if st.interrupted {
                return Err(interrupted_read());
            }
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "SoundCloud: no answer"));
            }
            st = shared.ready.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner).0;
        }
        Ok(st)
    }
}

impl Drop for HlsStream {
    fn drop(&mut self) {
        self.shared.lock().closed = true;
        self.shared.wake.notify_one();
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn io_error(e: StreamError) -> io::Error {
    io::Error::other(e)
}

impl Read for HlsStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let pos = self.pos;
        let deadline = std::time::Instant::now() + self.read_timeout;
        let shared = Arc::clone(&self.shared);
        let mut st = self.layout_wait()?;
        loop {
            let layout = st.layout.as_ref().expect("waited for the layout");
            if pos >= layout.known_end {
                if layout.all_probed() || pos >= UNKNOWN_END {
                    return Ok(0);
                }
                if let Some(e) = &st.error {
                    return Err(io_error(e.clone()));
                }
                if st.interrupted {
                    return Err(interrupted_read());
                }
                let need = (layout.segments.len() + HEADS_IN_FLIGHT).min(layout.count);
                if st.want_heads < need {
                    st.want_heads = need;
                    shared.wake.notify_one();
                }
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "SoundCloud: the stream stalled"));
                }
                st = shared.ready.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            let init_len = layout.init.len() as u64;
            if pos < init_len {
                let from = &layout.init[pos as usize..];
                let n = from.len().min(buf.len());
                buf[..n].copy_from_slice(&from[..n]);
                drop(st);
                self.pos += n as u64;
                return Ok(n);
            }
            let i = layout.segment_at(pos).expect("inside the probed prefix");
            let seg = &layout.segments[i];
            let off = usize::try_from(pos - seg.start).unwrap_or(usize::MAX);
            let bytes = match &seg.data {
                Some(d) => Some(&d[..]),
                None if off < seg.head.len() => Some(&seg.head[..]),
                None => None,
            };
            if let Some(bytes) = bytes {
                let seg_len = usize::try_from(seg.len).unwrap_or(usize::MAX);
                let avail = bytes.len().min(seg_len).saturating_sub(off);
                let n = avail.min(buf.len());
                if n > 0 {
                    buf[..n].copy_from_slice(&bytes[off..off + n]);
                }
                // The download follows the reader along the track.
                let moved = st.want != i;
                if moved {
                    st.want = i;
                }
                drop(st);
                if moved {
                    shared.wake.notify_one();
                }
                self.pos += n as u64;
                return Ok(n);
            }
            if let Some(e) = &st.error {
                return Err(io_error(e.clone()));
            }
            if st.want != i {
                st.want = i;
                shared.wake.notify_one();
            }
            if st.interrupted {
                return Err(interrupted_read());
            }
            // The read gives up after its own time, an outage or not (the
            // player moves on to another copy meanwhile); the download goes
            // on asking, and a later read finds the bytes.
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "SoundCloud: the stream stalled"));
            }
            st = shared.ready.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Seek for HlsStream {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let to = match pos {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
            SeekFrom::End(0) => {
                let st = self.layout_wait()?;
                let layout = st.layout.as_ref().expect("waited for the layout");
                Some(if layout.all_probed() { layout.known_end } else { UNKNOWN_END })
            }
            SeekFrom::End(d) => {
                let deadline = std::time::Instant::now() + self.read_timeout;
                let shared = Arc::clone(&self.shared);
                let mut st = self.layout_wait()?;
                let total = loop {
                    let layout = st.layout.as_ref().expect("waited for the layout");
                    if layout.all_probed() {
                        break layout.known_end;
                    }
                    if let Some(e) = &st.error {
                        return Err(io_error(e.clone()));
                    }
                    if st.interrupted {
                        return Err(interrupted_read());
                    }
                    let count = layout.count;
                    if st.want_heads < count {
                        st.want_heads = count;
                        shared.wake.notify_one();
                    }
                    let left = deadline.saturating_duration_since(std::time::Instant::now());
                    if left.is_zero() {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "SoundCloud: the stream stalled"));
                    }
                    st = shared.ready.wait_timeout(st, left).unwrap_or_else(PoisonError::into_inner).0;
                };
                total.checked_add_signed(d)
            }
        };
        let to = to.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.pos = to;
        // Tell the download where the reader went (a far seek).
        if self.started {
            let mut st = self.shared.lock();
            let mut notify = false;
            if let Some(layout) = st.layout.as_ref() {
                if let Some(i) = layout.segment_at(to) {
                    if st.want != i {
                        st.want = i;
                        notify = true;
                    }
                } else if to >= layout.known_end && to < UNKNOWN_END && !layout.all_probed() {
                    let need = (layout.segments.len() + HEADS_IN_FLIGHT).min(layout.count);
                    if st.want_heads < need {
                        st.want_heads = need;
                        notify = true;
                    }
                }
            }
            drop(st);
            if notify {
                self.shared.wake.notify_one();
            }
        }
        Ok(to)
    }
}

impl AudioStream for HlsStream {
    fn byte_len(&self) -> Option<u64> {
        self.shared
            .lock()
            .layout
            .as_ref()
            .filter(|l| l.all_probed())
            .map(|l| l.known_end)
    }

    fn format_hint(&self) -> &'static str {
        format::M4A
    }

    fn duration(&self) -> Option<Duration> {
        *self.duration.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn quality(&self) -> Option<nikgob_core::streaming::StreamQuality> {
        let kbps = u32::try_from(self.kbps.load(Ordering::SeqCst)).unwrap_or(160);
        Some(nikgob_core::streaming::StreamQuality::new("AAC", kbps, false))
    }

    /// Wakes a read waiting for its segment (or for the playlist), also
    /// through an outage; the download goes on.
    fn interrupter(&self) -> Option<StreamInterrupter> {
        let shared = Arc::clone(&self.shared);
        Some(Arc::new(move |on| {
            shared.lock().interrupted = on;
            shared.ready.notify_all();
        }))
    }
}

/// The download task of one stream.
struct Download {
    shared: Arc<Shared>,
    http: reqwest::Client,
    resolve: ResolveFn,
    duration: Arc<Mutex<Option<Duration>>>,
    cooldown: MediaCooldown,
}

/// What a GET of a piece gave.
enum Got {
    Bytes(Vec<u8>, Option<u64>),
    /// The signature expired or was refused (403/410).
    Refused,
}

/// A failure the network coming back can end (not a refusal or a gone file).
fn transient(e: &StreamError) -> bool {
    match e {
        StreamError::Network(_) => true,
        StreamError::Http { status } => *status >= 500,
        _ => false,
    }
}

fn parse_content_range_total(header: Option<&str>) -> Option<u64> {
    header?
        .rsplit('/')
        .next()?
        .trim()
        .parse::<u64>()
        .ok()
}

fn now_secs() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Reads an HTTP response body incrementally via `resp.chunk().await`,
/// rejecting upfront when `Content-Length > limit` and aborting as soon as
/// buffered bytes would exceed `limit` (or `closed()` becomes true).
async fn read_body_capped(
    mut resp: reqwest::Response,
    limit: u64,
    closed: impl Fn() -> bool,
) -> Result<Vec<u8>, StreamError> {
    if let Some(cl) = resp.content_length()
        && cl > limit
    {
        return Err(StreamError::Parse(format!(
            "HLS response Content-Length ({cl}) exceeds limit ({limit})"
        )));
    }
    let cap = resp
        .content_length()
        .and_then(|cl| usize::try_from(cl.min(limit)).ok())
        .map_or(0, |n| n.min(256 * 1024));
    let mut body = Vec::with_capacity(cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| StreamError::Network(e.without_url().to_string()))?
    {
        if closed() {
            return Err(StreamError::Network("stream closed".into()));
        }
        let next_len = (body.len() as u64).saturating_add(chunk.len() as u64);
        if next_len > limit {
            return Err(StreamError::Parse(format!(
                "HLS response body exceeds limit ({limit} bytes)"
            )));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

impl Download {
    async fn run(self) {
        if let Err(e) = self.download().await {
            log::warn!("soundcloud: stream failed: {e}");
            self.shared.fail(e);
        }
    }

    fn closed(&self) -> bool {
        self.shared.lock().closed
    }

    /// One GET (a `Range` when `range` is set), retried on transient errors
    /// (a 429 after its `Retry-After`, if it is short).
    async fn get(&self, url: &str, range: Option<u64>) -> Result<Got, StreamError> {
        let mut attempt = 0;
        loop {
            // The CDN asked every stream to wait.
            if let Some(left) = self.cooldown.left() {
                return Err(StreamError::RateLimited { retry_after: Some(left) });
            }
            let mut wait = Duration::ZERO;
            let mut req = self.http.get(url);
            if let Some(n) = range {
                req = req.header("Range", format!("bytes=0-{}", n - 1));
            }
            let r = req.send().await;
            let err = match r {
                Ok(resp) => {
                    let status = resp.status().as_u16();
                    if status == 403 || status == 410 {
                        return Ok(Got::Refused);
                    }
                    if status == 404 {
                        return Err(StreamError::Unavailable);
                    }
                    if (200..300).contains(&status) {
                        // `Content-Range: bytes 0-8191/202075`
                        let cr_total = parse_content_range_total(
                            resp.headers().get("content-range").and_then(|v| v.to_str().ok()),
                        );
                        if status == 206 {
                            if let Some(t) = cr_total
                                && (t == 0 || t > MAX_SEGMENT_LEN)
                            {
                                return Err(StreamError::Parse(format!(
                                    "invalid HLS Content-Range total: {t}"
                                )));
                            }
                            if range.is_none() && cr_total.is_none() {
                                return Err(StreamError::Parse(
                                    "HLS 206 response missing Content-Range total".into(),
                                ));
                            }
                        }
                        let byte_limit = if status == 206 {
                            cr_total.map_or(MAX_SEGMENT_LEN, |t| t.min(MAX_SEGMENT_LEN))
                        } else {
                            MAX_SEGMENT_LEN
                        };
                        match read_body_capped(resp, byte_limit, || self.closed()).await {
                            Ok(body) => {
                                let total = if status == 206 {
                                    cr_total
                                } else {
                                    Some(body.len() as u64)
                                };
                                return Ok(Got::Bytes(body, total));
                            }
                            Err(e @ StreamError::Parse(_)) => return Err(e),
                            Err(e) => e,
                        }
                    } else if status == 429 {
                        let retry_after = resp
                            .headers()
                            .get("retry-after")
                            .and_then(|v| v.to_str().ok()?.trim().parse::<u64>().ok())
                            .map(Duration::from_secs);
                        if let Some(w) = retry_after.filter(|w| *w > MEDIA_WAIT_MAX) {
                            self.cooldown.hold(w);
                            return Err(StreamError::RateLimited { retry_after });
                        }
                        wait = retry_after.unwrap_or_default();
                        StreamError::RateLimited { retry_after }
                    } else if status >= 500 {
                        StreamError::Http { status }
                    } else {
                        return Err(StreamError::Http { status });
                    }
                }
                Err(e) => StreamError::Network(e.without_url().to_string()),
            };
            attempt += 1;
            if attempt >= MAX_ATTEMPTS || self.closed() {
                return Err(err);
            }
            tokio::time::sleep(wait.max(Duration::from_millis(300 * u64::from(attempt)))).await;
        }
    }

    async fn download(&self) -> Result<(), StreamError> {
        let mut plan = (self.resolve)().await?;
        // A clock that runs ahead would make every url look expired: then
        // the expiry is ignored (a refused url still resolves again).
        let mut ignore_expiry = plan.expires.is_some_and(|e| e <= now_secs());
        let total_time = plan.duration();
        *self.duration.lock().unwrap_or_else(PoisonError::into_inner) = Some(total_time);
        let mut resolves = 0;

        // The init segment.
        let mut init = loop {
            match self.get(&plan.init, None).await? {
                Got::Bytes(b, _) => break b,
                Got::Refused => {
                    resolves += 1;
                    if resolves > MAX_RESOLVES {
                        return Err(StreamError::Http { status: 403 });
                    }
                    plan = (self.resolve)().await?;
                    ignore_expiry |= plan.expires.is_some_and(|e| e <= now_secs());
                }
            }
        };
        if !patch_init(&mut init, total_time) {
            log::debug!("soundcloud: init segment without mdhd");
        }

        // Probe only the initial segments upfront before publishing the layout
        // so long mixes start playing immediately; remaining segment heads are
        // fetched lazily in batches ahead of playback or on demand during seek.
        let count = plan.segments.len();
        let initial = INITIAL_HEADS.min(count);
        let heads = self
            .fetch_heads_range(&mut plan, &mut ignore_expiry, &mut resolves, 0..initial)
            .await?;
        let mut segments = Vec::with_capacity(count);
        let mut at = init.len() as u64;
        for (head, len, whole) in heads {
            let next_at = at
                .checked_add(len)
                .filter(|&end| end < UNKNOWN_END)
                .ok_or_else(|| StreamError::Parse("HLS stream size overflow".into()))?;
            segments.push(Segment {
                start: at,
                len,
                data: whole.then(|| head.clone()),
                head,
            });
            at = next_at;
        }
        {
            let mut st = self.shared.lock();
            st.layout = Some(Layout { init, segments, count, known_end: at });
        }
        self.shared.ready.notify_all();

        // Whole segments, from the one being read to the end of the window;
        // the ones outside it are dropped. Remaining segment heads are probed
        // lazily as playback or seeks approach the probed frontier.
        let durations: Vec<f64> = plan.segments.iter().map(|(_, d)| *d).collect();
        // Since when whole segments fail for want of a network.
        let mut outage: Option<std::time::Instant> = None;
        loop {
            if self.closed() {
                return Ok(());
            }
            let (probe_range, next) = {
                let mut st = self.shared.lock();
                let want = st.want.min(count.saturating_sub(1));
                let (lo, hi) = window(&durations, want);
                let want_heads = st.want_heads;
                let layout = st.layout.as_mut().expect("set above");
                for (i, seg) in layout.segments.iter_mut().enumerate() {
                    if (i < lo || i > hi) && seg.data.is_some() {
                        seg.data = None;
                    }
                }
                let probed = layout.segments.len();
                let target_heads = (hi + 1 + HEAD_AHEAD).max(want_heads).min(count);
                let probe_range = if probed < target_heads {
                    Some(probed..(probed + HEADS_IN_FLIGHT).min(target_heads))
                } else {
                    None
                };
                // Prioritize probing heads requested directly by a blocked
                // reader; otherwise fetch whole segments in the window first
                // before speculatively probing ahead.
                let next = if probed == 0 {
                    None
                } else {
                    (want..=hi.min(probed - 1)).find(|&i| layout.segments[i].data.is_none())
                };
                if want_heads > probed {
                    (probe_range, None)
                } else if next.is_some() {
                    (None, next)
                } else {
                    (probe_range, None)
                }
            };
            if let Some(range) = probe_range {
                let heads = self
                    .fetch_heads_range(&mut plan, &mut ignore_expiry, &mut resolves, range)
                    .await?;
                resolves = 0;
                {
                    let mut st = self.shared.lock();
                    let layout = st.layout.as_mut().expect("set above");
                    let mut end = layout.known_end;
                    for &(_, len, _) in &heads {
                        end = end
                            .checked_add(len)
                            .filter(|&e| e < UNKNOWN_END)
                            .ok_or_else(|| StreamError::Parse("HLS stream size overflow".into()))?;
                    }
                    let mut at = layout.known_end;
                    for (head, len, whole) in heads {
                        layout.segments.push(Segment {
                            start: at,
                            len,
                            data: whole.then(|| head.clone()),
                            head,
                        });
                        at += len;
                    }
                    layout.known_end = end;
                }
                self.shared.ready.notify_all();
                continue;
            }
            let Some(i) = next else {
                // Nothing to fetch: wait for the reader to move.
                let _ = tokio::time::timeout(IDLE_TICK, self.shared.wake.notified()).await;
                continue;
            };
            if !ignore_expiry && plan.expires.is_some_and(|e| e <= now_secs() + EXPIRY_MARGIN) {
                plan = self.resolve_again(&plan).await?;
                ignore_expiry = plan.expires.is_some_and(|e| e <= now_secs());
            }
            let got = match self.get(&plan.segments[i].0, None).await {
                Ok(got) => {
                    outage = None;
                    got
                }
                // The network went away (or the CDN is down) for longer than
                // one GET's retries: the reader still plays what is here, so
                // the segment is asked again, calmly, until the network is
                // back or the outage has lasted too long.
                Err(e) if transient(&e) => {
                    let since = *outage.get_or_insert_with(std::time::Instant::now);
                    if since.elapsed() >= OUTAGE_MAX {
                        return Err(e);
                    }
                    log::info!("soundcloud: segment {i} not fetched ({e}); asking again");
                    let _ = tokio::time::timeout(OUTAGE_RETRY, self.shared.wake.notified()).await;
                    continue;
                }
                Err(e) => return Err(e),
            };
            match got {
                Got::Bytes(mut b, _) => {
                    patch_segment(&mut b);
                    resolves = 0;
                    let mut st = self.shared.lock();
                    if let Some(seg) = st.layout.as_mut().and_then(|l| l.segments.get_mut(i)) {
                        if b.len() as u64 != seg.len {
                            // Not the file the layout was made of (another
                            // representation, a cut answer): no bytes are
                            // made up, the stream fails and the player
                            // goes on from here with another copy.
                            log::info!("soundcloud: segment {i} is {} bytes, {} expected", b.len(), seg.len);
                            return Err(StreamError::Parse("the stream changed while playing".into()));
                        }
                        seg.data = Some(b);
                    }
                    drop(st);
                    self.shared.ready.notify_all();
                }
                Got::Refused => {
                    resolves += 1;
                    if resolves > MAX_RESOLVES {
                        return Err(StreamError::Http { status: 403 });
                    }
                    log::info!("soundcloud: segment url refused, resolving the stream again");
                    plan = self.resolve_again(&plan).await?;
                    ignore_expiry |= plan.expires.is_some_and(|e| e <= now_secs());
                }
            }
        }
    }

    /// A new plan for the same stream (new signatures, same segments).
    async fn resolve_again(&self, old: &Plan) -> Result<Plan, StreamError> {
        let plan = (self.resolve)().await?;
        if plan.segments.len() != old.segments.len() {
            return Err(StreamError::Parse("the stream changed while playing".into()));
        }
        Ok(plan)
    }

    /// Probes segment heads for `range`, re-resolving on expiring or refused URLs.
    async fn fetch_heads_range(
        &self,
        plan: &mut Plan,
        ignore_expiry: &mut bool,
        resolves: &mut u32,
        range: std::ops::Range<usize>,
    ) -> Result<Vec<(Vec<u8>, u64, bool)>, StreamError> {
        loop {
            if !*ignore_expiry && plan.expires.is_some_and(|e| e <= now_secs() + EXPIRY_MARGIN) {
                *plan = self.resolve_again(plan).await?;
                *ignore_expiry = plan.expires.is_some_and(|e| e <= now_secs());
            }
            match self.heads_range(plan, range.clone()).await? {
                Some(heads) => return Ok(heads),
                None => {
                    *resolves += 1;
                    if *resolves > MAX_RESOLVES {
                        return Err(StreamError::Http { status: 403 });
                    }
                    log::info!("soundcloud: segment heads refused, resolving the stream again");
                    *plan = self.resolve_again(plan).await?;
                    *ignore_expiry |= plan.expires.is_some_and(|e| e <= now_secs());
                }
            }
        }
    }

    /// `(head, length, head is the whole segment)` of segments in `range`;
    /// `None` when a url was refused (403/410: the signatures expired).
    async fn heads_range(
        &self,
        plan: &Plan,
        range: std::ops::Range<usize>,
    ) -> Result<Option<Vec<(Vec<u8>, u64, bool)>>, StreamError> {
        let base = range.start;
        let len = range.len();
        let limit = Arc::new(Semaphore::new(HEADS_IN_FLIGHT));
        let mut set = tokio::task::JoinSet::new();
        for i in range {
            let url = plan.segments[i].0.clone();
            let (limit, http) = (Arc::clone(&limit), self.http.clone());
            let me = Download {
                shared: Arc::clone(&self.shared),
                http,
                resolve: Arc::clone(&self.resolve),
                duration: Arc::clone(&self.duration),
                cooldown: self.cooldown.clone(),
            };
            set.spawn(async move {
                let _turn = limit.acquire().await;
                // One head failing (after its own retries) is asked again
                // a few times before the stream fails.
                let mut last = StreamError::Network("stream closed".into());
                for round in 0..HEAD_ROUNDS {
                    if me.closed() {
                        break;
                    }
                    let got = match me.get(&url, Some(HEAD)).await {
                        Ok(Got::Bytes(_, None)) => {
                            log::debug!("soundcloud: 206 head without Content-Range total; falling back to full GET");
                            me.get(&url, None).await
                        }
                        other => other,
                    };
                    match got {
                        Ok(got) => return (i - base, Ok(got)),
                        // Asked to wait long or malformed/gone segment: asking again makes it worse.
                        Err(
                            e @ (StreamError::RateLimited { .. }
                            | StreamError::Parse(_)
                            | StreamError::Unavailable),
                        ) => return (i - base, Err(e)),
                        Err(e) => last = e,
                    }
                    tokio::time::sleep(Duration::from_secs(u64::from(round) + 1)).await;
                }
                (i - base, Err(last))
            });
        }
        let mut out: Vec<Option<(Vec<u8>, u64, bool)>> = vec![None; len];
        while let Some(joined) = set.join_next().await {
            if self.closed() {
                set.abort_all();
                return Err(StreamError::Network("stream closed".into()));
            }
            let (idx, r) = joined.map_err(|e| StreamError::Network(format!("task failed: {e}")))?;
            match r? {
                Got::Bytes(mut b, total) => {
                    let Some(seg_len) = total.filter(|&len| len > 0 && len <= MAX_SEGMENT_LEN) else {
                        set.abort_all();
                        return Err(StreamError::Parse(
                            "HLS segment missing or out-of-range length".into(),
                        ));
                    };
                    if (b.len() as u64) > seg_len {
                        set.abort_all();
                        return Err(StreamError::Parse(
                            "HLS segment head exceeds reported length".into(),
                        ));
                    }
                    let whole = b.len() as u64 == seg_len;
                    patch_segment(&mut b);
                    out[idx] = Some((b, seg_len, whole));
                }
                // The rest is not waited for: the stream resolves again.
                Got::Refused => {
                    set.abort_all();
                    return Ok(None);
                }
            }
        }
        Ok(Some(out.into_iter().map(|h| h.expect("every head joined")).collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PLAYLIST: &str = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:10\n#EXT-X-PLAYLIST-TYPE:VOD\n\
#EXT-X-MAP:URI=\"https://cdn/aac_160k/x/init.mp4?expires=1793968669&Policy=p&Signature=s\"\n\
#EXTINF:10.007800,\nhttps://cdn/aac_160k/x/data000.m4s?expires=1793968669\n\
#EXTINF:2.589025,\nhttps://cdn/aac_160k/x/data001.m4s?expires=1793968669\n#EXT-X-ENDLIST\n";

    #[test]
    fn a_media_playlist_parses() {
        let p = parse_playlist(PLAYLIST).unwrap();
        assert_eq!(p.init, "https://cdn/aac_160k/x/init.mp4?expires=1793968669&Policy=p&Signature=s");
        assert_eq!(p.segments.len(), 2);
        assert_eq!(p.segments[1].1, 2.589025);
        assert_eq!(p.expires, Some(1_793_968_669));
        assert!((p.duration().as_secs_f64() - 12.596825).abs() < 1e-6);
        let drm = PLAYLIST.replace("#EXT-X-VERSION:7", "#EXT-X-KEY:METHOD=SAMPLE-AES-CTR,URI=\"skd://x\"");
        assert_eq!(parse_playlist(&drm), Err(StreamError::Drm));
        assert!(parse_playlist("<html>").is_err());
    }

    fn boxed(kind: &[u8; 4], size: u32) -> Vec<u8> {
        let mut b = size.to_be_bytes().to_vec();
        b.extend_from_slice(kind);
        b.resize(size as usize, 0);
        b
    }

    #[test]
    fn segments_lose_their_index_and_the_init_gets_the_length() {
        let mut seg = [boxed(b"styp", 16), boxed(b"sidx", 44), boxed(b"moof", 24), boxed(b"sidx", 12)].concat();
        patch_segment(&mut seg);
        assert_eq!(&seg[20..24], b"free");
        assert_eq!(&seg[64..68], b"moof");
        assert_eq!(&seg[88..92], b"sidx", "after the moof: left alone");
        // A cut-short head is patched as far as it goes.
        let mut cut = seg[..30].to_vec();
        patch_segment(&mut cut);

        // mdhd v0: timescale 44100, duration 0.
        let mut mdhd = vec![0, 0, 0, 32];
        mdhd.extend_from_slice(b"mdhd");
        mdhd.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        mdhd.extend_from_slice(&44_100u32.to_be_bytes());
        mdhd.extend_from_slice(&0u32.to_be_bytes());
        mdhd.extend_from_slice(&[0, 0, 0, 0]);
        assert!(patch_init(&mut mdhd, Duration::from_secs_f64(322.606425)));
        assert_eq!(u32::from_be_bytes(mdhd[24..28].try_into().unwrap()), 14_226_943);
        assert!(!patch_init(&mut [0u8; 16], Duration::from_secs(1)));
    }

    #[test]
    fn the_window_keeps_bounded_cushion_around_reader() {
        let d = vec![10.0; 40];
        assert_eq!(window(&d, 20), (14, 23));
        assert_eq!(window(&d, 0), (0, 3));
        assert_eq!(window(&d, 39), (33, 39));
        assert_eq!(window(&[3.0], 5), (0, 0));
    }

    mod served {
        //! The download against a local server: refusals during the heads,
        //! a segment of another size, a media 429.
        use super::super::*;
        use std::sync::atomic::AtomicU32;
        use wiremock::matchers::{header_exists, method, path, query_param};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        /// A stream whose resolves hand out signatures 1, 2, … in turn.
        fn stream(server: &MockServer, segments: usize, resolves: Arc<AtomicU32>) -> HlsStream {
            stream_with(server, segments, resolves, MediaCooldown::default())
        }

        fn stream_with(server: &MockServer, segments: usize, resolves: Arc<AtomicU32>, cooldown: MediaCooldown) -> HlsStream {
            let plan_of = {
                let uri = server.uri();
                move |sig: u32| {
                    let base = uri.clone();
                    Plan {
                        init: format!("{base}/init.mp4?sig={sig}"),
                        segments: (0..segments).map(|i| (format!("{base}/data{i}.m4s?sig={sig}"), 10.0)).collect(),
                        expires: None,
                    }
                }
            };
            let resolve: ResolveFn = Arc::new(move || {
                let sig = resolves.fetch_add(1, Ordering::SeqCst) + 1;
                let plan = plan_of(sig);
                Box::pin(async move { Ok(plan) })
            });
            let _ = rustls::crypto::ring::default_provider().install_default();
            HlsStream::new(Handle::current(), reqwest::Client::new(), resolve, Arc::new(AtomicU64::new(160)), cooldown)
        }

        async fn serve(server: &MockServer, url_path: &str, sig: u32, status: u16, body: Vec<u8>, total: Option<usize>) {
            let mut r = ResponseTemplate::new(status).set_body_bytes(body.clone());
            if let Some(t) = total {
                r = r.insert_header("Content-Range", format!("bytes 0-{}/{t}", body.len().saturating_sub(1)).as_str());
            }
            Mock::given(method("GET"))
                .and(path(url_path))
                .and(query_param("sig", sig.to_string().as_str()))
                .respond_with(r)
                .mount(server)
                .await;
        }

        fn read_all(mut s: HlsStream) -> std::io::Result<Vec<u8>> {
            let mut out = Vec::new();
            s.read_to_end(&mut out)?;
            Ok(out)
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn heads_refused_during_the_first_pass_resolve_again() {
            let server = MockServer::start().await;
            serve(&server, "/init.mp4", 1, 200, vec![1; 50], None).await;
            serve(&server, "/init.mp4", 2, 200, vec![1; 50], None).await;
            // The first signatures expired while the heads were asked for.
            for i in 0..2 {
                serve(&server, &format!("/data{i}.m4s"), 1, 403, Vec::new(), None).await;
                serve(&server, &format!("/data{i}.m4s"), 2, 206, vec![7 + i as u8; 100], Some(100)).await;
            }
            let resolves = Arc::new(AtomicU32::new(0));
            let s = stream(&server, 2, resolves.clone());
            let bytes = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap();
            assert_eq!(bytes.len(), 250);
            assert_eq!(&bytes[50..150], &[7u8; 100][..]);
            assert_eq!(&bytes[150..], &[8u8; 100][..]);
            assert_eq!(resolves.load(Ordering::SeqCst), 2, "one resolve again");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_segment_of_another_size_fails_instead_of_being_padded() {
            let server = MockServer::start().await;
            serve(&server, "/init.mp4", 1, 200, vec![1; 50], None).await;
            // The head says 10000 bytes; the whole segment comes as 9000.
            Mock::given(method("GET"))
                .and(path("/data0.m4s"))
                .and(header_exists("Range"))
                .respond_with(
                    ResponseTemplate::new(206)
                        .set_body_bytes(vec![3u8; HEAD as usize])
                        .insert_header("Content-Range", format!("bytes 0-{}/10000", HEAD - 1).as_str()),
                )
                .with_priority(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/data0.m4s"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![3u8; 9000]))
                .with_priority(2)
                .mount(&server)
                .await;
            let s = stream(&server, 1, Arc::new(AtomicU32::new(0)));
            let e = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap_err();
            assert!(e.to_string().contains("changed"), "{e}");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_segment_failing_for_a_while_is_asked_again_until_it_comes() {
            let server = MockServer::start().await;
            serve(&server, "/init.mp4", 1, 200, vec![1; 50], None).await;
            Mock::given(method("GET"))
                .and(path("/data0.m4s"))
                .and(header_exists("Range"))
                .respond_with(
                    ResponseTemplate::new(206)
                        .set_body_bytes(vec![3u8; HEAD as usize])
                        .insert_header("Content-Range", format!("bytes 0-{}/10000", HEAD - 1).as_str()),
                )
                .with_priority(1)
                .mount(&server)
                .await;
            // One GET's retries all fail (the network is gone), then it is back.
            Mock::given(method("GET"))
                .and(path("/data0.m4s"))
                .respond_with(ResponseTemplate::new(503))
                .up_to_n_times(MAX_ATTEMPTS as u64)
                .with_priority(2)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/data0.m4s"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![3u8; 10000]))
                .with_priority(3)
                .mount(&server)
                .await;
            let mut s = stream(&server, 1, Arc::new(AtomicU32::new(0)));
            // The read gives up after its own time, the outage or not; the
            // download goes on, and a later read gets the segment.
            s.read_timeout = Duration::from_secs(1);
            let (first, rest) = tokio::task::spawn_blocking(move || {
                let mut out = Vec::new();
                let started = std::time::Instant::now();
                let first = s.read_to_end(&mut out).map_err(|e| (e.kind(), started.elapsed()));
                s.read_timeout = Duration::from_secs(30);
                let rest = s.read_to_end(&mut out).map(|_| out.len());
                (first, rest)
            })
            .await
            .unwrap();
            let (kind, after) = first.unwrap_err();
            assert_eq!(kind, std::io::ErrorKind::TimedOut);
            assert!(after < Duration::from_secs(5), "not held through the outage: {after:?}");
            assert_eq!(rest.unwrap(), 10_050);
        }

        #[test]
        fn only_network_failures_are_waited_out() {
            assert!(transient(&StreamError::Network("reset".into())));
            assert!(transient(&StreamError::Http { status: 503 }));
            assert!(!transient(&StreamError::Http { status: 404 }));
            assert!(!transient(&StreamError::Unavailable));
            assert!(!transient(&StreamError::RateLimited { retry_after: Some(Duration::from_secs(60)) }));
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_long_media_retry_after_fails_at_once_with_its_time() {
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/init.mp4"))
                .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![1u8; 50]))
                .expect(1)
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/data0.m4s"))
                .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "120"))
                .expect(1)
                .mount(&server)
                .await;
            let cooldown = MediaCooldown::default();
            let s = stream_with(&server, 1, Arc::new(AtomicU32::new(0)), cooldown.clone());
            let started = std::time::Instant::now();
            let e = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap_err();
            assert!(started.elapsed() < Duration::from_secs(5), "no retries: {:?}", started.elapsed());
            let inner = e.into_inner().and_then(|b| b.downcast::<StreamError>().ok()).map(|b| *b);
            assert_eq!(inner, Some(StreamError::RateLimited { retry_after: Some(Duration::from_secs(120)) }));
            // Another track's stream asks the CDN nothing meanwhile (the
            // mocks expect one request each).
            let s = stream_with(&server, 1, Arc::new(AtomicU32::new(0)), cooldown);
            let e = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap_err();
            let inner = e.into_inner().and_then(|b| b.downcast::<StreamError>().ok()).map(|b| *b);
            assert!(
                matches!(inner, Some(StreamError::RateLimited { retry_after: Some(w) }) if w > Duration::from_secs(110)),
                "{inner:?}"
            );
        }
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn long_playlist_starts_lazily_without_probing_every_segment_upfront() {
            let server = MockServer::start().await;
            let count = 30usize;
            serve(&server, "/init.mp4", 1, 200, vec![1u8; 50], None).await;
            for i in 0..count {
                serve(&server, &format!("/data{i}.m4s"), 1, 206, vec![(i as u8) + 10; 100], Some(100)).await;
            }
            let s = stream(&server, count, Arc::new(AtomicU32::new(0)));
            let (first_bytes, s) = tokio::task::spawn_blocking(move || {
                let mut s = s;
                let mut head = vec![0u8; 150];
                s.read_exact(&mut head).unwrap();
                (head, s)
            })
            .await
            .unwrap();
            assert_eq!(&first_bytes[..50], &[1u8; 50][..]);
            assert_eq!(&first_bytes[50..150], &[10u8; 100][..]);
            let early = server.received_requests().await.unwrap();
            assert!(
                early.iter().all(|r| !r.url.path().ends_with("/data29.m4s")),
                "tail segment should not be probed before reading near it"
            );
            // Reading the rest lazily probes and delivers all 30 segments cleanly.
            let rest = tokio::task::spawn_blocking(move || {
                let mut s = s;
                let mut tail = Vec::new();
                s.read_to_end(&mut tail).unwrap();
                tail
            })
            .await
            .unwrap();
            assert_eq!(rest.len(), (count - 1) * 100);
            assert_eq!(&rest[rest.len() - 100..], &[39u8; 100][..]);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn ranged_206_without_content_range_total_falls_back_to_full_get() {
            for header in [None, Some("bytes 0-8191/*")] {
                let server = MockServer::start().await;
                serve(&server, "/init.mp4", 1, 200, vec![1u8; 50], None).await;
                let mut partial = ResponseTemplate::new(206).set_body_bytes(vec![5u8; HEAD as usize]);
                if let Some(h) = header {
                    partial = partial.insert_header("Content-Range", h);
                }
                Mock::given(method("GET"))
                    .and(path("/data0.m4s"))
                    .and(header_exists("Range"))
                    .respond_with(partial)
                    .with_priority(1)
                    .expect(1)
                    .mount(&server)
                    .await;
                Mock::given(method("GET"))
                    .and(path("/data0.m4s"))
                    .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![5u8; 10_000]))
                    .with_priority(2)
                    .expect(1)
                    .mount(&server)
                    .await;
                let s = stream(&server, 1, Arc::new(AtomicU32::new(0)));
                let bytes = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap();
                assert_eq!(bytes.len(), 10_050, "must not truncate to 8 KiB (header={header:?})");
                assert_eq!(&bytes[50..], &vec![5u8; 10_000][..]);
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn ranged_206_with_invalid_or_unbounded_content_range_fails_parse() {
            let huge = format!("bytes 0-8191/{}", MAX_SEGMENT_LEN + 1);
            for bad_header in [Some("bytes 0-0/0"), Some(huge.as_str()), None] {
                let server = MockServer::start().await;
                serve(&server, "/init.mp4", 1, 200, vec![1u8; 50], None).await;
                let mut resp = ResponseTemplate::new(206).set_body_bytes(vec![5u8; 16]);
                if let Some(h) = bad_header {
                    resp = resp.insert_header("Content-Range", h);
                }
                Mock::given(method("GET"))
                    .and(path("/data0.m4s"))
                    .respond_with(resp)
                    .mount(&server)
                    .await;
                let s = stream(&server, 1, Arc::new(AtomicU32::new(0)));
                let err = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap_err();
                let inner = err.into_inner().and_then(|b| b.downcast::<StreamError>().ok()).map(|b| *b);
                assert!(
                    matches!(inner, Some(StreamError::Parse(_))),
                    "expected Parse error for {bad_header:?}, got {inner:?}"
                );
            }
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn oversized_content_length_is_rejected_upfront_without_reading_body() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server_task = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut req = [0u8; 2048];
                        let n = sock.read(&mut req).await.unwrap_or(0);
                        let head = String::from_utf8_lossy(&req[..n]);
                        if head.starts_with("GET /init.mp4") {
                            let body = [1u8; 50];
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                            let _ = sock.shutdown().await;
                        } else {
                            // Claim a body larger than MAX_SEGMENT_LEN and send zero body bytes,
                            // keeping the socket open briefly so reading the body would stall.
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                MAX_SEGMENT_LEN + 1
                            );
                            let _ = sock.write_all(hdr.as_bytes()).await;
                            let _ = sock.flush().await;
                            tokio::time::sleep(Duration::from_secs(10)).await;
                        }
                    });
                }
            });

            let base = format!("http://{addr}");
            let resolve: ResolveFn = Arc::new(move || {
                let base = base.clone();
                Box::pin(async move {
                    Ok(Plan {
                        init: format!("{base}/init.mp4"),
                        segments: vec![(format!("{base}/data0.m4s"), 10.0)],
                        expires: None,
                    })
                })
            });
            let _ = rustls::crypto::ring::default_provider().install_default();
            let s = HlsStream::new(
                Handle::current(),
                reqwest::Client::new(),
                resolve,
                Arc::new(AtomicU64::new(160)),
                MediaCooldown::default(),
            );
            let started = std::time::Instant::now();
            let err = tokio::task::spawn_blocking(move || read_all(s)).await.unwrap().unwrap_err();
            server_task.abort();
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "must reject oversized Content-Length upfront: {:?}",
                started.elapsed()
            );
            let inner = err.into_inner().and_then(|b| b.downcast::<StreamError>().ok()).map(|b| *b);
            assert!(matches!(inner, Some(StreamError::Parse(_))), "expected Parse error, got {inner:?}");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn read_body_capped_aborts_unbounded_chunked_stream_incrementally() {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            use tokio::net::TcpListener;

            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let server_task = tokio::spawn(async move {
                while let Ok((mut sock, _)) = listener.accept().await {
                    tokio::spawn(async move {
                        let mut req = [0u8; 1024];
                        let n = sock.read(&mut req).await.unwrap_or(0);
                        let head = String::from_utf8_lossy(&req[..n]);
                        let _ = sock
                            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n")
                            .await;
                        if head.starts_with("GET /small") {
                            let payload = vec![9u8; 512];
                            let chunk = format!("{:x}\r\n", payload.len());
                            let _ = sock.write_all(chunk.as_bytes()).await;
                            let _ = sock.write_all(&payload).await;
                            let _ = sock.write_all(b"\r\n0\r\n\r\n").await;
                            let _ = sock.shutdown().await;
                        } else {
                            // Stream chunks continuously until the client enforces the cap and closes.
                            let payload = vec![7u8; 256];
                            let chunk_hdr = format!("{:x}\r\n", payload.len());
                            for _ in 0..10_000 {
                                if sock.write_all(chunk_hdr.as_bytes()).await.is_err()
                                    || sock.write_all(&payload).await.is_err()
                                    || sock.write_all(b"\r\n").await.is_err()
                                {
                                    break;
                                }
                            }
                        }
                    });
                }
            });

            let _ = rustls::crypto::ring::default_provider().install_default();
            let client = reqwest::Client::new();

            // Within cap: reads cleanly.
            let resp = client.get(format!("http://{addr}/small")).send().await.unwrap();
            let ok = read_body_capped(resp, 512, || false).await.unwrap();
            assert_eq!(ok.len(), 512);

            // Exceeding cap on chunked stream: fails Parse incrementally without reading the whole stream.
            let started = std::time::Instant::now();
            let resp = client.get(format!("http://{addr}/unbounded")).send().await.unwrap();
            let err = read_body_capped(resp, 512, || false).await.unwrap_err();
            server_task.abort();
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "chunked cap should abort immediately: {:?}",
                started.elapsed()
            );
            assert!(matches!(err, StreamError::Parse(_)), "expected Parse error, got {err:?}");
        }
    }

    #[test]
    fn non_finite_extinf_durations_do_not_panic() {
        let playlist = "#EXTM3U\n#EXT-X-MAP:URI=\"https://cdn/init.mp4\"\n\
            #EXTINF:inf,\nhttps://cdn/a.m4s\n\
            #EXTINF:NaN,\nhttps://cdn/b.m4s\n\
            #EXTINF:-5.0,\nhttps://cdn/c.m4s\n\
            #EXTINF:10.0,\nhttps://cdn/d.m4s\n";
        let plan = parse_playlist(playlist).unwrap();
        assert_eq!(plan.duration(), Duration::from_secs(10));
        // Direct Plan construction with non-finite values also stays safe.
        let bad = Plan {
            init: "https://cdn/init.mp4".into(),
            segments: vec![
                ("a".into(), f64::INFINITY),
                ("b".into(), f64::NAN),
                ("c".into(), -3.0),
                ("d".into(), 5.0),
            ],
            expires: None,
        };
        assert_eq!(bad.duration(), Duration::from_secs(5));
        let durs: Vec<f64> = bad.segments.iter().map(|(_, d)| *d).collect();
        assert_eq!(window(&durs, 0), (0, 3));
    }

    #[test]
    fn layout_wait_uses_read_timeout_and_drop_aborts_download_task() {
        use std::sync::atomic::AtomicBool;
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let aborted = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&aborted);
        let never: ResolveFn = Arc::new(move || {
            let guard = Dropped(Arc::clone(&flag));
            Box::pin(async move {
                let _g = guard;
                std::future::pending::<Result<Plan, StreamError>>().await
            })
        });
        let _ = rustls::crypto::ring::default_provider().install_default();
        let mut s = HlsStream::new(rt.handle().clone(), reqwest::Client::new(), never, Arc::new(AtomicU64::new(160)), MediaCooldown::default());
        s.read_timeout = Duration::from_millis(80);
        let started = std::time::Instant::now();
        let err = s.read(&mut [0u8; 4]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(2), "layout_wait ignored read_timeout: {:?}", started.elapsed());
        drop(s);
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !aborted.load(Ordering::SeqCst) {
            assert!(std::time::Instant::now() < deadline, "download task was not aborted on drop");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn an_interrupt_ends_a_waiting_read_at_once_until_it_is_lifted() {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap();
        let never: ResolveFn = Arc::new(|| Box::pin(std::future::pending()));
        let _ = rustls::crypto::ring::default_provider().install_default();
        let s = HlsStream::new(rt.handle().clone(), reqwest::Client::new(), never, Arc::new(AtomicU64::new(160)), MediaCooldown::default());
        let interrupt = s.interrupter().unwrap();
        interrupt(true);
        interrupt(false);
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut s = s;
            let _ = tx.send(s.read(&mut [0; 4]));
        });
        std::thread::sleep(Duration::from_millis(100));
        assert!(rx.try_recv().is_err(), "the read waits for the playlist");
        interrupt(true);
        let got = rx.recv_timeout(Duration::from_secs(1)).expect("the read returns at once");
        assert!(got.is_err());
    }

    #[test]
    fn the_layout_finds_segments() {
        let seg = |start, len| Segment { start, len, head: Vec::new(), data: None };
        let l = Layout { init: vec![0; 100], segments: vec![seg(100, 50), seg(150, 50)], count: 2, known_end: 200 };
        assert_eq!(l.segment_at(0), None);
        assert_eq!(l.segment_at(100), Some(0));
        assert_eq!(l.segment_at(149), Some(0));
        assert_eq!(l.segment_at(150), Some(1));
        assert_eq!(l.segment_at(199), Some(1));
        assert_eq!(l.segment_at(200), None);
    }
}
