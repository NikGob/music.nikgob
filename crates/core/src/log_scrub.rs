//! Shared log secret/PII scrubbing and UTC calendar math.
//!
//! Single source of truth used by desktop file logging (`crates/app/src/logfile.rs`),
//! Android logcat/file logging (`crates/android/src/logcat.rs`), and diagnostic
//! export/upload (`crates/runtime/src/logs_export.rs`).

use std::borrow::Cow;
use std::time::{SystemTime, UNIX_EPOCH};

/// Contiguous hex digit run length treated as an opaque identifier/token.
pub const HEX_RUN: usize = 32;
/// Leading hex digits kept when shortening a long hex identifier.
pub const HEX_KEPT: usize = 6;
/// Maximum unbroken non-whitespace token length allowed in diagnostic exports.
pub const MAX_TOKEN_BYTES: usize = 4096;

/// How far ahead to look for spaces inside a user directory name (`John Smith`).
const SPACED_NAME: usize = 40;

/// Howard Hinnant civil-from-days algorithm: converts days since Unix epoch
/// (`1970-01-01 = 0`) to `(year, month, day)` in the proleptic Gregorian calendar.
pub fn civil_from_days(days: i64) -> (i32, u32, u32) {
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
    (y as i32, m as u32, d as u32)
}

/// Converts `now` to `(year, month, day, hour, minute, second)` in UTC.
pub fn utc_parts(now: SystemTime) -> (i32, u32, u32, u32, u32, u32) {
    let total_secs = now.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = (total_secs / 86_400) as i64;
    let rem = total_secs % 86_400;
    let (y, m, d) = civil_from_days(days);
    let hour = (rem / 3600) as u32;
    let min = ((rem % 3600) / 60) as u32;
    let sec = (rem % 60) as u32;
    (y, m, d, hour, min, sec)
}

/// Expands a home directory path into the spellings that appear in logs:
/// raw, backslash-escaped (`{:?}`), and forward-slashed. Returns empty for root paths.
pub fn home_spellings(home: &str) -> Vec<String> {
    let home = home.trim_end_matches(['\\', '/']);
    if !home.contains(['\\', '/']) {
        return Vec::new();
    }
    let mut all = vec![home.to_owned()];
    if home.contains('\\') {
        all.push(home.replace('\\', "\\\\"));
        all.push(home.replace('\\', "/"));
    }
    all
}

/// Returns [`home_spellings`] for the current OS user's home directory, if available.
pub fn current_home_spellings() -> Vec<String> {
    directories::BaseDirs::new()
        .map(|d| home_spellings(&d.home_dir().to_string_lossy()))
        .unwrap_or_default()
}

/// Pass configuration for [`scrub_line`] and [`scrub_cow`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubOptions {
    /// Strip ANSI CSI escapes and forbidden ASCII control characters (normalizing `\r\n`/`\r` to `\n`).
    pub strip_ansi_and_control: bool,
    /// Flatten `\r`, `\n`, and control characters (except `\t`) to spaces (for single-line log sinks).
    pub single_line: bool,
    /// Exact literal secrets (minimum 4 bytes after trim) to replace with `<redacted>`.
    pub literal_secrets: Vec<String>,
    /// Home directory spellings replaced with `~` (case-insensitive on path boundaries).
    pub homes: Vec<String>,
    /// Redact Mesh tickets (`nkm1...`, `nkj1...`), upload keys (`nklg_...`), and API tokens (`nk_...`),
    /// including percent-encoded forms such as `%23nkm1...`, `%23nkj1...`, `%3Dnk_...`.
    pub nikgob_secrets: bool,
    /// Redact plaintext `pairing code <6 digits>` (case-insensitive) to `pairing code <redacted>`.
    pub pairing_codes: bool,
    /// Redact `Bearer <token>` values.
    pub bearer: bool,
    /// Redact sensitive header values (`Authorization`, `Cookie`, `Set-Cookie`, `X-Log-Key`, `X-Share-Token`, `log_upload_key:`).
    pub headers: bool,
    /// Redact `key=value` secrets (`access_token=`, `password=`, `secret=`, `api_key=`, `token=`, etc.).
    pub kv_secrets: bool,
    /// Replace `<user>` in `\Users\<user>`, `/Users/<user>`, and `/home/<user>` with `~`.
    pub user_dirs: bool,
    /// Replace IPv4 addresses with `<ip>`.
    pub ipv4: bool,
    /// Replace IPv6 addresses with `<ip>`.
    pub ipv6: bool,
    /// Replace email addresses with `<email>`.
    pub email: bool,
    /// Shorten 32+ char hex identifiers to 6 hex digits + ASCII `...`.
    pub hex: bool,
    /// Neutralize HTML/SVG/data-URI snippets for diagnostic log uploads.
    pub markup: bool,
    /// Cap overly long unbroken tokens (`> 4096` bytes) and long base64 blobs (`>= 120` chars).
    pub cap_tokens: bool,
}

