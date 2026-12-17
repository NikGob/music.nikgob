//! Platform installer hook for verified release updates on desktop.
//!
//! On Windows, a portable `music.nikgob-*.exe` cannot overwrite itself while
//! running; we spawn a tiny detached batch helper that waits for this PID to
//! exit, swaps the verified new executable in place (keeping a `.old` backup
//! during the move), relaunches the updated binary, and deletes itself.
//! Running from a Cargo `target\` build folder is detected and safely opens the
//! GitHub release page instead so development builds are never clobbered.

#[cfg(target_os = "windows")]
use std::path::Path;

use nikgob_view::InstallUpdateRequest;

/// Outcome returned to the desktop shell loop (`main.rs`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub enum ApplyOutcome {
    /// Detached swapper spawned; the app should quit cleanly now so the binary unlocks.
    QuitToApply,
    /// Opened the browser release page or download folder; keep running.
    OpenedExternal,
    /// Failed to apply update.
    Failed,
}

pub fn apply(req: &InstallUpdateRequest) -> ApplyOutcome {
    #[cfg(target_os = "windows")]
    {
        if let Some(new_exe) = req.file_path.as_deref()
            && new_exe.is_file()
        {
            match spawn_windows_swap(new_exe) {
                Ok(true) => return ApplyOutcome::QuitToApply,
                Ok(false) => {
                    open_url(&req.fallback_url);
                    return ApplyOutcome::OpenedExternal;
                }
                Err(e) => {
                    log::warn!("updater: windows swap failed: {e}");
                    open_url(&req.fallback_url);
                    return ApplyOutcome::Failed;
                }
            }
        }
        open_url(&req.fallback_url);
        ApplyOutcome::OpenedExternal
    }

    #[cfg(not(target_os = "windows"))]
    {
        open_url(&req.fallback_url);
        ApplyOutcome::OpenedExternal
    }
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

#[cfg(target_os = "windows")]
fn looks_like_cargo_build(exe: &Path) -> bool {
    let lower = exe.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\target\\debug\\")
        || lower.contains("\\target\\release\\")
        || lower.contains("\\target\\dist\\")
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
fn windows_swap_script() -> &'static str {
    "@echo off\r\n\
     chcp 65001 >NUL 2>&1\r\n\
     setlocal\r\n\
     for /L %%i in (1,1,30) do (\r\n\
       tasklist /FI \"PID eq %NIKGOB_UPD_PID%\" /NH /FO CSV 2>NUL | findstr /C:\",\\\"%NIKGOB_UPD_PID%\\\",\" >NUL || goto :swap\r\n\
       ping -n 2 127.0.0.1 >NUL\r\n\
     )\r\n\
     :swap\r\n\
     if exist \"%NIKGOB_UPD_OLD%\" del /F /Q \"%NIKGOB_UPD_OLD%\" >NUL 2>&1\r\n\
     move /Y \"%NIKGOB_UPD_CUR%\" \"%NIKGOB_UPD_OLD%\" >NUL 2>&1\r\n\
     if errorlevel 1 (\r\n\
       start \"\" \"%NIKGOB_UPD_CUR%\"\r\n\
       goto :cleanup\r\n\
     )\r\n\
     move /Y \"%NIKGOB_UPD_NEW%\" \"%NIKGOB_UPD_CUR%\" >NUL 2>&1\r\n\
     if errorlevel 1 (\r\n\
       move /Y \"%NIKGOB_UPD_OLD%\" \"%NIKGOB_UPD_CUR%\" >NUL 2>&1\r\n\
       start \"\" \"%NIKGOB_UPD_CUR%\"\r\n\
       goto :cleanup\r\n\
     )\r\n\
     start \"\" \"%NIKGOB_UPD_CUR%\"\r\n\
     :cleanup\r\n\
     del /F /Q \"%~f0\" >NUL 2>&1\r\n"
}

#[cfg(target_os = "windows")]
fn spawn_windows_swap(new_exe: &Path) -> std::io::Result<bool> {
    use std::os::windows::process::CommandExt;

    let current = std::env::current_exe()?;
    if looks_like_cargo_build(&current) {
        log::info!(
            "updater: running from cargo build directory ({}); opening release URL instead of self-replacing",
            current.display()
        );
        return Ok(false);
    }
    let pid = std::process::id();
    let Some(parent) = current.parent() else {
        return Ok(false);
    };
    if !dir_is_writable(parent, pid) {
        log::warn!(
            "updater: executable directory ({}) is not writable; opening release URL instead of self-replacing",
            parent.display()
        );
        return Ok(false);
    }
    let script_path = std::env::temp_dir().join(format!("nikgob-update-{pid}.cmd"));
    let mut old_os = current.as_os_str().to_os_string();
    old_os.push(".old");

    std::fs::write(&script_path, windows_swap_script())?;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    std::process::Command::new("cmd.exe")
        .args(["/C", &script_path.to_string_lossy()])
        .env("NIKGOB_UPD_PID", pid.to_string())
        .env("NIKGOB_UPD_CUR", &current)
        .env("NIKGOB_UPD_NEW", new_exe)
        .env("NIKGOB_UPD_OLD", &old_os)
        .creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS)
        .spawn()?;
    Ok(true)
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    #[test]
    fn windows_swap_script_restarts_app_on_all_paths() {
        let script = windows_swap_script();
        // Both failure branches plus the success path must relaunch `%NIKGOB_UPD_CUR%`.
        assert_eq!(script.matches("start \"\" \"%NIKGOB_UPD_CUR%\"").count(), 3);
    }

    #[test]
    fn dir_writability_probe_succeeds_and_cleans_up_temp_file() {
        let dir = std::env::temp_dir().join(format!("nikgob-upd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(dir_is_writable(&dir, 424242));
        assert!(!dir.join(".nikgob-upd-writecheck-424242.tmp").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
