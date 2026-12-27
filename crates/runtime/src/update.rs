//! Background GitHub Releases update checker and verified asset downloader.
//!
//! Checks `https://api.github.com/repos/NikGob/music.nikgob/releases/latest`
//! shortly after startup and once per hour while online. Uses `If-None-Match`
//! ETag caching so unchanged releases return `304 Not Modified` with negligible
//! bandwidth and zero rate-limit pressure.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nikgob_core::i18n::update_in;
use nikgob_view::{Command, InstallUpdateRequest, ReleaseOffer, ToastKind, UpdateStatus};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{Later, Worker};

const DEFAULT_API_URL: &str = "https://api.github.com/repos/NikGob/music.nikgob/releases/latest";
/// Wait after startup so boot latency and initial playback are never affected.
const STARTUP_DELAY: Duration = Duration::from_secs(15);
/// Hourly check interval matching the user's requested cadence.
const CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// Backoff after a failed automatic check before trying again.
const ERROR_BACKOFF: Duration = Duration::from_secs(15 * 60);
/// Hard cap on downloaded release binary size (256 MiB).
const MAX_ASSET_BYTES: u64 = 256 * 1024 * 1024;
/// Minimum interval between progress UI publications during download.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(180);

const META_ETAG: &str = "updater.github.etag";
const META_SKIPPED: &str = "updater.skipped_version";
const META_LAST_CHECK: &str = "updater.last_check_unix";

/// Runtime state for the update checker.
pub(crate) struct Updater {
    started_at: Instant,
    last_check: Option<Instant>,
    last_failed: bool,
    checking: bool,
    downloading: bool,
    etag: Option<String>,
    skipped_version: Option<String>,
    /// Releases already announced by the background checker in this session.
    notified_versions: HashSet<String>,
    install_req_id: u64,
    /// Last `(version, html_url)` sent to the platform installer so an explicit
    /// "Open release" action on an install-error toast can open GitHub even
    /// after `status` transitions to `UpdateStatus::Error`.
    last_install_fallback: Option<(String, String)>,
    /// Verified manifest SHA-256 of the downloaded update file `(version, sha256)`.
    ready_sha256: Option<(String, String)>,
    api_url: String,
    updates_dir: PathBuf,
}

impl Updater {
    pub(crate) fn new(updates_dir: PathBuf, etag: Option<String>, skipped_version: Option<String>) -> Self {
        Self {
            started_at: Instant::now(),
            last_check: None,
            last_failed: false,
            checking: false,
            downloading: false,
            etag,
            skipped_version,
            notified_versions: HashSet::new(),
            install_req_id: 0,
            last_install_fallback: None,
            ready_sha256: None,
            api_url: DEFAULT_API_URL.to_owned(),
            updates_dir,
        }
    }

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn with_api_url(mut self, url: impl Into<String>) -> Self {
        self.api_url = url.into();
        self
    }

    fn due_for_auto_check(&self, now: Instant) -> bool {
        if self.checking || self.downloading {
            return false;
        }
        match self.last_check {
            None => now.saturating_duration_since(self.started_at) >= STARTUP_DELAY,
            Some(prev) => {
                let wait = if self.last_failed { ERROR_BACKOFF } else { CHECK_INTERVAL };
                now.saturating_duration_since(prev) >= wait
            }
        }
    }
}

/// Target platform asset selection rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum PlatformKind {
    WindowsX64,
    AndroidArm64,
    LinuxX64,
    LinuxArm64Daemon,
    Other,
}

impl PlatformKind {
    pub const fn current() -> Self {
        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            Self::WindowsX64
        }
        #[cfg(all(target_os = "android", target_arch = "aarch64"))]
        {
            Self::AndroidArm64
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            Self::LinuxX64
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            Self::LinuxArm64Daemon
        }
        #[cfg(not(any(
            all(target_os = "windows", target_arch = "x86_64"),
            all(target_os = "android", target_arch = "aarch64"),
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64"),
        )))]
        {
            Self::Other
        }
    }

    pub const fn can_auto_install(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::AndroidArm64)
    }

    pub const fn auto_install_after_download(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::AndroidArm64)
    }

    fn matches_asset(self, name: &str) -> bool {
        let lower = name.to_ascii_lowercase();
        match self {
            Self::WindowsX64 => {
                lower.starts_with("music.nikgob-") && lower.ends_with(".exe") && !lower.contains("-dev")
            }
            Self::AndroidArm64 => {
                lower.starts_with("music.nikgob-") && lower.ends_with("-android-arm64.apk")
            }
            Self::LinuxX64 => {
                lower.starts_with("music.nikgob-") && lower.ends_with("-linux-x86_64.tar.gz")
            }
            Self::LinuxArm64Daemon => {
                lower.starts_with("nikgobd-") && lower.ends_with("-linux-aarch64.tar.gz")
            }
            Self::Other => false,
        }
    }

    fn validate_magic(self, bytes: &[u8]) -> bool {
        match self {
            Self::WindowsX64 => bytes.len() >= 2 && bytes[0] == b'M' && bytes[1] == b'Z',
            Self::AndroidArm64 => bytes.len() >= 2 && bytes[0] == b'P' && bytes[1] == b'K',
            Self::LinuxX64 | Self::LinuxArm64Daemon => {
                bytes.len() >= 2 && bytes[0] == 0x1F && bytes[1] == 0x8B
            }
            Self::Other => !bytes.is_empty(),
        }
    }
}

