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
    /// (Windows portable `.exe`, Android `.apk` or Linux daemon archive).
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

impl UpdateStatus {
    /// Returns download completion percentage (`0..=100`) when downloading with a known total size.
    pub fn download_percent(&self) -> Option<u8> {
        match self {
            Self::Downloading { received, total: Some(total), .. } if *total > 0 => {
                Some((*received).saturating_mul(100).checked_div(*total).unwrap_or(0).min(100) as u8)
            }
            _ => None,
        }
    }
}

/// Snapshot published in [`crate::ViewState::update`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UpdateView {
    pub current_version: String,
    pub status: UpdateStatus,
    pub dismissed_for_session: bool,
    pub skipped_version: Option<String>,
    pub last_checked_unix: Option<i64>,
    /// True for a writable, non-NixOS headless daemon supporting remote self-update.
    pub remote_updatable: bool,
    /// Persisted automatic-update switch (downloads and installs when playback is idle).
    pub auto_update: bool,
    /// Verified version waiting for playback to stop or pause for at least 30 seconds.
    pub deferred_version: Option<String>,
    /// Version being extracted, swapped and restarted on a headless daemon.
    pub installing_version: Option<String>,
}

impl Default for UpdateView {
    fn default() -> Self {
        Self {
            current_version: env!("CARGO_PKG_VERSION").to_owned(),
            status: UpdateStatus::Idle,
            dismissed_for_session: false,
            skipped_version: None,
            last_checked_unix: None,
            remote_updatable: false,
            auto_update: false,
            deferred_version: None,
            installing_version: None,
        }
    }
}

impl UpdateView {
    /// Public status shared by Mesh presence and the system update API.
    pub fn peer_update(&self) -> crate::MeshPeerUpdate {
        use crate::MeshPeerUpdateStatus as Peer;

        let status = if let Some(version) = &self.installing_version {
            Peer::Installing { version: version.clone() }
        } else if let Some(version) = &self.deferred_version {
            Peer::Deferred { version: version.clone() }
        } else {
            match &self.status {
                UpdateStatus::Idle => Peer::Idle,
                UpdateStatus::Checking => Peer::Checking,
                UpdateStatus::UpToDate => Peer::UpToDate,
                UpdateStatus::Available(offer) => Peer::Available { version: offer.version.clone() },
                UpdateStatus::Downloading { version, .. } => Peer::Downloading {
                    version: version.clone(),
                    percent: self.status.download_percent(),
                },
                UpdateStatus::ReadyToInstall { version, .. } => Peer::Available { version: version.clone() },
                UpdateStatus::Error(message) => Peer::Error { message: message.clone() },
            }
        };
        crate::MeshPeerUpdate { can_update: self.remote_updatable, auto_update: self.auto_update, status }
    }

    /// Whether an update is available for a settings surface to highlight.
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
    /// Expected lowercase hex SHA-256 digest from the release manifest,
    /// re-verified immediately before swapping the executable on disk.
    pub sha256: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peer_update_maps_status_and_prioritizes_installing_over_deferred() {
        use crate::MeshPeerUpdateStatus as Peer;

        let mut view = UpdateView::default();
        assert_eq!(view.peer_update(), crate::MeshPeerUpdate::default());
        view.remote_updatable = true;
        view.auto_update = true;
        view.status = UpdateStatus::Checking;
        assert_eq!(view.peer_update().status, Peer::Checking);
        view.status = UpdateStatus::UpToDate;
        assert_eq!(view.peer_update().status, Peer::UpToDate);
        view.status = UpdateStatus::Error("offline".into());
        assert_eq!(view.peer_update().status, Peer::Error { message: "offline".into() });
        let version = "0.2.9".to_owned();
        view.status = UpdateStatus::Available(ReleaseOffer {
            version: version.clone(), tag: String::new(), notes: String::new(), html_url: String::new(),
            asset_name: None, asset_url: None, asset_size: None, sha256: None, can_auto_install: false,
        });
        let available = Peer::Available { version: version.clone() };
        assert_eq!(view.peer_update().status, available);
        view.status = UpdateStatus::Downloading { version: version.clone(), received: 2, total: Some(5) };
        assert_eq!(view.peer_update().status, Peer::Downloading { version: version.clone(), percent: Some(40) });
        view.status = UpdateStatus::ReadyToInstall {
            version: version.clone(), file_path: PathBuf::new(), html_url: String::new(),
        };
        assert_eq!(view.peer_update().status, available);
        view.deferred_version = Some(version.clone());
        assert_eq!(view.peer_update().status, Peer::Deferred { version: version.clone() });
        view.installing_version = Some(version.clone());
        let peer = view.peer_update();
        assert!(peer.can_update && peer.auto_update);
        assert_eq!(peer.status, Peer::Installing { version });
    }

    #[test]
    fn download_percent_computes_clamped_percentage() {
        assert_eq!(
            UpdateStatus::Downloading {
                version: "0.2.2".into(),
                received: 50,
                total: Some(100),
            }
            .download_percent(),
            Some(50)
        );
        assert_eq!(
            UpdateStatus::Downloading {
                version: "0.2.2".into(),
                received: 250,
                total: Some(100),
            }
            .download_percent(),
            Some(100)
        );
        assert_eq!(
            UpdateStatus::Downloading {
                version: "0.2.2".into(),
                received: 50,
                total: None,
            }
            .download_percent(),
            None
        );
        assert_eq!(UpdateStatus::Idle.download_percent(), None);
    }
}
