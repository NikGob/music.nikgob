//! Quick Connect TV pairing state shown by desktop and mobile dialogs.

/// Current phase of a Quick Connect TV pairing attempt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum TvPairStatus {
    #[default]
    Idle,
    Working,
    Done {
        device: String,
    },
    Error(String),
}

/// View-model state for Quick Connect TV pairing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TvPairState {
    pub status: TvPairStatus,
    /// Monotonic counter bumped whenever a deep link delivers a new TV pairing code.
    pub pending_seq: u64,
}
