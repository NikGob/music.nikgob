//! The files of the mesh in the data dir (`mesh/`): this instance's key
//! (`node.key`), the ring's key on the device that made the ring
//! (`ring.key`), the ring itself (`ring.json`) and, on a headless instance,
//! the pairing code it shows (`pair-code`). Secrets are written with mode
//! 0600 on unix, every file atomically (a temporary file renamed over).

use std::io::Write;
use std::path::{Path, PathBuf};

use iroh::{PublicKey, SecretKey};

/// Where the mesh keeps its files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MeshPaths {
    pub dir: PathBuf,
}

impl MeshPaths {
    /// `<data_dir>/mesh`.
    pub fn of(data_dir: &Path) -> Self {
        Self { dir: data_dir.join("mesh") }
    }

    pub fn node_key(&self) -> PathBuf {
        self.dir.join("node.key")
    }

    pub fn ring_key(&self) -> PathBuf {
        self.dir.join("ring.key")
    }

    /// Temporary backup of the previous `ring.key` written during key rotation
    /// so a crash between `ring.key` and `ring.json` writes is recoverable.
    pub fn ring_key_backup(&self) -> PathBuf {
        self.dir.join("ring.key.prev")
    }

    pub fn ring(&self) -> PathBuf {
        self.dir.join("ring.json")
    }

    /// The short-lived record that lets members of the previous ring migrate
    /// automatically after a two-ring merge.
    pub fn migration(&self) -> PathBuf {
        self.dir.join("migration.json")
    }

    pub fn pair_code(&self) -> PathBuf {
        self.dir.join("pair-code")
    }

    /// Headless Join-Me ticket (`nkj1…`, mode 0600 on Unix) written alongside
    /// `pair-code` while unpaired so `nikgobd` can be admitted across networks
    /// without mDNS.
    pub fn join_ticket(&self) -> PathBuf {
        self.dir.join("join-ticket")
    }
}

/// Retries transient Windows `PermissionDenied` errors caused by antivirus /
/// indexer handles briefly holding a target file during atomic rename or delete.
fn retry_fs<T>(mut op: impl FnMut() -> std::io::Result<T>) -> std::io::Result<T> {
    #[cfg(windows)]
    {
        for attempt in 0..8u32 {
            match op() {
                Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempt < 7 => {
                    std::thread::sleep(std::time::Duration::from_millis(15 * u64::from(attempt + 1)));
                }
                other => return other,
            }
        }
    }
    op()
}

/// Removes `path` with bounded Windows `PermissionDenied` retries; `NotFound` is Ok.
pub(crate) fn remove_file_retry(path: &Path) -> std::io::Result<()> {
    match retry_fs(|| std::fs::remove_file(path)) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

/// 32 random bytes from the system.
pub(crate) fn random32() -> std::io::Result<[u8; 32]> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| std::io::Error::other(format!("no randomness: {e}")))?;
    Ok(b)
}

/// Writes `bytes` to `path` through a unique `O_EXCL` temporary file beside it
/// (mode 0600 on unix when `private`), then renames it over.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8], private: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| std::io::Error::other(format!("no randomness: {e}")))?;
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{}.{}.tmp", std::process::id(), crate::ring::hex(&salt)));
    let tmp = PathBuf::from(tmp);
    let mut created = false;
    let result = (|| {
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private;
        let mut f = opts.open(&tmp)?;
        created = true;
        f.write_all(bytes)?;
        f.sync_all()?;
        drop(f);
        retry_fs(|| std::fs::rename(&tmp, path))?;
        sync_parent_dir(path);
        Ok(())
    })();
    if created && result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// Flushes directory metadata on Unix after an atomic rename or removal so
