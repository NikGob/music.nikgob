//! «Загрузки»: how much space the music takes and what is left of the
//! disks it is on (the page's header line).

use nikgob_core::i18n::{Locale, locale};
use nikgob_core::i18n::view::{
    fmt_disk_full_in, fmt_free_disk_in, fmt_free_phrase_in, fmt_free_size_in, fmt_library_line_in, fmt_music_line_in,
    fmt_originals_line_in, fmt_size_in,
};

/// The music's files and their disks, as last counted.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StorageView {
    /// Counted at least once (nothing is shown before).
    pub known: bool,
    /// The library's audio files, bytes.
    pub library: u64,
    /// The lossless originals kept for the backup (the masters folder),
    /// bytes.
    pub masters: u64,
    /// Local lossless track files directly in the library folder (e.g. FLAC).
    pub lossless_tracks: u32,
    /// Total bytes of those local lossless track files.
    pub lossless_bytes: u64,
    /// Background FLAC cleanup/conversion is currently running on this device.
    pub cleaning_lossless: bool,
    /// Local FLACs (library + masters) whose tracks already have a verified
    /// local non-lossless (Opus) replacement on disk (safe to delete now).
    pub flac_ready_tracks: u32,
    /// Total bytes of local FLACs that already have a verified local Opus copy.
    pub flac_ready_bytes: u64,
    /// Local FLACs (library lossless sources + single-track non-CUE masters)
    /// without Opus yet that can be transcoded to Opus first.
    pub flac_convert_tracks: u32,
    /// Total bytes of local FLACs that require convert-to-Opus first.
    pub flac_convert_bytes: u64,
    /// Local FLACs without Opus that cannot be auto-converted (multi-track CUE
    /// disc-image masters, external sources outside `library_dir`, etc.).
    pub flac_unreplaceable_tracks: u32,
    /// Total bytes of unreplaceable local FLACs kept untouched.
    pub flac_unreplaceable_bytes: u64,
    /// True only when every removable master hash has at least one verified
    /// remote owner/cloud holder in `replica`.
    pub flac_remote_backed_up: bool,
    /// The disks the library and the originals are on, the library's
    /// first; empty when their free space could not be read.
    pub disks: Vec<DiskSpace>,
    /// Disposable caches, AI models, SQLite database, logs and temp files.
    pub caches: CacheBreakdown,
}

/// Breakdown of disposable caches, AI models, database, logs and temp files
/// on this device (counted off-thread by `runtime::storage`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheBreakdown {
    /// True once the cache/model/DB/log/temp scan has completed at least once.
    pub known: bool,
    /// True while a manual storage recount is running (existing numbers stay shown).
    pub refreshing: bool,
    /// True while a storage cleanup/optimization operation is running.
    pub cleaning: bool,
    /// Web cover cache (`cache/covers`) + Mesh-synced covers (`.musiclib/covers/sync`).
    pub covers_bytes: u64,
    /// Downloaded ONNX models (`models_dir`, desktop only; always 0 on Android).
    pub models_bytes: u64,
    /// SQLite database files (`library.sqlite`, `-wal`, `-shm`).
    pub db_bytes: u64,
    /// Estimated reclaimable SQLite WAL + freelist bytes.
    pub db_reclaimable_bytes: u64,
    /// All diagnostic log files in `logs/`.
    pub logs_bytes: u64,
    /// Archived/old log files safe to remove (`nikgob.log.1`, `crash.log`, etc.).
    pub logs_clearable_bytes: u64,
    /// Orphaned temp files (`.part` >24h, `tmp/cue/` >24h, stale stem uploads).
    pub temp_bytes: u64,
}

/// Consistent, platform-shared summary derived from `ViewState` for both
/// Desktop and Android Storage Centers so totals, bar segments and CTA math
/// always agree bit-for-bit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StorageSummary {
    pub known: bool,
    pub refreshing: bool,
    pub cleaning: bool,
    pub music_bytes: u64,
    pub library_bytes: u64,
    pub masters_bytes: u64,
    pub stream_bytes: u64,
    pub karaoke_bytes: u64,
    pub karaoke_saved_bytes: u64,
    pub karaoke_reclaimable_bytes: u64,
    pub covers_bytes: u64,
    pub models_bytes: u64,
    pub db_bytes: u64,
    pub logs_bytes: u64,
    pub db_logs_bytes: u64,
    pub db_logs_reclaimable_bytes: u64,
    pub temp_bytes: u64,
    /// Combined disposable cache segment (`streams + karaoke + covers + temp`).
    pub cache_segment_bytes: u64,
    /// Total accounted app data (`music + models + db_logs + cache_segment`).
    pub total_bytes: u64,
    /// Total safely reclaimable bytes (`streams + unsaved karaoke + covers + db_logs_reclaimable + temp`).
    pub total_reclaimable_bytes: u64,
    /// How many individual categories currently have reclaimable bytes > 0.
    pub reclaimable_categories: u8,
}

