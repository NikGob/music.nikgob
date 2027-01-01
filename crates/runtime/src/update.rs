//! Background GitHub Releases update checker and verified asset downloader.
//!
//! Checks `https://api.github.com/repos/NikGob/music.nikgob/releases/latest`
//! shortly after startup and once per hour while online. Uses `If-None-Match`
//! ETag caching so unchanged releases return `304 Not Modified` with negligible
//! bandwidth and zero rate-limit pressure.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nikgob_core::i18n::update_in;
use nikgob_view::{Command, InstallUpdateRequest, ReleaseOffer, Status, ToastKind, UpdateStatus};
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
const MAX_TAR_STREAM_BYTES: u64 = 512 * 1024 * 1024;
const MAX_DAEMON_BINARY_BYTES: u64 = 128 * 1024 * 1024;
const PAUSE_DEFER_GRACE: Duration = Duration::from_secs(30);
/// Minimum interval between progress UI publications during download.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(180);

const META_ETAG: &str = "updater.github.etag";
const META_SKIPPED: &str = "updater.skipped_version";
const META_LAST_CHECK: &str = "updater.last_check_unix";

struct DeferredReady {
    version: String,
    file_path: PathBuf,
    html_url: String,
    sha256: String,
}

fn should_promote_deferred(status: Status, paused_since: Option<Instant>, now: Instant) -> bool {
    match status {
        Status::Stopped => true,
        Status::Paused => paused_since.is_some_and(|t| now.saturating_duration_since(t) >= PAUSE_DEFER_GRACE),
        Status::Playing | Status::Buffering => false,
    }
}

