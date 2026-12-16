//! Cloud backup worker for lossless FLAC masters (Google Drive `appDataFolder` + `rclone`).
//!
//! Integrates `nikgob-cloud-backup` into the runtime loop:
//! - Persists credentials and non-secret settings under `[cloud]` in `settings.toml`.
//! - Runs Google Drive Desktop OAuth PKCE in the system browser with loopback callback.
//! - Periodically (and on manual request) plans, verifies, and uploads FLAC masters with
//!   BLAKE3/SHA-256 verification and `Library::note_replica` receipts.
//! - Participates in live `KeepMasters` re-verification alongside mesh owner peers.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nikgob_cloud_backup::gdrive::{DesktopClient, GoogleDrive, SignIn};
use nikgob_cloud_backup::planner::{BackupPlan, Pause, Trigger};
use nikgob_cloud_backup::rclone::Rclone;
use nikgob_cloud_backup::{
    CancellationToken, CloudConfig, CloudError, CloudReplicaId, CloudTarget, Master, UploadProgress,
};
use nikgob_core::settings::{CloudBackupSettings, CloudProvider, Settings};
use nikgob_library::Library;
use nikgob_view::{CloudBackupPhase, CloudBackupView};

use crate::{Later, Worker};

/// Delay after startup so cloud backup never competes with initial UI/playback boot.
const STARTUP_DELAY: Duration = Duration::from_secs(30);
/// Automatic background sync cadence when enabled and online.
const SYNC_INTERVAL: Duration = Duration::from_secs(30 * 60);
/// Backoff after a failed automatic sync before trying again.
const ERROR_BACKOFF: Duration = Duration::from_secs(10 * 60);
/// Minimum interval between progress updates published into `ViewState`.
const PROGRESS_THROTTLE: Duration = Duration::from_millis(200);

/// State held on the worker thread for cloud backup orchestration.
pub(crate) struct CloudBackupKeep {
    started_at: Instant,
    configurable: bool,
    settings: CloudBackupSettings,
    phase: CloudBackupPhase,
    backed_up_count: usize,
    total_masters_count: usize,
    last_sync_unix: Option<i64>,
    available_bytes: Option<u64>,
    last_attempt: Option<Instant>,
    last_failed: bool,
    sign_in_cancel: Option<CancellationToken>,
    sync_cancel: Option<CancellationToken>,
    /// Monotonic generation to ignore stale async callbacks after provider switch/disconnect.
    epoch: u64,
}

impl Default for CloudBackupKeep {
    fn default() -> Self {
        Self {
            started_at: Instant::now(),
            configurable: false,
            settings: CloudBackupSettings::default(),
            phase: CloudBackupPhase::Idle,
            backed_up_count: 0,
            total_masters_count: 0,
            last_sync_unix: None,
            available_bytes: None,
            last_attempt: None,
            last_failed: false,
            sign_in_cancel: None,
            sync_cancel: None,
            epoch: 0,
        }
    }
}

impl CloudBackupKeep {
    pub(crate) fn active_replica_id(&self) -> CloudReplicaId {
        match self.settings.provider {
            CloudProvider::GDrive => CloudReplicaId::GDrive,
            CloudProvider::Rclone => CloudReplicaId::Rclone,
        }
    }

    pub(crate) fn is_provider_configured(&self) -> bool {
        match self.settings.provider {
            CloudProvider::GDrive => {
                self.settings.gdrive_client_id.as_deref().is_some_and(|s| !s.trim().is_empty())
                    && self.settings.gdrive_refresh_token.as_deref().is_some_and(|s| !s.trim().is_empty())
            }
            CloudProvider::Rclone => !self.settings.rclone_remote.trim().is_empty(),
        }
    }