impl StorageSummary {
    pub fn compute(state: &crate::ViewState, include_models: bool) -> Self {
        let st = &state.downloads.storage;
        let c = &st.caches;
        let library_bytes = st.library;
        let masters_bytes = st.masters;
        let music_bytes = st.music();
        let stream_bytes = state.stream_cache_bytes;
        let karaoke_bytes = state.karaoke.cache_bytes;
        let karaoke_saved_bytes = state.karaoke.saved_bytes.min(karaoke_bytes);
        let karaoke_reclaimable_bytes = karaoke_bytes.saturating_sub(karaoke_saved_bytes);
        let covers_bytes = c.covers_bytes;
        let models_bytes = if include_models { c.models_bytes } else { 0 };
        let db_bytes = c.db_bytes;
        let logs_bytes = c.logs_bytes;
        let db_logs_bytes = db_bytes.saturating_add(logs_bytes);
        let db_logs_reclaimable_bytes = c
            .db_reclaimable_bytes
            .saturating_add(c.logs_clearable_bytes);
        let temp_bytes = c.temp_bytes;
        let cache_segment_bytes = stream_bytes
            .saturating_add(karaoke_bytes)
            .saturating_add(covers_bytes)
            .saturating_add(temp_bytes);
        let total_bytes = music_bytes
            .saturating_add(models_bytes)
            .saturating_add(db_logs_bytes)
            .saturating_add(cache_segment_bytes);
        let total_reclaimable_bytes = stream_bytes
            .saturating_add(karaoke_reclaimable_bytes)
            .saturating_add(covers_bytes)
            .saturating_add(db_logs_reclaimable_bytes)
            .saturating_add(temp_bytes);
        let reclaimable_categories = u8::from(stream_bytes > 0)
            + u8::from(karaoke_reclaimable_bytes > 0)
            + u8::from(covers_bytes > 0)
            + u8::from(db_logs_reclaimable_bytes > 0)
            + u8::from(temp_bytes > 0);
        Self {
            known: st.known,
            refreshing: c.refreshing,
            cleaning: c.cleaning,
            music_bytes,
            library_bytes,
            masters_bytes,
            stream_bytes,
            karaoke_bytes,
            karaoke_saved_bytes,
            karaoke_reclaimable_bytes,
            covers_bytes,
            models_bytes,
            db_bytes,
            logs_bytes,
            db_logs_bytes,
            db_logs_reclaimable_bytes,
            temp_bytes,
            cache_segment_bytes,
            total_bytes,
            total_reclaimable_bytes,
            reclaimable_categories,
        }
    }
}

/// Computes linear segment widths for the MD3E segmented storage bar with a
/// minimum visible width (`min_seg`, e.g. `6.0 dp`) for every non-zero segment
/// and `gap` (e.g. `2.0 dp`) between positive segments. Zero-byte slots return
/// `0.0`. Guarantees the sum of positive widths + gaps equals `total_width`
/// whenever `total_width` can accommodate the segments.
pub fn allocate_bar_segments<const N: usize>(
    total_width: f32,
    gap: f32,
    min_seg: f32,
    bytes: [u64; N],
) -> [f32; N] {
    let mut widths = [0.0f32; N];
    let positive_count = bytes.iter().filter(|&&b| b > 0).count();
    if positive_count == 0 || total_width <= 0.0 {
        return widths;
    }
    let total_gaps = gap * (positive_count.saturating_sub(1) as f32);
    let usable = (total_width - total_gaps).max(0.0);
    if usable <= 0.0 {
        return widths;
    }
    let eff_min = min_seg.min(usable / positive_count as f32);

    let mut locked = [false; N];
    let mut remaining_w = usable;
    for _ in 0..=N {
        let mut unlocked_bytes = 0u128;
        for i in 0..N {
            if bytes[i] > 0 && !locked[i] {
                unlocked_bytes += u128::from(bytes[i]);
            }
        }
        if unlocked_bytes == 0 {
            break;
        }
        let pass_w = remaining_w;
        let mut any_locked = false;
        for i in 0..N {
            if bytes[i] > 0 && !locked[i] {
                let share = pass_w * (bytes[i] as f64 / unlocked_bytes as f64) as f32;
                if share < eff_min {
                    widths[i] = eff_min;
                    locked[i] = true;
                    remaining_w = (remaining_w - eff_min).max(0.0);
                    any_locked = true;
                } else {
                    widths[i] = share;
                }
            }
        }
        if !any_locked {
            break;
        }
    }
    widths
}

