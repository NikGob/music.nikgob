//! The spectrum check of a file in the library (the import runs it on its
//! own way in), and what happens to a "lossless" file found transcoded:
//! with `convert_fake_lossless` on it becomes an MP3 that keeps everything
//! its content really has (MP3 320 CBR, V0 for a lower origin), with its
//! tags, cover and lyrics, under the same track; the old file goes to the
//! Trash like any replaced file.
//!
//! MP3 is written by `ffmpeg` (libmp3lame) found on `PATH`; without it a
//! fake stays as it is, honestly labelled. A conversion is undone by
//! [`restore_conversion`]: the original comes back from the Trash.

use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

use nikgob_core::model::{Codec, Source, SourceKind, TrackId, UnixMs};
use nikgob_core::quality::{Mp3Target, QualityCheck, SoundOrigin, Verdict};
use nikgob_library::{Conversion, Library};

use crate::decode::{Feed, PcmSpec, Take, decode_file, decode_file_windows};
use crate::error::{ImportError, Result};
use crate::fsutil;
use crate::sanitize::{long_path, unique_path};
use crate::spectrum::{SpectrumCollector, SpectrumReport};
use crate::tags::{self, R128_REFERENCE_LUFS, REPLAYGAIN_REFERENCE_LUFS};
use crate::trash::trash_file;

/// `(size, mtime in Unix ms)` of a file, what a stored check is matched
/// against: another file at the place is checked again.
pub fn file_stamp(path: &Path) -> Option<(u64, UnixMs)> {
    let m = std::fs::metadata(long_path(path)).ok()?;
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis() as i64);
    Some((m.len(), mtime))
}

/// The stored form of a spectrum report. `made_from`: the report is of
/// the lossless file the source's file was made from; `stamp` is the
/// source's own file.
pub fn check_of(
    report: &SpectrumReport,
    spectrum_db: Option<Vec<f32>>,
    sample_rate: u32,
    made_from: Option<Codec>,
    stamp: Option<(u64, UnixMs)>,
) -> QualityCheck {
    let (file_size, file_mtime) = stamp.unwrap_or_default();
    QualityCheck {
        verdict: report.verdict,
        cutoff_hz: report.cutoff_hz,
        steepness_db: report.steepness_db,
        origin: SoundOrigin::estimate(report.verdict, report.cutoff_hz),
        sample_rate,
        spectrum_db: spectrum_db.unwrap_or_default(),
        made_from,
        file_size,
        file_mtime,
        checked_at: nikgob_library::now_ms(),
    }
}

/// Why a file has no check.
#[derive(Debug)]
pub enum CheckError {
    /// `stop` was set.
    Stopped,
    /// The file could not be opened (missing, locked, a drive not there):
    /// maybe later.
    Unavailable(String),
    /// The file is read but cannot be decoded: not until it changes.
    Undecodable(String),
}

/// Seek to the same full windows the streaming collector would consume.
/// Discard the whole attempt on a short read or inconsistent format.
fn windowed_spectrum(
    path: &Path,
    info: &tags::FileInfo,
    stop: &AtomicBool,
    pace: &mut dyn FnMut(),
) -> Option<(SpectrumCollector, PcmSpec)> {
    use crate::spectrum::{MIN_WINDOWS, WINDOW};

    // A lossy decoder can retain predictor state across window boundaries.
    if !info.codec.is_lossless() {
        return None;
    }
    let rate = info.sample_rate.filter(|&r| r > 0)?;
    let channels = usize::from(info.channels.filter(|&ch| ch > 0)?);
    let hint = info.duration.as_secs_f64();
    if hint <= 0.0 || stop.load(Ordering::Relaxed) {
        return None;
    }
    let mut collector = None;
    let mut expected = 0;
    let mut received = 0;
    let mut valid = true;
    let mut plan = |duration: Option<f64>| {
        let Some(duration) = duration else { return Vec::new() };
        // Use the hint for the stride exactly as in streaming mode, but
        // let the decoder's precise duration decide which windows fit.
        let grid = SpectrumCollector::spans(rate, hint, duration);
        if grid.len() < MIN_WINDOWS || (duration - hint).abs() > 0.1 {
            return Vec::new();
        }
        expected = grid.len() * WINDOW;
        grid
    };
    let spec = decode_file_windows(path, &mut plan, &mut |feed| {
        pace();
        if stop.load(Ordering::Relaxed) {
            return Take::Stop;
        }
        if let Feed::Audio { span, pcm, spec } = feed {
            if spec.sample_rate != rate || spec.channels != channels || span != received / WINDOW {
                valid = false;
                return Take::Stop;
            }
            received += pcm.len() / channels;
            collector.get_or_insert_with(|| SpectrumCollector::new(rate, channels, hint)).push_span(pcm);
        }
        Take::More
    }).ok()?;
    (valid && received == expected).then_some((collector?, spec))
}

