//! Memory accounting: whose the process's memory is.
//!
//! The global allocator is mimalloc, wrapped to count the bytes the
//! program holds (`live`), the most it held since the last line (`peak`)
//! and every allocation made: three relaxed atomic operations per
//! allocation, nothing else. Once a minute (and when the window goes to the
//! tray and on exit, see [`log_now`]) one line goes to the log with those
//! counts, what the system says the process takes, and the sizes of the
//! known caches:
//!
//! ```text
//! memory (minute): live 212 MB, peak 480 MB (most 512), private 543 MB (allocator 48, outside Rust 283), working set 552 MB, mimalloc 260 MB (peak 900; pages 317, abandoned 32, threads 26), allocations 12.3 M (+45 k); covers 41/64 MB in 37 sizes (decoding 0 MB), lyrics 12 tracks ~2.1 MB, stream buffers 2 / 14 MB
//! ```
//!
//! `mimalloc` is what the allocator itself has committed now and at most
//! since the start, with its pages in use, the pages of threads that ended
//! (`abandoned`) and the threads it serves. Of the private bytes,
//! `allocator` is what mimalloc keeps beyond `live` (freed, not given back)
//! and `outside Rust` what is not the Rust heap's at all: thread stacks,
//! the GPU driver's and DirectML's memory charged to the process, the C
//! heap of ONNX Runtime and the driver. Without mimalloc's numbers the two
//! are one `held` (private minus `live`). A large `allocator` that stays
//! large says memory is not given back; a large `live` says something holds
//! it; a large `outside Rust` is native code's. On Linux the process's
//! numbers are the anonymous resident memory and the resident set.
//!
//! [`tune`] sets mimalloc to commit pages as they are written and to balance
//! RSS return against frame-time smoothness (500 ms purge delay, 4 retained
//! full pages, default 10 000-allocation collect cadence); explicit idle
//! transitions (hiding to the tray, [`collect`]) and burst workers
//! (`nikgob_runtime::release_thread_memory`) return arenas without stalling
//! active painting.

// The allocator and the system's process counters are unsafe calls.
#![allow(unsafe_code)]

use std::alloc::{GlobalAlloc, Layout};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::Duration;

/// mimalloc, counted.
pub struct Counting;

/// What [`Counting`] hands every call to.
static INNER: mimalloc::MiMalloc = mimalloc::MiMalloc;

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Isolates each hot atomic counter on its own 64-byte cache line so writes to
/// `LIVE` and `ALLOCATIONS` do not invalidate `PEAK` or `MOST` across cores.
#[repr(align(64))]
struct CachePadded<T>(T);

impl<T> std::ops::Deref for CachePadded<T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        &self.0
    }
}

/// Bytes held now.
static LIVE: CachePadded<AtomicUsize> = CachePadded(AtomicUsize::new(0));
/// The most bytes held since the last line.
static PEAK: CachePadded<AtomicUsize> = CachePadded(AtomicUsize::new(0));
/// The most bytes held since the start, as the lines saw it.
static MOST: CachePadded<AtomicUsize> = CachePadded(AtomicUsize::new(0));
/// Allocations made (reallocations count too).
static ALLOCATIONS: CachePadded<AtomicU64> = CachePadded(AtomicU64::new(0));
/// [`ALLOCATIONS`] at the last line.
static LOGGED_ALLOCATIONS: CachePadded<AtomicU64> = CachePadded(AtomicU64::new(0));

#[inline]
fn grew(by: usize) {
    if by == 0 {
        return;
    }
    let live = LIVE.fetch_add(by, Relaxed).wrapping_add(by);
    // Plain load first on its own cache line: a new peak is rare, so cores
    // keep `PEAK` shared in L1 instead of issuing CAS traffic on every alloc.
    if live > PEAK.load(Relaxed) {
        PEAK.fetch_max(live, Relaxed);
    }
}

#[inline]
fn shrank(by: usize) {
    if by == 0 {
        return;
    }
    LIVE.fetch_sub(by, Relaxed);
}