/// One disk that holds music.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiskSpace {
    /// How the line names it when there are several: the drive (`C:`) on
    /// Windows, the music folder's name elsewhere.
    pub name: String,
    pub free: u64,
    pub total: u64,
}

impl DiskSpace {
    /// How full the disk is, 0..1.
    pub fn used_fraction(&self) -> f32 {
        if self.total == 0 {
            return 0.0;
        }
        (self.total.saturating_sub(self.free) as f64 / self.total as f64).clamp(0.0, 1.0) as f32
    }
}

impl StorageView {
    /// All the music: the library and the originals.
    pub fn music(&self) -> u64 {
        self.library.saturating_add(self.masters)
    }

    /// «Музыка 41,2 ГБ · свободно 62 ГБ», with each disk's free space
    /// when the music is on several («свободно 62 ГБ (C:) · 410 ГБ (D:)»),
    /// in `loc`.
    pub fn line_in(&self, loc: Locale) -> Option<String> {
        if !self.known {
            return None;
        }
        let mut line = fmt_music_line_in(loc, self.music());
        match self.disks.as_slice() {
            [] => {}
            [one] => line.push_str(&format!(" · {}", fmt_free_phrase_in(loc, one.free))),
            [first, rest @ ..] => {
                line.push_str(&format!(" · {}", fmt_free_disk_in(loc, first.free, &first.name)));
                for d in rest {
                    line.push_str(&format!(" · {} ({})", fmt_free_size_in(loc, d.free), d.name));
                }
            }
        }
        Some(line)
    }

    /// The header line in the active process locale.
    pub fn line(&self) -> Option<String> {
        self.line_in(locale())
    }

    /// The hover text in `loc`: the parts of the music and each disk in full.
    pub fn details_in(&self, loc: Locale) -> String {
        let mut lines = vec![fmt_library_line_in(loc, self.library)];
        if self.masters > 0 {
            lines.push(fmt_originals_line_in(loc, self.masters));
        }
        for d in &self.disks {
            lines.push(fmt_disk_full_in(loc, &d.name, d.free, d.total));
        }
        lines.join("\n")
    }

    /// The hover text in the active process locale.
    pub fn details(&self) -> String {
        self.details_in(locale())
    }
}

/// A size as `loc` writes it: «41,2 ГБ» / "41.2 GB", «820 МБ» / "820 MB",
/// «1,4 ТБ» / "1.4 TB" (a decimal below 100).
pub fn size_in(loc: Locale, bytes: u64) -> String {
    fmt_size_in(loc, bytes)
}

/// Free space, rounder, in `loc`: «62 ГБ» / "62 GB", «7,5 ГБ» / "7.5 GB"
/// (a decimal below 10).
pub fn free_in(loc: Locale, bytes: u64) -> String {
    fmt_free_size_in(loc, bytes)
}

/// A size as Russian writes it: «41,2 ГБ», «820 МБ», «1,4 ТБ» (a decimal
/// below 100).
pub fn size_ru(bytes: u64) -> String {
    size_in(Locale::Ru, bytes)
}

