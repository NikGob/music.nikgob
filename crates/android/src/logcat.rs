//! Zero-dependency `log::Log` bridge into Android's `liblog` (logcat).

#![allow(unsafe_code)]

use std::ffi::{CString, c_char, c_int};

use log::{Level, LevelFilter, Log, Metadata, Record};

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

const TAG: &[u8] = b"nikgob\0";

struct LogcatLogger;

impl Log for LogcatLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= Level::Info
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
        if let Ok(cmsg) = CString::new(msg.replace('\0', " ")) {
            // SAFETY: TAG is a static NUL-terminated ASCII string and `cmsg` is NUL-terminated.
            unsafe {
                __android_log_write(prio, TAG.as_ptr().cast(), cmsg.as_ptr());
            }
        }
    }

    fn flush(&self) {}
}

static LOGGER: LogcatLogger = LogcatLogger;

pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(LevelFilter::Info);
    }
}