// SAFETY: every call goes to mimalloc with the caller's own
// arguments; the counting only reads the layout and the result.
unsafe impl GlobalAlloc for Counting {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller promised for this call.
        let ptr = unsafe { INNER.alloc(layout) };
        if !ptr.is_null() {
            ALLOCATIONS.fetch_add(1, Relaxed);
            grew(layout.size());
        }
        ptr
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: as the caller promised for this call.
        let ptr = unsafe { INNER.alloc_zeroed(layout) };
        if !ptr.is_null() {
            ALLOCATIONS.fetch_add(1, Relaxed);
            grew(layout.size());
        }
        ptr
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as the caller promised for this call.
        unsafe { INNER.dealloc(ptr, layout) };
        shrank(layout.size());
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: as the caller promised for this call.
        let moved = unsafe { INNER.realloc(ptr, layout, new_size) };
        if !moved.is_null() {
            ALLOCATIONS.fetch_add(1, Relaxed);
            if new_size >= layout.size() {
                grew(new_size - layout.size());
            } else {
                shrank(layout.size() - new_size);
            }
        }
        moved
    }
}

/// mimalloc 3's options by their place in its `mi_option_t` (the Rust
/// bindings name only the first few), each with its default. [`tune`] sets
/// none of them unless the version is 3.x and every one still reads its
/// default, so another mimalloc (v2, or a 3.x that moved one) is left as
/// it is.
mod option {
    use std::ffi::c_long;

    /// Freed arena memory is decommitted after this many ms (1000).
    pub const PURGE_DELAY: (i32, c_long) = (15, 1000);
    /// Every N generic allocations a thread collects its heap (10000).
    pub const GENERIC_COLLECT: (i32, c_long) = (34, 10_000);
    /// Full small pages a heap keeps per size class (2).
    pub const PAGE_FULL_RETAIN: (i32, c_long) = (36, 2);
    /// 0: a page is committed whole when taken; 1: as it is written; 2: as
    /// it is written, except where the system overcommits (Linux) (0).
    pub const PAGE_COMMIT_ON_DEMAND: (i32, c_long) = (40, 0);
    /// The major version these places are of (`MI_MALLOC_VERSION` / 10000).
    pub const MAJOR: i32 = 3;
}

/// What [`tune`] did, for the log once there is one.
static TUNED: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// The options [`tune`] sets, with their values.
const TUNING: [((i32, std::ffi::c_long), std::ffi::c_long); 4] = [
    (option::PAGE_COMMIT_ON_DEMAND, 2),
    (option::PURGE_DELAY, 500),
    (option::PAGE_FULL_RETAIN, 4),
    (option::GENERIC_COLLECT, 10_000),
];

/// mimalloc's options, set first thing in `main` (before the threads):
///
/// * a page is committed as it is written (on Windows; Linux commits
///   lazily anyway): a burst over many sizes and threads no longer commits
///   gigabytes it never touches;
/// * freed arena memory is decommitted after 500 ms instead of immediately
///   thrashing `VirtualFree` / `VirtualAlloc` on every frame;
/// * up to 4 full small pages are retained per size class and each thread
///   collects its heap every 10 000 generic allocations.
///
/// [`start`] logs what was done. Returns whether the options were set.
pub fn tune() -> bool {
    use libmimalloc_sys as mi;
    // SAFETY: plain calls into the linked mimalloc with option places
    // inside its range (`_mi_option_last` is 47 in 3.x, checked by the
    // version first); reading and setting an option is thread safe.
    let (set, said) = unsafe {
        let version = mi::mi_version();
        if version / 10_000 != option::MAJOR {
            (false, format!("mimalloc {version}: options left as they are (these are {}.x's)", option::MAJOR))
        } else if !TUNING.iter().all(|((at, default), _)| mi::mi_option_get(*at) == *default) {
            (false, format!("mimalloc {version}: options left as they are (one is not at its default)"))
        } else {
            for ((at, _), value) in TUNING {
                mi::mi_option_set(at, value);
            }
            (true, format!("mimalloc {version}: pages committed on demand, purge delay 500 ms, 4 full pages retained, collected every 10000"))
        }
    };
    let _ = TUNED.set(said);
    set
}

