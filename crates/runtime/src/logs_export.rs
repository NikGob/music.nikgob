//! Diagnostic log collection, defense-in-depth secret scrubbing, local file
//! export, and secure short-link upload (`POST {share_api_base}/api/logs/upload`).

use std::borrow::Cow;
use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::write::GzEncoder;
use nikgob_core::i18n::Locale;
use nikgob_core::settings::Settings;
use nikgob_view::{LogExportStatus, MeshKind};
use serde::Deserialize;

use crate::{Later, Worker};

/// Strict maximum UTF-8 byte size for exported and uploaded diagnostic logs (10 MiB).
pub const MAX_EXPORT_BYTES: usize = 10 * 1024 * 1024;
/// Maximum tail bytes included from `crash.log` (512 KiB).
const MAX_CRASH_BYTES: usize = 512 * 1024;
/// HTTP timeout for `POST /api/logs/upload`.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(45);
/// Inserted immediately under `--- nikgob.log ---` when older lines were trimmed.
const TRUNCATION_NOTICE: &str = "... [truncated older logs to fit 10 MB limit] ...\n";
/// Placeholder under `--- nikgob.log ---` when no log files exist yet.
const NO_LOG_ENTRIES: &str = "(no log entries)\n";
/// Maximum unbroken non-whitespace token length allowed in exported logs
/// (stays well under the server's 8192-char anti-smuggling check).
const MAX_TOKEN_BYTES: usize = 4096;
/// Contiguous hex digit run length treated as an opaque identifier/token.
const HEX_RUN: usize = 32;
/// Leading hex digits kept when shortening a long hex identifier.
const HEX_KEPT: usize = 6;
/// Maximum raw bytes read from the tail of a single log file before scrubbing.
const MAX_RAW_READ_BYTES: usize = MAX_EXPORT_BYTES + 2 * 1024 * 1024;

/// Resolves the share/logs API base URL (`NIKGOB_SHARE_API` override or
/// [`crate::streams::DEFAULT_SHARE_API`]).
pub(crate) fn logs_api_base() -> String {
    std::env::var("NIKGOB_SHARE_API")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
        .unwrap_or_else(|| crate::streams::DEFAULT_SHARE_API.to_owned())
}

/// Converts `now` to `(year, month, day, hour, minute, second)` in UTC.
fn utc_parts(now: SystemTime) -> (i64, u64, u64, u64, u64, u64) {
    let total_secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    // Howard Hinnant civil-from-days algorithm (exact for all Gregorian dates).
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
    (y, m, d, hour, min, sec)
}

/// Formats `now` as `YYYY-MM-DDTHH:MM:SSZ`.
pub(crate) fn format_utc_iso(now: SystemTime) -> String {
    let (y, m, d, h, min, s) = utc_parts(now);
    format!("{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}Z")
}

/// Formats `now` as `YYYYMMDD-HHMMSS` for local export filenames.
pub(crate) fn format_utc_compact(now: SystemTime) -> String {
    let (y, m, d, h, min, s) = utc_parts(now);
    format!("{y:04}{m:02}{d:02}-{h:02}{min:02}{s:02}")
}

/// Assembled diagnostic log ready for upload or local save.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CollectedLog {
    pub(crate) text: String,
    pub(crate) bytes: u64,
    pub(crate) truncated: bool,
}

/// Collects `crash.log` (up to 512 KiB tail) and `nikgob.log.1` + `nikgob.log`,
/// scrubs secrets and personal identifiers, and keeps the newest tail on clean
/// UTF-8 line boundaries so total output is strictly `<= max_bytes`.
pub(crate) fn collect_diagnostic_log(
    log_dir: Option<&Path>,
    device_type: &str,
    device_name: &str,
    upload_key: Option<&str>,
    now: SystemTime,
    max_bytes: usize,
) -> CollectedLog {
    let dev_type = if device_type == "mobile" { "mobile" } else { "desktop" };
    let clean_device: String = scrub_diagnostic_text(device_name, upload_key)
        .replace(['\r', '\n', '\t'], " ")
        .trim()
        .chars()
        .take(80)
        .collect();
    let clean_device = if clean_device.is_empty() {
        std::env::consts::OS.to_owned()
    } else {
        clean_device
    };

    let mut out = format!(
        "=== music.nikgob diagnostic log ===\n\
         app_version: {}\n\
         device_type: {dev_type}\n\
         platform: {} ({})\n\
         device_name: {clean_device}\n\
         exported_at: {}\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        format_utc_iso(now),
    );

    let mut truncated = false;

    if let Some(dir) = log_dir {
        let crash_raw = read_crash_logs(dir);
        if !crash_raw.trim().is_empty() {
            let scrubbed_crash = scrub_diagnostic_text(&crash_raw, upload_key);
            if !scrubbed_crash.trim().is_empty() {
                let crash_header = "\n--- crash.log ---\n";
                let crash_cap = MAX_CRASH_BYTES.min(max_bytes / 4);
                let budget = max_bytes
                    .saturating_sub(out.len())
                    .saturating_sub(crash_header.len())
                    .saturating_sub(64)
                    .min(crash_cap);
                if budget > 0 {
                    let (tail, was_cut) = tail_lines_within(&scrubbed_crash, budget);
                    truncated |= was_cut;
                    out.push_str(crash_header);
                    out.push_str(tail);
                    if !out.ends_with('\n') && out.len() < max_bytes {
                        out.push('\n');
                    }
                }
            }
        }
    }

    let main_header = "\n--- nikgob.log ---\n";
    out.push_str(main_header);

    let (combined_raw, raw_trimmed) = match log_dir {
        Some(dir) => read_main_logs(dir),
        None => (String::new(), false),
    };
    let scrubbed_main = if combined_raw.is_empty() {
        String::new()
    } else {
        scrub_diagnostic_text(&combined_raw, upload_key)
    };

    let remaining = max_bytes.saturating_sub(out.len());
    if scrubbed_main.trim().is_empty() {
        if remaining >= NO_LOG_ENTRIES.len() {
            out.push_str(NO_LOG_ENTRIES);
        }
    } else {
        let needs_nl = !scrubbed_main.ends_with('\n');
        let full_len = scrubbed_main.len() + usize::from(needs_nl);
        if !raw_trimmed && full_len <= remaining {
            out.push_str(&scrubbed_main);
            if needs_nl {
                out.push('\n');
            }
        } else {
            truncated = true;
            if remaining > TRUNCATION_NOTICE.len() {
                out.push_str(TRUNCATION_NOTICE);
                let tail_budget = max_bytes.saturating_sub(out.len());
                let (tail, _) = tail_lines_within(&scrubbed_main, tail_budget);
                out.push_str(tail);
                if !out.ends_with('\n') && out.len() < max_bytes {
                    out.push('\n');
                }
            } else {
                let (tail, _) = tail_lines_within(&scrubbed_main, remaining);
                out.push_str(tail);
            }
        }
    }

    if out.len() > max_bytes {
        let mut end = max_bytes;
        while end > 0 && !out.is_char_boundary(end) {
            end -= 1;
        }
        out.truncate(end);
        truncated = true;
    }

    let bytes = out.len() as u64;
    CollectedLog { text: out, bytes, truncated }
}