    /// Active cloud provider node ID if enabled AND configured.
    pub(crate) fn active_node_id(&self) -> Option<&'static str> {
        (self.settings.enabled && self.is_provider_configured()).then(|| self.active_replica_id().node_id())
    }

    /// Cloud node IDs that are currently inactive (disabled, disconnected, or not selected)
    /// and therefore must never count toward `KeepMasters` release checks.
    pub(crate) fn inactive_nodes(&self) -> Vec<String> {
        let active = self.active_node_id();
        [CloudReplicaId::GDrive.node_id(), CloudReplicaId::Rclone.node_id()]
            .into_iter()
            .filter(|id| active != Some(*id))
            .map(str::to_owned)
            .collect()
    }

    fn view(&self) -> CloudBackupView {
        CloudBackupView {
            configurable: self.configurable,
            enabled: self.settings.enabled,
            provider: self.settings.provider,
            gdrive_client_id: self.settings.gdrive_client_id.clone().unwrap_or_default(),
            gdrive_has_secret: self.settings.gdrive_client_secret.as_deref().is_some_and(|s| !s.is_empty()),
            gdrive_connected: self.settings.gdrive_refresh_token.as_deref().is_some_and(|s| !s.is_empty()),
            rclone_remote: self.settings.rclone_remote.clone(),
            upload_kbps: self.settings.upload_kbps,
            phase: self.phase.clone(),
            backed_up_count: self.backed_up_count,
            total_masters_count: self.total_masters_count,
            last_sync_unix: self.last_sync_unix,
            available_bytes: self.available_bytes,
        }
    }

    fn due_for_auto_sync(&self, now: Instant) -> bool {
        if !self.settings.enabled
            || !self.is_provider_configured()
            || self.sync_cancel.is_some()
            || self.sign_in_cancel.is_some()
        {
            return false;
        }
        match self.last_attempt {
            None => now.saturating_duration_since(self.started_at) >= STARTUP_DELAY,
            Some(prev) => {
                let wait = if self.last_failed { ERROR_BACKOFF } else { SYNC_INTERVAL };
                now.saturating_duration_since(prev) >= wait
            }
        }
    }
}

/// Active backend target constructed from saved `[cloud]` settings.
pub(crate) enum LiveTarget {
    GDrive(Arc<GoogleDrive>),
    Rclone(Arc<Rclone>),
}

impl LiveTarget {
    fn from_settings(s: &CloudBackupSettings) -> Result<Self, CloudError> {
        match s.provider {
            CloudProvider::GDrive => {
                let client_id = s.gdrive_client_id.clone().unwrap_or_default().trim().to_owned();
                let refresh = s.gdrive_refresh_token.clone().unwrap_or_default();
                let client = DesktopClient {
                    client_id,
                    client_secret: s.gdrive_client_secret.clone().filter(|v| !v.trim().is_empty()),
                };
                Ok(Self::GDrive(Arc::new(GoogleDrive::new(client, refresh)?)))
            }
            CloudProvider::Rclone => Ok(Self::Rclone(Arc::new(Rclone::discover(s.rclone_remote.trim())?))),
        }
    }

    fn as_target(&self) -> &dyn CloudTarget {
        match self {
            Self::GDrive(g) => g.as_ref(),
            Self::Rclone(r) => r.as_ref(),
        }
    }

    async fn available_bytes(&self, cancel: &CancellationToken) -> Option<u64> {
        match self {
            Self::GDrive(g) => g.available_bytes(cancel).await.ok().flatten(),
            Self::Rclone(_) => None,
        }
    }

    async fn rotated_refresh_token(&self) -> Option<String> {
        match self {
            Self::GDrive(g) => Some(g.refresh_token().await),
            Self::Rclone(_) => None,
        }
    }
}

/// Collects all local on-disk FLAC masters under `masters_dir` with safe forward-slash relative paths.
pub(crate) fn collect_local_flac_masters(lib: &Library, masters_dir: &Path) -> Vec<Master> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut after = String::new();
    loop {
        let page = match lib.masters_after(&after, 200) {
            Ok(p) if !p.is_empty() => p,
            _ => break,
        };
        for mf in page {
            after = mf.item.hash.clone();
            if !mf.item.codec.eq_ignore_ascii_case("flac") || !seen.insert(mf.item.hash.clone()) {
                continue;
            }
            let mut candidates: Vec<PathBuf> = mf.paths.into_iter().map(PathBuf::from).collect();
            if mf.flat {
                candidates.extend(nikgob_import::master_files::flat_master(masters_dir, &mf.item.hash));
            }
            let Some(path) = candidates
                .into_iter()
                .find(|p| nikgob_import::fsutil::plain_file_inside(p, masters_dir))
            else {
                continue;
            };
            let Ok(meta) = std::fs::metadata(&path) else { continue };
            if !meta.is_file() || meta.len() == 0 {
                continue;
            }
            let Ok(rel) = path.strip_prefix(masters_dir) else { continue };
            let rel_path = rel
                .components()
                .filter_map(|c| c.as_os_str().to_str())
                .collect::<Vec<_>>()
                .join("/");
            if rel_path.is_empty() {
                continue;
            }
            out.push(Master {
                hash: mf.item.hash,
                rel_path,
                size_bytes: meta.len(),
            });
        }
    }
    out
}