/// What mimalloc's statistics say of itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Mimalloc {
    /// Bytes it has committed now and at most since the start.
    committed: u64,
    peak: u64,
    /// Pages in use now.
    pages: u64,
    /// Pages of threads that ended, not yet taken over by another.
    abandoned: u64,
    /// Threads with a heap now.
    threads: u64,
}

/// mimalloc's statistics. (Its `mi_process_info` is the whole process's on
/// Windows: the same numbers [`process`] reads.)
fn mimalloc_stats() -> Option<Mimalloc> {
    use libmimalloc_sys as mi;
    // SAFETY: with no buffer mimalloc allocates the text itself (null on
    // failure), NUL-terminated; it is read once and handed back to
    // mimalloc's own free.
    unsafe {
        let text = mi::mi_stats_get_json(0, std::ptr::null_mut());
        if text.is_null() {
            return None;
        }
        let got = stats_of(&std::ffi::CStr::from_ptr(text).to_string_lossy());
        mi::mi_free(text.cast());
        got
    }
}

/// `"<key>": { "total": T, "peak": P, "current": C }` of mimalloc's
/// statistics as (C, P).
fn entry_of(json: &str, key: &str) -> Option<(u64, u64)> {
    let rest = &json[json.find(&format!("\"{key}\":"))?..];
    let entry = &rest[..rest.find('}')?];
    let field = |key: &str| -> Option<u64> {
        let label = format!("\"{key}\":");
        let from = entry.find(&label)? + label.len();
        let digits: String = entry[from..].trim_start().chars().take_while(|c| c.is_ascii_digit() || *c == '-').collect();
        u64::try_from(digits.parse::<i64>().ok()?).ok()
    };
    Some((field("current")?, field("peak")?))
}

/// [`Mimalloc`] from the statistics' text: the committed bytes must be
/// there, a count reads 0 when a version leaves it out.
fn stats_of(json: &str) -> Option<Mimalloc> {
    let (committed, peak) = entry_of(json, "committed")?;
    let now = |key: &str| entry_of(json, key).map_or(0, |(c, _)| c);
    Some(Mimalloc { committed, peak, pages: now("pages"), abandoned: now("pages_abandoned"), threads: now("threads") })
}

/// Starts the line once a minute (on a thread of its own that sleeps in
/// between).
pub fn start() {
    if let Some(t) = TUNED.get() {
        log::info!("memory: {t}");
    }
    let started = std::thread::Builder::new().name("memory-log".into()).spawn(|| {
        loop {
            std::thread::sleep(Duration::from_secs(60));
            log_now("minute");
        }
    });
    if let Err(e) = started {
        log::warn!("memory: no thread for the memory line: {e}");
    }
}

/// Explicitly collects and purges freed mimalloc arenas back to the OS.
/// Intended for idle transitions (tray hide, low-memory cleanup), not a
/// periodic timer during active rendering.
pub fn collect() {
    // SAFETY: a plain call; mimalloc's collect is thread safe.
    unsafe { libmimalloc_sys::mi_collect(true) };
}

/// Sleeps for `duration` using a Win32 high-resolution waitable timer on
/// Windows (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`, sub-millisecond
/// precision instead of the default 15.625 ms OS timer tick), falling back
/// to `std::thread::sleep` elsewhere or if timer creation fails.
pub(crate) fn sleep_precise(duration: Duration) {
    if duration.is_zero() {
        return;
    }
    #[cfg(windows)]
    {
        if sleep_win32_high_res(duration) {
            return;
        }
    }
    std::thread::sleep(duration);
}

#[cfg(windows)]
fn sleep_win32_high_res(duration: Duration) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, INFINITE,
        SetWaitableTimer, TIMER_ALL_ACCESS, WaitForSingleObject,
    };

    struct HighResTimer(HANDLE);

    impl HighResTimer {
        fn new() -> Self {
            // SAFETY: null security attributes and unnamed timer; the returned
            // handle is owned by this thread-local and closed on thread exit.
            let h = unsafe {
                CreateWaitableTimerExW(
                    std::ptr::null(),
                    std::ptr::null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )
            };
            Self(h)
        }
    }

    impl Drop for HighResTimer {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid non-null handle from CreateWaitableTimerExW.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    thread_local! {
        static TIMER: HighResTimer = HighResTimer::new();
    }

    TIMER.with(|timer| {
        if timer.0.is_null() {
            return false;
        }
        // Negative 100-nanosecond ticks request a relative due time.
        let ticks = (duration.as_nanos() / 100).clamp(1, i64::MAX as u128) as i64;
        let due_time = -ticks;
        // SAFETY: `timer.0` is a valid non-null waitable timer handle, `due_time`
        // lives for the call, and no APC completion routine is requested.
        let set_ok = unsafe {
            SetWaitableTimer(timer.0, &due_time, 0, None, std::ptr::null(), 0)
        };
        if set_ok == 0 {
            return false;
        }
        // SAFETY: `timer.0` is a valid armed waitable timer handle.
        unsafe {
            WaitForSingleObject(timer.0, INFINITE);
        }
        true
    })
}

