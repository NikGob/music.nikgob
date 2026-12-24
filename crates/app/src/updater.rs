//! Platform installer hook for verified release updates on desktop.
//!
//! On Windows, a portable `music.nikgob-*.exe` cannot overwrite itself while
//! running; we spawn a detached hidden PowerShell helper that waits for this
//! exact PID to exit, retries moving the verified new executable in place (with
//! `.old` backup, `Copy-Item` fallback, and automatic rollback on failure),
//! relaunches the updated binary cleanly, logs diagnostics to
//! `%TEMP%\nikgob-updater.log`, and deletes itself.
//!
//! If the target directory is not writable (for example `C:\Program Files\...`),
//! automatic self-replacement is refused with `ApplyOutcome::Failed` instead of
//! elevating a script from user-writable `%TEMP%`, so the user sees why and can
//! update explicitly via the release page.
//!
//! Debug builds (`cfg!(debug_assertions)` or `\target\debug\`) are refused with
//! a structured error instead of silently opening GitHub so the user sees why
//! and can explicitly choose to open the release page.

use std::path::Path;
#[cfg(target_os = "windows")]
use std::path::PathBuf;

use nikgob_view::InstallUpdateRequest;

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
        match spawn_windows_swap(new_exe) {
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

fn open_url(url: &str) {
    if !url.starts_with("https://") && !url.starts_with("http://") {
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
            "Папка установки ({}) защищена от записи — обновите приложение через установщик со страницы релиза",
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
#[derive(Debug, Clone)]
struct SwapConfig {
    pid: u32,
    cur_exe: PathBuf,
    new_exe: PathBuf,
    old_exe: PathBuf,
    work_dir: PathBuf,
    log_path: PathBuf,
}

#[cfg(target_os = "windows")]
fn ps_single_quote(raw: &str) -> String {
    raw.replace('\'', "''")
}

#[cfg(target_os = "windows")]
fn ps_path_literal(path: &Path) -> String {
    ps_single_quote(&path.to_string_lossy())
}

#[cfg(target_os = "windows")]
fn build_windows_swap_script(cfg: &SwapConfig) -> String {
    let cur = ps_path_literal(&cfg.cur_exe);
    let new = ps_path_literal(&cfg.new_exe);
    let old = ps_path_literal(&cfg.old_exe);
    let work = ps_path_literal(&cfg.work_dir);
    let log = ps_path_literal(&cfg.log_path);

    format!(
        r#"$ErrorActionPreference = 'Stop'
$PidToWait = {pid}
$CurExe = '{cur}'
$NewExe = '{new}'
$OldExe = '{old}'
$WorkDir = '{work}'
$LogPath = '{log}'
$MaxAttempts = 50
$BackoffMs = 300

function Write-Log([string]$Message) {{
    try {{
        $ts = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss.fff')
        Add-Content -LiteralPath $LogPath -Value "[$ts] [pid=$PidToWait] $Message" -Encoding UTF8
    }} catch {{}}
}}

function Start-Relaunch([string]$Reason) {{
    Start-Sleep -Milliseconds 150
    Write-Log "Relaunching '$CurExe' ($Reason)"
    try {{
        Start-Process -FilePath $CurExe -WorkingDirectory $WorkDir | Out-Null
        Write-Log "Relaunched via Start-Process"
    }} catch {{
        Write-Log "Relaunch failed: $($_.Exception.Message)"
    }}
}}

function Move-WithRetry([string]$Src, [string]$Dst, [bool]$AllowCopyFallback) {{
    for ($i = 1; $i -le $MaxAttempts; $i++) {{
        try {{
            if (Test-Path -LiteralPath $Dst) {{
                Remove-Item -LiteralPath $Dst -Force -ErrorAction Stop
            }}
            Move-Item -LiteralPath $Src -Destination $Dst -Force -ErrorAction Stop
            Write-Log "Moved '$Src' -> '$Dst' on attempt $i"
            return $true
        }} catch {{
            $moveErr = $_.Exception.Message
            if ($AllowCopyFallback) {{
                try {{
                    Copy-Item -LiteralPath $Src -Destination $Dst -Force -ErrorAction Stop
                    Remove-Item -LiteralPath $Src -Force -ErrorAction SilentlyContinue
                    Write-Log "Copied (fallback) '$Src' -> '$Dst' on attempt $i (move error: $moveErr)"
                    return $true
                }} catch {{
                    $copyErr = $_.Exception.Message
                    if ($i -eq 1 -or ($i % 10) -eq 0 -or $i -eq $MaxAttempts) {{
                        Write-Log "Attempt $i/$MaxAttempts failed: move='$moveErr' copy='$copyErr'"
                    }}
                }}
            }} else {{
                if ($i -eq 1 -or ($i % 10) -eq 0 -or $i -eq $MaxAttempts) {{
                    Write-Log "Attempt $i/$MaxAttempts failed: move='$moveErr'"
                }}
            }}
            Start-Sleep -Milliseconds $BackoffMs
        }}
    }}
    return $false
}}

try {{
    Write-Log "Swap started: cur='$CurExe' new='$NewExe' old='$OldExe'"
    try {{
        $proc = Get-Process -Id $PidToWait -ErrorAction Stop
        Write-Log "Waiting for PID $PidToWait to exit"
        $exited = $proc.WaitForExit(30000)
        Write-Log "WaitForExit returned: $exited"
    }} catch {{
        Write-Log "PID $PidToWait already exited"
    }}
    for ($w = 0; $w -lt 20; $w++) {{
        if (-not (Get-Process -Id $PidToWait -ErrorAction SilentlyContinue)) {{
            break
        }}
        Start-Sleep -Milliseconds 150
    }}

    if (-not (Test-Path -LiteralPath $NewExe)) {{
        Write-Log "ERROR: staged update file missing at '$NewExe'"
        Start-Relaunch 'missing-new-exe'
        exit 1
    }}

    if (-not (Move-WithRetry -Src $CurExe -Dst $OldExe -AllowCopyFallback $false)) {{
        Write-Log "ERROR: could not move current executable to backup after $MaxAttempts attempts"
        Start-Relaunch 'backup-move-failed'
        exit 1
    }}

    if (-not (Move-WithRetry -Src $NewExe -Dst $CurExe -AllowCopyFallback $true)) {{
        Write-Log "ERROR: could not install new executable; attempting rollback from '$OldExe'"
        $rolledBack = Move-WithRetry -Src $OldExe -Dst $CurExe -AllowCopyFallback $true
        Write-Log "Rollback result: $rolledBack"
        Start-Relaunch 'rollback-after-install-failure'
        exit 1
    }}

    Write-Log "Swap succeeded; backup kept at '$OldExe'"
    Start-Relaunch 'updated'
    exit 0
}} catch {{
    Write-Log "FATAL: $($_.Exception.Message)"
    if ((-not (Test-Path -LiteralPath $CurExe)) -and (Test-Path -LiteralPath $OldExe)) {{
        Write-Log "Restoring backup '$OldExe' after fatal error"
        $null = Move-WithRetry -Src $OldExe -Dst $CurExe -AllowCopyFallback $true
    }}
    Start-Relaunch 'fatal-recovery'
    exit 1
}} finally {{
    if ($PSCommandPath) {{
        Remove-Item -LiteralPath $PSCommandPath -Force -ErrorAction SilentlyContinue
    }}
}}
"#,
        pid = cfg.pid
    )
}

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

/// Writes a PowerShell script with a UTF-8 BOM (`0xEF 0xBB 0xBF`) so Windows
/// PowerShell 5.1 reads Cyrillic, Hebrew, and other non-ASCII paths as UTF-8
/// instead of falling back to the legacy ANSI code page.
#[cfg(target_os = "windows")]
fn write_ps1_utf8_bom(path: &Path, script: &str) -> std::io::Result<()> {
    const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];
    let body = script.strip_prefix('\u{FEFF}').unwrap_or(script);
    let mut bytes = Vec::with_capacity(UTF8_BOM.len() + body.len());
    bytes.extend_from_slice(&UTF8_BOM);
    bytes.extend_from_slice(body.as_bytes());
    std::fs::write(path, bytes)
}

#[cfg(target_os = "windows")]
fn spawn_windows_swap(new_exe: &Path) -> Result<(), String> {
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

    let temp_dir = std::env::temp_dir();
    let script_path = temp_dir.join(format!("nikgob-update-{pid}.ps1"));
    let log_path = temp_dir.join("nikgob-updater.log");
    let mut old_os = current.as_os_str().to_os_string();
    old_os.push(".old");

    let cfg = SwapConfig {
        pid,
        cur_exe: current,
        new_exe: new_exe.to_path_buf(),
        old_exe: PathBuf::from(old_os),
        work_dir,
        log_path,
    };

    let script = build_windows_swap_script(&cfg);
    write_ps1_utf8_bom(&script_path, &script)
        .map_err(|e| format!("{}: {e}", u.swap_spawn_failed))?;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let ps = powershell_exe();

    let res = std::process::Command::new(&ps)
        .args([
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
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn();
    if let Err(e) = res {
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
    fn windows_swap_script_covers_pid_wait_retries_rollback_logging_and_relaunch() {
        let cfg = SwapConfig {
            pid: 4242,
            cur_exe: PathBuf::from(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release\nikgob.exe"),
            new_exe: PathBuf::from(r"C:\Users\PC\AppData\Local\nikgob\updates\music.nikgob-0.2.2.exe"),
            old_exe: PathBuf::from(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release\nikgob.exe.old"),
            work_dir: PathBuf::from(r"C:\Users\PC\Documents\GitHub\music.nikgob\target\release"),
            log_path: PathBuf::from(r"C:\Temp\nikgob-updater.log"),
        };
        let script = build_windows_swap_script(&cfg);
        assert!(script.contains("$PidToWait = 4242"));
        assert!(script.contains("$MaxAttempts = 50"));
        assert!(script.contains("$BackoffMs = 300"));
        assert!(script.contains("WaitForExit(30000)"));
        assert!(script.contains("Move-Item -LiteralPath $Src -Destination $Dst -Force"));
        assert!(script.contains("Copy-Item -LiteralPath $Src -Destination $Dst -Force"));
        assert!(script.contains("attempting rollback from '$OldExe'"));
        assert!(script.contains("nikgob-updater.log"));
        // Relaunch must occur on success, missing file, backup move failure, rollback, and fatal recovery.
        assert_eq!(script.matches("Start-Relaunch '").count(), 5);
        assert!(script.contains("Remove-Item -LiteralPath $PSCommandPath -Force"));
        // Never use UAC elevation or explorer.exe fallback in the swap script.
        assert!(!script.contains("RunAs"));
        assert!(!script.contains("explorer.exe"));
    }

    #[test]
    fn windows_swap_script_escapes_single_quotes_and_preserves_unicode_paths() {
        let cfg = SwapConfig {
            pid: 99,
            cur_exe: PathBuf::from(r"C:\Users\Ник's\Музыка\מוזיקה\nikgob.exe"),
            new_exe: PathBuf::from(r"C:\Users\O'Brien\AppData\Local\updates\new.exe"),
            old_exe: PathBuf::from(r"C:\Users\Ник's\Музыка\מוזיקה\nikgob.exe.old"),
            work_dir: PathBuf::from(r"C:\Users\Ник's\Музыка\מוזיקה"),
            log_path: PathBuf::from(r"C:\Temp\nikgob-updater.log"),
        };
        let script = build_windows_swap_script(&cfg);
        assert!(script.contains(r"$CurExe = 'C:\Users\Ник''s\Музыка\מוזיקה\nikgob.exe'"));
        assert!(script.contains(r"$NewExe = 'C:\Users\O''Brien\AppData\Local\updates\new.exe'"));
        assert!(!script.contains("$Elevated"));
    }

    #[test]
    fn write_ps1_utf8_bom_prepends_bom_for_non_ascii_paths() {
        let dir = tempfile::tempdir().unwrap();
        let script_path = dir.path().join("nikgob-update-test.ps1");
        let cfg = SwapConfig {
            pid: 777,
            cur_exe: PathBuf::from(r"C:\Пользователи\Музыка\מוזיקה\nikgob.exe"),
            new_exe: PathBuf::from(r"C:\Пользователи\Обновления\new.exe"),
            old_exe: PathBuf::from(r"C:\Пользователи\Музыка\מוזיקה\nikgob.exe.old"),
            work_dir: PathBuf::from(r"C:\Пользователи\Музыка\מוזיקה"),
            log_path: dir.path().join("nikgob-updater.log"),
        };
        let script = build_windows_swap_script(&cfg);
        write_ps1_utf8_bom(&script_path, &script).unwrap();

        let raw = std::fs::read(&script_path).unwrap();
        assert!(raw.starts_with(&[0xEF, 0xBB, 0xBF]));
        let decoded = std::str::from_utf8(&raw[3..]).unwrap();
        assert_eq!(decoded, script);
        assert!(decoded.contains("Пользователи"));
        assert!(decoded.contains("מוזיקה"));

        // Passing content that already starts with a BOM must not emit a double BOM.
        let prefixed = format!("\u{FEFF}{script}");
        write_ps1_utf8_bom(&script_path, &prefixed).unwrap();
        let raw_prefixed = std::fs::read(&script_path).unwrap();
        assert!(raw_prefixed.starts_with(&[0xEF, 0xBB, 0xBF]));
        assert!(!raw_prefixed[3..].starts_with(&[0xEF, 0xBB, 0xBF]));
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
    fn apply_returns_failed_when_staged_file_is_missing() {
        let req = InstallUpdateRequest {
            id: 1,
            version: "0.2.2".to_owned(),
            file_path: Some(PathBuf::from(r"C:\nonexistent-nikgob-update-path\missing.exe")),
            fallback_url: "https://example.invalid/release".to_owned(),
        };
        assert!(matches!(apply(&req), ApplyOutcome::Failed(_)));
    }

    #[test]
    fn dir_writability_probe_succeeds_and_cleans_up_temp_file() {
        let dir = tempfile::tempdir().unwrap();
        assert!(dir_is_writable(dir.path(), 424242));
        assert!(!dir.path().join(".nikgob-upd-writecheck-424242.tmp").exists());
        assert!(!dir_is_writable(&dir.path().join("nonexistent-subdir"), 424242));
    }
}