/// Reads `<log_dir>/crash.log` and, if distinct, legacy `<data_dir>/crash.log`.
fn read_crash_logs(log_dir: &Path) -> String {
    let mut paths = vec![log_dir.join("crash.log")];
    if log_dir.file_name().and_then(|s| s.to_str()) == Some("logs")
        && let Some(parent) = log_dir.parent()
    {
        let legacy = parent.join("crash.log");
        if legacy != paths[0] {
            paths.push(legacy);
        }
    }
    let mut out = String::new();
    for path in paths {
        if let Some((text, _)) = read_file_tail_utf8(&path, MAX_CRASH_BYTES * 2) {
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&text);
        }
    }
    out
}

/// Reads `nikgob.log.1` (older) followed by `nikgob.log` (newer), returning
/// `(combined_text, any_file_tail_truncated_on_read)`.
fn read_main_logs(log_dir: &Path) -> (String, bool) {
    let mut out = String::new();
    let mut trimmed = false;
    for name in ["nikgob.log.1", "nikgob.log"] {
        if let Some((text, cut)) = read_file_tail_utf8(&log_dir.join(name), MAX_RAW_READ_BYTES) {
            trimmed |= cut;
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&text);
        }
    }
    (out, trimmed)
}

fn read_file_tail_utf8(path: &Path, max_raw: usize) -> Option<(String, bool)> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let mut trimmed = false;
    let mut buf = Vec::new();
    if len > max_raw as u64 {
        let start = len - max_raw as u64;
        if file.seek(SeekFrom::Start(start)).is_ok() {
            trimmed = true;
        }
    }
    file.read_to_end(&mut buf).ok()?;
    let mut text = String::from_utf8_lossy(&buf).into_owned();
    if trimmed && let Some(nl) = text.find('\n') {
        text.drain(..=nl);
    }
    Some((text, trimmed))
}

