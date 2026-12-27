//! Zero-dependency `log::Log` bridge into Android's `liblog` (logcat) and a
//! scrubbed rotating log file (`<data_dir>/logs/nikgob.log` + `nikgob.log.1`),
//! plus a panic hook that writes fatal diagnostics to logcat and `logs/crash.log`.

#![allow(unsafe_code)]

use std::borrow::Cow;
use std::ffi::{CString, c_char, c_int};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, OnceLock, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use log::{Level, LevelFilter, Log, Metadata, Record};
use nikgob_core::log_scrub::{ScrubOptions, scrub_line, utc_parts};

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

const TAG: &[u8] = b"nikgob\0";
const SUBDIR: &str = "logs";
const FILE: &str = "nikgob.log";
const CRASH: &str = "crash.log";
const CRASH_MAX_BYTES: u64 = 1024 * 1024;
/// Rotate `nikgob.log` -> `nikgob.log.1` at 5 MiB (keeping max ~10 MiB on disk).
const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Maximum pre-init lines buffered until `set_crash_log_dir` provides `data_dir`.
const EARLY_CAP: usize = 64;

static CRASH_LOG: OnceLock<PathBuf> = OnceLock::new();
static FILE_SINK: Mutex<LogSink> = Mutex::new(LogSink::Early(Vec::new()));

enum LogSink {
    Early(Vec<String>),
    Open(RotatingFile),
}

struct RotatingFile {
    path: PathBuf,
    file: File,
    written: u64,
}

impl RotatingFile {
    fn open(logs_dir: &Path) -> Option<Self> {
        std::fs::create_dir_all(logs_dir).ok()?;
        let path = logs_dir.join(FILE);
        let file = OpenOptions::new().create(true).append(true).open(&path).ok()?;
        let written = file.metadata().map_or(0, |m| m.len());
        let mut me = Self { path, file, written };
        if me.written >= MAX_BYTES {
            me.rotate();
        }
        Some(me)
    }

    fn rotate(&mut self) {
        let old = self.path.with_file_name(format!("{FILE}.1"));
        let _ = std::fs::remove_file(&old);
        let _ = std::fs::rename(&self.path, &old);
        if let Ok(f) = OpenOptions::new().create(true).append(true).open(&self.path) {
            self.file = f;
        }
        // Keep the old handle on failure and wait a full interval before retrying.
        self.written = 0;
    }

    fn write_line(&mut self, line: &str) {
        if self.written >= MAX_BYTES {
            self.rotate();
        }
        if self.file.write_all(line.as_bytes()).is_ok() && self.file.write_all(b"\n").is_ok() {
            self.written = self.written.saturating_add(line.len() as u64 + 1);
        }
    }

    fn flush(&mut self) {
        let _ = self.file.flush();
    }
}

fn format_utc_millis(now: SystemTime) -> String {
    let millis = now.duration_since(UNIX_EPOCH).unwrap_or_default().subsec_millis();
    let (y, m, d, hour, min, sec) = utc_parts(now);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

// ------------------------------------------------------------------ scrubbing

fn scrub_options() -> &'static ScrubOptions {
    static OPTS: OnceLock<ScrubOptions> = OnceLock::new();
    OPTS.get_or_init(|| ScrubOptions::log_file(None).with_single_line(true))
}

fn scrub_message(text: &str) -> String {
    scrub_line(text, scrub_options())
}

// ------------------------------------------------------------------ logger

struct LogcatLogger;

fn noisy_target(target: &str) -> bool {
    matches!(
        target.split("::").next().unwrap_or(""),
        "iroh" | "iroh_quinn" | "noq" | "mdns_sd" | "tracing" | "h2" | "hyper" | "hyper_util" | "rustls"
    )
}

fn write_raw(prio: c_int, msg: &str) {
    if let Ok(cmsg) = CString::new(msg.replace('\0', " ")) {
        // SAFETY: TAG is a static NUL-terminated ASCII string and `cmsg` is NUL-terminated.
        unsafe {
            __android_log_write(prio, TAG.as_ptr().cast(), cmsg.as_ptr());
        }
    }
}

fn append_file_line(line: String) {
    let mut sink = FILE_SINK.lock().unwrap_or_else(PoisonError::into_inner);
    match &mut *sink {
        LogSink::Early(buf) => {
            if buf.len() < EARLY_CAP {
                buf.push(line);
            }
        }
        LogSink::Open(file) => file.write_line(&line),
    }
}

