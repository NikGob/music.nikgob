//! View model for GitHub Releases update checking, downloading, and install prompts.

use std::path::PathBuf;

/// Metadata for a newer release advertised by GitHub Releases.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseOffer {
    pub version: String,
    pub tag: String,
    pub notes: String,
    pub html_url: String,
    pub asset_name: Option<String>,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
    pub sha256: Option<String>,
    /// True when this platform can download and apply/launch the installer in-app
    /// (Windows portable `.exe` or Android `.apk`).
    pub can_auto_install: bool,
}

/// Lifecycle state of the in-app updater.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UpdateStatus {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available(ReleaseOffer),
    Downloading {
        version: String,
        received: u64,
        total: Option<u64>,
    },
    ReadyToInstall {
        version: String,
        file_path: PathBuf,
        html_url: String,
    },
    Error(String),
}

/// Snapshot published in [`crate::ViewState::update`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateView {
    pub current_version: String,
    pub status: UpdateStatus,
    pub dismissed_for_session: bool,
    pub skipped_version: Option<String>,
    pub last_checked_unix: Option<i64>,
}

impl Default for UpdateView {
    fn default() -> Self {
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            status: UpdateStatus::Idle,
            dismissed_for_session: false,
            skipped_version: None,
            last_checked_unix: None,
        }
    }
}

impl UpdateView {
    /// Whether the UI should display the floating update prompt right now.
    pub fn banner_visible(&self) -> bool {
        if self.dismissed_for_session {
            return false;
        }
        match &self.status {
            UpdateStatus::Available(offer) => self.skipped_version.as_deref() != Some(offer.version.as_str()),
            UpdateStatus::Downloading { .. } | UpdateStatus::ReadyToInstall { .. } => true,
            UpdateStatus::Idle | UpdateStatus::Checking | UpdateStatus::UpToDate | UpdateStatus::Error(_) => false,
        }
    }
}

/// One-shot request from the runtime to the platform shell (`crates/app` or `crates/android`)
/// to launch/apply a verified downloaded update (or open the release page as fallback).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallUpdateRequest {
    pub id: u64,
    pub version: String,
    pub file_path: Option<PathBuf>,
    pub fallback_url: String,
}
