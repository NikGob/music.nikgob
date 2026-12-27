//! Diagnostic log collection, defense-in-depth secret scrubbing, local file
//! export, and secure short-link upload (`POST {share_api_base}/api/logs/upload`).

use std::io::{Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use flate2::Compression;
use flate2::write::GzEncoder;
use nikgob_core::i18n::Locale;
use nikgob_core::log_scrub::{ScrubOptions, current_home_spellings, scrub_line, utc_parts};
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
/// Maximum raw bytes read from the tail of a single log file before scrubbing.
const MAX_RAW_READ_BYTES: usize = MAX_EXPORT_BYTES + 2 * 1024 * 1024;
/// Maximum auto-named exported `music-nikgob-log-*.log` files retained in `log_dir`.
const MAX_EXPORTED_LOG_FILES: usize = 2;

/// True when `url` is `https://` or loopback `http://` (`127.0.0.1`, `[::1]`, `localhost`).
fn is_safe_logs_api_base(url: &str) -> bool {
    if url.is_empty() || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    if url.starts_with("https://") {
        return true;
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.contains('@') {
        return false;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        after_open.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or("")
    };
    host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost")
}

/// Resolves the share/logs API base URL (`NIKGOB_SHARE_API` override or
/// [`crate::streams::DEFAULT_SHARE_API`]). Rejects non-loopback `http://` so
/// `X-Log-Key` is never transmitted over plaintext network links.
pub(crate) fn logs_api_base() -> String {
    std::env::var("NIKGOB_SHARE_API")
        .ok()
        .map(|s| s.trim().trim_end_matches('/').to_owned())
        .filter(|s| is_safe_logs_api_base(s))
        .unwrap_or_else(|| crate::streams::DEFAULT_SHARE_API.to_owned())
}

fn current_user_homes() -> Vec<String> {
    current_home_spellings()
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
#[cfg(test)]
pub(crate) fn collect_diagnostic_log(
    log_dir: Option<&Path>,
    device_type: &str,
    device_name: &str,
    upload_key: Option<&str>,
    now: SystemTime,
    max_bytes: usize,
) -> CollectedLog {
    let secrets: Vec<String> = upload_key.into_iter().map(str::to_owned).collect();
    collect_diagnostic_log_with_secrets(log_dir, device_type, device_name, &secrets, &[], now, max_bytes)
}

pub(crate) fn collect_diagnostic_log_with_secrets(
    log_dir: Option<&Path>,
    device_type: &str,
    device_name: &str,
    literal_secrets: &[String],
    homes: &[String],
    now: SystemTime,
    max_bytes: usize,
) -> CollectedLog {
    let dev_type = if device_type == "mobile" { "mobile" } else { "desktop" };
    let clean_device: String = scrub_diagnostic_text_with(device_name, literal_secrets, homes)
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
            let scrubbed_crash = scrub_diagnostic_text_with(&crash_raw, literal_secrets, homes);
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
        scrub_diagnostic_text_with(&combined_raw, literal_secrets, homes)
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

/// Defense-in-depth scrubbing and server-compatibility sanitization for diagnostic logs.
#[cfg(test)]
pub(crate) fn scrub_diagnostic_text(raw: &str, upload_key: Option<&str>) -> String {
    let secrets: Vec<String> = upload_key.into_iter().map(str::to_owned).collect();
    scrub_diagnostic_text_with(raw, &secrets, &[])
}

pub(crate) fn scrub_diagnostic_text_with(raw: &str, literal_secrets: &[String], homes: &[String]) -> String {
    let mut opts = ScrubOptions::diagnostic(None).with_homes(homes.to_vec());
    for secret in literal_secrets {
        opts = opts.with_literal_secret(secret);
    }
    scrub_line(raw, &opts)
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

/// Keeps at most `keep` newest `music-nikgob-log-*.log` files in `dir`, deleting older exports.
pub(crate) fn prune_exported_logs(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(SystemTime, String, PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            if !path.is_file() {
                return None;
            }
            let name = path.file_name()?.to_str()?.to_owned();
            if !(name.starts_with("music-nikgob-log-") && name.ends_with(".log")) {
                return None;
            }
            let mtime = e.metadata().ok().and_then(|m| m.modified().ok()).unwrap_or(SystemTime::UNIX_EPOCH);
            Some((mtime, name, path))
        })
        .collect();
    if files.len() <= keep {
        return;
    }
    // Newest first (mtime, then timestamped filename tiebreaker).
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    for (_, _, old) in files.into_iter().skip(keep) {
        let _ = std::fs::remove_file(old);
    }
}

fn build_upload_client() -> Result<reqwest::Client, reqwest::Error> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    // Never follow redirects when sending `X-Log-Key` so a redirect cannot
    // leak the upload key to another origin.
    reqwest::Client::builder()
        .timeout(UPLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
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

    fn saved_secrets_for_scrub(&self) -> Vec<String> {
        self.settings_path
            .as_deref()
            .and_then(|p| Settings::load(p).ok())
            .map(|s| s.secret_values())
            .unwrap_or_default()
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
        let mut secrets = self.saved_secrets_for_scrub();
        if !secrets.iter().any(|s| s == &upload_key) {
            secrets.push(upload_key.clone());
        }
        let homes = current_user_homes();
        let later = self.later_tx.clone();

        self.streaming.rt.spawn(async move {
            let collected = tokio::task::spawn_blocking(move || {
                collect_diagnostic_log_with_secrets(
                    log_dir.as_deref(),
                    device_type,
                    &device_name,
                    &secrets,
                    &homes,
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

            let client = match build_upload_client() {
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
        let secrets = self.saved_secrets_for_scrub();
        let homes = current_user_homes();
        let later = self.later_tx.clone();

        self.streaming.rt.spawn_blocking(move || {
            let now = SystemTime::now();
            let collected = collect_diagnostic_log_with_secrets(
                log_dir.as_deref(),
                device_type,
                &device_name,
                &secrets,
                &homes,
                now,
                MAX_EXPORT_BYTES,
            );
            let auto_named = target.is_none();
            let dest = target.unwrap_or_else(|| {
                let dir = log_dir.clone().unwrap_or_else(std::env::temp_dir);
                dir.join(format!("music-nikgob-log-{}.log", format_utc_compact(now)))
            });
            let write_res = write_log_file(&dest, &collected.text);
            if write_res.is_ok() && auto_named
                && let Some(dir) = dest.parent()
            {
                prune_exported_logs(dir, MAX_EXPORTED_LOG_FILES);
            }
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
    use std::time::UNIX_EPOCH;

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
             mesh invite=nkm1abcdefghijklmnopqrstuvwxyz234567 join=nkj1ahlvvgabqkyqvn6vjp7nhslea45a5yls6pnkmizfv4bbu2hxa5irumbrgiztiniaaab3wlgd3aaacbgavaasvodublijvumd2gc5bporr4\n\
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
        assert!(!clean.contains("abcdefghijklmnopqrstuvwxyz234567"), "{clean}");
        assert!(!clean.contains("ahlvvgabqkyqvn6vjp7"), "{clean}");
        assert!(clean.contains("invite=nkm1<redacted>"), "{clean}");
        assert!(clean.contains("join=nkj1<redacted>"), "{clean}");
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

        let _ = rustls::crypto::ring::default_provider().install_default();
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

    #[test]
    fn logs_api_base_rejects_non_loopback_http_and_prune_keeps_two_newest() {
        assert!(is_safe_logs_api_base("https://share.nikgob.com"));
        assert!(is_safe_logs_api_base("http://127.0.0.1:8787"));
        assert!(is_safe_logs_api_base("http://localhost:8787"));
        assert!(is_safe_logs_api_base("http://[::1]:8787"));
        assert!(!is_safe_logs_api_base("http://share.nikgob.com"));
        assert!(!is_safe_logs_api_base("http://192.168.1.50:8787"));
        assert!(!is_safe_logs_api_base("ftp://share.nikgob.com"));

        let dir = tempfile::tempdir().unwrap();
        let names = [
            "music-nikgob-log-20260101-010101.log",
            "music-nikgob-log-20260102-020202.log",
            "music-nikgob-log-20260103-030303.log",
            "music-nikgob-log-20260104-040404.log",
        ];
        for n in names {
            std::fs::write(dir.path().join(n), b"log").unwrap();
        }
        std::fs::write(dir.path().join("nikgob.log"), b"live").unwrap();
        prune_exported_logs(dir.path(), MAX_EXPORTED_LOG_FILES);
        let remaining_exports: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|n| n.starts_with("music-nikgob-log-"))
            .collect();
        assert_eq!(remaining_exports.len(), 2, "{remaining_exports:?}");
        assert!(dir.path().join("nikgob.log").is_file(), "live log untouched");
    }

    #[test]
    fn diagnostic_collector_scrubs_configured_secrets_and_homes() {
        let dir = tempfile::tempdir().unwrap();
        let home = nikgob_core::log_scrub::home_spellings(r"C:\Users\Alice");
        std::fs::write(
            dir.path().join("nikgob.log"),
            "token=abc_secret_12345 home=C:\\Users\\Alice\\Music\\a.flac raw=custom_pass_999\n",
        )
        .unwrap();
        let collected = collect_diagnostic_log_with_secrets(
            Some(dir.path()),
            "desktop",
            "Desktop",
            &["custom_pass_999".to_owned()],
            &home,
            UNIX_EPOCH,
            MAX_EXPORT_BYTES,
        );
        assert!(!collected.text.contains("custom_pass_999"));
        assert!(!collected.text.contains("Alice"));
        assert!(collected.text.contains("~\\Music\\a.flac"), "{}", collected.text);
    }
}