/// Runtime state for the update checker.
pub(crate) struct Updater {
    platform: PlatformKind,
    headless_daemon: bool,
    auto_update: bool,
    installing: bool,
    immediate_install_requested: bool,
    deferred_ready: Option<DeferredReady>,
    saved_before_check: Option<(UpdateStatus, Option<String>)>,
    paused_since: Option<Instant>,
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
    pub(crate) fn new(
        updates_dir: PathBuf,
        etag: Option<String>,
        skipped_version: Option<String>,
        headless_daemon: bool,
        auto_update: bool,
    ) -> Self {
        Self {
            platform: PlatformKind::current_for(headless_daemon),
            headless_daemon,
            auto_update,
            installing: false,
            immediate_install_requested: false,
            deferred_ready: None,
            saved_before_check: None,
            paused_since: None,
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

    fn due_for_auto_check(&self, now: Instant) -> bool {
        if self.checking || self.downloading || self.installing {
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
pub enum PlatformKind {
    WindowsX64,
    AndroidArm64,
    LinuxX64,
    LinuxX64Daemon,
    LinuxArm64Daemon,
    Other,
}

const EM_X86_64: u16 = 62;
const EM_AARCH64: u16 = 183;

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

impl PlatformKind {
    pub const fn for_os_arch(os: &str, arch: &str, headless_daemon: bool) -> Self {
        let (os, arch) = (os.as_bytes(), arch.as_bytes());
        if bytes_eq(os, b"windows") && bytes_eq(arch, b"x86_64") {
            Self::WindowsX64
        } else if bytes_eq(os, b"android") && bytes_eq(arch, b"aarch64") {
            Self::AndroidArm64
        } else if bytes_eq(os, b"linux") && bytes_eq(arch, b"x86_64") {
            if headless_daemon { Self::LinuxX64Daemon } else { Self::LinuxX64 }
        } else if bytes_eq(os, b"linux") && bytes_eq(arch, b"aarch64") {
            if headless_daemon { Self::LinuxArm64Daemon } else { Self::Other }
        } else {
            Self::Other
        }
    }

    pub const fn current_for(headless_daemon: bool) -> Self {
        Self::for_os_arch(std::env::consts::OS, std::env::consts::ARCH, headless_daemon)
    }

    pub const fn is_daemon(self) -> bool {
        matches!(self, Self::LinuxX64Daemon | Self::LinuxArm64Daemon)
    }

    pub const fn can_auto_install(self) -> bool {
        matches!(self, Self::WindowsX64 | Self::AndroidArm64 | Self::LinuxX64Daemon | Self::LinuxArm64Daemon)
    }

    pub const fn auto_install_after_download(self) -> bool {
        self.can_auto_install()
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
            Self::LinuxX64Daemon => {
                lower.starts_with("nikgobd-") && lower.ends_with("-linux-x86_64.tar.gz")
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
            Self::LinuxX64 | Self::LinuxX64Daemon | Self::LinuxArm64Daemon => {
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
        .map_err(|e| format!("http client: {}", e.without_url()))
}

fn build_download_client(current_version: &str) -> Result<reqwest::Client, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .user_agent(format!("music.nikgob/{current_version}"))
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(10 * 60))
        .redirect(redirect_policy_for_updates())
        .build()
        .map_err(|e| format!("http client: {}", e.without_url()))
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
    let res = req.send().await.map_err(|e| format!("request failed: {}", e.without_url()))?;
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
    let rel: GithubRelease = res.json().await.map_err(|e| format!("invalid release JSON: {}", e.without_url()))?;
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
    if let Some(asset) = matched
        && let Some(sums) = rel.assets.iter().find(|a| a.name.eq_ignore_ascii_case("SHA256SUMS.txt"))
    {
        if !is_allowed_asset_url(&sums.browser_download_url) {
            return Err("failed to fetch SHA256SUMS.txt: untrusted URL".into());
        }
        let failed = |e: reqwest::Error| format!("failed to fetch SHA256SUMS.txt: {}", e.without_url());
        let res = client.get(&sums.browser_download_url).send().await.map_err(failed)?;
        if !res.status().is_success() {
            return Err(format!("failed to fetch SHA256SUMS.txt: HTTP {}", res.status()));
        }
        let text = res.text().await.map_err(failed)?;
        sha256 = parse_sha256_manifest(&text, &asset.name);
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
    // The manifest can arrive after the release or be amended in place.
    let etag = if matched.is_some() && offer.sha256.is_none() { None } else { new_etag };
    Ok(CheckOutcome::Available { offer, etag })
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
            version == incoming_version || is_newer_version(incoming_version, version)
        }
        _ => false,
    }
}

/// Returns true when the running binary lives in an immutable NixOS `/nix/store/`
/// path where in-place binary replacement cannot work.
pub fn is_nixos_store_exe(exe: &Path) -> bool {
    let in_store = |p: &Path| p.to_string_lossy().replace('\\', "/").starts_with("/nix/store/");
    in_store(exe) || fs::canonicalize(exe).as_deref().is_ok_and(in_store)
}

/// Probe the executable's directory, where a staged replacement must be created.
pub fn is_executable_updatable(exe: &Path) -> bool {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if is_nixos_store_exe(exe) {
        return false;
    }
    let Some(dir) = exe.parent().filter(|dir| dir.is_dir()) else { return false };
    let seq = SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let probe = dir.join(format!(".nikgobd.writecheck.{}.{seq}", std::process::id()));
    let Ok(file) = OpenOptions::new().write(true).create_new(true).open(&probe) else { return false };
    drop(file);
    fs::remove_file(probe).is_ok()
}

fn can_auto_install_on(platform: PlatformKind, current_exe: Option<&Path>) -> bool {
    can_auto_install_on_with(platform, current_exe, is_executable_updatable)
}

fn can_auto_install_on_with(
    platform: PlatformKind,
    current_exe: Option<&Path>,
    exe_writable: impl FnOnce(&Path) -> bool,
) -> bool {
    if current_exe.is_some_and(is_nixos_store_exe) {
        return false;
    }
    if platform.is_daemon() {
        return current_exe.is_some_and(exe_writable);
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
        let auto_update = self.updater.auto_update;
        let remote_updatable = self.updater.headless_daemon
            && self.updater.platform.is_daemon()
            && can_auto_install_on(self.updater.platform, std::env::current_exe().ok().as_deref());
        let last_checked = self
            .lib
            .meta_value(META_LAST_CHECK)
            .ok()
            .flatten()
            .and_then(|v| v.parse::<i64>().ok());
        self.publish(|s| {
            s.update.remote_updatable = remote_updatable;
            s.update.auto_update = auto_update;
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
        if self.updater.checking || self.updater.downloading || self.updater.installing {
            return;
        }
        if self.effective_offline() {
            self.updater.immediate_install_requested = false;
            if manual {
                let msg = update_in(self.locale()).offline;
                let ready = matches!(self.state.read().update.status, UpdateStatus::ReadyToInstall { .. });
                if self.updater.headless_daemon && !ready {
                    self.publish(|s| s.update.status = UpdateStatus::Error(msg.to_owned()));
                }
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
            self.updater.saved_before_check = {
                let st = self.state.read();
                let update = &st.update;
                matches!(update.status, UpdateStatus::ReadyToInstall { .. })
                    .then(|| (update.status.clone(), update.deferred_version.clone()))
            };
            self.publish(|s| {
                s.update.dismissed_for_session = false;
                s.update.status = UpdateStatus::Checking;
                s.update.deferred_version = None;
            });
        }
        let later = self.later_tx.clone();
        let platform = self.updater.platform;
        let install_id = self.updater.install_req_id;
        self.streaming.rt.spawn(async move {
            let result = fetch_latest_release(&api_url, &current, etag.as_deref(), platform).await;
            let checked_at = unix_now();
            let _ = later.send(Later::new("update check", move |w| {
                // A deferred install can start while this request is in flight.
                if !w.updater.headless_daemon || install_id == w.updater.install_req_id {
                    w.on_update_checked(manual, checked_at, result);
                }
            }));
        });
    }

    fn on_update_checked(&mut self, manual: bool, checked_at: i64, result: Result<CheckOutcome, String>) {
        self.updater.checking = false;
        let saved = self.updater.saved_before_check.take();
        if self.updater.installing {
            return;
        }
        let immediate = std::mem::take(&mut self.updater.immediate_install_requested);
        let _ = self.lib.set_meta_value(META_LAST_CHECK, &checked_at.to_string());
        self.updater.last_failed = result.is_err();
        let (previous, deferred) = saved.unwrap_or_else(|| {
            let st = self.state.read();
            (st.update.status.clone(), st.update.deferred_version.clone())
        });
        let mut status = previous;
        let mut deferred = deferred;
        let mut try_install = false;
        let mut available_toast = None;
        match result {
            Ok(CheckOutcome::NotModified) => {
                if matches!(status, UpdateStatus::Checking | UpdateStatus::Idle) {
                    status = UpdateStatus::UpToDate;
                }
                try_install = true;
            }
            Ok(CheckOutcome::UpToDate { etag }) => {
                let current = self.state.read().update.current_version.clone();
                let keep = matches!(&status, UpdateStatus::ReadyToInstall { version, .. }
                    if is_newer_version(&current, version));
                try_install = keep;
                if !keep {
                    self.updater.ready_sha256 = None;
                    self.updater.deferred_ready = None;
                    deferred = None;
                    status = UpdateStatus::UpToDate;
                }
                self.updater.etag = if keep { None } else { etag };
                let _ = self.lib.set_meta_value(META_ETAG, self.updater.etag.as_deref().unwrap_or(""));
            }
            Ok(CheckOutcome::Available { offer, etag }) => {
                // A restart must re-fetch the offer instead of getting 304 into Idle.
                let _ = self.lib.set_meta_value(META_ETAG, "");
                self.updater.etag = etag;
                log::info!("updater: newer release {} found ({})", offer.version, offer.html_url);
                let skipped = self.updater.skipped_version.as_deref() == Some(offer.version.as_str());
                if should_notify_available(manual, skipped, self.updater.notified_versions.contains(&offer.version)) {
                    self.updater.notified_versions.insert(offer.version.clone());
                    available_toast = Some(make_available_toast(self.locale(), &offer.version));
                }
                let missing = matches!(&status, UpdateStatus::ReadyToInstall { file_path, .. } if !file_path.is_file());
                if !should_keep_existing_status(&status, &offer.version) || missing {
                    self.updater.deferred_ready = None;
                    self.updater.ready_sha256 = None;
                    deferred = None;
                    status = UpdateStatus::Available(offer);
                }
                try_install = true;
            }
            Err(err) => {
                log::warn!("updater: check failed: {err}");
                if manual || immediate {
                    let prefix = update_in(self.locale()).failed_prefix;
                    self.toast_err(format!("{prefix}: {err}"), None);
                    if !matches!(status, UpdateStatus::ReadyToInstall { .. }) {
                        status = UpdateStatus::Error(err);
                    }
                }
            }
        }
        if manual && matches!(status, UpdateStatus::UpToDate) {
            self.toast_info(update_in(self.locale()).up_to_date, None);
        }
        self.publish(|s| {
            s.update.last_checked_unix = Some(checked_at);
            if manual && let UpdateStatus::Available(offer) = &status
                && s.update.skipped_version.as_deref() == Some(offer.version.as_str())
            {
                s.update.skipped_version = None;
            }
            s.update.status = status;
            s.update.deferred_version = deferred;
        });
        if let Some((text, action)) = available_toast {
            self.toast_info(text, Some(action));
        }
        if try_install {
            self.apply_update_choice(immediate);
        }
    }

    /// Resume a verified download or start a new one after a check or preference change.
    fn apply_update_choice(&mut self, immediate: bool) {
        if self.updater.installing || self.updater.downloading || self.updater.checking {
            return;
        }
        let daemon = self.updater.headless_daemon;
        if !(immediate || daemon && self.updater.auto_update) {
            return;
        }
        let (supported, status) = {
            let st = self.state.read();
            (st.update.remote_updatable, st.update.status.clone())
        };
        if daemon && !supported {
            return;
        }
        match status {
            UpdateStatus::Available(offer) if offer.can_auto_install => self.start_update_download_with(immediate),
            UpdateStatus::Available(_) if immediate => {
                self.update_install_failed("Release asset or SHA-256 checksum unavailable".into());
            }
            UpdateStatus::ReadyToInstall { .. } => {
                if let Some(ready) = self.verified_ready(status) {
                    self.on_verified_update(ready, immediate);
                } else {
                    self.clear_missing_update();
                }
            }
            _ => {}
        }
    }

    fn verified_ready(&self, status: UpdateStatus) -> Option<DeferredReady> {
        let UpdateStatus::ReadyToInstall { version, file_path, html_url } = status else { return None };
        let (verified, sha256) = self.updater.ready_sha256.as_ref()?;
        if *verified != version || !file_path.is_file() {
            return None;
        }
        Some(DeferredReady { version, file_path, html_url, sha256: sha256.clone() })
    }

    fn clear_missing_update(&mut self) {
        self.updater.deferred_ready = None;
        self.updater.ready_sha256 = None;
        self.updater.saved_before_check = None;
        self.updater.etag = None;
        self.publish(|s| {
            s.update.deferred_version = None;
            s.update.status = UpdateStatus::Idle;
        });
    }

    pub(crate) fn updater_playback_poll(&mut self) {
        self.updater_on_status(self.status);
    }

    pub(crate) fn updater_on_status(&mut self, status: Status) {
        if !self.updater.headless_daemon {
            return;
        }
        let now = Instant::now();
        if status == Status::Paused {
            self.updater.paused_since.get_or_insert(now);
        } else {
            self.updater.paused_since = None;
        }
        if self.updater.auto_update && !self.updater.installing
            && should_promote_deferred(status, self.updater.paused_since, now)
            && let Some(ready) = self.updater.deferred_ready.take()
        {
            if ready.file_path.is_file() {
                self.trigger_daemon_install(ready);
            } else {
                self.clear_missing_update();
            }
        }
    }

    pub(crate) fn set_auto_update(&mut self, enabled: bool) {
        self.updater.auto_update = enabled;
        if !enabled {
            self.updater.deferred_ready = None;
            if let Some((_, deferred)) = &mut self.updater.saved_before_check {
                *deferred = None;
            }
        }
        self.publish(|s| {
            s.prefs.auto_update = enabled;
            s.update.auto_update = enabled;
            if !enabled {
                s.update.deferred_version = None;
            }
        });
        self.save_prefs();
        if enabled {
            self.apply_update_choice(false);
        }
    }

    pub(crate) fn install_update_now(&mut self) {
        if self.updater.installing {
            return;
        }
        if self.updater.headless_daemon && !self.state.read().update.remote_updatable {
            self.update_install_failed("Self-update is not supported on this device".into());
            return;
        }
        self.updater.immediate_install_requested = true;
        if let Some(ready) = self.updater.deferred_ready.take() {
            if ready.file_path.is_file() {
                self.trigger_daemon_install(ready);
                return;
            }
            self.clear_missing_update();
        }
        let status = self.state.read().update.status.clone();
        if matches!(status, UpdateStatus::ReadyToInstall { .. }) {
            if let Some(ready) = self.verified_ready(status) {
                self.on_verified_update(ready, true);
                return;
            }
            self.clear_missing_update();
        } else if matches!(status, UpdateStatus::Available(ref offer) if offer.can_auto_install)
            && !self.updater.checking && !self.updater.downloading
        {
            self.start_update_download_with(true);
            return;
        }
        if !self.updater.checking && !self.updater.downloading {
            self.check_for_updates(true);
        }
    }

    fn on_verified_update(&mut self, ready: DeferredReady, immediate: bool) {
        self.updater.immediate_install_requested = false;
        self.updater.ready_sha256 = Some((ready.version.clone(), ready.sha256.clone()));
        let daemon = self.updater.headless_daemon;
        let deferred = daemon && self.updater.auto_update && !immediate
            && !should_promote_deferred(self.status, self.updater.paused_since, Instant::now());
        if daemon && !deferred && (immediate || self.updater.auto_update) {
            self.trigger_daemon_install(ready);
            return;
        }
        self.publish(|s| {
            s.update.status = UpdateStatus::ReadyToInstall {
                version: ready.version.clone(),
                file_path: ready.file_path.clone(),
                html_url: ready.html_url.clone(),
            };
            s.update.deferred_version = deferred.then(|| ready.version.clone());
        });
        if deferred {
            log::info!("updater: deferring daemon restart for v{} until playback stops or pauses", ready.version);
            self.updater.deferred_ready = Some(ready);
        } else if !daemon && self.updater.platform.auto_install_after_download() {
            self.request_platform_install(ready.version, Some(ready.file_path), ready.html_url, Some(ready.sha256));
        }
    }

    fn trigger_daemon_install(&mut self, ready: DeferredReady) {
        self.updater.installing = true;
        self.updater.checking = false;
        self.updater.saved_before_check = None;
        self.updater.deferred_ready = None;
        self.updater.immediate_install_requested = false;
        self.publish(|s| {
            s.update.deferred_version = None;
            s.update.installing_version = Some(ready.version.clone());
        });
        self.request_platform_install(ready.version, Some(ready.file_path), ready.html_url, Some(ready.sha256));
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
        self.start_update_download_with(false);
    }

    fn start_update_download_with(&mut self, immediate: bool) {
        if self.updater.downloading || self.updater.installing || self.updater.checking {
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
            self.updater.immediate_install_requested = false;
            let msg = update_in(self.locale()).offline;
            if self.updater.headless_daemon {
                self.publish(|s| s.update.status = UpdateStatus::Error(msg.to_owned()));
            }
            self.toast_err(msg, None);
            return;
        }
        let Some(((url, name), expected_sha)) = offer.asset_url.zip(offer.asset_name).zip(offer.sha256)
            .filter(|((url, _), _)| offer.can_auto_install && is_allowed_asset_url(url))
        else {
            self.updater.immediate_install_requested = false;
            if self.updater.headless_daemon {
                self.update_install_failed("Release asset or SHA-256 checksum unavailable".into());
            } else {
                self.request_platform_install(offer.version, None, offer.html_url, None);
            }
            return;
        };

        self.updater.downloading = true;
        self.updater.immediate_install_requested = immediate;
        let platform = self.updater.platform;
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
                platform,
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
                        let immediate = std::mem::take(&mut w.updater.immediate_install_requested);
                        let ready = DeferredReady { version, file_path: path, html_url, sha256: expected_sha };
                        w.on_verified_update(ready, immediate);
                    }
                    Err(err) => {
                        w.updater.immediate_install_requested = false;
                        w.updater.etag = None;
                        w.updater.last_failed = true;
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
        if self.updater.headless_daemon {
            self.install_update_now();
            return;
        }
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
        self.updater.installing = false;
        self.updater.immediate_install_requested = false;
        self.updater.deferred_ready = None;
        self.updater.etag = None;
        self.updater.last_failed = true;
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
            s.update.installing_version = None;
            s.update.deferred_version = None;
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
        let show_applying = should_show_applying_toast(self.updater.platform, file_path.is_some());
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
        .map_err(|e| format!("download request: {}", e.without_url()))?;
    if !res.status().is_success() {
        return Err(format!("download HTTP {}", res.status().as_u16()));
    }
    let total = res.content_length().or(expected_total);
    if let Some(len) = total
        && len > MAX_ASSET_BYTES
    {
        return Err(format!("asset too large ({len} bytes)"));
    }

    // Never truncate a linked target left at the predictable .part path.
    if part_path.is_file() {
        fs::remove_file(&part_path).map_err(|e| format!("remove stale temp file: {e}"))?;
    }
    let mut file = OpenOptions::new().write(true).create_new(true).open(&part_path)
        .map_err(|e| format!("create temp file: {e}"))?;
    let mut hasher = Sha256::new();
    let mut header = Vec::with_capacity(8);
    let mut received: u64 = 0;
    let mut last_pub = Instant::now();

    let write_res: Result<(), String> = async {
        while let Some(chunk) = res.chunk().await.map_err(|e| format!("read chunk: {}", e.without_url()))? {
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

/// Reverify the downloaded archive and extract just its daemon into a new file.
/// No archive-supplied path is ever passed to the filesystem.
pub fn extract_daemon_binary_from_tar_gz(
    archive_path: &Path,
    expected_sha256: &str,
    dest_temp: &Path,
) -> Result<u64, String> {
    if expected_sha256.len() != 64 || !expected_sha256.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err("invalid SHA-256 digest".into());
    }
    let metadata = fs::symlink_metadata(archive_path).map_err(|e| e.to_string())?;
    if !metadata.is_file() || metadata.len() > MAX_ASSET_BYTES {
        return Err("invalid daemon archive file or size".into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let flags = rustix::fs::OFlags::NOFOLLOW | rustix::fs::OFlags::NONBLOCK;
        options.custom_flags(flags.bits() as i32);
    }
    let mut file = options.open(archive_path).map_err(|e| e.to_string())?;
    let opened = file.metadata().map_err(|e| e.to_string())?;
    if !opened.is_file() || opened.len() != metadata.len() {
        return Err("daemon archive changed before verification".into());
    }
    let mut magic = [0; 2];
    file.read_exact(&mut magic).map_err(|e| e.to_string())?;
    if magic != [0x1f, 0x8b] {
        return Err("invalid gzip header".into());
    }
    let mut hash = Sha256::new();
    hash.update(magic);
    let read = io::copy(&mut (&mut file).take(MAX_ASSET_BYTES - 1), &mut hash).map_err(|e| e.to_string())?;
    if read + 2 != metadata.len() || !format!("{:x}", hash.finalize()).eq_ignore_ascii_case(expected_sha256) {
        return Err("SHA-256 checksum mismatch".into());
    }
    file.rewind().map_err(|e| e.to_string())?;
    let mut created = false;
    let result = extract_tar(file, dest_temp, &mut created);
    if result.is_err() && created {
        let _ = fs::remove_file(dest_temp);
    }
    result.map_err(|e| format!("invalid daemon archive: {e}"))
}

fn invalid_tar(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn tar_number(field: &[u8]) -> io::Result<u64> {
    if field[0] == 0x80 {
        // GNU positive base-256. Negative and overflowing sizes are invalid.
        return field[1..].iter().try_fold(0_u64, |n, &b| {
            n.checked_mul(256).and_then(|v| v.checked_add(u64::from(b)))
                .ok_or_else(|| invalid_tar("tar number overflow"))
        });
    }
    let text = std::str::from_utf8(field).map_err(|_| invalid_tar("invalid tar number"))?;
    let digits = text.trim_matches([' ', '\0']);
    if digits.is_empty() || !digits.bytes().all(|b| matches!(b, b'0'..=b'7')) {
        return Err(invalid_tar("invalid octal tar number"));
    }
    u64::from_str_radix(digits, 8).map_err(|_| invalid_tar("tar number overflow"))
}

fn tar_text(field: &[u8]) -> io::Result<&str> {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    if field[end..].iter().any(|&b| b != 0) {
        return Err(invalid_tar("embedded NUL in tar name"));
    }
    std::str::from_utf8(&field[..end]).map_err(|_| invalid_tar("invalid tar name"))
}

/// Reject absolute, traversal, Windows-drive, backslash, or NUL paths on every tar entry.
fn validate_tar_path(path: &str) -> io::Result<()> {
    if path.is_empty() || path.starts_with('/') || path.contains(['\\', ':', '\0']) {
        return Err(invalid_tar("invalid tar path"));
    }
    for part in path.split('/') {
        if part == ".." {
            return Err(invalid_tar("parent component in tar path"));
        }
    }
    Ok(())
}

/// Validate even skipped names, and identify a daemon only at the two release depths.
fn daemon_path(path: &str) -> io::Result<bool> {
    validate_tar_path(path)?;
    let mut depth = 0;
    let mut last = "";
    for part in path.split('/') {
        match part {
            "." | "" => continue,
            _ => {
                depth += 1;
                last = part;
            }
        }
    }
    if last != "nikgobd" {
        return Ok(false);
    }
    if depth > 2 || path.ends_with('/') {
        return Err(invalid_tar("invalid daemon path"));
    }
    Ok(true)
}

fn pax_path(mut records: &[u8]) -> io::Result<Option<String>> {
    let mut path = None;
    while !records.is_empty() {
        let bad = || invalid_tar("invalid PAX record");
        let space = records.iter().position(|&b| b == b' ').ok_or_else(bad)?;
        let len = std::str::from_utf8(&records[..space]).ok()
            .and_then(|s| s.parse::<usize>().ok()).ok_or_else(bad)?;
        let data = records.get(space + 1..len).and_then(|r| r.strip_suffix(b"\n")).ok_or_else(bad)?;
        if let Some(value) = data.strip_prefix(b"path=") {
            if path.is_some() {
                return Err(bad());
            }
            let name = std::str::from_utf8(value).map_err(|_| bad())?;
            daemon_path(name)?;
            path = Some(name.to_owned());
        } else if data.starts_with(b"size=") || data.starts_with(b"GNU.sparse.") {
            return Err(invalid_tar("unsupported PAX size or sparse entry"));
        }
        records = &records[len..];
    }
    Ok(path)
}

fn copy_exact(reader: &mut impl Read, writer: &mut impl Write, len: u64) -> io::Result<()> {
    if io::copy(&mut reader.take(len), writer)? != len {
        return Err(invalid_tar("truncated tar entry"));
    }
    Ok(())
}

fn expected_daemon_elf_machine() -> Option<u16> {
    if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(EM_X86_64)
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(EM_AARCH64)
    } else {
        None
    }
}

fn validate_daemon_elf_header_for(header: &[u8; 64], expected_machine: Option<u16>) -> io::Result<()> {
    if &header[0..4] != b"\x7fELF" {
        return Err(invalid_tar("missing ELF header"));
    }
    // Require 64-bit (ELFCLASS64 = 2), little-endian (ELFDATA2LSB = 1), EV_CURRENT = 1.
    if header[4] != 2 || header[5] != 1 || header[6] != 1 {
        return Err(invalid_tar("unsupported ELF class or endianness"));
    }
    let e_type = u16::from_le_bytes([header[16], header[17]]);
    // Accept static/non-PIE executable (ET_EXEC = 2) and PIE executable (ET_DYN = 3).
    if !matches!(e_type, 2 | 3) {
        return Err(invalid_tar("ELF binary is not executable"));
    }
    let e_machine = u16::from_le_bytes([header[18], header[19]]);
    let machine_ok = match expected_machine {
        Some(want) => e_machine == want,
        None => matches!(e_machine, EM_X86_64 | EM_AARCH64),
    };
    if !machine_ok {
        return Err(invalid_tar("ELF architecture mismatch"));
    }
    Ok(())
}

fn write_daemon(reader: &mut impl Read, dest: &Path, size: u64, created: &mut bool) -> io::Result<()> {
    if !(64..=MAX_DAEMON_BINARY_BYTES).contains(&size) {
        return Err(invalid_tar("invalid daemon size"));
    }
    let mut header = [0_u8; 64];
    reader.read_exact(&mut header)?;
    validate_daemon_elf_header_for(&header, expected_daemon_elf_machine())?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o755);
    }
    let mut out = options.open(dest)?;
    *created = true;
    out.write_all(&header)?;
    copy_exact(reader, &mut out, size - 64)?;
    out.flush()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        out.set_permissions(fs::Permissions::from_mode(0o755))?;
    }
    out.sync_all()
}

fn extract_tar(file: File, dest: &Path, created: &mut bool) -> io::Result<u64> {
    // Limit all decompressed bytes, including headers, skipped entries and padding.
    let mut tar = flate2::read::GzDecoder::new(file).take(MAX_TAR_STREAM_BYTES + 1);
    let mut found = None;
    let mut extended = None;
    let mut block = [0_u8; 512];
    loop {
        tar.read_exact(&mut block)?;
        if block == [0; 512] {
            tar.read_exact(&mut block)?;
            if block != [0; 512] || extended.is_some() {
                return Err(invalid_tar("invalid end of tar"));
            }
            // Read to gzip EOF to validate its CRC and reject hidden entries after the end marker.
            loop {
                let read = tar.read(&mut block)?;
                if read == 0 {
                    return found.ok_or_else(|| invalid_tar("missing nikgobd"));
                }
                if tar.limit() == 0 || block[..read].iter().any(|&b| b != 0) {
                    return Err(invalid_tar("excess data after end of tar"));
                }
            }
        }
        let expected = tar_number(&block[148..156])?;
        block[148..156].fill(b' ');
        if block.iter().map(|&v| u64::from(v)).sum::<u64>() != expected {
            return Err(invalid_tar("tar header checksum mismatch"));
        }
        let size = tar_number(&block[124..136])?;
        if size > MAX_TAR_STREAM_BYTES || size >= tar.limit() {
            return Err(invalid_tar("tar stream too large"));
        }
        let kind = block[156];
        let name = tar_text(&block[..100])?;
        let prefix = if &block[257..263] == b"ustar\0" { tar_text(&block[345..500])? } else { "" };
        let full = if prefix.is_empty() { name.to_owned() } else { format!("{prefix}/{name}") };
        if name.is_empty() || name.starts_with('/') {
            return Err(invalid_tar("invalid tar name"));
        }
        validate_tar_path(&full)?;
        if kind == b'g' {
            return Err(invalid_tar("unsupported global PAX header"));
        }
        if matches!(kind, b'x' | b'L') {
            let max = if kind == b'x' { 64 * 1024 } else { 4096 };
            if size > max || size == 0 || extended.is_some() {
                return Err(invalid_tar("invalid tar name extension"));
            }
            let mut data = vec![0; size as usize];
            tar.read_exact(&mut data)?;
            extended = if kind == b'x' {
                pax_path(&data)?
            } else {
                let long = tar_text(&data)?;
                daemon_path(long)?;
                Some(long.to_owned())
            };
        } else {
            let path = extended.take().unwrap_or(full);
            if daemon_path(&path)? {
                if found.is_some() || !matches!(kind, 0 | b'0') {
                    return Err(invalid_tar("duplicate or non-regular nikgobd"));
                }
                write_daemon(&mut tar, dest, size, created)?;
                found = Some(size);
            } else {
                copy_exact(&mut tar, &mut io::sink(), size)?;
            }
        }
        copy_exact(&mut tar, &mut io::sink(), (512 - size % 512) % 512)?;
    }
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

    fn daemon_worker(dir: &Path) -> Worker {
        use std::sync::Arc;
        use nikgob_view::{Prefs, ViewState};

        let prefs = Prefs { library_dir: dir.to_owned(), auto_update: true, ..Prefs::default() };
        let state = ViewState { prefs: prefs.clone(), ..ViewState::default() };
        let (internal, _rx) = crossbeam_channel::unbounded();
        let mut w = Worker::new_with(
            crate::RuntimeConfig {
                library: nikgob_library::Library::open_in_memory().unwrap(),
                library_dir: dir.to_owned(),
                prefs,
                prefs_path: None,
                settings_path: None,
                import: None,
                streams: Vec::new(),
            },
            Box::new(crate::NullPlayback),
            Arc::new(parking_lot::RwLock::new(state)),
            Arc::new(|| {}),
            internal,
            crate::RuntimeOptions {
                headless_daemon: true,
                background_compute: false,
                userdata_export: false,
                ..Default::default()
            },
        );
        w.updater.platform = PlatformKind::LinuxX64Daemon;
        w.updater.api_url = "http://127.0.0.1:0/latest".into();
        w.publish(|s| {
            s.update.current_version = "0.2.8".into();
            s.update.remote_updatable = true;
            s.update.auto_update = true;
        });
        w
    }

    fn downloaded(dir: &Path) -> DeferredReady {
        let file_path = dir.join("nikgobd-0.2.9-linux-x86_64.tar.gz");
        fs::write(&file_path, b"verified").unwrap();
        DeferredReady {
            file_path,
            version: "0.2.9".into(),
            html_url: "https://github.com/NikGob/music.nikgob/releases/tag/v0.2.9".into(),
            sha256: "a".repeat(64),
        }
    }

    fn offer_for(version: &str) -> CheckOutcome {
        CheckOutcome::Available {
            offer: ReleaseOffer {
                version: version.into(),
                tag: format!("v{version}"),
                html_url: "https://github.com/NikGob/music.nikgob/releases".into(),
                notes: String::new(),
                asset_url: Some("http://127.0.0.1:0/daemon".into()),
                asset_name: Some(format!("nikgobd-{version}-linux-x86_64.tar.gz")),
                asset_size: None,
                sha256: Some("a".repeat(64)),
                can_auto_install: true,
            },
            etag: Some("new".into()),
        }
    }

    #[test]
    fn worker_defers_through_playing_and_buffering_and_restarts_after_a_continuous_pause() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = daemon_worker(dir.path());
        w.status = Status::Playing;
        w.on_verified_update(downloaded(dir.path()), false);
        assert!(w.updater.deferred_ready.is_some());
        assert_eq!(w.state.read().update.deferred_version.as_deref(), Some("0.2.9"));
        for resume in [Status::Playing, Status::Buffering] {
            w.status = Status::Paused;
            w.updater_playback_poll();
            assert!(w.updater.paused_since.is_some());
            w.status = resume;
            w.updater_playback_poll();
            assert!(w.updater.paused_since.is_none());
            assert!(w.state.read().install_update.is_none());
        }
        w.status = Status::Paused;
        w.updater.paused_since = Some(Instant::now() - PAUSE_DEFER_GRACE);
        w.updater_playback_poll();
        assert!(w.updater.installing && w.updater.deferred_ready.is_none());
        let id = w.updater.install_req_id;
        w.command(Command::InstallUpdateNow);
        w.command(Command::CheckForUpdates { manual: true });
        w.command(Command::StartUpdateDownload);
        assert_eq!(w.updater.install_req_id, id);
        assert!(!w.updater.checking && !w.updater.downloading);
        assert_eq!(w.state.read().update.installing_version.as_deref(), Some("0.2.9"));
        w.update_install_failed("failed".into());
        assert!(!w.updater.installing && !w.updater.immediate_install_requested);
        let state = w.state.read();
        assert_eq!(state.update.status, UpdateStatus::Error("failed".into()));
        assert!(state.update.installing_version.is_none() && state.update.deferred_version.is_none());
    }

    #[test]
    fn worker_honors_toggle_and_immediate_install_while_playing() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = daemon_worker(dir.path());
        w.status = Status::Buffering;
        w.on_verified_update(downloaded(dir.path()), false);
        w.command(Command::SetAutoUpdate(false));
        assert!(w.updater.deferred_ready.is_none());
        assert!(!w.state.read().prefs.auto_update);
        w.updater_on_status(Status::Stopped);
        assert!(w.state.read().install_update.is_none());
        assert!(matches!(w.state.read().update.status, UpdateStatus::ReadyToInstall { .. }));
        w.status = Status::Playing;
        w.command(Command::SetAutoUpdate(true));
        assert!(w.updater.deferred_ready.is_some());
        w.command(Command::InstallUpdateNow);
        let req = w.state.read().install_update.clone().unwrap();
        assert_eq!(req.version, "0.2.9");
        assert_eq!(req.sha256, Some("a".repeat(64)));
        assert!(w.updater.installing);
    }

    #[test]
    fn stopped_promotes_a_deferred_download_unless_it_disappeared() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = daemon_worker(dir.path());
        w.status = Status::Paused;
        let ready = downloaded(dir.path());
        let path = ready.file_path.clone();
        w.on_verified_update(ready, false);
        assert!(w.updater.deferred_ready.is_some());
        fs::remove_file(path).unwrap();
        w.updater_on_status(Status::Stopped);
        assert_eq!(w.state.read().update.status, UpdateStatus::Idle);
        assert!(w.state.read().update.deferred_version.is_none());
        w.status = Status::Playing;
        w.on_verified_update(downloaded(dir.path()), false);
        w.status = Status::Stopped;
        w.updater_playback_poll();
        assert!(w.updater.installing && w.state.read().install_update.is_some());
    }

    #[test]
    fn manual_check_preserves_ready_and_deferred_and_supersedes_with_newer_release() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = daemon_worker(dir.path());
        w.status = Status::Playing;
        w.on_verified_update(downloaded(dir.path()), false);
        let ready = w.state.read().update.status.clone();
        // Drive completions directly without running the worker's event loop.
        for outcome in [
            Ok(offer_for("0.2.9")),
            Ok(CheckOutcome::NotModified),
            Ok(CheckOutcome::UpToDate { etag: None }),
            Err("transient".into()),
        ] {
            w.command(Command::CheckForUpdates { manual: true });
            assert_eq!(w.state.read().update.status, UpdateStatus::Checking);
            w.on_update_checked(true, 1, outcome);
            assert_eq!(w.state.read().update.status, ready);
            assert_eq!(w.state.read().update.deferred_version.as_deref(), Some("0.2.9"));
            assert!(w.updater.deferred_ready.is_some());
        }
        w.check_for_updates(true);
        w.on_update_checked(true, 2, Ok(offer_for("0.3.0")));
        assert!(w.updater.downloading && w.updater.deferred_ready.is_none());
        assert!(w.state.read().update.deferred_version.is_none());
        assert!(matches!(&w.state.read().update.status, UpdateStatus::Downloading { version, .. } if version == "0.3.0"));
        w.install_update_now();
        assert!(w.updater.immediate_install_requested);
    }

    #[test]
    fn install_during_a_check_uses_a_restored_ready_file_on_304() {
        let dir = tempfile::tempdir().unwrap();
        let mut w = daemon_worker(dir.path());
        w.status = Status::Playing;
        w.on_verified_update(downloaded(dir.path()), false);
        w.set_auto_update(false);
        w.check_for_updates(true);
        w.install_update_now();
        assert!(w.updater.immediate_install_requested);
        w.on_update_checked(true, 1, Ok(CheckOutcome::NotModified));
        assert!(w.updater.installing && !w.updater.immediate_install_requested);
        assert_eq!(w.state.read().update.installing_version.as_deref(), Some("0.2.9"));
    }

    fn tar_entry(name: &str, data: &[u8], kind: u8) -> Vec<u8> {
        let mut h = [0_u8; 512];
        h[..name.len()].copy_from_slice(name.as_bytes());
        let size = format!("{:011o}\0", data.len());
        h[124..136].copy_from_slice(size.as_bytes());
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        checksum(&mut h);
        let mut out = h.to_vec();
        out.extend_from_slice(data);
        out.resize(out.len() + (512 - data.len() % 512) % 512, 0);
        out
    }

    fn daemon_archive(path: &Path, mut tar: Vec<u8>) -> String {
        tar.extend_from_slice(&[0_u8; 1024]);
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        gz.write_all(&tar).unwrap();
        let bytes = gz.finish().unwrap();
        fs::write(path, &bytes).unwrap();
        format!("{:x}", Sha256::digest(bytes))
    }

    #[test]
    fn deferred_promotion_waits_for_a_long_pause() {
        let now = Instant::now();
        assert!(should_promote_deferred(Status::Stopped, None, now));
        assert!(!should_promote_deferred(Status::Playing, None, now));
        assert!(!should_promote_deferred(Status::Buffering, Some(now), now + PAUSE_DEFER_GRACE));
        assert!(!should_promote_deferred(Status::Paused, None, now));
        assert!(!should_promote_deferred(Status::Paused, Some(now), now));
        assert!(!should_promote_deferred(Status::Paused, Some(now), now + Duration::from_secs(29)));
        assert!(should_promote_deferred(Status::Paused, Some(now), now + PAUSE_DEFER_GRACE));
    }

    fn make_elf64(machine: u16, ei_class: u8, ei_data: u8, e_type: u16, extra: &[u8]) -> Vec<u8> {
        let mut out = vec![0_u8; 64 + extra.len()];
        out[0..4].copy_from_slice(b"\x7fELF");
        out[4] = ei_class;
        out[5] = ei_data;
        out[6] = 1;
        out[16..18].copy_from_slice(&e_type.to_le_bytes());
        out[18..20].copy_from_slice(&machine.to_le_bytes());
        out[20..24].copy_from_slice(&1_u32.to_le_bytes());
        out[52..54].copy_from_slice(&64_u16.to_le_bytes());
        out[64..].copy_from_slice(extra);
        out
    }

    fn host_elf64(extra: &[u8]) -> Vec<u8> {
        let machine = expected_daemon_elf_machine().unwrap_or(EM_X86_64);
        make_elf64(machine, 2, 1, 3, extra)
    }

    #[test]
    fn daemon_archive_is_verified_and_extracts_only_elf_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("update.tar.gz");
        let payload = host_elf64(b"nikgobd");
        let sha = daemon_archive(&archive, tar_entry("nikgobd-0.2.9-linux-aarch64/nikgobd", &payload, b'0'));
        let dest = dir.path().join("staged");
        for wrong in ["0".repeat(64), "z".repeat(64), "0".repeat(63)] {
            assert!(extract_daemon_binary_from_tar_gz(&archive, &wrong, &dest).is_err());
            assert!(!dest.exists());
        }
        let len = extract_daemon_binary_from_tar_gz(&archive, &sha.to_uppercase(), &dest).unwrap();
        assert_eq!(len, payload.len() as u64);
        assert_eq!(fs::read(&dest).unwrap(), payload);
        fs::write(&dest, b"keep").unwrap();
        assert!(extract_daemon_binary_from_tar_gz(&archive, &sha, &dest).is_err());
        assert_eq!(fs::read(&dest).unwrap(), b"keep");
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(&archive, &link).unwrap();
            assert!(extract_daemon_binary_from_tar_gz(&link, &sha, &dir.path().join("new")).is_err());
        }
    }

    fn checksum(header: &mut [u8]) {
        header[148..156].fill(b' ');
        let sum: u64 = header[..512].iter().map(|&b| u64::from(b)).sum();
        header[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    }

    #[test]
    fn tar_names_and_sizes_support_ustar_gnu_and_pax() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("update.tar.gz");
        let dest = dir.path().join("new");
        let elf = host_elf64(b"");
        let mut ustar = tar_entry("nikgobd", &elf, 0);
        ustar[345..348].copy_from_slice(b"pkg");
        checksum(&mut ustar);
        let mut gnu = tar_entry("short", &elf, b'0');
        gnu[124..136].fill(0);
        gnu[124] = 0x80;
        gnu[135] = elf.len() as u8;
        checksum(&mut gnu);
        for tar in [
            ustar,
            [tar_entry("././@LongLink", b"pkg/nikgobd\0", b'L'), gnu].concat(),
            [tar_entry("PaxHeaders/file", b"20 path=pkg/nikgobd\n", b'x'), tar_entry("short", &elf, b'0')].concat(),
            [
                tar_entry("nikgobd-0.2.9-linux-aarch64/PaxHeaders.42/nikgobd", b"24 mtime=1700000000.123\n", b'x'),
                tar_entry("nikgobd-0.2.9-linux-aarch64/nikgobd", &elf, b'0'),
            ].concat(),
            [tar_entry("pkg/", b"", b'5'), tar_entry("pkg/README", b"license", b'0'), tar_entry("pkg/nikgobd", &elf, b'0')].concat(),
        ] {
            let sha = daemon_archive(&archive, tar);
            assert_eq!(extract_daemon_binary_from_tar_gz(&archive, &sha, &dest).unwrap(), elf.len() as u64);
            assert_eq!(fs::read(&dest).unwrap(), elf);
            fs::remove_file(&dest).unwrap();
        }
    }

    #[test]
    fn elf_header_validation_enforces_64bit_le_executable_and_machine() {
        let x64: [u8; 64] = make_elf64(EM_X86_64, 2, 1, 3, b"").try_into().unwrap();
        let arm64: [u8; 64] = make_elf64(EM_AARCH64, 2, 1, 2, b"").try_into().unwrap();
        let elf32: [u8; 64] = make_elf64(EM_X86_64, 1, 1, 3, b"").try_into().unwrap();
        let big_endian: [u8; 64] = make_elf64(EM_X86_64, 2, 2, 3, b"").try_into().unwrap();
        let relocatable: [u8; 64] = make_elf64(EM_X86_64, 2, 1, 1, b"").try_into().unwrap();
        let riscv: [u8; 64] = make_elf64(243, 2, 1, 3, b"").try_into().unwrap();

        assert!(validate_daemon_elf_header_for(&x64, Some(EM_X86_64)).is_ok());
        assert!(validate_daemon_elf_header_for(&arm64, Some(EM_AARCH64)).is_ok());
        assert!(validate_daemon_elf_header_for(&arm64, Some(EM_X86_64)).is_err());
        assert!(validate_daemon_elf_header_for(&x64, Some(EM_AARCH64)).is_err());
        assert!(validate_daemon_elf_header_for(&x64, None).is_ok());
        assert!(validate_daemon_elf_header_for(&arm64, None).is_ok());
        assert!(validate_daemon_elf_header_for(&elf32, None).is_err());
        assert!(validate_daemon_elf_header_for(&big_endian, None).is_err());
        assert!(validate_daemon_elf_header_for(&relocatable, None).is_err());
        assert!(validate_daemon_elf_header_for(&riscv, None).is_err());
    }

    #[test]
    fn tar_rejects_bad_names_links_duplicates_sizes_and_corruption_without_leaving_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("update.tar.gz");
        let dest = dir.path().join("new");
        let elf = host_elf64(b"");
        let elf32 = make_elf64(EM_X86_64, 1, 1, 3, b"");
        let elf_be = make_elf64(EM_X86_64, 2, 2, 3, b"");
        let elf_rel = make_elf64(EM_X86_64, 2, 1, 1, b"");
        let elf_riscv = make_elf64(243, 2, 1, 3, b"");
        let valid = tar_entry("nikgobd", &elf, b'0');
        let mut bad_checksum = valid.clone();
        bad_checksum[0] ^= 1;
        let mut too_big = valid.clone();
        too_big[124..136].copy_from_slice(format!("{:011o}\0", MAX_DAEMON_BINARY_BYTES + 1).as_bytes());
        checksum(&mut too_big);
        for tar in [
            tar_entry("../nikgobd", &elf, b'0'),
            tar_entry("/etc/nikgobd", &elf, b'0'),
            tar_entry("a/b/nikgobd", &elf, b'0'),
            tar_entry("C:/nikgobd", &elf, b'0'),
            tar_entry("a\\nikgobd", &elf, b'0'),
            tar_entry("nikgobd\0hidden", &elf, b'0'),
            tar_entry("nikgobd", b"", b'2'),
            tar_entry("nikgobd", &elf, b'1'),
            tar_entry("nikgobd", b"#!/bin/sh", b'0'),
            tar_entry("nikgobd", b"\x7fELF", b'0'),
            tar_entry("nikgobd", &elf32, b'0'),
            tar_entry("nikgobd", &elf_be, b'0'),
            tar_entry("nikgobd", &elf_rel, b'0'),
            tar_entry("nikgobd", &elf_riscv, b'0'),
            tar_entry("README", &elf, b'0'),
            [valid.clone(), valid.clone()].concat(),
            [valid.clone(), tar_entry("../other", b"x", b'0')].concat(),
            [valid.clone(), bad_checksum].concat(),
            [tar_entry("LongLink", b"../nikgobd\0", b'L'), valid.clone()].concat(),
            [tar_entry("Pax", b"19 path=../nikgobd\n", b'x'), valid.clone()].concat(),
            [tar_entry("Pax", b"25 mtime=1700000000.123\n", b'x'), valid.clone()].concat(),
            [tar_entry("Pax", b"18 path=pkg/nikgobd\n", b'x'), valid.clone()].concat(),
            [tar_entry("pax_global_header", b"20 path=pkg/nikgobd\n", b'g'), valid.clone()].concat(),
            [valid.clone(), vec![0; 1024], vec![1; 512]].concat(),
            too_big,
        ] {
            let sha = daemon_archive(&archive, tar);
            assert!(extract_daemon_binary_from_tar_gz(&archive, &sha, &dest).is_err());
            assert!(!dest.exists());
        }
        daemon_archive(&archive, valid);
        let mut corrupt = fs::read(&archive).unwrap();
        let crc = corrupt.len() - 8;
        corrupt[crc] ^= 1;
        fs::write(&archive, &corrupt).unwrap();
        let sha = format!("{:x}", Sha256::digest(&corrupt));
        assert!(extract_daemon_binary_from_tar_gz(&archive, &sha, &dest).is_err());
        assert!(!dest.exists());
    }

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
        assert!(PlatformKind::LinuxX64Daemon.matches_asset("nikgobd-0.1.8-linux-x86_64.tar.gz"));
        assert!(!PlatformKind::LinuxX64Daemon.matches_asset("music.nikgob-0.1.8-linux-x86_64.tar.gz"));
        assert!(PlatformKind::LinuxArm64Daemon.matches_asset("nikgobd-0.1.8-linux-aarch64.tar.gz"));
        assert!(!PlatformKind::LinuxX64.matches_asset("nikgobd-0.1.8-linux-x86_64.tar.gz"));
        assert!(!PlatformKind::LinuxX64Daemon.matches_asset("nikgobd-0.1.8-linux-aarch64.tar.gz"));
        assert!(!PlatformKind::LinuxArm64Daemon.matches_asset("nikgobd-0.1.8-linux-x86_64.tar.gz"));
        for kind in [PlatformKind::LinuxX64, PlatformKind::LinuxX64Daemon, PlatformKind::LinuxArm64Daemon] {
            assert!(kind.validate_magic(b"\x1f\x8b"));
            assert!(!kind.validate_magic(b"\x7fELF"));
            assert!(!kind.validate_magic(b"\x1f"));
        }
        assert_eq!(PlatformKind::for_os_arch("windows", "x86_64", false), PlatformKind::WindowsX64);
        assert_eq!(PlatformKind::for_os_arch("android", "aarch64", false), PlatformKind::AndroidArm64);
        assert_eq!(PlatformKind::for_os_arch("linux", "x86_64", false), PlatformKind::LinuxX64);
        assert_eq!(PlatformKind::for_os_arch("linux", "x86_64", true), PlatformKind::LinuxX64Daemon);
        assert_eq!(PlatformKind::for_os_arch("linux", "aarch64", false), PlatformKind::Other);
        assert_eq!(PlatformKind::for_os_arch("linux", "aarch64", true), PlatformKind::LinuxArm64Daemon);
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            assert_eq!(PlatformKind::current_for(false), PlatformKind::LinuxX64);
            assert_eq!(PlatformKind::current_for(true), PlatformKind::LinuxX64Daemon);
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            assert_eq!(PlatformKind::current_for(false), PlatformKind::Other);
            assert_eq!(PlatformKind::current_for(true), PlatformKind::LinuxArm64Daemon);
        }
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
            .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"partial\"").set_body_json(body))
            .mount(&server)
            .await;
        let url = format!("{}/releases/latest", server.uri());
        let res = fetch_latest_release(&url, "0.1.7", None, PlatformKind::WindowsX64)
            .await
            .unwrap();
        let CheckOutcome::Available { offer, etag } = res else {
            panic!("expected Available");
        };
        assert!(etag.is_none());
        assert!(offer.sha256.is_none());
        assert!(!offer.can_auto_install);
    }

    #[tokio::test]
    async fn failed_or_incomplete_manifest_never_caches_the_release_etag() {
        let server = MockServer::start().await;
        let url = format!("{}/latest", server.uri());
        let body = serde_json::json!({
            "tag_name":"v0.2.9",
            "html_url":"https://github.com/NikGob/music.nikgob/releases/tag/v0.2.9",
            "assets":[
                {"name":"nikgobd-0.2.9-linux-x86_64.tar.gz","browser_download_url":format!("{}/daemon",server.uri())},
                {"name":"SHA256SUMS.txt","browser_download_url":format!("{}/sums",server.uri())}
            ]
        });
        Mock::given(path("/latest"))
            .respond_with(ResponseTemplate::new(200).insert_header("ETag", "\"new\"").set_body_json(body))
            .mount(&server).await;
        Mock::given(path("/sums")).respond_with(ResponseTemplate::new(500))
            .up_to_n_times(1).mount(&server).await;
        Mock::given(path("/sums")).respond_with(ResponseTemplate::new(200).set_body_string("incomplete"))
            .mount(&server).await;
        let check = || fetch_latest_release(&url, "0.2.8", None, PlatformKind::LinuxX64Daemon);
        let err = check().await.unwrap_err();
        assert!(err.starts_with("failed to fetch SHA256SUMS.txt: HTTP 500"), "{err}");
        let CheckOutcome::Available { offer, etag } = check().await.unwrap() else { panic!("no offer") };
        assert!(etag.is_none() && offer.sha256.is_none() && !offer.can_auto_install);
    }

    #[test]
    fn daemon_requires_a_writable_directory_outside_the_nix_store() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("nikgobd");
        fs::write(&exe, b"old").unwrap();
        for kind in [PlatformKind::LinuxX64Daemon, PlatformKind::LinuxArm64Daemon] {
            assert!(can_auto_install_on(kind, Some(&exe)));
            assert!(!can_auto_install_on(kind, None));
            assert!(!can_auto_install_on_with(kind, Some(&exe), |_| false));
            let store = Path::new("/nix/store/abc/bin/nikgobd");
            assert!(!can_auto_install_on_with(kind, Some(store), |_| panic!("immutable")));
        }
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
        assert!(!is_executable_updatable(&dir.path().join("missing/nikgobd")));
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
    fn auto_install_after_download_is_enabled_on_installable_platforms() {
        assert!(PlatformKind::AndroidArm64.auto_install_after_download());
        assert!(PlatformKind::WindowsX64.auto_install_after_download());
        assert!(!PlatformKind::LinuxX64.auto_install_after_download());
        assert!(PlatformKind::LinuxX64Daemon.auto_install_after_download());
        assert!(PlatformKind::LinuxArm64Daemon.auto_install_after_download());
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

    #[test]
    fn headless_daemon_install_now_offline_sets_update_status_error() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut worker = Worker::new_with(
            crate::RuntimeConfig {
                library: nikgob_library::Library::open_in_memory().unwrap(),
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            std::sync::Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default())),
            std::sync::Arc::new(|| {}),
            tx,
            crate::RuntimeOptions {
                headless_daemon: true,
                initial_network_offline: true,
                ..crate::RuntimeOptions::default()
            },
        );
        worker.offline = true;
        worker.publish(|s| {
            s.update.remote_updatable = true;
            s.update.status = UpdateStatus::Available(ReleaseOffer {
                version: "0.3.0".into(),
                tag: "v0.3.0".into(),
                notes: String::new(),
                html_url: "https://github.com/NikGob/music.nikgob/releases/tag/v0.3.0".into(),
                asset_name: Some("nikgobd-0.3.0-linux-aarch64.tar.gz".into()),
                asset_url: Some("https://github.com/NikGob/music.nikgob/releases/download/v0.3.0/nikgobd-0.3.0-linux-aarch64.tar.gz".into()),
                asset_size: Some(1_000),
                sha256: Some("a".repeat(64)),
                can_auto_install: true,
            });
        });

        worker.install_update_now();

        let expected = update_in(worker.locale()).offline.to_owned();
        assert_eq!(worker.state.read().update.status, UpdateStatus::Error(expected));
        assert!(!worker.updater.immediate_install_requested);
    }
}
