//! View model for diagnostic log collection, local save, and short-link upload.

use std::path::PathBuf;

/// Current state of a diagnostic log upload or local save operation.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum LogExportStatus {
    #[default]
    Idle,
    Working,
    Uploaded {
        url: String,
        bytes: u64,
        truncated: bool,
    },
    Saved {
        path: PathBuf,
        bytes: u64,
        truncated: bool,
    },
    Error(String),
}

/// Snapshot published in [`crate::ViewState::log_export`].
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct LogExportView {
    /// Whether a non-empty log upload key is saved in `settings.toml`.
    pub has_key: bool,
    /// Resolved logs directory for opening the folder in Desktop settings.
    pub log_dir: Option<PathBuf>,
    pub status: LogExportStatus,
}
