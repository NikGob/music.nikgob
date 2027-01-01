//! Platform installer hook for verified release updates on desktop.
//!
//! On Windows, a portable `music.nikgob-*.exe` cannot overwrite itself while
//! running; we spawn a detached hidden PowerShell helper written with
//! `create_new(true)` inside the user-private Local updates directory. All
//! paths and the expected SHA-256 digest are passed through environment
//! variables (never interpolated into PowerShell script text, preventing
//! PowerShell 5.1 Unicode smart-quote injection). The helper waits for this
//! exact PID to exit, re-verifies SHA-256 via `Get-FileHash` immediately
//! before swapping, retries moving the new executable in place (with `.old`
//! backup, `Copy-Item` fallback, and automatic rollback on failure),
//! relaunches the updated binary cleanly, keeps a size-capped updater log,
//! and deletes itself.
//!
//! If the target directory is not writable (for example `C:\Program Files\...`),
//! automatic self-replacement is refused with `ApplyOutcome::Failed` instead of
//! elevating a script, so the user sees why and can update explicitly via the
//! release page.
//!
//! Debug builds (`cfg!(debug_assertions)` or `\target\debug\`) are refused with
//! a structured error instead of silently opening GitHub so the user sees why
//! and can explicitly choose to open the release page.

use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

use nikgob_view::InstallUpdateRequest;

/// Removes a leftover `<exe>.old` backup left behind by a previous Windows
/// self-update, skipping symlinks/reparse points.
pub fn cleanup_old_exe() {
    #[cfg(target_os = "windows")]
    {
        let Ok(cur) = std::env::current_exe() else {
            return;
        };
        let mut old_os = cur.as_os_str().to_os_string();
        old_os.push(".old");
        let old = PathBuf::from(old_os);
        if let Ok(meta) = std::fs::symlink_metadata(&old)
            && meta.file_type().is_file()
            && !meta.file_type().is_symlink()
        {
            match std::fs::remove_file(&old) {
                Ok(()) => log::info!("updater: removed previous backup {}", old.display()),
                Err(e) => log::debug!("updater: could not remove {}: {e}", old.display()),
            }
        }
    }
}

/// Outcome returned to the desktop shell loop (`main.rs`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// Detached swapper spawned; the app should quit immediately so the binary unlocks.
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    Restarting,
    /// Explicitly opened the external GitHub release page (when no local binary was requested).
    OpenedExternal,
    /// Self-replace failed to start; report `reason` to runtime instead of opening GitHub.
    Failed(String),
}

pub fn apply(req: &InstallUpdateRequest) -> ApplyOutcome {
    let Some(new_exe) = req.file_path.as_deref() else {
        open_url(&req.fallback_url);
        return ApplyOutcome::OpenedExternal;
    };

    #[cfg(target_os = "windows")]
    {
        if !new_exe.is_file() {
            let msg = format!(
                "{} ({})",
                nikgob_core::i18n::update().missing_file,
                new_exe.display()
            );
            log::warn!("updater: {msg}");
            return ApplyOutcome::Failed(msg);
        }
        let Some(expected_sha256) = req.sha256.as_deref().filter(|h| is_valid_sha256_hex(h)) else {
            log::warn!("updater: missing or invalid SHA-256 digest for {}", new_exe.display());
            return ApplyOutcome::Failed(nikgob_core::i18n::update().invalid_checksum.to_owned());
        };
        match spawn_windows_swap(new_exe, expected_sha256) {
            Ok(()) => ApplyOutcome::Restarting,
            Err(reason) => {
                log::warn!("updater: windows swap failed: {reason}");
                ApplyOutcome::Failed(reason)
            }
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        let _ = new_exe;
        let u = nikgob_core::i18n::update();
        if std::env::current_exe().ok().as_deref().is_some_and(is_immutable_nixos_path) {
            return ApplyOutcome::Failed(u.nixos_managed.to_owned());
        }
        ApplyOutcome::Failed(u.unsupported_platform.to_owned())
    }
}

/// Detects immutable NixOS `/nix/store/...` installations where self-replacing
/// the executable is impossible and updates come via Nix package/flake.
#[cfg_attr(target_os = "windows", allow(dead_code))]
fn is_immutable_nixos_path(exe: &Path) -> bool {
    let normalized = exe.to_string_lossy().replace('\\', "/");
    normalized.starts_with("/nix/store/")
}

/// Validates that a fallback release URL is an HTTPS GitHub URL without
/// control characters or whitespace before passing it to OS shell launchers.
fn is_allowed_external_release_url(url: &str) -> bool {
    let trimmed = url.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return false;
    }
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority.eq_ignore_ascii_case("github.com")
}

