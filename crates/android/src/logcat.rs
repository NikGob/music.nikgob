//! Zero-dependency `log::Log` bridge into Android's `liblog` (logcat),
//! plus a panic hook that writes fatal diagnostics to logcat and `crash.log`.

#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_int};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Once, OnceLock};

use log::{Level, LevelFilter, Log, Metadata, Record};

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

const TAG: &[u8] = b"nikgob\0";
static CRASH_LOG: OnceLock<PathBuf> = OnceLock::new();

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
        let msg = format!("{}: {}", record.target(), record.args());
        write_raw(prio, &msg);
    }

    fn flush(&self) {}
}

static LOGGER: LogcatLogger = LogcatLogger;
static INIT: Once = Once::new();

pub fn set_crash_log_dir(dir: &std::path::Path) {
    let _ = CRASH_LOG.set(dir.join("crash.log"));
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
            let line = format!("PANIC on thread '{name}' at {loc}: {payload}");
            write_raw(7, &line); // ANDROID_LOG_FATAL
            if let Some(path) = CRASH_LOG.get()
                && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path)
            {
                let _ = writeln!(f, "{line}");
            }
            prev(info);
        }));
    });
}
