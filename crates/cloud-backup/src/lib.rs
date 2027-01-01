//! Content-addressed FLAC backups. Only upload and verify produce a receipt
//! suitable for the replica table. Inventory is advisory, even on Drive.
#![forbid(unsafe_code)]

pub mod gdrive;
pub mod planner;
pub mod rclone;

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::fs::File;
use tokio::io::AsyncReadExt;
pub use tokio_util::sync::CancellationToken;

pub type Result<T> = std::result::Result<T, CloudError>;

#[derive(Debug, thiserror::Error)]
pub enum CloudError {
    #[error("backup cancelled")]
    Cancelled,
    #[error("invalid cloud backup input: {0}")]
    Invalid(&'static str),
    #[error("cloud authentication failed: {0}")]
    Auth(&'static str),
    #[error("cloud protocol error: {0}")]
    Protocol(&'static str),
    #[error("missing cloud object")]
    Missing,
    #[error("master size or digest mismatch")]
    Integrity,
    #[error("Drive returned HTTP {0}")]
    Status(reqwest::StatusCode),
    #[error("network request failed: {0}")]
    Http(#[source] reqwest::Error),
    #[error("rclone executable not found")]
    RcloneMissing,
    #[error("rclone {operation} failed (exit {code:?}): {message}")]
    Rclone { operation: &'static str, code: Option<i32>, message: String },
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
}

impl From<reqwest::Error> for CloudError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(error.without_url())
    }
}

/// Non-secret settings shared by both providers. Zero means unlimited.
/// The rate is decimal kilobits per second. Run one transfer per target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CloudConfig {
    pub low_bandwidth: bool,
    pub upload_kbps: u32,
}

impl CloudConfig {
    fn bytes_per_second(self) -> u64 {
        u64::from(self.upload_kbps) * 125
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloudReplicaId {
    GDrive,
    Rclone,
}

impl CloudReplicaId {
    pub const fn node_id(self) -> &'static str {
        match self {
            Self::GDrive => "cloud:gdrive",
            Self::Rclone => "cloud:rclone",
        }
    }

    fn receipt(self, master: &Master) -> Result<VerifiedReplica> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| CloudError::Invalid("system clock before epoch"))?;
        Ok(VerifiedReplica { file_hash: master.hash.clone(), node_id: self.node_id(), verified_at: now.as_millis() as i64 })
    }
}

/// Pass these fields to Library::note_replica, with the Unix millisecond
/// timestamp wrapped in Some. Never reuse a receipt after switching accounts.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct VerifiedReplica {
    pub file_hash: String,
    pub node_id: &'static str,
    pub verified_at: i64,
}

/// Stored as UTF-8 JSON with the object. rel_path is relative to the masters
/// directory, with forward slashes, even on Windows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Master {
    pub hash: String,
    pub rel_path: String,
    pub size_bytes: u64,
}

impl Master {
    fn validate(&self) -> Result<()> {
        validate_hash(&self.hash)?;
        if self.size_bytes == 0
            || self.rel_path.len() > 4096
            || self.rel_path.contains(['\\', ':'])
            || self.rel_path.chars().any(char::is_control)
            || self.rel_path.split('/').any(|s| matches!(s, "" | "." | "..") || s.ends_with([' ', '.']))
        {
            return Err(CloudError::Invalid("invalid master size or relative path"));
        }
        Ok(())
    }

    async fn source(&self, root: &Path) -> Result<Source> {
        let path = self.resolve_path(root).await?;
        let before = tokio::fs::metadata(&path).await?;
        if before.len() != self.size_bytes {
            return Err(CloudError::Integrity);
        }
        let modified = before.modified().ok();
        let sha256 = digest(&path, &self.hash, self.size_bytes).await?;
        let after = tokio::fs::metadata(&path).await?;
        if after.len() != self.size_bytes || after.modified().ok() != modified {
            return Err(CloudError::Integrity);
        }
        Ok(Source { path, sha256, size_bytes: self.size_bytes, modified })
    }

    async fn resolve_path(&self, root: &Path) -> Result<PathBuf> {
        self.validate()?;
        let candidate: PathBuf = self.rel_path.split('/').collect();
        let path = tokio::fs::canonicalize(root.join(candidate)).await?;
        let root = tokio::fs::canonicalize(root).await?;
        if !path.starts_with(&root) || !tokio::fs::metadata(&path).await?.is_file() {
            return Err(CloudError::Invalid("source outside masters directory or not a file"));
        }
        Ok(path)
    }
}

struct Source {
    path: PathBuf,
    sha256: String,
    size_bytes: u64,
    modified: Option<SystemTime>,
}

