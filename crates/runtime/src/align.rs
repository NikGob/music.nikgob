//! The lyrics aligner's thread: it checks the
//! playing track's texts against its recording as soon as their lookups
//! settle, makes the timing the user asks for under the lyrics, goes
//! through the whole library in the background when that is on (every
//! text checked, word timing made, a text heard from scratch where there
//! is none), and downloads the models on first use.
//!
//! One thread at the lowest priority with one [`Aligner`]; the user's jobs
//! go first, and a background track gives way the moment one comes or a
//! game is in front; the pass rests between tracks ([`crate::quiet`]). Every
//! result goes to the library (`lyrics_align`, the heard text into
//! `lyrics_text`), so nothing is made twice; the worker hears of it as
//! [`Msg`].

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender};
use nikgob_align::catalog::{self, DOWNLOAD_DISK_RESERVE_BYTES, ModelId, ModelState};
use nikgob_align::deep::Deep;
use nikgob_align::fit::Fit;
pub(crate) use nikgob_align::fit::{Timing, plain_lines};
use nikgob_align::pipeline::{Route, fallback};
use nikgob_align::{Aligner, Catalog, Device, Error, GpuOwner, Prepared, Stage, gpu_arbiter};
use nikgob_core::i18n::{Locale, activity_in};
use nikgob_core::lyrics::{LyricLine, LyricsSource, LyricsSync};
use nikgob_core::model::{SourceKind, TrackId, score};
use nikgob_library::{AlignCounts, AlignedLyrics, Library};
use nikgob_view as v;

use crate::Worker;
use crate::import::Internal;
use crate::lyrics::{Aligned, Place, Text};

/// Who made a row: a new aligner or new rules go through the library again,
/// and the playing song's texts are checked again (timing the user kept
/// stays). `align-3`: words end where the voice ends (never past the
/// source's end of their line or into a silent tail) and last while the
/// voice holds them, and a silent window is no longer raised into noise.
/// `align-4`: words timed by a second pass that keeps each line within its
/// source times, lets voice the text lacks go between lines, times hums
/// by the voice, never lets lines overlap and adds lines sung once more.
/// `align-5`: a word is not split over a stretch without voice.
/// `align-8`: a word squeezed to almost nothing takes a fair share, and a
/// sung «а» may stand for a written unstressed «о».
pub(crate) const MADE_BY: &str = "align-8";
/// A text the recording spells at least this well (over chance) is this
/// song's.
pub(crate) const FITS: f32 = 0.08;
/// Or its letters are heard where they are put this much over chance (MMS
/// on English songs: right texts 0.58–0.94, other songs' texts 0.44–0.62).
pub(crate) const HEARD: f32 = 0.6;
/// The same for the English aligner: right 0.63–0.98, others 0.11–0.40.
pub(crate) const HEARD_EN: f32 = 0.5;
/// The same for the Japanese aligner, which is unsure of every sung
/// character: right texts 0.12–0.37, others 0.00–0.03.
pub(crate) const HEARD_JA: f32 = 0.07;
/// A failed track is tried again after a week.
const RETRY_MS: i64 = 7 * 86_400_000;
/// Models stay loaded this long without work after a timing asked for
/// under the lyrics (an aligner and its few hundred megabytes, on the GPU
/// about two gigabytes charged to the process; the separator and Whisper
/// go after each use). An automatic job frees them at once
/// ([`Thread::wants_free`]).
const KEEP_LOADED: Duration = Duration::from_secs(25);
/// The library pass looks for the heavy jobs' turn again this often while
/// another heavy job holds it.
const HEAVY_RETRY: Duration = Duration::from_secs(5);
/// CPU threads of the models (capped at 2 so normal-priority ONNX intra-op
/// workers never starve UI rendering during playback).
const THREADS: usize = 2;
/// How often, and how many times a round, the check of a clip looks for
/// its whole audio in the stream cache (it is there once the download
/// ends); rounds go on while the clip is the current track.
const CLIP_AUDIO_EVERY: Duration = Duration::from_secs(3);
const CLIP_AUDIO_TRIES: u32 = 10;

/// What the end of a round of looking for a clip's cached audio leads to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipAudioNext {
    /// Checked from the file.
    Check,
    /// Another round: the clip still plays, its download is not done.
    Again,
    /// The check is dropped (another song is current, or the clip's texts
    /// changed and were asked again).
    Drop,
}

/// [`ClipAudioNext`] for `track`: whether it is the current track, its
/// texts are still the ones asked, and the file came.
pub(crate) fn clip_audio_next(current: bool, still_asked: bool, cached: bool) -> ClipAudioNext {
    match (current && still_asked, cached) {
        (false, _) => ClipAudioNext::Drop,
        (true, true) => ClipAudioNext::Check,
        (true, false) => ClipAudioNext::Again,
    }
}

/// One text to check.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AlignText {
    pub(crate) source: LyricsSource,
    pub(crate) lines: Vec<LyricLine>,
    /// Its line starts are real times.
    pub(crate) timed: bool,
    pub(crate) hash: String,
}

/// What a finished job was, for whether its models stay ([`Thread::wants_free`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Done {
    /// The playing song's check or a track of the library pass.
    Automatic,
    /// A timing the user asked for under the lyrics.
    Asked,
    /// Anything that loads no model (a download, a part removed).
    Other,
}

/// Whether `asked` holds a job that aligns (and would take the models as
/// they are), not only downloads.
fn aligning_waits(asked: &VecDeque<Req>) -> bool {
    asked.iter().any(|r| matches!(r, Req::Check { .. } | Req::Craft { .. }))
}

/// The log line of one job: what it was, for which track, how it ended,
/// how long it took (it started that long before the line) and where the
/// models ran.
pub(crate) fn job_line(what: &str, track: TrackId, took: Duration, device: Device, deep: bool, outcome: &str) -> String {
    let on = match device {
        Device::Gpu => "the GPU",
        Device::Cpu => "the CPU",
    };
    format!("align: {what} of track {track}: {outcome}, {:.1} s on {on}{}", took.as_secs_f32(), if deep { ", deep" } else { "" })
}

/// What the thread is told.
pub(crate) enum Req {
    /// Check these texts of a track (the playing one); `recognise`: hear a
    /// text from scratch when none fits.
    Check { track: TrackId, path: PathBuf, texts: Vec<AlignText>, recognise: bool },
    /// Make timing for one text (asked under the lyrics); `temp`: the
    /// audio was fetched from a stream for this and goes after it. `seq`
    /// numbers the asks ([`AlignService::cancel_crafts`]). `deep`: deep
    /// mode for this timing only, whatever [`Settings::deep`] says (the
    /// jobs after it go as the settings say again).
    Craft { track: TrackId, path: PathBuf, text: AlignText, target: LyricsSync, deep: bool, temp: bool, seq: u64 },
    /// A part asked for in Settings: it goes ahead of the jobs waiting
    /// (after the parts asked before it) and shows as waiting until then
    /// ([`AlignService::download`]).
    Download(ModelId),
    Remove(ModelId),
    Settings(Settings),
    Playing(bool),
    /// Sent by the process-wide [`GpuArbiter`] evictor when another subsystem
    /// needs the GPU and the aligner holds a resident DirectML session.
    UnloadGpu,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Settings {
    pub(crate) gpu: bool,
    pub(crate) words_all: bool,
    pub(crate) recognise: bool,
    pub(crate) separate: bool,
    pub(crate) models_auto: bool,
    /// «Глубокое создание субтитров».
    pub(crate) deep: bool,
    /// The setting to keep processed texts, even failed ones.
    pub(crate) keep_misfits: bool,
    /// The worker's UI language: the thread has no prefs of its own, and
    /// the global locale is not its to read.
    pub(crate) locale: Locale,
}

impl Settings {
    pub(crate) fn of(p: &v::Prefs) -> Self {
        Self {
            gpu: p.lyrics_gpu,
            words_all: p.lyrics_words_all,
            recognise: p.lyrics_recognize,
            separate: p.lyrics_separate,
            models_auto: p.lyrics_models_auto,
            deep: p.lyrics_deep,
            keep_misfits: p.lyrics_keep_misfits,
            locale: p.resolved_locale(),
        }
    }

    /// What deep mode adds with these settings.
    pub(crate) fn deep(&self) -> Deep {
        if self.deep { Deep::CHOSEN } else { Deep::OFF }
    }
}

/// What the thread tells the worker.
pub(crate) enum Msg {
    Models(Vec<v::AlignModel>),
    Job(Option<v::AlignJob>),
    /// A track's texts were checked (rows as stored), and maybe a text heard.
    Checked { track: TrackId, rows: Vec<AlignedLyrics>, heard: Option<Vec<LyricLine>> },
    /// A track's check was dropped for a newer song's (skipped past):
    /// its texts stay unchecked, to be checked when it plays again.
    CheckDropped(TrackId),
    Crafted { track: TrackId, source: LyricsSource, result: Result<Vec<LyricLine>, String> },
    /// A stream's audio was fetched to make timing from.
    StreamAudio { track: TrackId, source: LyricsSource, target: LyricsSync, deep: bool, result: Result<PathBuf, String> },
    /// A text went onto the computer («Сохранить текст»), as read back.
    Kept { track: TrackId, result: Result<Text, String> },
    /// The user's own text went onto the computer, as read back.
    KeptOwn { track: TrackId, result: Result<Text, String> },
    /// A stream was saved as a file for its text («Песню и текст»).
    SongSaved { track: TrackId, result: Result<PathBuf, String> },
    /// The cached audio of a clip whose texts wait for the check (`None`:
    /// it did not come).
    ClipAudio { track: TrackId, path: Option<PathBuf>, texts: Vec<AlignText> },
    Counts(AlignCounts),
    Device(bool),
    Error(String),
}

/// The worker's handle on the thread.
#[derive(Default)]
pub(crate) struct AlignService {
    tx: Option<Sender<Req>>,
    stop: Arc<AtomicBool>,
    /// Timing asked for up to this [`Req::Craft`] `seq` was called off.
    cancel: Arc<AtomicU64>,
    /// The `seq` of the last [`Req::Craft`] sent.
    crafts: u64,
    /// How many [`Req::Check`]s were sent: a newer one calls off the
    /// check under way (only the playing song's is wanted).
    checks: Arc<AtomicU64>,
    /// Bumped whenever deep mode is turned off or the GPU toggle changes so
    /// any active job aborts at its next chunk and unloads models promptly.
    settings_rev: Arc<AtomicU64>,
    /// Last `(deep, gpu)` settings pushed to the aligner thread.
    last_deep_gpu: Option<(bool, bool)>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// The parts asked for in Settings that wait for the job under way:
    /// the parts list shows them as coming.
    waiting: Arc<Mutex<Vec<ModelId>>>,
    pub(crate) catalog: Option<Catalog>,
    /// The tracks whose check is on its way (and their texts' hashes).
    pub(crate) asked: HashMap<TrackId, Vec<String>>,
    /// Lyrics tags to write once their file is not playing.
    pub(crate) tag_later: HashMap<TrackId, (PathBuf, crate::lyrics_keep::Keep)>,
    /// Texts to keep next to a stream's file once it is imported.
    pub(crate) after_import: HashMap<TrackId, crate::lyrics_keep::Keep>,

