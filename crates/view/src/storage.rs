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