/// Counts total distinct FLAC masters and how many are currently verified on `node_id`.
fn count_master_coverage(lib: &Library, node_id: &str) -> (usize, usize) {
    let confirmed = lib.node_replica_hashes(node_id).unwrap_or_default();
    let mut total = 0usize;
    let mut covered = 0usize;
    let mut after = String::new();
    loop {
        let page = match lib.masters_after(&after, 200) {
            Ok(p) if !p.is_empty() => p,
            _ => break,
        };
        for mf in page {
            after = mf.item.hash.clone();
            if !mf.item.codec.eq_ignore_ascii_case("flac") {
                continue;
            }
            total += 1;
            if confirmed.contains(&mf.item.hash) {
                covered += 1;
            }
        }
    }
    (covered, total)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(0))
}

fn format_cloud_error(err: &CloudError) -> String {
    match err {
        CloudError::Cancelled => "Cancelled".to_owned(),
        CloudError::RcloneMissing => "rclone not found in PATH".to_owned(),
        other => other.to_string(),
    }
}

struct SyncSummary {
    phase: CloudBackupPhase,
    available_bytes: Option<u64>,
    rotated_refresh: Option<String>,
    changed_replicas: bool,
    failed: bool,
}

impl Worker {
    pub(crate) fn cloud_backup_load(&mut self) {
        self.cloud.configurable = self.settings_path.is_some();
        if let Some(path) = self.settings_path.clone() {
            match Settings::load(&path) {
                Ok(s) => self.cloud.settings = s.cloud,
                Err(e) => log::warn!("cloud-backup: failed to load settings.toml: {e}"),
            }
        }
        self.cloud_refresh_counts();
        self.cloud_publish();
        self.replica_follow();
    }

    pub(crate) fn cloud_inactive_nodes(&self) -> Vec<String> {
        self.cloud.inactive_nodes()
    }

