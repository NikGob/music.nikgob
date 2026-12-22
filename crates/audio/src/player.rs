//! The public handle and the control thread behind it.
//!
//! Threads: the **control thread** owns the output device, turns callback and
//! decoder reports into [`Event`]s, and sequences pause/resume with the
//! device; the **decoder thread** ([`crate::pipeline`]) produces audio; the
//! **audio callback** ([`crate::render`]) consumes it. The `Player` handle
//! talks to the control thread through a channel and reads the playback
//! position straight from lock-free shared state.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use fastframe_audio::{Buffer, BufferSize, OutputOptions};

use crate::analyzer::Analyzer;
use crate::backend::{Backend, BackendNote, DeviceBackend, OfflineBackend, RenderHandle};
use crate::cancel::{Slot, Slots};
use crate::eq::{EQ_BANDS, EQ_MAX_DB, eq_preamp_db};
use crate::offline::{OfflineDevice, OfflineOptions};
use crate::pipeline::{DecCmd, DecEvent, Decoder};
use crate::render::{CbEvent, Mark, Renderer};
use crate::shared::{
    LogLimiter, MAX_VOLUME, ManualClock, PlayClock, Shared, frames_to_ns, player_volume_gain,
};
use crate::tap::VisualizerTap;
use crate::types::{Event, ItemFx, ItemSource, PlayItem, SpawnError};

/// Samples the ring can hold (about 5 s of 48 kHz stereo; the decoder keeps
/// it only about 1 s full).
const RING_SAMPLES: usize = 1 << 19;
const MARK_QUEUE: usize = 1024;
const EVENT_QUEUE: usize = 512;
/// How often `Position` events go out while playing.
const POSITION_INTERVAL: Duration = Duration::from_millis(250);
/// How often the output is checked for failures / default-device changes.
const MAINTAIN_INTERVAL: Duration = Duration::from_secs(1);
/// If the callback has not confirmed its pause fade by then, pause anyway.
const PAUSE_GRACE: Duration = Duration::from_millis(300);
/// Active control-loop poll cadence while callbacks or audible events are
/// active (scheduled audible events wake earlier at their exact due instant).
const ACTIVE_POLL_INTERVAL: Duration = Duration::from_millis(4);
/// Safety upper bound on audible-event deferral so an anomalous driver
/// latency reading can never stall UI state updates indefinitely.
const MAX_AUDIBLE_EVENT_DELAY: Duration = Duration::from_millis(500);
/// After playback ends, keep the device running this long (so its buffer
/// drains to silence) before pausing it.
const IDLE_PAUSE_DELAY: Duration = Duration::from_millis(400);
/// At most one "the output ran dry" warning this often.
const UNDERRUN_LOG_EVERY: Duration = Duration::from_secs(10);
/// The output's timing (late callbacks, the ring's low-water mark) is
/// summed up this often while it runs.
const TIMING_REPORT_EVERY: Duration = Duration::from_secs(10);
/// Less decoded audio ahead than this at some callback is worth an info line.
const RING_LOW_NOTE: Duration = Duration::from_millis(500);
/// How much the desktop device buffers: tight headroom under real-time
/// priority (WASAPI MMCSS / PulseAudio), keeping pause/resume/skip snappy.
#[cfg(not(target_os = "android"))]
const DEVICE_BUFFER: Duration = Duration::from_millis(35);
/// Sub-block frame cap handed to `Renderer::render` so control changes and
/// flush marks are checked frequently even on larger OS callbacks.
const MAX_BLOCK_FRAMES: u32 = 256;

/// A callback for the application's event loop: called (from the engine's
/// threads) every time an [`Event`] is queued, e.g. to request a repaint.
pub type WakeFn = Box<dyn Fn() + Send + Sync>;

/// Options for [`Player::spawn`].
pub struct PlayerOptions {
    /// How to open the output device.
    pub output: OutputOptions,
    /// Called after each queued event.
    pub wake: Option<WakeFn>,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        #[cfg(target_os = "android")]
        let buffer = Buffer::Driver;
        #[cfg(not(target_os = "android"))]
        let buffer = Buffer::Fixed(BufferSize::Duration(DEVICE_BUFFER));
        Self {
            output: OutputOptions {
                // Android AAudio uses LowLatency native bursts + dynamic tuning
                // with Buffer::Driver; desktop WASAPI/PulseAudio use a tight
                // 35 ms fixed buffer under real-time thread priority.
                buffer,
                max_block_frames: Some(MAX_BLOCK_FRAMES),
                ..OutputOptions::default()
            },
            wake: None,
        }
    }
}

impl std::fmt::Debug for PlayerOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlayerOptions")
            .field("output", &self.output)
            .field("wake", &self.wake.is_some())
            .finish()
    }
}