impl Default for ScrubOptions {
    fn default() -> Self {
        Self::log_file(None)
    }
}

impl ScrubOptions {
    /// Standard preset for runtime log files (`nikgob.log`, `crash.log`, Android logcat).
    pub fn log_file(home: Option<&str>) -> Self {
        Self {
            strip_ansi_and_control: false,
            single_line: false,
            literal_secrets: Vec::new(),
            homes: home.map(home_spellings).unwrap_or_default(),
            nikgob_secrets: true,
            pairing_codes: true,
            bearer: true,
            headers: true,
            kv_secrets: true,
            user_dirs: true,
            ipv4: true,
            ipv6: true,
            email: true,
            hex: true,
            markup: false,
            cap_tokens: false,
        }
    }

    /// Defense-in-depth preset for exported/uploaded diagnostic logs.
    pub fn diagnostic(home: Option<&str>) -> Self {
        Self {
            strip_ansi_and_control: true,
            markup: true,
            cap_tokens: true,
            ..Self::log_file(home)
        }
    }

    /// Enables or disables single-line flattening (used by Android logcat).
    pub fn with_single_line(mut self, single_line: bool) -> Self {
        self.single_line = single_line;
        self
    }

    /// Replaces the precomputed home directory spellings.
    pub fn with_homes(mut self, homes: Vec<String>) -> Self {
        self.homes = homes;
        self
    }

    /// Adds a literal secret (e.g. a saved `log_upload_key`) to redact verbatim if at least 4 bytes.
    pub fn with_literal_secret(mut self, secret: impl AsRef<str>) -> Self {
        let trimmed = secret.as_ref().trim();
        if trimmed.len() >= 4 {
            self.literal_secrets.push(trimmed.to_owned());
        }
        self
    }
}

/// Scrubs `line` according to `opts`, returning `Cow::Borrowed` without allocating
/// when no pass matches.
pub fn scrub_cow<'a>(line: &'a str, opts: &ScrubOptions) -> Cow<'a, str> {
    let mut out = Cow::Borrowed(line);

    if opts.single_line {
        out = flatten_single_line(out);
    } else if opts.strip_ansi_and_control {
        out = strip_ansi_and_control(out);
    }

    for secret in &opts.literal_secrets {
        let key = secret.trim();
        if key.len() >= 4 && out.contains(key) {
            out = Cow::Owned(out.replace(key, "<redacted>"));
        }
    }

    // Single-pass byte check so clean log records skip inapplicable passes.
    let (mut sep, mut dot, mut colon, mut at, mut eq, mut lt, mut has_n, mut has_u, mut has_p, mut has_b, mut long_hex) =
        (false, false, false, false, false, false, false, false, false, false, false);
    let mut hex_run = 0usize;
    for &b in out.as_bytes() {
        match b {
            b'\\' | b'/' => sep = true,
            b'.' => dot = true,
            b':' => colon = true,
            b'@' => at = true,
            b'=' => eq = true,
            b'<' => lt = true,
            b'n' | b'N' => has_n = true,
            b'_' => has_u = true,
            b'p' | b'P' => has_p = true,
            b'b' | b'B' => has_b = true,
            _ => {}
        }
        if b.is_ascii_hexdigit() {
            hex_run += 1;
            if hex_run >= HEX_RUN {
                long_hex = true;
            }
        } else {
            hex_run = 0;
        }
    }

    if opts.nikgob_secrets && (has_n || has_u) {
        out = rewrite(out, next_nikgob_secret);
    }
    if opts.pairing_codes && has_p {
        out = rewrite(out, next_pairing_code);
    }
    if opts.bearer && has_b {
        out = rewrite(out, next_bearer);
    }
    if opts.headers && colon {
        out = rewrite(out, next_header_secret);
    }
    if opts.kv_secrets && (eq || colon) {
        out = rewrite(out, next_kv_secret);
    }
    if !opts.homes.is_empty() && (sep || opts.homes.iter().any(|h| !h.contains(['\\', '/']))) {
        out = rewrite(out, |t, from| next_home(t, from, &opts.homes));
    }
    if opts.user_dirs && sep {
        out = rewrite(out, next_user_dir);
    }
    if opts.ipv4 && dot {
        out = rewrite(out, next_ipv4);
    }
    if opts.ipv6 && colon {
        out = rewrite(out, next_ipv6);
    }
    if opts.email && at && dot {
        out = rewrite(out, next_email);
    }
    if opts.hex && long_hex {
        out = rewrite(out, next_hex);
    }
    if opts.markup && (lt || colon) {
        out = rewrite(out, next_forbidden_markup);
    }
    if opts.cap_tokens {
        out = cap_long_tokens(out);
    }
    out
}

