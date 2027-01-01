//! The decoder thread: decodes, resamples, mixes (gapless / crossfade) and
//! feeds the ring the audio callback drains.
//!
//! Everything the callback needs to know about *where* things happen in the
//! sample stream is written to the mark queue before the samples themselves
//! (see [`crate::render`]).

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use rtrb::Producer;

use crate::cancel::{Slot, cancelled};
use crate::channels;
use crate::decode::{
    self, FrameSource, PcmFrames, ProgressiveRead, ProgressiveStemPair, ProgressiveStems,
    ReadStatus, StemPair,
};
use crate::formant::Formant;
use crate::fx::Chain;
use crate::openers::{Openers, Start as Open};
use crate::render::{Mark, Start};
use crate::resample::StreamResampler;
use crate::shared::{LogLimiter, Shared, frames_to_ns, ns_to_frames};
use crate::types::{DecodeError, ItemFx, ItemSource, PlayItem, ReuseKey, Speed, StemPaths, gcd};

#[path = "pipeline_stream.rs"]
mod pipeline_stream;
use pipeline_stream::*;

/// Frames produced per step. Small enough that commands are answered
/// promptly, large enough to keep per-chunk overhead negligible.
const CHUNK_FRAMES: usize = 1024;
/// How much audio the decoder keeps ready in the ring. This is the headroom
/// against everything that can hold the decoder thread up: a stream read
/// waiting for the network, a slow disk, a busy CPU. Seeks, replaces and
/// stops flush the ring, so it costs no latency there; only a normalization
/// toggle is heard this much later.
const FILL_TARGET_MS: u64 = 1000;
/// One decoder step taking longer than this is logged (rate-limited): it
/// is what eats the headroom above and the evidence when the output ran dry.
const SLOW_STEP: Duration = Duration::from_millis(150);
/// At most one slow-step warning this often.
const SLOW_STEP_LOG_EVERY: Duration = Duration::from_secs(10);
/// How long a gain that changes while its item sounds takes to get there
/// ([`Player::set_gain`](crate::Player::set_gain)): long enough not to be
/// heard as a step.
const GAIN_GLIDE: Duration = Duration::from_millis(400);

thread_local! {
    /// The slot of the item whose opener runs on this thread.
    static OPENING: std::cell::RefCell<Option<Arc<Slot>>> = const { std::cell::RefCell::new(None) };
}

/// Runs a stream's opener with its slot known to [`open_wanted`].
fn opening(
    slot: Option<Arc<Slot>>,
    open: crate::types::StreamOpener,
) -> Result<Box<dyn crate::types::ByteSource>, String> {
    OPENING.with(|o| *o.borrow_mut() = slot);
    let opened = open();
    OPENING.with(|o| *o.borrow_mut() = None);
    opened
}

/// For a [`StreamOpener`](crate::StreamOpener), while it runs: whether the
/// item it opens is still wanted. A service lookup the opener waits for
/// (before the stream exists, so before an
/// [`interrupter`](crate::ByteSource::interrupter) can reach it) should
/// give up once this says false: the item was superseded (another play, a
/// stop, a new next item). Asked outside an opener, it always says true.
pub fn open_wanted() -> impl Fn() -> bool + Send + Sync + 'static {
    let slot = OPENING.with(|o| o.borrow().clone());
    move || !cancelled(slot.as_ref())
}

