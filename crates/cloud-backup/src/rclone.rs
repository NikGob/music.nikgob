//! Adapter for an existing rclone configuration. No shell, config file
//! parsing, or provider credentials. Use a private, dedicated remote prefix.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use async_trait::async_trait;
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::Command;

use crate::{
    CancellationToken, CloudConfig, CloudEntry, CloudError, CloudReplicaId, CloudTarget, Master, Progress, Result, UploadProgress,
    VerifiedReplica, cancellable, publish, read_metadata, staging, validate_hash,
};

pub struct Rclone {
    executable: PathBuf,
    remote: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    name: String,
    size: i64,
    is_dir: bool,
    #[serde(default)]
    hashes: std::collections::HashMap<String, String>,
}

impl Item {
    fn size(&self) -> Result<u64> {
        self.size.try_into().map_err(|_| CloudError::Protocol("unknown rclone file size"))
    }
}

fn inventory(data: &[u8]) -> Result<Vec<CloudEntry>> {
    let files: Vec<Item> = serde_json::from_slice(data)?;
    let mut entries = Vec::new();
    for file in files {
        if !file.is_dir
            && let Some(mut entry) = CloudEntry::from_name(&file.name, 0)
        {
            entry.size_bytes = file.size()?;
            entries.push(entry);
        }
    }
    entries.sort_by(|a, b| a.hash.cmp(&b.hash));
    Ok(entries)
}

struct Reporter<'a> {
    progress: &'a Progress<'a>,
    sent: u64,
    total: u64,
}

impl Reporter<'_> {
    fn update(&mut self, n: u64) {
        let n = n.min(self.total);
        if n > self.sent {
            self.sent = n;
            (self.progress)(UploadProgress { bytes_sent: n, total_bytes: self.total });
        }
    }
}

fn parse_log(line: &str, reporter: &mut Option<Reporter<'_>>) -> Option<String> {
    let event: serde_json::Value = serde_json::from_str(line).ok()?;
    if let Some(report) = reporter
        && let Some(n) = event["stats"]["bytes"].as_u64()
    {
        report.update(n);
    }
    if !matches!(event["level"].as_str(), Some("error" | "fatal" | "critical")) {
        return None;
    }
    // Avoid propagating signed URLs or arbitrary provider response bodies.
    let msg = event["msg"].as_str().unwrap_or_default().to_ascii_lowercase();
    let reason = if msg.contains("quota") || msg.contains("insufficient storage") {
        "storage quota exceeded"
    } else if msg.contains("permission") || msg.contains("denied") || msg.contains("auth") {
        "access denied"
    } else if msg.contains("not found") || msg.contains("doesn't exist") {
        "object or configured remote not found"
    } else if msg.contains("timeout") || msg.contains("timed out") {
        "connection timed out"
    } else {
        return None;
    };
    Some(reason.to_owned())
}

impl Rclone {
    /// Resolve once from PATH, ignoring implicit current-directory entries.
    pub fn discover(remote: &str) -> Result<Self> {
        let name = if cfg!(windows) { "rclone.exe" } else { "rclone" };
        let path = std::env::var_os("PATH").ok_or(CloudError::RcloneMissing)?;
        let executable = std::env::split_paths(&path)
            .filter(|p| p.is_absolute())
            .map(|p| p.join(name))
            .find(|p| p.is_file())
            .ok_or(CloudError::RcloneMissing)?;
        Self::new(executable, remote)
    }

    pub fn new(executable: PathBuf, remote: &str) -> Result<Self> {
        let (name, prefix) = remote.split_once(':').ok_or(CloudError::Invalid("expected remote:folder"))?;
        if name.trim().is_empty()
            || name.trim() != name
            || name.starts_with('-')
            || name.contains([',', '/', '\\'])
            || (cfg!(windows) && name.len() == 1 && name.as_bytes()[0].is_ascii_alphabetic())
            || remote.chars().any(char::is_control)
            || prefix.contains([':', '\\'])
            || prefix.split('/').any(|p| matches!(p, "." | ".."))
        {
            return Err(CloudError::Invalid("expected a configured rclone remote"));
        }
        Ok(Self { executable, remote: remote.to_owned() })
    }

    fn key(&self, hash: &str, ext: &str) -> Result<String> {
        validate_hash(hash)?;
        let separator = if self.remote.ends_with([':', '/']) { "" } else { "/" };
        Ok(format!("{}{separator}{hash}.{ext}", self.remote))
    }