/// Lightweight snapshot for the live perf HUD (called at most once a second).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ProcessSnapshot {
    /// Working set (Windows) or VmRSS (Linux), in bytes.
    pub rss_bytes: u64,
    /// Private bytes (Windows) or RssAnon (Linux), in bytes.
    pub private_bytes: u64,
    /// Bytes currently live on the Rust heap.
    pub rust_live_bytes: usize,
    /// Cumulative process kernel + user CPU time in nanoseconds.
    pub cpu_time_ns: u64,
}

/// Cumulative allocation calls recorded by the global counting allocator.
#[inline]
pub(crate) fn allocation_count() -> u64 {
    ALLOCATIONS.load(Relaxed)
}

/// Bytes currently live on the Rust heap.
#[inline]
pub(crate) fn live_bytes() -> usize {
    LIVE.load(Relaxed)
}

/// Reads process memory and cumulative CPU time for 1 Hz HUD sampling.
pub(crate) fn process_snapshot() -> ProcessSnapshot {
    let p = process();
    ProcessSnapshot {
        rss_bytes: p.map_or(0, |m| m.resident),
        private_bytes: p.map_or(0, |m| m.private),
        rust_live_bytes: live_bytes(),
        cpu_time_ns: process_cpu_time_ns(),
    }
}

#[cfg(windows)]
fn process_cpu_time_ns() -> u64 {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut creation = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut exit = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut kernel = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let mut user = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    // SAFETY: valid pointers to stack `FILETIME` structs; current-process pseudo handle needs no close.
    let ok = unsafe {
        GetProcessTimes(GetCurrentProcess(), &raw mut creation, &raw mut exit, &raw mut kernel, &raw mut user)
    };
    if ok == 0 {
        return 0;
    }
    let to_ns = |ft: FILETIME| ((u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime)).saturating_mul(100);
    to_ns(kernel).saturating_add(to_ns(user))
}

#[cfg(target_os = "linux")]
fn process_cpu_time_ns() -> u64 {
    let Ok(stat) = std::fs::read_to_string("/proc/self/stat") else {
        return 0;
    };
    // Field 2 (`comm`) may contain spaces/parens, so split after the final ')'.
    let Some(after) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
        return 0;
    };
    let mut fields = after.split_whitespace();
    // Fields after ')': 0=state(3), ..., 11=utime(14), 12=stime(15).
    let utime = fields.nth(11).and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    let stime = fields.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
    // Standard USER_HZ is 100 ticks/sec (10 ms per tick) on Linux.
    utime.saturating_add(stime).saturating_mul(10_000_000)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process_cpu_time_ns() -> u64 {
    0
}

/// Logs the line now; `at` says why ("minute", "tray", "exit").
pub fn log_now(at: &str) {
    log::info!("{}", line(at, &Sample::take()));
}

/// What the system says the process takes, in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Process {
    /// Private bytes (Windows) or anonymous resident memory (Linux): what
    /// the heap's `live` is compared with.
    private: u64,
    /// The working set (Windows) or the resident set (Linux).
    resident: u64,
}

/// Everything one line says.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    live: usize,
    peak: usize,
    most: usize,
    allocations: u64,
    allocations_since: u64,
    process: Option<Process>,
    /// What mimalloc says of itself.
    mimalloc: Option<Mimalloc>,
    covers: nikgob_md3e::covers::Memory,
    /// Tracks and estimated bytes.
    lyrics: (usize, usize),
    /// Stream buffers and their bytes.
    streams: (usize, u64),
}