/// Scrubs `line` according to `opts`, returning an owned `String`.
pub fn scrub_line(line: &str, opts: &ScrubOptions) -> String {
    scrub_cow(line, opts).into_owned()
}

// ------------------------------------------------------------------ passes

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

fn flatten_single_line(text: Cow<'_, str>) -> Cow<'_, str> {
    if !text.chars().any(|c| matches!(c, '\r' | '\n') || (c.is_control() && c != '\t')) {
        return text;
    }
    let clean: String = text
        .chars()
        .map(|c| match c {
            '\r' | '\n' => ' ',
            '\t' => '\t',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    Cow::Owned(clean)
}

fn strip_ansi_and_control(text: Cow<'_, str>) -> Cow<'_, str> {
    let needs_clean = text.bytes().any(|b| b == 0x1B || b == b'\r' || b == 0x7F || (b < 0x20 && b != b'\n' && b != b'\t'));
    if !needs_clean {
        return text;
    }
    let raw: &str = &text;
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
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    Cow::Owned(out)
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

/// True when `b[..at]` ends with a single (`%XX`) or double (`%25XX`) percent-encoded byte.
fn is_percent_escape_before(b: &[u8], at: usize) -> bool {
    if at >= 3 && b[at - 3] == b'%' && b[at - 2].is_ascii_hexdigit() && b[at - 1].is_ascii_hexdigit() {
        return true;
    }
    at >= 5
        && b[at - 5] == b'%'
        && b[at - 4] == b'2'
        && b[at - 3] == b'5'
        && b[at - 2].is_ascii_hexdigit()
        && b[at - 1].is_ascii_hexdigit()
}

fn secret_boundary_before(b: &[u8], at: usize) -> bool {
    !word_before(b, at) || is_percent_escape_before(b, at)
}

/// If `s` starts with an already-redacted placeholder terminated cleanly, returns its byte length.
fn already_redacted_len(s: &[u8]) -> Option<usize> {
    const MARKERS: &[&[u8]] = &[
        b"<redacted>",
        b"nkm1<redacted>",
        b"nkj1<redacted>",
        b"nklg_<redacted>",
        b"nk_<redacted>",
        b"ap_<redacted>",
        b"ct_<redacted>",
    ];
    MARKERS.iter().find_map(|m| {
        (s.starts_with(m) && (s.len() == m.len() || is_secret_delim(s[m.len()]))).then_some(m.len())
    })
}

/// Redacts Mesh pairing tickets (`nkm1<base32>`, `nkj1<base32>`), log upload keys
/// (`nklg_<token>`), local REST API tokens (`nk_<base62>`), and MCP approval /
/// confirmation tokens (`ap_<base62>`, `ct_<base62>`), even immediately following
/// a percent-encoded delimiter such as `%23`, `%2F`, or `%3D`.
fn next_nikgob_secret(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let mut i = from;
    while i + 21 <= b.len() {
        if matches!(b[i], b'n' | b'N') && secret_boundary_before(b, i) {
            if b.len() - i >= 24
                && (b[i..i + 4].eq_ignore_ascii_case(b"nkm1") || b[i..i + 4].eq_ignore_ascii_case(b"nkj1"))
            {
                let mut end = i + 4;
                while end < b.len() && (b[end].is_ascii_alphabetic() || (b'2'..=b'7').contains(&b[end])) {
                    end += 1;
                }
                if end - i >= 24 && !word_at(b, end) {
                    let repl = if b[i..i + 4].eq_ignore_ascii_case(b"nkj1") {
                        "nkj1<redacted>"
                    } else {
                        "nkm1<redacted>"
                    };
                    return Some((i, end, Cow::Borrowed(repl)));
                }
            } else if b.len() - i >= 21 && b[i..i + 5].eq_ignore_ascii_case(b"nklg_") {
                let mut end = i + 5;
                while end < b.len() && (b[end].is_ascii_alphanumeric() || matches!(b[end], b'_' | b'-')) {
                    end += 1;
                }
                if end - i >= 21 && !word_at(b, end) {
                    return Some((i, end, Cow::Borrowed("nklg_<redacted>")));
                }
            } else if b.len() - i >= 23 && b[i..i + 3].eq_ignore_ascii_case(b"nk_") {
                let mut end = i + 3;
                while end < b.len() && b[end].is_ascii_alphanumeric() {
                    end += 1;
                }
                if end - (i + 3) >= 20 && !word_at(b, end) {
                    return Some((i, end, Cow::Borrowed("nk_<redacted>")));
                }
            }
        } else if matches!(b[i], b'a' | b'A' | b'c' | b'C')
            && b.len() - i >= 23
            && (b[i..i + 3].eq_ignore_ascii_case(b"ap_") || b[i..i + 3].eq_ignore_ascii_case(b"ct_"))
            && secret_boundary_before(b, i)
        {
            let mut end = i + 3;
            while end < b.len() && b[end].is_ascii_alphanumeric() {
                end += 1;
            }
            if end - (i + 3) >= 20 && !word_at(b, end) {
                let repl = if b[i..i + 3].eq_ignore_ascii_case(b"ap_") {
                    "ap_<redacted>"
                } else {
                    "ct_<redacted>"
                };
                return Some((i, end, Cow::Borrowed(repl)));
            }
        }
        i += 1;
    }
    None
}

/// Redacts plaintext `pairing code <6 digits>` (or `pairing code <3 digits> <3 digits>`,
/// optional `:`/`=`, case-insensitive) to `pairing code <redacted>`.
fn next_pairing_code(text: &str, from: usize) -> Option<Hit> {
    const PAT: &[u8] = b"pairing code";
    let b = text.as_bytes();
    let mut i = from;
    while i + PAT.len() + 7 <= b.len() {
        if eq_ascii_ci(&b[i..], PAT) && !word_before(b, i) {
            let mut p = i + PAT.len();
            let had_punct = b.get(p).is_some_and(|c| matches!(*c, b':' | b'='));
            if had_punct {
                p += 1;
            }
            let sep_start = p;
            while p < b.len() && matches!(b[p], b' ' | b'\t') {
                p += 1;
            }
            if had_punct || p > sep_start {
                if p + 6 <= b.len()
                    && b[p..p + 6].iter().all(u8::is_ascii_digit)
                    && !word_at(b, p + 6)
                {
                    return Some((i, p + 6, Cow::Borrowed("pairing code <redacted>")));
                }
                if p + 7 <= b.len()
                    && b[p..p + 3].iter().all(u8::is_ascii_digit)
                    && b[p + 3] == b' '
                    && b[p + 4..p + 7].iter().all(u8::is_ascii_digit)
                    && !word_at(b, p + 7)
                {
                    return Some((i, p + 7, Cow::Borrowed("pairing code <redacted>")));
                }
            }
        }
        i += 1;
    }
    None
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
            if let Some(done) = already_redacted_len(&b[val_start..]) {
                i = val_start + done;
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
/// `X-Pair-Secret: ...`, `X-Api-Key: ...`, `Proxy-Authorization: ...`, `X-Internal-Token: ...`,
/// `log_upload_key: ...`, and non-Bearer `Authorization: ...` header values.
fn next_header_secret(text: &str, from: usize) -> Option<Hit> {
    const HEADERS: &[&[u8]] = &[
        b"set-cookie:",
        b"cookie:",
        b"x-log-key:",
        b"x-share-token:",
        b"x-pair-secret:",
        b"x-api-key:",
        b"x-internal-token:",
        b"proxy-authorization:",
        b"authorization:",
        b"log_upload_key:",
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
            let is_kv_header = hdr.eq_ignore_ascii_case(b"log_upload_key:");
            if is_kv_header && b.get(val_start).is_some_and(|c| matches!(*c, b'"' | b'\'')) {
                val_start += 1;
            }
            let val_end = if is_kv_header {
                b[val_start..]
                    .iter()
                    .position(|c| is_secret_delim(*c))
                    .map_or(b.len(), |n| val_start + n)
            } else {
                b[val_start..]
                    .iter()
                    .position(|c| matches!(*c, b'\n' | b'\r'))
                    .map_or(b.len(), |n| val_start + n)
            };
            if val_end > val_start {
                let val = &b[val_start..val_end];
                if already_redacted_len(val).is_some_and(|len| len == val.len()) {
                    i = val_end;
                    continue;
                }
                // Keep `Authorization: Bearer <redacted>` (or `Bearer nk_<redacted>`) readable.
                if hdr.eq_ignore_ascii_case(b"authorization:")
                    && eq_ascii_ci(val, b"bearer ")
                    && already_redacted_len(&val[b"bearer ".len()..])
                        .is_some_and(|len| b"bearer ".len() + len == val.len())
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum KvKeyKind {
    /// Standard secret key (`password`, `*_token`, `*_secret`, `api_key`, etc.).
    Standard,
    /// Cookie token (`SAPISID`, `LOGIN_INFO`, `sp_dc`) — `=` separator only.
    Cookie,
    /// Query/auth code (`code=`) — `=` only, value length >= 6 (avoids `code=200` / `code=0`).
    Code,
    /// Signature/session query param (`sk=`, `api_sig=`) — `=` only, value length >= 8.
    ShortQuery,
    /// Subsonic encoded password (`p=enc:...`) — `=` only, value must start with `enc:`.
    EncPassword,
}

fn classify_kv_key(raw: &[u8]) -> Option<KvKeyKind> {
    if raw.is_empty() || raw.len() > 64 {
        return None;
    }
    let mut lower = [0u8; 64];
    for (dst, &src) in lower.iter_mut().zip(raw.iter()) {
        *dst = src.to_ascii_lowercase();
    }
    let k = &lower[..raw.len()];
    match k {
        b"p" => return Some(KvKeyKind::EncPassword),
        b"code" => return Some(KvKeyKind::Code),
        b"sk" | b"api_sig" => return Some(KvKeyKind::ShortQuery),
        b"sapisid" | b"login_info" | b"sp_dc" => return Some(KvKeyKind::Cookie),
        b"token"
        | b"secret"
        | b"password"
        | b"passwd"
        | b"apikey"
        | b"api_key"
        | b"acoustid_key"
        | b"lastfm_key"
        | b"musiclink_key"
        | b"log_upload_key"
        | b"session_key"
        | b"poll_secret"
        | b"remote_token"
        | b"client_secret"
        | b"access_token"
        | b"refresh_token"
        | b"oauth_token"
        | b"youtube_cookies" => return Some(KvKeyKind::Standard),
        _ => {}
    }
    const SUFFIXES: &[&[u8]] = &[
        b"_token",
        b"_secret",
        b"_password",
        b"_passwd",
        b"_pass",
        b"_cookie",
        b"_cookies",
        b"_api_key",
        b"_session_key",
        b"_upload_key",
        b"_access_key",
        b"_private_key",
        b"_auth_key",
        b"_client_key",
    ];
    if SUFFIXES.iter().any(|s| k.len() > s.len() && k.ends_with(s)) {
        return Some(KvKeyKind::Standard);
    }
    None
}

/// Redacts `key=value` / `key = "value"` / `"key": "value"` secrets including
/// underscore-compound keys (`gdrive_refresh_token=`, `subsonic_password=`,
/// `listenbrainz_token=`, `lastfm_session_key=`, `poll_secret=`, etc.),
/// OAuth/Subsonic query params (`code=`, `sk=`, `api_sig=`, `p=enc:`),
/// and sensitive cookie params (`SAPISID=`, `LOGIN_INFO=`, `sp_dc=`).
fn next_kv_secret(text: &str, from: usize) -> Option<Hit> {
    let b = text.as_bytes();
    let mut i = from;
    while i < b.len() {
        if !is_word(b[i]) || word_before(b, i) {
            i += 1;
            continue;
        }
        let mut key_end = i;
        while key_end < b.len() && is_word(b[key_end]) {
            key_end += 1;
        }
        let Some(kind) = classify_kv_key(&b[i..key_end]) else {
            i = key_end;
            continue;
        };
        let mut p = key_end;
        // Support JSON-quoted keys such as `"access_token": "..."`.
        if i > 0 && matches!(b[i - 1], b'"' | b'\'') && b.get(p) == Some(&b[i - 1]) {
            p += 1;
        }
        while p < b.len() && matches!(b[p], b' ' | b'\t') {
            p += 1;
        }
        let sep = match b.get(p).copied() {
            Some(b'=') => b'=',
            Some(b':') if kind == KvKeyKind::Standard && b.get(p + 1) != Some(&b':') => b':',
            _ => {
                i = key_end;
                continue;
            }
        };
        // Avoid matching `==` comparisons.
        if sep == b'=' && b.get(p + 1) == Some(&b'=') {
            i = key_end;
            continue;
        }
        p += 1;
        while p < b.len() && matches!(b[p], b' ' | b'\t') {
            p += 1;
        }
        let quote = b.get(p).copied().filter(|c| matches!(*c, b'"' | b'\''));
        let val_start = if quote.is_some() { p + 1 } else { p };
        if val_start >= b.len() {
            i = key_end;
            continue;
        }
        if let Some(done) = already_redacted_len(&b[val_start..]) {
            i = val_start + done;
            continue;
        }
        let val_end = if let Some(q) = quote {
            b[val_start..]
                .iter()
                .position(|&c| c == q || matches!(c, b'\n' | b'\r'))
                .map_or(b.len(), |n| val_start + n)
        } else {
            b[val_start..]
                .iter()
                .position(|c| is_secret_delim(*c))
                .map_or(b.len(), |n| val_start + n)
        };
        let val = &b[val_start..val_end];
        let should_redact = match kind {
            KvKeyKind::Standard | KvKeyKind::Cookie => !val.is_empty(),
            KvKeyKind::Code => val.len() >= 6,
            KvKeyKind::ShortQuery => val.len() >= 8,
            KvKeyKind::EncPassword => eq_ascii_ci(val, b"enc:") && val.len() > 4,
        };
        if should_redact {
            return Some((val_start, val_end, Cow::Borrowed("<redacted>")));
        }
        i = val_end.max(key_end);
    }
    None
}

/// Case-insensitive substring search returning `(start, end)` UTF-8 byte indices in `haystack`.
fn find_ci(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    if needle.is_ascii() {
        let nb = needle.as_bytes();
        return haystack
            .as_bytes()
            .windows(nb.len())
            .position(|w| w.eq_ignore_ascii_case(nb))
            .map(|i| (i, i + nb.len()));
    }
    let needle_lower: Vec<char> = needle.chars().flat_map(char::to_lowercase).collect();
    for (start, _) in haystack.char_indices() {
        let mut matched = 0usize;
        let mut ok = true;
        for (rel, ch) in haystack[start..].char_indices() {
            for lc in ch.to_lowercase() {
                if needle_lower.get(matched) != Some(&lc) {
                    ok = false;
                    break;
                }
                matched += 1;
            }
            if !ok {
                break;
            }
            if matched == needle_lower.len() {
                return Some((start, start + rel + ch.len_utf8()));
            }
        }
    }
    None
}

/// Replaces any spelling of the user's home directory (case-insensitive) where
/// the directory name ends at a path/non-identifier boundary.
fn next_home(text: &str, from: usize, homes: &[String]) -> Option<Hit> {
    homes
        .iter()
        .filter(|h| !h.is_empty())
        .filter_map(|home| {
            let mut at = from;
            loop {
                let (rel_start, rel_end) = find_ci(&text[at..], home.as_str())?;
                let start = at + rel_start;
                let end = at + rel_end;
                if !text[end..].starts_with(|c: char| c.is_alphanumeric() || c == '_' || c == '-') {
                    return Some((start, end, Cow::Borrowed("~")));
                }
                at = end;
            }
        })
        .min_by_key(|hit| hit.0)
}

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

fn cap_long_tokens(text: Cow<'_, str>) -> Cow<'_, str> {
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
        return text;
    }
    let raw: &str = &text;
    let mut out = String::with_capacity(raw.len());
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
            out.push_str(&raw[i..end]);
        } else {
            let keep = if is_base64_blob_token(tok) { 48 } else { 256 };
            let mut cut = (i + keep).min(end);
            while cut > i && !raw.is_char_boundary(cut) {
                cut -= 1;
            }
            out.push_str(&raw[i..cut]);
            out.push_str("...<truncated-token>");
        }
        i = end;
    }
    Cow::Owned(out)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn civil_from_days_and_utc_parts_handle_epoch_and_leap_days() {
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(19_782), (2024, 2, 29));
        assert_eq!(civil_from_days(19_783), (2024, 3, 1));
        assert_eq!(civil_from_days(10_957), (2000, 1, 1));
        assert_eq!(civil_from_days(11_016), (2000, 2, 29));
        assert_eq!(utc_parts(UNIX_EPOCH), (1970, 1, 1, 0, 0, 0));
        let leap = UNIX_EPOCH + Duration::from_secs(1_709_210_096);
        assert_eq!(utc_parts(leap), (2024, 2, 29, 12, 34, 56));
    }

    #[test]
    fn percent_encoded_and_raw_nikgob_secrets_are_redacted_idempotently() {
        let invite = "nkm1abcdefghijklmnopqrstuvwxyz234567";
        let join = "nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4";
        let api_tok = "nk_0123456789ABCDEFabcdef0123456789";
        let upload_key = "nklg_0123456789abcdef_secret";
        let line = format!(
            "open=nikgob://open?url=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{invite} \
             join=https%3A%2F%2Fmusic.nikgob.com%2Fpair%23{join} \
             dbl=https%253A%252F%252Fmusic.nikgob.com%252Fpair%2523{invite} \
             api=foo%3D{api_tok}%26ok=1 raw={api_tok} key=%3D{upload_key} \
             ident=nk_some_long_function_name_identifier"
        );
        let opts = ScrubOptions::log_file(None);
        let clean = scrub_line(&line, &opts);
        assert!(!clean.contains("abcdefghijklmnopqrstuvwxyz234567"), "{clean}");
        assert!(!clean.contains("ahlvvgabqkyqvn6vjp7"), "{clean}");
        assert!(!clean.contains("0123456789ABCDEF"), "{clean}");
        assert!(!clean.contains("0123456789abcdef_secret"), "{clean}");
        assert!(clean.contains("%23nkm1<redacted>"), "{clean}");
        assert!(clean.contains("%23nkj1<redacted>"), "{clean}");
        assert!(clean.contains("%2523nkm1<redacted>"), "{clean}");
        assert!(clean.contains("%3Dnk_<redacted>%26ok=1"), "{clean}");
        assert!(clean.contains("raw=nk_<redacted>"), "{clean}");
        assert!(clean.contains("%3Dnklg_<redacted>"), "{clean}");
        assert!(clean.contains("ident=nk_some_long_function_name_identifier"), "{clean}");
        assert_eq!(scrub_line(&clean, &opts), clean, "must be idempotent");
    }

    #[test]
    fn pairing_codes_are_redacted_case_insensitively() {
        let opts = ScrubOptions::log_file(None);
        assert_eq!(scrub_line("mesh: pairing code 123456", &opts), "mesh: pairing code <redacted>");
        assert_eq!(scrub_line("mesh: PAIRING CODE 042917", &opts), "mesh: pairing code <redacted>");
        assert_eq!(scrub_line("mesh: Pairing Code: 042 917", &opts), "mesh: pairing code <redacted>");
        assert_eq!(scrub_line("mesh: pairing code <redacted>", &opts), "mesh: pairing code <redacted>");
        assert_eq!(scrub_line("mesh: pairing code 1234567", &opts), "mesh: pairing code 1234567");
    }

    #[test]
    fn headers_bearer_kv_secrets_and_nested_nikgob_tokens_have_no_artifacts() {
        let opts = ScrubOptions::log_file(None);
        let api_tok = "nk_0123456789ABCDEFabcdef0123456789";
        let upload_key = "nklg_0123456789abcdef_secret";
        let line = format!(
            "Authorization: Bearer {api_tok}\n\
             Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.secret\n\
             Authorization: Basic dXNlcjpwYXNz\n\
             Cookie: SID=abc123; SAPISID=xyz789\n\
             X-Log-Key: super-secret-hdr\n\
             url=https://example.test/?access_token=tok12345&password=p4ssword&secret=mysec&api_key=k999&token={api_tok}&log_upload_key={upload_key}"
        );
        let clean = scrub_line(&line, &opts);
        assert!(clean.contains("Authorization: Bearer nk_<redacted>\n"), "{clean}");
        assert!(clean.contains("Authorization: Bearer <redacted>\n"), "{clean}");
        assert!(clean.contains("Authorization: <redacted>\n"), "{clean}");
        assert!(clean.contains("Cookie: <redacted>\n"), "{clean}");
        assert!(clean.contains("X-Log-Key: <redacted>\n"), "{clean}");
        assert!(clean.contains("access_token=<redacted>&password=<redacted>&secret=<redacted>&api_key=<redacted>&token=nk_<redacted>&log_upload_key=nklg_<redacted>"), "{clean}");
        assert!(!clean.contains(">>"), "no stray angle bracket: {clean}");
        assert_eq!(scrub_line(&clean, &opts), clean, "idempotent");
    }

    #[test]
    fn homes_user_dirs_ips_emails_and_hex_scrub_consistently() {
        let opts = ScrubOptions::log_file(Some(r"C:\Users\Rafael"));
        assert_eq!(
            scrub_line(r"log at c:\users\rafael\AppData\Roaming\nikgob\nikgob.log", &opts),
            r"log at ~\AppData\Roaming\nikgob\nikgob.log"
        );
        assert_eq!(
            scrub_line(r#"filename="C:\\Users\\Rafael\\session.json""#, &opts),
            r#"filename="~\\session.json""#
        );
        assert_eq!(scrub_line("c:/users/rafael/Music/a.flac", &opts), "~/Music/a.flac");
        assert_eq!(scrub_line(r"C:\Users\Rafaela\x", &opts), r"C:\Users\~\x");
        assert_eq!(scrub_line("/home/builder/.cargo/src", &opts), "/home/~/.cargo/src");
        assert_eq!(scrub_line("peer 203.0.113.7:51413 and [2a01:4f8:c17:6a3::2]:6881", &opts), "peer <ip>:51413 and [<ip>]:6881");
        assert_eq!(scrub_line("version 1.24.4 at 14:40:15 bound [::]:55122 face::cafe", &opts), "version 1.24.4 at 14:40:15 bound [::]:55122 face::cafe");
        assert_eq!(scrub_line("user.name+1@mail.example.com vs tokio@1.40.0", &opts), "<email> vs tokio@1.40.0");
        let id = format!("2d7251{}", "0a".repeat(17));
        assert_eq!(scrub_line(&format!("peer id {id}"), &opts), "peer id 2d7251...");
        assert!(home_spellings("/").is_empty() && home_spellings(r"C:\").is_empty());

        // Clean lines do not allocate.
        for plain in ["prowlarr check: indexer is unreachable", "analysis: 12 tracks done in 3.5 s", ""] {
            assert!(matches!(scrub_cow(plain, &opts), Cow::Borrowed(_)), "{plain}");
        }
    }

    #[test]
    fn diagnostic_preset_strips_ansi_markup_upload_key_and_long_blobs() {
        let key = "super-secret-upload-key-999";
        let opts = ScrubOptions::diagnostic(None).with_literal_secret(key);
        let blob = "G".repeat(150);
        let raw = format!(
            "\x1b[31mINFO\x1b[0m key={key} <!DOCTYPE html><script>x</script>data:image/png;base64,AAA blob={blob}\0\x07\r\n"
        );
        let clean = scrub_line(&raw, &opts);
        assert!(!clean.contains(key), "{clean}");
        assert!(!clean.contains('\x1b') && !clean.contains('\0') && !clean.contains('\x07') && !clean.contains('\r'), "{clean:?}");
        assert!(clean.contains("[html-doctype]") && clean.contains("[script-tag]"), "{clean}");
        assert!(!clean.to_ascii_lowercase().contains("<!doctype") && !clean.to_ascii_lowercase().contains("<script"), "{clean}");
        assert!(clean.contains("[data-image]/"), "{clean}");
        assert!(clean.contains("...<truncated-token>"), "{clean}");
        assert_eq!(scrub_line(&clean, &opts), clean, "idempotent");
    }

    #[test]
    fn single_line_preset_flattens_newlines_for_logcat() {
        let opts = ScrubOptions::log_file(None).with_single_line(true);
        assert_eq!(scrub_line("line1\r\nline2\t2001:db8::1", &opts), "line1  line2\t<ip>");
    }

    #[test]
    fn spaced_kv_compound_keys_headers_and_query_params_are_scrubbed() {
        let opts = ScrubOptions::log_file(None);
        let raw = concat!(
            "gdrive_refresh_token = \"1//0gSecretRefreshValue\"\n",
            "subsonic_password = \"my secret pass\"\n",
            "listenbrainz_token: \"lb-tok-12345\"\n",
            "lastfm_session_key=\"lf-sess-999\"\n",
            "poll_secret=ps_abcdef123456\n",
            "remote_token = slsk_tok_987\n",
            "\"access_token\": \"json-tok-555\"\n",
            "X-Pair-Secret: pair-hdr-secret\n",
            "X-Api-Key: api-hdr-secret\n",
            "Proxy-Authorization: Basic cHJveHk6cGFzcw==\n",
            "X-Internal-Token: internal-hdr-secret\n",
            "https://sub.example/rest/ping?u=me&p=enc:61626364&code=482917&sk=lastfmsession123&api_sig=deadbeef123456\n",
            "SAPISID=sap123; LOGIN_INFO=linfo456; sp_dc=spdc789\n",
            "status code=200 exit code: 0 p=plain\n",
        );
        let clean = scrub_line(raw, &opts);
        for leaked in [
            "1//0gSecretRefreshValue",
            "my secret pass",
            "lb-tok-12345",
            "lf-sess-999",
            "ps_abcdef123456",
            "slsk_tok_987",
            "json-tok-555",
            "pair-hdr-secret",
            "api-hdr-secret",
            "cHJveHk6cGFzcw==",
            "internal-hdr-secret",
            "61626364",
            "482917",
            "lastfmsession123",
            "deadbeef123456",
            "sap123",
            "linfo456",
            "spdc789",
        ] {
            assert!(!clean.contains(leaked), "secret `{leaked}` leaked in:\n{clean}");
        }
        assert!(clean.contains("status code=200 exit code: 0 p=plain"), "benign text preserved:\n{clean}");
        assert_eq!(scrub_line(&clean, &opts), clean, "must be idempotent");

        // MCP approval_id (`ap_...`) and confirm_token (`ct_...`) tokens are scrubbed even without `n`.
        let ap_line = "api: MCP asks approval ap_AbCdEf0123456789GhIjKlMnOp for trash";
        let ap_clean = scrub_line(ap_line, &opts);
        assert_eq!(ap_clean, "api: MCP asks approval ap_<redacted> for trash");
        assert_eq!(scrub_line(&ap_clean, &opts), ap_clean);
        let ct_line = "confirm ct_ZzYyXx9876543210WwVvUuTtSs ok";
        let ct_clean = scrub_line(ct_line, &opts);
        assert_eq!(ct_clean, "confirm ct_<redacted> ok");
        assert_eq!(scrub_line(&ct_clean, &opts), ct_clean);
    }
}
