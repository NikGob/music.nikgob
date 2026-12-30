//! Install a verified daemon release beside the running executable.

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use nikgob_view::InstallUpdateRequest;

const BACKUP: &str = ".nikgobd.old";
const STAGING: &str = ".nikgobd.new.";

pub fn cleanup_old_binaries(current_exe: &Path) {
    let Some(dir) = current_exe.parent() else { return };
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if (name == BACKUP || name.starts_with(STAGING)) && entry.path() != current_exe
            && fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_file())
        {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub fn apply_daemon_update(req: &InstallUpdateRequest, target_exe: &Path) -> Result<PathBuf, String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);

    if nikgob_runtime::is_nixos_store_exe(target_exe) {
        return Err("cannot replace an executable in the Nix store".into());
    }
    let metadata = fs::symlink_metadata(target_exe).map_err(|e| format!("inspect executable: {e}"))?;
    if !metadata.is_file() {
        return Err("daemon executable must be a regular file".into());
    }
    let dir = target_exe.parent().filter(|p| p.is_dir()).ok_or("missing executable directory")?;
    let archive = req.file_path.as_deref().ok_or("missing daemon archive")?;
    let sha = req.sha256.as_deref().ok_or("missing daemon SHA-256 checksum")?;
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let staged = dir.join(format!("{STAGING}{}.{seq}", std::process::id()));
    nikgob_runtime::extract_daemon_binary_from_tar_gz(archive, sha, &staged)?;
    if let Err(e) = swap_executable_atomic(target_exe, &staged) {
        let _ = fs::remove_file(&staged);
        return Err(format!("replace daemon executable: {e}"));
    }
    let _ = fs::remove_file(archive);
    Ok(target_exe.to_owned())
}

fn swap_executable_atomic(target: &Path, staged: &Path) -> io::Result<()> {
    let dir = target.parent().ok_or_else(|| io::Error::other("missing executable directory"))?;
    let backup = dir.join(BACKUP);
    if target == backup {
        return Err(io::Error::other("reserved daemon backup path"));
    }
    #[cfg(unix)]
    let directory = fs::File::open(dir)?;

    match fs::symlink_metadata(&backup) {
        Ok(m) if m.is_file() || m.is_symlink() => fs::remove_file(&backup)?,
        Ok(_) => return Err(io::Error::other("invalid daemon backup path")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Prefer a hard link for an instant backup; otherwise copy+fsync the
    // running binary to backup so `target` stays live through the atomic rename.
    if fs::hard_link(target, &backup).is_err() {
        copy_backup_file(target, &backup)?;
    }
    if let Err(e) = fs::rename(staged, target) {
        let _ = fs::remove_file(&backup);
        return Err(e);
    }
    #[cfg(unix)]
    if let Err(e) = directory.sync_all() {
        if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported) {
            log::warn!("nikgobd: directory sync unsupported after update swap: {e}");
        } else {
            restore_backup(target, &backup, &e)?;
            return Err(e);
        }
    }
    Ok(())
}

fn copy_backup_file(target: &Path, backup: &Path) -> io::Result<()> {
    let mut src = fs::File::open(target)?;
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    let mode = {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mode = src.metadata()?.permissions().mode() & 0o777;
        opts.mode(mode);
        mode
    };
    let mut dst = opts.open(backup)?;
    let res = io::copy(&mut src, &mut dst).and_then(|_| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            dst.set_permissions(fs::Permissions::from_mode(mode))?;
        }
        dst.sync_all()
    });
    if let Err(e) = res {
        drop(dst);
        let _ = fs::remove_file(backup);
        return Err(e);
    }
    Ok(())
}

#[cfg(any(unix, test))]
fn restore_backup(target: &Path, backup: &Path, failure: &io::Error) -> io::Result<()> {
    fs::rename(backup, target).map_err(|e| {
        io::Error::other(format!("{failure}, rollback from {} failed: {e}", backup.display()))
    })
}

