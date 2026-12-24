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

#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(prio: c_int, tag: *const c_char, text: *const c_char) -> c_int;
}

const TAG: &[u8] = b"nikgob\0";
const SUBDIR: &str = "logs";
const FILE: &str = "nikgob.log";
const CRASH: &str = "crash.log";
/// Rotate `nikgob.log` -> `nikgob.log.1` at 5 MiB (keeping max ~10 MiB on disk).
const MAX_BYTES: u64 = 5 * 1024 * 1024;
/// Maximum pre-init lines buffered until `set_crash_log_dir` provides `data_dir`.
const EARLY_CAP: usize = 64;
const HEX_RUN: usize = 32;
const HEX_KEPT: usize = 6;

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
            self.written = 0;
        }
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
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let total_secs = dur.as_secs();
    let millis = dur.subsec_millis();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = y + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{hour:02}:{min:02}:{sec:02}.{millis:03}Z")
}

// ------------------------------------------------------------------ scrubbing

type Hit = (usize, usize, Cow<'static, str>);

fn rewrite<'a>(text: Cow<'a, str>, next: impl Fn(&str, usize) -> Option<Hit>) -> Cow<'a, str> {
    let mut out: Option<String> = None;
    let mut copied = 0;
    while let Some((start, end, with)) = next(&text, copied) {
        let o = out.get_or_insert_with(|| String::with_capacity(text.len()));
        o.push_str(&text[copied..start]);
        o.push_str(&with);
        copied = end;
    }
    match out {
        Some(mut o) => {
            o.push_str(&text[copied..]);
            Cow::Owned(o)
        }
        None => text,
    }
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

fn word_before(b: &[u8], at: usize) -> bool {
    at > 0 && is_word(b[at - 1])
}

fn word_at(b: &[u8], at: usize) -> bool {
    b.get(at).is_some_and(|c| is_word(*c))
}

fn eq_ascii_ci(slice: &[u8], pat: &[u8]) -> bool {
    slice.len() >= pat.len() && slice[..pat.len()].eq_ignore_ascii_case(pat)
}

fn is_secret_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b',' | b';' | b'&' | b')' | b']' | b'}' | b'>')
}

fn next_bearer(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let pat = b"bearer ";
    let mut i = from;
    while i + pat.len() < b.len() {
        if eq_ascii_ci(&b[i..], pat) && !word_before(b, i) {
            let mut start = i + pat.len();
            while start < b.len() && b[start] == b' ' {
                start += 1;
            }
            if b[start..].starts_with(b"<redacted>") {
                i = start + b"<redacted>".len();
                continue;
            }
            let end = b[start..].iter().position(|c| is_secret_delim(*c)).map_or(b.len(), |n| start + n);
            if end > start {
                return Some((start, end, Cow::Borrowed("<redacted>")));
            }
            i = end;
            continue;
        }
        i += 1;
    }
    None
}

fn next_cookie_or_key(text: &str, from: usize) -> Option<Hit> {
    const HEADERS: &[&[u8]] = &[
        b"set-cookie:",
        b"cookie:",
        b"x-log-key:",
        b"x-share-token:",
        b"authorization:",
        b"log_upload_key=",
        b"log_upload_key:",
    ];
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        let matched = HEADERS
            .iter()
            .find(|h| eq_ascii_ci(&b[i..], h) && !word_before(b, i) && (i == 0 || b[i - 1] != b'-'));
        if let Some(hdr) = matched {
            let mut start = i + hdr.len();
            while start < b.len() && matches!(b[start], b' ' | b'\t' | b'"' | b'\'') {
                start += 1;
            }
            let end = if hdr.ends_with(b"=") {
                b[start..].iter().position(|c| is_secret_delim(*c)).map_or(b.len(), |n| start + n)
            } else {
                b[start..].iter().position(|c| matches!(*c, b'\n' | b'\r')).map_or(b.len(), |n| start + n)
            };
            if end > start && &b[start..end] != b"<redacted>" {
                if hdr.eq_ignore_ascii_case(b"authorization:") && &b[start..end] == b"Bearer <redacted>" {
                    i = end;
                    continue;
                }
                return Some((start, end, Cow::Borrowed("<redacted>")));
            }
            i = end;
            continue;
        }
        i += 1;
    }
    None
}