fn open_url(url: &str) {
    if !is_allowed_external_release_url(url) {
        log::warn!("updater: refused to open untrusted release URL");
        return;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .spawn();
    }
    #[cfg(target_os = "linux")]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
}

/// Only blocks Cargo debug builds (`\target\debug\` or `debug_assertions`);
/// release binaries run from `\target\release\` or portable folders ARE allowed
/// to self-replace when the user explicitly clicks "Restart & update".
#[cfg(target_os = "windows")]
fn is_debug_cargo_build(exe: &Path, debug_assertions: bool) -> bool {
    if debug_assertions {
        return true;
    }
    let lower = exe.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    lower.contains("\\target\\debug\\")
}

#[cfg(target_os = "windows")]
fn looks_like_cargo_build(exe: &Path) -> bool {
    is_debug_cargo_build(exe, cfg!(debug_assertions))
}

#[cfg(target_os = "windows")]
fn dir_is_writable(dir: &Path, pid: u32) -> bool {
    let probe = dir.join(format!(".nikgob-upd-writecheck-{pid}.tmp"));
    match std::fs::OpenOptions::new().write(true).create_new(true).open(&probe) {
        Ok(file) => {
            drop(file);
            let _ = std::fs::remove_file(&probe);
            true
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "windows")]
fn protected_dir_error_in(work_dir: &Path, loc: nikgob_core::i18n::Locale) -> String {
    match loc {
        nikgob_core::i18n::Locale::Ru => format!(
            "Папка установки ({}) защищена от записи — обнови приложение через установщик со страницы релиза",
            work_dir.display()
        ),
        nikgob_core::i18n::Locale::En => format!(
            "Installation folder ({}) is protected — please update via the release installer",
            work_dir.display()
        ),
    }
}

#[cfg(target_os = "windows")]
fn check_windows_swap_writable(work_dir: &Path, writable: bool) -> Result<(), String> {
    if !writable {
        log::warn!(
            "updater: target directory ({}) is not writable; refusing self-replace without elevation",
            work_dir.display()
        );
        return Err(protected_dir_error_in(work_dir, nikgob_core::i18n::locale()));
    }
    Ok(())
}

#[cfg(target_os = "windows")]
fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

#[cfg(target_os = "windows")]
#[derive(Debug, Clone)]
struct SwapConfig {
    pid: u32,
    cur_exe: PathBuf,
    new_exe: PathBuf,
    old_exe: PathBuf,
    work_dir: PathBuf,
    log_path: PathBuf,
    expected_sha256: String,
}

/// Static Windows swap helper script. Receives all paths, PID, and the
/// expected SHA-256 digest strictly via process environment variables
/// (`$env:NIKGOB_UPD_*`) — never interpolated into script text — so paths
/// containing ASCII quotes, PowerShell 5.1 Unicode smart quotes (`U+2018`–
/// `U+201B`), backticks, or `$()` expressions can never break out of literals.
#[cfg(target_os = "windows")]
const WINDOWS_SWAP_SCRIPT: &str = r#"$ErrorActionPreference = 'Stop'
$PidToWait = [int]$env:NIKGOB_UPD_PID
$CurExe = $env:NIKGOB_UPD_CUR
$NewExe = $env:NIKGOB_UPD_NEW
$OldExe = $env:NIKGOB_UPD_OLD
$WorkDir = $env:NIKGOB_UPD_WORK
$LogPath = $env:NIKGOB_UPD_LOG
$ExpectedSha256 = $env:NIKGOB_UPD_SHA256
$MaxAttempts = 50
$BackoffMs = 300
$MaxLogBytes = 262144

if ($PidToWait -le 0 -or [string]::IsNullOrEmpty($CurExe) -or [string]::IsNullOrEmpty($NewExe) -or [string]::IsNullOrEmpty($OldExe) -or [string]::IsNullOrEmpty($WorkDir) -or [string]::IsNullOrEmpty($LogPath) -or ($ExpectedSha256 -notmatch '^[0-9a-fA-F]{64}$')) {
    exit 1
}

function Write-Log([string]$Message) {
    try {
        if ((Test-Path -LiteralPath $LogPath) -and ((Get-Item -LiteralPath $LogPath -ErrorAction Stop).Length -gt $MaxLogBytes)) {
            $tail = Get-Content -LiteralPath $LogPath -Tail 200 -ErrorAction SilentlyContinue
            Set-Content -LiteralPath $LogPath -Value $tail -Encoding UTF8 -ErrorAction SilentlyContinue
        }
        $ts = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss.fff')
        Add-Content -LiteralPath $LogPath -Value "[$ts] [pid=$PidToWait] $Message" -Encoding UTF8
    } catch {}
}

function Start-Relaunch([string]$Reason) {
    Start-Sleep -Milliseconds 150
    Write-Log "Relaunching '$CurExe' ($Reason)"
    try {
        Start-Process -FilePath $CurExe -WorkingDirectory $WorkDir | Out-Null
        Write-Log "Relaunched via Start-Process"
    } catch {
        Write-Log "Relaunch failed: $($_.Exception.Message)"
    }
}

function Move-WithRetry([string]$Src, [string]$Dst, [bool]$AllowCopyFallback) {
    for ($i = 1; $i -le $MaxAttempts; $i++) {
        try {
            if (Test-Path -LiteralPath $Dst) {
                Remove-Item -LiteralPath $Dst -Force -ErrorAction Stop
            }
            Move-Item -LiteralPath $Src -Destination $Dst -Force -ErrorAction Stop
            Write-Log "Moved '$Src' -> '$Dst' on attempt $i"
            return $true
        } catch {
            $moveErr = $_.Exception.Message
            if ($AllowCopyFallback) {
                try {
                    Copy-Item -LiteralPath $Src -Destination $Dst -Force -ErrorAction Stop
                    Remove-Item -LiteralPath $Src -Force -ErrorAction SilentlyContinue
                    Write-Log "Copied (fallback) '$Src' -> '$Dst' on attempt $i (move error: $moveErr)"
                    return $true
                } catch {
                    $copyErr = $_.Exception.Message
                    if ($i -eq 1 -or ($i % 10) -eq 0 -or $i -eq $MaxAttempts) {
                        Write-Log "Attempt $i/$MaxAttempts failed: move='$moveErr' copy='$copyErr'"
                    }
                }
            } else {
                if ($i -eq 1 -or ($i % 10) -eq 0 -or $i -eq $MaxAttempts) {
                    Write-Log "Attempt $i/$MaxAttempts failed: move='$moveErr'"
                }
            }
            Start-Sleep -Milliseconds $BackoffMs
        }
    }
    return $false
}

try {
    Write-Log "Swap started: cur='$CurExe' new='$NewExe' old='$OldExe'"
    try {
        $proc = Get-Process -Id $PidToWait -ErrorAction Stop
        Write-Log "Waiting for PID $PidToWait to exit"
        $exited = $proc.WaitForExit(30000)
        Write-Log "WaitForExit returned: $exited"
    } catch {
        Write-Log "PID $PidToWait already exited"
    }
    for ($w = 0; $w -lt 20; $w++) {
        if (-not (Get-Process -Id $PidToWait -ErrorAction SilentlyContinue)) {
            break
        }
        Start-Sleep -Milliseconds 150
    }

    if (-not (Test-Path -LiteralPath $NewExe)) {
        Write-Log "ERROR: staged update file missing at '$NewExe'"
        Start-Relaunch 'missing-new-exe'
        exit 1
    }

    $actualHash = (Get-FileHash -Algorithm SHA256 -LiteralPath $NewExe -ErrorAction Stop).Hash.ToLowerInvariant()
    if ($actualHash -ne $ExpectedSha256.ToLowerInvariant()) {
        Write-Log "ERROR: SHA-256 mismatch before swap (expected=$ExpectedSha256 actual=$actualHash)"
        Start-Relaunch 'sha256-mismatch'
        exit 1
    }
    Write-Log "Verified SHA-256 of staged update"

    if (-not (Move-WithRetry -Src $CurExe -Dst $OldExe -AllowCopyFallback $false)) {
        Write-Log "ERROR: could not move current executable to backup after $MaxAttempts attempts"
        Start-Relaunch 'backup-move-failed'
        exit 1
    }

    if (-not (Move-WithRetry -Src $NewExe -Dst $CurExe -AllowCopyFallback $true)) {
        Write-Log "ERROR: could not install new executable; attempting rollback from '$OldExe'"
        $rolledBack = Move-WithRetry -Src $OldExe -Dst $CurExe -AllowCopyFallback $true
        Write-Log "Rollback result: $rolledBack"
        Start-Relaunch 'rollback-after-install-failure'
        exit 1
    }

    Write-Log "Swap succeeded; backup kept at '$OldExe'"
    Start-Relaunch 'updated'
    exit 0
} catch {
    Write-Log "FATAL: $($_.Exception.Message)"
    if ((-not (Test-Path -LiteralPath $CurExe)) -and (Test-Path -LiteralPath $OldExe)) {
        Write-Log "Restoring backup '$OldExe' after fatal error"
        $null = Move-WithRetry -Src $OldExe -Dst $CurExe -AllowCopyFallback $true
    }
    Start-Relaunch 'fatal-recovery'
    exit 1
} finally {
    if ($PSCommandPath) {
        Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
    }
}
"#;

#[cfg(target_os = "windows")]
fn powershell_exe() -> PathBuf {
    if let Some(windir) = std::env::var_os("WINDIR") {
        let candidate = PathBuf::from(windir)
            .join("System32")
            .join("WindowsPowerShell")
            .join("v1.0")
            .join("powershell.exe");
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from("powershell.exe")
}

/// Generates an unpredictable hex nonce for the temporary update helper script.
#[cfg(target_os = "windows")]
fn random_script_nonce(pid: u32, attempt: u32) -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::BuildHasher as _;
    let mut h = blake3::Hasher::new();
    h.update(&pid.to_le_bytes());
    h.update(&attempt.to_le_bytes());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0u128, |d| d.as_nanos());
    h.update(&now.to_le_bytes());
    // RandomState draws per-instance OS entropy for SipHash keys.
    h.update(&RandomState::new().hash_one((pid, attempt, now)).to_le_bytes());
    h.update(&RandomState::new().hash_one((attempt, now, pid)).to_le_bytes());
    h.finalize().to_hex()[..24].to_owned()
}