/// Returns the newest tail of `text` fitting within `max_bytes`, aligned to a
/// UTF-8 line boundary whenever possible.
pub(crate) fn tail_lines_within(text: &str, max_bytes: usize) -> (&str, bool) {
    if text.len() <= max_bytes {
        return (text, false);
    }
    if max_bytes == 0 {
        return ("", true);
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    if start > 0 && text.as_bytes()[start - 1] != b'\n'
        && let Some(rel_nl) = text[start..].find('\n')
    {
        let after_nl = start + rel_nl + 1;
        if after_nl < text.len() {
            return (&text[after_nl..], true);
        }
    }
    (&text[start..], true)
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

/// Defense-in-depth scrubbing and server-compatibility sanitization for diagnostic logs.
pub(crate) fn scrub_diagnostic_text(raw: &str, upload_key: Option<&str>) -> String {
    // 1. Strip ANSI CSI escape sequences and forbidden control characters (0x00, < 0x20 except \t/\n/\r, 0x7F).
    let mut clean = strip_ansi_and_control(raw);

    // 2. Redact the user's own upload key if it ever appeared anywhere in the logs.
    if let Some(key) = upload_key.map(str::trim).filter(|k| k.len() >= 4)
        && clean.contains(key)
    {
        clean = clean.replace(key, "<redacted>");
    }

    // 3. Scrub headers, Bearer tokens, cookies, Mesh tickets, upload keys, and key=value secrets.
    let mut out = Cow::Owned(clean);
    out = rewrite(out, next_nikgob_secret);
    out = rewrite(out, next_bearer);
    out = rewrite(out, next_header_secret);
    out = rewrite(out, next_kv_secret);

    // 4. Scrub user directory paths, IPs, emails, and long hex tokens.
    out = rewrite(out, next_user_dir);
    out = rewrite(out, next_ipv4);
    out = rewrite(out, next_ipv6);
    out = rewrite(out, next_email);
    out = rewrite(out, next_hex);

    // 5. Neutralize HTML/SVG/data-URI snippets that upstream error responses might have logged.
    out = rewrite(out, next_forbidden_markup);

    // 6. Cap overly long unbroken tokens so logs never trigger anti-smuggling rejection.
    cap_long_tokens(&out)
}

fn strip_ansi_and_control(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1B && bytes.get(i + 1) == Some(&b'[') {
            // Skip ANSI CSI sequence: ESC '[' [0-9;?]* [ -/]* [@-~]
            i += 2;
            while i < bytes.len() && !(0x40..=0x7E).contains(&bytes[i]) {
                i += 1;
            }
            if i < bytes.len() {
                i += 1;
            }
            continue;
        }
        if b == b'\r' {
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 2;
            } else {
                i += 1;
            }
            out.push('\n');
            continue;
        }
        if b == b'\n' || b == b'\t' {
            out.push(b as char);
            i += 1;
            continue;
        }
        if b < 0x20 || b == 0x7F {
            i += 1;
            continue;
        }
        // Valid UTF-8 scalar from `&raw[i..]`.
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn eq_ascii_ci(slice: &[u8], pat: &[u8]) -> bool {
    slice.len() >= pat.len() && slice[..pat.len()].eq_ignore_ascii_case(pat)
}

fn is_secret_delim(b: u8) -> bool {
    b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b',' | b';' | b'&' | b')' | b']' | b'}' | b'>')
}

/// Redacts `Bearer <token>` (case-insensitive).
fn next_bearer(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let pat = b"bearer ";
    let mut i = from;
    while i + pat.len() < b.len() {
        if eq_ascii_ci(&b[i..], pat) && !word_before(b, i) {
            let mut val_start = i + pat.len();
            while val_start < b.len() && b[val_start] == b' ' {
                val_start += 1;
            }
            if b[val_start..].starts_with(b"<redacted>") {
                i = val_start + b"<redacted>".len();
                continue;
            }
            let val_end = b[val_start..]
                .iter()
                .position(|c| is_secret_delim(*c))
                .map_or(b.len(), |n| val_start + n);
            if val_end > val_start {
                return Some((val_start, val_end, Cow::Borrowed("<redacted>")));
            }
            i = val_end;
            continue;
        }
        i += 1;
    }
    None
}

/// Redacts `Cookie: ...`, `Set-Cookie: ...`, `X-Log-Key: ...`, `X-Share-Token: ...`,
/// and non-Bearer `Authorization: ...` header values to end of line.
fn next_header_secret(text: &str, from: usize) -> Option<Hit> {
    const HEADERS: &[&[u8]] = &[
        b"set-cookie:",
        b"cookie:",
        b"x-log-key:",
        b"x-share-token:",
        b"authorization:",
    ];
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        let matched = HEADERS
            .iter()
            .find(|h| eq_ascii_ci(&b[i..], h) && !word_before(b, i) && (i == 0 || b[i - 1] != b'-'));
        if let Some(hdr) = matched {
            let mut val_start = i + hdr.len();
            while val_start < b.len() && matches!(b[val_start], b' ' | b'\t') {
                val_start += 1;
            }
            let val_end = b[val_start..]
                .iter()
                .position(|c| matches!(*c, b'\n' | b'\r'))
                .map_or(b.len(), |n| val_start + n);
            if val_end > val_start && &b[val_start..val_end] != b"<redacted>" {
                // Keep `Bearer <redacted>` readable if already handled by `next_bearer`.
                if hdr.eq_ignore_ascii_case(b"authorization:")
                    && &b[val_start..val_end] == b"Bearer <redacted>"
                {
                    i = val_end;
                    continue;
                }
                return Some((val_start, val_end, Cow::Borrowed("<redacted>")));
            }
            i = val_end;
            continue;
        }
        i += 1;
    }
    None
}

/// Redacts Mesh invite tickets (`nkm1<base32>`) and log upload keys (`nklg_<token>`).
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

/// Redacts `token=...`, `api_key=...`, `password=...`, `secret=...`, etc.
fn next_kv_secret(text: &str, from: usize) -> Option<Hit> {
    const KEYS: &[&[u8]] = &[
        b"access_token=",
        b"refresh_token=",
        b"oauth_token=",
        b"log_upload_key=",
        b"client_secret=",
        b"api_key=",
        b"apikey=",
        b"password=",
        b"secret=",
        b"token=",
    ];
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        let matched = KEYS
            .iter()
            .find(|k| eq_ascii_ci(&b[i..], k) && !word_before(b, i));
        if let Some(key) = matched {
            let mut val_start = i + key.len();
            if b.get(val_start).is_some_and(|c| matches!(*c, b'"' | b'\'')) {
                val_start += 1;
            }
            if b[val_start..].starts_with(b"<redacted>") {
                i = val_start + b"<redacted>".len();
                continue;
            }
            let val_end = b[val_start..]
                .iter()
                .position(|c| is_secret_delim(*c))
                .map_or(b.len(), |n| val_start + n);
            if val_end > val_start {
                return Some((val_start, val_end, Cow::Borrowed("<redacted>")));
            }
            i = val_end;
            continue;
        }
        i += 1;
    }
    None
}

const SPACED_NAME: usize = 40;

fn ends_name(c: u8) -> bool {
    matches!(c, b'\\' | b'/' | b'"' | b'\'' | b':' | b'<' | b'>' | b'|' | b'*' | b'?')
        || c.is_ascii_whitespace()
        || c.is_ascii_control()
}