fn next_ipv4(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let part = |c: u8| c.is_ascii_digit() || c == b'.';
    let mut i = from;
    while i < b.len() {
        if !part(b[i]) {
            i += 1;
            continue;
        }
        let run = b[i..].iter().position(|c| !part(*c)).map_or(b.len(), |n| i + n);
        let mut end = run;
        while end > i && b[end - 1] == b'.' {
            end -= 1;
        }
        let mut groups = 0;
        let mut ok = true;
        for g in b[i..end].split(|c| *c == b'.') {
            groups += 1;
            if g.is_empty() || g.len() > 3 || g.iter().fold(0u32, |n, d| n * 10 + u32::from(*d - b'0')) > 255 {
                ok = false;
                break;
            }
        }
        if ok && groups == 4 && !word_before(b, i) && !word_at(b, end) {
            return Some((i, end, Cow::Borrowed("<ip>")));
        }
        i = run;
    }
    None
}

fn next_email(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let name = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'%' | b'+' | b'-');
    let host = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-');
    let mut at = from;
    while let Some(n) = b[at..].iter().position(|c| *c == b'@') {
        let i = at + n;
        let mut start = i;
        while start > from && name(b[start - 1]) {
            start -= 1;
        }
        let mut end = i + 1;
        while end < b.len() && host(b[end]) {
            end += 1;
        }
        while end > i + 1 && !b[end - 1].is_ascii_alphanumeric() {
            end -= 1;
        }
        let domain = &b[i + 1..end];
        let tld = domain.rsplit(|c| *c == b'.').next().unwrap_or_default();
        if start < i && tld.len() >= 2 && tld.len() < domain.len() && tld.iter().all(u8::is_ascii_alphabetic) {
            return Some((start, end, Cow::Borrowed("<email>")));
        }
        at = i + 1;
    }
    None
}

fn next_hex(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        if !is_word(b[i]) {
            i += 1;
            continue;
        }
        let end = b[i..].iter().position(|c| !is_word(*c)).map_or(b.len(), |n| i + n);
        if end - i >= HEX_RUN && b[i..end].iter().all(u8::is_ascii_hexdigit) {
            return Some((i, end, Cow::Owned(format!("{}...", &text[i..i + HEX_KEPT]))));
        }
        i = end;
    }
    None
}

fn next_nikgob_secret(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let mut i = from;
    while i + 5 <= b.len() {
        if !word_before(b, i) {
            if b[i..].len() >= 24 && b[i..i + 4].eq_ignore_ascii_case(b"nkm1") {
                let mut end = i + 4;
                while end < b.len() && (b[end].is_ascii_alphabetic() || (b'2'..=b'7').contains(&b[end])) {
                    end += 1;
                }
                if end - i >= 24 && !word_at(b, end) {
                    return Some((i, end, Cow::Borrowed("nkm1<redacted>")));
                }
            } else if b[i..].len() >= 21 && b[i..i + 5].eq_ignore_ascii_case(b"nklg_") {
                let mut end = i + 5;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || matches!(b[end], b'_' | b'-')) {
                    end += 1;
                }
                if end - i >= 21 && !word_at(b, end) {
                    return Some((i, end, Cow::Borrowed("nklg_<redacted>")));
                }
            }
        }
        i += 1;
    }
    None
}

fn scrub_message(text: &str) -> String {
    let single_line: String = text
        .chars()
        .map(|c| match c {
            '\r' | '\n' => ' ',
            '\t' => '\t',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let mut out = Cow::Owned(single_line);
    out = rewrite(out, next_nikgob_secret);
    out = rewrite(out, next_bearer);
    out = rewrite(out, next_cookie_or_key);
    out = rewrite(out, next_ipv4);
    out = rewrite(out, next_email);
    out = rewrite(out, next_hex);
    out.into_owned()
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
                if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
                    let _ = writeln!(f, "{line}");
                }
            }
            prev(info);
        }));
    });
}