    pub(crate) fn cloud_active_node(&self) -> Option<&'static str> {
        self.cloud.active_node_id()
    }

    fn cloud_refresh_counts(&mut self) {
        let node = self.cloud.active_replica_id().node_id();
        let (covered, total) = count_master_coverage(&self.lib, node);
        self.cloud.backed_up_count = covered;
        self.cloud.total_masters_count = total;
    }

    fn cloud_publish(&mut self) {
        let view = self.cloud.view();
        self.publish(move |s| {
            s.cloud_backup = view;
        });
    }

    fn cloud_save(&mut self, edit: impl FnOnce(&mut CloudBackupSettings)) -> bool {
        let Some(path) = self.settings_path.clone() else {
            return false;
        };
        let mut settings = match Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::warn!("cloud-backup: failed to read settings.toml: {e}");
                return false;
            }
        };
        edit(&mut settings.cloud);
        if let Err(e) = settings.save(&path) {
            log::warn!("cloud-backup: failed to save settings.toml: {e}");
            return false;
        }
        self.cloud.settings = settings.cloud;
        true
    }

    fn cloud_cancel_all(&mut self) {
        if let Some(tok) = self.cloud.sign_in_cancel.take() {
            tok.cancel();
        }
        if let Some(tok) = self.cloud.sync_cancel.take() {
            tok.cancel();
        }
        self.cloud.epoch = self.cloud.epoch.wrapping_add(1);
    }

    fn cloud_masters_dir(&self) -> PathBuf {
        if let Some(svc) = &self.import {
            return svc.config().masters_dir();
        }
        let prefs = self.state.read().prefs.clone();
        if !prefs.masters_dir.as_os_str().is_empty() {
            prefs.masters_dir
        } else {
            prefs.library_dir.join(".musiclib").join("masters")
        }
    }

    pub(crate) fn cloud_set_enabled(&mut self, on: bool) {
        if !self.cloud_save(|c| c.enabled = on) {
            return;
        }
        if !on {
            if let Some(tok) = self.cloud.sync_cancel.take() {
                tok.cancel();
            }
            self.cloud.phase = CloudBackupPhase::Idle;
        } else {
            self.cloud.last_attempt = None;
        }
        self.cloud_refresh_counts();
        self.cloud_publish();
        self.replica_follow();
    }

    pub(crate) fn cloud_set_provider(&mut self, provider: CloudProvider) {
        if self.cloud.settings.provider == provider {
            return;
        }
        self.cloud_cancel_all();
        if !self.cloud_save(|c| c.provider = provider) {
            return;
        }
        self.cloud.phase = CloudBackupPhase::Idle;
        self.cloud.available_bytes = None;
        self.cloud.last_attempt = None;
        self.cloud_refresh_counts();
        self.cloud_publish();
        self.replica_follow();
    }

    pub(crate) fn cloud_set_upload_limit(&mut self, kbps: u32) {
        if !self.cloud_save(|c| c.upload_kbps = kbps) {
            return;
        }
        self.cloud_publish();
    }

    pub(crate) fn cloud_set_rclone_remote(&mut self, remote: String) {
        let trimmed = remote.trim().to_owned();
        if trimmed == self.cloud.settings.rclone_remote {
            return;
        }
        if !trimmed.is_empty()
            && let Err(e) = Rclone::new(PathBuf::from("rclone"), &trimmed)
        {
            self.cloud.phase = CloudBackupPhase::Error(format_cloud_error(&e));
            self.cloud_publish();
            return;
        }
        self.cloud_cancel_all();
        let _ = self.lib.clear_node_replicas(CloudReplicaId::Rclone.node_id());
        if !self.cloud_save(|c| c.rclone_remote = trimmed) {
            return;
        }
        self.cloud.phase = CloudBackupPhase::Idle;
        self.cloud.last_attempt = None;
        self.cloud_refresh_counts();
        self.cloud_publish();
        self.replica_follow();
    }

    pub(crate) fn cloud_gdrive_sign_in(&mut self, client_id: String, client_secret: Option<String>) {
        let client_id = client_id.trim().to_owned();
        if client_id.is_empty() {
            self.cloud.phase = CloudBackupPhase::Error("Missing Google OAuth Client ID".to_owned());
            self.cloud_publish();
            return;
        }
        if self.effective_offline() {
            self.cloud.phase = CloudBackupPhase::Error("Offline mode is active".to_owned());
            self.cloud_publish();
            return;
        }
        let secret_to_use = match client_secret {
            Some(ref s) if s.trim().is_empty() => None,
            Some(s) => Some(s.trim().to_owned()),
            None => self.cloud.settings.gdrive_client_secret.clone(),
        };
        self.cloud_cancel_all();
        if !self.cloud_save(|c| {
            c.provider = CloudProvider::GDrive;
            c.gdrive_client_id = Some(client_id.clone());
            c.gdrive_client_secret = secret_to_use.clone();
        }) {
            return;
        }

        let cancel = CancellationToken::new();
        self.cloud.sign_in_cancel = Some(cancel.clone());
        self.cloud.phase = CloudBackupPhase::SigningIn;
        self.cloud_publish();

        let epoch = self.cloud.epoch;
        let later = self.later_tx.clone();
        let client = DesktopClient { client_id, client_secret: secret_to_use };
        self.streaming.rt.spawn(async move {
            let result = async {
                let sign_in = SignIn::begin(client).await?;
                let auth_url = sign_in.authorization_url().to_string();
                crate::scrobble::open_browser_url(&auth_url);
                let drive = sign_in.finish(&cancel).await?;
                let refresh = drive.refresh_token().await;
                let avail = drive.available_bytes(&cancel).await.ok().flatten();
                Ok::<_, CloudError>((refresh, avail))
            }
            .await;

            let _ = later.send(Later::new("cloud gdrive sign-in", move |w| {
                if w.cloud.epoch != epoch {
                    return;
                }
                w.cloud.sign_in_cancel = None;
                match result {
                    Ok((refresh, avail)) => {
                        let _ = w.lib.clear_node_replicas(CloudReplicaId::GDrive.node_id());
                        w.cloud_save(|c| {
                            c.gdrive_refresh_token = Some(refresh);
                            c.enabled = true;
                        });
                        w.cloud.phase = CloudBackupPhase::Idle;
                        w.cloud.available_bytes = avail;
                        w.cloud.last_attempt = None;
                        w.cloud_refresh_counts();
                        w.cloud_publish();
                        w.replica_follow();
                        w.cloud_start_sync(Trigger::Manual);
                    }
                    Err(CloudError::Cancelled) => {
                        w.cloud.phase = CloudBackupPhase::Idle;
                        w.cloud_publish();
                    }
                    Err(e) => {
                        w.cloud.phase = CloudBackupPhase::Error(format_cloud_error(&e));
                        w.cloud_publish();
                    }
                }
            }));
        });
    }

    pub(crate) fn cloud_gdrive_cancel_sign_in(&mut self) {
        if let Some(tok) = self.cloud.sign_in_cancel.take() {
            tok.cancel();
        }
        self.cloud.epoch = self.cloud.epoch.wrapping_add(1);
        if matches!(self.cloud.phase, CloudBackupPhase::SigningIn) {
            self.cloud.phase = CloudBackupPhase::Idle;
            self.cloud_publish();
        }
    }

    pub(crate) fn cloud_gdrive_disconnect(&mut self) {
        self.cloud_cancel_all();
        let _ = self.lib.clear_node_replicas(CloudReplicaId::GDrive.node_id());
        self.cloud_save(|c| {
            c.gdrive_refresh_token = None;
        });
        self.cloud.phase = CloudBackupPhase::Idle;
        self.cloud.available_bytes = None;
        self.cloud.last_sync_unix = None;
        self.cloud_refresh_counts();
        self.cloud_publish();
        self.replica_follow();
    }

    pub(crate) fn cloud_backup_cancel(&mut self) {
        if let Some(tok) = self.cloud.sync_cancel.take() {
            tok.cancel();
        }
        self.cloud.epoch = self.cloud.epoch.wrapping_add(1);
        if self.cloud.view().is_busy() {
            self.cloud.phase = CloudBackupPhase::Idle;
            self.cloud_publish();
        }
    }

    pub(crate) fn cloud_backup_sync_now(&mut self) {
        self.cloud_start_sync(Trigger::Manual);
    }

    pub(crate) fn cloud_backup_tick(&mut self) {
        let now = Instant::now();
        if !self.cloud.due_for_auto_sync(now) {
            return;
        }
        if !self.background_ready() {
            return;
        }
        self.cloud_start_sync(Trigger::Automatic);
    }

    fn cloud_start_sync(&mut self, trigger: Trigger) {
        if self.cloud.sync_cancel.is_some() || self.cloud.sign_in_cancel.is_some() {
            return;
        }
        if self.effective_offline() {
            if trigger == Trigger::Manual {
                self.cloud.phase = CloudBackupPhase::Error("Offline mode is active".to_owned());
                self.cloud_publish();
            }
            return;
        }
        if !self.cloud.is_provider_configured() {
            return;
        }
        let target = match LiveTarget::from_settings(&self.cloud.settings) {
            Ok(t) => t,
            Err(e) => {
                self.cloud.last_attempt = Some(Instant::now());
                self.cloud.last_failed = true;
                self.cloud.phase = CloudBackupPhase::Error(format_cloud_error(&e));
                self.cloud_publish();
                return;
            }
        };

        let cancel = CancellationToken::new();
        self.cloud.sync_cancel = Some(cancel.clone());
        self.cloud.last_attempt = Some(Instant::now());
        self.cloud.phase = CloudBackupPhase::Scanning;
        self.cloud_publish();

        let epoch = self.cloud.epoch;
        let lib = self.lib.clone();
        let masters_dir = self.cloud_masters_dir();
        let low_bandwidth = self.state.read().prefs.is_low_bandwidth();
        let config = CloudConfig {
            low_bandwidth,
            upload_kbps: self.cloud.settings.upload_kbps,
        };
        let later = self.later_tx.clone();

        self.streaming.rt.spawn(async move {
            let summary = run_sync_job(target, lib, masters_dir, config, trigger, cancel, later.clone(), epoch).await;
            let _ = later.send(Later::new("cloud backup finish", move |w| {
                if w.cloud.epoch != epoch {
                    return;
                }
                w.cloud.sync_cancel = None;
                w.cloud.last_failed = summary.failed;
                if summary.available_bytes.is_some() {
                    w.cloud.available_bytes = summary.available_bytes;
                }
                if let Some(rotated) = summary.rotated_refresh
                    && w.cloud.settings.gdrive_refresh_token.as_deref() != Some(rotated.as_str())
                {
                    w.cloud_save(|c| c.gdrive_refresh_token = Some(rotated));
                }
                if !summary.failed {
                    w.cloud.last_sync_unix = Some(unix_now());
                }
                w.cloud.phase = summary.phase;
                w.cloud_refresh_counts();
                w.cloud_publish();
                if summary.changed_replicas {
                    w.replica_soon();
                }
            }));
        });
    }

    pub(crate) fn cloud_backup_restore(&mut self, hash: String) {
        if self.effective_offline() || !self.cloud.is_provider_configured() {
            return;
        }
        let target = match LiveTarget::from_settings(&self.cloud.settings) {
            Ok(t) => t,
            Err(e) => {
                self.toast_err(format_cloud_error(&e), None);
                return;
            }
        };
        let masters_dir = self.cloud_masters_dir();
        let cancel = CancellationToken::new();
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let res = async {
                let t = target.as_target();
                let dest = match t.metadata(&hash, &cancel).await {
                    Ok(meta) => {
                        let rel: PathBuf = meta.rel_path.split('/').collect();
                        masters_dir.join(rel)
                    }
                    Err(_) => masters_dir.join(format!("{hash}.flac")),
                };
                if let Some(parent) = dest.parent() {
                    tokio::fs::create_dir_all(parent).await?;
                }
                t.download(&hash, &dest, &cancel).await?;
                Ok::<_, CloudError>(dest)
            }
            .await;
            let _ = later.send(Later::new("cloud backup restore", move |w| match res {
                Ok(_) => {
                    w.storage_changed();
                    w.toast_info("FLAC master restored from cloud", None);
                }
                Err(e) => {
                    w.toast_err(format_cloud_error(&e), None);
                }
            }));
        });
    }

    /// Re-verifies `hashes` directly against the active cloud provider for `KeepMasters`.
    /// Calls `done(verified_hashes, failure_reason)` on the worker thread when finished.
    pub(crate) fn cloud_verify_for_release(
        &mut self,
        hashes: Vec<String>,
        done: impl FnOnce(&mut Worker, HashSet<String>, Option<String>) + Send + 'static,
    ) {
        let Some(node_id) = self.cloud.active_node_id() else {
            done(self, HashSet::new(), None);
            return;
        };
        if self.effective_offline() {
            done(self, HashSet::new(), Some("offline".to_owned()));
            return;
        }
        let target = match LiveTarget::from_settings(&self.cloud.settings) {
            Ok(t) => t,
            Err(e) => {
                done(self, HashSet::new(), Some(format_cloud_error(&e)));
                return;
            }
        };
        let lib = self.lib.clone();
        let masters_dir = self.cloud_masters_dir();
        let later = self.later_tx.clone();
        let cancel = CancellationToken::new();

        self.streaming.rt.spawn(async move {
            let local = tokio::task::spawn_blocking({
                let lib = lib.clone();
                let dir = masters_dir.clone();
                move || collect_local_flac_masters(&lib, &dir)
            })
            .await
            .unwrap_or_default();
            let by_hash: HashMap<String, Master> = local.into_iter().map(|m| (m.hash.clone(), m)).collect();
            let t = target.as_target();
            let mut verified = HashSet::new();
            let mut failure: Option<String> = None;

            for hash in hashes {
                let Some(master) = by_hash.get(&hash) else {
                    continue;
                };
                match t.verify(&masters_dir, master, &cancel).await {
                    Ok(receipt) => {
                        let _ = lib.note_replica(&receipt.file_hash, receipt.node_id, Some(receipt.verified_at));
                        verified.insert(hash);
                    }
                    Err(CloudError::Missing | CloudError::Integrity) => {
                        let _ = lib.note_replica(&hash, node_id, None);
                    }
                    Err(e) => {
                        if failure.is_none() {
                            failure = Some(format_cloud_error(&e));
                        }
                    }
                }
            }
            let rotated = target.rotated_refresh_token().await;
            let _ = later.send(Later::new("cloud verify for release", move |w| {
                if let Some(rot) = rotated
                    && w.cloud.settings.gdrive_refresh_token.as_deref() != Some(rot.as_str())
                {
                    w.cloud_save(|c| c.gdrive_refresh_token = Some(rot));
                }
                w.cloud_refresh_counts();
                w.cloud_publish();
                done(w, verified, failure);
            }));
        });
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_sync_job(
    target: LiveTarget,
    lib: Library,
    masters_dir: PathBuf,
    config: CloudConfig,
    trigger: Trigger,
    cancel: CancellationToken,
    later: crossbeam_channel::Sender<Later>,
    epoch: u64,
) -> SyncSummary {
    let t = target.as_target();
    let node_id = t.id().node_id();
    let local = tokio::task::spawn_blocking({
        let lib = lib.clone();
        let dir = masters_dir.clone();
        move || collect_local_flac_masters(&lib, &dir)
    })
    .await
    .unwrap_or_default();

    let confirmed = lib.node_replica_hashes(node_id).unwrap_or_default();
    let inventory = match t.list(&cancel).await {
        Ok(list) => list,
        Err(CloudError::Cancelled) => {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes: None,
                rotated_refresh: target.rotated_refresh_token().await,
                changed_replicas: false,
                failed: false,
            };
        }
        Err(e) => {
            return SyncSummary {
                phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                available_bytes: None,
                rotated_refresh: target.rotated_refresh_token().await,
                changed_replicas: false,
                failed: true,
            };
        }
    };

    let available_bytes = target.available_bytes(&cancel).await;
    let plan = match BackupPlan::new(&local, &confirmed, Some(&inventory), available_bytes, config, trigger) {
        Ok(p) => p,
        Err(e) => {
            return SyncSummary {
                phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                available_bytes,
                rotated_refresh: target.rotated_refresh_token().await,
                changed_replicas: false,
                failed: true,
            };
        }
    };

    let mut changed_replicas = false;
    for stale in &plan.invalidate {
        if lib.note_replica(stale, node_id, None).is_ok() {
            changed_replicas = true;
        }
    }

    let mut to_upload = plan.upload.clone();
    // Verify size-matched remote entries that lack a local confirmation receipt.
    for candidate in &plan.verify {
        if cancel.is_cancelled() {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes,
                rotated_refresh: target.rotated_refresh_token().await,
                changed_replicas,
                failed: false,
            };
        }
        match t.verify(&masters_dir, candidate, &cancel).await {
            Ok(receipt) => {
                if lib.note_replica(&receipt.file_hash, receipt.node_id, Some(receipt.verified_at)).is_ok() {
                    changed_replicas = true;
                }
            }
            Err(CloudError::Cancelled) => {
                return SyncSummary {
                    phase: CloudBackupPhase::Idle,
                    available_bytes,
                    rotated_refresh: target.rotated_refresh_token().await,
                    changed_replicas,
                    failed: false,
                };
            }
            Err(CloudError::Missing | CloudError::Integrity) => {
                to_upload.push(candidate.clone());
            }
            Err(e) => {
                return SyncSummary {
                    phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                    available_bytes,
                    rotated_refresh: target.rotated_refresh_token().await,
                    changed_replicas,
                    failed: true,
                };
            }
        }
    }

    if let Some(pause) = plan.pause {
        let pending = to_upload.len();
        let pending_bytes: u64 = to_upload.iter().map(|m| m.size_bytes).sum();
        let phase = match pause {
            Pause::Metered => CloudBackupPhase::PausedMetered { pending, pending_bytes },
            Pause::Quota { available_bytes } => CloudBackupPhase::PausedQuota {
                pending,
                pending_bytes,
                available_bytes,
            },
        };
        return SyncSummary {
            phase,
            available_bytes,
            rotated_refresh: target.rotated_refresh_token().await,
            changed_replicas,
            failed: false,
        };
    }

    let total = to_upload.len();
    for (idx, master) in to_upload.iter().enumerate() {
        if cancel.is_cancelled() {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes,
                rotated_refresh: target.rotated_refresh_token().await,
                changed_replicas,
                failed: false,
            };
        }
        let last_emit = parking_lot::Mutex::new(Instant::now() - PROGRESS_THROTTLE);
        let later_p = later.clone();
        let progress = move |p: UploadProgress| {
            let mut guard = last_emit.lock();
            if guard.elapsed() < PROGRESS_THROTTLE && p.bytes_sent < p.total_bytes {
                return;
            }
            *guard = Instant::now();
            let _ = later_p.send(Later::new("cloud backup progress", move |w| {
                if w.cloud.epoch != epoch {
                    return;
                }
                w.cloud.phase = CloudBackupPhase::Syncing {
                    done: idx,
                    total,
                    current_bytes: p.bytes_sent,
                    current_total: p.total_bytes,
                };
                w.cloud_publish();
            }));
        };
        progress(UploadProgress { bytes_sent: 0, total_bytes: master.size_bytes });

        match t.upload(&masters_dir, master, config, &progress, &cancel).await {
            Ok(receipt) => {
                if lib.note_replica(&receipt.file_hash, receipt.node_id, Some(receipt.verified_at)).is_ok() {
                    changed_replicas = true;
                }
                let done_after = idx + 1;
                let _ = later.send(Later::new("cloud backup file done", move |w| {
                    if w.cloud.epoch != epoch {
                        return;
                    }
                    w.cloud_refresh_counts();
                    w.cloud.phase = CloudBackupPhase::Syncing {
                        done: done_after,
                        total,
                        current_bytes: 0,
                        current_total: 0,
                    };
                    w.cloud_publish();
                }));
            }
            Err(CloudError::Cancelled) => {
                return SyncSummary {
                    phase: CloudBackupPhase::Idle,
                    available_bytes,
                    rotated_refresh: target.rotated_refresh_token().await,
                    changed_replicas,
                    failed: false,
                };
            }
            Err(e) => {
                return SyncSummary {
                    phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                    available_bytes,
                    rotated_refresh: target.rotated_refresh_token().await,
                    changed_replicas,
                    failed: true,
                };
            }
        }
    }

    SyncSummary {
        phase: CloudBackupPhase::Idle,
        available_bytes,
        rotated_refresh: target.rotated_refresh_token().await,
        changed_replicas,
        failed: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_nodes_gate_disabled_and_unconfigured_providers() {
        let mut keep = CloudBackupKeep::default();
        // Disabled by default -> both cloud targets inactive.
        assert_eq!(keep.inactive_nodes(), vec!["cloud:gdrive", "cloud:rclone"]);

        // Enabled Google Drive without refresh token -> still inactive.
        keep.settings.enabled = true;
        keep.settings.provider = CloudProvider::GDrive;
        keep.settings.gdrive_client_id = Some("cid".into());
        assert_eq!(keep.inactive_nodes(), vec!["cloud:gdrive", "cloud:rclone"]);

        // Connected Google Drive -> only rclone is inactive.
        keep.settings.gdrive_refresh_token = Some("rtok".into());
        assert_eq!(keep.active_node_id(), Some("cloud:gdrive"));
        assert_eq!(keep.inactive_nodes(), vec!["cloud:rclone"]);

        // Switch to rclone with configured remote -> only gdrive is inactive.
        keep.settings.provider = CloudProvider::Rclone;
        keep.settings.rclone_remote = "gdrive:music-masters".into();
        assert_eq!(keep.active_node_id(), Some("cloud:rclone"));
        assert_eq!(keep.inactive_nodes(), vec!["cloud:gdrive"]);

        // Disable -> both inactive again.
        keep.settings.enabled = false;
        assert_eq!(keep.active_node_id(), None);
        assert_eq!(keep.inactive_nodes(), vec!["cloud:gdrive", "cloud:rclone"]);
    }

    #[test]
    fn collect_local_flac_masters_uses_forward_slash_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        let masters_dir = dir.path().join("masters");
        let album_dir = masters_dir.join("Artist").join("Album");
        std::fs::create_dir_all(&album_dir).unwrap();
        let flac_path = album_dir.join("01 - Song.flac");
        std::fs::write(&flac_path, b"fake flac payload").unwrap();

        let lib = Library::open_in_memory().unwrap();
        let hash = "a".repeat(64);
        let artist = lib.upsert_artist(&nikgob_core::model::Artist::new("Artist")).unwrap();
        let credit = nikgob_core::model::ArtistCredit::single(artist.name.clone(), Some(artist.id));
        let tr = lib.upsert_track(&nikgob_core::model::Track::new("Song", credit)).unwrap();
        lib.put_master(&nikgob_core::model::Master {
            track_id: tr.id,
            codec: nikgob_core::model::Codec::Flac,
            file_hash: hash.clone(),
            size_bytes: 17,
            origin: None,
            file_path: Some(flac_path.to_string_lossy().into_owned()),
            replicas: Vec::new(),
        })
        .unwrap();

        let found = collect_local_flac_masters(&lib, &masters_dir);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].hash, hash);
        assert_eq!(found[0].rel_path, "Artist/Album/01 - Song.flac");
        assert_eq!(found[0].size_bytes, 17);
    }
}