/// Parsed semver triple with optional prerelease tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SemVer {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    pub pre: Option<String>,
}

impl SemVer {
    pub fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim().trim_start_matches(['v', 'V']);
        let (core, pre) = match trimmed.split_once('-') {
            Some((c, p)) => (c, Some(p.split('+').next().unwrap_or(p).to_owned())),
            None => (trimmed.split('+').next().unwrap_or(trimmed), None),
        };
        let mut parts = core.split('.');
        let major = parts.next()?.parse::<u64>().ok()?;
        let minor = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        let patch = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        Some(Self { major, minor, patch, pre })
    }
}

impl Ord for SemVer {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.major, self.minor, self.patch)
            .cmp(&(other.major, other.minor, other.patch))
            .then_with(|| match (&self.pre, &other.pre) {
                (None, None) => Ordering::Equal,
                (None, Some(_)) => Ordering::Greater,
                (Some(_), None) => Ordering::Less,
                (Some(a), Some(b)) => a.cmp(b),
            })
    }
}

impl PartialOrd for SemVer {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Returns true if `candidate` is strictly newer than `current`.
pub fn is_newer_version(current: &str, candidate: &str) -> bool {
    match (SemVer::parse(current), SemVer::parse(candidate)) {
        (Some(cur), Some(cand)) => cand > cur,
        _ => false,
    }
}

/// Parses a standard `sha256sum` manifest (`<64-hex>  <filename>`) and looks up `asset_name`.
pub fn parse_sha256_manifest(manifest: &str, asset_name: &str) -> Option<String> {
    let want = asset_name.trim().to_ascii_lowercase();
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(hash) = parts.next() else { continue };
        let Some(file) = parts.next() else { continue };
        let file = file.trim_start_matches('*');
        let base = Path::new(file).file_name().and_then(|n| n.to_str()).unwrap_or(file);
        if hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && base.to_ascii_lowercase() == want {
            return Some(hash.to_ascii_lowercase());
        }
    }
    None
}

#[derive(Debug, Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<GithubAsset>,
}

#[derive(Debug, Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

#[derive(Debug)]
enum CheckOutcome {
    NotModified,
    UpToDate { etag: Option<String> },
    Available { offer: ReleaseOffer, etag: Option<String> },
}

const ALLOWED_ASSET_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
    "github-releases.githubusercontent.com",
];

fn extract_scheme_and_host(url: &str) -> Option<(&str, &str)> {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (scheme, rest) = trimmed.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        after_open.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    (!host.is_empty()).then_some((scheme, host))
}

fn is_loopback_http(url: &str) -> bool {
    let Some((scheme, host)) = extract_scheme_and_host(url) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("http")
        && (host == "127.0.0.1" || host == "::1" || host.eq_ignore_ascii_case("localhost"))
}

/// Validates a GitHub release page URL (`https://github.com/...`).
pub(crate) fn is_allowed_release_html_url(url: &str) -> bool {
    let Some((scheme, host)) = extract_scheme_and_host(url) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("https") && host.eq_ignore_ascii_case("github.com")
}

/// Validates a GitHub release asset or checksum manifest download URL
/// (`https://` on GitHub release hosts; loopback HTTP allowed only under tests).
pub(crate) fn is_allowed_asset_url(url: &str) -> bool {
    if cfg!(test) && is_loopback_http(url) {
        return true;
    }
    let Some((scheme, host)) = extract_scheme_and_host(url) else {
        return false;
    };
    scheme.eq_ignore_ascii_case("https")
        && ALLOWED_ASSET_HOSTS.iter().any(|allowed| host.eq_ignore_ascii_case(allowed))
}

fn redirect_policy_for_updates() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let next = attempt.url().as_str();
        let is_github_api = extract_scheme_and_host(next)
            .is_some_and(|(s, h)| s.eq_ignore_ascii_case("https") && h.eq_ignore_ascii_case("api.github.com"));
        if is_github_api || is_allowed_asset_url(next) {
            attempt.follow()
        } else {
            attempt.error("refused redirect to untrusted update host")
        }
    })
}

fn build_client(current_version: &str) -> Result<reqwest::Client, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("music.nikgob/{current_version}"))
        .connect_timeout(Duration::from_secs(12))
        .timeout(Duration::from_secs(30))
        .redirect(redirect_policy_for_updates())
        .build()
        .map_err(|e| format!("http client: {e}"))
}

fn build_download_client(current_version: &str) -> Result<reqwest::Client, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("music.nikgob/{current_version}"))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(10 * 60))
        .redirect(redirect_policy_for_updates())
        .build()
        .map_err(|e| format!("http client: {e}"))
}