    fn command(&self, operation: &str, config: CloudConfig) -> Command {
        let mut cmd = Command::new(&self.executable);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000); // CREATE_NO_WINDOW
        cmd.kill_on_drop(true).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        cmd.arg(operation).args(["--use-json-log", "--stats", "1s", "--stats-log-level", "NOTICE"]);
        if config.upload_kbps > 0 {
            cmd.arg("--bwlimit").arg(format!("{}B", config.bytes_per_second()));
        }
        cmd
    }

    /// Drain both pipes while the child runs, including during large listings.
    /// Dropping this future on cancellation kills the child via kill_on_drop.
    async fn run(
        &self,
        operation: &'static str,
        args: &[&OsStr],
        config: CloudConfig,
        mut reporter: Option<Reporter<'_>>,
    ) -> Result<Vec<u8>> {
        let mut child = self
            .command(operation, config)
            .args(args)
            .spawn()
            .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { CloudError::RcloneMissing } else { CloudError::Io(e) })?;
        let mut stdout = child.stdout.take().expect("piped stdout");
        let mut lines = BufReader::new(child.stderr.take().expect("piped stderr")).lines();
        let mut data = Vec::new();
        let mut error = None;
        let drain = async {
            while let Some(line) = lines.next_line().await? {
                if let Some(message) = parse_log(&line, &mut reporter) {
                    error = Some(message);
                }
            }
            Ok::<_, std::io::Error>(())
        };
        let (status, _, _) = tokio::try_join!(child.wait(), stdout.read_to_end(&mut data), drain)?;
        if !status.success() {
            if matches!(status.code(), Some(3 | 4)) {
                return Err(CloudError::Missing);
            }
            return Err(CloudError::Rclone {
                operation,
                code: status.code(),
                message: error.unwrap_or_else(|| "check rclone configuration and connectivity".into()),
            });
        }
        if let Some(report) = &mut reporter {
            report.update(report.total);
        }
        Ok(data)
    }

    async fn simple(&self, operation: &'static str, args: &[&str]) -> Result<Vec<u8>> {
        let args: Vec<_> = args.iter().map(|s| OsStr::new(*s)).collect();
        self.run(operation, &args, CloudConfig::default(), None).await
    }

    async fn item(&self, key: &str) -> Result<Option<Item>> {
        // Request the backend's supported hashes. Forcing a specific hash
        // here makes some providers error before the download fallback.
        let data = match self.simple("lsjson", &["--stat", "--files-only", "--hash", key]).await {
            Err(CloudError::Missing) => return Ok(None),
            other => other?,
        };
        let item: Option<Item> = serde_json::from_slice(&data)?;
        if let Some(file) = &item
            && (file.is_dir || key.rsplit(['/', ':']).next() != Some(file.name.as_str()))
        {
            return Err(CloudError::Protocol("unexpected rclone stat result"));
        }
        Ok(item)
    }

    async fn check(&self, master: &Master, sha: &str) -> Result<VerifiedReplica> {
        let key = self.key(&master.hash, "flac")?;
        let item = self.item(&key).await?.ok_or(CloudError::Missing)?;
        if item.size()? != master.size_bytes {
            return Err(CloudError::Integrity);
        }
        if let Some(stored) = item.hashes.get("sha256").filter(|s| !s.is_empty()) {
            if !stored.eq_ignore_ascii_case(sha) {
                return Err(CloudError::Integrity);
            }
        } else {
            // WebDAV and many object stores expose no suitable checksum.
            // Hash the remote stream instead of trusting a matching length.
            let output = self.simple("hashsum", &["sha256", "--download", &key]).await?;
            let text = std::str::from_utf8(&output).map_err(|_| CloudError::Protocol("invalid hashsum output"))?;
            let mut fields = text.split_whitespace();
            if !fields.next().is_some_and(|s| s.eq_ignore_ascii_case(sha))
                || fields.next() != Some(item.name.as_str())
                || fields.next().is_some()
            {
                return Err(CloudError::Integrity);
            }
        }
        self.id().receipt(master)
    }

    async fn copy(&self, from: &OsStr, to: &OsStr, config: CloudConfig, reporter: Option<Reporter<'_>>) -> Result<()> {
        self.run("copyto", &[OsStr::new("--ignore-times"), from, to], config, reporter).await?;
        Ok(())
    }
}