impl Sample {
    /// Reads every count; the peak and the allocations start again from here.
    fn take() -> Self {
        let live = LIVE.load(Relaxed);
        let peak = PEAK.swap(live, Relaxed).max(live);
        let prev_most = MOST.load(Relaxed);
        let most = if peak > prev_most {
            MOST.fetch_max(peak, Relaxed).max(peak)
        } else {
            prev_most
        };
        let allocations = ALLOCATIONS.load(Relaxed);
        let before = LOGGED_ALLOCATIONS.swap(allocations, Relaxed);
        Self {
            live,
            peak,
            most,
            allocations,
            allocations_since: allocations.saturating_sub(before),
            process: process(),
            mimalloc: mimalloc_stats(),
            covers: nikgob_md3e::covers::memory(),
            lyrics: nikgob_runtime::lyrics_memory(),
            streams: nikgob_youtube::stream_buffers(),
        }
    }
}

/// Bytes as whole megabytes (one decimal below ten).
fn mb(bytes: u64) -> String {
    let m = bytes as f64 / (1024.0 * 1024.0);
    if m < 10.0 { format!("{m:.1}") } else { format!("{m:.0}") }
}

/// A count as it reads best: 950, 45 k, 12.3 M.
fn count(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{} k", n / 1_000),
        _ => format!("{:.1} M", n as f64 / 1e6),
    }
}

fn line(at: &str, s: &Sample) -> String {
    line_on(at, s, cfg!(windows))
}

/// Whose the process's bytes beyond `live` are. On Windows both the
/// private bytes and mimalloc's committed bytes are commit, so they split
/// into the allocator's own keeping and native code's. Elsewhere the
/// process figure is resident anonymous memory, which mimalloc's committed
/// bytes (pages it may never have touched) do not partition: one `held`,
/// as when mimalloc's numbers are not known.
fn split(p: Process, live: u64, mimalloc: Option<Mimalloc>, windows: bool) -> String {
    match mimalloc {
        Some(m) if windows => format!(
            "allocator {}, outside Rust {}",
            mb(m.committed.saturating_sub(live)),
            mb(p.private.saturating_sub(m.committed))
        ),
        _ => format!("held {}", mb(p.private.saturating_sub(live))),
    }
}

/// [`line`] with the process figures read as on Windows or not.
fn line_on(at: &str, s: &Sample, windows: bool) -> String {
    let b = |n: usize| mb(n as u64);
    let mut out = format!("memory ({at}): live {} MB, peak {} MB (most {})", b(s.live), b(s.peak), b(s.most));
    if let Some(p) = s.process {
        let (private, resident) = if windows { ("private", "working set") } else { ("anon", "resident") };
        let parts = split(p, s.live as u64, s.mimalloc, windows);
        out += &format!(", {private} {} MB ({parts}), {resident} {} MB", mb(p.private), mb(p.resident));
    }
    if let Some(m) = s.mimalloc {
        out += &format!(
            ", mimalloc {} MB (peak {}; pages {}, abandoned {}, threads {})",
            mb(m.committed),
            mb(m.peak),
            m.pages,
            m.abandoned,
            m.threads
        );
    }
    out += &format!(", allocations {} (+{})", count(s.allocations), count(s.allocations_since));
    let c = s.covers;
    out += &format!(
        "; covers {}/{} MB in {} sizes (decoding {} MB), lyrics {} tracks ~{} MB, stream buffers {} / {} MB",
        b(c.textures),
        b(c.budget),
        c.sizes,
        b(c.decoding),
        s.lyrics.0,
        b(s.lyrics.1),
        s.streams.0,
        mb(s.streams.1),
    );
    out
}

/// Private bytes and the working set, from `K32GetProcessMemoryInfo`.
#[cfg(windows)]
fn process() -> Option<Process> {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the call fills at most `c.cb` bytes of `c`, its own size; the
    // pseudo handle of the current process needs no closing.
    let ok = unsafe {
        K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(), c.cb)
    };
    (ok != 0).then_some(Process { private: c.PrivateUsage as u64, resident: c.WorkingSetSize as u64 })
}