impl Log for LogcatLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        let cap = if noisy_target(metadata.target()) { Level::Warn } else { Level::Info };
        metadata.level() <= cap
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let prio: c_int = match record.level() {
            Level::Error => 6, // ANDROID_LOG_ERROR
            Level::Warn => 5,  // ANDROID_LOG_WARN
            Level::Info => 4,  // ANDROID_LOG_INFO
            Level::Debug => 3, // ANDROID_LOG_DEBUG
            Level::Trace => 2, // ANDROID_LOG_VERBOSE
        };
        let raw_args = match record.args().as_str() {
            Some(s) => Cow::Borrowed(s),
            None => Cow::Owned(record.args().to_string()),
        };
        let clean = scrub_message(&raw_args);
        let logcat_msg = format!("{}: {clean}", record.target());
        write_raw(prio, &logcat_msg);

        let ts = format_utc_millis(SystemTime::now());
        let file_line = format!("[{ts} {} {}] {clean}", record.level(), record.target());
        append_file_line(file_line);
    }

    fn flush(&self) {
        let mut sink = FILE_SINK.lock().unwrap_or_else(PoisonError::into_inner);
        if let LogSink::Open(file) = &mut *sink {
            file.flush();
        }
    }
}

static LOGGER: LogcatLogger = LogcatLogger;
static INIT: Once = Once::new();

/// Configures `<data_dir>/logs/nikgob.log` (5 MiB rotation to `nikgob.log.1`)
/// and `<data_dir>/logs/crash.log` for Android diagnostic logging.
pub fn set_crash_log_dir(data_dir: &Path) {
    let logs_dir = data_dir.join(SUBDIR);
    let _ = std::fs::create_dir_all(&logs_dir);
    let _ = CRASH_LOG.set(logs_dir.join(CRASH));

    let opened_now = {
        let mut sink = FILE_SINK.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *sink {
            LogSink::Open(_) => false,
            LogSink::Early(early) => {
                if let Some(mut rotating) = RotatingFile::open(&logs_dir) {
                    for line in early.drain(..) {
                        rotating.write_line(&line);
                    }
                    rotating.flush();
                    *sink = LogSink::Open(rotating);
                    true
                } else {
                    false
                }
            }
        }
    };
    if opened_now {
        log::info!("music.nikgob {} android file logging started", env!("CARGO_PKG_VERSION"));
    }
}

pub fn init() {
    INIT.call_once(|| {
        if log::set_logger(&LOGGER).is_ok() {
            log::set_max_level(LevelFilter::Info);
        }
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let name = thread.name().unwrap_or("unnamed");
            let loc = info
                .location()
                .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
                .unwrap_or_else(|| "unknown".into());
            let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
                (*s).to_owned()
            } else if let Some(s) = info.payload().downcast_ref::<String>() {
                s.clone()
            } else {
                "non-string panic payload".into()
            };
            let ts = format_utc_millis(SystemTime::now());
            let raw_line = format!("[{ts} PANIC] thread '{name}' at {loc}: {payload}");
            let line = scrub_message(&raw_line);
            write_raw(7, &line); // ANDROID_LOG_FATAL
            if let Some(path) = CRASH_LOG.get() {
                if let Some(parent) = path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if std::fs::metadata(path).is_ok_and(|meta| meta.len() >= CRASH_MAX_BYTES) {
                    let rotated = path.with_file_name(format!("{CRASH}.1"));
                    let _ = std::fs::remove_file(&rotated);
                    let _ = std::fs::rename(path, rotated);
                }
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
            prev(info);
        }));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_message_redacts_mesh_invite_and_join_tickets() {
        let invite = "nkm1abcdefghijklmnopqrstuvwxyz234567";
        let join = "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4";
        let key = "nklg_0123456789abcdef_secret";
        let clean = scrub_message(&format!("pair?t={invite} join={join} key={key}"));
        assert_eq!(clean, "pair?t=nkm1<redacted> join=nkj1<redacted> key=nklg_<redacted>");
        assert_eq!(scrub_message(&clean), clean);
        assert_eq!(
            scrub_message(&format!("url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{invite} from 2001:db8::42\nnext")),
            "url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23nkm1<redacted> from <ip> next"
        );
        assert_eq!(scrub_message("mesh: pairing code 042917"), "mesh: pairing code <redacted>");
    }
}