/// Replaces `<user>` in `\Users\<user>`, `\\Users\\<user>`, `/Users/<user>`, and `/home/<user>` with `~`.
fn next_user_dir(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        if !matches!(b[i], b'\\' | b'/') {
            i += 1;
            continue;
        }
        let rest = &b[i + 1..];
        let after = if rest.len() >= 5 && rest[..5].eq_ignore_ascii_case(b"users") {
            i + 6
        } else if rest.len() >= 4 && rest[..4].eq_ignore_ascii_case(b"home") {
            i + 5
        } else {
            i += 1;
            continue;
        };
        let start = match &b[after..] {
            [b'\\', b'\\', ..] => after + 2,
            [b'\\' | b'/', ..] => after + 1,
            _ => {
                i += 1;
                continue;
            }
        };
        let mut end = b[start..].iter().position(|c| ends_name(*c)).map_or(b.len(), |n| start + n);
        if b.get(end) == Some(&b' ') {
            let tail = &b[end..(end + SPACED_NAME).min(b.len())];
            if let Some(n) = tail.iter().position(|c| *c != b' ' && ends_name(*c))
                && matches!(tail[n], b'\\' | b'/')
                && n > 0
                && tail[n - 1] != b' '
                && tail[..n].iter().filter(|c| **c == b' ').count() <= 2
            {
                end += n;
            }
        }
        if end > start && &b[start..end] != b"~" {
            return Some((start, end, Cow::Borrowed("~")));
        }
        i = after;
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
        if is_ipv4(&b[i..end]) && !word_before(b, i) && !word_at(b, end) {
            return Some((i, end, Cow::Borrowed("<ip>")));
        }
        i = run;
    }
    None
}

fn is_ipv4(s: &[u8]) -> bool {
    let mut groups = 0;
    for g in s.split(|c| *c == b'.') {
        groups += 1;
        if g.is_empty() || g.len() > 3 || g.iter().fold(0u32, |n, d| n * 10 + u32::from(*d - b'0')) > 255 {
            return false;
        }
    }
    groups == 4
}

fn next_ipv6(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let part = |c: u8| c.is_ascii_hexdigit() || c == b':';
    let mut i = from;
    while i < b.len() {
        if !part(b[i]) {
            i += 1;
            continue;
        }
        let run = b[i..].iter().position(|c| !part(*c)).map_or(b.len(), |n| i + n);
        let (mut start, mut end) = (i, run);
        if end - start >= 2 && b[start] == b':' && b[start + 1] != b':' {
            start += 1;
        }
        if end - start >= 2 && b[end - 1] == b':' && b[end - 2] != b':' {
            end -= 1;
        }
        if is_ipv6(&b[start..end]) && !word_before(b, start) && !word_at(b, end) {
            return Some((start, end, Cow::Borrowed("<ip>")));
        }
        i = run;
    }
    None
}

fn is_ipv6(s: &[u8]) -> bool {
    let (mut groups, mut digit) = (0, false);
    for g in s.split(|c| *c == b':') {
        if g.len() > 4 {
            return false;
        }
        if !g.is_empty() {
            groups += 1;
            digit |= g.iter().any(u8::is_ascii_digit);
        }
    }
    let colons = s.iter().filter(|c| **c == b':').count();
    let double = s.windows(2).any(|w| w == b"::");
    digit && ((colons >= 4 && groups >= 3) || (double && groups >= 2))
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

fn next_forbidden_markup(text: &str, from: usize) -> Option<Hit> {
    const PATTERNS: &[(&[u8], &str)] = &[
        (b"<!doctype", "[html-doctype]"),
        (b"<html", "[html-tag]"),
        (b"<script", "[script-tag]"),
        (b"<svg", "[svg-tag]"),
        (b"data:image/", "[data-image]/"),
        (b"data:video/", "[data-video]/"),
        (b"data:audio/", "[data-audio]/"),
        (b"data:application/", "[data-app]/"),
    ];
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        if matches!(b[i], b'<' | b'd' | b'D') {
            for &(pat, repl) in PATTERNS {
                if eq_ascii_ci(&b[i..], pat) {
                    return Some((i, i + pat.len(), Cow::Borrowed(repl)));
                }
            }
        }
        i += 1;
    }
    None
}

fn is_base64_blob_token(bytes: &[u8]) -> bool {
    bytes.len() >= 120
        && bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(*b, b'+' | b'/' | b'=' | b'_' | b'-'))
        && bytes.iter().any(u8::is_ascii_alphanumeric)
}

fn cap_long_tokens(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut needs_cap = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        let end = bytes[i..]
            .iter()
            .position(|c| c.is_ascii_whitespace())
            .map_or(bytes.len(), |n| i + n);
        let tok = &bytes[i..end];
        if tok.len() > MAX_TOKEN_BYTES || is_base64_blob_token(tok) {
            needs_cap = true;
            break;
        }
        i = end;
    }
    if !needs_cap {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_whitespace() {
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let end = bytes[i..]
            .iter()
            .position(|c| c.is_ascii_whitespace())
            .map_or(bytes.len(), |n| i + n);
        let tok = &bytes[i..end];
        if tok.len() <= MAX_TOKEN_BYTES && !is_base64_blob_token(tok) {
            out.push_str(&text[i..end]);
        } else {
            let keep = if is_base64_blob_token(tok) { 48 } else { 256 };
            let mut cut = (i + keep).min(end);
            while cut > i && !text.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&text[i..cut]);
            out.push_str("...<truncated-token>");
        }
        i = end;
    }
    out
}