enum Command {
    Play {
        item: PlayItem,
        gen_id: u64,
        slot: Option<Arc<Slot>>,
    },
    SetNext(PlayItem, Option<Arc<Slot>>),
    ClearNext,
    Pause,
    Resume,
    Toggle,
    Stop { gen_id: u64 },
    /// `woke`: the items the seek interrupted (see [`crate::cancel`]).
    Seek {
        pos: Duration,
        id: u64,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    SetFx {
        id: u64,
        fx: ItemFx,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    SetGain { id: u64, gain_db: f32 },
}

/// A position the listener asked for that the audio callback has not applied
/// yet (play, seek): reported by [`Player::position`] meanwhile.
#[derive(Clone, Copy, Debug)]
struct PendingPos {
    gen_id: u64,
    id: u64,
    pos_ns: u64,
}

struct Inner {
    cmd: Sender<Command>,
    sh: Arc<Shared>,
    clock: Arc<OnceLock<PlayClock>>,
    pending: Arc<Mutex<Option<PendingPos>>>,
    gen_counter: AtomicU64,
    slider: Mutex<f32>,
    paused: Arc<AtomicBool>,
    /// The items handed over whose reads may have to give way (see
    /// [`crate::cancel`]).
    slots: Slots,
}

impl Drop for Inner {
    /// The engine ends: a read waiting in what it plays or opens gives up,
    /// so its threads end now.
    fn drop(&mut self) {
        self.slots.lock().cancel_all(None);
    }
}

/// The slot of an item with bytes to open (none for a PCM source, which
/// never waits for long).
fn slot_for(item: &PlayItem, started: bool) -> Option<Arc<Slot>> {
    (!matches!(item.source, ItemSource::Pcm(_)))
        .then(|| Slot::with_key(started, item.reuse_key()))
}

/// The audio engine's handle. Cheap to clone and `Send + Sync`; every method
/// returns immediately.
#[derive(Clone)]
pub struct Player {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Player {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Player")
            .field("current", &self.current_id())
            .field("paused", &self.is_paused())
            .finish()
    }
}

impl Player {
    /// Starts the engine on the system's audio output. Opening the device
    /// happens on the control thread; a missing device is reported as an
    /// [`Event::Error`] and retried when playback is requested.
    pub fn spawn(options: PlayerOptions) -> Result<(Player, Receiver<Event>), SpawnError> {
        let PlayerOptions { output, wake } = options;
        let parts = Parts::new();
        let buffer = match output.buffer {
            Buffer::Fixed(BufferSize::Duration(d)) => Some(d),
            Buffer::FixedOnWindows(BufferSize::Duration(d)) if cfg!(windows) => Some(d),
            _ => None,
        };
        if let Some(d) = buffer {
            parts.shared.device_buffer_ns.store(
                u64::try_from(d.as_nanos()).unwrap_or(u64::MAX),
                Ordering::Relaxed,
            );
        }
        let backend = DeviceBackend::new(
            output,
            RenderHandle(Arc::clone(&parts.renderer)),
            Arc::clone(&parts.clock),
        );
        let (player, events) = parts.start(Box::new(backend), wake)?;
        Ok((player, events))
    }

    /// Starts the engine without a device: nothing is played unless the
    /// returned [`OfflineDevice`] is pulled. For tests and for nodes without
    /// a sound card.
    pub fn offline(
        options: OfflineOptions,
    ) -> Result<(Player, Receiver<Event>, OfflineDevice), SpawnError> {
        let parts = Parts::new();
        let paused = Arc::new(AtomicBool::new(false));
        let manual = Arc::new(ManualClock::default());
        let _ = parts.clock.set(PlayClock::Manual(Arc::clone(&manual)));
        let device = OfflineDevice::new(
            options,
            RenderHandle(Arc::clone(&parts.renderer)),
            manual,
            Arc::clone(&paused),
            Arc::clone(&parts.shared),
        );
        let (player, events) = parts.start(Box::new(OfflineBackend { paused }), None)?;
        Ok((player, events, device))
    }

    fn next_gen(&self) -> u64 {
        self.inner.gen_counter.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn send(&self, cmd: Command) {
        if matches!(
            cmd,
            Command::Play { .. }
                | Command::SetNext(..)
                | Command::ClearNext
                | Command::Stop { .. }
                | Command::Seek { .. }
                | Command::SetFx { .. }
                | Command::SetGain { .. }
        ) {
            self.inner.sh.inflight.fetch_add(1, Ordering::AcqRel);
        }
        // A closed channel means the engine is shut down; nothing to do.
        let _ = self.inner.cmd.send(cmd);
    }

    fn set_pending(&self, p: Option<PendingPos>) {
        *self
            .inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = p;
    }

    /// Plays `item` now, replacing whatever plays. Clears the prepared next
    /// item: call [`set_next`](Self::set_next) afterwards. A stream read
    /// waiting for the network in what played or was to come gives up at
    /// once (see [`ByteSource::interrupter`](crate::ByteSource::interrupter)).
    pub fn play(&self, item: PlayItem) {
        // Held until the command is sent, here and in every method that
        // cancels or interrupts: commands of two threads reach the engine
        // in the order of their cancellations.
        let mut slots = self.inner.slots.lock();
        let gen_id = self.next_gen();
        self.set_pending(Some(PendingPos {
            gen_id,
            id: item.id,
            pos_ns: 0,
        }));
        let reuse = item.reuse_key();
        let slot = slot_for(&item, true);
        slots.cancel_all_or_promote(reuse.as_ref(), slot.clone());
        self.send(Command::Play { item, gen_id, slot });
    }

    /// Prepares the item that follows the current one. The decoder opens it
    /// right away and starts it at the exact end of the current item, so
    /// there is no gap (or a crossfade, see
    /// [`set_crossfade`](Self::set_crossfade)). A next item prepared before
    /// that has not taken over yet stops opening or waiting at once.
    pub fn set_next(&self, item: PlayItem) {
        let mut slots = self.inner.slots.lock();
        let slot = slot_for(&item, false);
        slots.cancel_next(slot.clone());
        self.send(Command::SetNext(item, slot));
    }

    /// Forgets the prepared next item (and stops its opening, as
    /// [`set_next`](Self::set_next) does).
    pub fn clear_next(&self) {
        let mut slots = self.inner.slots.lock();
        slots.cancel_next(None);
        self.send(Command::ClearNext);
    }

    /// Pauses with a short fade; the device stops asking for audio.
    pub fn pause(&self) {
        self.send(Command::Pause);
    }

    /// Continues after [`pause`](Self::pause).
    pub fn resume(&self) {
        self.send(Command::Resume);
    }

    /// Pauses if playing, resumes if paused.
    pub fn toggle(&self) {
        self.send(Command::Toggle);
    }

    /// Stops and forgets the current and next items (a stream read waiting
    /// in them gives up at once, as for [`play`](Self::play)).
    pub fn stop(&self) {
        let mut slots = self.inner.slots.lock();
        let gen_id = self.next_gen();
        self.set_pending(None);
        slots.cancel_all(None);
        self.send(Command::Stop { gen_id });
    }

    /// Seeks the current item (sample-accurate). [`position`](Self::position)
    /// reports the target immediately. A stream read waiting for the
    /// network in what the engine reads (the item, or the one next to it
    /// at a transition) gives up, so the seek is taken at once (and the
    /// read is asked again from the new place).
    pub fn seek(&self, pos: Duration) {
        let mut slots = self.inner.slots.lock();
        let Some(id) = self.current_id() else { return };
        let gen_id = self.next_gen();
        self.set_pending(Some(PendingPos {
            gen_id,
            id,
            pos_ns: u64::try_from(pos.as_nanos()).unwrap_or(u64::MAX),
        }));
        // Before the seek is sent: the decoder ends the interruption when
        // it takes the seek.
        let woke = slots.interrupt();
        self.send(Command::Seek {
            pos,
            id,
            gen_id,
            woke,
        });
    }

    /// Changes the speed, tone and reverb of item `id` (see [`ItemFx`]),
    /// the playing one or the one prepared as next. The playing item goes
    /// on from where it is with the new sound, heard at once (what was
    /// buffered of the old sound is dropped behind short fades, as for a
    /// seek); [`position`](Self::position) does not jump, since it is on
    /// the item's own timeline.
    pub fn set_fx(&self, id: u64, fx: ItemFx) {
        let mut slots = self.inner.slots.lock();
        let gen_id = self.next_gen();
        let now = position_of(&self.inner.sh, &self.inner.clock, &self.inner.pending);
        // A play or a seek still on its way keeps answering for the
        // position: the change goes on from where that one lands.
        let applied = self.inner.sh.cursor.read().applied_gen;
        let waiting = self
            .inner
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|p| applied < p.gen_id);
        if !waiting
            && let Some((current, pos)) = now
            && current == id
        {
            self.set_pending(Some(PendingPos {
                gen_id,
                id,
                pos_ns: u64::try_from(pos.as_nanos()).unwrap_or(u64::MAX),
            }));
        }
        // Interrupt stalled stream reads just like `seek`: the decoder ends
        // the interruption when it takes the command.
        let woke = slots.interrupt();
        self.send(Command::SetFx {
            id,
            fx,
            gen_id,
            woke,
        });
    }

    /// Changes the loudness correction of item `id` (the playing one, the
    /// one prepared as next, or one still opening) to `gain_db`, as when
    /// its [`PlayItem::gain_db`] is known only after it was handed over.
    /// One already sounding glides there over a moment, so the change is
    /// not heard as a step; like a toggle of normalization, it is heard
    /// after the audio the decoder has ready. An unknown `id` is ignored.
    pub fn set_gain(&self, id: u64, gain_db: f32) {
        self.send(Command::SetGain { id, gain_db });
    }

    /// Sets the ten-band equalizer: on or off, and the gain of each band
    /// in dB (see [`EQ_FREQS`](crate::EQ_FREQS), within
    /// +-[`EQ_MAX_DB`](crate::EQ_MAX_DB)). Heard within a callback; the
    /// gains glide to the new curve, so neither a preset switch nor a
    /// dragged point clicks. The level before the bands is lowered by the
    /// curve's highest point ([`eq_preamp_db`](crate::eq_preamp_db)), so a
    /// boost never pushes a full-scale mix over full scale. Off (or all
    /// zero) leaves the samples untouched.
    pub fn set_eq(&self, on: bool, gains_db: [f32; EQ_BANDS]) {
        let gains = gains_db.map(|g| {
            if g.is_finite() {
                g.clamp(-EQ_MAX_DB, EQ_MAX_DB)
            } else {
                0.0
            }
        });
        let sh = &self.inner.sh;
        for (slot, gain) in sh.eq_gains.iter().zip(gains) {
            slot.store(gain.to_bits(), Ordering::Relaxed);
        }
        sh.eq_preamp
            .store(eq_preamp_db(&gains).to_bits(), Ordering::Relaxed);
        sh.eq_on.store(on, Ordering::Relaxed);
        sh.eq_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Sets the volume, 0.0 to 1.0 (or up to [`MAX_VOLUME`] when boost is enabled),
    /// on a perceptual curve. Takes effect within a few milliseconds without zipper noise.
    pub fn set_volume(&self, volume: f32) {
        let v = if volume.is_finite() {
            volume.clamp(0.0, MAX_VOLUME)
        } else {
            1.0
        };
        *self
            .inner
            .slider
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = v;
        self.inner
            .sh
            .volume
            .store(player_volume_gain(v).to_bits(), Ordering::Relaxed);
    }

    /// Fades the sound to `level` (0..1, on the same perceptual curve as
    /// the volume) over `over`, from wherever an earlier fade got to; zero
    /// `over` jumps there. A fade of its own over the volume (the sleep
    /// timer's): [`volume`](Self::volume) stays what the listener set, and
    /// a level of 1 leaves the sound as the volume makes it.
    pub fn set_fade(&self, level: f32, over: Duration) {
        let level = if level.is_finite() {
            level.clamp(0.0, 1.0)
        } else {
            1.0
        };
        let sh = &self.inner.sh;
        sh.fade_level.store(level.to_bits(), Ordering::Relaxed);
        sh.fade_over_ns.store(
            u64::try_from(over.as_nanos()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
        sh.fade_gen.fetch_add(1, Ordering::AcqRel);
    }

    /// Lowers the sound to the linear `gain` (0..1, a factor on what the
    /// volume and the fade make it) over `over`, from wherever an earlier
    /// duck got to; a gain of 1 restores it. The duck of a voice assistant
    /// that listens or speaks: [`volume`](Self::volume) stays what the
    /// listener set, and it holds across tracks, gapless joins, seeks and
    /// pauses (an engine on another device starts without it).
    pub fn set_duck(&self, gain: f32, over: Duration) {
        self.inner.sh.set_duck(gain, over);
    }

    /// The last value given to [`set_volume`](Self::set_volume).
    #[must_use]
    pub fn volume(&self) -> f32 {
        *self
            .inner
            .slider
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// `Some(d)`: equal-power crossfade of length `d` between the current
    /// and the next item; `None`: gapless. Takes effect for the next
    /// transition (items of unknown length are never crossfaded).
    pub fn set_crossfade(&self, duration: Option<Duration>) {
        let ms = duration.map_or(0, |d| u32::try_from(d.as_millis()).unwrap_or(u32::MAX));
        self.inner.sh.crossfade_ms.store(ms, Ordering::Relaxed);
    }

    /// Applies each item's `gain_db` (or ignores it). The change is heard
    /// after the audio already buffered (about 1 s) has played.
    pub fn set_normalization(&self, on: bool) {
        self.inner.sh.normalization.store(on, Ordering::Relaxed);
    }

    /// Whether the listener paused playback.
    #[must_use]
    pub fn is_paused(&self) -> bool {
        self.inner.paused.load(Ordering::Acquire)
    }

    /// Time-based position of the audible item, from the output device's
    /// played clock (so it stays smooth and accounts for device latency).
    /// It is a position on the item's own timeline: an item playing at
    /// another speed ([`ItemFx::speed`]) moves through it that much faster
    /// or slower. `None` when nothing is loaded. Safe to call every frame.
    #[must_use]
    pub fn position(&self) -> Option<Duration> {
        position_of(&self.inner.sh, &self.inner.clock, &self.inner.pending).map(|(_, p)| p)
    }

    /// Id of the audible item (or of the one just requested).
    #[must_use]
    pub fn current_id(&self) -> Option<u64> {
        position_of(&self.inner.sh, &self.inner.clock, &self.inner.pending).map(|(id, _)| id)
    }

    /// The raw visualizer sample ring.
    #[must_use]
    pub fn visualizer_tap(&self) -> Arc<VisualizerTap> {
        Arc::clone(&self.inner.sh.tap)
    }

    /// A spectrum analyzer over the visualizer tap. Create one per
    /// visualizer; call [`Analyzer::update`] only while it is visible.
    #[must_use]
    pub fn analyzer(&self) -> Analyzer {
        Analyzer::new(self.visualizer_tap())
    }

    /// Callback blocks that ran dry while playing (diagnostics).
    #[must_use]
    pub fn underruns(&self) -> u64 {
        self.inner.sh.underruns.load(Ordering::Relaxed)
    }

    /// Device callbacks that came late or found the device buffer drained
    /// while playing: the device played silence (diagnostics).
    #[must_use]
    pub fn late_callbacks(&self) -> u64 {
        self.inner.sh.late_callbacks.load(Ordering::Relaxed)
    }
}

fn position_of(
    sh: &Shared,
    clock: &OnceLock<PlayClock>,
    pending: &Mutex<Option<PendingPos>>,
) -> Option<(u64, Duration)> {
    let snap = sh.cursor.read();
    let pending = *pending.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(p) = pending
        && snap.applied_gen < p.gen_id
    {
        return Some((p.id, Duration::from_nanos(p.pos_ns)));
    }
    if !snap.has_item {
        return None;
    }
    let mut pos = snap.pos_ns;
    if snap.moving
        && let Some(clock) = clock.get()
    {
        pos += snap
            .speed
            .item_ns(clock.played_ns().saturating_sub(snap.clock_ns));
    }
    Some((snap.id, Duration::from_nanos(pos)))
}

/// Everything created before the threads start.
struct Parts {
    shared: Arc<Shared>,
    clock: Arc<OnceLock<PlayClock>>,
    renderer: Arc<Mutex<Renderer>>,
    ring_tx: rtrb::Producer<f32>,
    marks_tx: rtrb::Producer<Mark>,
    cb_events: rtrb::Consumer<CbEvent>,
}

impl Parts {
    fn new() -> Self {
        let shared = Arc::new(Shared::new());
        let clock = Arc::new(OnceLock::new());
        let (ring_tx, ring_rx) = rtrb::RingBuffer::new(RING_SAMPLES);
        let (marks_tx, marks_rx) = rtrb::RingBuffer::new(MARK_QUEUE);
        let (cb_tx, cb_events) = rtrb::RingBuffer::new(EVENT_QUEUE);
        let renderer = Renderer::new(
            ring_rx,
            marks_rx,
            cb_tx,
            Arc::clone(&shared),
            Arc::clone(&clock),
        );
        Self {
            shared,
            clock,
            renderer: Arc::new(Mutex::new(renderer)),
            ring_tx,
            marks_tx,
            cb_events,
        }
    }

    fn start(
        self,
        backend: Box<dyn Backend>,
        wake: Option<WakeFn>,
    ) -> Result<(Player, Receiver<Event>), SpawnError> {
        let (cmd_tx, cmd_rx) = unbounded();
        let (ev_tx, ev_rx) = unbounded();
        let (dec_tx, dec_rx) = unbounded();
        let (dec_ev_tx, dec_ev_rx) = unbounded();
        let pending = Arc::new(Mutex::new(None));
        let paused = Arc::new(AtomicBool::new(false));

        let decoder = Decoder::new(
            dec_rx,
            dec_tx.clone(),
            dec_ev_tx,
            Arc::clone(&self.shared),
            self.ring_tx,
            self.marks_tx,
        );
        let decoder_thread = std::thread::Builder::new()
            .name("nikgob-audio-decoder".into())
            .spawn(move || decoder.run())?;

        let control = Control {
            rx: cmd_rx,
            dec_tx,
            dec_events: dec_ev_rx,
            cb_events: self.cb_events,
            events: ev_tx,
            wake: wake.map(Arc::from),
            sh: Arc::clone(&self.shared),
            clock: Arc::clone(&self.clock),
            pending: Arc::clone(&pending),
            paused: Arc::clone(&paused),
            backend,
            decoder_thread: Some(decoder_thread),
            is_paused: false,
            device_paused: false,
            pause_deadline: None,
            pause_event_deadline: None,
            pause_fade_done: false,
            eq_ring_done: false,
            idle_pause_at: None,
            scheduled_events: VecDeque::new(),
            emitted_paused: false,
            durations: VecDeque::new(),
            last_position: Instant::now(),
            last_maintain: Instant::now(),
            last_open_error: None,
            underruns_seen: 0,
            underrun_log: LogLimiter::new(UNDERRUN_LOG_EVERY),
            late_seen: 0,
            timing_since: Instant::now(),
        };
        std::thread::Builder::new()
            .name("nikgob-audio-control".into())
            .spawn(move || control.run())?;

        let inner = Inner {
            cmd: cmd_tx,
            sh: self.shared,
            clock: self.clock,
            pending,
            gen_counter: AtomicU64::new(0),
            slider: Mutex::new(1.0),
            paused,
            slots: Slots::default(),
        };
        Ok((
            Player {
                inner: Arc::new(inner),
            },
            ev_rx,
        ))
    }
}

struct Control {
    rx: Receiver<Command>,
    dec_tx: Sender<DecCmd>,
    dec_events: Receiver<DecEvent>,
    cb_events: rtrb::Consumer<CbEvent>,
    events: Sender<Event>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    sh: Arc<Shared>,
    clock: Arc<OnceLock<PlayClock>>,
    pending: Arc<Mutex<Option<PendingPos>>>,
    paused: Arc<AtomicBool>,
    backend: Box<dyn Backend>,
    decoder_thread: Option<JoinHandle<()>>,

    /// The listener's pause state.
    is_paused: bool,
    /// The device stream itself is paused (no callbacks).
    device_paused: bool,
    pause_deadline: Option<Instant>,
    /// Fallback deadline for `Event::Paused` if a live callback stalls.
    pause_event_deadline: Option<Instant>,
    pause_fade_done: bool,
    eq_ring_done: bool,
    idle_pause_at: Option<Instant>,
    /// Audible-timed events waiting for their rendered frames to reach the
    /// speakers (`now + PlayClock::latency() + callback_offset`).
    scheduled_events: VecDeque<(Instant, Event)>,
    /// Whether the last pause/resume transport state emitted was `Paused`.
    emitted_paused: bool,
    /// Lengths of recently opened items, for `Started` events.
    durations: VecDeque<(u64, Option<Duration>)>,
    last_position: Instant,
    last_maintain: Instant,
    last_open_error: Option<Instant>,
    /// Underruns already reported (or seen) and the rate limit of the report.
    underruns_seen: u64,
    underrun_log: LogLimiter,
    /// Late callbacks already reported, and when the timing report began.
    late_seen: u64,
    timing_since: Instant,
}

impl Control {
    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    fn emit_tracked(&mut self, event: Event) {
        match &event {
            Event::Paused => self.emitted_paused = true,
            Event::Resumed
            | Event::Started { .. }
            | Event::TrackChanged { .. }
            | Event::Stopped => {
                self.emitted_paused = false;
            }
            _ => {}
        }
        self.emit(event);
    }

    fn audible_at(&self, offset_frames: usize) -> Instant {
        let now = Instant::now();
        let latency = self.clock.get().map_or(Duration::ZERO, PlayClock::latency);
        let offset = if self.backend.callback_driven_transport() {
            let rate = self.sh.cfg_rate.load(Ordering::Relaxed);
            if rate > 0 && offset_frames > 0 {
                Duration::from_nanos(frames_to_ns(offset_frames as u64, rate))
            } else {
                Duration::ZERO
            }
        } else {
            Duration::ZERO
        };
        let delay = latency.saturating_add(offset).min(MAX_AUDIBLE_EVENT_DELAY);
        let due = now + delay;
        self.scheduled_events
            .back()
            .map_or(due, |(last, _)| due.max(*last))
    }

    fn schedule_event(&mut self, due: Instant, event: Event) {
        if self.scheduled_events.is_empty() && due <= Instant::now() {
            self.emit_tracked(event);
        } else {
            let due = self
                .scheduled_events
                .back()
                .map_or(due, |(last, _)| due.max(*last));
            self.scheduled_events.push_back((due, event));
        }
    }

    fn flush_scheduled(&mut self, now: Instant) {
        while let Some((due, _)) = self.scheduled_events.front() {
            if *due > now {
                break;
            }
            if let Some((_, event)) = self.scheduled_events.pop_front() {
                self.emit_tracked(event);
            }
        }
    }

    fn cancel_scheduled_transport(&mut self) {
        self.scheduled_events.retain(|(_, ev)| {
            !matches!(
                ev,
                Event::Paused
                    | Event::Resumed
                    | Event::Started { .. }
                    | Event::TrackChanged { .. }
                    | Event::Ended { .. }
                    | Event::QueueEmpty
            )
        });
    }

    fn run(mut self) {
        self.open_device();
        // Nothing plays yet: do not keep the device calling back.
        self.idle_pause_at = Some(Instant::now() + IDLE_PAUSE_DELAY);
        loop {
            let now = Instant::now();
            let mut timeout = if !self.device_paused || !self.scheduled_events.is_empty() {
                ACTIVE_POLL_INTERVAL
            } else if self.sh.decoder_idle.load(Ordering::Acquire)
                && self.sh.inflight.load(Ordering::Acquire) == 0
                && !self.has_current()
            {
                // Commands wake rx directly. Only device maintenance is due.
                Duration::from_secs(3).saturating_sub(self.last_maintain.elapsed())
            } else {
                Duration::from_millis(250)
            };
            if let Some((due, _)) = self.scheduled_events.front() {
                timeout = timeout.min(due.saturating_duration_since(now));
            }
            if let Some(deadline) = self.pause_event_deadline {
                timeout = timeout.min(deadline.saturating_duration_since(now));
            }
            if let Some(deadline) = self.pause_deadline {
                timeout = timeout.min(deadline.saturating_duration_since(now));
            }
            match self.rx.recv_timeout(timeout) {
                Ok(cmd) => self.handle(cmd),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
            self.poll_decoder();
            self.poll_callback();
            self.tick();
        }
        let _ = self.dec_tx.send(DecCmd::Shutdown);
        if let Some(handle) = self.decoder_thread.take() {
            let _ = handle.join();
        }
    }

    fn open_device(&mut self) -> bool {
        let was_open = self.backend.is_open();
        match self.backend.ensure_open() {
            Ok(()) => {
                if !was_open {
                    self.emit(Event::DeviceOpened);
                }
                true
            }
            Err(message) => {
                // Do not spam: one report per ten seconds.
                let due = self
                    .last_open_error
                    .is_none_or(|t| t.elapsed() > Duration::from_secs(10));
                if due {
                    self.last_open_error = Some(Instant::now());
                    self.emit(Event::Error { id: None, message });
                }
                false
            }
        }
    }

    fn remember_duration(&mut self, id: u64, duration: Option<Duration>) {
        self.durations.retain(|(i, _)| *i != id);
        self.durations.push_back((id, duration));
        while self.durations.len() > 8 {
            self.durations.pop_front();
        }
    }

    fn duration_of(&self, id: u64) -> Option<Duration> {
        self.durations
            .iter()
            .find(|(i, _)| *i == id)
            .and_then(|(_, d)| *d)
    }

    fn has_current(&self) -> bool {
        position_of(&self.sh, &self.clock, &self.pending).is_some()
    }

    fn wake_device(&mut self) {
        if self.device_paused {
            self.backend.resume();
            self.device_paused = false;
        }
    }

    fn set_paused(&mut self, paused: bool) {
        self.is_paused = paused;
        self.paused.store(paused, Ordering::Release);
    }

    fn do_resume(&mut self) {
        if !self.is_paused {
            return;
        }
        self.set_paused(false);
        self.pause_deadline = None;
        self.pause_event_deadline = None;
        self.pause_fade_done = false;
        self.eq_ring_done = false;
        self.sh.resume_gen.fetch_add(1, Ordering::AcqRel);
        self.sh.pause_req.store(false, Ordering::Release);
        // Cancel any superseded unemitted `Event::Paused` so sub-latency
        // Pause->Resume never flashes a stale pause to the UI.
        self.scheduled_events
            .retain(|(_, ev)| !matches!(ev, Event::Paused));
        self.wake_device();
        if !self.backend.callback_driven_transport() || !self.backend.is_open() {
            self.emit_tracked(Event::Resumed);
        }
    }

    fn do_pause(&mut self) {
        if self.is_paused || !self.has_current() {
            return;
        }
        self.set_paused(true);
        self.idle_pause_at = None;
        self.pause_fade_done = false;
        self.eq_ring_done = false;
        self.sh.pause_gen.fetch_add(1, Ordering::AcqRel);
        self.sh.pause_req.store(true, Ordering::Release);
        // Cancel any superseded unemitted `Event::Resumed`.
        self.scheduled_events
            .retain(|(_, ev)| !matches!(ev, Event::Resumed));
        let warm = self.backend.pause_warm_window();
        let now = Instant::now();
        self.pause_deadline = Some(now + PAUSE_GRACE + warm);
        if !self.backend.callback_driven_transport() || !self.backend.is_open() {
            self.pause_event_deadline = None;
            self.emit_tracked(Event::Paused);
        } else {
            // `Event::Paused` will be scheduled at audible time once
            // `CbEvent::PauseReady` arrives; keep a bounded fallback so a
            // stalled device never wedges transport state.
            self.pause_event_deadline = Some(now + PAUSE_GRACE);
        }
    }

    fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Play { item, gen_id, slot } => {
                self.idle_pause_at = None;
                self.cancel_scheduled_transport();
                // Send to decoder BEFORE opening/waking the device so file
                // open / promotion overlaps OS stream wakeup.
                let _ = self.dec_tx.send(DecCmd::Play { item, gen_id, slot });
                if self.is_paused {
                    self.set_paused(false);
                    self.pause_deadline = None;
                    self.pause_event_deadline = None;
                    self.pause_fade_done = false;
                    self.eq_ring_done = false;
                    self.sh.resume_gen.fetch_add(1, Ordering::AcqRel);
                    self.sh.pause_req.store(false, Ordering::Release);
                    if !self.backend.callback_driven_transport() {
                        self.emit_tracked(Event::Resumed);
                    }
                }
                if self.open_device() {
                    self.wake_device();
                }
            }
            Command::SetNext(item, slot) => {
                let _ = self.dec_tx.send(DecCmd::SetNext(item, slot));
            }
            Command::ClearNext => {
                let _ = self.dec_tx.send(DecCmd::ClearNext);
            }
            Command::Pause => self.do_pause(),
            Command::Resume => self.do_resume(),
            Command::Toggle => {
                if self.is_paused {
                    self.do_resume();
                } else {
                    self.do_pause();
                }
            }
            Command::Stop { gen_id } => {
                self.cancel_scheduled_transport();
                let was_paused = self.is_paused;
                if was_paused {
                    // Leave the device paused; the flush is applied when it
                    // next runs.
                    self.set_paused(false);
                    self.pause_deadline = None;
                    self.pause_event_deadline = None;
                    self.pause_fade_done = false;
                    self.eq_ring_done = false;
                    self.sh.pause_req.store(false, Ordering::Release);
                }
                let _ = self.dec_tx.send(DecCmd::Stop { gen_id });
                self.idle_pause_at = Some(Instant::now() + IDLE_PAUSE_DELAY);
                self.emit_tracked(Event::Stopped);
            }
            Command::SetFx {
                id,
                fx,
                gen_id,
                woke,
            } => {
                let _ = self.dec_tx.send(DecCmd::SetFx {
                    id,
                    fx,
                    gen_id,
                    woke,
                });
            }
            Command::SetGain { id, gain_db } => {
                let _ = self.dec_tx.send(DecCmd::SetGain { id, gain_db });
            }
            Command::Seek {
                pos,
                id,
                gen_id,
                woke,
            } => {
                let _ = self.dec_tx.send(DecCmd::Seek {
                    pos,
                    id,
                    gen_id,
                    woke,
                });

                if let Some((id, p)) = position_of(&self.sh, &self.clock, &self.pending) {
                    self.emit(Event::Position { id, pos: p, at: Instant::now() });
                }
            }
        }
    }

    fn poll_callback(&mut self) {
        while let Ok(event) = self.cb_events.pop() {
            match event {
                CbEvent::Started { id, offset_frames } => {
                    let duration = self.duration_of(id);
                    let due = self.audible_at(offset_frames);
                    self.schedule_event(due, Event::Started { id, duration });
                }
                CbEvent::Changed {
                    from,
                    to,
                    offset_frames,
                } => {
                    let duration = self.duration_of(to);
                    let due = self.audible_at(offset_frames);
                    self.schedule_event(due, Event::TrackChanged { from, to, duration });
                }
                CbEvent::Ended { id, offset_frames } => {
                    let due = self.audible_at(offset_frames);
                    self.schedule_event(due, Event::Ended { id });
                    self.schedule_event(due, Event::QueueEmpty);
                    // The last frames are rendered, not heard: pausing
                    // before the device plays out its buffer cuts the tail.
                    let latency = self.clock.get().map_or(Duration::ZERO, PlayClock::latency);
                    self.idle_pause_at = Some(Instant::now() + IDLE_PAUSE_DELAY + latency);
                }
                CbEvent::PauseReady { offset_frames } => {
                    if self.is_paused {
                        self.pause_fade_done = true;
                        self.pause_event_deadline = None;
                        let due = self.audible_at(offset_frames);
                        if self.backend.callback_driven_transport()
                            && !self.emitted_paused
                            && !self
                                .scheduled_events
                                .iter()
                                .any(|(_, ev)| matches!(ev, Event::Paused))
                        {
                            self.schedule_event(due, Event::Paused);
                        }
                        if !self.device_paused {
                            let warm = self.backend.pause_warm_window();
                            if !warm.is_zero() {
                                // Keep OS stream warm for rapid Pause<->Resume taps.
                                self.pause_deadline = Some(due + warm);
                            } else if self.eq_ring_done {
                                let latency =
                                    self.clock.get().map_or(Duration::ZERO, PlayClock::latency);
                                if latency.is_zero() {
                                    self.backend.pause();
                                    self.device_paused = true;
                                    self.pause_deadline = None;
                                } else {
                                    self.pause_deadline = Some(due);
                                }
                            }
                        }
                    }
                }
                CbEvent::EqRingDone => {
                    if self.is_paused {
                        self.eq_ring_done = true;
                        if self.pause_fade_done
                            && !self.device_paused
                            && self.backend.pause_warm_window().is_zero()
                        {
                            let latency =
                                self.clock.get().map_or(Duration::ZERO, PlayClock::latency);
                            if latency.is_zero() {
                                self.backend.pause();
                                self.device_paused = true;
                                self.pause_deadline = None;
                            } else {
                                self.pause_deadline = Some(Instant::now() + latency);
                            }
                        }
                    }
                }
                CbEvent::Resumed { offset_frames } => {
                    if !self.is_paused && self.backend.callback_driven_transport() {
                        let has_pending_pause = self
                            .scheduled_events
                            .iter()
                            .any(|(_, ev)| matches!(ev, Event::Paused));
                        if (self.emitted_paused || has_pending_pause)
                            && !self
                                .scheduled_events
                                .iter()
                                .any(|(_, ev)| matches!(ev, Event::Resumed))
                        {
                            let due = self.audible_at(offset_frames);
                            self.schedule_event(due, Event::Resumed);
                        }
                    }
                }
            }
        }
        self.flush_scheduled(Instant::now());
    }

    fn poll_decoder(&mut self) {
        while let Ok(event) = self.dec_events.try_recv() {
            match event {
                DecEvent::Opened { id, duration } => self.remember_duration(id, duration),
                DecEvent::Error { id, message } => {
                    if let Some(id) = id {
                        let mut pending =
                            self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                        if pending.is_some_and(|p| p.id == id) {
                            // The play/seek that was waiting for this item
                            // will never be applied.
                            *pending = None;
                        }
                    }
                    self.emit(Event::Error { id, message });
                }
                DecEvent::SeekDropped { gen_id } => {
                    let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                    if pending.is_some_and(|p| p.gen_id == gen_id) {
                        *pending = None;
                    }
                }
            }
        }
    }

    fn tick(&mut self) {
        let now = Instant::now();
        self.flush_scheduled(now);

        if let Some(deadline) = self.pause_event_deadline
            && now >= deadline
        {
            self.pause_event_deadline = None;
            if self.is_paused && !self.emitted_paused {
                self.emit_tracked(Event::Paused);
            }
        }

        if let Some(deadline) = self.pause_deadline
            && now >= deadline
            && self.is_paused
            && !self.device_paused
        {
            self.backend.pause();
            self.device_paused = true;
            self.pause_deadline = None;
        }
        if let Some(at) = self.idle_pause_at
            && now >= at
        {
            self.idle_pause_at = None;
            if !self.device_paused && !self.is_paused && !self.has_current() {
                self.backend.pause();
                self.device_paused = true;
            }
        }

        if !self.is_paused
            && !self.emitted_paused
            && self.scheduled_events.is_empty()
            && now.duration_since(self.last_position) >= POSITION_INTERVAL
        {
            self.last_position = now;
            // A loaded item that does not move (the ring ran dry) is reported
            // too: its position standing still tells a stall.
            if let Some((id, pos)) = position_of(&self.sh, &self.clock, &self.pending)
                && self.sh.cursor.read().has_item
            {
                self.emit(Event::Position { id, pos, at: Instant::now() });
            }
        }

        self.report_underruns(now);
        self.report_timing(now);

        let maintain_every = if self.device_paused {
            Duration::from_secs(3)
        } else {
            MAINTAIN_INTERVAL
        };
        if now.duration_since(self.last_maintain) >= maintain_every {
            self.last_maintain = now;
            self.maintain();
        }
    }

    /// Logs the callback blocks that found the ring short (the callback only
    /// bumps an atomic counter), at most once per [`UNDERRUN_LOG_EVERY`].
    fn report_underruns(&mut self, now: Instant) {
        let total = self.sh.underruns.load(Ordering::Relaxed);
        let new = total.saturating_sub(self.underruns_seen);
        self.underruns_seen = total;
        if let Some(n) = self.underrun_log.record(new, now) {
            log::warn!(
                "audio: the output ran dry {n} time(s) since the last report ({total} in all): the decoder fell behind"
            );
        }
    }

    /// Logs what the callback measured of the output's timing: callbacks
    /// that came late (the device ran dry, with the ring full), the longest
    /// gap between two, and the least decoded audio ahead.
    fn report_timing(&mut self, now: Instant) {
        if now.duration_since(self.timing_since) < TIMING_REPORT_EVERY {
            return;
        }
        self.timing_since = now;
        let total = self.sh.late_callbacks.load(Ordering::Relaxed);
        let late = total.saturating_sub(self.late_seen);
        self.late_seen = total;
        let worst_ms = self.sh.worst_callback_gap_us.swap(0, Ordering::Relaxed) / 1000;
        let low = self.sh.ring_low_samples.swap(u64::MAX, Ordering::Relaxed);
        let per_ms = u64::from(self.sh.cfg_rate.load(Ordering::Relaxed))
            * u64::from(self.sh.cfg_channels.load(Ordering::Relaxed))
            / 1000;
        let low_ms = (low != u64::MAX && per_ms > 0).then(|| low / per_ms);
        let low_text = low_ms.map_or_else(|| "not measured".to_owned(), |ms| format!("{ms} ms"));
        if late > 0 {
            let buffer_ms = self.sh.device_buffer_ns.load(Ordering::Relaxed) / 1_000_000;
            log::warn!(
                "audio: the output callback came late {late} time(s) in the last {} s ({total} in all; longest gap {worst_ms} ms with a {buffer_ms} ms device buffer, least audio ahead {low_text}): the render thread was held up, and past the buffer the device plays silence",
                TIMING_REPORT_EVERY.as_secs()
            );
        } else if low_ms.is_some_and(|ms| ms < RING_LOW_NOTE.as_millis() as u64) {
            log::info!(
                "audio: decoded audio ahead fell to {low_text} in the last {} s (longest callback gap {worst_ms} ms)",
                TIMING_REPORT_EVERY.as_secs()
            );
        } else if low_ms.is_some() {
            log::debug!(
                "audio: least audio ahead {low_text}, longest callback gap {worst_ms} ms in the last {} s",
                TIMING_REPORT_EVERY.as_secs()
            );
        }
    }

    fn maintain(&mut self) {
        if !self.backend.is_open() {
            // Try again only if somebody wants sound.
            if self.has_current() {
                self.open_device();
            }
            return;
        }
        for note in self.backend.maintain() {
            match note {
                BackendNote::Reopened {
                    device,
                    sample_rate,
                    channels,
                    notify,
                } => {
                    if notify {
                        self.emit(Event::DeviceChanged {
                            device,
                            sample_rate,
                            channels,
                        });
                    }
                }
                BackendNote::Released => {
                    log::debug!("audio device released after a long pause");
                }
                BackendNote::Problem { fatal, message } => {
                    if fatal {
                        let id =
                            position_of(&self.sh, &self.clock, &self.pending).map(|(id, _)| id);
                        self.emit(Event::Error { id, message });
                    } else {
                        log::debug!("audio device: {message}");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, Read, Seek, SeekFrom};
    use std::sync::Condvar;

    use super::*;
    use crate::types::{ByteSource, Interrupter};

    fn silent_wav(secs: u32) -> Vec<u8> {
        let rate: u32 = 48_000;
        let channels: u16 = 2;
        let bits: u16 = 16;
        let block_align = channels * (bits / 8);
        let byte_rate = rate * u32::from(block_align);
        let data_len = byte_rate * secs;
        let mut out = Vec::with_capacity(44 + data_len as usize);
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data_len).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&byte_rate.to_le_bytes());
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&data_len.to_le_bytes());
        out.resize(44 + data_len as usize, 0);
        out
    }

    struct StallState {
        interrupted: bool,
        seen_true: bool,
        seen_false_after_true: bool,
    }

    struct StallingWav {
        data: Vec<u8>,
        pos: usize,
        stall_after: usize,
        armed: AtomicBool,
        entered: Arc<AtomicBool>,
        gate: Arc<(Mutex<StallState>, Condvar)>,
    }

    impl Read for StallingWav {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.pos >= self.stall_after && self.armed.load(Ordering::Acquire) {
                self.entered.store(true, Ordering::Release);
                let (mu, cv) = &*self.gate;
                let mut st = mu.lock().unwrap_or_else(PoisonError::into_inner);
                let deadline = Instant::now() + Duration::from_secs(5);
                while !st.interrupted {
                    let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                        return Err(io::Error::new(io::ErrorKind::TimedOut, "test stall timed out"));
                    };
                    let (guard, _) = cv.wait_timeout(st, rem).unwrap_or_else(PoisonError::into_inner);
                    st = guard;
                }
                self.armed.store(false, Ordering::Release);
                return Err(io::Error::new(io::ErrorKind::WouldBlock, "interrupted"));
            }
            let avail = self.data.len().saturating_sub(self.pos);
            let n = buf.len().min(avail);
            buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
            self.pos += n;
            Ok(n)
        }
    }

    impl Seek for StallingWav {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            let next = match pos {
                SeekFrom::Start(p) => i128::from(p),
                SeekFrom::End(d) => i128::from(self.data.len() as u64) + i128::from(d),
                SeekFrom::Current(d) => i128::from(self.pos as u64) + i128::from(d),
            };
            if next < 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
            }
            self.pos = usize::try_from(next).unwrap_or(self.data.len()).min(self.data.len());
            Ok(self.pos as u64)
        }
    }

    impl ByteSource for StallingWav {
        fn byte_len(&self) -> Option<u64> {
            Some(self.data.len() as u64)
        }

        fn format_hint(&self) -> &str {
            "wav"
        }

        fn interrupter(&self) -> Option<Interrupter> {
            let gate = Arc::clone(&self.gate);
            Some(Arc::new(move |stop| {
                let (mu, cv) = &*gate;
                let mut st = mu.lock().unwrap_or_else(PoisonError::into_inner);
                st.interrupted = stop;
                if stop {
                    st.seen_true = true;
                } else if st.seen_true {
                    st.seen_false_after_true = true;
                }
                cv.notify_all();
            }))
        }
    }

    #[test]
    fn set_fx_interrupts_stalled_stream_and_ends_interruption() {
        let (player, events, _dev) = Player::offline(OfflineOptions::default()).unwrap();
        let entered = Arc::new(AtomicBool::new(false));
        let gate = Arc::new((
            Mutex::new(StallState {
                interrupted: false,
                seen_true: false,
                seen_false_after_true: false,
            }),
            Condvar::new(),
        ));
        let entered_src = Arc::clone(&entered);
        let gate_src = Arc::clone(&gate);
        let src = StallingWav {
            data: silent_wav(4),
            pos: 0,
            stall_after: 64 * 1024,
            armed: AtomicBool::new(true),
            entered: entered_src,
            gate: gate_src,
        };
        player.play(PlayItem::stream(1, Box::new(move || Ok(Box::new(src)))));

        let deadline = Instant::now() + Duration::from_secs(5);
        while !entered.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "decoder did not reach stalled read");
            std::thread::sleep(Duration::from_millis(5));
        }

        player.set_fx(
            1,
            ItemFx {
                speed: 1.25,
                ..ItemFx::default()
            },
        );

        let (mu, _) = &*gate;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let st = mu.lock().unwrap_or_else(PoisonError::into_inner);
            if st.seen_true && st.seen_false_after_true {
                break;
            }
            drop(st);
            assert!(Instant::now() < deadline, "set_fx did not interrupt and resume stream");
            std::thread::sleep(Duration::from_millis(5));
        }