async fn fetch_latest_release(
    api_url: &str,
    current_version: &str,
    etag: Option<&str>,
    platform: PlatformKind,
) -> Result<CheckOutcome, String> {
    let client = build_client(current_version)?;
    let mut req = client.get(api_url).header("Accept", "application/vnd.github+json");
    if let Some(tag) = etag.filter(|s| !s.is_empty()) {
        req = req.header("If-None-Match", tag);
    }
    let res = req.send().await.map_err(|e| format!("request failed: {e}"))?;
    if res.status() == reqwest::StatusCode::NOT_MODIFIED {
        return Ok(CheckOutcome::NotModified);
    }
    if !res.status().is_success() {
        return Err(format!("GitHub API HTTP {}", res.status().as_u16()));
    }
    let new_etag = res
        .headers()
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let rel: GithubRelease = res.json().await.map_err(|e| format!("invalid release JSON: {e}"))?;
    if rel.draft || rel.prerelease {
        return Ok(CheckOutcome::UpToDate { etag: new_etag });
    }
    let version = rel.tag_name.trim().trim_start_matches(['v', 'V']).to_owned();
    if !is_newer_version(current_version, &version) {
        return Ok(CheckOutcome::UpToDate { etag: new_etag });
    }

    if !is_allowed_release_html_url(&rel.html_url) {
        return Err("untrusted release html_url".to_owned());
    }

    let matched = rel
        .assets
        .iter()
        .find(|a| platform.matches_asset(&a.name) && is_allowed_asset_url(&a.browser_download_url));
    let mut sha256 = None;
    if let Some(asset) = matched {
        if let Some(sums) = rel
            .assets
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt") && is_allowed_asset_url(&a.browser_download_url))
        {
            if let Ok(r) = client.get(&sums.browser_download_url).send().await
                && r.status().is_success()
                && let Ok(text) = r.text().await
            {
                sha256 = parse_sha256_manifest(&text, &asset.name);
            }
        }
    }

    let notes = rel
        .body
        .unwrap_or_default()
        .trim()
        .chars()
        .take(2_500)
        .collect::<String>();

    let can_auto = can_auto_install_on(
        platform,
        std::env::current_exe().ok().as_deref(),
    );
    let offer = ReleaseOffer {
        version,
        tag: rel.tag_name,
        notes,
        html_url: rel.html_url,
        asset_name: matched.map(|a| a.name.clone()),
        asset_url: matched.map(|a| a.browser_download_url.clone()),
        asset_size: matched.map(|a| a.size),
        can_auto_install: matched.is_some() && sha256.is_some() && can_auto,
        sha256,
    };
    Ok(CheckOutcome::Available { offer, etag: new_etag })
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn sanitize_asset_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("update.bin");
    base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect()
}

fn extract_asset_version(name: &str) -> Option<&str> {
    let rest = name
        .strip_prefix("music.nikgob-")
        .or_else(|| name.strip_prefix("nikgobd-"))?;
    let end = [
        ".exe",
        "-android-",
        "-linux-",
        "-nixos-",
        "-webos.",
        ".apk",
        ".tar.",
        ".pkg.",
    ]
    .iter()
    .filter_map(|suffix| rest.find(suffix))
    .min()
    .unwrap_or(rest.len());
    let ver = &rest[..end];
    SemVer::parse(ver).map(|_| ver)
}

/// Removes leftover `.part` downloads and already-installed (or older) update
/// packages from `updates_dir` so old APKs/binaries do not accumulate on disk.
fn cleanup_stale_updates(dir: &Path, current_version: &str) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let stale = name.ends_with(".part")
            || (name.starts_with("nikgob-update-") && name.ends_with(".ps1"))
            || extract_asset_version(name).is_some_and(|v| !is_newer_version(current_version, v));
        if stale {
            let _ = std::fs::remove_file(&path);
        }
    }
}

fn should_keep_existing_status(current: &UpdateStatus, incoming_version: &str) -> bool {
    match current {
        UpdateStatus::Downloading { version, .. } | UpdateStatus::ReadyToInstall { version, .. } => {
            version == incoming_version
        }
        _ => false,
    }
}

/// Returns true when the running binary lives in an immutable NixOS `/nix/store/`
/// path where in-place binary replacement cannot work.
fn is_nixos_store_exe(exe: &Path) -> bool {
    let normalized = exe.to_string_lossy().replace('\\', "/");
    normalized.starts_with("/nix/store/")
}

fn can_auto_install_on(platform: PlatformKind, current_exe: Option<&Path>) -> bool {
    if current_exe.is_some_and(is_nixos_store_exe) {
        return false;
    }
    platform.can_auto_install()
}

/// Whether `request_platform_install` should pop the working "Applying update…"
/// toast immediately. On Desktop (Windows), `updater::apply` runs synchronously
/// on the next frame and either quits immediately (`Restarting`) or reports
/// `UpdateInstallFailed`, so popping a sticky working toast beforehand causes
/// false spinners when applying fails or opens an external URL.
fn should_show_applying_toast(platform: PlatformKind, has_local_file: bool) -> bool {
    has_local_file && matches!(platform, PlatformKind::AndroidArm64)
}

fn clear_applying_toasts(state: &mut nikgob_view::ViewState, applying_text: &str) {
    state
        .toasts
        .retain(|t| !(t.kind == ToastKind::Working && t.text == applying_text));
}

fn should_notify_available(manual: bool, skipped: bool, already_notified: bool) -> bool {
    !manual && !skipped && !already_notified
}