// ------------------------------------------------------------------ HTTP upload

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UploadSuccess {
    pub(crate) slug: String,
    pub(crate) url: String,
    pub(crate) bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UploadError {
    Unauthorized,
    TooLarge,
    RateLimited,
    Disabled,
    BadPayload,
    Upstream,
    Network,
}

impl UploadError {
    pub(crate) fn message_in(&self, loc: Locale) -> &'static str {
        match (self, loc) {
            (Self::Unauthorized, Locale::Ru) => "Неверный ключ загрузки",
            (Self::Unauthorized, _) => "Invalid upload key",
            (Self::TooLarge, Locale::Ru) => "Лог превышает лимит 10 МБ",
            (Self::TooLarge, _) => "Log exceeds the 10 MB limit",
            (Self::RateLimited, Locale::Ru) => "Слишком много отправок — попробуйте позже",
            (Self::RateLimited, _) => "Too many uploads — please try again later",
            (Self::Disabled, Locale::Ru) => "Загрузка логов отключена на сервере",
            (Self::Disabled, _) => "Log upload is disabled on the server",
            (Self::BadPayload, Locale::Ru) => "Сервер отклонил формат лога",
            (Self::BadPayload, _) => "Server rejected the log payload",
            (Self::Upstream, Locale::Ru) => "Сервер хранения логов временно недоступен",
            (Self::Upstream, _) => "Log storage server is temporarily unavailable",
            (Self::Network, Locale::Ru) => "Не удалось подключиться к серверу загрузки логов",
            (Self::Network, _) => "Could not reach the log upload server",
        }
    }
}

#[derive(Deserialize)]
struct UploadApiResponse {
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    bytes: Option<u64>,
}

fn gzip_bytes(input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut enc = GzEncoder::new(Vec::new(), Compression::default());
    enc.write_all(input)?;
    enc.finish()
}

/// Uploads a scrubbed UTF-8 diagnostic log payload to `{api_base}/api/logs/upload`.
/// Compresses with gzip (`Content-Encoding: gzip`) whenever the compressed payload
/// fits within [`MAX_EXPORT_BYTES`].
pub(crate) async fn upload_log_payload(
    client: &reqwest::Client,
    api_base: &str,
    upload_key: &str,
    payload: &str,
) -> Result<UploadSuccess, UploadError> {
    let url = format!("{}/api/logs/upload", api_base.trim_end_matches('/'));
    let raw = payload.as_bytes();
    let (body, gzipped) = match gzip_bytes(raw) {
        Ok(gz) if gz.len() <= MAX_EXPORT_BYTES => (gz, true),
        _ => (raw.to_vec(), false),
    };

    let mut req = client
        .post(&url)
        .header("X-Log-Key", upload_key)
        .header("Content-Type", "text/plain; charset=utf-8");
    if gzipped {
        req = req.header("Content-Encoding", "gzip");
    }

    let resp = req.body(body).send().await.map_err(|e| {
        log::warn!("logs_export: upload request failed: {e}");
        UploadError::Network
    })?;

    let status = resp.status();
    match status.as_u16() {
        200 | 201 => {
            let parsed: UploadApiResponse = resp.json().await.map_err(|e| {
                log::warn!("logs_export: invalid upload response JSON: {e}");
                UploadError::Upstream
            })?;
            let short_url = parsed
                .url
                .map(|s| s.trim().to_owned())
                .filter(|s| s.starts_with("https://") || s.starts_with("http://"))
                .ok_or(UploadError::Upstream)?;
            let slug = parsed.slug.unwrap_or_default();
            let bytes = parsed.bytes.unwrap_or(raw.len() as u64);
            Ok(UploadSuccess { slug, url: short_url, bytes })
        }
        401 | 403 => Err(UploadError::Unauthorized),
        413 => Err(UploadError::TooLarge),
        429 => Err(UploadError::RateLimited),
        503 => Err(UploadError::Disabled),
        400 | 415 => Err(UploadError::BadPayload),
        _ => {
            log::warn!("logs_export: server returned HTTP {}", status.as_u16());
            Err(UploadError::Upstream)
        }
    }
}

fn write_log_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp_name = path.file_name().unwrap_or_default().to_os_string();
    tmp_name.push(format!(".{}.tmp", std::process::id()));
    let tmp = path.with_file_name(tmp_name);
    let write_res = std::fs::write(&tmp, text.as_bytes()).and_then(|()| std::fs::rename(&tmp, path));
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
        std::fs::write(path, text.as_bytes())?;
    }
    Ok(())
}

// ------------------------------------------------------------------ Worker integration

impl Worker {
    /// Resolves the directory containing `nikgob.log`, `nikgob.log.1`, and `crash.log`.
    pub(crate) fn resolved_log_dir(&self) -> Option<PathBuf> {
        if let Some(dir) = &self.log_dir {
            return Some(dir.clone());
        }
        if let Some(parent) = self.settings_path.as_ref().and_then(|p| p.parent()) {
            return Some(parent.join("logs"));
        }
        if let Some(parent) = self.prefs_path.as_ref().and_then(|p| p.parent()) {
            return Some(parent.join("logs"));
        }
        Some(self.res.path(".musiclib").join("logs"))
    }

    fn saved_log_upload_key(&self) -> Option<String> {
        let path = self.settings_path.as_deref()?;
        let settings = Settings::load(path).ok()?;
        let key = settings.diagnostics.log_upload_key.trim();
        (!key.is_empty()).then(|| key.to_owned())
    }

    /// Populates `state.log_export.has_key` and `state.log_export.log_dir` on startup.
    pub(crate) fn logs_export_load(&mut self) {
        let has_key = self.saved_log_upload_key().is_some();
        let log_dir = self.resolved_log_dir();
        self.publish(|s| {
            s.log_export.has_key = has_key;
            s.log_export.log_dir = log_dir;
        });
    }