/// Checks the file's spectrum. `stop` aborts the decode.
pub fn check_file(path: &Path, stop: &AtomicBool) -> std::result::Result<QualityCheck, CheckError> {
    check_file_paced(path, stop, &mut || {})
}

/// [`check_file`] with `pace` called between the decoded chunks (it may
/// block: a background pass rests there).
pub fn check_file_paced(path: &Path, stop: &AtomicBool, pace: &mut dyn FnMut()) -> std::result::Result<QualityCheck, CheckError> {
    if stop.load(Ordering::Relaxed) {
        return Err(CheckError::Stopped);
    }
    let stamp = file_stamp(path).ok_or_else(|| CheckError::Unavailable(format!("{}: not found", path.display())))?;
    let info = tags::probe_info(path).ok();
    let fast = info.as_ref().and_then(|i| windowed_spectrum(path, i, stop, pace));
    if stop.load(Ordering::Relaxed) {
        return Err(CheckError::Stopped);
    }
    if let Some((collector, spec)) = fast {
        let (report, levels) = collector.finish_with_levels();
        return Ok(check_of(&report, levels, spec.sample_rate, None, Some(stamp)));
    }
    let hint = info.map(|i| i.duration).unwrap_or_default();
    let mut collector: Option<SpectrumCollector> = None;
    let mut sink = |chunk: &[f32], spec: PcmSpec| -> ControlFlow<()> {
        pace();
        if stop.load(Ordering::Relaxed) {
            return ControlFlow::Break(());
        }
        collector
            .get_or_insert_with(|| SpectrumCollector::new(spec.sample_rate, spec.channels, hint.as_secs_f64()))
            .push(chunk);
        ControlFlow::Continue(())
    };
    let decoded = decode_file(path, &mut sink);
    if stop.load(Ordering::Relaxed) {
        return Err(CheckError::Stopped);
    }
    let spec = match decoded {
        Ok(spec) => spec,
        Err(e @ ImportError::Io { .. }) => return Err(CheckError::Unavailable(e.to_string())),
        Err(e) => return Err(CheckError::Undecodable(e.to_string())),
    };
    let collector = collector.ok_or_else(|| CheckError::Undecodable("no audio".into()))?;
    let (report, levels) = collector.finish_with_levels();
    Ok(check_of(&report, levels, spec.sample_rate, None, Some(stamp)))
}

/// `ffmpeg -c:a libmp3lame`.
#[derive(Clone, Debug)]
pub struct Mp3Encoder {
    exe: PathBuf,
}

impl Mp3Encoder {
    /// Looks for `ffmpeg` on `PATH`.
    pub fn find() -> Option<Self> {
        crate::encode::FfmpegEncoder::find_exe().map(|exe| Self { exe })
    }

    pub fn with_exe(exe: impl Into<PathBuf>) -> Self {
        Self { exe: exe.into() }
    }