fn make_available_toast(locale: nikgob_core::i18n::Locale, version: &str) -> (String, (String, Command)) {
    let u = update_in(locale);
    (
        format!("{} v{version}", u.title),
        (u.download_btn.to_owned(), Command::StartUpdateDownload),
    )
}

impl Worker {
    pub(crate) fn init_updater_state(&mut self) {
        let current_version = self.state.read().update.current_version.clone();
        cleanup_stale_updates(&self.updater.updates_dir, &current_version);
        let skipped = self.updater.skipped_version.clone();
        let last_checked = self
            .lib
            .meta_value(META_LAST_CHECK)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok());
        self.publish(|s| {
            s.update.skipped_version = skipped;
            s.update.last_checked_unix = last_checked;
        });
    }

    /// Periodic hook invoked on the worker's 5-second tick.
    pub(crate) fn updater_tick(&mut self) {
        if self.effective_offline() || self.effective_low_bandwidth() || nikgob_view::dev::profile() {
            return;
        }
        if !self.updater.due_for_auto_check(Instant::now()) {
            return;
        }
        self.check_for_updates(false);
    }

    pub(crate) fn check_for_updates(&mut self, manual: bool) {
        if self.updater.checking || self.updater.downloading {
            return;
        }
        if self.effective_offline() {
            if manual {
                let msg = update_in(self.locale()).offline;
                self.toast_err(msg, None);
            }
            return;
        }
        self.updater.checking = true;
        self.updater.last_check = Some(Instant::now());
        let api_url = self.updater.api_url.clone();
        let etag = if manual { None } else { self.updater.etag.clone() };
        let current = self.state.read().update.current_version.clone();
        if manual {
            self.publish(|s| {
                s.update.dismissed_for_session = false;
                s.update.status = UpdateStatus::Checking;
            });
        }
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let result = fetch_latest_release(&api_url, &current, etag.as_deref(), PlatformKind::current()).await;
            let checked_at = unix_now();
            let _ = later.send(Later::new("update check", move |w| {
                w.on_update_checked(manual, checked_at, result);
            }));
        });
    }

    fn on_update_checked(&mut self, manual: bool, checked_at: i64, result: Result<CheckOutcome, String>) {
        self.updater.checking = false;
        let _ = self.lib.set_meta_value(META_LAST_CHECK, &checked_at.to_string());
        match result {
            Ok(CheckOutcome::NotModified) => {
                self.updater.last_failed = false;
                self.publish(|s| {
                    s.update.last_checked_unix = Some(checked_at);
                    if manual && matches!(s.update.status, UpdateStatus::Checking) {
                        s.update.status = UpdateStatus::UpToDate;
                    }
                });
                if manual {
                    let msg = update_in(self.locale()).up_to_date;
                    self.toast_info(msg, None);
                }
            }
            Ok(CheckOutcome::UpToDate { etag }) => {
                self.updater.last_failed = false;
                if let Some(tag) = etag {
                    let _ = self.lib.set_meta_value(META_ETAG, &tag);
                    self.updater.etag = Some(tag);
                }
                self.publish(|s| {
                    s.update.last_checked_unix = Some(checked_at);
                    s.update.status = UpdateStatus::UpToDate;
                });
                if manual {
                    let msg = update_in(self.locale()).up_to_date;
                    self.toast_info(msg, None);
                }
            }
            Ok(CheckOutcome::Available { offer, etag }) => {
                self.updater.last_failed = false;
                // Keep available-release ETag in memory only; clear any persisted
                // UpToDate ETag so restarting the player still re-offers the update
                // instead of receiving 304 into Idle state.
                let _ = self.lib.set_meta_value(META_ETAG, "");
                self.updater.etag = etag;
                log::info!("updater: newer release {} found ({})", offer.version, offer.html_url);
                let skipped_this = !manual && self.updater.skipped_version.as_deref() == Some(offer.version.as_str());
                let notify = should_notify_available(
                    manual,
                    skipped_this,
                    self.updater.notified_versions.contains(&offer.version),
                );
                if notify {
                    self.updater.notified_versions.insert(offer.version.clone());
                }
                let available_toast = notify.then(|| make_available_toast(self.locale(), &offer.version));
                self.publish(|s| {
                    s.update.last_checked_unix = Some(checked_at);
                    if manual {
                        s.update.dismissed_for_session = false;
                        if s.update.skipped_version.as_deref() == Some(offer.version.as_str()) {
                            s.update.skipped_version = None;
                        }
                    } else if skipped_this {
                        // Keep the offer stored while the skipped version remains suppressed.
                    }
                    if !should_keep_existing_status(&s.update.status, &offer.version) {
                        s.update.status = UpdateStatus::Available(offer);
                    }
                });
                if let Some((text, action)) = available_toast {
                    self.toast_info(text, Some(action));
                }
            }
            Err(err) => {
                self.updater.last_failed = true;
                log::warn!("updater: check failed: {err}");
                self.publish(|s| {
                    s.update.last_checked_unix = Some(checked_at);
                    if manual {
                        s.update.status = UpdateStatus::Error(err.clone());
                    }
                });
                if manual {
                    let prefix = update_in(self.locale()).failed_prefix;
                    self.toast_err(format!("{prefix}: {err}"), None);
                }
            }
        }
    }

    pub(crate) fn dismiss_update(&mut self, skip_version: bool) {
        let skipped = if skip_version {
            match &self.state.read().update.status {
                UpdateStatus::Available(offer) => Some(offer.version.clone()),
                UpdateStatus::ReadyToInstall { version, .. } => Some(version.clone()),
                _ => None,
            }
        } else {
            None
        };
        if let Some(ver) = &skipped {
            let _ = self.lib.set_meta_value(META_SKIPPED, ver);
            self.updater.skipped_version = Some(ver.clone());
        }
        self.publish(|s| {
            s.update.dismissed_for_session = true;
            if let Some(ver) = skipped {
                s.update.skipped_version = Some(ver);
            }
        });
    }

    pub(crate) fn start_update_download(&mut self) {
        if self.updater.downloading {
            return;
        }
        let status = self.state.read().update.status.clone();
        let offer = match status {
            UpdateStatus::Available(o) => o,
            UpdateStatus::ReadyToInstall { .. } => {
                self.install_ready_update();
                return;
            }
            _ => return,
        };
        if self.effective_offline() {
            let msg = update_in(self.locale()).offline;
            self.toast_err(msg, None);
            return;
        }
        if !offer.can_auto_install {
            self.request_platform_install(offer.version, None, offer.html_url, None);
            return;
        }
        let (Some(url), Some(name), Some(expected_sha)) = (
            offer.asset_url.clone(),
            offer.asset_name.clone(),
            offer.sha256.clone(),
        ) else {
            self.request_platform_install(offer.version, None, offer.html_url, None);
            return;
        };
        if !is_allowed_asset_url(&url) {
            log::warn!("updater: refused untrusted asset url");
            self.request_platform_install(offer.version, None, offer.html_url, None);
            return;
        }

        self.updater.downloading = true;
        let current = self.state.read().update.current_version.clone();
        let dest_dir = self.updater.updates_dir.clone();
        let file_name = sanitize_asset_filename(&name);
        let version = offer.version.clone();
        let total = offer.asset_size;
        let html_url = offer.html_url.clone();
        let later = self.later_tx.clone();

        self.publish(|s| {
            s.update.dismissed_for_session = false;
            s.update.status = UpdateStatus::Downloading {
                version: version.clone(),
                received: 0,
                total,
            };
        });

        self.streaming.rt.spawn(async move {
            let res = download_and_verify(
                &url,
                &current,
                &dest_dir,
                &file_name,
                &expected_sha,
                PlatformKind::current(),
                &version,
                total,
                &later,
            )
            .await;
            let _ = later.send(Later::new("update download done", move |w| {
                w.updater.downloading = false;
                match res {
                    Ok(path) => {
                        log::info!("updater: downloaded {} to {}", version, path.display());
                        let auto_install = PlatformKind::current().auto_install_after_download();
                        w.updater.ready_sha256 = Some((version.clone(), expected_sha.clone()));
                        w.publish(|s| {
                            s.update.status = UpdateStatus::ReadyToInstall {
                                version: version.clone(),
                                file_path: path.clone(),
                                html_url: html_url.clone(),
                            };
                        });
                        if auto_install {
                            w.request_platform_install(version, Some(path), html_url, Some(expected_sha));
                        }
                    }
                    Err(err) => {
                        log::warn!("updater: download failed: {err}");
                        let prefix = update_in(w.locale()).failed_prefix;
                        w.publish(|s| {
                            s.update.status = UpdateStatus::Error(err.clone());
                        });
                        w.toast_err(format!("{prefix}: {err}"), None);
                    }
                }
            }));
        });
    }

    pub(crate) fn install_ready_update(&mut self) {
        let ready = match self.state.read().update.status.clone() {
            UpdateStatus::ReadyToInstall { version, file_path, html_url } => {
                let sha256 = self
                    .updater
                    .ready_sha256
                    .as_ref()
                    .filter(|(v, _)| v == &version)
                    .map(|(_, h)| h.clone());
                Some((version, Some(file_path), html_url, sha256))
            }
            UpdateStatus::Available(offer) => Some((offer.version, None, offer.html_url, None)),
            UpdateStatus::Error(_) => self
                .updater
                .last_install_fallback
                .clone()
                .map(|(version, html_url)| (version, None, html_url, None)),
            _ => None,
        };
        let Some((version, file_path, fallback_url, sha256)) = ready else { return };
        self.request_platform_install(version, file_path, fallback_url, sha256);
    }

    pub(crate) fn update_install_failed(&mut self, reason: String) {
        log::warn!("updater: platform install failed: {reason}");
        let fallback = match self.state.read().update.status.clone() {
            UpdateStatus::ReadyToInstall { version, html_url, .. } => Some((version, html_url)),
            UpdateStatus::Available(offer) => Some((offer.version, offer.html_url)),
            _ => self.updater.last_install_fallback.clone(),
        };
        if fallback.is_some() {
            self.updater.last_install_fallback = fallback.clone();
        }
        let u = update_in(self.locale());
        let applying = u.applying_toast;
        let err_msg = format!("{}: {reason}", u.failed_prefix);
        let action = fallback
            .filter(|(_, url)| is_allowed_release_html_url(url))
            .map(|_| (u.open_release_btn.to_owned(), Command::InstallReadyUpdate));
        self.publish(|s| {
            clear_applying_toasts(s, applying);
            s.update.status = UpdateStatus::Error(reason);
        });
        self.push_toast(ToastKind::Error, err_msg, action, None, true);
    }

    fn request_platform_install(
        &mut self,
        version: String,
        file_path: Option<PathBuf>,
        fallback_url: String,
        sha256: Option<String>,
    ) {
        self.updater.install_req_id = self.updater.install_req_id.wrapping_add(1).max(1);
        self.updater.last_install_fallback = Some((version.clone(), fallback_url.clone()));
        let show_applying = should_show_applying_toast(PlatformKind::current(), file_path.is_some());
        let req = InstallUpdateRequest {
            id: self.updater.install_req_id,
            version,
            file_path,
            fallback_url,
            sha256,
        };
        let applying = update_in(self.locale()).applying_toast;
        self.publish(|s| {
            s.install_update = Some(req);
        });
        if show_applying {
            self.toast_work(applying, None);
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_and_verify(
    url: &str,
    current_version: &str,
    dest_dir: &Path,
    file_name: &str,
    expected_sha256: &str,
    platform: PlatformKind,
    version: &str,
    expected_total: Option<u64>,
    later: &crossbeam_channel::Sender<Later>,
) -> Result<PathBuf, String> {
    use std::io::Write;

    if !is_allowed_asset_url(url) {
        return Err("refused untrusted update download URL".to_owned());
    }
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("create updates dir: {e}"))?;
    let part_path = dest_dir.join(format!("{file_name}.part"));
    let final_path = dest_dir.join(file_name);

    let client = build_download_client(current_version)?;
    let mut res = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("download request: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("download HTTP {}", res.status().as_u16()));
    }
    let total = res.content_length().or(expected_total);
    if let Some(len) = total
        && len > MAX_ASSET_BYTES
    {
        return Err(format!("asset too large ({len} bytes)"));
    }

    let mut file = std::fs::File::create(&part_path).map_err(|e| format!("create temp file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(8);
    let mut received: u64 = 0;
    let mut last_pub = Instant::now();

    let write_res: Result<(), String> = async {
        while let Some(chunk) = res.chunk().await.map_err(|e| format!("read chunk: {e}"))? {
            received = received.saturating_add(chunk.len() as u64);
            if received > MAX_ASSET_BYTES {
                return Err("downloaded file exceeded maximum allowed size".to_owned());
            }
            if header.len() < 8 {
                let need = 8 - header.len();
                header.extend_from_slice(&chunk[..chunk.len().min(need)]);
            }
            hasher.update(&chunk);
            file.write_all(&chunk).map_err(|e| format!("write chunk: {e}"))?;
            if last_pub.elapsed() >= PROGRESS_THROTTLE {
                last_pub = Instant::now();
                let ver = version.to_owned();
                let _ = later.send(Later::new("update progress", move |w| {
                    w.publish(|s| {
                        s.update.status = UpdateStatus::Downloading {
                            version: ver,
                            received,
                            total,
                        };
                    });
                }));
            }
        }
        file.flush().map_err(|e| format!("flush: {e}"))?;
        Ok(())
    }
    .await;

    drop(file);
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&part_path);
        return Err(err);
    }

    if !platform.validate_magic(&header) {
        let _ = std::fs::remove_file(&part_path);
        return Err("downloaded file failed binary header check".to_owned());
    }

    let actual = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    if !actual.eq_ignore_ascii_case(expected_sha256) {
        let _ = std::fs::remove_file(&part_path);
        return Err("SHA-256 checksum mismatch".to_owned());
    }

    if final_path.exists() {
        let _ = std::fs::remove_file(&final_path);
    }
    std::fs::rename(&part_path, &final_path).map_err(|e| {
        let _ = std::fs::remove_file(&part_path);
        format!("finalize update file: {e}")
    })?;
    Ok(final_path)
}

pub(crate) fn load_updater_meta(lib: &nikgob_library::Library) -> (Option<String>, Option<String>) {
    let etag = lib.meta_value(META_ETAG).ok().flatten().filter(|s| !s.is_empty());
    let skipped = lib.meta_value(META_SKIPPED).ok().flatten().filter(|s| !s.is_empty());
    (etag, skipped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[test]
    fn semver_ordering_and_prefixes() {
        assert!(is_newer_version("0.1.7", "0.1.8"));
        assert!(is_newer_version("0.1.7", "v0.2.0"));
        assert!(is_newer_version("0.1.7-rc.1", "0.1.7"));
        assert!(!is_newer_version("0.1.7", "0.1.7"));
        assert!(!is_newer_version("0.1.7", "0.1.6"));
        assert!(!is_newer_version("0.1.7", "0.1.7-beta.1"));
        assert!(!is_newer_version("0.1.7", "invalid"));
    }

    #[test]
    fn asset_matching_and_magic_checks() {
        assert!(PlatformKind::WindowsX64.matches_asset("music.nikgob-0.1.8.exe"));
        assert!(!PlatformKind::WindowsX64.matches_asset("music.nikgob-0.1.8-dev.exe"));
        assert!(PlatformKind::AndroidArm64.matches_asset("music.nikgob-0.1.8-android-arm64.apk"));
        assert!(PlatformKind::LinuxX64.matches_asset("music.nikgob-0.1.8-linux-x86_64.tar.gz"));
        assert!(PlatformKind::LinuxArm64Daemon.matches_asset("nikgobd-0.1.8-linux-aarch64.tar.gz"));
        assert!(PlatformKind::WindowsX64.validate_magic(b"MZ\x90\x00"));
        assert!(!PlatformKind::WindowsX64.validate_magic(b"<html>"));
        assert!(PlatformKind::AndroidArm64.validate_magic(b"PK\x03\x04"));
    }

    #[test]
    fn sha256_manifest_parses_standard_and_binary_lines() {
        let sum = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let manifest = format!(
            "# comment\n{sum}  *music.nikgob-0.1.8.exe\nfedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210  music.nikgob-0.1.8-android-arm64.apk\n"
        );
        assert_eq!(parse_sha256_manifest(&manifest, "music.nikgob-0.1.8.exe").as_deref(), Some(sum));
        assert_eq!(parse_sha256_manifest(&manifest, "missing.exe"), None);
    }

    #[tokio::test]
    async fn github_check_handles_304_and_newer_release_with_checksum() {
        let server = MockServer::start().await;
        let payload = b"MZfake-exe-payload-for-test";
        let sum = Sha256::digest(payload).iter().map(|b| format!("{b:02x}")).collect::<String>();

        Mock::given(method("GET"))
            .and(path("/releases/latest"))
            .and(header("If-None-Match", "\"etag-1\""))
            .respond_with(ResponseTemplate::new(304))
            .mount(&server)
            .await;

        let url = format!("{}/releases/latest", server.uri());
        let not_mod = fetch_latest_release(&url, "0.1.7", Some("\"etag-1\""), PlatformKind::WindowsX64)
            .await
            .unwrap();
        assert!(matches!(not_mod, CheckOutcome::NotModified));

        let body = serde_json::json!({
            "tag_name": "v0.1.8",
            "draft": false,
            "prerelease": false,
            "body": "Bug fixes and speedups.",
            "html_url": "https://github.com/NikGob/music.nikgob/releases/tag/v0.1.8",
            "assets": [
                {
                    "name": "music.nikgob-0.1.8.exe",
                    "browser_download_url": format!("{}/dl/music.nikgob-0.1.8.exe", server.uri()),
                    "size": payload.len()
                },
                {
                    "name": "SHA256SUMS.txt",
                    "browser_download_url": format!("{}/dl/SHA256SUMS.txt", server.uri()),
                    "size": 100
                }
            ]
        });

        Mock::given(method("GET"))
            .and(path("/releases/latest"))
            .respond_with(
                ResponseTemplate::new(200)
                    .insert_header("ETag", "\"etag-2\"")
                    .set_body_json(body),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/dl/SHA256SUMS.txt"))
            .respond_with(
                ResponseTemplate::new(200).set_body_string(format!("{sum}  music.nikgob-0.1.8.exe\n")),
            )
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/dl/music.nikgob-0.1.8.exe"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(payload.to_vec()))
            .mount(&server)
            .await;

        let res = fetch_latest_release(&url, "0.1.7", None, PlatformKind::WindowsX64)
            .await
            .unwrap();
        let CheckOutcome::Available { offer, etag } = res else {
            panic!("expected Available");
        };
        assert_eq!(offer.version, "0.1.8");
        assert_eq!(etag.as_deref(), Some("\"etag-2\""));
        assert_eq!(offer.sha256.as_deref(), Some(sum.as_str()));
        assert!(offer.can_auto_install);

        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let saved = download_and_verify(
            offer.asset_url.as_deref().unwrap(),
            "0.1.7",
            dir.path(),
            offer.asset_name.as_deref().unwrap(),
            offer.sha256.as_deref().unwrap(),
            PlatformKind::WindowsX64,
            &offer.version,
            offer.asset_size,
            &tx,
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(&saved).unwrap(), payload);
    }

    #[tokio::test]
    async fn missing_checksum_disables_auto_install() {
        let server = MockServer::start().await;
        let body = serde_json::json!({
            "tag_name": "v0.1.9",
            "draft": false,
            "prerelease": false,
            "body": "No checksum manifest",
            "html_url": "https://github.com/NikGob/music.nikgob/releases/tag/v0.1.9",
            "assets": [{
                "name": "music.nikgob-0.1.9.exe",
                "browser_download_url": format!("{}/dl/music.nikgob-0.1.9.exe", server.uri()),
                "size": 1024
            }]
        });
        Mock::given(method("GET"))
            .and(path("/releases/latest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(&server)
            .await;
        let url = format!("{}/releases/latest", server.uri());
        let res = fetch_latest_release(&url, "0.1.7", None, PlatformKind::WindowsX64)
            .await
            .unwrap();
        let CheckOutcome::Available { offer, .. } = res else {
            panic!("expected Available");
        };
        assert!(offer.sha256.is_none());
        assert!(!offer.can_auto_install);
    }

    #[test]
    fn cleanup_stale_updates_deletes_installed_older_and_part_files_only() {
        let dir = tempfile::tempdir().unwrap();
        let old_apk = dir.path().join("music.nikgob-0.1.7-android-arm64.apk");
        let cur_apk = dir.path().join("music.nikgob-0.1.8-android-arm64.apk");
        let rc_apk = dir.path().join("music.nikgob-0.1.8-rc.1-android-arm64.apk");
        let newer_apk = dir.path().join("music.nikgob-0.1.9-android-arm64.apk");
        let part_file = dir.path().join("music.nikgob-0.1.9-android-arm64.apk.part");
        let unrelated = dir.path().join("notes.txt");
        for p in [&old_apk, &cur_apk, &rc_apk, &newer_apk, &part_file, &unrelated] {
            std::fs::write(p, b"x").unwrap();
        }
        cleanup_stale_updates(dir.path(), "0.1.8");
        assert!(!old_apk.exists());
        assert!(!cur_apk.exists());
        assert!(!rc_apk.exists());
        assert!(!part_file.exists());
        assert!(newer_apk.exists(), "newer downloaded update must be kept");
        assert!(unrelated.exists(), "unrelated files must not be deleted");
    }

    #[test]
    fn hourly_check_preserves_ready_or_downloading_status_for_same_version() {
        let ready = UpdateStatus::ReadyToInstall {
            version: "0.1.8".into(),
            file_path: PathBuf::from("music.nikgob-0.1.8.exe"),
            html_url: "https://example.invalid".into(),
        };
        assert!(should_keep_existing_status(&ready, "0.1.8"));
        assert!(!should_keep_existing_status(&ready, "0.1.9"));

        let downloading = UpdateStatus::Downloading {
            version: "0.1.8".into(),
            received: 100,
            total: Some(1000),
        };
        assert!(should_keep_existing_status(&downloading, "0.1.8"));
        assert!(!should_keep_existing_status(&downloading, "0.1.9"));

        assert!(!should_keep_existing_status(&UpdateStatus::Idle, "0.1.8"));
    }

    #[test]
    fn auto_install_after_download_is_enabled_on_windows_and_android() {
        assert!(PlatformKind::AndroidArm64.auto_install_after_download());
        assert!(PlatformKind::WindowsX64.auto_install_after_download());
        assert!(!PlatformKind::LinuxX64.auto_install_after_download());
        assert!(!PlatformKind::LinuxArm64Daemon.auto_install_after_download());
        assert!(!PlatformKind::Other.auto_install_after_download());
    }

    #[test]
    fn background_update_toast_is_once_per_version_and_skips_suppressed_offers() {
        assert!(should_notify_available(false, false, false));
        assert!(!should_notify_available(false, false, true));
        assert!(!should_notify_available(true, false, false));
        assert!(!should_notify_available(false, true, false));
        let (ru_text, (ru_label, ru_action)) = make_available_toast(nikgob_core::i18n::Locale::Ru, "0.2.6");
        assert_eq!(ru_text, "Доступно обновление v0.2.6");
        assert_eq!(ru_label, "Обновить");
        assert_eq!(ru_action, Command::StartUpdateDownload);
        let (en_text, (en_label, en_action)) = make_available_toast(nikgob_core::i18n::Locale::En, "0.2.6");
        assert_eq!(en_text, "Update available v0.2.6");
        assert_eq!(en_label, "Update");
        assert_eq!(en_action, Command::StartUpdateDownload);
    }

    #[test]
    fn nixos_store_exe_never_enables_auto_install() {
        let nix = Path::new("/nix/store/123456-music.nikgob-0.2.1/bin/nikgob");
        assert!(is_nixos_store_exe(nix));
        assert!(!can_auto_install_on(PlatformKind::LinuxX64, Some(nix)));
        assert!(!can_auto_install_on(PlatformKind::WindowsX64, Some(nix)));
        assert!(can_auto_install_on(
            PlatformKind::WindowsX64,
            Some(Path::new(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release\nikgob.exe"))
        ));
        assert!(can_auto_install_on(PlatformKind::AndroidArm64, None));
    }

    #[test]
    fn applying_toast_suppressed_on_desktop_and_external_open() {
        assert!(!should_show_applying_toast(PlatformKind::WindowsX64, true));
        assert!(!should_show_applying_toast(PlatformKind::WindowsX64, false));
        assert!(!should_show_applying_toast(PlatformKind::LinuxX64, false));
        assert!(!should_show_applying_toast(PlatformKind::AndroidArm64, false));
        assert!(should_show_applying_toast(PlatformKind::AndroidArm64, true));
    }

    #[test]
    fn clear_applying_toasts_removes_only_sticky_applying_toast() {
        let mut st = nikgob_view::ViewState::default();
        let applying = update_in(nikgob_core::i18n::Locale::Ru).applying_toast;
        st.toasts.push(nikgob_view::Toast {
            id: 1,
            text: applying.to_owned(),
            action: None,
            open: None,
            at: Instant::now(),
            kind: ToastKind::Working,
            long: false,
            again: 0,
        });
        st.toasts.push(nikgob_view::Toast {
            id: 2,
            text: "Другое уведомление".to_owned(),
            action: None,
            open: None,
            at: Instant::now(),
            kind: ToastKind::Info,
            long: false,
            again: 0,
        });
        clear_applying_toasts(&mut st, applying);
        assert_eq!(st.toasts.len(), 1);
        assert_eq!(st.toasts[0].id, 2);
    }
}