#[cfg(any(unix, test))]
fn rollback_failed_reexec(exe: &Path) -> bool {
    let Some(dir) = exe.parent() else { return false };
    let backup = dir.join(BACKUP);
    if exe == backup || !fs::symlink_metadata(&backup).is_ok_and(|m| m.is_file()) {
        return false;
    }
    match fs::rename(&backup, exe) {
        Ok(()) => {
            #[cfg(unix)]
            match fs::File::open(dir) {
                Ok(directory) => {
                    if let Err(e) = directory.sync_all() {
                        if matches!(e.kind(), io::ErrorKind::InvalidInput | io::ErrorKind::Unsupported) {
                            log::warn!("nikgobd: directory sync unsupported after rollback: {e}");
                        } else {
                            log::error!("nikgobd: directory sync failed after rollback: {e}");
                        }
                    }
                }
                Err(e) => {
                    log::error!("nikgobd: cannot open directory {} after rollback: {e}", dir.display());
                }
            }
            log::warn!("nikgobd: restored previous executable from {} after restart failure", backup.display());
            true
        }
        Err(e) => {
            log::error!("nikgobd: failed to restore backup {}: {e}", backup.display());
            false
        }
    }
}

pub fn reexec_self(exe: &Path, args: &[OsString]) -> ! {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        let error = std::process::Command::new(exe).args(args).exec();
        log::error!("nikgobd: cannot restart {}: {error}", exe.display());
        rollback_failed_reexec(exe);
        std::process::exit(1)
    }
    #[cfg(not(unix))]
    {
        let _ = (exe, args);
        log::info!("nikgobd: in-place restart is only available on Unix");
        std::process::exit(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Hex-encoded gzip of minimal ustar archives with 64-byte ELF64 headers, each with its own SHA-256.
    // The malformed fixtures must reach the tar/ELF parser, so their digests match.
    type Fixture = (&'static str, &'static str);
    const VALID_X64: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4ad135d033d2b3d4cdc9cc2badd0adb0308b3733d1cf\
         834831d00c184081a18139aab8a18191b939838201031d406971496211c38805f5ae3e6e4c8c\
         8c703e33831d0323013d0e486c9a279251300a46c1281805340100b6e9643c00080000",
        "d0298f6ef01ebe7ab6ff3c2386c4c123f0b9be9c8185dc79020ce5cd6272424f",
    );
    const VALID_ARM64: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4ad135d033d2b3d4cdc9cc2badd04d4c2c4ace3033d1\
         cf83c831d00a184081a18139aab8a181a9b921838201031d406971496211c38805f5ae3e6e4c\
         8c8c703e33c3760646027a1c90d8b44e23a360148c8251300a68030061f619f700080000",
        "d46282555d9f2db3f45f71e7d6d47fd678d344c61314bceed8d836fcc3942e1d",
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    const VALID: Fixture = VALID_ARM64;
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    const VALID: Fixture = VALID_X64;

    const TRAVERSAL: Fixture = (
        "1f8b080000000000020ad3d3d3cfcbcc4ecf4f4a61a03b308002430373347113631303060503\
         7a38a2b4b824b18861c4827a571f37264646389f99c18e8191801e0724f680259e51300a46c1\
         2818051401005dc0c16200080000",
        "17e7510cb32a4c01437941d02536dc7048fa6d03860f85a5164b6c90d76e9efd",
    );
    const ABSOLUTE: Fixture = (
        "1f8b080000000000020ad34f2d49d6cfcbcc4ecf4f4a61a03330800243037334711373537306\
         05037a38a2b4b824b18861c4827a571f37264646389f99c18e8191801e0724f600259d51300a\
         46c1281805140200be31ce7400080000",
        "16d7d8a4179cdc934ce1c5b229065c3c8c3a578d74fc1cb23f5f9c070fe13efc",
    );
    const NESTED: Fixture = (
        "1f8b080000000000020a4bd44fd2cfcbcc4ecf4f4a61a0373080024303733471135333330605\
         037a38a2b4b824b18861c4827a571f37264646389f99c18e8191801e0724f640a59d51300a46\
         c128180594010015bde84700080000",
        "56d4227aa46974254bb285042d6c4870613b3de1871b22d6103a452cad034ab9",
    );
    const LINK: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4a61180860800068e2268686e60c0a46f47044697149\
         6211c3281805a360148c38000085cb9ae100060000",
        "2cea3337091284b32d46dcbeed8b340bdd33b1d4f103ca9b6f52ec0a10a35ce4",
    );
    const SCRIPT: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4a61180860000586868668e2268646060c0a06f47044\
         6971496211c38805ca8afa499979fac5190a14028651300a46c128180543090000eeeeea6b00\
         080000",
        "d71864510750230ae141ffef492b45899ce8e2b3c6c895bf3c4804079c17b081",
    );
    const SHORT_ELF: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4a6118086000072668e2268646860c0a06f470446971\
         496211c38805f5ae3e6e0ca360148c8251300a461c00006451e91200080000",
        "5469d712e908be53af051db336c4afd6192516edf7a446c02a6bbd88934e829b",
    );
    const ELF32: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4a6118086000058606e668e2268646a60c0a06f47044\
         6971496211c38805f5ae3e6e8c8c8c703e33831d0323013d0e48ecbc014c3fa360148c825130\
         0ac80700a9a234f100080000",
        "1e2fd50b65c2d6f5c6f121d293fbc26d91e6d118783bdf905f2950af2430df81",
    );
    const WRONG_MACHINE: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4a6118086000058606e668e2268646a60c0a06f47044\
         6971496211c38805f5ae3e6e4c8c8c703e33c3670646027a1c90d87903987e46c1281805a360\
         14900f00477187ef00080000",
        "9581a6e8e02f199b073725ad9a51217af8470dceac08b247c1c8c43080b32558",
    );
    const DUPLICATE: Fixture = (
        "1f8b080000000000020acbcbcc4ecf4f4a6118086000058606e668e2268646a60c0a06f47044\
         6971496211c38805f5ae3e6e4c8c8c703e33831d0323013d0e48ecbc014c3fa3807290379aff\
         47f3ff68fe1f05a360148c8211070094d6dcd8000c0000",
        "3d99e7d52b9f99051b5649537267890392b63ac38fdcf941f08810c52ad32e16",
    );

    fn request(dir: &Path, (hex, sha): Fixture) -> InstallUpdateRequest {
        let path = dir.join("download.tar.gz");
        let bytes: Vec<u8> = (0..hex.len()).step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        fs::write(&path, bytes).unwrap();
        InstallUpdateRequest {
            id: 1,
            version: "0.2.9".into(),
            file_path: Some(path),
            fallback_url: String::new(),
            sha256: Some(sha.into()),
        }
    }

    #[test]
    fn install_daemon_release_and_clean_up_after_restart() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nikgobd");
        let backup = dir.path().join(BACKUP);
        fs::write(&target, b"old daemon").unwrap();
        fs::write(&backup, b"stale").unwrap();
        let req = request(dir.path(), VALID);
        assert_eq!(apply_daemon_update(&req, &target).unwrap(), target);
        let installed = fs::read(&target).unwrap();
        assert_eq!(installed.len(), 71);
        assert!(installed.starts_with(b"\x7fELF\x02\x01\x01"));
        assert!(installed.ends_with(b"nikgobd"));
        assert_eq!(fs::read(&backup).unwrap(), b"old daemon");
        assert!(!req.file_path.unwrap().exists());
        #[cfg(not(target_os = "linux"))]
        {
            let arm_target = dir.path().join("nikgobd-arm64");
            fs::write(&arm_target, b"old arm64").unwrap();
            let arm_req = request(dir.path(), VALID_ARM64);
            assert_eq!(apply_daemon_update(&arm_req, &arm_target).unwrap(), arm_target);
            assert_eq!(fs::read(&arm_target).unwrap().len(), 71);
            fs::remove_file(&arm_target).unwrap();
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&target).unwrap().permissions().mode() & 0o777, 0o755);
        }
        let stale = dir.path().join(".nikgobd.new.2.1");
        let keep = dir.path().join(".nikgobd.new.directory");
        fs::write(&stale, b"incomplete").unwrap();
        fs::create_dir(&keep).unwrap();
        cleanup_old_binaries(&target);
        assert!(!backup.exists() && !stale.exists());
        assert!(keep.is_dir() && target.is_file());
    }

    #[test]
    fn malformed_releases_leave_executable_and_backup_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nikgobd");
        fs::write(&target, b"original").unwrap();
        for fixture in [TRAVERSAL, ABSOLUTE, NESTED, LINK, SCRIPT, SHORT_ELF, ELF32, WRONG_MACHINE, DUPLICATE] {
            let req = request(dir.path(), fixture);
            let error = apply_daemon_update(&req, &target).unwrap_err();
            assert!(error.starts_with("invalid daemon archive:"), "{error}");
            assert_eq!(fs::read(&target).unwrap(), b"original");
            assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 2);
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        {
            let req = request(dir.path(), VALID_ARM64);
            let error = apply_daemon_update(&req, &target).unwrap_err();
            assert!(error.contains("architecture mismatch"), "{error}");
            assert_eq!(fs::read(&target).unwrap(), b"original");
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            let req = request(dir.path(), VALID_X64);
            let error = apply_daemon_update(&req, &target).unwrap_err();
            assert!(error.contains("architecture mismatch"), "{error}");
            assert_eq!(fs::read(&target).unwrap(), b"original");
        }
        let mut req = request(dir.path(), VALID);
        req.sha256 = Some("0".repeat(64));
        assert!(apply_daemon_update(&req, &target).unwrap_err().contains("checksum mismatch"));
        req.sha256 = None;
        assert!(apply_daemon_update(&req, &target).is_err());
        req.file_path = None;
        assert!(apply_daemon_update(&req, &target).is_err());
        assert_eq!(fs::read(target).unwrap(), b"original");
        assert!(!dir.path().join(BACKUP).exists());
    }

    #[test]
    fn install_failure_and_failed_reexec_preserve_or_restore_original() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("nikgobd");
        let backup = dir.path().join(BACKUP);
        let missing = dir.path().join(".nikgobd.new.missing");
        fs::write(&target, b"original").unwrap();

        // Fallback copy backup keeps target live while syncing a complete copy
        // and preserving original permissions regardless of umask.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        }
        copy_backup_file(&target, &backup).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read(&backup).unwrap(), b"original");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&backup).unwrap().permissions().mode() & 0o777, 0o755);
        }
        fs::remove_file(&backup).unwrap();

        // Swap failure leaves original target intact and cleans up backup.
        assert!(swap_executable_atomic(&target, &missing).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(!backup.exists());

        // Rollback after a failed re-exec restores `.nikgobd.old` over the broken binary.
        fs::write(&backup, b"original").unwrap();
        fs::write(&target, b"broken new binary").unwrap();
        assert!(rollback_failed_reexec(&target));
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(!backup.exists());
        assert!(!rollback_failed_reexec(&target));

        // Direct restore_backup restores original on I/O errors.
        fs::write(&backup, b"original").unwrap();
        fs::write(&target, b"unflushed").unwrap();
        restore_backup(&target, &backup, &io::Error::other("sync failed")).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert!(!backup.exists());

        // Directory colliding with backup path aborts cleanly without touching target.
        fs::create_dir(&backup).unwrap();
        let req = request(dir.path(), VALID);
        assert!(apply_daemon_update(&req, &target).is_err());
        assert!(backup.is_dir());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_preserves_links_and_install_refuses_link_targets() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("nikgobd");
        let link = dir.path().join(".nikgobd.new.link");
        fs::write(&exe, b"original").unwrap();
        symlink(&exe, &link).unwrap();
        cleanup_old_binaries(&exe);
        assert!(link.is_symlink());
        assert!(apply_daemon_update(&request(dir.path(), VALID), &link).is_err());
        assert_eq!(fs::read(exe).unwrap(), b"original");
    }
}

