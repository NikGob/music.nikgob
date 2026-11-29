//! Listening statistics view model for [`crate::Route::Stats`].

use crate::{ArtistId, Cover, ReleaseId, TrackRow};

/// Time range shown on the Listening Statistics screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum StatsPeriod {
    /// Last 7 local days (including today).
    Week,
    /// Last 30 local days (including today).
    #[default]
    Month,
    /// Last 365 local days.
    Year,
    /// Entire recorded listening history.
    AllTime,
}

impl StatsPeriod {
    pub const ALL: [Self; 4] = [Self::Week, Self::Month, Self::Year, Self::AllTime];

    pub const fn index(self) -> usize {
        match self {
            Self::Week => 0,
            Self::Month => 1,
            Self::Year => 2,
            Self::AllTime => 3,
        }
    }

    pub const fn from_index(i: usize) -> Self {
        match i {
            0 => Self::Week,
            1 => Self::Month,
            2 => Self::Year,
            _ => Self::AllTime,
        }
    }
}

/// One bucket on the activity bar chart (a day for 7d/30d, or a week/month for longer ranges).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsDay {
    /// Short x-axis label ("Пн", "14", "Ноя").
    pub label: String,
    /// Detailed tooltip header ("27.11.2026" or "01.11 – 07.11").
    pub tooltip_date: String,
    pub plays: u32,
    pub completes: u32,
    pub listened_ms: i64,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatsArtistRow {
    pub id: Option<ArtistId>,
    pub name: String,
    pub plays: u32,
    pub photo: Option<Cover>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatsAlbumRow {
    pub id: ReleaseId,
    pub title: String,
    pub artist: String,
    pub plays: u32,
    pub cover: Option<Cover>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StatsTrackRow {
    pub track: TrackRow,
    pub plays: u32,
    pub completes: u32,
    pub skips: u32,
    pub last_played_ms: Option<i64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsFormatRow {
    /// Format group key (`lossless`, `opus`, `mp3`, `aac`, `vorbis`, `other`).
    pub group: String,
    pub files: u32,
    pub bytes: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatsHealth {
    pub tracks: u32,
    pub local_tracks: u32,
    pub albums: u32,
    pub artists: u32,
    pub playlists: u32,
    pub liked_tracks: u32,
    pub local_bytes: u64,
    pub local_ms: i64,
    pub masters: u32,
    pub masters_bytes: u64,
    pub without_synced_lyrics: u32,
    pub fake_lossless: u32,
    pub formats: Vec<StatsFormatRow>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StatsView {
    pub period: StatsPeriod,
    pub loaded: bool,
    pub loading: bool,
    pub plays: u32,
    pub completes: u32,
    pub skips: u32,
    pub early_skips: u32,
    pub listened_ms: i64,
    pub distinct_tracks: u32,
    pub active_days: u32,
    /// Consecutive active days ending today or yesterday (across full history).
    pub current_streak: u32,
    /// Longest streak of consecutive active days (across full history).
    pub best_streak: u32,
    pub timeline: Vec<StatsDay>,
    /// Plays started per local hour of the day (0..23).
    pub by_hour: [u32; 24],
    /// Plays started per context key (`album`, `playlist`, `radio`, …).
    pub by_context: Vec<(String, u32)>,
    pub top_artists: Vec<StatsArtistRow>,
    pub top_albums: Vec<StatsAlbumRow>,
    pub top_tracks: Vec<StatsTrackRow>,
    pub forgotten_gems: Vec<StatsTrackRow>,
    pub health: StatsHealth,
}

impl StatsView {
    /// Percentage of ended plays that finished instead of being skipped.
    pub fn completion_pct(&self) -> Option<u32> {
        let ended = u64::from(self.completes) + u64::from(self.skips);
        if ended == 0 {
            return None;
        }
        Some(((u64::from(self.completes) * 100 + ended / 2) / ended).min(100) as u32)
    }

    /// Hour of the day (0..23) with the highest listening count, if any.
    pub fn peak_hour(&self) -> Option<(usize, u32)> {
        self.by_hour
            .iter()
            .enumerate()
            .filter(|(_, c)| **c > 0)
            .max_by_key(|(_, c)| **c)
            .map(|(h, c)| (h, *c))
    }
}