/// Free space as Russian writes it, rounder: «62 ГБ», «7,5 ГБ» (a decimal
/// below 10).
pub fn free_ru(bytes: u64) -> String {
    free_in(Locale::Ru, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    const GB: u64 = 1 << 30;

    #[test]
    fn storage_summary_and_segmented_bar_match_reference_example() {
        const MB: u64 = 1 << 20;
        let mut st = crate::ViewState::default();
        st.downloads.storage = StorageView {
            known: true,
            library: 30 * GB,
            masters: 10 * GB,
            caches: CacheBreakdown {
                known: true,
                covers_bytes: 64 * MB,
                models_bytes: 2 * GB,
                db_bytes: 96 * MB,
                db_reclaimable_bytes: 2 * MB,
                logs_bytes: 12 * MB,
                logs_clearable_bytes: 6 * MB,
                temp_bytes: 20 * MB,
                ..Default::default()
            },
            ..Default::default()
        };
        st.stream_cache_bytes = 240 * MB;
        st.karaoke.cache_bytes = 120 * MB;
        st.karaoke.saved_bytes = 40 * MB;

        // Desktop (includes AI models)
        let desk = StorageSummary::compute(&st, true);
        assert_eq!(desk.music_bytes, 40 * GB);
        assert_eq!(desk.karaoke_reclaimable_bytes, 80 * MB);
        assert_eq!(desk.db_logs_bytes, 108 * MB);
        assert_eq!(desk.db_logs_reclaimable_bytes, 8 * MB);
        assert_eq!(desk.cache_segment_bytes, 444 * MB);
        assert_eq!(desk.total_reclaimable_bytes, 412 * MB);
        assert_eq!(desk.total_bytes, 42 * GB + 552 * MB);
        assert_eq!(desk.reclaimable_categories, 5);

        // Mobile (never includes desktop AI models even if populated)
        let mob = StorageSummary::compute(&st, false);
        assert_eq!(mob.models_bytes, 0);
        assert_eq!(mob.total_bytes, 40 * GB + 552 * MB);
        assert_eq!(mob.total_reclaimable_bytes, 412 * MB);

        // Bar segment allocation: 40 GB music + 300 MB cache on 256 dp width.
        let w = allocate_bar_segments(256.0, 2.0, 6.0, [40 * GB, 0, 0, 300 * MB]);
        assert_eq!(w[1], 0.0);
        assert_eq!(w[2], 0.0);
        assert!((w[3] - 6.0).abs() < 0.01, "small cache segment clamped to 6 dp: {w:?}");
        assert!((w[0] - 248.0).abs() < 0.01, "music takes remaining 248 dp: {w:?}");

        // Extreme ratio: 1 TB music + 2 MB cache + 1 MB DB.
        let extreme = allocate_bar_segments(256.0, 2.0, 6.0, [1024 * GB, 0, MB, 2 * MB]);
        assert!((extreme[2] - 6.0).abs() < 0.01);
        assert!((extreme[3] - 6.0).abs() < 0.01);
        assert!((extreme[0] + extreme[2] + extreme[3] + 4.0 - 256.0).abs() < 0.05);

        // Empty data returns all zeros cleanly without NaN.
        let empty = allocate_bar_segments(256.0, 2.0, 6.0, [0, 0, 0, 0]);
        assert_eq!(empty, [0.0; 4]);

        // Order-independent clamping: locking a small leading segment must not shrink
        // unlocked siblings' proportional shares within the same pass.
        let fwd = allocate_bar_segments(100.0, 0.0, 20.0, [18, 22, 60]);
        let rev = allocate_bar_segments(100.0, 0.0, 20.0, [60, 22, 18]);
        assert!((fwd[0] - 20.0).abs() < 0.01, "small segment clamped: {fwd:?}");
        assert!((fwd[1] - (80.0 * 22.0 / 82.0)).abs() < 0.02, "middle stays proportional: {fwd:?}");
        assert!((fwd[2] - (80.0 * 60.0 / 82.0)).abs() < 0.02, "large stays proportional: {fwd:?}");
        assert!((fwd[0] - rev[2]).abs() < 0.01 && (fwd[1] - rev[1]).abs() < 0.01 && (fwd[2] - rev[0]).abs() < 0.01);
        assert!((fwd.iter().sum::<f32>() - 100.0).abs() < 0.02);
    }

    #[test]
    fn sizes_read_the_russian_way() {
        assert_eq!(size_ru(0), "0 Б");
        assert_eq!(size_ru(GB * 412 / 10), "41,2 ГБ");
        assert_eq!(size_ru(GB * 3), "3 ГБ");
        assert_eq!(size_ru(820 << 20), "820 МБ");
        assert_eq!(size_ru(GB * 1434), "1,4 ТБ");
        assert_eq!(free_ru(GB * 624 / 10), "62 ГБ");
        assert_eq!(free_ru(GB * 75 / 10), "7,5 ГБ");
    }

    #[test]
    fn one_disk_or_several() {
        let mut s = StorageView { library: GB * 30, masters: GB * 112 / 10, ..Default::default() };
        assert_eq!(s.line(), None);
        s.known = true;
        assert_eq!(s.line().as_deref(), Some("Музыка 41,2 ГБ"));
        s.disks = vec![DiskSpace { name: "C:".into(), free: GB * 62, total: GB * 237 }];
        assert_eq!(s.line().as_deref(), Some("Музыка 41,2 ГБ · свободно 62 ГБ"));
        s.disks.push(DiskSpace { name: "D:".into(), free: GB * 410, total: GB * 931 });
        assert_eq!(s.line().as_deref(), Some("Музыка 41,2 ГБ · свободно 62 ГБ (C:) · 410 ГБ (D:)"));
        assert!(s.details().contains("Оригиналы без потерь: 11,2 ГБ"));
        assert!((s.disks[0].used_fraction() - 175.0 / 237.0).abs() < 1e-4);
        assert_eq!(DiskSpace::default().used_fraction(), 0.0);
    }
}