/// Exclusively creates a new `.ps1` file (`create_new(true)`) inside `dir`
/// with a UTF-8 BOM (`0xEF 0xBB 0xBF`) so PowerShell 5.1 always parses UTF-8
/// and pre-existing symlinks/files at predictable paths can never be hijacked.
#[cfg(target_os = "windows")]
fn create_ps1_exclusive(dir: &Path, pid: u32, script: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
    let body = script.strip_prefix('\u{FEFF}').unwrap_or(script);
    let mut bytes = Vec::with_capacity(UTF8_BOM.len() + body.len());
    bytes.extend_from_slice(&UTF8_BOM);
    bytes.extend_from_slice(body.as_bytes());

    std::fs::create_dir_all(dir)?;
    for attempt in 0..8u32 {
        let nonce = random_script_nonce(pid, attempt);
        let path = dir.join(format!("nikgob-update-{pid}-{nonce}.ps1"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(mut file) => {
                if let Err(e) = file.write_all(&bytes).and_then(|()| file.sync_all()) {
                    drop(file);
                    let _ = std::fs::remove_file(&path);
                    return Err(e);
                }
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::AlreadyExists,
        "could not allocate unique update script path",
    ))
}

/// Applies `cfg` to a PowerShell command strictly via `NIKGOB_UPD_*`
/// environment variables (zero path interpolation into script text or args).
#[cfg(target_os = "windows")]
fn configure_swap_env(cmd: &mut std::process::Command, cfg: &SwapConfig) {
    cmd.env("NIKGOB_UPD_PID", cfg.pid.to_string())
        .env("NIKGOB_UPD_CUR", &cfg.cur_exe)
        .env("NIKGOB_UPD_NEW", &cfg.new_exe)
        .env("NIKGOB_UPD_OLD", &cfg.old_exe)
        .env("NIKGOB_UPD_WORK", &cfg.work_dir)
        .env("NIKGOB_UPD_LOG", &cfg.log_path)
        .env("NIKGOB_UPD_SHA256", cfg.expected_sha256.to_ascii_lowercase());
}

#[cfg(target_os = "windows")]
fn spawn_windows_swap(new_exe: &Path, expected_sha256: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    let u = nikgob_core::i18n::update();
    let current = std::env::current_exe().map_err(|e| format!("{}: {e}", u.swap_spawn_failed))?;
    if looks_like_cargo_build(&current) {
        log::info!(
            "updater: running from debug cargo build ({}); refusing self-replace",
            current.display()
        );
        return Err(u.debug_build_blocked.to_owned());
    }
    let pid = std::process::id();
    let Some(work_dir) = current.parent().map(Path::to_path_buf) else {
        return Err(u.swap_spawn_failed.to_owned());
    };
    check_windows_swap_writable(&work_dir, dir_is_writable(&work_dir, pid))?;

    // Create the helper script and updater log inside the user-private Local
    // updates directory (the staged executable's parent), never predictable %TEMP%.
    let Some(script_dir) = new_exe.parent().map(Path::to_path_buf) else {
        return Err(u.swap_spawn_failed.to_owned());
    };
    let script_path = create_ps1_exclusive(&script_dir, pid, WINDOWS_SWAP_SCRIPT)
        .map_err(|e| format!("{}: {e}", u.swap_spawn_failed))?;
    let log_path = script_dir.join("nikgob-updater.log");
    let mut old_os = current.as_os_str().to_os_string();
    old_os.push(".old");

    let cfg = SwapConfig {
        pid,
        cur_exe: current,
        new_exe: new_exe.to_path_buf(),
        old_exe: PathBuf::from(old_os),
        work_dir,
        log_path,
        expected_sha256: expected_sha256.to_ascii_lowercase(),
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let ps = powershell_exe();

    let mut cmd = std::process::Command::new(&ps);
    cmd.args([
        "-NoProfile",
        "-NonInteractive",
        "-ExecutionPolicy",
        "Bypass",
        "-WindowStyle",
        "Hidden",
        "-File",
    ])
    .arg(&script_path)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null())
    .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP);
    configure_swap_env(&mut cmd, &cfg);

    if let Err(e) = cmd.spawn() {
        let _ = std::fs::remove_file(&script_path);
        return Err(format!("{}: {e}", u.swap_spawn_failed));
    }
    Ok(())
}

#[cfg(test)]
mod cross_platform_tests {
    use super::*;

    #[test]
    fn nixos_store_path_detection() {
        assert!(is_immutable_nixos_path(Path::new(
            "/nix/store/abc123def456-music.nikgob-0.2.1/bin/nikgob"
        )));
        assert!(!is_immutable_nixos_path(Path::new("/usr/local/bin/nikgob")));
        assert!(!is_immutable_nixos_path(Path::new(
            r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release\nikgob.exe"
        )));
    }

    #[test]
    fn external_release_url_restricts_to_https_github() {
        assert!(is_allowed_external_release_url("https://github.com/NikGob/music.nikgob/releases/tag/v0.2.6"));
        assert!(!is_allowed_external_release_url("http://github.com/NikGob/music.nikgob/releases"));
        assert!(!is_allowed_external_release_url("https://evil.example/releases"));
        assert!(!is_allowed_external_release_url("file:///C:/Windows/System32/calc.exe"));
        assert!(!is_allowed_external_release_url("https://github.com/a\nEvil"));
    }
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn looks_like_cargo_build_allows_release_and_blocks_debug() {
        assert!(!is_debug_cargo_build(
            Path::new(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release\nikgob.exe"),
            false
        ));
        assert!(!is_debug_cargo_build(
            Path::new(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\dist\music.nikgob.exe"),
            false
        ));
        assert!(!is_debug_cargo_build(
            Path::new(r"C:\Program Files\music.nikgob\nikgob.exe"),
            false
        ));
        assert!(is_debug_cargo_build(
            Path::new(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\debug\nikgob.exe"),
            false
        ));
        assert!(is_debug_cargo_build(
            Path::new(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release\nikgob.exe"),
            true
        ));
    }

    #[test]
    fn windows_swap_script_uses_env_vars_verifies_sha256_and_covers_recovery() {
        let script = WINDOWS_SWAP_SCRIPT;
        assert!(script.contains("$PidToWait = [int]$env:NIKGOB_UPD_PID"));
        assert!(script.contains("$CurExe = $env:NIKGOB_UPD_CUR"));
        assert!(script.contains("$NewExe = $env:NIKGOB_UPD_NEW"));
        assert!(script.contains("$ExpectedSha256 = $env:NIKGOB_UPD_SHA256"));
        assert!(script.contains("Get-FileHash -Algorithm SHA256 -LiteralPath $NewExe"));
        assert!(script.contains("$MaxAttempts = 50"));
        assert!(script.contains("$BackoffMs = 300"));
        assert!(script.contains("$MaxLogBytes = 262144"));
        assert!(script.contains("WaitForExit(30000)"));
        assert!(script.contains("Move-Item -LiteralPath $Src -Destination $Dst -Force"));
        assert!(script.contains("Copy-Item -LiteralPath $Src -Destination $Dst -Force"));
        assert!(script.contains("attempting rollback from '$OldExe'"));
        // Relaunch must occur on success, missing file, sha256 mismatch, backup move failure, rollback, and fatal recovery.
        assert_eq!(script.matches("Start-Relaunch '").count(), 6);
        assert!(script.contains("Remove-Item -LiteralPath $PSCommandPath -Force"));
        // Never use UAC elevation or explorer.exe fallback in the swap script.
        assert!(!script.contains("RunAs"));
        assert!(!script.contains("explorer.exe"));
    }

    #[test]
    fn create_ps1_exclusive_writes_utf8_bom_and_unique_names() {
        let dir = tempfile::tempdir().unwrap();
        let p1 = create_ps1_exclusive(dir.path(), 777, WINDOWS_SWAP_SCRIPT).unwrap();
        let p2 = create_ps1_exclusive(dir.path(), 777, WINDOWS_SWAP_SCRIPT).unwrap();
        assert_ne!(p1, p2, "each invocation uses a fresh random filename");
        assert!(p1.starts_with(dir.path()));

        let raw = std::fs::read(&p1).unwrap();
        assert!(raw.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert_eq!(std::str::from_utf8(&raw[3..]).unwrap(), WINDOWS_SWAP_SCRIPT);

        // Paths with ASCII quotes, Unicode smart quotes (U+2018..201B), Cyrillic,
        // and Hebrew are passed via env vars and never touch script bytes.
        let cfg = SwapConfig {
            pid: 99,
            cur_exe: PathBuf::from("C:\\Users\\Ник\u{2019}s'\\Музыка\\מוזיקה\\nikgob.exe"),
            new_exe: PathBuf::from("C:\\Users\\O\u{2018}Brien\\AppData\\Local\\updates\\new.exe"),
            old_exe: PathBuf::from("C:\\Users\\Ник\u{2019}s'\\Музыка\\מוזיקה\\nikgob.exe.old"),
            work_dir: PathBuf::from("C:\\Users\\Ник\u{2019}s'\\Музыка\\מוזיקה"),
            log_path: dir.path().join("nikgob-updater.log"),
            expected_sha256: "a".repeat(64),
        };
        let mut cmd = std::process::Command::new("powershell.exe");
        configure_swap_env(&mut cmd, &cfg);
        let envs: std::collections::HashMap<_, _> = cmd.get_envs().collect();
        assert_eq!(envs.get(std::ffi::OsStr::new("NIKGOB_UPD_CUR")), Some(&Some(cfg.cur_exe.as_os_str())));
        assert_eq!(envs.get(std::ffi::OsStr::new("NIKGOB_UPD_NEW")), Some(&Some(cfg.new_exe.as_os_str())));
        assert_eq!(
            envs.get(std::ffi::OsStr::new("NIKGOB_UPD_SHA256")),
            Some(&Some(std::ffi::OsStr::new(&cfg.expected_sha256)))
        );
    }

    #[test]
    fn protected_non_writable_dir_is_refused_without_elevation() {
        let protected = Path::new(r"C:\Program Files\music.nikgob");
        let err = check_windows_swap_writable(protected, false).unwrap_err();
        assert!(err.contains(r"C:\Program Files\music.nikgob"));
        assert!(check_windows_swap_writable(protected, true).is_ok());

        let ru = protected_dir_error_in(protected, nikgob_core::i18n::Locale::Ru);
        let en = protected_dir_error_in(protected, nikgob_core::i18n::Locale::En);
        assert!(ru.contains("защищена") && ru.contains("релиза"));
        assert!(en.contains("protected") && en.contains("release installer"));
    }

    #[test]
    fn apply_returns_failed_when_staged_file_is_missing_or_sha256_invalid() {
        let req = InstallUpdateRequest {
            id: 1,
            version: "0.2.2".to_owned(),
            file_path: Some(PathBuf::from(r"C:\nonexistent-nikgob-update-path\missing.exe")),
            fallback_url: "https://github.com/NikGob/music.nikgob/releases".to_owned(),
            sha256: Some("0".repeat(64)),
        };
        assert!(matches!(apply(&req), ApplyOutcome::Failed(_)));

        let dir = tempfile::tempdir().unwrap();
        let dummy = dir.path().join("update.exe");
        std::fs::write(&dummy, b"MZtest").unwrap();
        let no_sha = InstallUpdateRequest {
            id: 2,
            version: "0.2.2".to_owned(),
            file_path: Some(dummy),
            fallback_url: "https://github.com/NikGob/music.nikgob/releases".to_owned(),
            sha256: None,
        };
        match apply(&no_sha) {
            ApplyOutcome::Failed(msg) => {
                assert_eq!(msg, nikgob_core::i18n::update().invalid_checksum);
                assert!(!msg.contains("SHA-256"));
            }
            other => panic!("expected ApplyOutcome::Failed, got {other:?}"),
        }
    }

    #[test]
    fn dir_writability_probe_succeeds_and_cleans_up_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(dir_is_writable(dir.path(), 424242));
        assert!(!dir.path().join(".nikgob-upd-writecheck-424242.tmp").exists());
        assert!(!dir_is_writable(&dir.path().join("nonexistent-subdir"), 424242));
    }
}