    /// Stream audio saved for that, to delete once imported.
    pub(crate) saved_audio: HashMap<PathBuf, TrackId>,
    /// The user's own texts sent to the Trash («Вернуть найденный»): where
    /// each went and where it lay, for the undo.
    pub(crate) own_trashed: HashMap<TrackId, (PathBuf, PathBuf)>,
}

impl AlignService {
    pub(crate) fn start(&mut self, lib: Library, root: PathBuf, models: PathBuf, settings: Settings, tx: Sender<Internal>, start: Duration) {
        if self.tx.is_some() {
            return;
        }
        let (req_tx, req_rx) = crossbeam_channel::unbounded();
        let stop = self.stop.clone();
        let cancel = self.cancel.clone();
        let checks = self.checks.clone();
        let settings_rev = self.settings_rev.clone();
        let waiting = self.waiting.clone();
        let catalog = Catalog::new(models);
        self.catalog = Some(catalog.clone());
        self.last_deep_gpu = Some((settings.deep, settings.gpu));
        let evict_tx = req_tx.clone();
        gpu_arbiter().register_evictor(
            GpuOwner::Align,
            Arc::new(move || {
                if evict_tx.send(Req::UnloadGpu).is_err() {
                    gpu_arbiter().mark_unloaded(GpuOwner::Align);
                }
            }),
        );
        let spawned = std::thread::Builder::new().name("nikgob-align".into()).spawn(move || {
            crate::quiet::lower_priority();
            let _ = catalog.cleanup_stale();
            let mut t = Thread::new(lib, root, catalog, settings, tx, req_rx, stop, start);
            t.cancel = cancel;
            t.checks = checks;
            t.settings_rev = settings_rev;
            t.waiting = waiting;
            t.run();
        });
        match spawned {
            Ok(h) => {
                self.tx = Some(req_tx);
                self.thread = Some(h);
            }
            Err(e) => {
                gpu_arbiter().unregister(GpuOwner::Align);
                log::warn!("align: cannot start: {e}");
            }
        }
    }

    pub(crate) fn send(&self, req: Req) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(req);
        }
    }

    pub(crate) fn running(&self) -> bool {
        self.tx.is_some()
    }

    /// Asks for a part from Settings; false when it waits already (or the
    /// thread is not there). It shows as coming at once, and every part
    /// asked comes, one after another, before the jobs waiting.
    pub(crate) fn download(&self, id: ModelId) -> bool {
        if !self.running() {
            return false;
        }
        {
            let mut w = lock(&self.waiting);
            if w.contains(&id) {
                return false;
            }
            w.push(id);
        }
        self.send(Req::Download(id));
        true
    }

    /// Asks for the playing song's check; one asked before it is called off.
    pub(crate) fn check(&self, req: Req) {
        self.checks.fetch_add(1, Ordering::Relaxed);
        self.send(req);
    }

    /// The `seq` for the next [`Req::Craft`].
    pub(crate) fn next_craft(&mut self) -> u64 {
        self.crafts += 1;
        self.crafts
    }

    /// Calls off every timing asked for so far: one being made stops at
    /// its next step (a download too), queued ones are dropped, and none
    /// of them reports back.
    pub(crate) fn cancel_crafts(&self) {
        self.cancel.store(self.crafts, Ordering::Relaxed);
    }

    /// Aborts any active alignment/craft job immediately (used when disabling
    /// deep mode or switching the GPU toggle so GPU load & VRAM drop at once).
    pub(crate) fn cancel_active_for_settings(&self) {
        self.settings_rev.fetch_add(1, Ordering::Relaxed);
        self.cancel.store(self.crafts, Ordering::Relaxed);
        self.checks.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        gpu_arbiter().unregister(GpuOwner::Align);
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(Req::UnloadGpu);
        }
        if let Some(h) = self.thread.take() {
            let deadline = Instant::now() + Duration::from_secs(5);
            while !h.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
            if h.is_finished() {
                let _ = h.join();
            } else {
                log::warn!("align: still busy at shutdown");
            }
        }
    }
}

impl Drop for AlignService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the parts list shows as downloading: the parts under way with
/// their share, and the parts asked for that wait their turn (none yet).
fn shares(downloading: &HashMap<ModelId, f32>, waiting: &Mutex<Vec<ModelId>>) -> HashMap<ModelId, f32> {
    let mut all = downloading.clone();
    for id in lock(waiting).iter() {
        all.entry(*id).or_insert(0.0);
    }
    all
}

/// The models a part list shows, with their labels.
pub(crate) fn label(id: ModelId, loc: Locale) -> &'static str {
    let s = activity_in(loc);
    match id {
        ModelId::Runtime => s.model_runtime,
        ModelId::Separator => s.model_separator,
        ModelId::AlignerRu => s.model_aligner_ru,
        ModelId::AlignerJa => s.model_aligner_ja,
        ModelId::AlignerEn => s.model_aligner_en,
        ModelId::AlignerMms => s.model_aligner_mms,
        ModelId::Whisper => s.model_whisper,
        ModelId::SeparatorDeep => s.model_separator_deep,
        ModelId::AlignerRuDeep => s.model_aligner_ru_deep,
        ModelId::AlignerSung => s.model_aligner_sung,
        ModelId::SoundEffnet => s.model_sound_effnet,
    }
}

pub(crate) fn key(id: ModelId) -> &'static str {
    match id {
        ModelId::Runtime => "runtime",
        ModelId::Separator => "separator",
        ModelId::AlignerRu => "ru",
        ModelId::AlignerJa => "ja",
        ModelId::AlignerEn => "en",
        ModelId::AlignerMms => "mms",
        ModelId::Whisper => "whisper",
        ModelId::SeparatorDeep => "separator-deep",
        ModelId::AlignerRuDeep => "ru-deep",
        ModelId::AlignerSung => "sung",
        ModelId::SoundEffnet => "sound",
    }
}

pub(crate) fn id_of(key_: &str) -> Option<ModelId> {
    catalog::ALL.iter().map(|s| s.id).find(|id| key(*id) == key_)
}

/// The parts as the settings list them.
pub(crate) fn models_view(catalog: &Catalog, downloading: &HashMap<ModelId, f32>, loc: Locale) -> Vec<v::AlignModel> {
    catalog::ALL
        .iter()
        .map(|s| v::AlignModel {
            key: key(s.id).to_owned(),
            label: label(s.id, loc).to_owned(),
            size: s.size(),
            state: match (downloading.get(&s.id), catalog.state(s.id)) {
                (Some(f), _) => v::ModelState::Downloading(*f),
                (None, ModelState::Ready) => v::ModelState::Ready,
                _ => v::ModelState::Missing,
            },
        })
        .collect()
}

/// Whether a checked text is this recording's: the recording spells it
/// better than chance ([`FITS`]), or its letters are heard where the path
/// puts them well over chance ([`HEARD`]), or its own line times sit on
/// the voice (one steady offset), which a stranger's text never does.
pub(crate) fn fits(f: &Fit) -> bool {
    let heard = match f.aligner {
        Some(ModelId::AlignerJa) => HEARD_JA,
        Some(ModelId::AlignerEn) => HEARD_EN,
        _ => HEARD,
    };
    f.spelled >= FITS || f.heard >= heard || matches!(f.timing, Timing::Fits | Timing::Shifted)
}

/// A checked text as the library keeps it. The word timing of a text that
/// does not fit is kept too when `keep_misfits` (the setting to keep
/// processed texts, even failed ones): never made again, synced; never
/// shown as fitting.
pub(crate) fn row_of(text: &AlignText, fit: Option<&Fit>, keep_misfits: bool) -> AlignedLyrics {
    let fits = fit.is_some_and(fits);
    AlignedLyrics {
        source: text.source.key().to_owned(),
        text_hash: text.hash.clone(),
        fit: fit.map_or(0.0, |f| f.spelled),
        timing: match fit.map(|f| f.timing) {
            Some(Timing::Fits) => "fits",
            Some(Timing::Shifted) => "shifted",
            Some(Timing::Elsewhere) => "elsewhere",
            _ => "none",
        }
        .to_owned(),
        offset_ms: fit.map_or(0, |f| (f.offset * 1000.0).round() as i64),
        covered: fit.map_or(1.0, |f| f.covered),
        body: fit.filter(|_| fits || keep_misfits).and_then(|f| serde_json::to_string(&f.lines).ok()),
        made_by: MADE_BY.to_owned(),
        made_at: 0,
        saved: false,
        fits,
    }
}

/// Line timing from word timing: the lines keep their made start and end.
pub(crate) fn to_lines(lines: &[LyricLine]) -> Vec<LyricLine> {
    lines.iter().map(|l| LyricLine { words: Vec::new(), ..l.clone() }).collect()
}

struct Thread {
    lib: Library,
    root: PathBuf,
    aligner: Aligner,
    settings: Settings,
    tx: Sender<Internal>,
    rx: Receiver<Req>,
    stop: Arc<AtomicBool>,
    /// [`AlignService::cancel`].
    cancel: Arc<AtomicU64>,
    /// The `seq` of the timing being made now.
    crafting: Option<u64>,
    /// [`AlignService::checks`].
    checks: Arc<AtomicU64>,
    /// [`Self::checks`] when the check under way started.
    checking: Option<u64>,
    /// [`AlignService::settings_rev`].
    settings_rev: Arc<AtomicU64>,
    asked: VecDeque<Req>,
    /// The background pass waits until then (playback and the first screens
    /// go first).
    pass_at: Instant,
    /// Tracks the pass could not do in this run.
    skip: std::collections::HashSet<TrackId>,
    downloading: HashMap<ModelId, f32>,
    /// [`AlignService::waiting`].
    waiting: Arc<Mutex<Vec<ModelId>>>,
    last_work: Instant,
    playing: bool,
    /// The models loaded now came from an automatic job (and no timing
    /// asked for by hand has used them since): they go as soon as no
    /// aligning job waits ([`Self::wants_free`]).
    auto_held: bool,
    /// The last download failed: the pass waits for the user.
    offline: bool,
}

impl Thread {
    /// The worker's UI language: the align thread has no prefs of its own.
    fn locale(&self) -> Locale {
        self.settings.locale
    }
}