#[async_trait]
impl CloudTarget for Rclone {
    fn id(&self) -> CloudReplicaId {
        CloudReplicaId::Rclone
    }

    async fn list(&self, cancel: &CancellationToken) -> Result<Vec<CloudEntry>> {
        cancellable(cancel, async {
            let data = self.simple("lsjson", &["--files-only", &self.remote]).await?;
            inventory(&data)
        })
        .await
    }

    async fn stat(&self, hash: &str, cancel: &CancellationToken) -> Result<Option<CloudEntry>> {
        cancellable(cancel, async {
            let key = self.key(hash, "flac")?;
            self.item(&key).await?.map(|f| Ok(CloudEntry { hash: hash.to_owned(), size_bytes: f.size()? })).transpose()
        })
        .await
    }

    async fn metadata(&self, hash: &str, cancel: &CancellationToken) -> Result<Master> {
        cancellable(cancel, async {
            let key = self.key(hash, "json")?;
            let data = self.simple("cat", &["--count", "32769", &key]).await?;
            if data.len() > 32768 {
                return Err(CloudError::Protocol("oversized sidecar"));
            }
            read_metadata(&data, hash)
        })
        .await
    }

    async fn upload(
        &self,
        root: &Path,
        master: &Master,
        config: CloudConfig,
        progress: &Progress<'_>,
        cancel: &CancellationToken,
    ) -> Result<VerifiedReplica> {
        cancellable(cancel, async {
            let source = master.source(root).await?;
            let json = self.key(&master.hash, "json")?;
            let flac = self.key(&master.hash, "flac")?;
            let sidecar = tempfile::NamedTempFile::new()?.into_temp_path();
            tokio::fs::write(&sidecar, serde_json::to_vec(master)?).await?;
            self.copy(sidecar.as_os_str(), OsStr::new(&json), config, None).await?;
            let report = Reporter { progress, sent: 0, total: master.size_bytes };
            self.copy(source.path.as_os_str(), OsStr::new(&flac), config, Some(report)).await?;
            source.verify_unchanged().await?;
            self.check(master, &source.sha256).await
        })
        .await
    }

    async fn verify(&self, root: &Path, master: &Master, cancel: &CancellationToken) -> Result<VerifiedReplica> {
        cancellable(cancel, async {
            let source = master.source(root).await?;
            self.check(master, &source.sha256).await
        })
        .await
    }

    async fn download(&self, hash: &str, destination: &Path, cancel: &CancellationToken) -> Result<()> {
        cancellable(cancel, async {
            let entry = self.stat(hash, cancel).await?.ok_or(CloudError::Missing)?;
            let key = self.key(hash, "flac")?;
            let tmp = staging(destination)?;
            let path = tokio::fs::canonicalize(&tmp).await?;
            // The destination is already a private staging file. Avoid leaving
            // a second, untracked partial file when rclone is cancelled.
            self.run(
                "copyto",
                &[OsStr::new("--ignore-times"), OsStr::new("--inplace"), OsStr::new(&key), path.as_os_str()],
                CloudConfig::default(),
                None,
            )
            .await?;
            publish(tmp, destination, &entry).await
        })
        .await
    }