impl Source {
    /// Confirms the master file was neither resized nor modified while being
    /// streamed directly to the cloud target (no `%TEMP%` staging copy).
    async fn verify_unchanged(&self) -> Result<()> {
        let meta = tokio::fs::metadata(&self.path).await?;
        if meta.len() != self.size_bytes || meta.modified().ok() != self.modified {
            return Err(CloudError::Integrity);
        }
        Ok(())
    }
}

pub fn validate_hash(hash: &str) -> Result<()> {
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')) {
        return Err(CloudError::Invalid("expected a lowercase BLAKE3 hash"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudEntry {
    pub hash: String,
    pub size_bytes: u64,
}

impl CloudEntry {
    fn from_name(name: &str, size_bytes: u64) -> Option<Self> {
        let hash = name.strip_suffix(".flac")?;
        validate_hash(hash).ok()?;
        Some(Self { hash: hash.to_owned(), size_bytes })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UploadProgress {
    pub bytes_sent: u64,
    pub total_bytes: u64,
}

pub type Progress<'a> = dyn Fn(UploadProgress) + Send + Sync + 'a;

/// Serialise mutations to the same target. Use an explicit trusted restore
/// destination. Never join a remote path to the library without validation.
#[async_trait]
pub trait CloudTarget: Send + Sync {
    fn id(&self) -> CloudReplicaId;
    async fn list(&self, cancel: &CancellationToken) -> Result<Vec<CloudEntry>>;
    async fn stat(&self, hash: &str, cancel: &CancellationToken) -> Result<Option<CloudEntry>>;
    async fn metadata(&self, hash: &str, cancel: &CancellationToken) -> Result<Master>;
    /// The callback runs synchronously. Completion of the transfer alone
    /// does not indicate that verification has succeeded.
    async fn upload(
        &self,
        root: &Path,
        master: &Master,
        config: CloudConfig,
        progress: &Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<VerifiedReplica>;
    /// Recheck against the current local bytes before releasing a master.
    async fn verify(&self, root: &Path, master: &Master, cancel: &CancellationToken) -> Result<VerifiedReplica>;
    /// Publishes a verified file without replacing an existing destination.
    async fn download(&self, hash: &str, destination: &Path, cancel: &CancellationToken) -> Result<()>;
    async fn delete(&self, hash: &str, cancel: &CancellationToken) -> Result<()>;
}

async fn cancellable<T>(cancel: &CancellationToken, task: impl Future<Output = Result<T>>) -> Result<T> {
    cancel.run_until_cancelled(task).await.ok_or(CloudError::Cancelled)?
}

async fn digest(path: &Path, hash: &str, size: u64) -> Result<String> {
    let mut file = File::open(path).await?;
    if file.metadata().await?.len() != size {
        return Err(CloudError::Integrity);
    }
    let mut buf = vec![0; 256 * 1024];
    let mut blake = blake3::Hasher::new();
    let mut sha = Sha256::new();
    loop {
        let n = file.read(&mut buf).await?;
        if n == 0 {
            break;
        }
        blake.update(&buf[..n]);
        sha.update(&buf[..n]);
    }
    if blake.count() != size || blake.finalize().to_hex().as_str() != hash {
        return Err(CloudError::Integrity);
    }
    Ok(format!("{:x}", sha.finalize()))
}

fn staging(destination: &Path) -> Result<tempfile::TempPath> {
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    Ok(tempfile::NamedTempFile::new_in(parent)?.into_temp_path())
}

async fn publish(tmp: tempfile::TempPath, destination: &Path, entry: &CloudEntry) -> Result<()> {
    digest(&tmp, &entry.hash, entry.size_bytes).await?;
    tmp.persist_noclobber(destination).map_err(|e| e.error)?;
    Ok(())
}

fn read_metadata(data: &[u8], hash: &str) -> Result<Master> {
    let master: Master = serde_json::from_slice(data)?;
    master.validate()?;
    if master.hash != hash {
        return Err(CloudError::Integrity);
    }
    Ok(master)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn direct_source_detects_concurrent_file_modification() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"fLaC-master-stream-test";
        let hash = blake3::hash(data).to_hex().to_string();
        let master = Master { hash, rel_path: "album/track.flac".into(), size_bytes: data.len() as u64 };
        let path = dir.path().join("album").join("track.flac");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, data).unwrap();

        let source = master.source(dir.path()).await.unwrap();
        assert_eq!(source.path, tokio::fs::canonicalize(&path).await.unwrap());
        source.verify_unchanged().await.unwrap();

        // Resizing or rewriting the file invalidates the direct source.
        std::fs::write(&path, b"mutated").unwrap();
        assert!(matches!(source.verify_unchanged().await, Err(CloudError::Integrity)));
    }
}