impl Thread {
    #[allow(clippy::too_many_arguments)]
    fn new(lib: Library, root: PathBuf, catalog: Catalog, settings: Settings, tx: Sender<Internal>, rx: Receiver<Req>, stop: Arc<AtomicBool>, start: Duration) -> Self {
        let device = if settings.gpu { Device::Gpu } else { Device::Cpu };
        let mut aligner = Aligner::new(catalog, device, THREADS);
        aligner.set_deep(settings.deep());
        Self {
            lib,
            root,
            aligner,
            settings,
            tx,
            rx,
            stop,
            cancel: Arc::new(AtomicU64::new(0)),
            crafting: None,
            checks: Arc::new(AtomicU64::new(0)),
            checking: None,
            settings_rev: Arc::new(AtomicU64::new(0)),
            asked: VecDeque::new(),
            pass_at: Instant::now() + start,
            skip: Default::default(),
            downloading: HashMap::new(),
            waiting: Arc::default(),
            last_work: Instant::now(),
            playing: false,
            auto_held: false,
            offline: false,
        }
    }

    fn send(&self, m: Msg) {
        let _ = self.tx.send(Internal::Align(m));
    }

    fn models(&self) {
        self.send(Msg::Models(models_view(self.aligner.catalog(), &shares(&self.downloading, &self.waiting), self.locale())));
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }

    /// The timing being made was called off.
    fn cancelled(&self) -> bool {
        self.crafting.is_some_and(|seq| seq <= self.cancel.load(Ordering::Relaxed))
    }

    /// The check under way is for a song skipped past.
    fn superseded(&self) -> bool {
        self.checking.is_some_and(|n| self.checks.load(Ordering::Relaxed) > n)
    }

    fn unload_aligner(&mut self) {
        if self.aligner.loaded() {
            self.aligner.unload();
            self.auto_held = false;
            crate::release_thread_memory();
        }
        gpu_arbiter().mark_unloaded(GpuOwner::Align);
    }

    /// Takes what came in; settings apply at once, jobs queue.
    fn take(&mut self, req: Req) {
        match req {
            Req::Settings(s) => {
                let device_changed = s.gpu != self.settings.gpu;
                let deep_disabled = !s.deep && self.settings.deep;
                if device_changed {
                    self.aligner.set_device(if s.gpu { Device::Gpu } else { Device::Cpu });
                }
                if s.models_auto && !self.settings.models_auto {
                    self.offline = false;
                }
                self.aligner.set_deep(s.deep());
                if device_changed || deep_disabled {
                    self.unload_aligner();
                }
                let relocalize = s.locale != self.settings.locale;
                self.settings = s;
                // The parts' names are words: they go out again in the new
                // language.
                if relocalize {
                    self.models();
                }
            }
            Req::Playing(p) => self.playing = p,
            Req::UnloadGpu => {
                self.unload_aligner();
            }
            Req::Remove(id) => {
                self.unload_aligner();
                if let Err(e) = self.aligner.catalog().remove(id) {
                    self.send(Msg::Error(e.to_string()));
                }
                self.models();
            }
            Req::Download(_) => {
                self.offline = false;
                // Ahead of the jobs waiting, after the parts asked before.
                let at = self.asked.iter().take_while(|r| matches!(r, Req::Download(_))).count();
                self.asked.insert(at, req);
            }
            other => {
                if matches!(other, Req::Check { .. }) {
                    // Only the playing song's check is wanted: skipping
                    // through songs must not queue a separation for each.
                    let mut dropped = Vec::new();
                    self.asked.retain(|r| match r {
                        Req::Check { track, .. } => {
                            dropped.push(*track);
                            false
                        }
                        _ => true,
                    });
                    for track in dropped {
                        self.send(Msg::CheckDropped(track));
                    }
                }
                self.asked.push_back(other);
            }
        }
    }