    async fn delete(&self, hash: &str, cancel: &CancellationToken) -> Result<()> {
        cancellable(cancel, async {
            for ext in ["flac", "json"] {
                let key = self.key(hash, ext)?;
                match self.simple("deletefile", &[&key]).await {
                    Ok(_) | Err(CloudError::Missing) => (),
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;
    use std::time::Duration;

    #[test]
    fn listing_ignores_folders_sidecars_and_unrelated_files() {
        let hash = "a".repeat(64);
        let files = json!([
            {"Name":format!("{hash}.flac"),"Size":6_000_000_000u64,"IsDir":false},
            {"Name":format!("{hash}.json"),"Size":123,"IsDir":false},
            {"Name":"unrelated.flac","Size":99,"IsDir":false},
            {"Name":format!("{hash}.flac"),"Size":-1,"IsDir":true}
        ]);
        assert_eq!(inventory(&serde_json::to_vec(&files).unwrap()).unwrap(), [CloudEntry { hash, size_bytes: 6_000_000_000 }]);
        assert!(inventory(b"[").is_err());
    }

    #[test]
    fn configured_remote_and_arguments() {
        let target = Rclone::new("rclone".into(), "gdrive:My Masters").unwrap();
        let hash = "b".repeat(64);
        assert_eq!(target.key(&hash, "flac").unwrap(), format!("gdrive:My Masters/{hash}.flac"));
        assert!(target.key("../a", "json").is_err());
        for remote in ["local", "/tmp:abc", "--config:foo", "drive:../escape", ":s3:bucket", "r,token=secret:"] {
            assert!(Rclone::new("rclone".into(), remote).is_err());
        }
        let cmd = target.command("copyto", CloudConfig { upload_kbps: 800, low_bandwidth: false });
        let args: Vec<_> = cmd.as_std().get_args().collect();
        assert_eq!(args[0], OsStr::new("copyto"));
        assert!(args.windows(2).any(|p| p == [OsStr::new("--bwlimit"), OsStr::new("100000B")]));
        let cmd = target.command("deletefile", CloudConfig::default());
        assert!(!cmd.as_std().get_args().any(|a| a == "--bwlimit"));
    }

    #[test]
    fn parses_monotonic_stats_and_sanitizes_errors() {
        let events = Mutex::new(Vec::new());
        let callback = |p: UploadProgress| events.lock().unwrap().push(p.bytes_sent);
        let mut reporter = Some(Reporter { progress: &callback, total: 8, sent: 0 });
        for n in [2, 1, 7, 9] {
            parse_log(&json!({"stats":{"bytes":n}}).to_string(), &mut reporter);
        }
        assert_eq!(*events.lock().unwrap(), [2, 7, 8]);
        assert_eq!(
            parse_log(r#"{"level":"error","msg":"quota exceeded at https://private"}"#, &mut reporter).as_deref(),
            Some("storage quota exceeded")
        );
    }

    #[tokio::test]
    async fn cancellation_prevents_spawn() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let target = Rclone::new("missing-rclone".into(), "disk:masters").unwrap();
        assert!(matches!(target.list(&cancel).await, Err(CloudError::Cancelled)));
    }

    #[cfg(any(unix, windows))]
    #[tokio::test]
    async fn fake_binary_upload_checks_remote_bytes_and_handles_deletes() {
        let dir = tempfile::tempdir().unwrap();
        let data = b"fLaC";
        let hash = blake3::hash(data).to_hex().to_string();
        let sha = {
            use sha2::{Digest, Sha256};
            format!("{:x}", Sha256::digest(data))
        };
        let master = Master { hash: hash.clone(), rel_path: "master.flac".into(), size_bytes: 4 };
        std::fs::write(dir.path().join(&master.rel_path), data).unwrap();
        let item = json!({"Name":format!("{hash}.flac"),"Size":4,"IsDir":false});
        #[cfg(unix)]
        let program = {
            use std::os::unix::fs::PermissionsExt;
            let file = dir.path().join("rclone");
            std::fs::write(
                &file,
                format!(
                    r#"#!/bin/sh
case "$1" in
  copyto) echo '{{"stats":{{"bytes":2}}}}' >&2 ;;
  lsjson) echo '{item}' ;;
  hashsum) echo '{sha}  {hash}.flac' ;;
  deletefile) exit 0 ;;
  *) exit 1 ;;
esac
"#
                ),
            )
            .unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o700)).unwrap();
            file
        };
        #[cfg(windows)]
        let program = {
            let file = dir.path().join("rclone.cmd");
            std::fs::write(
                &file,
                format!(
                    r#"@echo off
if "%~1"=="copyto" 1>&2 echo {{"stats":{{"bytes":2}}}}
if "%~1"=="lsjson" echo {item}
if "%~1"=="hashsum" echo {sha}  {hash}.flac
exit /b 0
"#
                ),
            )
            .unwrap();
            file
        };
        let target = Rclone::new(program, "disk:private").unwrap();
        let cancel = CancellationToken::new();
        let events = Mutex::new(Vec::new());
        let report = |p: UploadProgress| events.lock().unwrap().push(p.bytes_sent);
        tokio::time::timeout(Duration::from_secs(30), async {
            let receipt = target.upload(dir.path(), &master, CloudConfig::default(), &report, &cancel).await.unwrap();
            assert_eq!(receipt.node_id, "cloud:rclone");
            assert_eq!(receipt.file_hash, hash);
            assert_eq!(*events.lock().unwrap(), [2, 4]);
            assert!(matches!(target.check(&master, &"0".repeat(64)).await, Err(CloudError::Integrity)));
            target.delete(&hash, &cancel).await.unwrap();
        })
        .await
        .unwrap();
    }
}