/// Anonymous resident memory and the resident set, from
/// `/proc/self/status` (in kB there).
#[cfg(target_os = "linux")]
fn process() -> Option<Process> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let kb = |key: &str| {
        status
            .lines()
            .find_map(|l| l.strip_prefix(key))
            .and_then(|v| v.trim().trim_end_matches("kB").trim().parse::<u64>().ok())
            .map(|k| k * 1024)
    };
    Some(Process { private: kb("RssAnon:")?, resident: kb("VmRSS:")? })
}

#[cfg(not(any(windows, target_os = "linux")))]
fn process() -> Option<Process> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_line_says_whose_the_memory_is() {
        let s = Sample {
            live: 212 << 20,
            peak: 480 << 20,
            most: 512 << 20,
            allocations: 12_345_678,
            allocations_since: 45_200,
            process: Some(Process { private: 543 << 20, resident: 552 << 20 }),
            mimalloc: Some(Mimalloc { committed: 260 << 20, peak: 900 << 20, pages: 317, abandoned: 32, threads: 26 }),
            covers: nikgob_md3e::covers::Memory { textures: 41 << 20, sizes: 37, budget: 64 << 20, decoding: 0 },
            lyrics: (12, 2_200_000),
            streams: (2, 14 << 20),
        };
        assert_eq!(
            line_on("minute", &s, true),
            format!(
                "memory (minute): live 212 MB, peak 480 MB (most 512), private 543 MB (allocator 48, outside Rust 283), working set 552 MB, \
                 mimalloc 260 MB (peak 900; pages 317, abandoned 32, threads 26), allocations 12.3 M (+45 k); covers 41/64 MB in 37 sizes (decoding 0.0 MB), lyrics 12 tracks ~2.1 MB, \
                 stream buffers 2 / 14 MB"
            )
        );
        let none = Sample { process: None, mimalloc: None, ..s };
        assert!(!line("exit", &none).contains("held"));
        assert!(!line("exit", &none).contains("mimalloc"));
        // Without mimalloc's numbers the private bytes beyond `live` are one.
        let unknown = Sample { mimalloc: None, ..s };
        assert!(line_on("exit", &unknown, true).contains("private 543 MB (held 331)"), "{}", line_on("exit", &unknown, true));
    }

    /// On Linux the process figure is resident anonymous memory and
    /// mimalloc's committed bytes may be more than it (pages never
    /// touched): no split that would call native code's bytes 0, the
    /// committed bytes stay on their own.
    #[test]
    fn resident_bytes_are_not_split_by_committed_ones() {
        let s = Sample {
            live: 50 << 20,
            peak: 80 << 20,
            most: 90 << 20,
            allocations: 1_000,
            allocations_since: 10,
            process: Some(Process { private: 100 << 20, resident: 130 << 20 }),
            mimalloc: Some(Mimalloc { committed: 120 << 20, peak: 150 << 20, pages: 40, abandoned: 0, threads: 9 }),
            covers: nikgob_md3e::covers::Memory { textures: 0, sizes: 0, budget: 64 << 20, decoding: 0 },
            lyrics: (0, 0),
            streams: (0, 0),
        };
        let l = line_on("minute", &s, false);
        assert!(l.contains("anon 100 MB (held 50), resident 130 MB"), "{l}");
        assert!(!l.contains("outside Rust"), "{l}");
        assert!(l.contains("mimalloc 120 MB (peak 150;"), "{l}");
        // The same numbers on Windows would be commit on both sides.
        let w = line_on("minute", &s, true);
        assert!(w.contains("private 100 MB (allocator 70, outside Rust 0.0)"), "{w}");
    }

    /// mimalloc's own statistics give its committed bytes, read from the
    /// text as mimalloc writes it.
    #[test]
    fn mimalloc_says_what_it_committed() {
        let json = r#"{
  "reserved": { "total": 9, "peak": 9, "current": 9 },
  "committed": { "total": 5000, "peak": 4000, "current": 1234 },
  "reset": 0,
}"#;
        assert_eq!(stats_of(json), Some(Mimalloc { committed: 1234, peak: 4000, ..Default::default() }));
        assert_eq!(stats_of("{}"), None);
        let full = r#"{
  "pages": { "total": 7884, "peak": 352, "current": 317 },
  "committed": { "total": 1549991936, "peak": 159645696, "current": 37552128 },
  "page_committed": { "total": 0, "peak": 0, "current": 0 },
  "pages_abandoned": { "total": 1147, "peak": 63, "current": 32 },
  "threads": { "total": 94, "peak": 39, "current": 26 },
}"#;
        assert_eq!(
            stats_of(full),
            Some(Mimalloc { committed: 37_552_128, peak: 159_645_696, pages: 317, abandoned: 32, threads: 26 })
        );
        let m = mimalloc_stats().expect("mimalloc's statistics");
        assert!(m.committed > 0 && m.peak >= m.committed && m.threads > 0, "{m:?}");
    }

    /// The option places are mimalloc 3's: before the options are set each
    /// reads its default, after it the value set. (One test, so that no
    /// other sets them meanwhile.)
    #[test]
    fn the_options_are_set_where_they_are() {
        use libmimalloc_sys as mi;
        // SAFETY: plain option reads and a collect of this thread's heap.
        unsafe {
            assert_eq!(mi::mi_version() / 10_000, option::MAJOR, "the linked mimalloc is 3.x");
            for ((at, default), _) in TUNING {
                assert_eq!(mi::mi_option_get(at), default, "option {at} at its default");
            }
        }
        assert!(tune(), "{:?}", TUNED.get());
        // SAFETY: as above.
        unsafe {
            for ((at, _), value) in TUNING {
                assert_eq!(libmimalloc_sys::mi_option_get(at), value, "option {at} set");
            }
        }
        // Allocation goes on as before, and a collect after it is fine.
        let v: Vec<Vec<u8>> = (0..1000).map(|i| vec![1u8; 64 + i * 37]).collect();
        assert_eq!(v.iter().map(Vec::len).sum::<usize>(), 64 * 1000 + 37 * 999 * 1000 / 2);
        drop(v);
        collect();
        assert!(!tune(), "a second time finds them set and leaves them");
    }

    #[test]
    fn counters_do_not_share_a_cache_line() {
        assert_eq!(std::mem::align_of::<CachePadded<AtomicUsize>>(), 64);
        assert_eq!(std::mem::align_of::<CachePadded<AtomicU64>>(), 64);
        let addrs = [
            std::ptr::from_ref(&*LIVE) as usize,
            std::ptr::from_ref(&*PEAK) as usize,
            std::ptr::from_ref(&*MOST) as usize,
            std::ptr::from_ref(&*ALLOCATIONS) as usize,
            std::ptr::from_ref(&*LOGGED_ALLOCATIONS) as usize,
        ];
        for (i, &a) in addrs.iter().enumerate() {
            assert_eq!(a % 64, 0, "counter {i} must be 64-byte aligned");
            for &b in &addrs[i + 1..] {
                assert!(a.abs_diff(b) >= 64, "counters share a cache line: {a:#x} vs {b:#x}");
            }
        }
    }

    #[test]
    fn counts_follow_what_is_held() {
        // Other tests allocate and free meanwhile: only what only grows is
        // looked at.
        let block = std::hint::black_box(vec![0u8; 8 << 20]);
        assert!(PEAK.load(Relaxed) >= 8 << 20, "an 8 MB block is counted");
        drop(block);
        assert!(ALLOCATIONS.load(Relaxed) > 0);
    }

    #[test]
    fn the_process_counters_are_read() {
        if cfg!(any(windows, target_os = "linux")) {
            let p = process().expect("the process's memory");
            assert!(p.private > 0 && p.resident > 0, "{p:?}");
            let s1 = process_snapshot();
            assert!(s1.rss_bytes > 0 && s1.private_bytes > 0);
            let s2 = process_snapshot();
            assert!(s2.cpu_time_ns >= s1.cpu_time_ns);
        }
    }

    #[test]
    fn precise_sleep_completes_cleanly() {
        sleep_precise(Duration::ZERO);
        let t0 = std::time::Instant::now();
        sleep_precise(Duration::from_millis(2));
        assert!(t0.elapsed() >= Duration::from_millis(1));
    }
}