/// Commands for the decoder thread.
pub(crate) enum DecCmd {
    /// `slot`: see [`crate::cancel`] (none for a PCM source).
    Play {
        item: PlayItem,
        gen_id: u64,
        slot: Option<Arc<Slot>>,
    },
    SetNext(PlayItem, Option<Arc<Slot>>),
    ClearNext,
    /// `id` is the item the listener saw when asking; `woke`, the items
    /// the seek interrupted (see [`crate::cancel`]).
    Seek {
        pos: Duration,
        id: u64,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    Stop {
        gen_id: u64,
    },
    /// New speed, tone and reverb for item `id` (playing or prepared).
    /// `woke`: the items interrupted so the change is not stuck behind a
    /// stalled stream read (see [`crate::cancel`]).
    SetFx {
        id: u64,
        fx: ItemFx,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    /// A new loudness correction for item `id` (playing, prepared or
    /// opening).
    SetGain {
        id: u64,
        gain_db: f32,
    },
    /// Hot-attaches instrumental and vocal stems to item `id` (playing,
    /// prepared, or opening).
    AttachStems {
        id: u64,
        stems: StemPaths,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    /// Hot-attaches progressive chunk-streaming stems to item `id` (playing,
    /// prepared, or opening).
    AttachProgressiveStems {
        id: u64,
        stems: Arc<ProgressiveStems>,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    /// Detaches stems from item `id`, returning to its original source.
    DetachStems {
        id: u64,
        gen_id: u64,
        woke: Vec<Arc<Slot>>,
    },
    /// An item (a stream, or a file set as next) finished opening on its
    /// opener thread.
    Opened {
        token: u64,
        result: Result<Item, (u64, DecodeError)>,
    },
    /// A deferred backup stream finished opening on an opener thread for
    /// [`DecCmd::DetachStems`].
    BackupOpened {
        token: u64,
        item_id: u64,
        result: Result<OpenedBackup, (Option<ItemSource>, DecodeError)>,
    },
    /// Wakes the decoder from a paused park without affecting `sh.inflight`.
    Wake,
    Shutdown,
}

/// What the decoder thread reports to the control thread.
pub(crate) enum DecEvent {
    /// An item was opened; its length is known now (if at all).
    Opened {
        id: u64,
        duration: Option<Duration>,
    },
    Error {
        id: Option<u64>,
        message: String,
    },
    /// Non-fatal karaoke stem attachment/swap error.
    StemError {
        id: u64,
        message: String,
    },
    /// A seek was ignored without a flush: the position it was waiting for
    /// will never be applied.
    SeekDropped {
        gen_id: u64,
    },
}

/// Decoded, resampled, channel-mapped audio of one item at the device format.
/// How the item being produced began in the pushed stream. The decoder
/// runs about a second ahead of the listener, so "the current item" here
/// may not be heard yet, with the end of the one before it still in the
/// ring: what may be done to it depends on how it got there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Began {
    /// After a flush (a play, a seek): nothing older is worth keeping.
    Flush,
    /// At a gapless join, at these indices of the pushed main and vocal streams.
    Boundary { at: u64, vocal_at: u64 },
    /// Inside a crossfade: its start is mixed with the item before it.
    Mixed,
}

/// In-flight async reopen of a deferred original stream backup during stem
/// detach, running on the opener pool instead of blocking the decoder thread.
struct PendingDetach {
    token: u64,
    item_id: u64,
    slot: Option<Arc<Slot>>,
    reopening: bool,
    is_next: bool,
    detach_wanted: bool,
    revert_on_fail: bool,
}

/// Pending or deferred stem operation for an item.
#[derive(Clone)]
enum StemAttach {
    Paths(StemPaths),
    Progressive(Arc<ProgressiveStems>),
    Detach,
}

fn apply_stem_swap(
    item: &mut Item,
    stems: StemAttach,
    pos_ns: u64,
) -> Result<Option<u64>, DecodeError> {
    match stems {
        StemAttach::Paths(paths) => item.attach_stems_at(paths, pos_ns).map(Some),
        StemAttach::Progressive(prog) => item.attach_progressive_stems_at(prog, pos_ns).map(Some),
        StemAttach::Detach => item.detach_stems_at(pos_ns),
    }
}

pub(crate) struct Decoder {
    rx: Receiver<DecCmd>,
    /// Where opener threads post [`DecCmd::Opened`].
    tx: Sender<DecCmd>,
    /// Last token handed to an opener thread.
    open_seq: u64,
    /// The opener threads.
    openers: Openers,
    /// A `Play` of a stream waiting for its opener: `(token, gen_id, item id)`.
    pending_play: Option<(u64, u64, u64)>,
    /// The slot of that item.
    pending_play_slot: Option<Arc<Slot>>,
    /// Tokens of superseded opens no longer counted in flight.
    released: Vec<u64>,
    /// A seek of that item asked for meanwhile: `(position, gen_id)`.
    pending_seek: Option<(Duration, u64)>,
    /// A `SetNext` of a file or stream waiting for its opener (token). While
    /// it is set, the current item does not end into nothing: it waits.
    pending_next: Option<u64>,
    /// The slot of that item.
    pending_next_slot: Option<Arc<Slot>>,
    /// That pending next item is a local file: it opens in moments, so the
    /// current item holds just short of its end for it (see
    /// [`Self::hold_for_next`]).
    pending_next_file: bool,
    /// A cancelled pending next item's `Opened` arrived ahead of the command
    /// (`SetNext`/`ClearNext`/`Play`/`Stop`) that cancelled it.
    awaiting_next_cmd: bool,
    /// Id of that pending next item.
    pending_next_id: Option<u64>,
    /// Source identity of that pending next item, for promotion on `Play`.
    pending_next_key: Option<ReuseKey>,
    /// A change of speed, tone and reverb asked for an item that is still
    /// opening: applied when it is open.
    pending_fx: Option<(u64, ItemFx)>,
    /// A gain asked for an item that is still opening: its gain when open.
    pending_gain: Option<(u64, f32)>,
    /// Stems attached or detached for an item still opening.
    pending_stems: Option<(u64, StemAttach)>,
    /// Deferred original stream backups currently opening off the decoder thread.
    pending_detaches: Vec<PendingDetach>,
    events: Sender<DecEvent>,
    sh: Arc<Shared>,
    ring: Producer<f32>,
    vocal_ring: Producer<f32>,
    ring_capacity: usize,
    marks: Producer<Mark>,
    pushed: u64,
    vocal_pushed: u64,
    /// Range `[at, skip_to)` of samples in the ring queued to be skipped by a
    /// pending boundary mark (`restart_unheard`), so they are not counted as
    /// playable headroom against `fill_target`.
    skip_window: Option<(u64, u64)>,
    vocal_skip_window: Option<(u64, u64)>,
    cfg: Cfg,
    fill_target: usize,
    last_gen: u64,
    /// Generation of the newest `Play`; a flush that reconfigures the device
    /// must announce the item if the callback never applied that play.
    play_gen: u64,

    cur: Option<Active>,
    next: Option<Active>,
    xfade: Option<Crossfade>,
    tail: Option<Tail>,
    cur_began: Began,
    /// A change of speed, tone and reverb for the item being produced that
    /// has to wait until the listener reaches it (see [`Self::set_fx`]).
    deferred_fx: Option<(u64, ItemFx)>,
    /// A stem attach/detach waiting for the listener to reach an item whose
    /// start is mixed into a crossfade.
    deferred_stems: Option<(u64, StemAttach)>,

    buf: Vec<f32>,
    buf_b: Vec<f32>,
    vocal_buf: Vec<f32>,
    vocal_buf_b: Vec<f32>,
    /// Wait only briefly next time: a live source had nothing yet.
    short_wait: bool,
    /// Rate limit of the slow-step warning: when it last went out, and the
    /// slow steps since then.
    slow_log: LogLimiter,
}

enum Step {
    Worked,
    Idle,
}

impl Decoder {
    pub(crate) fn new(
        rx: Receiver<DecCmd>,
        tx: Sender<DecCmd>,
        events: Sender<DecEvent>,
        sh: Arc<Shared>,
        ring: Producer<f32>,
        vocal_ring: Producer<f32>,
        marks: Producer<Mark>,
    ) -> Self {
        let ring_capacity = ring.buffer().capacity().min(vocal_ring.buffer().capacity());
        Self {
            rx,
            tx,
            open_seq: 0,
            openers: Openers::default(),
            pending_play: None,
            pending_play_slot: None,
            released: Vec::new(),
            pending_seek: None,
            pending_next: None,
            pending_next_slot: None,
            pending_next_file: false,
            awaiting_next_cmd: false,
            pending_next_id: None,
            pending_next_key: None,
            pending_fx: None,
            pending_gain: None,
            pending_stems: None,
            pending_detaches: Vec::new(),
            events,
            sh,
            ring,
            vocal_ring,
            ring_capacity,
            marks,
            pushed: 0,
            vocal_pushed: 0,
            skip_window: None,
            vocal_skip_window: None,
            cfg: Cfg::default(),
            fill_target: 0,
            last_gen: 0,
            play_gen: 0,
            cur: None,
            next: None,
            xfade: None,
            tail: None,
            cur_began: Began::Flush,
            deferred_fx: None,
            deferred_stems: None,
            buf: Vec::with_capacity(CHUNK_FRAMES * 2),
            buf_b: Vec::with_capacity(CHUNK_FRAMES * 2),
            vocal_buf: Vec::with_capacity(CHUNK_FRAMES * 2),
            vocal_buf_b: Vec::with_capacity(CHUNK_FRAMES * 2),
            short_wait: false,
            slow_log: LogLimiter::new(SLOW_STEP_LOG_EVERY),
        }
    }

    pub(crate) fn run(mut self) {
        // Above normal/background work (sound analysis, torrent hashing) so the
        // ring never runs dry, without claiming TIME_CRITICAL/Highest and
        // preempting UI rendering unnecessarily.
        let priority = thread_priority::ThreadPriorityValue::try_from(70u8)
            .map(thread_priority::ThreadPriority::Crossplatform)
            .unwrap_or(thread_priority::ThreadPriority::Max);
        if let Err(e) = thread_priority::set_current_thread_priority(priority) {
            log::debug!("audio: decoder thread priority: {e:?}");
        }
        // How late the thread woke from its last idle wait, and how much
        // audio was ready before that wait.
        let mut woke_late = Duration::ZERO;
        let mut buffered_before = None;
        loop {
            loop {
                match self.rx.try_recv() {
                    Ok(cmd) => {
                        if !self.handle(cmd) {
                            return;
                        }
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            self.check_config();
            self.try_deferred_fx();
            self.try_deferred_stems();
            let buffered = buffered_before.take().unwrap_or_else(|| self.buffered_ms());
            let began = Instant::now();
            let step = self.pump();
            self.note_step_time(began, std::mem::take(&mut woke_late), buffered);
            self.sh.decoder_idle.store(
                self.cur.is_none() && self.xfade.is_none(),
                Ordering::Release,
            );
            if matches!(step, Step::Idle) {
                // Park indefinitely when nothing is playing OR when paused with
                // the ring already filled (resuming/seeking/playing wakes `rx`
                // directly via `DecCmd::Wake` or the transport command).
                let paused_park = self.sh.pause_req.load(Ordering::Acquire)
                    && !self.short_wait
                    && self.deferred_fx.is_none()
                    && self.deferred_stems.is_none()
                    && self.pending_detaches.is_empty();
                if (self.cur.is_none() && self.xfade.is_none()) || paused_park {
                    let Ok(cmd) = self.rx.recv() else { return };
                    if !self.handle(cmd) {
                        return;
                    }
                    continue;
                }
                let ready_ms = self.buffered_ms();
                let wait = if self.short_wait {
                    Duration::from_millis(2)
                } else if self.deferred_fx.is_some()
                    || self.deferred_stems.is_some()
                    || self.xfade.is_some()
                    || self.pending_next.is_some()
                    || self.tail.is_some()
                    || self.cfg.rate == 0
                {
                    Duration::from_millis(8)
                } else {
                    Duration::from_millis((ready_ms / 8).clamp(8, 60))
                };
                buffered_before = Some(ready_ms);
                let waited = Instant::now();
                match self.rx.recv_timeout(wait) {
                    Ok(cmd) => {
                        if !self.handle(cmd) {
                            return;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        // A starved thread wakes long after it asked to:
                        // that eats the headroom as surely as a slow step.
                        woke_late = waited.elapsed().saturating_sub(wait);
                    }
                    Err(RecvTimeoutError::Disconnected) => return,
                }
            }
        }
    }

    // ----- commands -------------------------------------------------------

    /// Returns `false` to shut down.
    fn handle(&mut self, cmd: DecCmd) -> bool {
        let counted = !matches!(cmd, DecCmd::Shutdown | DecCmd::Wake);
        let keep_going = self.dispatch(cmd);
        self.sh.decoder_idle.store(
            self.cur.is_none() && self.xfade.is_none(),
            Ordering::Release,
        );
        if counted {
            self.sh.inflight.fetch_sub(1, Ordering::AcqRel);
        }
        keep_going
    }

    fn dispatch(&mut self, cmd: DecCmd) -> bool {
        match cmd {
            DecCmd::Play { item, gen_id, slot } => self.play(item, gen_id, slot),
            DecCmd::SetNext(item, slot) => self.set_next(item, slot),
            DecCmd::ClearNext => {
                self.awaiting_next_cmd = false;
                self.next = None;
                self.release_next();
                self.release_next_detaches();
                self.pending_next_slot = None;
                self.pending_next_key = None;
            }
            DecCmd::Seek {
                pos,
                id,
                gen_id,
                woke,
            } => {
                // Taken: the reads it interrupted wait again, unless a
                // newer seek is on its way too.
                for s in &woke {
                    s.end_interrupt();
                }
                self.seek(pos, id, gen_id);
            }
            DecCmd::Stop { gen_id } => {
                self.awaiting_next_cmd = false;
                self.release_play();
                self.pending_play_slot = None;
                self.drop_pending_seek();
                self.release_next();
                self.release_all_detaches();
                self.pending_next_slot = None;
                self.pending_next_key = None;
                self.pending_stems = None;
                self.deferred_fx = None;
                self.deferred_stems = None;
                self.last_gen = gen_id;
                self.cur = None;
                self.next = None;
                self.xfade = None;
                self.push_flush(gen_id, None);
            }
            DecCmd::SetFx {
                id,
                fx,
                gen_id,
                woke,
            } => {
                for s in &woke {
                    s.end_interrupt();
                }
                self.set_fx(id, fx, gen_id);
            }
            DecCmd::SetGain { id, gain_db } => self.set_gain(id, gain_db),
            DecCmd::AttachStems {
                id,
                stems,
                gen_id,
                woke,
            } => {
                for s in &woke {
                    s.end_interrupt();
                }
                self.set_stems(id, StemAttach::Paths(stems), gen_id);
            }
            DecCmd::AttachProgressiveStems {
                id,
                stems,
                gen_id,
                woke,
            } => {
                for s in &woke {
                    s.end_interrupt();
                }
                self.set_stems(id, StemAttach::Progressive(stems), gen_id);
            }
            DecCmd::DetachStems { id, gen_id, woke } => {
                for s in &woke {
                    s.end_interrupt();
                }
                self.set_stems(id, StemAttach::Detach, gen_id);
            }
            DecCmd::Opened { token, result } => {
                if let Some(i) = self.released.iter().position(|t| *t == token) {
                    // No longer counted (see `release`): `handle` counts it
                    // off once more.
                    self.released.swap_remove(i);
                    self.sh.inflight.fetch_add(1, Ordering::AcqRel);
                }
                self.opened(token, result);
            }
            DecCmd::BackupOpened {
                token,
                item_id,
                result,
            } => {
                if let Some(i) = self.released.iter().position(|t| *t == token) {
                    self.released.swap_remove(i);
                    self.sh.inflight.fetch_add(1, Ordering::AcqRel);
                }
                self.backup_opened(token, item_id, result);
            }
            DecCmd::Wake => {}
            DecCmd::Shutdown => return false,
        }
        true
    }

    /// Opens an item on an opener thread (see [`crate::openers`]); the
    /// result comes back as [`DecCmd::Opened`] with the returned token.
    /// Counted as a command in flight until then (the offline device waits
    /// for it), or until it turns out it will not open (cancelled first).
    fn open_async(&mut self, item: PlayItem, slot: Option<Arc<Slot>>) -> u64 {
        self.open_seq += 1;
        let token = self.open_seq;
        let id = item.id;
        self.sh.inflight.fetch_add(1, Ordering::AcqRel);
        let tx = self.tx.clone();
        let sh = Arc::clone(&self.sh);
        let job_slot = slot.clone();
        self.openers.submit(
            slot,
            Box::new(move |start| {
                let result = match start {
                    Open::Run => Item::open(item, job_slot),
                    Open::Skip => Err((id, DecodeError::Stream("cancelled".into()))),
                    Open::Failed(e) => Err((
                        id,
                        DecodeError::Stream(format!("cannot start opener: {e}")),
                    )),
                };
                if tx.send(DecCmd::Opened { token, result }).is_err() {
                    sh.inflight.fetch_sub(1, Ordering::AcqRel);
                }
            }),
        );
        token
    }

    /// The pending play's open is superseded (see [`Self::release`]).
    fn release_play(&mut self) {
        if let Some((token, _, _)) = self.pending_play.take() {
            self.release(token);
        }
    }

    /// The pending next item's open is superseded (see [`Self::release`]).
    fn release_next(&mut self) {
        if let Some(token) = self.pending_next.take() {
            self.release(token);
        }
    }

    /// An open superseded is no longer a command in flight: the offline
    /// device does not wait for it (its result is dropped when it comes,
    /// whenever an open that cannot be interrupted returns).
    fn release(&mut self, token: u64) {
        self.sh.inflight.fetch_sub(1, Ordering::AcqRel);
        self.released.push(token);
    }

    fn release_detaches_where(&mut self, mut pred: impl FnMut(&PendingDetach) -> bool) {
        let mut i = 0;
        while i < self.pending_detaches.len() {
            if pred(&self.pending_detaches[i]) {
                let p = self.pending_detaches.swap_remove(i);
                if p.reopening
                    && let Some(slot) = &p.slot
                {
                    slot.finish_reopen();
                }
                self.release(p.token);
            } else {
                i += 1;
            }
        }
    }

    fn release_all_detaches(&mut self) {
        self.release_detaches_where(|_| true);
    }

    fn release_next_detaches(&mut self) {
        self.release_detaches_where(|p| p.is_next);
    }

    /// Reopens a deferred original stream backup on the opener thread pool so
    /// network I/O and probing never block the real-time decoder thread.
    fn open_backup_async(
        &mut self,
        item_id: u64,
        source: ItemSource,
        slot: Option<Arc<Slot>>,
        fallback_total: Option<(u64, u32)>,
        is_next: bool,
        revert_on_fail: bool,
    ) {
        let reopening = slot.as_ref().is_some_and(|s| s.begin_reopen());
        self.open_seq += 1;
        let token = self.open_seq;
        self.sh.inflight.fetch_add(1, Ordering::AcqRel);
        let tx = self.tx.clone();
        let sh = Arc::clone(&self.sh);
        let job_slot = slot.clone();
        self.openers.submit(
            slot.clone(),
            Box::new(move |start| {
                let result = match start {
                    Open::Run => open_backup_source(source, job_slot, fallback_total),
                    Open::Skip => Err((Some(source), DecodeError::Stream("cancelled".into()))),
                    Open::Failed(e) => Err((
                        Some(source),
                        DecodeError::Stream(format!("cannot start opener: {e}")),
                    )),
                };
                if tx
                    .send(DecCmd::BackupOpened {
                        token,
                        item_id,
                        result,
                    })
                    .is_err()
                {
                    sh.inflight.fetch_sub(1, Ordering::AcqRel);
                }
            }),
        );
        self.pending_detaches.push(PendingDetach {
            token,
            item_id,
            slot,
            reopening,
            is_next,
            detach_wanted: true,
            revert_on_fail,
        });
    }

    fn backup_opened(
        &mut self,
        token: u64,
        item_id: u64,
        result: Result<OpenedBackup, (Option<ItemSource>, DecodeError)>,
    ) {
        let Some(pos) = self.pending_detaches.iter().position(|p| p.token == token) else {
            return;
        };
        let pending = self.pending_detaches.swap_remove(pos);
        if pending.reopening
            && let Some(slot) = &pending.slot
        {
            slot.finish_reopen();
        }
        let target_item = if let Some(x) = self.xfade.as_mut().filter(|x| x.to.id() == item_id) {
            Some(&mut x.to.item)
        } else if let Some(cur) = self.cur.as_mut().filter(|c| c.id() == item_id) {
            Some(&mut cur.item)
        } else if let Some(next) = self.next.as_mut().filter(|n| n.id() == item_id) {
            Some(&mut next.item)
        } else {
            None
        };
        let Some(item) = target_item else {
            return;
        };
        if item.cancelled() {
            return;
        }
        match result {
            Ok(opened) => {
                item.install_opened_backup(opened);
                if pending.detach_wanted {
                    let gen_id = self.last_gen;
                    self.set_stems(item_id, StemAttach::Detach, gen_id);
                    if pending.revert_on_fail
                        && self
                            .deferred_stems
                            .as_ref()
                            .is_none_or(|(id, _)| *id != item_id)
                        && self
                            .cur
                            .as_ref()
                            .is_some_and(|c| c.id() == item_id && c.item.is_progressive_stems())
                    {
                        self.finish_current();
                    }
                }
            }
            Err((maybe_source, e)) => {
                if let Some(source) = maybe_source {
                    item.restore_deferred_backup(source);
                }
                let gave_way = item.gave_way();
                if !gave_way && pending.detach_wanted {
                    if pending.revert_on_fail {
                        self.report(Some(item_id), &e);
                    } else {
                        self.report_stem(item_id, &e);
                    }
                }
                if pending.revert_on_fail
                    && self
                        .cur
                        .as_ref()
                        .is_some_and(|c| c.id() == item_id && c.item.is_progressive_stems())
                {
                    self.finish_current();
                }
            }
        }
    }

    /// A stream finished opening: start it, or make it the next item, if it
    /// is still wanted.
    fn opened(&mut self, token: u64, result: Result<Item, (u64, DecodeError)>) {
        if let Some((want, gen_id, _)) = self.pending_play
            && want == token
        {
            self.pending_play = None;
            let slot = self.pending_play_slot.take();
            let seek = self.pending_seek.take();
            if cancelled(slot.as_ref()) {
                // Superseded by a play or a stop that is on its way: not
                // started, nothing reported.
                if let Some((_, seek_gen)) = seek {
                    let _ = self.events.send(DecEvent::SeekDropped { gen_id: seek_gen });
                }
                return;
            }
            match result {
                Ok(mut item) => {
                    let id = item.id;
                    if let Some((_, fx)) = self.pending_fx.take_if(|(want, _)| *want == id) {
                        item.set_fx(fx);
                    }
                    if let Some((_, gain)) = self.pending_gain.take_if(|(want, _)| *want == id) {
                        item.gain_db = gain;
                    }
                    if let Some((_, want_stems)) =
                        self.pending_stems.take_if(|(want, _)| *want == id)
                    {
                        self.apply_pending_stems(&mut item, want_stems);
                    }
                    self.start_item(item, gen_id);
                    if let Some((pos, seek_gen)) = seek {
                        self.seek(pos, id, seek_gen);
                    }
                }
                Err((id, e)) => {
                    self.report(Some(id), &e);
                    if let Some((_, seek_gen)) = seek {
                        let _ = self.events.send(DecEvent::SeekDropped { gen_id: seek_gen });
                    }
                }
            }
        } else if self.pending_next == Some(token) {
            self.pending_next = None;
            self.pending_next_key = None;
            if cancelled(self.pending_next_slot.take().as_ref()) {
                // Superseded by a SetNext / ClearNext / Play / Stop that is
                // still on its way through the control thread: hold the
                // current item at EOF until that command arrives.
                self.awaiting_next_cmd = true;
            } else {
                self.accept_next(result);
            }
        }
        // Anything else was superseded meanwhile and is dropped.
    }

    fn report(&self, id: Option<u64>, error: &DecodeError) {
        let _ = self.events.send(DecEvent::Error {
            id,
            message: error.to_string(),
        });
    }

    fn report_stem(&self, id: u64, error: &DecodeError) {
        let _ = self.events.send(DecEvent::StemError {
            id,
            message: error.to_string(),
        });
    }

    fn is_active_id(&self, id: u64) -> bool {
        self.cur.as_ref().is_some_and(|c| c.id() == id)
            || self.xfade.as_ref().is_some_and(|x| x.to.id() == id)
    }

    fn play(&mut self, item: PlayItem, gen_id: u64, slot: Option<Arc<Slot>>) {
        let want_key = item.reuse_key();
        let matched_next = want_key.as_ref().is_some_and(|k| {
            self.next
                .as_ref()
                .is_some_and(|n| n.item.reuse_key.as_ref() == Some(k) && !n.item.cancelled())
        });
        let matched_pending_next = !matched_next
            && want_key.as_ref().is_some_and(|k| {
                self.pending_next.is_some()
                    && self.pending_next_key.as_ref() == Some(k)
                    && !cancelled(self.pending_next_slot.as_ref())
            });
        let promoted_next = if matched_next { self.next.take() } else { None };
        let promoted_pending = if matched_pending_next {
            let token = self.pending_next.take();
            let pslot = self.pending_next_slot.take();
            self.pending_next_file = false;
            self.pending_next_id = None;
            self.pending_next_key = None;
            token.map(|t| (t, pslot))
        } else {
            None
        };

        self.awaiting_next_cmd = false;
        self.release_play();
        self.pending_play_slot = None;
        if let Some(ref next) = promoted_next {
            let keep_id = next.id();
            self.release_detaches_where(|p| p.item_id != keep_id);
            for p in &mut self.pending_detaches {
                if p.item_id == keep_id {
                    p.is_next = false;
                }
            }
        } else {
            self.release_all_detaches();
        }
        if promoted_pending.is_none() {
            self.release_next();
            self.pending_next_slot = None;
            self.pending_next_key = None;
        }
        self.pending_fx = None;
        self.pending_gain = None;
        self.pending_stems = None;
        self.drop_pending_seek();

        // Reuse an already-preloaded `self.next` when manual Next/Play targets
        // the exact same source (avoids re-opening disk files or streams).
        if let Some(mut next) = promoted_next {
            let chained_into_it = self.cur.as_ref().is_some_and(|c| {
                c.stream
                    .as_ref()
                    .is_some_and(|s| s.chained && s.chain_id == Some(next.id()))
            });
            let fx_changed = next.item.fx != item.fx;
            if fx_changed {
                next.item.set_fx(item.fx);
                next.fx = None;
                next.voc_fx = None;
                next.fx_cfg = None;
            }
            next.item.gain_db = if item.gain_db.is_finite() {
                item.gain_db.clamp(-60.0, 30.0)
            } else {
                0.0
            };
            next.glide = None;
            let needs_rewind = chained_into_it || next.produced > 0 || next.start_src > 0;
            if needs_rewind {
                next.rewind();
            } else if fx_changed {
                next.stream = None;
            }
            if !next.stalled {
                self.next = None;
                self.start_active(next, gen_id);
                return;
            }
            let failed_id = next.id();
            self.release_detaches_where(|p| p.item_id == failed_id);
            if let Some(s) = &next.item.slot {
                s.cancel();
            }
        }

        // Adopt an in-flight `pending_next` open for the same item/source.
        if let Some((token, pslot)) = promoted_pending {
            self.xfade = None;
            self.next = None;
            self.cur = None;
            self.push_flush(self.last_gen, None);
            self.pending_play = Some((token, gen_id, item.id));
            self.pending_play_slot = pslot;
            self.pending_fx = Some((item.id, item.fx));
            let gain_db = if item.gain_db.is_finite() {
                item.gain_db.clamp(-60.0, 30.0)
            } else {
                0.0
            };
            self.pending_gain = Some((item.id, gain_db));
            return;
        }

        if item.source.is_stream() {
            // Cut what plays now and start the stream once it is open (even
            // when `stems` are attached, so a stem-open fallback to the network
            // stream runs on the opener thread instead of stalling the decoder).
            // The silence keeps the old generation, so until the start the
            // player reports the requested item at its start (and a seek of
            // it waits for it, see `seek`).
            self.xfade = None;
            self.next = None;
            self.cur = None;
            self.push_flush(self.last_gen, None);
            let id = item.id;
            let token = self.open_async(item, slot.clone());
            self.pending_play = Some((token, gen_id, id));
            self.pending_play_slot = slot;
            return;
        }
        match Item::open(item, slot) {
            Ok(item) => {
                self.next = None;
                self.start_item(item, gen_id);
            }
            Err((id, e)) => self.report(Some(id), &e),
        }
    }

    fn start_item(&mut self, mut item: Item, gen_id: u64) {
        if let Some(message) = item.stem_open_error.take() {
            let _ = self.events.send(DecEvent::StemError {
                id: item.id,
                message,
            });
        }
        self.start_active(Active::new(item), gen_id);
    }

    fn start_active(&mut self, active: Active, gen_id: u64) {
        let _ = self.events.send(DecEvent::Opened {
            id: active.item.id,
            duration: active.item.duration(),
        });
        let start = active.start_at(0, true);
        self.last_gen = gen_id;
        self.play_gen = gen_id;
        self.xfade = None;
        self.cur = Some(active);
        self.push_flush(gen_id, Some(start));
    }

    fn set_next(&mut self, item: PlayItem, slot: Option<Arc<Slot>>) {
        self.awaiting_next_cmd = false;
        self.release_next_detaches();
        // A change asked for the next item that was opening is over with it
        // (the new item brings its own).
        if self
            .pending_fx
            .is_some_and(|(id, _)| self.pending_play.is_none_or(|(_, _, playing)| playing != id))
        {
            self.pending_fx = None;
        }
        self.pending_gain = self.pending_gain.filter(|(id, _)| {
            self.pending_play
                .is_some_and(|(_, _, playing)| playing == *id)
        });
        if self
            .pending_stems
            .as_ref()
            .is_some_and(|(id, _)| self.pending_play.is_none_or(|(_, _, playing)| playing != *id))
        {
            self.pending_stems = None;
        }
        // Files (and local stem pairs) open on the opener thread too: probing
        // one (a cold disk, a virus scanner, a big embedded cover) can take
        // longer than the buffered audio, and this runs while the current item
        // plays.
        if !matches!(item.source, ItemSource::Pcm(_)) || item.stems.is_some() {
            self.next = None;
            self.pending_next_file =
                matches!(item.source, ItemSource::File(_)) || item.stems.is_some();
            self.pending_next_id = Some(item.id);
            self.pending_next_key = item.reuse_key();
            self.release_next();
            self.pending_next = Some(self.open_async(item, slot.clone()));
            self.pending_next_slot = slot;
            return;
        }
        self.release_next();
        self.pending_next_slot = None;
        self.pending_next_key = None;
        self.accept_next(Item::open(item, slot));
    }

    fn accept_next(&mut self, result: Result<Item, (u64, DecodeError)>) {
        match result {
            Ok(mut item) => {
                if let Some((_, fx)) = self.pending_fx.take_if(|(want, _)| *want == item.id) {
                    item.set_fx(fx);
                }
                if let Some((_, gain)) = self.pending_gain.take_if(|(want, _)| *want == item.id) {
                    item.gain_db = gain;
                }
                if let Some((_, want_stems)) =
                    self.pending_stems.take_if(|(want, _)| *want == item.id)
                {
                    self.apply_pending_stems(&mut item, want_stems);
                }
                if let Some(message) = item.stem_open_error.take() {
                    let _ = self.events.send(DecEvent::StemError {
                        id: item.id,
                        message,
                    });
                }
                let _ = self.events.send(DecEvent::Opened {
                    id: item.id,
                    duration: item.duration(),
                });
                self.next = Some(Active::new(item));
            }
            Err((id, e)) => {
                self.next = None;
                if self.is_active_id(id) {
                    // Repeat One preloading the same entry id: never report a
                    // fatal error against the still-playing copy.
                    log::warn!("preloading repeat copy of item {id} failed: {e}");
                } else {
                    self.report(Some(id), &e);
                }
            }
        }
    }

    fn drop_pending_seek(&mut self) {
        if let Some((_, gen_id)) = self.pending_seek.take() {
            let _ = self.events.send(DecEvent::SeekDropped { gen_id });
        }
    }

    fn seek(&mut self, pos: Duration, id: u64, gen_id: u64) {
        if self.pending_play.is_some_and(|(_, _, want)| want == id) {
            // The stream is still opening: seek once it is there.
            self.drop_pending_seek();
            self.pending_seek = Some((pos, gen_id));
            return;
        }
        // The callback trails the decoder by up to ~1 s, so the item the
        // listener saw may already be over here. Seeking its successor to a
        // position meant for another track would jump the wrong item (and
        // switch to it without an event).
        let producing = self
            .xfade
            .as_ref()
            .map(|x| x.to.id())
            .or_else(|| self.cur.as_ref().map(Active::id));
        if producing != Some(id) {
            let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            return;
        }
        // During a crossfade the audible item is the incoming one.
        if let Some(x) = self.xfade.take() {
            self.cur = Some(x.to);
        }
        let Some(cur) = self.cur.as_mut() else {
            return;
        };
        let mut target = (pos.as_secs_f64() * f64::from(cur.item.src_rate)).round() as u64;
        if let Some(total) = cur.item.total_src {
            target = target.min(total);
        }
        let id = cur.id();
        let start = cur.start_at(frames_to_ns(target, cur.item.src_rate), false);
        let was_chained = cur.stream.as_ref().is_some_and(|s| s.chained);
        let result = cur.reposition(target);
        if was_chained {
            // The resampler had read ahead into the next item: rewind it.
            if let Some(next) = self.next.as_mut() {
                next.rewind();
            }
        }
        match result {
            Ok(()) => {
                self.last_gen = gen_id;
                self.push_flush(gen_id, Some(start));
            }
            Err(_) if cur.item.gave_way() => {
                // A newer seek, a play or a stop is on its way and made
                // the reposition give way: that one decides.
                cur.stalled = true;
            }
            Err(e) => {
                self.report(Some(id), &e);
                // The source may have moved before failing: start over from
                // where the listener is, so state stays consistent.
                self.recover_after_failed_seek(gen_id);
            }
        }
    }

    fn recover_after_failed_seek(&mut self, gen_id: u64) {
        let sh = &self.sh;
        let Some(cur) = self.cur.as_mut() else { return };
        let id = cur.id();
        let pos_ns = sh.consumed.pos_of(id).unwrap_or(0);
        let frame = ns_to_frames(pos_ns, cur.item.src_rate);
        if cur.reposition(frame).is_ok() {
            let start = cur.start_at(pos_ns, false);
            self.last_gen = gen_id;
            self.push_flush(gen_id, Some(start));
        } else if cur.item.gave_way() {
            cur.stalled = true;
        } else {
            self.cur = None;
            self.push_flush(gen_id, None);
        }
    }

    /// `Player::set_fx`: the item's speed, tone and reverb change now. The
    /// playing item restarts where the listener is with the new sound (the
    /// buffered second of the old one is flushed, with the usual de-click
    /// fades, so the change is heard at once); a prepared next item simply
    /// starts with it.
    /// A new loudness correction for item `id` (its file's tags were read
    /// after it was asked to play): an item still opening takes it when
    /// open, one not started yet at once, one being produced glides to it
    /// ([`GAIN_GLIDE`]). What the ring already holds plays as it was.
    fn set_gain(&mut self, id: u64, gain_db: f32) {
        let gain_db = if gain_db.is_finite() {
            gain_db.clamp(-60.0, 30.0)
        } else {
            0.0
        };
        let opening = self.pending_play.is_some_and(|(_, _, want)| want == id)
            || (self.pending_next.is_some() && self.pending_next_id == Some(id));
        if opening {
            self.pending_gain = Some((id, gain_db));
        }
        let rate = self.cfg.rate;
        if let Some(next) = self.next.as_mut().filter(|n| n.id() == id) {
            next.set_gain_db(gain_db, rate, false);
        }
        if let Some(x) = self.xfade.as_mut().filter(|x| x.to.id() == id) {
            x.to.set_gain_db(gain_db, rate, true);
        }
        if let Some(cur) = self.cur.as_mut().filter(|c| c.id() == id) {
            let out = cur.produced > 0 || cur.start_src > 0;
            cur.set_gain_db(gain_db, rate, out);
        }
    }

    fn set_fx(&mut self, id: u64, fx: ItemFx, gen_id: u64) {
        let opening = self.pending_play.is_some_and(|(_, _, want)| want == id)
            || (self.pending_next.is_some() && self.pending_next_id == Some(id));
        if opening {
            self.pending_fx = Some((id, fx));
        }

        let chained_into_it = self.cur.as_ref().is_some_and(|c| {
            c.stream
                .as_ref()
                .is_some_and(|s| s.chained && s.chain_id == Some(id))
        });
        if let Some(next) = self.next.as_mut().filter(|n| n.id() == id) {
            next.item.set_fx(fx);
            next.fx = None;
            next.voc_fx = None;
            next.fx_cfg = None;
            if next.stream.is_some() || chained_into_it {
                next.rewind();
            }
        }
        let producing = self
            .xfade
            .as_ref()
            .map(|x| x.to.id())
            .or_else(|| self.cur.as_ref().map(Active::id));
        let is_current = producing == Some(id);
        if !is_current && !chained_into_it {
            let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            return;
        }
        // The item is being produced but the listener is not there yet: the
        // end of the item before it is still in the ring and must play.
        // Flushing would cut that off (up to a second of music).
        let heard = self.sh.consumed.is_id(id);
        if is_current && !heard {
            match self.cur_began {
                // It began at a clean join: start it over with the new
                // sound and have the callback skip what was pushed of the
                // old one, right at the join.
                Began::Boundary { at, vocal_at } if self.xfade.is_none() => {
                    self.restart_unheard(fx, at, vocal_at);
                    let _ = self.events.send(DecEvent::SeekDropped { gen_id });
                    return;
                }
                // Its start is mixed into a crossfade: nothing can be taken
                // back. The change waits until the listener is in it.
                Began::Boundary { .. } | Began::Mixed => {
                    self.deferred_fx = Some((id, fx));
                    let _ = self.events.send(DecEvent::SeekDropped { gen_id });
                    return;
                }
                // A play or a seek the callback has not applied yet: what
                // is in the ring goes anyway.
                Began::Flush => {}
            }
        }
        // During a crossfade the audible item is the incoming one.
        if let Some(x) = self.xfade.take() {
            self.cur = Some(x.to);
        }
        if is_current && let Some(cur) = self.cur.as_mut() {
            cur.item.set_fx(fx);
            cur.fx_cfg = None;
        }
        // Otherwise the playing item's resampler had already run on into
        // the changed next item: it starts over to let go of that.
        self.restart_current(gen_id);
    }

    /// The item being produced began at a gapless join (at `at`/`vocal_at` of
    /// the pushed streams) and nobody has heard it yet: it starts over from
    /// its first frame with `fx`. What was pushed of it so far stays in the
    /// rings behind the join; a mark tells the callback to skip it when it
    /// gets there, so the item before it plays to its end and the join is
    /// as gapless as it was.
    fn restart_unheard(&mut self, fx: ItemFx, at: u64, vocal_at: u64) {
        let Some(cur) = self.cur.as_mut() else {
            return;
        };
        let id = cur.id();
        let was_chained = cur.stream.as_ref().is_some_and(|s| s.chained);
        cur.item.set_fx(fx);
        cur.fx_cfg = None;
        let result = cur.reposition(0);
        let start = cur.start_at(0, false);
        let gave_way = result.is_err() && cur.item.gave_way();
        if gave_way {
            cur.stalled = true;
        }
        if was_chained && let Some(next) = self.next.as_mut() {
            next.rewind();
        }
        if gave_way {
            return;
        }
        match result {
            Ok(()) => {
                let skip_to = self.pushed;
                let vocal_skip_to = self.vocal_pushed;
                self.push_mark(Mark {
                    at,
                    vocal_at,
                    flush: false,
                    skip_to: Some(skip_to),
                    vocal_skip_to,
                    cfg_gen: self.cfg.gen_id,
                    gen_id: self.last_gen,
                    ended: None,
                    start: Some(start),
                });
                self.skip_window = match self.skip_window {
                    Some((prev_at, prev_end)) if prev_end == at => Some((prev_at, skip_to)),
                    _ => Some((at, skip_to)),
                };
                self.vocal_skip_window = match self.vocal_skip_window {
                    Some((prev_at, prev_end)) if prev_end == vocal_at => {
                        Some((prev_at, vocal_skip_to))
                    }
                    _ => Some((vocal_at, vocal_skip_to)),
                };
                self.cur_began = Began::Boundary {
                    at: skip_to,
                    vocal_at: vocal_skip_to,
                };
            }
            Err(e) => {
                // It cannot start over: it ends here, as on a decode error.
                self.report(Some(id), &e);
                self.finish_current();
            }
        }
    }

    fn apply_pending_stems(&self, item: &mut Item, want_stems: StemAttach) {
        if let Err(e) = apply_stem_swap(item, want_stems, 0) {
            self.report_stem(item.id, &e);
        }
    }

    /// Hot-attaches (file or progressive) or detaches synchronized instrumental
    /// and vocal stems for item `id` (playing, prepared as next, or opening),
    /// preserving `id`, `gain_db`, `fx`, position, and any preloaded `next`.
    fn set_stems(&mut self, id: u64, stems: StemAttach, gen_id: u64) {
        if !matches!(stems, StemAttach::Detach) {
            for p in &mut self.pending_detaches {
                if p.item_id == id {
                    p.detach_wanted = false;
                    p.revert_on_fail = false;
                }
            }
        }
        let opening = self.pending_play.is_some_and(|(_, _, want)| want == id)
            || (self.pending_next.is_some() && self.pending_next_id == Some(id));
        if opening {
            self.pending_stems = Some((id, stems.clone()));
        }

        let chained_into_it = self.cur.as_ref().is_some_and(|c| {
            c.stream
                .as_ref()
                .is_some_and(|s| s.chained && s.chain_id == Some(id))
        });

        let mut next_changed = false;
        let mut next_async_detach = None;
        if let Some(next) = self.next.as_mut().filter(|n| n.id() == id) {
            if matches!(stems, StemAttach::Detach) && next.item.has_deferred_stream_backup() {
                if let Some((source, fallback_total)) = next.item.take_deferred_backup() {
                    next_async_detach = Some((source, next.item.slot.clone(), fallback_total));
                }
            } else if matches!(stems, StemAttach::Detach)
                && self
                    .pending_detaches
                    .iter()
                    .any(|p| p.item_id == id && p.is_next)
            {
                for p in &mut self.pending_detaches {
                    if p.item_id == id && p.is_next {
                        p.detach_wanted = true;
                    }
                }
            } else {
                match apply_stem_swap(&mut next.item, stems.clone(), 0) {
                    Ok(Some(frame)) => {
                        next.reset_after_source_swap(frame);
                        next_changed = true;
                    }
                    Ok(None) => {}
                    Err(e) => self.report_stem(id, &e),
                }
            }
        }
        if let Some((source, slot, fallback_total)) = next_async_detach {
            self.open_backup_async(id, source, slot, fallback_total, true, false);
        }

        let producing = self
            .xfade
            .as_ref()
            .map(|x| x.to.id())
            .or_else(|| self.cur.as_ref().map(Active::id));
        let is_current = producing == Some(id);
        if !is_current {
            if chained_into_it && next_changed {
                self.restart_current(gen_id);
            } else {
                let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            }
            return;
        }

        if matches!(stems, StemAttach::Detach) {
            if let Some(p) = self
                .pending_detaches
                .iter_mut()
                .find(|p| p.item_id == id && !p.is_next)
            {
                p.detach_wanted = true;
                let _ = self.events.send(DecEvent::SeekDropped { gen_id });
                return;
            }
            let current_async = {
                let target = if let Some(x) = self.xfade.as_mut() {
                    Some(&mut x.to)
                } else {
                    self.cur.as_mut()
                };
                target.and_then(|t| {
                    if t.item.has_deferred_stream_backup() {
                        t.item
                            .take_deferred_backup()
                            .map(|(source, fallback_total)| {
                                (source, t.item.slot.clone(), fallback_total)
                            })
                    } else {
                        None
                    }
                })
            };
            if let Some((source, slot, fallback_total)) = current_async {
                self.open_backup_async(id, source, slot, fallback_total, false, false);
                let _ = self.events.send(DecEvent::SeekDropped { gen_id });
                return;
            }
        }

        // The item is being produced ahead of the callback: avoid cutting off
        // the preceding track still playing out of the ring.
        let heard = self.sh.consumed.is_id(id);
        if !heard {
            match self.cur_began {
                Began::Boundary { at, vocal_at } if self.xfade.is_none() => {
                    self.restart_unheard_stems(stems, at, vocal_at);
                    let _ = self.events.send(DecEvent::SeekDropped { gen_id });
                    return;
                }
                Began::Boundary { .. } | Began::Mixed => {
                    self.deferred_stems = Some((id, stems));
                    let _ = self.events.send(DecEvent::SeekDropped { gen_id });
                    return;
                }
                Began::Flush => {}
            }
        }

        let cursor = self.sh.cursor.read();
        let unapplied_play = cursor.applied_gen < self.play_gen;
        let settled = cursor.applied_gen >= self.last_gen;
        let in_xfade = self.xfade.is_some();
        let target_active = if let Some(x) = self.xfade.as_mut() {
            &mut x.to
        } else if let Some(cur) = self.cur.as_mut() {
            cur
        } else {
            let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            return;
        };

        let old_rate = target_active.item.src_rate;
        let consumed = settled.then(|| self.sh.consumed.pos_of(id)).flatten();
        let pos_ns = consumed.unwrap_or_else(|| frames_to_ns(target_active.start_src, old_rate));

        match apply_stem_swap(&mut target_active.item, stems, pos_ns) {
            Ok(Some(frame)) => {
                let was_chained =
                    !in_xfade && target_active.stream.as_ref().is_some_and(|s| s.chained);
                target_active.reset_after_source_swap(frame);
                let landed_ns = frames_to_ns(frame, target_active.item.src_rate);
                let start = target_active.start_at(landed_ns, unapplied_play);
                if let Some(x) = self.xfade.take() {
                    self.cur = Some(x.to);
                }
                if was_chained && let Some(next) = self.next.as_mut() {
                    next.rewind();
                }
                self.last_gen = gen_id;
                self.push_flush(gen_id, Some(start));
            }
            Ok(None) => {
                let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            }
            Err(_) if target_active.item.gave_way() => {
                target_active.stalled = true;
            }
            Err(e) => {
                // Keep ongoing playback uninterrupted if stem open/seek fails.
                self.report_stem(id, &e);
                let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            }
        }
    }

    fn restart_unheard_stems(&mut self, stems: StemAttach, at: u64, vocal_at: u64) {
        let Some(cur) = self.cur.as_mut() else {
            return;
        };
        let id = cur.id();
        let was_chained = cur.stream.as_ref().is_some_and(|s| s.chained);
        match apply_stem_swap(&mut cur.item, stems, 0) {
            Ok(Some(frame)) => {
                cur.reset_after_source_swap(frame);
                let start = cur.start_at(0, false);
                if was_chained && let Some(next) = self.next.as_mut() {
                    next.rewind();
                }
                let skip_to = self.pushed;
                let vocal_skip_to = self.vocal_pushed;
                self.push_mark(Mark {
                    at,
                    vocal_at,
                    flush: false,
                    skip_to: Some(skip_to),
                    vocal_skip_to,
                    cfg_gen: self.cfg.gen_id,
                    gen_id: self.last_gen,
                    ended: None,
                    start: Some(start),
                });
                self.skip_window = match self.skip_window {
                    Some((prev_at, prev_end)) if prev_end == at => Some((prev_at, skip_to)),
                    _ => Some((at, skip_to)),
                };
                self.vocal_skip_window = match self.vocal_skip_window {
                    Some((prev_at, prev_end)) if prev_end == vocal_at => {
                        Some((prev_at, vocal_skip_to))
                    }
                    _ => Some((vocal_at, vocal_skip_to)),
                };
                self.cur_began = Began::Boundary {
                    at: skip_to,
                    vocal_at: vocal_skip_to,
                };
            }
            Ok(None) => {}
            Err(e) => self.report_stem(id, &e),
        }
    }

    /// Reverts an active progressive-stem item back to its preserved original
    /// source at the current audible position after cancellation or failure,
    /// falling back to ending the item if no original source can be restored.
    fn revert_cancelled_progressive(&mut self, id: u64) {
        if let Some(p) = self
            .pending_detaches
            .iter_mut()
            .find(|p| p.item_id == id && !p.is_next)
        {
            p.detach_wanted = true;
            p.revert_on_fail = true;
            self.short_wait = true;
            return;
        }
        let async_detach = self
            .cur
            .as_mut()
            .filter(|c| c.id() == id && c.item.has_deferred_stream_backup())
            .and_then(|c| {
                c.item
                    .take_deferred_backup()
                    .map(|(source, fallback_total)| (source, c.item.slot.clone(), fallback_total))
            });
        if let Some((source, slot, fallback_total)) = async_detach {
            self.open_backup_async(id, source, slot, fallback_total, false, true);
            self.short_wait = true;
            return;
        }

        let heard = self.sh.consumed.is_id(id);
        if !heard
            && let Began::Boundary { at, vocal_at } = self.cur_began
            && self.xfade.is_none()
            && self
                .cur
                .as_ref()
                .is_some_and(|c| c.id() == id && c.item.backup.is_some())
        {
            self.restart_unheard_stems(StemAttach::Detach, at, vocal_at);
            if self
                .cur
                .as_ref()
                .is_some_and(|c| c.id() == id && !c.item.is_progressive_stems())
            {
                return;
            }
            self.finish_current();
            return;
        }

        let cursor = self.sh.cursor.read();
        let unapplied_play = cursor.applied_gen < self.play_gen;
        let settled = cursor.applied_gen >= self.last_gen;
        let Some(cur) = self.cur.as_mut().filter(|c| c.id() == id) else {
            return;
        };
        let old_rate = cur.item.src_rate;
        let consumed = settled.then(|| self.sh.consumed.pos_of(id)).flatten();
        let pos_ns = consumed.unwrap_or_else(|| frames_to_ns(cur.start_src, old_rate));
        match cur.item.detach_stems_at(pos_ns) {
            Ok(Some(frame)) => {
                cur.reset_after_source_swap(frame);
                let landed_ns = frames_to_ns(frame, cur.item.src_rate);
                let start = cur.start_at(landed_ns, unapplied_play);
                let gen_id = self.last_gen;
                self.push_flush(gen_id, Some(start));
            }
            Ok(None) => self.finish_current(),
            Err(e) => {
                self.report(Some(id), &e);
                self.finish_current();
            }
        }
    }

    /// Applies a deferred stem attach/detach once the listener reaches the item.
    fn try_deferred_stems(&mut self) {
        let Some((id, _)) = self.deferred_stems.as_ref() else {
            return;
        };
        let id = *id;
        let producing = self
            .xfade
            .as_ref()
            .map(|x| x.to.id())
            .or_else(|| self.cur.as_ref().map(Active::id));
        if producing != Some(id) {
            self.deferred_stems = None;
            return;
        }
        let heard = self.sh.consumed.is_id(id);
        if (heard || self.cur_began == Began::Flush)
            && let Some((_, stems)) = self.deferred_stems.take()
        {
            let gen_id = self.last_gen;
            self.set_stems(id, stems, gen_id);
        }
    }

    /// Applies a change that waited for the listener to reach its item.
    fn try_deferred_fx(&mut self) {
        let Some((id, fx)) = self.deferred_fx else {
            return;
        };
        let producing = self
            .xfade
            .as_ref()
            .map(|x| x.to.id())
            .or_else(|| self.cur.as_ref().map(Active::id));
        if producing != Some(id) {
            // The item is gone (it ended, or something else was played).
            self.deferred_fx = None;
            return;
        }
        let heard = self.sh.consumed.is_id(id);
        if heard || self.cur_began == Began::Flush {
            self.deferred_fx = None;
            // Not a request of its own any more: it keeps the generation.
            let gen_id = self.last_gen;
            self.set_fx(id, fx, gen_id);
        }
    }

    /// Rebuilds the playing item's stream where the listener is and flushes
    /// what was buffered of it.
    fn restart_current(&mut self, gen_id: u64) {
        let cursor = self.sh.cursor.read();
        let unapplied_play = cursor.applied_gen < self.play_gen;
        // A flush of ours the callback has not applied yet (a seek a moment
        // ago): what it consumed is from before that, the item is where
        // that flush put it.
        let settled = cursor.applied_gen >= self.last_gen;
        let Some(cur) = self.cur.as_mut() else {
            let _ = self.events.send(DecEvent::SeekDropped { gen_id });
            return;
        };
        let id = cur.id();
        let rate = cur.item.src_rate;
        let consumed = settled.then(|| self.sh.consumed.pos_of(id)).flatten();
        let pos_ns = consumed.unwrap_or_else(|| frames_to_ns(cur.start_src, rate));
        let mut frame = ns_to_frames(pos_ns, rate);
        if let Some(total) = cur.item.total_src {
            frame = frame.min(total);
        }
        let was_chained = cur.stream.as_ref().is_some_and(|s| s.chained);
        let result = cur.reposition(frame);
        let start = cur.start_at(pos_ns, unapplied_play);
        if was_chained && let Some(next) = self.next.as_mut() {
            next.rewind();
        }
        match result {
            Ok(()) => {
                self.last_gen = gen_id;
                self.push_flush(gen_id, Some(start));
            }
            Err(_) if cur.item.gave_way() => {
                // A seek, a play or a stop on its way made it give way.
                cur.stalled = true;
            }
            Err(e) => {
                self.report(Some(id), &e);
                self.cur = None;
                self.last_gen = gen_id;
                self.push_flush(gen_id, None);
            }
        }
    }

    // ----- configuration --------------------------------------------------

    fn check_config(&mut self) {
        let gen_id = self.sh.cfg_gen.load(Ordering::Acquire);
        if gen_id == self.cfg.gen_id {
            return;
        }
        let rate = self.sh.cfg_rate.load(Ordering::Relaxed);
        let channels = self.sh.cfg_channels.load(Ordering::Relaxed) as usize;
        if rate == 0 || channels == 0 {
            return;
        }
        self.cfg = Cfg {
            rate,
            channels,
            gen_id,
        };
        self.fill_target = fill_target(rate, channels, self.ring_capacity);

        if let Some(x) = self.xfade.take() {
            self.cur = Some(x.to);
        }
        let was_chained = self
            .cur
            .as_ref()
            .is_some_and(|c| c.stream.as_ref().is_some_and(|s| s.chained));
        // Resume the audible item where the listener is.
        let cursor = self.sh.cursor.read();
        let unapplied_play = cursor.applied_gen < self.play_gen;
        let settled = cursor.applied_gen >= self.last_gen;
        let mut start = None;
        if let Some(cur) = self.cur.as_mut() {
            let id = cur.id();
            let consumed = settled.then(|| self.sh.consumed.pos_of(id)).flatten();
            let pos_ns = consumed.unwrap_or_else(|| frames_to_ns(cur.start_src, cur.item.src_rate));
            let mut frame = ns_to_frames(pos_ns, cur.item.src_rate);
            if let Some(total) = cur.item.total_src {
                frame = frame.min(total);
            }
            // Nothing was read since the source was last positioned: it is
            // there already (and a source that cannot seek, e.g. a live PCM
            // stream, must not be asked to).
            let in_place = cur.stream.is_none() && frame == cur.start_src;
            match if in_place {
                Ok(())
            } else {
                cur.reposition(frame)
            } {
                Ok(()) => start = Some(cur.start_at(pos_ns, unapplied_play)),
                Err(_) if cur.item.gave_way() => {
                    cur.stalled = true;
                }
                Err(e) => {
                    let _ = self.events.send(DecEvent::Error {
                        id: Some(id),
                        message: e.to_string(),
                    });
                    self.cur = None;
                }
            }
        }
        if let Some(next) = self.next.as_mut()
            && (was_chained || next.stream.is_some() || next.produced > 0 || next.start_src > 0)
        {
            next.rewind();
        }
        let gen_for_flush = self.last_gen;
        self.push_flush(gen_for_flush, start);
    }

    // ----- production -----------------------------------------------------

    /// Milliseconds of audio ready in the ring.
    fn buffered_ms(&self) -> u64 {
        let per_ms = u64::from(self.cfg.rate) * self.cfg.channels as u64 / 1000;
        if per_ms == 0 {
            return 0;
        }
        (self.ring_capacity - self.ring.slots()) as u64 / per_ms
    }

    /// Warns (rate-limited) when one production step, with the time the
    /// thread woke late before it, held the thread up long enough to
    /// matter: a stream read waiting for the network, a stalled disk, a
    /// starved CPU. With `buffered` ms ready before it, a stall longer than
    /// that is a dropout.
    fn note_step_time(&mut self, began: Instant, woke_late: Duration, buffered: u64) {
        let took = began.elapsed() + woke_late;
        if took < SLOW_STEP || self.cur.is_none() {
            return;
        }
        if let Some(n) = self.slow_log.record(1, Instant::now()) {
            log::warn!(
                "audio: decoding stalled for {} ms ({} ms of it waking up late) with {buffered} ms buffered ({n} slow step(s) since the last warning)",
                took.as_millis(),
                woke_late.as_millis()
            );
        }
    }

    fn effective_occupied_of(
        pushed: u64,
        occupied: usize,
        window: &mut Option<(u64, u64)>,
    ) -> usize {
        let popped = pushed.saturating_sub(occupied as u64);
        let dead = match *window {
            Some((at, skip_to)) if popped < skip_to => {
                skip_to.saturating_sub(popped.max(at)) as usize
            }
            Some(_) => {
                *window = None;
                0
            }
            None => 0,
        };
        occupied.saturating_sub(dead)
    }

    fn pump(&mut self) -> Step {
        self.short_wait = false;
        if self.cfg.rate == 0 || self.cur.is_none() {
            return Step::Idle;
        }
        let ring_occupied = self.ring_capacity - self.ring.slots();
        let vocal_occupied = self.ring_capacity - self.vocal_ring.slots();
        let occupied = ring_occupied.max(vocal_occupied);
        let eff_ring =
            Self::effective_occupied_of(self.pushed, ring_occupied, &mut self.skip_window);
        let eff_vocal = Self::effective_occupied_of(
            self.vocal_pushed,
            vocal_occupied,
            &mut self.vocal_skip_window,
        );
        let effective = eff_ring.max(eff_vocal);
        let hard_cap = self.ring_capacity.saturating_sub(self.ring_capacity / 4);
        if effective >= self.fill_target || occupied >= hard_cap {
            return Step::Idle;
        }
        if self.xfade.is_some() {
            return self.produce_crossfade();
        }
        self.produce_single()
    }

    fn crossfade_frames(&self) -> u64 {
        let ms = u64::from(self.sh.crossfade_ms.load(Ordering::Relaxed));
        u64::from(self.cfg.rate) * ms / 1000
    }

    /// The longest crossfade the incoming item can take (half its length).
    fn next_len_limit(&self) -> u64 {
        self.next
            .as_ref()
            .and_then(|n| n.remaining(self.cfg))
            .map_or(u64::MAX, |r| r / 2)
    }

    fn produce_single(&mut self) -> Step {
        if let Some(cur) = self.cur.as_ref()
            && cur.item.is_progressive_stems()
            && self
                .pending_detaches
                .iter()
                .any(|p| p.item_id == cur.id() && !p.is_next && p.revert_on_fail)
        {
            self.short_wait = true;
            return Step::Idle;
        }
        if let Some(cur) = self.cur.as_ref().filter(|c| c.stalled) {
            let waits = |i: &Item| i.cancelled() || i.interrupted();
            if waits(&cur.item) || self.next.as_ref().is_some_and(|n| waits(&n.item)) {
                // The command it gave way to is on its way.
                self.short_wait = true;
                return Step::Idle;
            }
            // It never came (a seek of another item): read on from where
            // the listener is.
            self.restart_current(self.last_gen);
            return Step::Worked;
        }
        let cfg = self.cfg;
        let cross = self.crossfade_frames();
        let mut want = CHUNK_FRAMES as u64;
        if cross > 0
            && self.next.is_some()
            && let Some(rem) = self
                .cur
                .as_ref()
                .filter(|c| !c.ringing())
                .and_then(|c| c.remaining(cfg))
        {
            let len = cross.min(self.next_len_limit());
            if len > 0 && rem <= len {
                self.start_crossfade(len.min(rem.max(1)));
                return Step::Worked;
            }
            if len > 0 {
                want = want.min(rem - len);
            }
        }
        let want = want.max(1) as usize;
        if self.hold_for_next(want) {
            self.short_wait = true;
            return Step::Idle;
        }
        let normalization = self.sh.normalization.load(Ordering::Relaxed);
        self.buf.clear();
        self.vocal_buf.clear();
        let Some(cur) = self.cur.as_mut() else {
            return Step::Idle;
        };
        let id = cur.id();
        let has_vocals = cur.has_stems();
        let chain = if cross == 0 && !has_vocals {
            self.next.as_mut().map(|n| &mut n.item)
        } else {
            None
        };
        let voc_out = has_vocals.then_some(&mut self.vocal_buf);
        match cur.read(cfg, want, &mut self.buf, voc_out, chain) {
            Ok(StreamRead::Frames(_)) => {
                let ch = cfg.channels.max(1);
                let (from, to) = cur.gains(normalization, self.buf.len() / ch);
                apply_gain_glide(&mut self.buf, ch, from, to);
                if has_vocals {
                    apply_gain_glide(&mut self.vocal_buf, ch, from, to);
                }
                self.mix_tail(normalization, has_vocals);
                self.push_samples_buf(has_vocals);
                Step::Worked
            }
            Ok(StreamRead::Pending) => {
                self.short_wait = true;
                Step::Idle
            }
            Ok(StreamRead::Cancelled) => {
                if !self.rx.is_empty() {
                    self.short_wait = true;
                    return Step::Idle;
                }
                self.revert_cancelled_progressive(id);
                Step::Worked
            }
            Ok(StreamRead::Eof) if self.pending_next.is_some() || self.awaiting_next_cmd => {
                // The next item is a stream still opening (or a superseding
                // command is on its way): wait rather than end into nothing.
                self.short_wait = true;
                Step::Idle
            }
            Ok(StreamRead::Eof) => {
                // Nothing follows: a reverb plays out before the end.
                let rings =
                    self.next.is_none() && self.cur.as_mut().is_some_and(Active::start_ring_out);
                if !rings {
                    self.finish_current();
                }
                Step::Worked
            }
            // The read that failed gave way (its own source says so: the
            // item, or the next one it flowed on into at a gapless join):
            // a seek, a play, a stop or a new next item is on its way. The
            // demuxer may have stopped inside a packet: the item is read
            // on only after a reposition.
            Err(_) if cur.item.gave_way() | self.next.as_ref().is_some_and(|n| n.item.gave_way()) => {
                cur.stalled = true;
                self.short_wait = true;
                Step::Idle
            }
            Err(ActiveReadError { next_id: Some(next_id), error }) => {
                // Only the read-ahead failed. Drain the outgoing item normally
                // so its end mark still lands at the last resampled frame.
                let flushed = cur.stream.as_mut().map(Stream::finish_without_next);
                self.next = None;
                self.release_next_detaches();
                // On Repeat One / 1-track Repeat All, `next_id == id`; emitting
                // `Error { id }` would collide with the still-playing current
                // copy and abort its tail. Let `cur` drain to `Ended { id }`,
                // which cleanly retries the next loop.
                if next_id == id {
                    log::warn!(
                        "audio: gapless repeat read-ahead failed for {next_id}: {error}"
                    );
                } else {
                    self.report(Some(next_id), &error);
                }
                if let Some(Err(e)) = flushed {
                    self.report(Some(id), &e);
                    self.finish_current();
                }
                Step::Worked
            }
            Err(ActiveReadError { next_id: None, error }) => {
                self.report(Some(id), &error);
                if self
                    .cur
                    .as_ref()
                    .is_some_and(|c| c.item.is_progressive_stems() && c.item.backup.is_some())
                {
                    self.revert_cancelled_progressive(id);
                } else {
                    self.finish_current();
                }
                Step::Worked
            }
        }
    }

    /// Adds what the item before a gapless join still sounds like to
    /// `self.buf` (and `self.vocal_buf` when both items carry stems), eased to
    /// nothing over its last quarter.
    fn mix_tail(&mut self, normalization: bool, has_vocals: bool) {
        let Some(tail) = self.tail.as_mut() else {
            return;
        };
        let ch = self.cfg.channels;
        let n = ((self.buf.len() / ch) as u64).min(tail.left) as usize;
        self.buf_b.clear();
        self.buf_b.resize(n * ch, 0.0);
        tail.fx.process(&mut self.buf_b);
        let gain = if normalization {
            10f32.powf(tail.gain_db / 20.0)
        } else {
            1.0
        };
        let quarter = (tail.total / 4).max(1) as f32;
        if let Some(vfx) = &mut tail.voc_fx {
            self.vocal_buf_b.clear();
            self.vocal_buf_b.resize(n * ch, 0.0);
            vfx.process(&mut self.vocal_buf_b);
            if has_vocals {
                mix_tail_add(&mut self.buf, &self.buf_b, ch, tail.left, quarter, gain);
                mix_tail_add(
                    &mut self.vocal_buf,
                    &self.vocal_buf_b,
                    ch,
                    tail.left,
                    quarter,
                    gain,
                );
            } else {
                let (inst_g, voc_g) = self.sh.stem_targets();
                if inst_g > 0.0 {
                    for (i, (out, add)) in self
                        .buf
                        .chunks_exact_mut(ch)
                        .zip(self.buf_b.chunks_exact(ch))
                        .enumerate()
                    {
                        let ease = ((tail.left - i as u64) as f32 / quarter).min(1.0);
                        for (o, a) in out.iter_mut().zip(add) {
                            *o += a * gain * ease * inst_g;
                        }
                    }
                }
                if voc_g > 0.0 {
                    for (i, (out, add)) in self
                        .buf
                        .chunks_exact_mut(ch)
                        .zip(self.vocal_buf_b.chunks_exact(ch))
                        .enumerate()
                    {
                        let ease = ((tail.left - i as u64) as f32 / quarter).min(1.0);
                        for (o, a) in out.iter_mut().zip(add) {
                            *o += a * gain * ease * voc_g;
                        }
                    }
                }
            }
        } else {
            let target = if has_vocals && self.sh.vocal_solo() {
                &mut self.vocal_buf
            } else {
                &mut self.buf
            };
            mix_tail_add(target, &self.buf_b, ch, tail.left, quarter, gain);
        }
        tail.left -= n as u64;
        if tail.left == 0 {
            self.tail = None;
        }
    }

    /// A local next file is still opening and the current item is about to
    /// run out: wait for it a moment instead of reading on, so the stream can
    /// still flow on into it through the same resampler (a continuous join),
    /// as it did when files were opened on this thread. A stream that is
    /// still opening is not waited for here: that can take seconds, and the
    /// wait belongs at the very end (`StreamRead::Eof`), not inside the music.
    fn hold_for_next(&self, want: usize) -> bool {
        if self.pending_next.is_none() || !self.pending_next_file {
            return false;
        }
        // The source reports its end once fewer than `want` frames are
        // ready; the resampler's delay and a whole packet may still be
        // pending behind that.
        let margin = (want + 4 * CHUNK_FRAMES) as u64 + u64::from(self.cfg.rate) / 20;
        self.cur
            .as_ref()
            .and_then(|c| c.remaining(self.cfg))
            .is_some_and(|rem| rem <= margin)
    }

    /// Starts overlapping the prepared next item with the tail of the
    /// current one. The listener-visible item changes *now*.
    fn start_crossfade(&mut self, len: u64) {
        let Some(mut to) = self.next.take() else {
            return;
        };
        if !to.item.start() {
            // Superseded meanwhile: the current item plays to its end.
            return;
        }
        let cfg = self.cfg;
        if let Err(e) = to.prepare(cfg) {
            let to_id = to.id();
            if self.cur.as_ref().is_some_and(|c| c.id() == to_id) {
                log::warn!("crossfade prepare for repeat copy of item {to_id} failed: {e}");
            } else {
                self.report(Some(to_id), &e);
            }
            return;
        }
        let from = self.cur.as_ref().map(Active::id);
        let start = to.start_at(0, true);
        self.push_mark(Mark {
            at: self.pushed,
            vocal_at: self.vocal_pushed,
            flush: false,
            skip_to: None,
            vocal_skip_to: 0,
            cfg_gen: cfg.gen_id,
            gen_id: self.last_gen,
            ended: from,
            start: Some(start),
        });
        let to_id = to.id();
        for p in &mut self.pending_detaches {
            if p.item_id == to_id {
                p.is_next = false;
            }
        }
        self.cur_began = Began::Mixed;
        self.xfade = Some(Crossfade { to, len, done: 0 });
    }

    fn produce_crossfade(&mut self) -> Step {
        let cfg = self.cfg;
        let ch = cfg.channels;
        let normalization = self.sh.normalization.load(Ordering::Relaxed);
        let (Some(cur), Some(x)) = (self.cur.as_mut(), self.xfade.as_mut()) else {
            return Step::Idle;
        };
        if x.to.stalled {
            if x.to.item.cancelled() || x.to.item.interrupted() {
                // What it gave way to is on its way (see below).
                self.short_wait = true;
                return Step::Idle;
            }
            // The seek its interruption was for went to the outgoing item:
            // the incoming one goes on alone, from where the listener is.
            if let Some(x) = self.xfade.take() {
                self.cur = Some(x.to);
            }
            return Step::Worked;
        }
        let want = (x.len - x.done).min(CHUNK_FRAMES as u64).max(1) as usize;
        let (cur_id, to_id) = (cur.id(), x.to.id());
        let cur_stems = cur.has_stems();
        let to_stems = x.to.has_stems();

        self.buf.clear();
        self.buf_b.clear();
        self.vocal_buf.clear();
        self.vocal_buf_b.clear();

        // Read the incoming item FIRST so StreamRead::Pending (e.g. a
        // progressive stem chunk not yet ready) yields immediately without
        // consuming frames from `cur`, shifting `x.done`, or pushing silence.
        let mut to_eof = false;
        let mut to_cancelled = false;
        let mut to_got = None;
        let to_err = match x.to.read(
            cfg,
            want,
            &mut self.buf_b,
            to_stems.then_some(&mut self.vocal_buf_b),
            None,
        ) {
            Ok(StreamRead::Frames(_)) => {
                let got_frames = (self.buf_b.len() / ch).min(want);
                if got_frames == 0 {
                    self.short_wait = true;
                    return Step::Idle;
                }
                to_got = Some(got_frames);
                None
            }
            Ok(StreamRead::Pending) => {
                self.short_wait = true;
                return Step::Idle;
            }
            Ok(StreamRead::Cancelled) => {
                to_cancelled = true;
                None
            }
            Ok(StreamRead::Eof) => {
                to_eof = true;
                None
            }
            Err(e) => {
                to_eof = true;
                Some(e)
            }
        };
        if to_cancelled {
            if !self.rx.is_empty() {
                self.short_wait = true;
                return Step::Idle;
            }
            if let Some(x) = self.xfade.take() {
                self.cur = Some(x.to);
                self.revert_cancelled_progressive(to_id);
            }
            return Step::Worked;
        }
        let to_gave = to_err.is_some() && x.to.item.gave_way();
        if to_gave && x.to.item.cancelled() {
            // A play or a stop is on its way.
            self.short_wait = true;
            return Step::Idle;
        }
        if to_gave {
            // A seek is on its way: one of the incoming item takes it.
            x.to.stalled = true;
            self.short_wait = true;
            return Step::Idle;
        }

        let step = to_got.unwrap_or(want);
        // Outgoing item: whatever it still has, silence once it is over
        // (through its reverb, which rings on under the incoming item).
        let mut from_err = cur
            .read(
                cfg,
                step,
                &mut self.buf,
                cur_stems.then_some(&mut self.vocal_buf),
                None,
            )
            .err();
        let from_gave = from_err.is_some() && cur.item.gave_way();
        if from_gave && cur.item.cancelled() {
            // A play or a stop is on its way.
            self.short_wait = true;
            return Step::Idle;
        }
        // The outgoing item gave way to a seek: a seek of it is dropped (the
        // listener is past it at once) and one of the incoming item drops
        // it too, so it ends here.
        let from_gone = from_gave;
        if from_gone {
            from_err = None;
        }

        let got = self.buf.len().min(step * ch);
        self.buf.resize(step * ch, 0.0);
        if cur_stems {
            self.vocal_buf.resize(step * ch, 0.0);
        }
        if got < step * ch && cur.fx.is_some() {
            let vtail = cur_stems.then(|| &mut self.vocal_buf[got..]);
            cur.apply_fx(cfg, &mut self.buf[got..], vtail);
        }

        let (out_from, out_to) = cur.gains(normalization, step);
        let (in_from, in_to) = x.to.gains(normalization, step);

        // Equal-power mix over `step` frames; a side that returned fewer
        // frames contributes silence for the rest.
        self.buf.resize(step * ch, 0.0);
        self.buf_b.resize(step * ch, 0.0);
        if to_stems {
            self.vocal_buf.resize(step * ch, 0.0);
            self.vocal_buf_b.resize(step * ch, 0.0);
        }
        let (inst_g, voc_g) = self.sh.stem_targets();
        let vocal_solo = self.sh.vocal_solo();
        mix_crossfade_block(
            &mut self.buf,
            &self.buf_b,
            &mut self.vocal_buf,
            &self.vocal_buf_b,
            CrossfadeMix {
                step,
                ch,
                done: x.done,
                len: x.len,
                out_gains: (out_from, out_to),
                in_gains: (in_from, in_to),
                cur_stems,
                to_stems,
                stem_targets: (inst_g, voc_g),
                vocal_solo,
            },
        );
        x.done += step as u64;
        let finished = x.done >= x.len || to_eof || from_gone;
        let has_from_err = from_err.is_some();
        let has_to_err = to_err.is_some();
        if let Some(e) = from_err {
            self.report(Some(cur_id), &e.error);
        }
        if let Some(e) = to_err {
            if !(has_from_err && to_id == cur_id) {
                self.report(Some(to_id), &e.error);
            }
        }
        self.mix_tail(normalization, to_stems);
        self.push_samples_buf(to_stems);
        if finished && let Some(x) = self.xfade.take() {
            if has_to_err {
                // `x.to` already reported its error above, and `start_crossfade`
                // already shifted the renderer to `to_id`. Emit a closing mark
                // so `Renderer::cur` does not stall in infinite underruns.
                self.push_mark(Mark {
                    at: self.pushed,
                    vocal_at: self.vocal_pushed,
                    flush: false,
                    skip_to: None,
                    vocal_skip_to: 0,
                    cfg_gen: cfg.gen_id,
                    gen_id: self.last_gen,
                    ended: Some(to_id),
                    start: None,
                });
                self.release_detaches_where(|p| p.item_id == to_id && !p.is_next);
                self.cur = None;
            } else {
                self.cur = Some(x.to);
            }
        }
        Step::Worked
    }

    /// The current item is over (end of stream or error): hand over to the
    /// prepared next item gaplessly, or end.
    fn finish_current(&mut self) {
        let Some(mut ended) = self.cur.take() else {
            return;
        };
        let ended_id = ended.id();
        self.release_detaches_where(|p| p.item_id == ended_id && !p.is_next);
        let cfg = self.cfg;
        // A next item superseded meanwhile does not start: the current one
        // ends into nothing, and the command that superseded it follows.
        let next = match self.next.take().filter(|n| n.item.start()) {
            // A read ahead into it gave way: it starts over.
            Some(mut n) if n.stalled => match n.reposition(0) {
                Ok(()) => Some(n),
                Err(e) => {
                    if n.id() == ended_id {
                        log::warn!("repositioning repeat copy of item {ended_id} failed: {e}");
                    } else {
                        self.report(Some(n.id()), &e);
                    }
                    None
                }
            },
            other => other,
        };
        if let Some(mut next) = next {
            // If the resampler already flowed on into this item, keep it: the
            // join is then continuous instead of two separately flushed streams.
            let carried = ended
                .stream
                .take()
                .filter(|s| s.chained && s.chain_id == Some(next.id()) && s.cfg == cfg);
            let ready = match carried {
                Some(mut stream) => {
                    stream.rebase();
                    next.stream = Some(stream);
                    next.start_src = 0;
                    next.produced = 0;
                    Ok(())
                }
                None => next.prepare(cfg),
            };
            match ready {
                Ok(()) => {
                    // Its shelves and reverb ring on under the next item
                    // (unless the reverb already played out).
                    let rang_out = ended.ringing();
                    let same_format = ended.fx_cfg == Some(cfg);
                    self.tail = ended
                        .fx
                        .take()
                        .filter(|_| same_format && !rang_out)
                        .map(|fx| {
                            let total = fx.tail_frames().max(1);
                            Tail {
                                fx,
                                voc_fx: ended.voc_fx.take(),
                                gain_db: ended.item.gain_db,
                                left: total,
                                total,
                            }
                        });
                    let start = next.start_at(0, true);
                    self.push_mark(Mark {
                        at: self.pushed,
                        vocal_at: self.vocal_pushed,
                        flush: false,
                        skip_to: None,
                        vocal_skip_to: 0,
                        cfg_gen: cfg.gen_id,
                        gen_id: self.last_gen,
                        ended: Some(ended_id),
                        start: Some(start),
                    });
                    self.cur_began = Began::Boundary {
                        at: self.pushed,
                        vocal_at: self.vocal_pushed,
                    };
                    let next_id = next.id();
                    for p in &mut self.pending_detaches {
                        if p.item_id == next_id {
                            p.is_next = false;
                        }
                    }
                    self.cur = Some(next);
                    return;
                }
                Err(e) => {
                    if next.id() == ended_id {
                        log::warn!("preparing repeat copy of item {ended_id} failed: {e}");
                    } else {
                        self.report(Some(next.id()), &e);
                    }
                }
            }
        }
        self.push_mark(Mark {
            at: self.pushed,
            vocal_at: self.vocal_pushed,
            flush: false,
            skip_to: None,
            vocal_skip_to: 0,
            cfg_gen: cfg.gen_id,
            gen_id: self.last_gen,
            ended: Some(ended_id),
            start: None,
        });
    }

    // ----- ring access ---------------------------------------------------

    fn push_flush(&mut self, gen_id: u64, start: Option<Start>) {
        // What rang on from an earlier item is stale too.
        self.tail = None;
        self.skip_window = None;
        self.vocal_skip_window = None;
        self.cur_began = Began::Flush;

        self.push_mark(Mark {
            at: self.pushed,
            vocal_at: self.vocal_pushed,
            flush: true,
            skip_to: None,
            vocal_skip_to: 0,
            cfg_gen: self.cfg.gen_id,
            gen_id,
            ended: None,
            start,
        });
    }

    fn push_mark(&mut self, mark: Mark) {
        for _ in 0..50 {
            if self.marks.push(mark).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        log::warn!("audio: mark queue is stuck, dropping a mark");
    }

    /// Writes `self.buf` (and `self.vocal_buf` first when `with_vocals`) to
    /// the rings. Committing `vocal_ring` before `ring` guarantees that every
    /// sample visible in `ring` for a vocal-enabled stretch already has its
    /// companion vocal sample committed in `vocal_ring`.
    fn push_samples_buf(&mut self, with_vocals: bool) {
        if with_vocals {
            debug_assert_eq!(self.vocal_buf.len(), self.buf.len());
            push_to_ring(&mut self.vocal_ring, &self.vocal_buf);
            self.vocal_pushed += self.vocal_buf.len() as u64;
        }
        push_to_ring(&mut self.ring, &self.buf);
        self.pushed += self.buf.len() as u64;
    }
}

fn push_to_ring(ring: &mut Producer<f32>, data: &[f32]) {
    let mut offset = 0;
    while offset < data.len() {
        let free = ring.slots();
        if free == 0 {
            std::thread::sleep(Duration::from_millis(1));
            continue;
        }
        let n = free.min(data.len() - offset);
        if let Ok(chunk) = ring.write_chunk_uninit(n) {
            chunk.fill_from_iter(data[offset..offset + n].iter().copied());
            offset += n;
        }
    }
}

/// Samples the decoder keeps in the ring at `rate` and `channels`: about
/// [`FILL_TARGET_MS`], but never more than half the ring.
fn fill_target(rate: u32, channels: usize, ring_capacity: usize) -> usize {
    let target = u64::from(rate) * channels as u64 * FILL_TARGET_MS / 1000;
    let ceiling = (ring_capacity / 2) as u64;
    target.min(ceiling) as usize
}

fn apply_gain(buf: &mut [f32], gain: f32) {
    if gain != 1.0 {
        for s in buf {
            *s *= gain;
        }
    }
}

/// [`apply_gain`] going from `from` to `to` across the frames of `buf`
/// (`channels` samples each), reaching `to` on the last one.
fn apply_gain_glide(buf: &mut [f32], channels: usize, from: f32, to: f32) {
    if from == to {
        apply_gain(buf, to);
        return;
    }
    let channels = channels.max(1);
    let frames = (buf.len() / channels).max(1) as f32;
    for (i, frame) in buf.chunks_exact_mut(channels).enumerate() {
        let gain = from + (to - from) * ((i + 1) as f32 / frames);
        for s in frame {
            *s *= gain;
        }
    }
}

struct CrossfadeMix {
    step: usize,
    ch: usize,
    done: u64,
    len: u64,
    out_gains: (f32, f32),
    in_gains: (f32, f32),
    cur_stems: bool,
    to_stems: bool,
    stem_targets: (f32, f32),
    vocal_solo: bool,
}

fn mix_crossfade_block(
    buf: &mut [f32],
    buf_b: &[f32],
    vocal_buf: &mut [f32],
    vocal_buf_b: &[f32],
    p: CrossfadeMix,
) {
    let (out_from, out_to) = p.out_gains;
    let (in_from, in_to) = p.in_gains;
    let (inst_g, voc_g) = p.stem_targets;
    let len = p.len as f32;
    for i in 0..p.step {
        let t = (p.done + i as u64) as f32 / len;
        let angle = t * std::f32::consts::FRAC_PI_2;
        let f = (i + 1) as f32 / p.step as f32;
        let out_gain = out_from + (out_to - out_from) * f;
        let in_gain = in_from + (in_to - in_from) * f;
        let (g_out, g_in) = (angle.cos() * out_gain, angle.sin() * in_gain);
        let base = i * p.ch;
        match (p.cur_stems, p.to_stems) {
            (true, true) => {
                for k in base..base + p.ch {
                    buf[k] = buf[k] * g_out + buf_b[k] * g_in;
                    vocal_buf[k] = vocal_buf[k] * g_out + vocal_buf_b[k] * g_in;
                }
            }
            (false, true) => {
                if p.vocal_solo {
                    // Incoming renderer outputs `vocal_ring * 1.0` and mutes
                    // `ring * 0.0`: route outgoing non-stem audio into
                    // `vocal_buf` so it fades out smoothly instead of cutting.
                    for k in base..base + p.ch {
                        let cur_s = buf[k];
                        buf[k] = buf_b[k] * g_in;
                        vocal_buf[k] = cur_s * g_out + vocal_buf_b[k] * g_in;
                    }
                } else {
                    for k in base..base + p.ch {
                        buf[k] = buf[k] * g_out + buf_b[k] * g_in;
                        vocal_buf[k] = vocal_buf_b[k] * g_in;
                    }
                }
            }
            (true, false) => {
                for k in base..base + p.ch {
                    let cur_s = inst_g * buf[k] + voc_g * vocal_buf[k];
                    buf[k] = cur_s * g_out + buf_b[k] * g_in;
                }
            }
            (false, false) => {
                for k in base..base + p.ch {
                    buf[k] = buf[k] * g_out + buf_b[k] * g_in;
                }
            }
        }
    }
}

fn mix_tail_add(out: &mut [f32], add: &[f32], ch: usize, left: u64, quarter: f32, gain: f32) {
    for (i, (out, add)) in out
        .chunks_exact_mut(ch)
        .zip(add.chunks_exact(ch))
        .enumerate()
    {
        let ease = ((left - i as u64) as f32 / quarter).min(1.0);
        for (o, a) in out.iter_mut().zip(add) {
            *o += a * gain * ease;
        }
    }
}

#[cfg(feature = "perf-bench")]
#[derive(Clone, Copy, Debug)]
pub(crate) struct BenchCrossfadeParams {
    pub step: usize,
    pub ch: usize,
    pub done: u64,
    pub len: u64,
    pub out_gains: (f32, f32),
    pub in_gains: (f32, f32),
    pub cur_stems: bool,
    pub to_stems: bool,
    pub stem_targets: (f32, f32),
    pub vocal_solo: bool,
}

#[cfg(feature = "perf-bench")]
pub(crate) fn bench_crossfade_mix(
    buf: &mut [f32],
    buf_b: &[f32],
    vocal_buf: &mut [f32],
    vocal_buf_b: &[f32],
    p: BenchCrossfadeParams,
) {
    mix_crossfade_block(
        buf,
        buf_b,
        vocal_buf,
        vocal_buf_b,
        CrossfadeMix {
            step: p.step,
            ch: p.ch,
            done: p.done,
            len: p.len,
            out_gains: p.out_gains,
            in_gains: p.in_gains,
            cur_stems: p.cur_stems,
            to_stems: p.to_stems,
            stem_targets: p.stem_targets,
            vocal_solo: p.vocal_solo,
        },
    );
}

#[cfg(feature = "perf-bench")]
pub(crate) fn bench_mix_tail(
    out: &mut [f32],
    add: &[f32],
    ch: usize,
    left: u64,
    total: u64,
    gain: f32,
) {
    let quarter = (total / 4).max(1) as f32;
    mix_tail_add(out, add, ch, left, quarter, gain);
}

#[cfg(test)]
#[path = "pipeline_tests.rs"]
mod tests;

#[test]
fn failed_gapless_read_ahead_ends_the_resampled_current_item_at_its_boundary() {
    use crate::{Event, OfflineOptions, PcmError, PcmRead, PcmSource, Player};

    struct Samples {
        left: usize,
        fail: bool,
    }

    impl PcmSource for Samples {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn channels(&self) -> u16 {
            1
        }

        fn read(&mut self, out: &mut [f32]) -> Result<PcmRead, PcmError> {
            if self.left == 0 {
                return if self.fail {
                    Err("broken follower".into())
                } else {
                    Ok(PcmRead::End)
                };
            }
            let n = self.left.min(out.len());
            out[..n].fill(0.25);
            self.left -= n;
            Ok(PcmRead::Frames(n))
        }
    }

    // Longer than the ring's fill target so set_next arrives before EOF.
    const FRAMES: usize = 96_001;
    for prefix in [0, 8] {
        let (player, events, mut device) = Player::offline(OfflineOptions {
            sample_rate: 44_100,
            channels: 1,
            ..OfflineOptions::default()
        })
        .unwrap();
        let current = Samples { left: FRAMES, fail: false };
        let next = Samples { left: prefix, fail: true };
        player.play(PlayItem::pcm(3, Box::new(current), None));
        player.set_next(PlayItem::pcm(1, Box::new(next), None));
        let audio = device.drain(100_000);
        assert_eq!(audio.len(), (FRAMES * 44_100).div_ceil(48_000));

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut errors = Vec::new();
        let mut ended = Vec::new();
        let mut empty = false;
        while !empty || errors.is_empty() {
            assert!(Instant::now() < deadline, "errors={errors:?}, ended={ended:?}");
            match events.recv_deadline(deadline).expect("playback events") {
                Event::Error { id, message } => {
                    assert!(message.contains("broken follower"), "{message}");
                    errors.push(id);
                }
                Event::TrackChanged { .. } => panic!("promoted the broken follower"),
                Event::Ended { id } => ended.push(id),
                Event::QueueEmpty => empty = true,
                _ => {}
            }
        }
        assert_eq!(errors, [Some(1)]);
        assert_eq!(ended, [3]);
    }
}

#[test]
fn failed_incoming_track_during_crossfade_emits_closing_ended_and_queue_empty() {
    use crate::{Event, OfflineOptions, PcmError, PcmRead, PcmSource, Player};

    struct Samples {
        left: usize,
        fail: bool,
    }

    impl PcmSource for Samples {
        fn sample_rate(&self) -> u32 {
            48_000
        }

        fn channels(&self) -> u16 {
            1
        }

        fn read(&mut self, out: &mut [f32]) -> Result<PcmRead, PcmError> {
            if self.left == 0 {
                return if self.fail {
                    Err("broken incoming crossfade".into())
                } else {
                    Ok(PcmRead::End)
                };
            }
            let n = self.left.min(out.len());
            out[..n].fill(0.25);
            self.left -= n;
            Ok(PcmRead::Frames(n))
        }
    }

    let (player, events, mut device) = Player::offline(OfflineOptions {
        sample_rate: 48_000,
        channels: 1,
        ..OfflineOptions::default()
    })
    .unwrap();
    player.set_crossfade(Some(Duration::from_millis(500)));
    player.play(PlayItem::pcm(
        1,
        Box::new(Samples {
            left: 96_000,
            fail: false,
        }),
        Some(Duration::from_secs(2)),
    ));
    player.set_next(PlayItem::pcm(
        2,
        Box::new(Samples {
            left: 4_000,
            fail: true,
        }),
        Some(Duration::from_secs(2)),
    ));

    let _ = device.drain(200_000);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut changed = Vec::new();
    let mut errors = Vec::new();
    let mut ended = Vec::new();
    let mut empty = false;
    while !empty {
        assert!(
            Instant::now() < deadline,
            "stalled waiting for QueueEmpty: changed={changed:?}, errors={errors:?}, ended={ended:?}"
        );
        match events.recv_deadline(deadline).expect("playback events") {
            Event::TrackChanged { from, to, .. } => changed.push((from, to)),
            Event::Error { id, message } => {
                assert!(message.contains("broken incoming crossfade"), "{message}");
                errors.push(id);
            }
            Event::Ended { id } => ended.push(id),
            Event::QueueEmpty => empty = true,
            _ => {}
        }
    }
    assert_eq!(changed, [(1, 2)]);
    assert_eq!(errors, [Some(2)]);
    assert_eq!(ended, [2]);
    assert_eq!(player.underruns(), 0);
}