    /// Saves or clears `[diagnostics].log_upload_key` in `settings.toml`.
    pub(crate) fn set_log_upload_key(&mut self, raw_key: String) {
        let loc = self.locale();
        let err = nikgob_core::i18n::errors_in(loc);
        let Some(path) = self.settings_path.clone() else {
            self.toast_err(err.no_settings_path, None);
            return;
        };
        let mut settings = match Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                // Never log raw TOML parse snippets — they may include a malformed secret line.
                let kind = match e {
                    nikgob_core::settings::SettingsError::Io { .. } => "I/O error",
                    nikgob_core::settings::SettingsError::Parse { .. } => "TOML parse error",
                    nikgob_core::settings::SettingsError::Serialize(_) => "TOML serialize error",
                    nikgob_core::settings::SettingsError::NoConfigDir => "missing config directory",
                };
                log::error!("logs_export: loading settings failed ({kind})");
                self.toast_err(err.settings_unreadable, None);
                return;
            }
        };
        let trimmed = raw_key.trim().to_owned();
        let configured = !trimmed.is_empty();
        settings.diagnostics.log_upload_key = trimmed;
        if let Err(e) = settings.save(&path) {
            log::error!("logs_export: saving settings: {e}");
            self.toast_failed_save_prefs();
            return;
        }
        self.publish(|s| {
            s.log_export.has_key = configured;
            if matches!(s.log_export.status, LogExportStatus::Error(_)) {
                s.log_export.status = LogExportStatus::Idle;
            }
        });
        if configured {
            let msg = match loc {
                Locale::Ru => "Ключ загрузки сохранён",
                _ => "Upload key saved",
            };
            self.toast_ok(msg, None);
        } else {
            let msg = match loc {
                Locale::Ru => "Ключ удалён",
                _ => "Upload key removed",
            };
            self.toast_info(msg, None);
        }
    }

    fn device_meta_for_logs(&self) -> (&'static str, String) {
        let loc = self.locale();
        let mesh = self.state.read().mesh.clone();
        let device_type = if mesh.this.kind == MeshKind::Phone || cfg!(target_os = "android") {
            "mobile"
        } else {
            "desktop"
        };
        let device_name = crate::tv_pair::device_label(&mesh, loc);
        (device_type, device_name)
    }

    /// Collects scrubbed logs and uploads them to `{share_api_base}/api/logs/upload` off-thread.
    pub(crate) fn export_logs_upload(&mut self) {
        if matches!(self.state.read().log_export.status, LogExportStatus::Working) {
            return;
        }
        let loc = self.locale();
        let Some(upload_key) = self.saved_log_upload_key() else {
            let msg = match loc {
                Locale::Ru => "Сначала введите ключ загрузки",
                _ => "Enter an upload key first",
            };
            self.publish(|s| {
                s.log_export.has_key = false;
                s.log_export.status = LogExportStatus::Error(msg.to_owned());
            });
            self.toast_err(msg, None);
            return;
        };

        self.publish(|s| {
            s.log_export.has_key = true;
            s.log_export.status = LogExportStatus::Working;
        });

        let log_dir = self.resolved_log_dir();
        let (device_type, device_name) = self.device_meta_for_logs();
        let api_base = logs_api_base();
        let later = self.later_tx.clone();

        self.streaming.rt.spawn(async move {
            let key_for_scrub = upload_key.clone();
            let collected = tokio::task::spawn_blocking(move || {
                collect_diagnostic_log(
                    log_dir.as_deref(),
                    device_type,
                    &device_name,
                    Some(&key_for_scrub),
                    SystemTime::now(),
                    MAX_EXPORT_BYTES,
                )
            })
            .await;

            let collected = match collected {
                Ok(c) => c,
                Err(e) => {
                    log::warn!("logs_export: collector task failed: {e}");
                    let _ = later.send(Later::new("logs export fail", move |w| {
                        let msg = match w.locale() {
                            Locale::Ru => "Не удалось собрать файл логов",
                            _ => "Failed to collect diagnostic logs",
                        };
                        w.publish(|s| s.log_export.status = LogExportStatus::Error(msg.to_owned()));
                        w.toast_err(msg, None);
                    }));
                    return;
                }
            };

            let client = match reqwest::Client::builder().timeout(UPLOAD_TIMEOUT).build() {
                Ok(c) => c,
                Err(e) => {
                    log::error!("logs_export: http client build failed: {e}");
                    let _ = later.send(Later::new("logs upload client fail", move |w| {
                        let msg = UploadError::Network.message_in(w.locale());
                        w.publish(|s| s.log_export.status = LogExportStatus::Error(msg.to_owned()));
                        w.toast_err(msg, None);
                    }));
                    return;
                }
            };

            let truncated = collected.truncated;
            let res = upload_log_payload(&client, &api_base, &upload_key, &collected.text).await;
            let _ = later.send(Later::new("logs upload done", move |w| match res {
                Ok(ok) => {
                    let bytes = ok.bytes;
                    let url = ok.url;
                    log::info!("logs_export: uploaded {bytes} bytes (slug {})", ok.slug);
                    w.publish(move |s| {
                        s.log_export.status = LogExportStatus::Uploaded { url, bytes, truncated };
                    });
                    let msg = match w.locale() {
                        Locale::Ru => "Логи загружены — ссылка готова",
                        _ => "Logs uploaded — link ready",
                    };
                    w.toast_ok(msg, None);
                }
                Err(e) => {
                    let msg = e.message_in(w.locale());
                    w.publish(|s| s.log_export.status = LogExportStatus::Error(msg.to_owned()));
                    w.toast_err(msg, None);
                }
            }));
        });
    }

    /// Collects scrubbed logs and writes them to `target` (or an auto-named `.log`
    /// file in `log_dir` when `target` is `None`) off-thread.
    pub(crate) fn export_logs_save(&mut self, target: Option<PathBuf>) {
        if matches!(self.state.read().log_export.status, LogExportStatus::Working) {
            return;
        }
        self.publish(|s| s.log_export.status = LogExportStatus::Working);

        let log_dir = self.resolved_log_dir();
        let (device_type, device_name) = self.device_meta_for_logs();
        let upload_key = self.saved_log_upload_key();
        let later = self.later_tx.clone();

        self.streaming.rt.spawn_blocking(move || {
            let now = SystemTime::now();
            let collected = collect_diagnostic_log(
                log_dir.as_deref(),
                device_type,
                &device_name,
                upload_key.as_deref(),
                now,
                MAX_EXPORT_BYTES,
            );
            let dest = target.unwrap_or_else(|| {
                let dir = log_dir.unwrap_or_else(std::env::temp_dir);
                dir.join(format!("music-nikgob-log-{}.log", format_utc_compact(now)))
            });
            let write_res = write_log_file(&dest, &collected.text);
            let _ = later.send(Later::new("logs save done", move |w| match write_res {
                Ok(()) => {
                    let bytes = collected.bytes;
                    let truncated = collected.truncated;
                    w.publish(move |s| {
                        s.log_export.status = LogExportStatus::Saved { path: dest, bytes, truncated };
                    });
                    let msg = match w.locale() {
                        Locale::Ru => "Лог сохранён",
                        _ => "Log saved",
                    };
                    w.toast_ok(msg, None);
                }
                Err(e) => {
                    log::warn!("logs_export: failed to save log file: {e}");
                    let msg = match w.locale() {
                        Locale::Ru => "Не удалось сохранить файл логов",
                        _ => "Failed to save log file",
                    };
                    w.publish(|s| s.log_export.status = LogExportStatus::Error(msg.to_owned()));
                    w.toast_err(msg, None);
                }
            }));
        });
    }
}