/// key/ring state updates survive sudden power loss.
#[cfg(unix)]
fn sync_parent_dir(path: &Path) {
    if let Some(dir) = path.parent()
        && let Ok(d) = std::fs::File::open(dir)
    {
        let _ = d.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_dir(_path: &Path) {}

/// A key file: 32 raw bytes.
pub(crate) fn read_key(path: &Path) -> std::io::Result<Option<SecretKey>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let arr: [u8; 32] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("{}: not a key", path.display())))?;
            Ok(Some(SecretKey::from_bytes(&arr)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// A new random key, written to `path` (0600).
pub(crate) fn new_key(path: &Path) -> std::io::Result<SecretKey> {
    let bytes = random32()?;
    write_atomic(path, &bytes, true)?;
    Ok(SecretKey::from_bytes(&bytes))
}

/// Persists `key` to `ring.key` atomically with mode 0600 on unix.
pub(crate) fn write_ring_key(paths: &MeshPaths, key: &SecretKey) -> std::io::Result<()> {
    write_atomic(&paths.ring_key(), &key.to_bytes(), true)
}

/// Persists `key` to `ring.key.prev` atomically with mode 0600 on unix.
pub(crate) fn write_ring_key_backup(paths: &MeshPaths, key: &SecretKey) -> std::io::Result<()> {
    write_atomic(&paths.ring_key_backup(), &key.to_bytes(), true)
}

/// Removes `ring.key` from disk if present.
pub(crate) fn remove_ring_key(paths: &MeshPaths) {
    let p = paths.ring_key();
    match retry_fs(|| std::fs::remove_file(&p)) {
        Ok(()) => {
            sync_parent_dir(&p);
            log::info!("mesh: removed {}", p.display());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("mesh: cannot remove {}: {e}", p.display()),
    }
}

/// Removes `ring.key.prev` from disk if present.
pub(crate) fn remove_ring_key_backup(paths: &MeshPaths) {
    let p = paths.ring_key_backup();
    match retry_fs(|| std::fs::remove_file(&p)) {
        Ok(()) => {
            sync_parent_dir(&p);
            log::info!("mesh: removed {}", p.display());
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => log::warn!("mesh: cannot remove {}: {e}", p.display()),
    }
}

/// Decodes a hex-encoded 32-byte Ed25519 ring key and verifies its public half
/// matches `expected_public`. Never logs secret bytes.
pub(crate) fn decode_ring_key(raw: &str, expected_public: &PublicKey) -> Option<SecretKey> {
    let bytes = crate::ring::unhex(raw)?;
    let arr: [u8; 32] = bytes.as_slice().try_into().ok()?;
    let rk = SecretKey::from_bytes(&arr);
    (rk.public() == *expected_public).then_some(rk)
}

/// This instance's key, made on the first start.
pub fn node_key(paths: &MeshPaths) -> std::io::Result<SecretKey> {
    match read_key(&paths.node_key())? {
        Some(k) => Ok(k),
        None => {
            let k = new_key(&paths.node_key())?;
            log::info!("mesh: a new node key, id {}", k.public());
            Ok(k)
        }
    }
}

/// This instance is no longer in its ring: the ring's files go (the node
/// key stays: it is still this device). Removes `ring.key.prev` and `ring.key`
/// before `ring.json` so a strict abort never leaves `ring.json` deleted while
/// `ring.key` or its backup could not be removed. Returns the first non-`NotFound`
/// I/O error if any file could not be removed.
pub(crate) fn wipe_ring(paths: &MeshPaths, strict: bool) -> std::io::Result<()> {
    let mut first_err: Option<std::io::Error> = None;
    let mut removed_any = false;
    for p in [paths.ring_key_backup(), paths.ring_key(), paths.ring(), paths.migration()] {
        match retry_fs(|| std::fs::remove_file(&p)) {
            Ok(()) => {
                removed_any = true;
                log::info!("mesh: removed {}", p.display());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                log::warn!("mesh: cannot remove {}: {e}", p.display());
                if strict {
                    if removed_any {
                        sync_parent_dir(&paths.ring());
                    }
                    return Err(e);
                }
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    if removed_any {
        sync_parent_dir(&paths.ring());
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

/// The code a headless instance shows, for `nikgobd pair-code` (0600);
/// `None` removes the file.
pub(crate) fn write_code(paths: &MeshPaths, code: Option<&str>) {
    let p = paths.pair_code();
    let r = match code {
        Some(c) => write_atomic(&p, format!("{c}\n").as_bytes(), true),
        None => remove_file_retry(&p),
    };
    if let Err(e) = r {
        log::warn!("mesh: {}: {e}", p.display());
    }
}

/// The Join-Me ticket a headless instance writes to `mesh/join-ticket` (0600)
/// alongside `pair-code`; `None` removes the file.
pub(crate) fn write_join_ticket(paths: &MeshPaths, ticket: Option<&str>) {
    let p = paths.join_ticket();
    let r = match ticket {
        Some(t) => write_atomic(&p, format!("{t}\n").as_bytes(), true),
        None => remove_file_retry(&p),
    };
    if let Err(e) = r {
        log::warn!("mesh: {}: {e}", p.display());
    }
}

/// The code a running instance of `data_dir` shows (`nikgobd pair-code`):
/// `None` when it is in a ring or does not run.
pub fn read_pair_code(data_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(MeshPaths::of(data_dir).pair_code()).ok()?;
    let code = text.trim();
    (code.len() == 6 && code.bytes().all(|b| b.is_ascii_digit())).then(|| code.to_owned())
}

/// The Join-Me ticket (`nkj1…`) a running headless instance of `data_dir`
/// writes (`nikgobd join-ticket`): `None` when paired, stopped, or without a
/// reachable LAN/Tailscale address.
pub fn read_join_ticket(data_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(MeshPaths::of(data_dir).join_ticket()).ok()?;
    let trimmed = text.trim();
    crate::ticket::JoinTicket::decode(trimmed).ok().map(|t| t.encode())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_node_key_is_made_once_and_kept() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::of(dir.path());
        let a = node_key(&paths).unwrap();
        let b = node_key(&paths).unwrap();
        assert_eq!(a.public(), b.public());
        assert_eq!(std::fs::read(paths.node_key()).unwrap().len(), 32);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.node_key()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        std::fs::write(paths.node_key(), b"short").unwrap();
        assert!(node_key(&paths).is_err(), "a broken key is an error, never replaced silently");
    }

    #[test]
    fn the_code_file_is_written_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::of(dir.path());
        assert_eq!(read_pair_code(dir.path()), None);
        write_code(&paths, Some("042917"));
        assert_eq!(read_pair_code(dir.path()).as_deref(), Some("042917"));
        write_code(&paths, None);
        assert_eq!(read_pair_code(dir.path()), None);
        write_code(&paths, None);
    }

    #[test]
    fn ring_key_decode_write_and_remove_verify_public_key_and_mode() {
        let dir = tempfile::tempdir().unwrap();
        let paths = MeshPaths::of(dir.path());
        let rk = SecretKey::from_bytes(&[42u8; 32]);
        let other = SecretKey::from_bytes(&[99u8; 32]);
        let hex_rk = crate::ring::hex(&rk.to_bytes());

        let decoded = decode_ring_key(&hex_rk, &rk.public()).expect("valid ring key");
        assert_eq!(decoded.public(), rk.public());
        assert!(decode_ring_key(&hex_rk, &other.public()).is_none(), "mismatched public key");
        assert!(decode_ring_key(&hex_rk[..62], &rk.public()).is_none(), "short key");
        assert!(decode_ring_key(&format!("{hex_rk}00"), &rk.public()).is_none(), "long key");
        assert!(decode_ring_key("not-hex", &rk.public()).is_none());

        write_ring_key(&paths, &decoded).unwrap();
        assert_eq!(read_key(&paths.ring_key()).unwrap().unwrap().public(), rk.public());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(paths.ring_key()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        remove_ring_key(&paths);
        assert!(!paths.ring_key().exists());
        // Removing an already-absent ring.key is a silent no-op.
        remove_ring_key(&paths);
    }

    #[test]
    fn write_atomic_handles_concurrent_same_process_writes_without_temp_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("mesh").join("secret.bin");
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(4));
        let mut handles = Vec::new();
        for i in 0..4u8 {
            let p = path.clone();
            let b = barrier.clone();
            handles.push(std::thread::spawn(move || {
                b.wait();
                for round in 0..8u8 {
                    let payload = [i.wrapping_add(round); 32];
                    // On Windows concurrent renames to the exact same target can briefly
                    // return PermissionDenied; retry transient target rename contention
                    // while asserting temp-file creation never collides (AlreadyExists).
                    let mut attempts = 0;
                    loop {
                        match write_atomic(&p, &payload, true) {
                            Ok(()) => break,
                            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && attempts < 10 => {
                                attempts += 1;
                                std::thread::yield_now();
                            }
                            Err(e) => panic!("unexpected write_atomic error: {e}"),
                        }
                    }
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        assert_eq!(std::fs::read(&path).unwrap().len(), 32);
        // No leftover temp files in directory.
        let leftover: Vec<_> = std::fs::read_dir(path.parent().unwrap())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftover.is_empty(), "leftover temp files: {leftover:?}");
    }
}
