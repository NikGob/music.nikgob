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
use std::sync::atomic::{AtomicU64, Ordering};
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
    /// In-flight `KeepMasters` release verification tokens cancelled by `cloud_cancel_all`.
    verify_cancels: HashMap<u64, CancellationToken>,
    next_verify_id: u64,
    /// Monotonic generation shared with background tasks to reject stale callbacks,
    /// receipt writes, and token rotations after switch/disconnect/disable/cancel.
    epoch: Arc<AtomicU64>,
    /// Monotonic target-identity generation bumped on provider/remote switch,
    /// sign-in, disconnect, or disable (NOT on routine OAuth token rotation).
    target_epoch: u64,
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
            verify_cancels: HashMap::new(),
            next_verify_id: 0,
            epoch: Arc::new(AtomicU64::new(0)),
            target_epoch: 0,
        }
    }
}

impl CloudBackupKeep {
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    fn epoch_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.epoch)
    }

    fn bump_epoch(&self) -> u64 {
        self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    fn bump_target_epoch(&mut self) {
        self.target_epoch = self.target_epoch.wrapping_add(1);
    }

    fn register_verify_cancel(&mut self) -> (u64, CancellationToken) {
        self.next_verify_id = self.next_verify_id.wrapping_add(1);
        let id = self.next_verify_id;
        let tok = CancellationToken::new();
        self.verify_cancels.insert(id, tok.clone());
        (id, tok)
    }

    fn cancel_verify_all(&mut self) {
        for (_, tok) in self.verify_cancels.drain() {
            tok.cancel();
        }
    }

    fn cancel_all(&mut self) {
        if let Some(tok) = self.sign_in_cancel.take() {
            tok.cancel();
        }
        if let Some(tok) = self.sync_cancel.take() {
            tok.cancel();
        }
        self.cancel_verify_all();
        self.bump_epoch();
    }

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

    /// Concrete active cloud target identity for `KeepMasters` watches:
    /// binds to the actual configured remote/client plus `target_epoch`,
    /// ensuring remote switches, disconnects, sign-ins, and disables always
    /// invalidate in-flight verifications and moves without firing on routine
    /// OAuth refresh-token rotations for the same signed-in account.
    pub(crate) fn active_target_identity(&self) -> Option<String> {
        if !self.settings.enabled || !self.is_provider_configured() {
            return None;
        }
        match self.settings.provider {
            CloudProvider::Rclone => Some(format!(
                "{}:{}@{}",
                CloudReplicaId::Rclone.node_id(),
                self.settings.rclone_remote.trim(),
                self.target_epoch
            )),
            CloudProvider::GDrive => Some(format!(
                "{}:{}@{}",
                CloudReplicaId::GDrive.node_id(),
                self.settings.gdrive_client_id.as_deref().unwrap_or_default().trim(),
                self.target_epoch
            )),
        }
    }

    /// Returns a rotated Google Drive refresh token to persist ONLY if `epoch`
    /// still matches, Google Drive is still selected and connected, and the
    /// token actually changed.
    fn rotated_refresh_to_save(&self, epoch: u64, rotated: Option<String>) -> Option<String> {
        if self.epoch() != epoch
            || self.settings.provider != CloudProvider::GDrive
            || self.settings.gdrive_refresh_token.is_none()
        {
            return None;
        }
        rotated.filter(|rot| self.settings.gdrive_refresh_token.as_deref() != Some(rot.as_str()))
    }

    /// Applies a completed `cloud_verify_for_release` callback on the worker
    /// thread. Returns `None` when the callback belongs to a stale epoch or
    /// target (writing zero receipts and zero refresh tokens); otherwise writes
    /// verified/invalidated receipts into `lib` and returns `Some(rotated_token)`.
    #[allow(clippy::too_many_arguments)]
    fn apply_verify_completion(
        &mut self,
        verify_id: u64,
        epoch: u64,
        target_identity: &str,
        node_id: &'static str,
        receipts: &[(String, Option<i64>)],
        rotated: Option<String>,
        lib: &Library,
    ) -> Option<Option<String>> {
        self.verify_cancels.remove(&verify_id);
        if self.epoch() != epoch || self.active_target_identity().as_deref() != Some(target_identity) {
            return None;
        }
        for (hash, verified_at) in receipts {
            let _ = lib.note_replica(hash, node_id, *verified_at);
        }
        let rot = self.rotated_refresh_to_save(epoch, rotated);
        Some(rot)
    }

    /// Applies a completed `cloud_start_sync` callback on the worker thread.
    /// Returns `None` if `epoch` is stale (leaving any newer sync's cancel
    /// handle and phase untouched); otherwise updates state and returns
    /// `Some(rotated_token_to_save)`.
    fn apply_sync_completion(&mut self, epoch: u64, summary: &SyncSummary) -> Option<Option<String>> {
        if self.epoch() != epoch {
            return None;
        }
        self.sync_cancel = None;
        self.last_failed = summary.failed;
        if summary.available_bytes.is_some() {
            self.available_bytes = summary.available_bytes;
        }
        let rot = self.rotated_refresh_to_save(epoch, summary.rotated_refresh.clone());
        if !summary.failed {
            self.last_sync_unix = Some(unix_now());
        }
        self.phase = summary.phase.clone();
        Some(rot)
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

    pub(crate) fn cloud_active_target_identity(&self) -> Option<String> {
        self.cloud.active_target_identity()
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
        self.cloud.cancel_all();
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
            self.cloud_cancel_all();
            self.cloud.bump_target_epoch();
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
        self.cloud.bump_target_epoch();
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
        self.cloud.bump_target_epoch();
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
        self.cloud.bump_target_epoch();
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

        let epoch = self.cloud.epoch();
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
                if w.cloud.epoch() != epoch {
                    return;
                }
                w.cloud.sign_in_cancel = None;
                match result {
                    Ok((refresh, avail)) => {
                        w.cloud.bump_target_epoch();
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
        self.cloud.cancel_verify_all();
        self.cloud.bump_epoch();
        if matches!(self.cloud.phase, CloudBackupPhase::SigningIn) {
            self.cloud.phase = CloudBackupPhase::Idle;
            self.cloud_publish();
        }
    }

    pub(crate) fn cloud_gdrive_disconnect(&mut self) {
        self.cloud_cancel_all();
        self.cloud.bump_target_epoch();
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
        self.cloud.cancel_verify_all();
        self.cloud.bump_epoch();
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

        let epoch = self.cloud.epoch();
        let epoch_atomic = self.cloud.epoch_handle();
        let lib = self.lib.clone();
        let masters_dir = self.cloud_masters_dir();
        let low_bandwidth = self.effective_low_bandwidth();
        let config = CloudConfig {
            low_bandwidth,
            upload_kbps: self.cloud.settings.upload_kbps,
        };
        let later = self.later_tx.clone();

        self.streaming.rt.spawn(async move {
            let summary = run_sync_job(
                target,
                lib,
                masters_dir,
                config,
                trigger,
                cancel,
                later.clone(),
                epoch,
                epoch_atomic,
            )
            .await;
            let _ = later.send(Later::new("cloud backup finish", move |w| {
                let Some(rotated) = w.cloud.apply_sync_completion(epoch, &summary) else {
                    return;
                };
                if let Some(rot) = rotated {
                    w.cloud_save(|c| c.gdrive_refresh_token = Some(rot));
                }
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
        if let Err(e) = nikgob_cloud_backup::validate_hash(&hash) {
            self.toast_err(format_cloud_error(&e), None);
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
                        if rel.components().any(|c| {
                            !matches!(c, std::path::Component::Normal(name)
                                if !name.is_empty() && !nikgob_import::sanitize::is_reserved_name(&name.to_string_lossy()))
                        }) {
                            return Err(CloudError::Invalid("unsafe restore relative path"));
                        }
                        masters_dir.join(rel)
                    }
                    Err(CloudError::Missing) => masters_dir.join(format!("{hash}.flac")),
                    Err(e) => return Err(e),
                };
                if let Some(parent) = dest.parent() {
                    let parent = parent.to_path_buf();
                    let root = masters_dir.clone();
                    tokio::task::spawn_blocking(move || nikgob_import::fsutil::create_dir_inside(&parent, &root))
                        .await
                        .map_err(|_| CloudError::Protocol("restore directory task cancelled"))??;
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
        let (Some(node_id), Some(target_identity)) =
            (self.cloud.active_node_id(), self.cloud.active_target_identity())
        else {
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
        let (verify_id, cancel) = self.cloud.register_verify_cancel();
        let epoch = self.cloud.epoch();
        let epoch_atomic = self.cloud.epoch_handle();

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
            let mut receipt_updates: Vec<(String, Option<i64>)> = Vec::new();
            let mut failure: Option<String> = None;

            for hash in hashes {
                if cancel.is_cancelled() || epoch_atomic.load(Ordering::Acquire) != epoch {
                    verified.clear();
                    receipt_updates.clear();
                    failure = Some("cancelled".to_owned());
                    break;
                }
                let Some(master) = by_hash.get(&hash) else {
                    continue;
                };
                match t.verify(&masters_dir, master, &cancel).await {
                    Ok(receipt) => {
                        receipt_updates.push((receipt.file_hash, Some(receipt.verified_at)));
                        verified.insert(hash);
                    }
                    Err(CloudError::Cancelled) => {
                        verified.clear();
                        receipt_updates.clear();
                        failure = Some("cancelled".to_owned());
                        break;
                    }
                    Err(CloudError::Missing | CloudError::Integrity) => {
                        receipt_updates.push((hash, None));
                    }
                    Err(e) => {
                        if failure.is_none() {
                            failure = Some(format_cloud_error(&e));
                        }
                    }
                }
            }
            let rotated = if cancel.is_cancelled() || epoch_atomic.load(Ordering::Acquire) != epoch {
                None
            } else {
                target.rotated_refresh_token().await
            };
            let _ = later.send(Later::new("cloud verify for release", move |w| {
                let Some(rot_to_save) = w.cloud.apply_verify_completion(
                    verify_id,
                    epoch,
                    &target_identity,
                    node_id,
                    &receipt_updates,
                    rotated,
                    &w.lib,
                ) else {
                    done(w, HashSet::new(), Some("cancelled".to_owned()));
                    return;
                };
                if let Some(rot) = rot_to_save {
                    w.cloud_save(|c| c.gdrive_refresh_token = Some(rot));
                }
                w.cloud_refresh_counts();
                w.cloud_publish();
                done(w, verified, failure);
            }));
        });
    }
}

fn sync_stale(cancel: &CancellationToken, epoch_atomic: &AtomicU64, epoch: u64) -> bool {
    cancel.is_cancelled() || epoch_atomic.load(Ordering::Acquire) != epoch
}

fn early_metered_pause(
    local: &[Master],
    confirmed: &HashSet<String>,
    config: CloudConfig,
    trigger: Trigger,
) -> Option<CloudBackupPhase> {
    if !config.low_bandwidth || trigger != Trigger::Automatic {
        return None;
    }
    let mut pending = 0usize;
    let mut pending_bytes = 0u64;
    for m in local {
        if !confirmed.contains(&m.hash) {
            pending += 1;
            pending_bytes = pending_bytes.saturating_add(m.size_bytes);
        }
    }
    Some(CloudBackupPhase::PausedMetered { pending, pending_bytes })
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
    epoch_atomic: Arc<AtomicU64>,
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
    // Pause automatic metered/low-bandwidth runs BEFORE listing or running
    // remote hash verification (`rclone hashsum --download` can pull GiBs!).
    if let Some(phase) = early_metered_pause(&local, &confirmed, config, trigger) {
        return SyncSummary {
            phase,
            available_bytes: None,
            rotated_refresh: None,
            changed_replicas: false,
            failed: false,
        };
    }
    let inventory = match t.list(&cancel).await {
        Ok(list) => list,
        Err(CloudError::Cancelled) => {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes: None,
                rotated_refresh: None,
                changed_replicas: false,
                failed: false,
            };
        }
        Err(e) => {
            let rotated = if sync_stale(&cancel, &epoch_atomic, epoch) {
                None
            } else {
                target.rotated_refresh_token().await
            };
            return SyncSummary {
                phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                available_bytes: None,
                rotated_refresh: rotated,
                changed_replicas: false,
                failed: true,
            };
        }
    };

    let available_bytes = target.available_bytes(&cancel).await;
    let plan = match BackupPlan::new(&local, &confirmed, Some(&inventory), available_bytes, config, trigger) {
        Ok(p) => p,
        Err(e) => {
            let rotated = if sync_stale(&cancel, &epoch_atomic, epoch) {
                None
            } else {
                target.rotated_refresh_token().await
            };
            return SyncSummary {
                phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                available_bytes,
                rotated_refresh: rotated,
                changed_replicas: false,
                failed: true,
            };
        }
    };

    let mut changed_replicas = false;
    if !plan.invalidate.is_empty() {
        if sync_stale(&cancel, &epoch_atomic, epoch) {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes,
                rotated_refresh: None,
                changed_replicas,
                failed: false,
            };
        }
        let invalidations = plan.invalidate.clone();
        let _ = later.send(Later::new("cloud backup invalidate", move |w| {
            if w.cloud.epoch() != epoch {
                return;
            }
            for stale in invalidations {
                let _ = w.lib.note_replica(&stale, node_id, None);
            }
        }));
        changed_replicas = true;
    }

    let mut to_upload = plan.upload.clone();
    // Verify size-matched remote entries that lack a local confirmation receipt.
    for candidate in &plan.verify {
        if sync_stale(&cancel, &epoch_atomic, epoch) {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes,
                rotated_refresh: None,
                changed_replicas,
                failed: false,
            };
        }
        match t.verify(&masters_dir, candidate, &cancel).await {
            Ok(receipt) => {
                if sync_stale(&cancel, &epoch_atomic, epoch) {
                    return SyncSummary {
                        phase: CloudBackupPhase::Idle,
                        available_bytes,
                        rotated_refresh: None,
                        changed_replicas,
                        failed: false,
                    };
                }
                let _ = later.send(Later::new("cloud backup verify receipt", move |w| {
                    if w.cloud.epoch() != epoch {
                        return;
                    }
                    let _ = w.lib.note_replica(&receipt.file_hash, receipt.node_id, Some(receipt.verified_at));
                    w.cloud_refresh_counts();
                    w.cloud_publish();
                }));
                changed_replicas = true;
            }
            Err(CloudError::Cancelled) => {
                return SyncSummary {
                    phase: CloudBackupPhase::Idle,
                    available_bytes,
                    rotated_refresh: None,
                    changed_replicas,
                    failed: false,
                };
            }
            Err(CloudError::Missing | CloudError::Integrity) => {
                to_upload.push(candidate.clone());
            }
            Err(e) => {
                let rotated = if sync_stale(&cancel, &epoch_atomic, epoch) {
                    None
                } else {
                    target.rotated_refresh_token().await
                };
                return SyncSummary {
                    phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                    available_bytes,
                    rotated_refresh: rotated,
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
        let rotated = if sync_stale(&cancel, &epoch_atomic, epoch) {
            None
        } else {
            target.rotated_refresh_token().await
        };
        return SyncSummary {
            phase,
            available_bytes,
            rotated_refresh: rotated,
            changed_replicas,
            failed: false,
        };
    }

    let total = to_upload.len();
    for (idx, master) in to_upload.iter().enumerate() {
        if sync_stale(&cancel, &epoch_atomic, epoch) {
            return SyncSummary {
                phase: CloudBackupPhase::Idle,
                available_bytes,
                rotated_refresh: None,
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
                if w.cloud.epoch() != epoch {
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
                if sync_stale(&cancel, &epoch_atomic, epoch) {
                    return SyncSummary {
                        phase: CloudBackupPhase::Idle,
                        available_bytes,
                        rotated_refresh: None,
                        changed_replicas,
                        failed: false,
                    };
                }
                changed_replicas = true;
                let done_after = idx + 1;
                let _ = later.send(Later::new("cloud backup file done", move |w| {
                    if w.cloud.epoch() != epoch {
                        return;
                    }
                    let _ = w.lib.note_replica(&receipt.file_hash, receipt.node_id, Some(receipt.verified_at));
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
                    rotated_refresh: None,
                    changed_replicas,
                    failed: false,
                };
            }
            Err(e) => {
                let rotated = if sync_stale(&cancel, &epoch_atomic, epoch) {
                    None
                } else {
                    target.rotated_refresh_token().await
                };
                return SyncSummary {
                    phase: CloudBackupPhase::Error(format_cloud_error(&e)),
                    available_bytes,
                    rotated_refresh: rotated,
                    changed_replicas,
                    failed: true,
                };
            }
        }
    }

    let rotated = if sync_stale(&cancel, &epoch_atomic, epoch) {
        None
    } else {
        target.rotated_refresh_token().await
    };
    SyncSummary {
        phase: CloudBackupPhase::Idle,
        available_bytes,
        rotated_refresh: rotated,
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

    #[test]
    fn rclone_remote_switch_cancels_verify_changes_identity_and_rejects_stale_receipts() {
        let lib = Library::open_in_memory().unwrap();
        let hash = "b".repeat(64);
        let artist = lib.upsert_artist(&nikgob_core::model::Artist::new("Artist")).unwrap();
        let credit = nikgob_core::model::ArtistCredit::single(artist.name.clone(), Some(artist.id));
        let tr = lib.upsert_track(&nikgob_core::model::Track::new("Song", credit)).unwrap();
        lib.put_master(&nikgob_core::model::Master {
            track_id: tr.id,
            codec: nikgob_core::model::Codec::Flac,
            file_hash: hash.clone(),
            size_bytes: 123,
            origin: None,
            file_path: None,
            replicas: Vec::new(),
        })
        .unwrap();

        let mut keep = CloudBackupKeep::default();
        keep.settings.enabled = true;
        keep.settings.provider = CloudProvider::Rclone;
        keep.settings.rclone_remote = "remoteA:masters".into();

        let epoch_a = keep.epoch();
        let target_a = keep.active_target_identity().expect("active rclone target");
        let (verify_id, verify_tok) = keep.register_verify_cancel();
        assert!(!verify_tok.is_cancelled());

        // Switch rclone remote from A -> B (mirrors `cloud_set_rclone_remote`).
        keep.cancel_all();
        keep.bump_target_epoch();
        let _ = lib.clear_node_replicas(CloudReplicaId::Rclone.node_id());
        keep.settings.rclone_remote = "remoteB:masters".into();

        assert!(verify_tok.is_cancelled(), "remote switch must cancel in-flight verification");
        assert_ne!(keep.epoch(), epoch_a);
        let target_b = keep.active_target_identity().expect("active new rclone target");
        assert_ne!(target_a, target_b, "KeepMasters watch identity must change across rclone remotes");

        // Even switching back B -> A must produce a distinct target identity.
        keep.cancel_all();
        keep.bump_target_epoch();
        keep.settings.rclone_remote = "remoteA:masters".into();
        let target_a2 = keep.active_target_identity().expect("reactivated rclone target");
        assert_ne!(target_a, target_a2);

        // Late verification completion from remote A's epoch must write ZERO receipts.
        let applied = keep.apply_verify_completion(
            verify_id,
            epoch_a,
            &target_a,
            CloudReplicaId::Rclone.node_id(),
            &[(hash.clone(), Some(1_700_000_000_000))],
            None,
            &lib,
        );
        assert!(applied.is_none(), "stale verify callback must be rejected");
        assert!(
            lib.node_replica_hashes(CloudReplicaId::Rclone.node_id()).unwrap().is_empty(),
            "stale verify callback must never write receipts into SQLite"
        );
    }

    #[test]
    fn gdrive_disconnect_and_account_switch_guard_refresh_token_and_receipts() {
        let lib = Library::open_in_memory().unwrap();
        let hash = "c".repeat(64);
        let artist = lib.upsert_artist(&nikgob_core::model::Artist::new("Artist")).unwrap();
        let credit = nikgob_core::model::ArtistCredit::single(artist.name.clone(), Some(artist.id));
        let tr = lib.upsert_track(&nikgob_core::model::Track::new("Song", credit)).unwrap();
        lib.put_master(&nikgob_core::model::Master {
            track_id: tr.id,
            codec: nikgob_core::model::Codec::Flac,
            file_hash: hash.clone(),
            size_bytes: 123,
            origin: None,
            file_path: None,
            replicas: Vec::new(),
        })
        .unwrap();

        let mut keep = CloudBackupKeep::default();
        keep.settings.enabled = true;
        keep.settings.provider = CloudProvider::GDrive;
        keep.settings.gdrive_client_id = Some("cid-1".into());
        keep.settings.gdrive_refresh_token = Some("refresh-old".into());

        // Routine refresh-token rotation in the same epoch succeeds and keeps
        // the KeepMasters watch target identity stable.
        let epoch0 = keep.epoch();
        let target0 = keep.active_target_identity().expect("active gdrive target");
        let (vid0, _tok0) = keep.register_verify_cancel();
        let rot = keep.apply_verify_completion(
            vid0,
            epoch0,
            &target0,
            CloudReplicaId::GDrive.node_id(),
            &[(hash.clone(), Some(1_700_000_000_000))],
            Some("refresh-rotated".into()),
            &lib,
        );
        assert_eq!(rot, Some(Some("refresh-rotated".into())));
        keep.settings.gdrive_refresh_token = Some("refresh-rotated".into());
        assert_eq!(keep.active_target_identity().as_deref(), Some(target0.as_str()));
        assert!(lib.node_replica_hashes(CloudReplicaId::GDrive.node_id()).unwrap().contains(&hash));

        // Start another verify, then disconnect Google Drive mid-flight.
        let epoch1 = keep.epoch();
        let target1 = keep.active_target_identity().unwrap();
        let (vid1, tok1) = keep.register_verify_cancel();
        keep.cancel_all();
        keep.bump_target_epoch();
        let _ = lib.clear_node_replicas(CloudReplicaId::GDrive.node_id());
        keep.settings.gdrive_refresh_token = None;

        assert!(tok1.is_cancelled(), "disconnect must cancel in-flight verify");
        assert_eq!(keep.active_target_identity(), None);

        // Late callback from before disconnect must neither resurrect the token nor write receipts.
        let late = keep.apply_verify_completion(
            vid1,
            epoch1,
            &target1,
            CloudReplicaId::GDrive.node_id(),
            &[(hash.clone(), Some(1_700_000_000_123))],
            Some("refresh-zombie".into()),
            &lib,
        );
        assert!(late.is_none());
        assert_eq!(keep.settings.gdrive_refresh_token, None);
        assert!(lib.node_replica_hashes(CloudReplicaId::GDrive.node_id()).unwrap().is_empty());
    }

    #[test]
    fn disable_and_reenable_bumps_epoch_protecting_restarted_sync() {
        let mut keep = CloudBackupKeep::default();
        keep.settings.enabled = true;
        keep.settings.provider = CloudProvider::GDrive;
        keep.settings.gdrive_client_id = Some("cid".into());
        keep.settings.gdrive_refresh_token = Some("tok".into());

        // Start sync #1.
        let sync1_tok = CancellationToken::new();
        keep.sync_cancel = Some(sync1_tok.clone());
        keep.phase = CloudBackupPhase::Scanning;
        let epoch1 = keep.epoch();

        // Disable cloud backup (mirrors `cloud_set_enabled(false)`).
        keep.settings.enabled = false;
        keep.cancel_all();
        keep.bump_target_epoch();
        keep.phase = CloudBackupPhase::Idle;
        assert!(sync1_tok.is_cancelled());
        assert!(keep.sync_cancel.is_none());
        assert_ne!(keep.epoch(), epoch1);

        // Quickly re-enable and start sync #2 before sync #1's callback lands.
        keep.settings.enabled = true;
        let sync2_tok = CancellationToken::new();
        keep.sync_cancel = Some(sync2_tok.clone());
        keep.phase = CloudBackupPhase::Scanning;
        let epoch2 = keep.epoch();

        // Late completion from cancelled sync #1 must be ignored completely.
        let stale_summary = SyncSummary {
            phase: CloudBackupPhase::Error("stale error".into()),
            available_bytes: Some(0),
            rotated_refresh: Some("stale-tok".into()),
            changed_replicas: false,
            failed: true,
        };
        assert!(keep.apply_sync_completion(epoch1, &stale_summary).is_none());
        assert!(keep.sync_cancel.is_some(), "sync #2 cancel handle must not be clobbered");
        assert!(!sync2_tok.is_cancelled());
        assert_eq!(keep.phase, CloudBackupPhase::Scanning);

        // Sync #2 completion at `epoch2` applies cleanly.
        let fresh_summary = SyncSummary {
            phase: CloudBackupPhase::Idle,
            available_bytes: Some(42),
            rotated_refresh: None,
            changed_replicas: false,
            failed: false,
        };
        assert!(keep.apply_sync_completion(epoch2, &fresh_summary).is_some());
        assert!(keep.sync_cancel.is_none());
        assert_eq!(keep.phase, CloudBackupPhase::Idle);
        assert_eq!(keep.available_bytes, Some(42));
    }

    #[test]
    fn runtime_cloud_commands_disable_enable_and_remote_switch_update_state_and_settings() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.toml");
        let mut settings = Settings::default();
        settings.cloud.enabled = true;
        settings.cloud.provider = CloudProvider::Rclone;
        settings.cloud.rclone_remote = "remoteA:masters".into();
        settings.save(&settings_path).unwrap();

        let lib = Library::open_in_memory().unwrap();
        let rt = crate::Runtime::start(
            crate::RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: dir.path().join("Music"),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: Some(settings_path.clone()),
                import: None,
            },
            Box::new(crate::NullPlayback),
            Arc::new(|| {}),
        );

        let wait_cloud = |what: &str, f: &dyn Fn(&CloudBackupView) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                {
                    let s = rt.state();
                    if f(&s.cloud_backup) {
                        return;
                    }
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(20));
            }
        };

        wait_cloud("initial rclone config loaded", &|c| {
            c.enabled && c.provider == CloudProvider::Rclone && c.rclone_remote == "remoteA:masters"
        });

        rt.send(nikgob_view::Command::CloudBackupSetRcloneRemote("remoteB:masters".into()));
        wait_cloud("rclone remote switched to remoteB", &|c| c.rclone_remote == "remoteB:masters");

        rt.send(nikgob_view::Command::CloudBackupSetEnabled(false));
        wait_cloud("cloud backup disabled", &|c| !c.enabled && c.phase == CloudBackupPhase::Idle);

        rt.send(nikgob_view::Command::CloudBackupSetEnabled(true));
        wait_cloud("cloud backup re-enabled", &|c| c.enabled);

        let saved = Settings::load(&settings_path).unwrap();
        assert!(saved.cloud.enabled);
        assert_eq!(saved.cloud.rclone_remote, "remoteB:masters");
        rt.shutdown();
    }

    #[test]
    fn cloud_backup_restore_rejects_traversal_hash_before_touching_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let settings_path = dir.path().join("settings.toml");
        let mut settings = Settings::default();
        settings.cloud.enabled = true;
        settings.cloud.provider = CloudProvider::Rclone;
        settings.cloud.rclone_remote = "remoteA:masters".into();
        settings.save(&settings_path).unwrap();

        let evil_dir = dir.path().join("evil-outside");
        assert!(!evil_dir.exists());

        let lib = Library::open_in_memory().unwrap();
        let rt = crate::Runtime::start(
            crate::RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: dir.path().join("Music"),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: Some(settings_path),
                import: None,
            },
            Box::new(crate::NullPlayback),
            Arc::new(|| {}),
        );

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            if rt.state().cloud_backup.enabled {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for cloud config");
            std::thread::sleep(Duration::from_millis(20));
        }

        rt.send(nikgob_view::Command::CloudBackupRestore {
            hash: "../../evil-outside/nested/x".into(),
        });
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let has_toast = !rt.state().toasts.is_empty();
            if has_toast {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for error toast");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!evil_dir.exists(), "traversal hash must not create any directory");
        rt.shutdown();
    }

    #[test]
    fn early_metered_pause_halts_automatic_sync_before_remote_list_or_verify() {
        let local = vec![
            Master { hash: "a".repeat(64), rel_path: "a.flac".into(), size_bytes: 100 },
            Master { hash: "b".repeat(64), rel_path: "b.flac".into(), size_bytes: 250 },
        ];
        let confirmed = HashSet::from(["a".repeat(64)]);
        let metered = CloudConfig { low_bandwidth: true, upload_kbps: 0 };
        let unmetered = CloudConfig { low_bandwidth: false, upload_kbps: 0 };

        assert_eq!(
            early_metered_pause(&local, &confirmed, metered, Trigger::Automatic),
            Some(CloudBackupPhase::PausedMetered { pending: 1, pending_bytes: 250 }),
        );
        assert_eq!(early_metered_pause(&local, &confirmed, metered, Trigger::Manual), None);
        assert_eq!(early_metered_pause(&local, &confirmed, unmetered, Trigger::Automatic), None);
    }
}