#[cfg(test)]
mod tests {
    use flate2::read::GzDecoder;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn utc_formatting_handles_epoch_and_leap_day() {
        assert_eq!(format_utc_iso(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        assert_eq!(format_utc_compact(UNIX_EPOCH), "19700101-000000");
        // 2024-02-29T12:34:56Z = 19782 days * 86400 + 12*3600 + 34*60 + 56 = 1709210096
        let leap = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        assert_eq!(format_utc_iso(leap), "2024-02-29T12:34:56Z");
        assert_eq!(format_utc_compact(leap), "20240229-123456");
    }

    #[test]
    fn collector_produces_required_header_and_no_entries_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        let collected = collect_diagnostic_log(
            Some(dir.path()),
            "desktop",
            "Studio PC",
            None,
            now,
            MAX_EXPORT_BYTES,
        );
        assert!(!collected.truncated);
        assert!(collected.text.starts_with("=== music.nikgob diagnostic log ===\n"));
        assert!(collected.text.contains(&format!("app_version: {}\n", env!("CARGO_PKG_VERSION"))));
        assert!(collected.text.contains("device_type: desktop\n"));
        assert!(collected.text.contains(&format!("platform: {} ({})\n", std::env::consts::OS, std::env::consts::ARCH)));
        assert!(collected.text.contains("device_name: Studio PC\n"));
        assert!(collected.text.contains("exported_at: 2024-02-29T12:34:56Z\n"));
        assert!(collected.text.contains("--- nikgob.log ---\n(no log entries)\n"));
        assert!(!collected.text.contains("--- crash.log ---"));
        assert_eq!(collected.bytes as usize, collected.text.len());
    }

    #[test]
    fn collector_preserves_newest_tail_strictly_within_limit_and_includes_crash() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("crash.log"), "PANIC at audio.rs:42: boom\n").unwrap();
        std::fs::write(dir.path().join("nikgob.log.1"), "OLDEST-LINE-0001\nOLD-LINE-0002\n").unwrap();
        let mut big = String::new();
        for i in 0..300 {
            big.push_str(&format!("[2026-12-22T18:00:00Z INFO nikgob] entry-{i:04} Привет мир\n"));
        }
        std::fs::write(dir.path().join("nikgob.log"), &big).unwrap();