        for ev in events.try_iter() {
            assert!(
                !matches!(ev, Event::Error { .. }),
                "unexpected error after set_fx interruption: {ev:?}"
            );
        }
    }

    #[test]
    fn default_options_use_low_latency_buffer_and_sub_block_cap() {
        let opts = PlayerOptions::default();
        assert_eq!(opts.output.max_block_frames, Some(MAX_BLOCK_FRAMES));
        #[cfg(target_os = "android")]
        assert_eq!(opts.output.buffer, Buffer::Driver);
        #[cfg(not(target_os = "android"))]
        assert_eq!(
            opts.output.buffer,
            Buffer::Fixed(BufferSize::Duration(Duration::from_millis(35)))
        );
    }

    struct TestLiveBackend {
        paused: Arc<AtomicBool>,
        pause_calls: Arc<AtomicU64>,
        warm_window: Duration,
    }

    impl Backend for TestLiveBackend {
        fn ensure_open(&mut self) -> Result<(), String> {
            Ok(())
        }
        fn is_open(&self) -> bool {
            true
        }
        fn pause(&mut self) {
            self.paused.store(true, Ordering::Release);
            self.pause_calls.fetch_add(1, Ordering::AcqRel);
        }
        fn resume(&mut self) {
            self.paused.store(false, Ordering::Release);
        }
        fn maintain(&mut self) -> Vec<BackendNote> {
            Vec::new()
        }
        fn callback_driven_transport(&self) -> bool {
            true
        }
        fn pause_warm_window(&self) -> Duration {
            self.warm_window
        }
    }

    fn wait_until(timeout: Duration, mut pred: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while !pred() {
            assert!(Instant::now() < deadline, "timed out waiting for condition");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn recv_matching(
        events: &Receiver<Event>,
        timeout: Duration,
        mut pred: impl FnMut(&Event) -> bool,
    ) -> Event {
        let deadline = Instant::now() + timeout;
        loop {
            let rem = deadline
                .checked_duration_since(Instant::now())
                .expect("timed out waiting for matching event");
            let ev = events
                .recv_timeout(rem)
                .expect("timed out waiting for matching event");
            if pred(&ev) {
                return ev;
            }
        }
    }

    struct CursorWav(io::Cursor<Vec<u8>>);
    impl Read for CursorWav {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.0.read(buf)
        }
    }
    impl Seek for CursorWav {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            self.0.seek(pos)
        }
    }
    impl ByteSource for CursorWav {
        fn byte_len(&self) -> Option<u64> {
            Some(self.0.get_ref().len() as u64)
        }
        fn format_hint(&self) -> &str {
            "wav"
        }
    }

    #[test]
    fn live_backend_delays_transport_events_by_latency_and_cancels_rapid_spam() {
        let parts = Parts::new();
        let paused = Arc::new(AtomicBool::new(false));
        let pause_calls = Arc::new(AtomicU64::new(0));
        let manual = Arc::new(ManualClock::default());
        manual.set_latency(Duration::from_millis(120));
        let _ = parts.clock.set(PlayClock::Manual(Arc::clone(&manual)));
        let mut device = OfflineDevice::new(
            OfflineOptions::default(),
            RenderHandle(Arc::clone(&parts.renderer)),
            manual,
            Arc::clone(&paused),
            Arc::clone(&parts.shared),
        );
        let backend = TestLiveBackend {
            paused: Arc::clone(&paused),
            pause_calls: Arc::clone(&pause_calls),
            warm_window: Duration::from_millis(200),
        };
        let (player, events) = parts.start(Box::new(backend), None).unwrap();

        let wav = silent_wav(4);
        player.play(PlayItem::stream(
            1,
            Box::new(move || Ok(Box::new(CursorWav(io::Cursor::new(wav))))),
        ));
        let _ = device.render(2048);
        let render_t = Instant::now();
        // Must NOT fire immediately before the 120 ms output latency elapses.
        assert!(
            events
                .try_iter()
                .all(|e| !matches!(e, Event::Started { .. })),
            "Started emitted before audio latency elapsed"
        );
        let ev = recv_matching(&events, Duration::from_secs(2), |e| {
            matches!(e, Event::Started { id: 1, .. })
        });
        assert!(matches!(ev, Event::Started { id: 1, .. }));
        assert!(
            render_t.elapsed() >= Duration::from_millis(70),
            "Started arrived too early: {:?}",
            render_t.elapsed()
        );

        // Pause: Event::Paused must wait for fade + latency, and device must stay warm!
        player.pause();
        wait_until(Duration::from_secs(2), || player.is_paused());
        let pause_t = Instant::now();
        let _ = device.render(1024);
        assert!(
            events.try_iter().all(|e| e != Event::Paused),
            "Paused emitted before audio latency elapsed"
        );
        let _ = recv_matching(&events, Duration::from_secs(2), |e| *e == Event::Paused);
        assert!(
            pause_t.elapsed() >= Duration::from_millis(70),
            "Paused arrived too early: {:?}",
            pause_t.elapsed()
        );
        assert_eq!(
            pause_calls.load(Ordering::Acquire),
            0,
            "stream must stay warm inside PAUSE_WARM_WINDOW"
        );

        // Resume inside warm window: zero OS pause/resume calls, audible-timed Event::Resumed.
        player.resume();
        wait_until(Duration::from_secs(2), || !player.is_paused());
        let resume_t = Instant::now();
        let _ = device.render(1024);
        assert!(
            events.try_iter().all(|e| e != Event::Resumed),
            "Resumed emitted before audio latency elapsed"
        );
        let _ = recv_matching(&events, Duration::from_secs(2), |e| *e == Event::Resumed);
        assert!(
            resume_t.elapsed() >= Duration::from_millis(70),
            "Resumed arrived too early: {:?}",
            resume_t.elapsed()
        );
        assert_eq!(pause_calls.load(Ordering::Acquire), 0);

        // Sub-latency Pause -> Resume spam cancels queued Event::Paused cleanly.
        player.pause();
        wait_until(Duration::from_secs(2), || player.is_paused());
        let _ = device.render(1024);
        std::thread::sleep(Duration::from_millis(10));
        player.resume();
        wait_until(Duration::from_secs(2), || !player.is_paused());
        let _ = device.render(1024);
        std::thread::sleep(Duration::from_millis(160));
        let leaked: Vec<_> = events
            .try_iter()
            .filter(|e| matches!(e, Event::Paused | Event::Resumed))
            .collect();
        assert!(
            leaked.is_empty(),
            "superseded Pause->Resume spam leaked events: {leaked:?}"
        );

        // Letting a pause sit past the warm window eventually pauses the device.
        player.pause();
        wait_until(Duration::from_secs(2), || player.is_paused());
        let _ = device.render(1024);
        let _ = recv_matching(&events, Duration::from_secs(2), |e| *e == Event::Paused);
        wait_until(Duration::from_secs(2), || pause_calls.load(Ordering::Acquire) >= 1);
    }

    #[test]
    fn manual_play_reuses_preloaded_next_stream_without_reopening() {
        use std::sync::atomic::AtomicUsize;

        let (player, events, mut dev) = Player::offline(OfflineOptions::default()).unwrap();
        let wav1 = silent_wav(3);
        let wav2 = silent_wav(3);
        let opens = Arc::new(AtomicUsize::new(0));

        player.play(
            PlayItem::stream(
                1,
                Box::new(move || Ok(Box::new(CursorWav(io::Cursor::new(wav1))))),
            )
            .with_source_key("svc:track-1"),
        );

        let opens_next = Arc::clone(&opens);
        let wav2_next = wav2.clone();
        player.set_next(
            PlayItem::stream(
                2,
                Box::new(move || {
                    opens_next.fetch_add(1, Ordering::AcqRel);
                    Ok(Box::new(CursorWav(io::Cursor::new(wav2_next))))
                }),
            )
            .with_source_key("svc:track-2"),
        );

        let _ = dev.render(2048);
        wait_until(Duration::from_secs(2), || opens.load(Ordering::Acquire) == 1);
        // Give decoder a moment to receive DecCmd::Opened and store self.next.
        std::thread::sleep(Duration::from_millis(30));

        let opens_play = Arc::clone(&opens);
        player.play(
            PlayItem::stream(
                2,
                Box::new(move || {
                    opens_play.fetch_add(1, Ordering::AcqRel);
                    Ok(Box::new(CursorWav(io::Cursor::new(wav2))))
                }),
            )
            .with_source_key("svc:track-2"),
        );

        let _ = dev.render(4096);
        let ev = recv_matching(&events, Duration::from_secs(2), |e| {
            matches!(e, Event::TrackChanged { from: 1, to: 2, .. })
        });
        assert!(matches!(ev, Event::TrackChanged { from: 1, to: 2, .. }));
        assert_eq!(
            opens.load(Ordering::Acquire),
            1,
            "manual Play should promote preloaded next without reopening"
        );
    }
}
