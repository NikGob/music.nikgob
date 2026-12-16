//! View model for cloud backup of lossless FLAC masters (Google Drive / rclone).

pub use nikgob_core::settings::CloudProvider;

/// Current phase of the cloud backup worker.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CloudBackupPhase {
    #[default]
    Idle,
    SigningIn,
    Scanning,
    Syncing {
        done: usize,
        total: usize,
        current_bytes: u64,
        current_total: u64,
    },
    PausedMetered {
        pending: usize,
        pending_bytes: u64,
    },
    PausedQuota {
        pending: usize,
        pending_bytes: u64,
        available_bytes: u64,
    },
    Error(String),
}

/// Snapshot published in [`crate::ViewState::cloud_backup`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudBackupView {
    pub configurable: bool,
    pub enabled: bool,
    pub provider: CloudProvider,
    /// Non-secret Google OAuth Client ID (for editing in setup dialog).
    pub gdrive_client_id: String,
    pub gdrive_has_secret: bool,
    pub gdrive_connected: bool,
    pub rclone_remote: String,
    /// Upload speed cap in decimal kbps (`0` = unlimited).
    pub upload_kbps: u32,
    pub phase: CloudBackupPhase,
    pub backed_up_count: usize,
    pub total_masters_count: usize,
    pub last_sync_unix: Option<i64>,
    pub available_bytes: Option<u64>,
}

impl CloudBackupView {
    /// True when the active provider has credentials/target configured.
    pub fn is_ready(&self) -> bool {
        match self.provider {
            CloudProvider::GDrive => self.gdrive_connected && !self.gdrive_client_id.trim().is_empty(),
            CloudProvider::Rclone => !self.rclone_remote.trim().is_empty(),
        }
    }

    /// True while a scan or upload is actively running.
    pub fn is_busy(&self) -> bool {
        matches!(self.phase, CloudBackupPhase::Scanning | CloudBackupPhase::Syncing { .. })
    }
}