        let cap = 2048;
        let collected = collect_diagnostic_log(
            Some(dir.path()),
            "mobile",
            "Pixel 9",
            None,
            UNIX_EPOCH,
            cap,
        );
        assert!(collected.truncated);
        assert!(collected.text.len() <= cap, "len {} > cap {cap}", collected.text.len());
        assert!(collected.text.contains("device_type: mobile\n"));
        assert!(collected.text.contains("--- crash.log ---\nPANIC at audio.rs:42: boom\n"));
        assert!(collected.text.contains(TRUNCATION_NOTICE));
        assert!(collected.text.contains("entry-0299 Привет мир"), "must keep newest tail");
        assert!(!collected.text.contains("OLDEST-LINE-0001"), "must trim oldest lines first");
    }

    #[test]
    fn collector_enforces_10_mib_ceiling() {
        let dir = tempfile::tempdir().unwrap();
        let line = "[2026-12-22T18:00:00Z INFO nikgob_runtime] diagnostic payload line 0123456789abcdef\n";
        let repeat = (MAX_EXPORT_BYTES / line.len()) + 5000;
        let mut content = String::with_capacity(repeat * line.len());
        for i in 0..repeat {
            if i + 1 == repeat {
                content.push_str("[2026-12-22T18:59:59Z INFO nikgob_runtime] FINAL-TAIL-MARKER\n");
            } else {
                content.push_str(line);
            }
        }
        std::fs::write(dir.path().join("nikgob.log"), &content).unwrap();

        let collected = collect_diagnostic_log(
            Some(dir.path()),
            "desktop",
            "Main",
            None,
            UNIX_EPOCH,
            MAX_EXPORT_BYTES,
        );
        assert!(collected.truncated);
        assert!(collected.text.len() <= MAX_EXPORT_BYTES);
        assert!(collected.text.contains(TRUNCATION_NOTICE));
        assert!(collected.text.contains("FINAL-TAIL-MARKER"));
    }

    #[test]
    fn scrubbing_strips_secrets_paths_emails_ips_control_chars_and_markup() {
        let upload_key = "super-secret-upload-key-999";
        let raw = format!(
            "\x1b[31m[2026-12-22T18:00:00Z INFO nikgob]\x1b[0m key={upload_key}\n\
             Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secret\n\
             Cookie: SID=abc123; SAPISID=xyz789\n\
             X-Log-Key: another-header-secret\n\
             contact=nik@example.com from 192.168.1.42 and 2001:db8::42\n\
             path=C:\\Users\\Nik\\Music\\track.flac and /home/alice/music and /Users/Bob/Audio\n\
             query https://example.test/?access_token=tok12345&password=p4ssword\n\
             hex=0123456789abcdef0123456789abcdefdeadbeef\n\
             err=<!DOCTYPE html><html><script>alert(1)</script>data:image/png;base64,AAA\0\x07\n\
             version=0.2.4 time=18:39:10\n"
        );
        let clean = scrub_diagnostic_text(&raw, Some(upload_key));
        assert!(!clean.contains(upload_key), "{clean}");
        assert!(!clean.contains("eyJhbGciOiJIUzI1NiJ9"), "{clean}");
        assert!(!clean.contains("SAPISID"), "{clean}");
        assert!(!clean.contains("another-header-secret"), "{clean}");
        assert!(!clean.contains("nik@example.com"), "{clean}");
        assert!(!clean.contains("192.168.1.42"), "{clean}");
        assert!(!clean.contains("2001:db8::42"), "{clean}");
        assert!(!clean.contains("\\Nik\\"), "{clean}");
        assert!(!clean.contains("/alice/"), "{clean}");
        assert!(!clean.contains("/Bob/"), "{clean}");
        assert!(!clean.contains("tok12345"), "{clean}");
        assert!(!clean.contains("p4ssword"), "{clean}");
        assert!(!clean.contains("deadbeef"), "{clean}");
        assert!(!clean.contains('\0') && !clean.contains('\x1b') && !clean.contains('\x07'), "{clean:?}");
        assert!(!clean.to_ascii_lowercase().contains("<!doctype"), "{clean}");
        assert!(!clean.to_ascii_lowercase().contains("<html"), "{clean}");
        assert!(!clean.to_ascii_lowercase().contains("<script"), "{clean}");
        assert!(!clean.to_ascii_lowercase().contains("data:image/"), "{clean}");
        assert!(clean.contains("<email>"), "{clean}");
        assert!(clean.contains("<ip>"), "{clean}");
        assert!(clean.contains("C:\\Users\\~\\Music\\track.flac"), "{clean}");
        assert!(clean.contains("version=0.2.4"), "version must not be mistaken for IP: {clean}");
        assert!(clean.contains("time=18:39:10"), "timestamp must not be mistaken for IPv6: {clean}");
        assert_eq!(scrub_diagnostic_text(&clean, Some(upload_key)), clean, "scrubbing must be idempotent");
    }

    #[tokio::test]
    async fn upload_roundtrip_sends_gzip_and_maps_status_codes() {
        let server = MockServer::start().await;
        let payload = "=== music.nikgob diagnostic log ===\n\
            app_version: 0.2.4\n\
            device_type: desktop\n\
            platform: windows (x86_64)\n\
            device_name: Test\n\
            exported_at: 2026-12-22T18:00:00Z\n\n\
            --- nikgob.log ---\n\
            [2026-12-22T18:00:00Z INFO nikgob] hello\n";

        Mock::given(method("POST"))
            .and(path("/api/logs/upload"))
            .and(header("X-Log-Key", "good-key"))
            .and(header("Content-Encoding", "gzip"))
            .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
                "ok": true,
                "slug": "ab12cd34",
                "url": "https://share.nikgob.com/ab12cd34",
                "bytes": payload.len()
            })))
            .mount(&server)
            .await;

        let client = reqwest::Client::new();
        let ok = upload_log_payload(&client, &server.uri(), "good-key", payload)
            .await
            .expect("201 upload");
        assert_eq!(ok.slug, "ab12cd34");
        assert_eq!(ok.url, "https://share.nikgob.com/ab12cd34");
        assert_eq!(ok.bytes as usize, payload.len());

        // Verify the request body was valid gzip decompressing back to exact UTF-8 payload.
        let received = server.received_requests().await.expect("recorded requests");
        assert_eq!(received.len(), 1);
        let mut gunzip = GzDecoder::new(received[0].body.as_slice());
        let mut decoded = String::new();
        gunzip.read_to_string(&mut decoded).unwrap();
        assert_eq!(decoded, payload);

        // Verify error status mapping (401, 413, 429, 503).
        for (code, expected) in [
            (401u16, UploadError::Unauthorized),
            (413u16, UploadError::TooLarge),
            (429u16, UploadError::RateLimited),
            (503u16, UploadError::Disabled),
        ] {
            let err_server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/api/logs/upload"))
                .respond_with(ResponseTemplate::new(code))
                .mount(&err_server)
                .await;
            let got = upload_log_payload(&client, &err_server.uri(), "any-key", payload)
                .await
                .unwrap_err();
            assert_eq!(got, expected, "HTTP {code}");
            assert!(!got.message_in(Locale::Ru).is_empty());
            assert!(!got.message_in(Locale::En).is_empty());
        }
    }
}