    fn run(&mut self) {
        struct UnregisterAlignGpu;
        impl Drop for UnregisterAlignGpu {
            fn drop(&mut self) {
                gpu_arbiter().unregister(GpuOwner::Align);
                crate::release_thread_memory();
            }
        }
        let _gpu_guard = UnregisterAlignGpu;

        self.models();
        if let Ok(c) = self.lib.alignment_counts(MADE_BY) {
            self.send(Msg::Counts(c));
        }
        loop {
            if self.stopped() {
                self.unload_aligner();
                return;
            }
            while let Ok(r) = self.rx.try_recv() {
                self.take(r);
            }
            if let Some(job) = self.asked.pop_front() {
                let asked = match &job {
                    Req::Check { track, .. } => Some((*track, None)),
                    Req::Craft { track, text, .. } => Some((*track, Some(text.source))),
                    _ => None,
                };
                let done = match job {
                    Req::Check { .. } => Done::Automatic,
                    Req::Craft { .. } => Done::Asked,
                    _ => Done::Other,
                };
                // A job that breaks off (a bug on one song) says so and
                // leaves the thread serving the others.
                if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.job(job))).is_err() {
                    log::error!("align: a job broke off");
                    self.crafting = None;
                    self.checking = None;
                    // A timing made deep (or not) for itself leaves the
                    // settings' mode to the jobs after it.
                    self.aligner.set_deep(self.settings.deep());
                    self.aligner.set_spare_card(true);
                    self.unload_aligner();
                    match asked {
                        Some((track, None)) => self.send(Msg::Checked { track, rows: Vec::new(), heard: None }),
                        Some((track, Some(source))) => {
                            self.send(Msg::Crafted { track, source, result: Err(activity_in(self.locale()).highlight_failed.to_owned()) });
                        }
                        None => {}
                    }
                    self.send(Msg::Job(None));
                }
                self.last_work = Instant::now();
                self.after_job(done);
                crate::release_thread_memory();
                continue;
            }
            // While a game is in front the pass waits (the models it kept go
            // after `KEEP_LOADED` as ever); it is a heavy job, so it also
            // waits while the sound analysis or the quality check has the
            // turn.
            let due = Instant::now() >= self.pass_at && self.pass_wanted() && !crate::quiet::busy();
            let turn = if due { crate::quiet::heavy().try_acquire("lyrics alignment") } else { None };
            if due && turn.is_none() {
                self.pass_at = Instant::now() + HEAVY_RETRY;
            }
            if let Some(turn) = turn {
                let started = Instant::now();
                let stepped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.pass_step()));
                // The duty cycle: a rest K times the track's work (times the
                // model threads on the CPU), for the next heavy job too.
                let cores = if self.settings.gpu { 1 } else { THREADS };
                let rest = crate::quiet::rest_for(started.elapsed(), cores);
                turn.release(if matches!(stepped, Ok(true)) { rest } else { Duration::ZERO });
                match stepped {
                    Ok(true) => {
                        self.last_work = Instant::now();
                        self.pass_at = Instant::now() + rest;
                        self.after_job(Done::Automatic);
                        crate::release_thread_memory();
                        continue;
                    }
                    Ok(false) => {
                        crate::release_thread_memory();
                    }
                    Err(_) => {
                        log::error!("align: the library pass broke off");
                        self.unload_aligner();
                        self.send(Msg::Job(None));
                        self.pass_at = Instant::now() + Duration::from_secs(30 * 60);
                    }
                }
            }
            if self.aligner.loaded() && self.last_work.elapsed() > KEEP_LOADED {
                self.unload_aligner();
            }
            let mut wait = if Instant::now() < self.pass_at { (self.pass_at - Instant::now()).min(Duration::from_secs(30)) } else { Duration::from_secs(30) };
            if self.aligner.loaded() {
                // Wake up in time to free the models.
                wait = wait.min(KEEP_LOADED.saturating_sub(self.last_work.elapsed()) + Duration::from_millis(200));
            }
            match self.rx.recv_timeout(wait) {
                Ok(r) => self.take(r),
                Err(crossbeam_channel::RecvTimeoutError::Timeout) => {}
                Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                    self.unload_aligner();
                    return;
                }
            }
        }
    }

    /// After a job: notes whose the models are now ([`Self::note`]) and
    /// frees them when [`Self::wants_free`] says so; what came in meanwhile
    /// is taken first, so an aligning job sent during this one keeps them.
    fn after_job(&mut self, done: Done) {
        while let Ok(r) = self.rx.try_recv() {
            self.take(r);
        }
        self.note(done);
        if self.wants_free() && self.aligner.loaded() {
            self.unload_aligner();
        }
    }

    /// Whose the loaded models are after `done`: an automatic job's, a
    /// timing asked for by hand (kept for [`KEEP_LOADED`], for the next
    /// one the user may ask for while they look), or as they were (a
    /// download loads none).
    fn note(&mut self, done: Done) {
        match done {
            Done::Automatic => self.auto_held = true,
            Done::Asked => self.auto_held = false,
            Done::Other => {}
        }
    }

    /// The models an automatic job loaded go as soon as no aligning job
    /// waits (a download waiting does not need them), so the gigabytes a
    /// GPU job holds do not stay for [`KEEP_LOADED`] after every song.
    fn wants_free(&self) -> bool {
        self.auto_held && !aligning_waits(&self.asked)
    }

    /// [`job_line`] for a job that started at `started`, as the aligner is now.
    fn log_job(&self, what: &str, track: TrackId, started: Instant, outcome: &str) {
        log::info!("{}", job_line(what, track, started.elapsed(), self.aligner.device(), self.aligner.deep() != Deep::OFF, outcome));
    }

    /// The pass over the library runs only when word timing for every
    /// song is on (it takes hours); the check and recognition otherwise
    /// serve the playing song.
    fn pass_wanted(&self) -> bool {
        self.settings.words_all && !self.offline
    }

    fn job(&mut self, job: Req) {
        match job {
            Req::Check { track, path, texts, recognise } => {
                self.checking = Some(self.checks.load(Ordering::Relaxed));
                let started = Instant::now();
                let result = self.check(track, &path, &texts, recognise, true);
                let superseded = self.superseded();
                let outcome = match &result {
                    Ok(()) => format!("{} texts checked", texts.len()),
                    Err(_) if superseded => "called off for the next song".to_owned(),
                    Err(e) => e.to_string(),
                };
                self.log_job("check of the playing song", track, started, &outcome);
                self.checking = None;
                if let Err(e) = result {
                    if superseded {
                        log::info!("align: checking {track} called off for the next song");
                        self.send(Msg::CheckDropped(track));
                    } else {
                        log::info!("align: checking {track}: {e}");
                        self.send(Msg::Checked { track, rows: Vec::new(), heard: None });
                    }
                }
            }
            Req::Craft { track, path, text, target, deep, temp, seq } => {
                self.crafting = Some(seq);
                // Deep or not for this timing only; the jobs after it go as
                // the settings say (one thread: nothing runs meanwhile).
                // Keep `spare_card = true` even for manual craft so DirectML
                // never spills RoFormer into slow WDDM shared system RAM and
                // stutters the desktop when free VRAM < `ROFORMER_CARD`.
                self.aligner.set_deep(if deep { Deep::CHOSEN } else { Deep::OFF });
                self.aligner.set_spare_card(true);
                // Called off while queued: never started.
                let started = Instant::now();
                let result = if self.cancelled() { Err(Error::Stopped) } else { self.craft(track, &path, &text, target) };
                let outcome = match &result {
                    Ok(_) => "made".to_owned(),
                    Err(_) if self.cancelled() => "called off".to_owned(),
                    Err(e) => e.to_string(),
                };
                self.log_job("timing asked for", track, started, &outcome);
                self.aligner.set_deep(self.settings.deep());
                self.aligner.set_spare_card(true);
                let cancelled = self.cancelled();
                self.crafting = None;
                if temp && let Err(e) = std::fs::remove_file(&path) {
                    log::warn!("align: removing {}: {e}", path.display());
                }
                if cancelled {
                    log::info!("align: timing of {track} called off");
                    self.send(Msg::Job(None));
                    return;
                }
                let s = activity_in(self.locale());
                let result = result.map_err(|e| match e {
                    Error::Missing(_) | Error::Download(_) => s.models_download_failed.to_owned(),
                    Error::Unavailable(_) => s.file_unavailable.to_owned(),
                    e => e.to_string(),
                });
                self.send(Msg::Crafted { track, source: text.source, result });
            }
            Req::Download(id) => {
                // Its turn: no longer waiting (the download shows itself).
                lock(&self.waiting).retain(|w| *w != id);
                let _ = self.ensure(&[id], true, None);
                self.models();
            }
            _ => {}
        }
        self.send(Msg::Job(None));
    }

    /// Makes sure the parts are there, downloading what lacks (when the
    /// settings let it, or `asked`); the progress counts the bytes of all
    /// that are downloaded, for `track` when a song waits for them. An
    /// aligner with a stand-in that is there is not downloaded unless the
    /// settings let it.
    fn ensure(&mut self, ids: &[ModelId], asked: bool, track: Option<TrackId>) -> Result<(), Error> {
        let loc = self.locale();
        let lacking: Vec<ModelId> = ids
            .iter()
            .copied()
            .filter(|id| !self.aligner.catalog().ready(*id))
            .filter(|id| asked || self.settings.models_auto || !fallback(*id).is_some_and(|f| self.aligner.catalog().ready(f)))
            .collect();
        let total: u64 = lacking.iter().map(|id| id.spec().size()).sum();
        if total > 0 && (asked || self.settings.models_auto) {
            if let Some(free) = crate::free_bytes(self.aligner.catalog().dir()) {
                let required = total.saturating_add(DOWNLOAD_DISK_RESERVE_BYTES);
                if free < required {
                    let e = Error::Download(format!(
                        "insufficient disk space: need {} MiB free, have {} MiB",
                        required.div_ceil(1 << 20),
                        free / (1 << 20)
                    ));
                    self.send(Msg::Error(e.to_string()));
                    return Err(e);
                }
            }
        }
        let mut before = 0u64;
        for &id in ids {
            if self.aligner.catalog().ready(id) {
                continue;
            }
            if !asked && !self.settings.models_auto {
                // Deep mode's parts only add to the normal ones: without
                // them the timing is made as usual.
                if id.deep() || fallback(id).is_some_and(|f| self.aligner.catalog().ready(f)) {
                    continue;
                }
                return Err(Error::Missing(label(id, loc)));
            }
            self.downloading.insert(id, 0.0);
            self.models();
            let tx = self.tx.clone();
            let stop = self.stop.clone();
            let (cancel, crafting) = (self.cancel.clone(), self.crafting);
            let mut last = Instant::now();
            let catalog = self.aligner.catalog().clone();
            let downloading = self.downloading.clone();
            let waiting = self.waiting.clone();
            // The song waiting for it hears of the download at once, not
            // after the first quarter second.
            let job = v::AlignJob { track, stage: v::AlignStage::Download, progress: before as f32 / total.max(1) as f32, asked, bytes: Some((before, total.max(before))) };
            let _ = tx.send(Internal::Align(Msg::Job(Some(job))));
            let result = catalog.download(id, &mut |done, size| {
                let f = done as f32 / size.max(1) as f32;
                if last.elapsed() > Duration::from_millis(250) {
                    last = Instant::now();
                    let mut d = downloading.clone();
                    d.insert(id, f);
                    // The parts that wait their turn still show as coming.
                    let _ = tx.send(Internal::Align(Msg::Models(models_view(&catalog, &shares(&d, &waiting), loc))));
                    let all = before + done.min(size);
                    let job = v::AlignJob {
                        track,
                        stage: v::AlignStage::Download,
                        progress: all as f32 / total.max(1) as f32,
                        asked,
                        bytes: Some((all, total.max(all))),
                    };
                    let _ = tx.send(Internal::Align(Msg::Job(Some(job))));
                }
                !stop.load(Ordering::Relaxed) && crafting.is_none_or(|seq| seq > cancel.load(Ordering::Relaxed))
            });
            before += id.spec().size();
            self.downloading.remove(&id);
            self.models();
            if let Err(e) = result {
                // Called off or shutting down: not a failure.
                if matches!(e, Error::Stopped) {
                    return Err(e);
                }
                log::warn!("align: downloading {id:?}: {e}");
                self.send(Msg::Error(format!("{}: {e}", label(id, loc))));
                // A deep mode part that would not come: the timing is made
                // as usual (it is tried again next time).
                if id.deep() {
                    continue;
                }
                self.offline = true;
                return Err(e);
            }
        }
        Ok(())
    }

    /// The progress callback of a job: reports the stage, stops on
    /// shutdown and, for the background, when the user asks for something.
    fn progress<'a>(&'a self, track: TrackId, asked: bool) -> impl FnMut(Stage) -> bool + 'a {
        let mut last = Instant::now() - Duration::from_secs(1);
        let mut last_stage = None;
        let rev0 = self.settings_rev.load(Ordering::Relaxed);
        let gpu_pace = self.settings.gpu;
        move |s: Stage| {
            let (stage, f) = match s {
                Stage::Decode => (v::AlignStage::Decode, 0.0),
                Stage::Separate(f) => (v::AlignStage::Separate, f),
                Stage::Listen(f) => (v::AlignStage::Listen, f),
                Stage::Align => (v::AlignStage::Align, 1.0),
                Stage::Recognise(f) => (v::AlignStage::Recognise, f),
            };
            if last_stage != Some(stage) || last.elapsed() > Duration::from_millis(120) {
                last = Instant::now();
                last_stage = Some(stage);
                let _ = self.tx.send(Internal::Align(Msg::Job(Some(v::AlignJob { track: Some(track), stage, progress: f, asked, bytes: None }))));
            }
            // A game in front calls the background track off (its models go too);
            // disabling deep mode or toggling GPU aborts immediately on the next chunk.
            let keep = !self.stopped()
                && !self.cancelled()
                && !self.superseded()
                && self.settings_rev.load(Ordering::Relaxed) == rev0
                && (asked || (self.rx.is_empty() && !crate::quiet::busy()));
            if keep && gpu_pace && matches!(s, Stage::Separate(p) if p > 0.0 && p < 1.0) {
                // Brief inter-chunk yield so DirectML doesn't saturate the WDDM
                // 3D queue continuously and stutter the desktop compositor.
                std::thread::sleep(Duration::from_millis(if asked { 5 } else { 20 }));
            }
            keep
        }
    }

    /// The parts a check of `texts` needs: each text's own aligner. The
    /// aligner of a few foreign lines (an English ad-lib in a Russian song)
    /// is not fetched for them: they take it when a text in that language
    /// brought it, else their text's own.
    fn needs(&self, texts: &[AlignText]) -> Vec<ModelId> {
        let mut ids = vec![ModelId::Runtime];
        if self.settings.separate {
            ids.push(ModelId::Separator);
        }
        for route in texts.iter().filter_map(|t| Route::of(&t.lines)) {
            if !ids.contains(&route.main) {
                ids.push(route.main);
            }
        }
        // Deep mode's parts after the normal ones (downloaded on its first
        // use, never needed: see [`Self::ensure`]). As the job under way
        // has it: the settings', or a timing's own ([`Req::Craft`]).
        let deep = self.aligner.deep();
        for route in texts.iter().filter_map(|t| Route::of(&t.lines)) {
            let main = self.aligner.usable(route.main);
            for id in deep.parts(main, self.settings.separate) {
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        ids
    }

    /// [`Self::ensure`] of what [`Self::needs`] says.
    fn ensure_for(&mut self, texts: &[AlignText], asked: bool, track: Option<TrackId>) -> Result<(), Error> {
        let ids = self.needs(texts);
        self.ensure(&ids, asked, track)
    }

    /// Decodes and separates `path` for texts heard by aligner `main`
    /// (deep mode separates some languages' voice its own way).
    fn prepare(&mut self, track: TrackId, path: &Path, main: Option<ModelId>, asked: bool) -> Result<Prepared, Error> {
        let separate = self.settings.separate;
        // The callback borrows `self`; the aligner is taken out meanwhile.
        let mut aligner = std::mem::replace(&mut self.aligner, Aligner::new(Catalog::new(""), Device::Cpu, 1));
        aligner.set_background(!asked);
        let r = {
            let mut progress = self.progress(track, asked);
            aligner.prepare_for(path, separate, main, &mut progress)
        };
        aligner.set_background(false);
        self.aligner = aligner;
        let on_gpu = self.aligner.device() == Device::Gpu;
        self.send(Msg::Device(on_gpu));
        r
    }

    fn fit(&mut self, track: TrackId, prep: &mut Prepared, text: &AlignText, asked: bool) -> Result<Option<Fit>, Error> {
        let mut aligner = std::mem::replace(&mut self.aligner, Aligner::new(Catalog::new(""), Device::Cpu, 1));
        let r = {
            let mut progress = self.progress(track, asked);
            aligner.fit(prep, &text.lines, text.timed, &mut progress)
        };
        // The made words in syllables, each timed by the voice.
        let r = r.map(|f| {
            f.map(|mut f| {
                aligner.syllables(prep, &text.lines, text.timed, &mut f);
                f
            })
        });
        self.aligner = aligner;
        r
    }

    /// Checks `texts` against the recording, stores the verdicts and tells
    /// the worker; hears a text from scratch when asked and none fits.
    fn check(&mut self, track: TrackId, path: &Path, texts: &[AlignText], recognise: bool, asked: bool) -> Result<(), Error> {
        let wants_heard = recognise && self.settings.recognise;
        if texts.is_empty() && !wants_heard {
            return Ok(());
        }
        if wants_heard && texts.is_empty() {
            self.ensure(&[ModelId::Whisper], false, asked.then_some(track))?;
        }
        self.ensure_for(texts, false, asked.then_some(track))?;
        let mut gpu_lease = if self.settings.gpu {
            let stop_check = || {
                self.stopped()
                    || self.superseded()
                    || (!asked && (!self.rx.is_empty() || crate::quiet::busy()))
            };
            Some(gpu_arbiter().acquire(GpuOwner::Align, &stop_check).ok_or(Error::Stopped)?)
        } else {
            None
        };
        let main = texts.iter().find_map(|t| Route::of(&t.lines)).map(|r| self.aligner.usable(r.main));
        let run_res = (|| -> Result<(), Error> {
            let mut prep = self.prepare(track, path, main, asked)?;
            let mut rows = Vec::new();
            for t in texts {
                if Aligner::needs(&t.lines).is_none() {
                    continue;
                }
                let fit = self.fit(track, &mut prep, t, asked)?;
                let row = row_of(t, fit.as_ref(), self.settings.keep_misfits);
                if let Err(e) = self.lib.put_lyrics_aligned(track, &row) {
                    log::warn!("align: storing {track}: {e}");
                }
                rows.push(row);
            }
            let mut heard = None;
            // Heard from scratch only where there is no text at all.
            if wants_heard && texts.is_empty() {
                self.ensure(&[ModelId::Whisper, ModelId::AlignerRu, ModelId::AlignerJa, ModelId::AlignerMms], false, asked.then_some(track))?;
                let mut aligner = std::mem::replace(&mut self.aligner, Aligner::new(Catalog::new(""), Device::Cpu, 1));
                let r = {
                    let mut progress = self.progress(track, asked);
                    aligner.recognise(&mut prep, &[], &mut progress)
                };
                self.aligner = aligner;
                let lines = r?;
                let body = Text::from_lines(lines.clone()).and_then(|t| t.body());
                if let Err(e) = self.lib.put_lyrics_text(track, LyricsSource::Recognized.key(), body.as_deref()) {
                    log::warn!("align: storing the heard text of {track}: {e}");
                }
                heard = Some(lines);
            }
            self.send(Msg::Checked { track, rows, heard });
            Ok(())
        })();
        if (!self.aligner.loaded() || self.aligner.device() != Device::Gpu)
            && let Some(lease) = gpu_lease.take()
        {
            lease.release_unloaded();
        }
        run_res
    }

    fn craft(&mut self, track: TrackId, path: &Path, text: &AlignText, target: LyricsSync) -> Result<Vec<LyricLine>, Error> {
        self.ensure_for(std::slice::from_ref(text), true, Some(track))?;
        let mut gpu_lease = if self.settings.gpu {
            let stop_craft = || self.stopped() || self.cancelled();
            Some(gpu_arbiter().acquire(GpuOwner::Align, &stop_craft).ok_or(Error::Stopped)?)
        } else {
            None
        };
        let main = Route::of(&text.lines).map(|r| self.aligner.usable(r.main));
        let run_res = (|| -> Result<Vec<LyricLine>, Error> {
            let mut prep = self.prepare(track, path, main, true)?;
            let fit = self.fit(track, &mut prep, text, true)?.ok_or_else(|| Error::Model(activity_in(self.locale()).text_not_alignable.into()))?;
            Ok(if target == LyricsSync::Line { to_lines(&fit.lines) } else { fit.lines })
        })();
        if (!self.aligner.loaded() || self.aligner.device() != Device::Gpu)
            && let Some(lease) = gpu_lease.take()
        {
            lease.release_unloaded();
        }
        run_res
    }

    /// One track of the background pass; false when there is none to do.
    fn pass_step(&mut self) -> bool {
        let tracks = match self.lib.tracks_needing_alignment(MADE_BY, nikgob_library::now_ms() - RETRY_MS, 16) {
            Ok(t) => t,
            Err(e) => {
                log::warn!("align: reading the queue: {e}");
                return false;
            }
        };
        let Some(track) = tracks.into_iter().find(|t| !self.skip.contains(t)) else { return false };
        let Some(src) = self.lib.active_source(track).ok().flatten().filter(|s| s.kind.is_local()) else {
            let _ = self.lib.mark_alignment(track, "done", Some("no file"), MADE_BY);
            return true;
        };
        let p = Path::new(&src.locator);
        let path = if p.is_absolute() { p.to_owned() } else { self.root.join(p) };
        let tags = nikgob_import::tags::read_tags(&path).ok().map(|(t, _)| t);
        let tl = crate::lyrics::cached_lyrics(&self.lib, track, Some(&path), tags.as_ref(), false, None);
        let texts: Vec<AlignText> = tl.unchecked();
        let recognise = self.settings.recognise && tl.texts_empty();
        if texts.is_empty() && !recognise {
            let state = if tl.texts_empty() { "no_text" } else { "done" };
            let _ = self.lib.mark_alignment(track, state, None, MADE_BY);
            return true;
        }
        let started = Instant::now();
        let result = self.check(track, &path, &texts, recognise, false);
        let outcome = match &result {
            Ok(()) => format!("{} texts checked", texts.len()),
            Err(Error::Stopped) => "gave way".to_owned(),
            Err(e) => e.to_string(),
        };
        self.log_job("library pass", track, started, &outcome);
        match result {
            Ok(()) => {
                let _ = self.lib.mark_alignment(track, "done", None, MADE_BY);
            }
            Err(Error::Stopped) => {}
            Err(e @ Error::Unavailable(_)) => {
                log::info!("align: skipping {}: {e}", path.display());
                self.skip.insert(track);
            }
            Err(e @ (Error::Missing(_) | Error::Download(_))) => {
                log::info!("align: the pass waits: {e}");
                self.offline = true;
                return false;
            }
            Err(e) => {
                log::info!("align: {}: {e}", path.display());
                let _ = self.lib.mark_alignment(track, "failed", Some(&e.to_string()), MADE_BY);
            }
        }
        self.send(Msg::Job(None));
        if let Ok(c) = self.lib.alignment_counts(MADE_BY) {
            self.send(Msg::Counts(c));
        }
        true
    }
}

impl Worker {
    /// Starts the aligner's thread (with the import, which knows the data
    /// folder).
    pub(crate) fn start_align(&mut self) {
        let Some(models) = self.models_dir.clone() else { return };
        let settings = self.network_align_settings();
        let root = self.res.root().to_owned();
        let start = self.streaming.schedule.analysis_start;
        let tx = self.internal_tx.clone();
        let temp = self.align_audio_dir();
        if temp.exists()
            && let Err(e) = std::fs::remove_dir_all(&temp)
        {
            log::warn!("align: removing {}: {e}", temp.display());
        }
        self.align.start(self.lib.clone(), root, models, settings, tx, start);
    }

    fn network_align_settings(&self) -> Settings {
        let mut settings = Settings::of(&self.state.read().prefs);
        settings.models_auto &= !self.effective_offline() && self.allow_bg_enrichment();
        settings
    }

    pub(crate) fn align_settings(&mut self) {
        let s = self.network_align_settings();
        let abort_active = self
            .align
            .last_deep_gpu
            .is_some_and(|(was_deep, was_gpu)| (was_deep && !s.deep) || was_gpu != s.gpu);
        self.align.last_deep_gpu = Some((s.deep, s.gpu));
        if abort_active {
            self.align.cancel_active_for_settings();
            self.publish(|st| {
                st.align.craft = None;
                st.align.job = None;
            });
        }
        self.align.send(Req::Settings(s));
    }

    pub(crate) fn align_playing(&mut self, playing: bool) {
        if self.align_was_playing != playing {
            self.align_was_playing = playing;
            self.align.send(Req::Playing(playing));
        }
    }

    /// The video id when what `track` plays is a music video (a YouTube
    /// clip without a file).
    pub(crate) fn clip_audio(&self, track: TrackId) -> Option<String> {
        self.lib
            .active_source(track)
            .ok()
            .flatten()
            .filter(|s| s.kind == SourceKind::Youtube && s.quality_score == score::STREAM_YOUTUBE_CLIP)
            .map(|s| s.locator)
    }

    /// Sends the track's unchecked texts to the aligner once its lookups
    /// settled (a file): every text with the check or word timing on, else
    /// only a plain text when no source has line timing (to time its
    /// lines); with no text anywhere, asks for one heard from scratch. A
    /// music video's timed texts are always checked (their timing is the
    /// record's, [`crate::lyrics::TrackLyrics::clip`]), from the video's
    /// audio in the stream cache once it is all there.
    pub(crate) fn check_lyrics(&mut self, track: TrackId) {
        let prefs = self.state.read().prefs.clone();
        let every = prefs.lyrics_check || prefs.lyrics_words_playing || prefs.lyrics_words_all;
        let clip = self.clip_audio(track);
        if !self.align.running() || !(every || prefs.lyrics_lines_auto || prefs.lyrics_recognize || clip.is_some()) {
            return;
        }
        let path = match self.lib.active_source(track).ok().flatten().filter(|s| s.kind.is_local()) {
            Some(src) => Some(self.res.path(&src.locator)),
            None if clip.is_some() => None,
            None => return,
        };
        let Some(tl) = self.import.as_mut().and_then(|s| s.lyrics_cache.get_mut(&track)) else { return };
        if !tl.settled() {
            return;
        }
        let mut texts = tl.unchecked();
        if !every {
            let wanted = prefs.lyrics_lines_auto && !tl.has_timed();
            texts.retain(|t| (clip.is_some() && t.timed) || (wanted && !t.timed));
        }
        // Nothing is heard from scratch in a video.
        let recognise = path.is_some() && prefs.lyrics_recognize && tl.nothing_found();
        let hashes: Vec<String> = texts.iter().map(|t| t.hash.clone()).collect();
        if (texts.is_empty() && !recognise) || self.align.asked.get(&track) == Some(&hashes) {
            return;
        }
        tl.checking = Some(hashes.clone());
        self.align.asked.insert(track, hashes);
        match (path, clip) {
            (Some(path), _) => self.align.check(Req::Check { track, path, texts, recognise }),
            (None, Some(video)) => self.check_clip_when_cached(track, video, texts),
            (None, None) => {}
        }
    }

    /// The check of a clip's texts waits (off the loop) for the video's
    /// whole audio in the stream cache, read where it lies; none in time
    /// (the cache off, the song skipped early) drops the check.
    fn check_clip_when_cached(&mut self, track: TrackId, video: String, texts: Vec<AlignText>) {
        let Some(yt) = self.service(nikgob_core::streaming::Service::Youtube) else {
            self.align_msg(Msg::CheckDropped(track));
            return;
        };
        self.streaming.spawn_internal(async move {
            let mut path = None;
            for _ in 0..CLIP_AUDIO_TRIES {
                path = yt.cached_file(&video);
                if path.is_some() {
                    break;
                }
                tokio::time::sleep(CLIP_AUDIO_EVERY).await;
            }
            Internal::Align(Msg::ClipAudio { track, path, texts })
        });
    }

    /// A round of looking for a clip's cached audio ended: checked when it
    /// came and the clip is still the current track (never a check of a
    /// song skipped past: it would call off the current one's), another
    /// round while it plays and downloads, else dropped.
    fn clip_audio_came(&mut self, track: TrackId, path: Option<PathBuf>, texts: Vec<AlignText>) {
        let hashes: Vec<String> = texts.iter().map(|t| t.hash.clone()).collect();
        let still_asked = self.align.asked.get(&track) == Some(&hashes);
        let current = self.queue.current().is_some_and(|e| e.track == track);
        match clip_audio_next(current, still_asked, path.is_some()) {
            ClipAudioNext::Check => {
                if let Some(path) = path {
                    self.align.check(Req::Check { track, path, texts, recognise: false });
                }
            }
            ClipAudioNext::Again => match self.clip_audio(track) {
                Some(video) => self.check_clip_when_cached(track, video, texts),
                None => self.align_msg(Msg::CheckDropped(track)),
            },
            // Its own texts asked again: that ask goes on by itself.
            ClipAudioNext::Drop if !still_asked => {}
            ClipAudioNext::Drop => {
                log::info!("align: the clip {track} is no longer playing: its lyrics are checked when it plays again");
                self.align_msg(Msg::CheckDropped(track));
            }
        }
    }

    pub(crate) fn align_msg(&mut self, m: Msg) {
        match m {
            Msg::Models(models) => self.publish(|s| s.align.models = models),
            Msg::Job(job) => self.publish(|s| s.align.job = job),
            Msg::Counts(c) => self.publish(|s| {
                s.align.done = c.done;
                s.align.total = c.total;
            }),
            Msg::Device(gpu) => {
                if self.state.read().align.on_gpu != Some(gpu) {
                    self.publish(|s| s.align.on_gpu = Some(gpu));
                }
            }
            Msg::Error(e) => self.publish(|s| s.align.error = Some(e)),
            Msg::Checked { track, rows, heard } => self.lyrics_checked(track, rows, heard),
            Msg::CheckDropped(track) => {
                self.align.asked.remove(&track);
                if let Some(tl) = self.import.as_mut().and_then(|s| s.lyrics_cache.get_mut(&track)) {
                    tl.checking = None;
                }
            }
            Msg::Crafted { track, source, result } => self.crafted(track, source, result),
            Msg::StreamAudio { track, source, target, deep, result } => self.stream_audio(track, source, target, deep, result),
            Msg::Kept { track, result } => self.lyrics_kept(track, result),
            Msg::KeptOwn { track, result } => self.own_lyrics_kept(track, result),
            Msg::SongSaved { track, result } => self.song_saved(track, result),
            Msg::ClipAudio { track, path, texts } => self.clip_audio_came(track, path, texts),
        }
    }

    fn lyrics_checked(&mut self, track: TrackId, rows: Vec<AlignedLyrics>, heard: Option<Vec<LyricLine>>) {
        self.align.asked.remove(&track);
        let Some(tl) = self.import.as_mut().and_then(|s| s.lyrics_cache.get_mut(&track)) else { return };
        tl.checking = None;
        for row in &rows {
            if let Some((source, a)) = Aligned::from_row(row) {
                tl.set_aligned(source, a);
            }
        }
        if let Some(lines) = heard {
            tl.set_text(LyricsSource::Recognized, Text::from_lines(lines));
        }
        let view = tl.view(track);
        self.publish(|s| {
            if s.lyrics.track == Some(track) {
                s.lyrics = view;
            }
        });
        // No text fits: Genius may have this recording's.
        self.start_lyrics_lookups_again(track);
    }

    /// Makes `target` timing of `source`'s text from the track's file, or
    /// from its stream's audio fetched for a while; `deep`: with deep
    /// mode's parts ([`Req::Craft`]).
    pub(crate) fn craft_lyrics(&mut self, track: TrackId, source: LyricsSource, target: LyricsSync, deep: bool) {
        if self.import.as_ref().and_then(|s| s.lyrics_cache.get(&track)).and_then(|tl| tl.texts_of(source)).is_none() {
            return;
        }
        match self.lyrics_place(track) {
            Place::File => {
                let Some(src) = self.lib.active_source(track).ok().flatten().filter(|s| s.kind.is_local()) else { return };
                let path = self.res.path(&src.locator);
                self.publish(|s| s.align.craft = Some(v::Craft { track, source, target, lines: None, failed: None }));
                self.send_craft(track, source, target, deep, path, false);
            }
            Place::Stream => {
                if !self.align.running() {
                    return;
                }
                let Some(src) = self.timing_stream(track) else { return };
                let Some(yt) = self.service(nikgob_core::streaming::Service::Youtube) else {
                    let failed = Some(activity_in(self.locale()).yt_music_off.to_owned());
                    self.publish(|s| s.align.craft = Some(v::Craft { track, source, target, lines: None, failed }));
                    return;
                };
                let dir = self.align_audio_dir();
                let locator = src.locator.clone();
                self.publish(|s| {
                    s.align.craft = Some(v::Craft { track, source, target, lines: None, failed: None });
                    s.align.job = Some(v::AlignJob { track: Some(track), stage: v::AlignStage::Decode, progress: 0.0, asked: true, bytes: None });
                });
                self.streaming.spawn_internal(async move {
                    let result = yt.save_audio(&locator, &dir).await.map_err(|e| e.to_string());
                    Internal::Align(Msg::StreamAudio { track, source, target, deep, result })
                });
            }
            Place::None | Place::Unclear(_) => {}
        }
    }

    /// Where a stream's audio waits while timing is made from it: next to
    /// the copies saved from YouTube, emptied when the aligner starts (a
    /// run closed meanwhile leaves nothing behind for long).
    pub(crate) fn align_audio_dir(&self) -> PathBuf {
        match &self.import {
            Some(svc) => svc.config().downloads_dir.join(".align"),
            None => std::env::temp_dir().join("nikgob-align-audio"),
        }
    }

    fn send_craft(&mut self, track: TrackId, source: LyricsSource, target: LyricsSync, deep: bool, path: PathBuf, temp: bool) {
        let text = self.import.as_ref().and_then(|s| s.lyrics_cache.get(&track)).and_then(|tl| tl.texts_of(source));
        let Some(text) = text.filter(|_| self.align.running()) else {
            if temp {
                let _ = std::fs::remove_file(&path);
            }
            return;
        };
        let (lines, timed) = text.align_lines();
        let text = AlignText { source, lines, timed, hash: text.hash() };
        let seq = self.align.next_craft();
        self.align.send(Req::Craft { track, path, text, target, deep, temp, seq });
    }

    /// A stream's audio is here: the timing is made from it (and it goes
    /// after); a failure says why on the control.
    fn stream_audio(&mut self, track: TrackId, source: LyricsSource, target: LyricsSync, deep: bool, result: Result<PathBuf, String>) {
        let asked = self.state.read().align.craft.as_ref().is_some_and(|c| c.track == track && c.source == source);
        match result {
            Ok(path) if asked => self.send_craft(track, source, target, deep, path, true),
            Ok(path) => {
                let _ = std::fs::remove_file(&path);
            }
            Err(e) => {
                log::warn!("align: fetching the stream of {track}: {e}");
                let failed = activity_in(self.locale()).song_audio_failed.to_owned();
                self.publish(|s| {
                    s.align.job = None;
                    if let Some(c) = s.align.craft.as_mut().filter(|c| c.track == track) {
                        c.failed = Some(failed);
                    }
                });
            }
        }
    }

    /// Made timing becomes the track's text at once and is saved to disk
    /// automatically when the track can keep a file (without overwriting the
    /// user's own text); a failure stays for the control to say.
    fn crafted(&mut self, track: TrackId, source: LyricsSource, result: Result<Vec<LyricLine>, String>) {
        let asked = self.state.read().align.craft.as_ref().is_some_and(|c| c.track == track && c.source == source);
        if !asked {
            return;
        }
        let lines = match result {
            Ok(lines) => lines,
            Err(e) => {
                self.publish(|s| {
                    if let Some(c) = s.align.craft.as_mut() {
                        c.failed = Some(e);
                    }
                });
                return;
            }
        };
        self.publish(|s| s.align.craft = None);
        let Some(tl) = self.import.as_mut().and_then(|s| s.lyrics_cache.get_mut(&track)) else { return };
        let Some(text) = tl.texts_of(source) else { return };
        let row = AlignedLyrics {
            source: source.key().to_owned(),
            text_hash: text.hash(),
            fit: 1.0,
            timing: "none".into(),
            offset_ms: 0,
            covered: 1.0,
            body: serde_json::to_string(&lines).ok(),
            made_by: MADE_BY.into(),
            made_at: 0,
            saved: true,
            fits: true,
        };
        if let Err(e) = self.lib.put_lyrics_aligned(track, &row) {
            log::warn!("saving made lyrics: {e}");
            return;
        }
        if let Some((source, a)) = Aligned::from_row(&row) {
            tl.set_aligned(source, a);
        }
        // Asked for: seen as made, whatever was chosen to be seen before.
        if tl.display.take().is_some()
            && let Err(e) = self.lib.set_lyrics_show(track, None)
        {
            log::warn!("forgetting how lyrics are seen: {e}");
        }
        let can_save = (tl.place == Place::File || tl.folder) && (source == LyricsSource::Own || !tl.has_own());
        if can_save {
            // Skip `embed_lyrics` so raw unaligned text does not race against
            // `save_lyrics` writing the crafted timing.
            tl.set_pick(Some(source));
            let view = tl.view(track);
            if let Err(e) = self.lib.set_lyrics_pick(track, Some(source.key())) {
                log::warn!("saving lyrics pick: {e}");
            }
            self.publish(|s| {
                if s.lyrics.track == Some(track) {
                    s.lyrics = view;
                }
            });
            self.save_lyrics(track, source);
        } else {
            self.pick_lyrics_source(track, Some(source));
        }
    }

    /// `Command::CancelCraft`: the timing being made stops (the aligner's
    /// job, or the stream's audio is dropped once it comes); the text stays
    /// as it was.
    pub(crate) fn cancel_craft(&mut self) {
        if !self.state.read().align.craft.as_ref().is_some_and(|c| c.failed.is_none()) {
            return;
        }
        self.align.cancel_crafts();
        self.publish(|s| {
            s.align.craft = None;
            if s.align.job.as_ref().is_some_and(|j| j.asked) {
                s.align.job = None;
            }
        });
    }

    /// `Command::ClearCraft`: a failure was seen.
    pub(crate) fn clear_craft(&mut self) {
        if self.state.read().align.craft.as_ref().is_some_and(|c| c.failed.is_some()) {
            self.publish(|s| s.align.craft = None);
        }
    }

    /// Settings' «Скачать» and «Удалить» of a part. A part asked for shows
    /// as coming at once, also while it waits for the job under way.
    pub(crate) fn align_model(&mut self, key_: &str, download: bool) {
        let Some(id) = id_of(key_) else { return };
        self.publish(|s| s.align.error = None);
        if !download {
            self.align.send(Req::Remove(id));
        } else if self.align.download(id) {
            self.publish(|s| {
                if let Some(m) = s.align.models.iter_mut().find(|m| m.key == key_ && m.state == v::ModelState::Missing) {
                    m.state = v::ModelState::Downloading(0.0);
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    /// An automatic job's models go once no aligning job waits, a
    /// download waiting or done in between included; a timing asked for
    /// by hand keeps them.
    #[test]
    fn automatic_jobs_free_the_models_unless_an_aligning_job_waits() {
        use super::*;
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let (_req_tx, req_rx) = crossbeam_channel::unbounded();
        let settings = Settings { gpu: false, words_all: false, recognise: false, separate: false, models_auto: false, deep: false, keep_misfits: false, locale: Locale::Ru };
        let mut t = Thread::new(Library::open_in_memory().unwrap(), dir.path().into(), Catalog::new(dir.path()), settings, tx, req_rx, Arc::new(AtomicBool::new(false)), Duration::ZERO);
        let track = TrackId::new();
        let check = || Req::Check { track, path: dir.path().join("a.opus"), texts: Vec::new(), recognise: false };
        let text = AlignText { source: LyricsSource::Genius, lines: vec![LyricLine::new(Duration::ZERO, "Я иду домой")], timed: false, hash: "h".into() };
        let craft = Req::Craft { track, path: dir.path().join("a.opus"), text, target: LyricsSync::Word, deep: false, temp: false, seq: 1 };
        assert!(!t.wants_free(), "nothing loaded by an automatic job yet");
        // The playing song's check is over, nothing waits: free.
        t.note(Done::Automatic);
        assert!(t.wants_free());
        // A part asked for in Settings waits, then is downloaded: still free.
        t.take(Req::Download(ModelId::AlignerEn));
        assert!(t.wants_free(), "a download does not need the aligner");
        t.asked.clear();
        t.note(Done::Other);
        assert!(t.wants_free(), "after the download too");
        // The next song's check waits: it takes the models as they are.
        t.take(check());
        assert!(!t.wants_free());
        t.asked.clear();
        // A timing asked for by hand keeps them for a while.
        t.note(Done::Asked);
        assert!(!t.wants_free());
        t.note(Done::Other);
        assert!(!t.wants_free());
        // A craft waiting behind an automatic job keeps them too.
        t.note(Done::Automatic);
        t.take(craft);
        assert!(!t.wants_free());
    }

    #[test]
    fn a_job_says_what_it_was_where_it_ran_and_how_long_it_took() {
        use super::{Device, job_line};
        use nikgob_core::model::TrackId;
        let track = TrackId::new();
        assert_eq!(
            job_line("check of the playing song", track, std::time::Duration::from_millis(14_230), Device::Gpu, false, "2 texts checked"),
            format!("align: check of the playing song of track {track}: 2 texts checked, 14.2 s on the GPU")
        );
        assert!(job_line("timing asked for", track, std::time::Duration::from_secs(50), Device::Cpu, true, "made").ends_with("50.0 s on the CPU, deep"));
    }

    use std::time::Duration;

    use super::*;

    /// The cached audio of a clip skipped past never goes to the aligner
    /// (it would call off the current song's check); a clip still playing
    /// whose download is not done looks again.
    #[test]
    fn a_skipped_clip_s_audio_does_not_check() {
        assert_eq!(clip_audio_next(true, true, true), ClipAudioNext::Check);
        assert_eq!(clip_audio_next(false, true, true), ClipAudioNext::Drop, "skipped past");
        assert_eq!(clip_audio_next(true, false, true), ClipAudioNext::Drop, "its texts asked again");
        assert_eq!(clip_audio_next(true, true, false), ClipAudioNext::Again, "still downloading");
        assert_eq!(clip_audio_next(false, true, false), ClipAudioNext::Drop);
    }

    fn fit(spelled: f32, timing: Timing) -> Fit {
        Fit {
            score: 0.9,
            heard: spelled,
            spelled,
            covered: 0.8,
            timing,
            offset: -2.14,
            spread: 0.06,
            lines: vec![LyricLine::new(Duration::from_secs(16), "Слово за слово")],
            ends: vec![None],
            aligner: Some(ModelId::AlignerRu),
        }
    }

    /// Called-off timing stops the job at its next step and a queued one
    /// never starts; neither reports back (the text stays as it was), and
    /// timing asked for after that runs.
    #[test]
    fn called_off_timing_stops_and_says_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let (_req_tx, req_rx) = crossbeam_channel::unbounded();
        let lib = Library::open_in_memory().unwrap();
        let settings = Settings { gpu: false, words_all: false, recognise: false, separate: true, models_auto: false, deep: false, keep_misfits: false, locale: Locale::Ru };
        let mut t = Thread::new(lib, dir.path().into(), Catalog::new(dir.path()), settings, tx, req_rx, Arc::new(AtomicBool::new(false)), Duration::ZERO);
        let mut service = AlignService::default();
        t.cancel = service.cancel.clone();
        let first = service.next_craft();
        // While it is made: the progress says go on until it is called off.
        t.crafting = Some(first);
        let track = TrackId::new();
        assert!(t.progress(track, true)(Stage::Decode));
        service.cancel_crafts();
        assert!(!t.progress(track, true)(Stage::Separate(0.5)));
        t.crafting = None;
        // Queued and called off: dropped; its temp audio goes too.
        let audio = dir.path().join("stream.opus");
        std::fs::write(&audio, b"x").unwrap();
        let text = AlignText { source: LyricsSource::Genius, lines: vec![LyricLine::new(Duration::ZERO, "a")], timed: false, hash: "h".into() };
        t.job(Req::Craft { track, path: audio.clone(), text, target: LyricsSync::Word, deep: false, temp: true, seq: first });
        assert!(!audio.exists());
        let said: Vec<Internal> = rx.try_iter().collect();
        assert!(said.iter().all(|m| !matches!(m, Internal::Align(Msg::Crafted { .. }))));
        assert!(said.iter().any(|m| matches!(m, Internal::Align(Msg::Job(None)))));
        // Asked again: not called off.
        t.crafting = Some(service.next_craft());
        assert!(t.progress(track, true)(Stage::Decode));
    }

    /// A timing asked for under the lyrics goes deep or not as its row
    /// says, whatever the switch says, and the jobs after it go as the
    /// switch says again.
    #[test]
    fn a_timing_s_own_mode_lasts_for_that_timing_only() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let (_req_tx, req_rx) = crossbeam_channel::unbounded();
        let lib = Library::open_in_memory().unwrap();
        let catalog = Catalog::new(dir.path());
        for id in [ModelId::Runtime, ModelId::AlignerRu] {
            std::fs::create_dir_all(catalog.path(id)).unwrap();
            std::fs::write(catalog.path(id).join(".ready"), b"").unwrap();
        }
        // Deep mode's Russian part is on disk but not marked ready: fetching
        // it needs no network and shows in the parts list as coming.
        let deep_part = catalog.path(ModelId::AlignerRuDeep);
        std::fs::create_dir_all(&deep_part).unwrap();
        for f in ModelId::AlignerRuDeep.spec().files {
            std::fs::write(deep_part.join(f.name), b"").unwrap();
        }
        let off = Settings { gpu: false, words_all: false, recognise: false, separate: false, models_auto: false, deep: false, keep_misfits: false, locale: Locale::Ru };
        let on = Settings { deep: true, ..off };
        let mut t = Thread::new(lib, dir.path().into(), catalog, on, tx, req_rx, Arc::new(AtomicBool::new(false)), Duration::ZERO);
        let track = TrackId::new();
        let text = AlignText { source: LyricsSource::Genius, lines: vec![LyricLine::new(Duration::ZERO, "Я иду домой")], timed: false, hash: "h".into() };
        // No such file: each timing stops after its parts, at the decoding.
        let craft = |deep: bool, seq: u64| Req::Craft { track, path: dir.path().join("none.opus"), text: text.clone(), target: LyricsSync::Word, deep, temp: false, seq };
        let deep_fetched = |rx: &Receiver<Internal>| {
            let said: Vec<Internal> = rx.try_iter().collect();
            said.iter().any(|m| {
                matches!(m, Internal::Align(Msg::Models(models))
                    if models.iter().any(|p| p.key == key(ModelId::AlignerRuDeep) && matches!(p.state, v::ModelState::Downloading(_))))
            })
        };
        // The switch on, «Сделать подсветку заново»: the normal way.
        t.job(craft(false, 1));
        assert!(!deep_fetched(&rx), "made the normal way");
        assert!(!t.aligner.catalog().ready(ModelId::AlignerRuDeep));
        assert_eq!(t.aligner.deep(), Deep::CHOSEN, "the switch's mode after it");
        assert!(t.needs(std::slice::from_ref(&text)).contains(&ModelId::AlignerRuDeep));
        // The switch off, «Сделать глубокую подсветку»: deep for this one.
        t.take(Req::Settings(off));
        t.job(craft(true, 2));
        assert!(deep_fetched(&rx), "deep mode's part was fetched for it");
        assert!(t.aligner.catalog().ready(ModelId::AlignerRuDeep));
        assert_eq!(t.aligner.deep(), Deep::OFF, "the normal mode after it");
        assert_eq!(t.needs(std::slice::from_ref(&text)), [ModelId::Runtime, ModelId::AlignerRu]);
        // It answered (the file is not there), as any timing does.
        t.job(craft(false, 3));
        assert!(rx.try_iter().any(|m| matches!(m, Internal::Align(Msg::Crafted { result: Err(_), .. }))));
        assert_eq!(t.aligner.deep(), Deep::OFF);
    }

    /// Deep mode's parts come after the normal ones, and missing ones
    /// that may not be downloaded leave the timing to the normal ones.
    #[test]
    fn deep_mode_parts_are_wanted_but_never_needed() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let (_req_tx, req_rx) = crossbeam_channel::unbounded();
        let lib = Library::open_in_memory().unwrap();
        let catalog = Catalog::new(dir.path());
        for id in [ModelId::Runtime, ModelId::Separator, ModelId::AlignerRu] {
            std::fs::create_dir_all(catalog.path(id)).unwrap();
            std::fs::write(catalog.path(id).join(".ready"), b"").unwrap();
        }
        let settings = Settings { gpu: false, words_all: false, recognise: false, separate: true, models_auto: false, deep: true, keep_misfits: false, locale: Locale::Ru };
        let mut t = Thread::new(lib, dir.path().into(), catalog, settings, tx, req_rx, Arc::new(AtomicBool::new(false)), Duration::ZERO);
        let text = AlignText { source: LyricsSource::Genius, lines: vec![LyricLine::new(Duration::ZERO, "Я иду домой")], timed: false, hash: "h".into() };
        let ids = t.needs(std::slice::from_ref(&text));
        assert_eq!(&ids[..3], [ModelId::Runtime, ModelId::Separator, ModelId::AlignerRu]);
        // Russian keeps the normal separator in deep mode; its second
        // aligner is the deep part.
        assert!(ids[3..].iter().all(|id| id.deep()) && ids.contains(&ModelId::AlignerRuDeep), "{ids:?}");
        assert!(!ids.contains(&ModelId::SeparatorDeep), "{ids:?}");
        let en = AlignText { source: LyricsSource::Genius, lines: vec![LyricLine::new(Duration::ZERO, "Hold me close tonight")], timed: false, hash: "e".into() };
        assert!(t.needs(std::slice::from_ref(&en)).contains(&ModelId::SeparatorDeep));
        assert!(t.ensure_for(std::slice::from_ref(&text), false, None).is_ok());
        assert!(!t.offline);
        t.settings.deep = false;
        t.aligner.set_deep(t.settings.deep());
        assert_eq!(t.needs(std::slice::from_ref(&text)).len(), 3);
    }

    #[test]
    fn skipping_songs_keeps_only_the_playing_song_s_check() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let (_req_tx, req_rx) = crossbeam_channel::unbounded();
        let lib = Library::open_in_memory().unwrap();
        let settings = Settings { gpu: false, words_all: false, recognise: false, separate: true, models_auto: false, deep: false, keep_misfits: false, locale: Locale::Ru };
        let mut t = Thread::new(lib, dir.path().into(), Catalog::new(dir.path()), settings, tx, req_rx, Arc::new(AtomicBool::new(false)), Duration::ZERO);
        let service = AlignService::default();
        t.checks = service.checks.clone();
        let tracks: Vec<TrackId> = (0..3).map(|_| TrackId::new()).collect();
        let check = |track: TrackId| Req::Check { track, path: PathBuf::new(), texts: Vec::new(), recognise: false };
        // A check under way goes on until a newer song's is asked.
        service.checks.fetch_add(1, Ordering::Relaxed);
        t.checking = Some(service.checks.load(Ordering::Relaxed));
        assert!(!t.superseded());
        for &track in &tracks {
            service.checks.fetch_add(1, Ordering::Relaxed);
            t.take(check(track));
        }
        assert!(t.superseded(), "the check under way is called off");
        assert_eq!(t.asked.len(), 1, "only the last song's check is queued");
        assert!(matches!(t.asked[0], Req::Check { track, .. } if track == tracks[2]));
        let dropped = rx.try_iter().filter(|m| matches!(m, Internal::Align(Msg::CheckDropped(_)))).count();
        assert_eq!(dropped, 2);
    }

    #[test]
    fn a_fitting_text_keeps_its_made_lines_and_a_misfit_none() {
        let text = AlignText { source: LyricsSource::Lrclib, lines: Vec::new(), timed: true, hash: "h".into() };
        let row = row_of(&text, Some(&fit(0.55, Timing::Shifted)), false);
        assert_eq!((row.timing.as_str(), row.offset_ms, row.source.as_str()), ("shifted", -2140, "lrclib"));
        assert!(row.body.is_some());
        let (source, a) = Aligned::from_row(&row).unwrap();
        assert_eq!(source, LyricsSource::Lrclib);
        assert!(a.fits && a.offset_early && a.offset == Duration::from_millis(2140));
        let misfit = row_of(&text, Some(&Fit { heard: 0.3, ..fit(0.01, Timing::Elsewhere) }), false);
        // Line times that sit on the voice are this recording's text.
        assert!(row_of(&text, Some(&Fit { heard: 0.0, ..fit(0.0, Timing::Shifted) }), false).body.is_some());
        assert!(misfit.body.is_none());
        assert!(!Aligned::from_row(&misfit).unwrap().1.fits);
        // No aligner spells it: not a verdict on the text.
        assert_eq!(row_of(&text, None, false).timing, "none");
    }

    #[test]
    fn a_japanese_plain_text_is_judged_on_the_japanese_aligner_s_levels() {
        // Measured: Eve's «Ghost Avenue» with its own text without line
        // times, and with another song's text.
        let text = AlignText { source: LyricsSource::Genius, lines: Vec::new(), timed: false, hash: "h".into() };
        let ja = |heard: f32, spelled: f32| Fit { heard, aligner: Some(ModelId::AlignerJa), ..fit(spelled, Timing::None) };
        let right = row_of(&text, Some(&ja(0.12, 0.02)), false);
        assert!(right.body.is_some(), "a right Japanese text is not «Другая запись»");
        assert_eq!(right.timing, "none");
        assert!(row_of(&text, Some(&ja(0.03, 0.01)), false).body.is_none());
        // The English aligner hears other songs' texts less than MMS does.
        let en = |heard: f32| Fit { heard, aligner: Some(ModelId::AlignerEn), ..fit(0.02, Timing::None) };
        assert!(row_of(&text, Some(&en(0.63)), false).body.is_some());
        assert!(row_of(&text, Some(&en(0.40)), false).body.is_none());
        // Another aligner keeps its own bar.
        let ru = Fit { heard: 0.23, ..fit(0.04, Timing::None) };
        assert!(row_of(&text, Some(&ru), false).body.is_none());
    }

    /// Kept processed texts: a misfit keeps its timing in the library, and
    /// is still shown as not fitting.
    #[test]
    fn a_misfit_keeps_its_timing_when_asked_and_still_shows_as_one() {
        let text = AlignText { source: LyricsSource::Lrclib, lines: Vec::new(), timed: true, hash: "h".into() };
        let misfit = Fit { heard: 0.3, ..fit(0.01, Timing::Elsewhere) };
        let kept = row_of(&text, Some(&misfit), true);
        assert!(kept.body.is_some() && !kept.fits);
        let (_, a) = Aligned::from_row(&kept).unwrap();
        assert!(!a.fits && a.lines.is_empty(), "shown as before");
        let fitting = row_of(&text, Some(&fit(0.55, Timing::Shifted)), true);
        assert!(fitting.fits && fitting.body.is_some());
        assert!(row_of(&text, Some(&misfit), false).body.is_none());
    }

    #[test]
    fn model_keys_round_trip_and_line_timing_drops_words() {
        for s in catalog::ALL {
            assert_eq!(id_of(key(s.id)), Some(s.id));
        }
        let mut l = LyricLine::new(Duration::from_secs(1), "a b");
        l.words.push(nikgob_core::lyrics::LyricWord { start: Duration::from_secs(1), end: Duration::from_secs(2), text: "a ".into() });
        l.end = Some(Duration::from_secs(3));
        let lines = to_lines(&[l]);
        assert!(lines[0].words.is_empty());
        assert_eq!(lines[0].end, Some(Duration::from_secs(3)));
    }

    /// Parts asked for in Settings go ahead of the jobs waiting, in the
    /// order asked, each once, and show as coming until their turn.
    #[test]
    fn asked_parts_go_first_and_show_as_coming_while_they_wait() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, rx) = crossbeam_channel::unbounded();
        let (req_tx, req_rx) = crossbeam_channel::unbounded();
        let lib = Library::open_in_memory().unwrap();
        let catalog = Catalog::new(dir.path());
        std::fs::create_dir_all(catalog.path(ModelId::AlignerRu)).unwrap();
        std::fs::write(catalog.path(ModelId::AlignerRu).join(".ready"), b"").unwrap();
        let settings = Settings { gpu: false, words_all: false, recognise: false, separate: true, models_auto: false, deep: false, keep_misfits: false, locale: Locale::Ru };
        let mut t = Thread::new(lib, dir.path().into(), catalog, settings, tx, req_rx, Arc::new(AtomicBool::new(false)), Duration::ZERO);
        let mut service = AlignService::default();
        assert!(!service.download(ModelId::SeparatorDeep), "no thread: nothing asked");
        service.tx = Some(req_tx);
        t.waiting = service.waiting.clone();
        // A timing and a check wait; then two parts are asked, one twice.
        let track = TrackId::new();
        t.take(Req::Check { track, path: PathBuf::new(), texts: Vec::new(), recognise: false });
        assert!(service.download(ModelId::SeparatorDeep));
        assert!(service.download(ModelId::AlignerSung));
        assert!(!service.download(ModelId::SeparatorDeep), "asked already");
        while let Ok(r) = t.rx.try_recv() {
            t.take(r);
        }
        let order: Vec<Option<ModelId>> = t.asked.iter().map(|r| if let Req::Download(id) = r { Some(*id) } else { None }).collect();
        assert_eq!(order, [Some(ModelId::SeparatorDeep), Some(ModelId::AlignerSung), None]);
        // Both show as coming before either started.
        t.models();
        let shown = |rx: &Receiver<Internal>| {
            rx.try_iter()
                .filter_map(|m| if let Internal::Align(Msg::Models(v)) = m { Some(v) } else { None })
                .last()
                .unwrap()
        };
        let view = shown(&rx);
        let state = |view: &[v::AlignModel], id: ModelId| view.iter().find(|m| m.key == key(id)).unwrap().state;
        assert_eq!(state(&view, ModelId::SeparatorDeep), v::ModelState::Downloading(0.0));
        assert_eq!(state(&view, ModelId::AlignerSung), v::ModelState::Downloading(0.0));
        assert_eq!(state(&view, ModelId::Whisper), v::ModelState::Missing);
        // A part that is there already: its turn ends its waiting.
        assert!(service.download(ModelId::AlignerRu));
        t.take(t.rx.try_recv().unwrap());
        assert!(matches!(t.asked[2], Req::Download(ModelId::AlignerRu)));
        let ru = t.asked.remove(2).unwrap();
        t.job(ru);
        assert!(!service.waiting.lock().unwrap().contains(&ModelId::AlignerRu));
        assert_eq!(state(&shown(&rx), ModelId::AlignerRu), v::ModelState::Ready);
        assert!(service.download(ModelId::AlignerRu), "asked again later: asked");
    }

    #[test]
    fn the_parts_list_shows_downloads() {
        let dir = tempfile::tempdir().unwrap();
        let c = Catalog::new(dir.path());
        let mut d = HashMap::new();
        d.insert(ModelId::Whisper, 0.5);
        let view = models_view(&c, &d, Locale::Ru);
        assert_eq!(view.len(), catalog::ALL.len());
        assert!(view.iter().any(|m| m.key == "whisper" && m.state == v::ModelState::Downloading(0.5)));
        assert!(view.iter().all(|m| m.size > 0 && !m.label.is_empty()));
    }

    #[test]
    fn disabling_deep_or_toggling_gpu_aborts_progress_and_keeps_spare_card() {
        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let (tx, _rx) = crossbeam_channel::unbounded();
        let (_req_tx, req_rx) = crossbeam_channel::unbounded();
        let settings = Settings {
            gpu: false,
            words_all: false,
            recognise: false,
            separate: true,
            models_auto: false,
            deep: true,
            keep_misfits: false,
            locale: Locale::En,
        };
        let service = AlignService::default();
        let mut t = Thread::new(
            lib,
            dir.path().to_path_buf(),
            Catalog::new(dir.path()),
            settings,
            tx,
            req_rx,
            Arc::new(AtomicBool::new(false)),
            Duration::from_secs(60),
        );
        t.settings_rev = service.settings_rev.clone();
        assert!(t.aligner.spare_card(), "VRAM guard enabled by default");
        let track = TrackId::new();
        {
            let mut cb = t.progress(track, true);
            assert!(cb(Stage::Separate(0.25)));
            service.cancel_active_for_settings();
            assert!(!cb(Stage::Separate(0.5)), "disabling deep/GPU must abort in-flight job immediately");
        }
    }
}