    /// Writes the audio of `src` as an untagged MP3 at `dst`.
    pub fn encode(&self, src: &Path, dst: &Path, target: Mp3Target) -> Result<()> {
        let quality: &[&str] = match target {
            Mp3Target::Cbr320 => &["-b:a", "320k"],
            Mp3Target::V0 => &["-q:a", "0"],
        };
        let mut cmd = Command::new(&self.exe);
        cmd.args(["-nostdin", "-v", "error", "-y", "-i"])
            .arg(long_path(src))
            .args(["-map", "0:a:0", "-vn", "-map_metadata", "-1", "-c:a", "libmp3lame"])
            .args(quality)
            .args(["-f", "mp3"])
            .arg(long_path(dst))
            .stdin(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            // No console window flashing up from a windowed app.
            cmd.creation_flags(0x0800_0000);
        }
        let output = cmd
            .output()
            .map_err(|e| ImportError::Encode(format!("cannot run ffmpeg: {e}")))?;
        if !output.status.success() {
            let _ = fsutil::remove_file(dst);
            return Err(ImportError::Encode(format!(
                "ffmpeg failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(())
    }
}

/// Loudness the tags of a file carry, for writing it into another format.
fn loudness_of(t: &tags::TagSet) -> Option<f64> {
    t.loudness_lufs
        .or_else(|| t.r128_track_gain.map(|q8| R128_REFERENCE_LUFS - f64::from(q8) / 256.0))
        .or_else(|| t.replaygain_track_gain_db.map(|db| REPLAYGAIN_REFERENCE_LUFS - f64::from(db)))
}

/// Whether a check calls for converting the source: a lossless file whose
/// content is lossy.
pub fn is_fake(codec: &Codec, check: &QualityCheck) -> bool {
    codec.is_lossless() && check.made_from.is_none() && check.verdict == Verdict::Transcoded
}

/// Converts the fake lossless file of `src` to MP3 next to it (same name,
/// `.mp3`), with its tags, cover and lyrics, as a new source of the same
/// track keeping its score; the old file and source go to the Trash, the
/// `.lrc` follows, and the check moves to the new source marked as made
/// from the old codec. Returns the new source.
pub fn convert_fake(
    lib: &Library,
    trash_dir: &Path,
    encoder: &Mp3Encoder,
    src: &Source,
    check: &QualityCheck,
) -> Result<Source> {
    if src.kind != SourceKind::LocalFile || !is_fake(&src.codec, check) {
        return Err(ImportError::Other(format!("{} is not a fake lossless file", src.locator)));
    }
    let path = PathBuf::from(&src.locator);
    let dir = path
        .parent()
        .ok_or_else(|| ImportError::Other(format!("{} has no folder", path.display())))?;
    let (mut set, _) = tags::read_tags(&path)?;
    set.track_id = Some(src.track_id);
    set.loudness_lufs = loudness_of(&set);
    let tmp = dir.join(format!(".{}.nikgob-tmp.mp3", TrackId::new()));
    let made = encoder
        .encode(&path, &tmp, Mp3Target::for_origin(check.origin))
        .and_then(|()| tags::write_tags(&tmp, &set));
    if let Err(e) = made {
        let _ = fsutil::remove_file(&tmp);
        return Err(e);
    }
    let dest = unique_path(&path.with_extension("mp3"));
    if let Err(e) = fsutil::move_file(&tmp, &dest) {
        let _ = fsutil::remove_file(&tmp);
        return Err(e);
    }
    let undo_dest = |e: ImportError| {
        let _ = fsutil::remove_file(&dest);
        e
    };
    let info = tags::probe_info(&dest).map_err(undo_dest)?;
    let hash = fsutil::hash_file(&dest).map_err(undo_dest)?;
    let size = fsutil::file_size(&dest).map_err(undo_dest)?;
    let trashed = trash_file(trash_dir, &path).map_err(undo_dest)?;
    let trashed_at = trashed.to_string_lossy().into_owned();

    let mut new = Source::new(src.track_id, SourceKind::LocalFile, dest.to_string_lossy().into_owned(), info.codec);
    new.bitrate = info.bitrate_kbps;
    new.sample_rate = info.sample_rate;
    new.bit_depth = None;
    new.quality_score = src.quality_score;
    new.file_hash = Some(hash);
    new.size_bytes = Some(size);
    new.origin = src.origin.clone();
    // Put the old file back; the new one goes.
    let undo_files = || {
        if let Err(e) = fsutil::move_file(&trashed, &path) {
            log::warn!("cannot restore {} from Trash: {e}", path.display());
        }
        let _ = fsutil::remove_file(&dest);
    };
    let new = match lib.add_source(&new) {
        Ok(n) => n,
        Err(e) => {
            undo_files();
            return Err(e.into());
        }
    };
    // The new row would point at a file that is gone.
    let forget_new = || {
        if let Err(f) = lib.forget_source(new.id) {
            log::warn!("the row of {} stays: {f}", dest.display());
        }
    };
    // The check moves to the MP3 marked as made from the original before
    // the original's row goes to the Trash: it is what finds the
    // conversion to take back («Вернуть FLAC»), so a conversion it could
    // not be stored for is no conversion at all.
    let moved = QualityCheck {
        made_from: Some(src.codec.clone()),
        ..check.clone()
    };
    let moved = match file_stamp(&dest) {
        Some((file_size, file_mtime)) => QualityCheck { file_size, file_mtime, ..moved },
        None => moved,
    };
    if let Err(e) = lib.put_quality_check(new.id, &moved) {
        log::warn!("the check of {} cannot be stored, the conversion is undone: {e}", dest.display());
        forget_new();
        undo_files();
        return Err(e.into());
    }
    if let Err(e) = lib.trash_source(src.id, Some(&trashed_at)) {
        forget_new();
        undo_files();
        return Err(e.into());
    }
    let lrc = path.with_extension("lrc");
    let new_lrc = dest.with_extension("lrc");
    if lrc != new_lrc && long_path(&lrc).exists() {
        let _ = fsutil::move_file(&lrc, &new_lrc);
    }
    log::info!("fake lossless {} converted to {}", path.display(), dest.display());
    Ok(new)
}

/// Undoes a conversion: the original lossless file comes back from the
/// Trash to its place and plays again (the same track, so its likes, plays,
/// playlists and lyrics stay), the MP3 goes to the Trash, and the original
/// is never offered as an MP3 again. Its rank is what its check says now
/// (a cut no encoder makes is no verdict, see
/// [`nikgob_core::quality::plausible`]).
pub fn restore_conversion(lib: &Library, trash_dir: &Path, c: &Conversion) -> Result<()> {
    // Restored already (by hand, or an earlier run): nothing to do.
    match lib.get_source(c.original)? {
        Some(s) if s.trashed_at.is_none() => return Ok(()),
        None => return Ok(()),
        Some(_) => {}
    }
    let original = PathBuf::from(&c.original_locator);
    let in_trash = PathBuf::from(&c.trash_path);
    if !long_path(&in_trash).exists() {
        return Err(ImportError::Other(format!("{} is not in the Trash any more", in_trash.display())));
    }
    if long_path(&original).exists() {
        return Err(ImportError::Other(format!("{} is taken", original.display())));
    }
    // The MP3 goes to the Trash first: whatever fails after it is undone
    // step by step, so the track never plays two live files and a failed
    // undo can be tried again.
    let mp3 = PathBuf::from(&c.mp3_locator);
    let mp3_trash = if long_path(&mp3).exists() { Some(trash_file(trash_dir, &mp3)?) } else { None };
    let mp3_files_back = |e: ImportError| {
        if let Some(t) = &mp3_trash
            && let Err(m) = fsutil::move_file(t, &mp3)
        {
            log::warn!("cannot put {} back from the Trash: {m}", mp3.display());
        }
        e
    };
    let mp3_trash_path = mp3_trash.as_ref().map(|t| t.to_string_lossy().into_owned());
    lib.trash_source(c.mp3, mp3_trash_path.as_deref()).map_err(|e| mp3_files_back(e.into()))?;
    let mp3_back = |e: ImportError| {
        if let Err(m) = lib.restore_source(c.mp3) {
            log::warn!("the row of {} stays in the Trash: {m}", mp3.display());
        }
        mp3_files_back(e)
    };
    if let Some(dir) = original.parent() {
        fsutil::create_dir_all(dir).map_err(|e| mp3_back(e))?;
    }
    fsutil::move_file(&in_trash, &original).map_err(|e| mp3_back(e))?;
    let put_back = |e: ImportError| {
        if let Err(m) = fsutil::move_file(&original, &in_trash) {
            log::warn!("cannot put {} back into the Trash: {m}", original.display());
        }
        mp3_back(e)
    };
    let src = lib.restore_source(c.original).map_err(|e| put_back(e.into()))?;
    let check = lib.quality_check(c.original).ok().flatten();
    let rank = match &check {
        Some(q) if nikgob_core::quality::plausible(q.verdict, q.cutoff_hz) == Verdict::Transcoded => {
            nikgob_core::quality::fake_score(q.origin, q.cutoff_hz)
        }
        _ => nikgob_core::model::quality_score(&src.codec, src.bitrate, src.sample_rate, src.bit_depth, false),
    };
    if let Err(e) = lib.set_source_score(src.id, rank) {
        log::warn!("ranking {}: {e}", original.display());
    }
    if check.is_some() && let Err(e) = lib.set_quality_keep(src.id, true) {
        log::warn!("keeping {}: {e}", original.display());
    }
    // The lyrics file went along with the MP3 when its name differed.
    let lrc = mp3.with_extension("lrc");
    let back = original.with_extension("lrc");
    if lrc != back && long_path(&lrc).exists() && !long_path(&back).exists() {
        let _ = fsutil::move_file(&lrc, &back);
    }
    log::info!("{} is back from the Trash, {} went there", original.display(), mp3.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use nikgob_core::model::{ArtistCredit, Track};

    use super::*;

    #[test]
    fn sought_windows_match_streaming_and_honor_cancellation() {
        use crate::encode::testwav::{sine, write_flac, write_wav};

        let dir = tempfile::tempdir().unwrap();
        let wav = dir.path().join("windows.wav");
        let path = dir.path().join("windows.flac");
        let rate = 44_100;
        let samples = sine(997.0, rate, 10.0, 0.5, 1);
        write_wav(&wav, &samples, rate, 1);
        write_flac(&path, &samples, rate, 1);
        let stop = AtomicBool::new(false);
        for file in [&wav, &path] {
            let info = tags::probe_info(file).unwrap();
            let (fast, _) = windowed_spectrum(file, &info, &stop, &mut || {}).unwrap();
            let mut full = SpectrumCollector::new(rate, 1, info.duration.as_secs_f64());
            decode_file(file, &mut |pcm, _| {
                full.push(pcm);
                ControlFlow::Continue(())
            }).unwrap();
            assert_eq!(fast.windows(), 4);
            assert_eq!(fast.levels_db(), full.levels_db());
        }
        let res = check_file_paced(&path, &stop, &mut || stop.store(true, Ordering::Relaxed));
        assert!(matches!(res, Err(CheckError::Stopped)));
    }

    fn check(made_from: Option<Codec>) -> QualityCheck {
        QualityCheck {
            verdict: Verdict::Transcoded,
            cutoff_hz: 16_000.0,
            steepness_db: 60.0,
            origin: SoundOrigin::estimate(Verdict::Transcoded, 16_000.0),
            sample_rate: 44_100,
            spectrum_db: Vec::new(),
            made_from,
            file_size: 1,
            file_mtime: 1,
            checked_at: 1,
        }
    }

    /// A FLAC turned into an MP3: the FLAC in the Trash, the MP3 live.
    fn converted() -> (tempfile::TempDir, Library, Conversion, PathBuf, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let track = lib.upsert_track(&Track::new("Молли", ArtistCredit::single("Пошлая Молли", None))).unwrap();
        let music = dir.path().join("Music");
        std::fs::create_dir_all(&music).unwrap();
        let trash = dir.path().join("Trash");
        let flac_path = music.join("07 - Молли.flac");
        std::fs::write(&flac_path, b"flac").unwrap();
        let flac = lib
            .add_source(&Source::new(track.id, SourceKind::LocalFile, flac_path.to_string_lossy(), Codec::Flac))
            .unwrap();
        lib.put_quality_check(flac.id, &check(None)).unwrap();
        let mp3_path = music.join("07 - Молли.mp3");
        std::fs::write(&mp3_path, b"mp3").unwrap();
        let mp3 = lib
            .add_source(&Source::new(track.id, SourceKind::LocalFile, mp3_path.to_string_lossy(), Codec::Mp3))
            .unwrap();
        lib.put_quality_check(mp3.id, &check(Some(Codec::Flac))).unwrap();
        let in_trash = trash_file(&trash, &flac_path).unwrap();
        lib.trash_source(flac.id, Some(&in_trash.to_string_lossy())).unwrap();
        let c = lib.conversions().unwrap().into_iter().next().expect("the conversion");
        (dir, lib, c, trash, mp3_path)
    }

    #[test]
    fn an_undo_brings_the_original_back_and_trashes_the_mp3() {
        let (_dir, lib, c, trash, mp3_path) = converted();
        restore_conversion(&lib, &trash, &c).unwrap();
        assert!(Path::new(&c.original_locator).exists());
        assert!(!mp3_path.exists());
        assert!(lib.get_source(c.original).unwrap().unwrap().trashed_at.is_none());
        assert!(lib.get_source(c.mp3).unwrap().unwrap().trashed_at.is_some());
        assert!(lib.conversions().unwrap().is_empty());
    }

    /// The original cannot come back (its folder cannot be made): the MP3
    /// stays live and in its place, and the undo can be tried again.
    #[test]
    fn a_failed_undo_leaves_the_mp3_playing_and_can_be_tried_again() {
        let (dir, lib, mut c, trash, mp3_path) = converted();
        let blocker = dir.path().join("a file, not a folder");
        std::fs::write(&blocker, b"x").unwrap();
        c.original_locator = blocker.join("07 - Молли.flac").to_string_lossy().into_owned();
        assert!(restore_conversion(&lib, &trash, &c).is_err());
        assert!(mp3_path.exists(), "the MP3 is back in its place");
        assert!(lib.get_source(c.mp3).unwrap().unwrap().trashed_at.is_none());
        assert!(lib.get_source(c.original).unwrap().unwrap().trashed_at.is_some());
        assert!(Path::new(&c.trash_path).exists(), "the original waits in the Trash");
        assert_eq!(lib.conversions().unwrap().len(), 1, "still undoable");
    }

    /// Another FLAC of the same track went to the Trash after the
    /// conversion: «Вернуть FLAC» still pairs the MP3 with the FLAC it was
    /// made from (at its name), and the exact pair is found by its ids.
    #[test]
    fn a_later_trashed_flac_of_the_track_is_not_taken_for_the_original() {
        let (dir, lib, c, trash, _mp3_path) = converted();
        let live = dir.path().join("Music").join("Молли (live).flac");
        std::fs::write(&live, b"live").unwrap();
        let other = lib
            .add_source(&Source::new(c.track_id, SourceKind::LocalFile, live.to_string_lossy(), Codec::Flac))
            .unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let in_trash = trash_file(&trash, &live).unwrap();
        lib.trash_source(other.id, Some(&in_trash.to_string_lossy())).unwrap();
        let all = lib.conversions().unwrap();
        assert_eq!(all.len(), 1);
        assert_eq!((all[0].mp3, all[0].original), (c.mp3, c.original));
        let exact = lib.conversion(c.mp3, c.original).unwrap().expect("the pair");
        assert_eq!(exact.trash_path, c.trash_path);
        assert!(lib.conversion(c.mp3, other.id).unwrap().is_some(), "any trashed pair of the track is answered");
        restore_conversion(&lib, &trash, &exact).unwrap();
        assert!(Path::new(&c.original_locator).exists());
        assert!(in_trash.exists() && !live.exists(), "the other FLAC stays in the Trash");
        assert!(lib.conversion(c.mp3, c.original).unwrap().is_none(), "taken back");
    }
}
