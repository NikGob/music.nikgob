//! Progressive chunk-streaming dual-stem source (`inst` + `vocals`).
//!
//! Enables karaoke playback to begin as soon as the first separated chunk at
//! the listener's current playback position completes (~1.5-2.5 s) instead of
//! waiting for the full track to finish separating and Opus-encoding.
//!
//! All synchronization (`Mutex` + `Condvar` + atomics) lives strictly on the
//! separator worker thread and the audio decoder thread — the real-time audio
//! callback never touches [`ProgressiveStems`].

use std::collections::VecDeque;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::shared::ns_to_frames;
use crate::types::DecodeError;

/// Progressive stems are always stereo (2 channels: left + right).
const CHANNELS: usize = 2;
/// Maximum samples converted per stack/heap batch when reading/writing spill files.
const SPILL_IO_SAMPLES: usize = 8192;

#[inline]
fn sanitize_f32(s: f32) -> f32 {
    if s.is_finite() { s } else { 0.0 }
}

#[inline]
fn subtract_mix(mix: f32, voc: f32) -> f32 {
    (sanitize_f32(mix) - voc).clamp(-1.0, 1.0)
}

/// Planar stereo payload of one separated chunk.
enum StemChunkData {
    /// Explicit instrumental + vocal vectors (used by [`ProgressiveStems::push_chunk`]
    /// and spilled long-track chunks).
    Both {
        inst_l: Vec<f32>,
        inst_r: Vec<f32>,
        voc_l: Vec<f32>,
        voc_r: Vec<f32>,
    },
    /// Vocal-only vectors; instrumental is computed on the fly from shared
    /// [`ProgressiveStems::mix`] (`(mix - voc).clamp(-1.0, 1.0)`), halving RAM.
    VocalsOnly {
        voc_l: Vec<f32>,
        voc_r: Vec<f32>,
    },
}

/// One separated chunk of planar stereo instrumental + vocal frames.
struct StemChunk {
    start_frame: usize,
    frames: usize,
    data: StemChunkData,
}

#[derive(Clone, Copy)]
struct SpillSlot {
    offset: u64,
    start_frame: usize,
    frames: usize,
    vocals_only: bool,
}

struct SpillBacking {
    file: Option<File>,
    path: PathBuf,
    next_offset: u64,
    max_resident: usize,
}

impl SpillBacking {
    fn file_mut(&mut self) -> std::io::Result<&mut File> {
        self.file
            .as_mut()
            .ok_or_else(|| std::io::Error::other("spill file closed"))
    }
}

impl Drop for SpillBacking {
    fn drop(&mut self) {
        // Close handle before unlinking so Windows non-NTFS / AV-scanned shares
        // never fail `DeleteFileW` with `ERROR_SHARING_VIOLATION`.
        self.file = None;
        let _ = std::fs::remove_file(&self.path);
    }
}

#[derive(Default)]
struct ChunkEntry {
    resident: Option<Arc<StemChunk>>,
    spilled: Option<SpillSlot>,
}

impl ChunkEntry {
    fn is_ready(&self) -> bool {
        self.resident.is_some() || self.spilled.is_some()
    }
}

struct ProgressiveState {
    chunks: Vec<ChunkEntry>,
    resident_order: VecDeque<usize>,
    spill: Option<SpillBacking>,
    finished: bool,
    cancelled: bool,
    error: Option<String>,
}

/// Shared chunk buffer between the background stem separator and the audio
/// decoder thread.
///
/// Chunks may arrive in any order (starting at the listener's current position
/// and dynamically jumping to seek targets via [`Self::request_priority_chunk`]
/// and [`Self::take_priority_chunk`]).
///
/// Memory footprint stays tightly bounded in two ways:
/// - [`Self::new_with_mix`] shares the decoded stereo mix (`Arc<[f32]>`) and
///   stores only vocal chunks, deriving instrumental samples on the fly as
///   `(mix - voc).clamp(-1.0, 1.0)`.
/// - [`Self::new_spilled`] spills distant chunks to a temporary file on disk
///   and evicts them from RAM while keeping a bounded sliding window around
///   playback (reloading seamlessly on backward seek or final Opus encoding).
pub struct ProgressiveStems {
    sample_rate: u32,
    total_frames: usize,
    chunk_frames: usize,
    total_chunks: usize,
    mix: Option<(Arc<[f32]>, Arc<[f32]>)>,
    priority_chunk: AtomicUsize,
    cursor_chunk: AtomicUsize,
    ready_count: AtomicUsize,
    cancelled: AtomicBool,
    finished: AtomicBool,
    state: Mutex<ProgressiveState>,
    cv: Condvar,
}

impl fmt::Debug for ProgressiveStems {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProgressiveStems")
            .field("sample_rate", &self.sample_rate)
            .field("total_frames", &self.total_frames)
            .field("chunk_frames", &self.chunk_frames)
            .field("total_chunks", &self.total_chunks)
            .field("ready_chunks", &self.ready_chunks())
            .field("finished", &self.is_finished())
            .field("cancelled", &self.is_cancelled())
            .finish()
    }
}

enum WaitChunk {
    Ready(Arc<StemChunk>),
    Waiting,
    Cancelled,
    Eof,
    Error(String),
}

fn sanitize_channel(mut v: Vec<f32>, common: usize, expected_len: usize) -> Vec<f32> {
    v.truncate(common);
    for s in &mut v {
        if !s.is_finite() {
            *s = 0.0;
        }
    }
    if v.len() < expected_len {
        v.resize(expected_len, 0.0);
    }
    v
}

fn write_f32_slice(file: &mut File, data: &[f32], scratch: &mut Vec<u8>) -> std::io::Result<()> {
    for part in data.chunks(SPILL_IO_SAMPLES) {
        scratch.clear();
        scratch.reserve(part.len() * 4);
        for &s in part {
            scratch.extend_from_slice(&s.to_ne_bytes());
        }
        file.write_all(scratch)?;
    }
    Ok(())
}

fn read_f32_vec(file: &mut File, len: usize, scratch: &mut Vec<u8>) -> std::io::Result<Vec<f32>> {
    let mut out = Vec::with_capacity(len);
    let mut remaining = len;
    while remaining > 0 {
        let take = remaining.min(SPILL_IO_SAMPLES);
        scratch.resize(take * 4, 0);
        file.read_exact(scratch)?;
        for bytes in scratch.chunks_exact(4) {
            out.push(f32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
        }
        remaining -= take;
    }
    Ok(out)
}

fn spill_chunk_to_disk(spill: &mut SpillBacking, chunk: &StemChunk) -> std::io::Result<SpillSlot> {
    let offset = spill.next_offset;
    let file = spill.file_mut()?;
    file.seek(SeekFrom::Start(offset))?;
    let mut scratch = Vec::with_capacity(SPILL_IO_SAMPLES * 4);
    let vocals_only = match &chunk.data {
        StemChunkData::Both {
            inst_l,
            inst_r,
            voc_l,
            voc_r,
        } => {
            write_f32_slice(file, inst_l, &mut scratch)?;
            write_f32_slice(file, inst_r, &mut scratch)?;
            write_f32_slice(file, voc_l, &mut scratch)?;
            write_f32_slice(file, voc_r, &mut scratch)?;
            false
        }
        StemChunkData::VocalsOnly { voc_l, voc_r } => {
            write_f32_slice(file, voc_l, &mut scratch)?;
            write_f32_slice(file, voc_r, &mut scratch)?;
            true
        }
    };
    let planes: u64 = if vocals_only { 2 } else { 4 };
    spill.next_offset = offset.saturating_add((chunk.frames as u64) * 4 * planes);
    Ok(SpillSlot {
        offset,
        start_frame: chunk.start_frame,
        frames: chunk.frames,
        vocals_only,
    })
}

fn load_chunk_from_disk(spill: &mut SpillBacking, slot: SpillSlot) -> std::io::Result<StemChunk> {
    let file = spill.file_mut()?;
    file.seek(SeekFrom::Start(slot.offset))?;
    let mut scratch = Vec::with_capacity(SPILL_IO_SAMPLES * 4);
    let data = if slot.vocals_only {
        let voc_l = read_f32_vec(file, slot.frames, &mut scratch)?;
        let voc_r = read_f32_vec(file, slot.frames, &mut scratch)?;
        StemChunkData::VocalsOnly { voc_l, voc_r }
    } else {
        let inst_l = read_f32_vec(file, slot.frames, &mut scratch)?;
        let inst_r = read_f32_vec(file, slot.frames, &mut scratch)?;
        let voc_l = read_f32_vec(file, slot.frames, &mut scratch)?;
        let voc_r = read_f32_vec(file, slot.frames, &mut scratch)?;
        StemChunkData::Both {
            inst_l,
            inst_r,
            voc_l,
            voc_r,
        }
    };
    Ok(StemChunk {
        start_frame: slot.start_frame,
        frames: slot.frames,
        data,
    })
}

impl ProgressiveState {
    fn maybe_evict(&mut self, protected: usize, cursor_chunk: usize) {
        let Some(max_resident) = self.spill.as_ref().map(|s| s.max_resident) else {
            return;
        };
        while self.resident_order.len() > max_resident {
            // Evict the resident chunk farthest from the live playback cursor,
            // never evicting `protected` (the chunk just pushed/loaded).
            let victim_pos = self
                .resident_order
                .iter()
                .enumerate()
                .filter(|(_, idx)| **idx != protected)
                .max_by_key(|(_, idx)| {
                    let dist = (**idx).abs_diff(cursor_chunk);
                    let ahead_bonus = usize::from(**idx >= cursor_chunk && dist <= 1);
                    (usize::MAX - ahead_bonus, dist)
                })
                .map(|(pos, _)| pos);
            let Some(pos) = victim_pos else {
                break;
            };
            let Some(victim_idx) = self.resident_order.remove(pos) else {
                break;
            };
            let Some(entry) = self.chunks.get_mut(victim_idx) else {
                continue;
            };
            let Some(chunk) = entry.resident.as_ref() else {
                continue;
            };
            if entry.spilled.is_none()
                && let Some(spill) = self.spill.as_mut()
            {
                match spill_chunk_to_disk(spill, chunk) {
                    Ok(slot) => entry.spilled = Some(slot),
                    Err(e) => {
                        log::warn!("audio: failed to spill progressive stem chunk {victim_idx}: {e}");
                        self.resident_order.push_back(victim_idx);
                        break;
                    }
                }
            }
            entry.resident = None;
        }
    }

    fn record_resident(&mut self, chunk_idx: usize, chunk: Arc<StemChunk>, cursor_chunk: usize) -> bool {
        let entry = &mut self.chunks[chunk_idx];
        let was_empty = !entry.is_ready();
        entry.resident = Some(chunk);
        entry.spilled = None;
        self.resident_order.retain(|&i| i != chunk_idx);
        self.resident_order.push_back(chunk_idx);
        self.maybe_evict(chunk_idx, cursor_chunk);
        was_empty
    }
}

impl ProgressiveStems {
    /// Creates a new progressive dual-stem chunk buffer for a stereo track at
    /// `sample_rate` with `total_frames` total frames split into fixed-stride
    /// chunks of `chunk_frames` frames (clamped to at least 1).
    #[must_use]
    pub fn new(sample_rate: u32, total_frames: usize, chunk_frames: usize) -> Arc<Self> {
        Self::build(sample_rate, total_frames, chunk_frames, None, None)
    }

    /// Creates a memory-efficient progressive buffer that shares the decoded
    /// stereo mix (`mix_l`, `mix_r`) via `Arc` and derives instrumental samples
    /// on the fly as `(mix - voc).clamp(-1.0, 1.0)` when chunks are pushed with
    /// [`Self::push_vocal_chunk`].
    #[must_use]
    pub fn new_with_mix(
        sample_rate: u32,
        total_frames: usize,
        chunk_frames: usize,
        mix_l: Arc<[f32]>,
        mix_r: Arc<[f32]>,
    ) -> Arc<Self> {
        Self::build(
            sample_rate,
            total_frames,
            chunk_frames,
            Some((mix_l, mix_r)),
            None,
        )
    }

    /// Creates a bounded-RAM progressive buffer backed by a temporary spill
    /// file at `spill_path` (removed automatically on drop), keeping at most
    /// `max_resident_chunks` chunks resident in RAM around the playback cursor.
    pub fn new_spilled(
        sample_rate: u32,
        total_frames: usize,
        chunk_frames: usize,
        spill_path: PathBuf,
        max_resident_chunks: usize,
    ) -> std::io::Result<Arc<Self>> {
        let file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(&spill_path)?;
        let spill = SpillBacking {
            file: Some(file),
            path: spill_path,
            next_offset: 0,
            max_resident: max_resident_chunks.max(2),
        };
        Ok(Self::build(
            sample_rate,
            total_frames,
            chunk_frames,
            None,
            Some(spill),
        ))
    }

    fn build(
        sample_rate: u32,
        total_frames: usize,
        chunk_frames: usize,
        mix: Option<(Arc<[f32]>, Arc<[f32]>)>,
        spill: Option<SpillBacking>,
    ) -> Arc<Self> {
        let chunk_frames = chunk_frames.max(1);
        let total_chunks = total_frames.div_ceil(chunk_frames);
        let chunks = (0..total_chunks).map(|_| ChunkEntry::default()).collect();
        Arc::new(Self {
            sample_rate,
            total_frames,
            chunk_frames,
            total_chunks,
            mix,
            priority_chunk: AtomicUsize::new(usize::MAX),
            cursor_chunk: AtomicUsize::new(0),
            ready_count: AtomicUsize::new(0),
            cancelled: AtomicBool::new(false),
            finished: AtomicBool::new(false),
            state: Mutex::new(ProgressiveState {
                chunks,
                resident_order: VecDeque::new(),
                spill,
                finished: false,
                cancelled: false,
                error: None,
            }),
            cv: Condvar::new(),
        })
    }

    /// Sample rate in Hz of the planar stereo stem chunks.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Total track length in frames at [`Self::sample_rate`].
    #[must_use]
    pub fn total_frames(&self) -> usize {
        self.total_frames
    }

    /// Nominal stride in frames per chunk (the final chunk may be shorter).
    #[must_use]
    pub fn chunk_frames(&self) -> usize {
        self.chunk_frames
    }

    /// Total number of chunks covering [`Self::total_frames`].
    #[must_use]
    pub fn total_chunks(&self) -> usize {
        self.total_chunks
    }

    /// Number of chunks currently held resident in RAM (less than or equal to
    /// [`Self::ready_chunks`] when disk spill/eviction is active).
    #[must_use]
    pub fn resident_chunks(&self) -> usize {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.resident_order.len()
    }

    /// Stores a separated stereo chunk (`inst_l/r`, `voc_l/r`), validating
    /// lengths and sanitizing non-finite samples, and wakes any waiting
    /// decoder thread.
    pub fn push_chunk(
        &self,
        chunk_idx: usize,
        start_frame: usize,
        inst_l: Vec<f32>,
        inst_r: Vec<f32>,
        voc_l: Vec<f32>,
        voc_r: Vec<f32>,
    ) {
        if chunk_idx >= self.total_chunks {
            log::warn!(
                "audio: ignoring out-of-range progressive stem chunk {chunk_idx} (total {})",
                self.total_chunks
            );
            return;
        }
        let expected_start = chunk_idx.saturating_mul(self.chunk_frames);
        let expected_len = self
            .total_frames
            .saturating_sub(expected_start)
            .min(self.chunk_frames);
        if expected_len == 0 {
            return;
        }
        if start_frame != expected_start {
            log::warn!(
                "audio: progressive stem chunk {chunk_idx} start_frame {start_frame} != expected {expected_start}"
            );
        }

        let common = inst_l
            .len()
            .min(inst_r.len())
            .min(voc_l.len())
            .min(voc_r.len())
            .min(expected_len);
        if inst_l.len() != expected_len
            || inst_r.len() != expected_len
            || voc_l.len() != expected_len
            || voc_r.len() != expected_len
        {
            log::debug!(
                "audio: normalizing progressive stem chunk {chunk_idx} lengths ({}, {}, {}, {}) to {expected_len}",
                inst_l.len(),
                inst_r.len(),
                voc_l.len(),
                voc_r.len()
            );
        }

        let chunk = Arc::new(StemChunk {
            start_frame: expected_start,
            frames: expected_len,
            data: StemChunkData::Both {
                inst_l: sanitize_channel(inst_l, common, expected_len),
                inst_r: sanitize_channel(inst_r, common, expected_len),
                voc_l: sanitize_channel(voc_l, common, expected_len),
                voc_r: sanitize_channel(voc_r, common, expected_len),
            },
        });

        let cursor_chunk = self.cursor_chunk.load(Ordering::Acquire);
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let was_empty = st.record_resident(chunk_idx, chunk, cursor_chunk);
        if was_empty {
            self.ready_count.fetch_add(1, Ordering::AcqRel);
        }
        drop(st);
        self.cv.notify_all();
    }

    /// Stores a vocal-only separated stereo chunk (`voc_l/r`) when constructed
    /// with [`Self::new_with_mix`]; instrumental samples are derived on the fly
    /// as `(mix - voc).clamp(-1.0, 1.0)`.
    pub fn push_vocal_chunk(
        &self,
        chunk_idx: usize,
        start_frame: usize,
        voc_l: Vec<f32>,
        voc_r: Vec<f32>,
    ) {
        if chunk_idx >= self.total_chunks {
            log::warn!(
                "audio: ignoring out-of-range progressive vocal chunk {chunk_idx} (total {})",
                self.total_chunks
            );
            return;
        }
        let expected_start = chunk_idx.saturating_mul(self.chunk_frames);
        let expected_len = self
            .total_frames
            .saturating_sub(expected_start)
            .min(self.chunk_frames);
        if expected_len == 0 {
            return;
        }
        if start_frame != expected_start {
            log::warn!(
                "audio: progressive vocal chunk {chunk_idx} start_frame {start_frame} != expected {expected_start}"
            );
        }
        let common = voc_l.len().min(voc_r.len()).min(expected_len);
        let chunk = Arc::new(StemChunk {
            start_frame: expected_start,
            frames: expected_len,
            data: StemChunkData::VocalsOnly {
                voc_l: sanitize_channel(voc_l, common, expected_len),
                voc_r: sanitize_channel(voc_r, common, expected_len),
            },
        });

        let cursor_chunk = self.cursor_chunk.load(Ordering::Acquire);
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let was_empty = st.record_resident(chunk_idx, chunk, cursor_chunk);
        if was_empty {
            self.ready_count.fetch_add(1, Ordering::AcqRel);
        }
        drop(st);
        self.cv.notify_all();
    }

    /// Copies chunk `chunk_idx`'s stereo instrumental (`inst_l`, `inst_r`) or
    /// vocal (`voc_l`, `voc_r`) samples into reusable caller buffers for
    /// streaming Opus encoding without retaining full-track copies in RAM.
    /// Returns `Ok(true)` if the chunk exists, `Ok(false)` if not populated.
    pub fn read_chunk_for_encode(
        &self,
        chunk_idx: usize,
        want_inst: bool,
        out_l: &mut Vec<f32>,
        out_r: &mut Vec<f32>,
    ) -> std::io::Result<bool> {
        out_l.clear();
        out_r.clear();
        if chunk_idx >= self.total_chunks {
            return Ok(false);
        }
        let loaded: Arc<StemChunk> = {
            let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(chunk) = st.chunks[chunk_idx].resident.as_ref() {
                Arc::clone(chunk)
            } else if let Some(slot) = st.chunks[chunk_idx].spilled {
                let Some(spill) = st.spill.as_mut() else {
                    return Ok(false);
                };
                Arc::new(load_chunk_from_disk(spill, slot)?)
            } else {
                return Ok(false);
            }
        };
        match &loaded.data {
            StemChunkData::Both {
                inst_l,
                inst_r,
                voc_l,
                voc_r,
            } => {
                if want_inst {
                    out_l.extend_from_slice(inst_l);
                    out_r.extend_from_slice(inst_r);
                } else {
                    out_l.extend_from_slice(voc_l);
                    out_r.extend_from_slice(voc_r);
                }
            }
            StemChunkData::VocalsOnly { voc_l, voc_r } => {
                if want_inst {
                    let start = loaded.start_frame;
                    out_l.reserve(voc_l.len());
                    out_r.reserve(voc_r.len());
                    if let Some((mix_l, mix_r)) = &self.mix {
                        for i in 0..voc_l.len() {
                            let m_l = mix_l.get(start + i).copied().unwrap_or(0.0);
                            let m_r = mix_r.get(start + i).copied().unwrap_or(0.0);
                            out_l.push(subtract_mix(m_l, voc_l[i]));
                            out_r.push(subtract_mix(m_r, voc_r[i]));
                        }
                    } else {
                        out_l.resize(voc_l.len(), 0.0);
                        out_r.resize(voc_r.len(), 0.0);
                    }
                } else {
                    out_l.extend_from_slice(voc_l);
                    out_r.extend_from_slice(voc_r);
                }
            }
        }
        Ok(true)
    }

    /// Marks separation of all chunks complete and wakes any waiting reader.
    pub fn mark_finished(&self) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.finished = true;
        self.finished.store(true, Ordering::Release);
        drop(st);
        self.cv.notify_all();
    }

    /// Records a fatal separation error and wakes any waiting reader.
    pub fn mark_failed(&self, err: String) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.error = Some(err);
        drop(st);
        self.cv.notify_all();
    }

    /// Cancels progressive streaming and wakes any waiting reader immediately.
    pub fn cancel(&self) {
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.cancelled = true;
        self.cancelled.store(true, Ordering::Release);
        drop(st);
        self.cv.notify_all();
    }

    /// Atomically records a seek priority chunk so the separator jumps there
    /// on its next chunk boundary.
    pub fn request_priority_chunk(&self, chunk_idx: usize) {
        if chunk_idx < self.total_chunks && chunk_idx != usize::MAX {
            self.priority_chunk.store(chunk_idx, Ordering::Release);
        }
    }

    /// Atomically takes and clears any pending seek priority chunk for the
    /// separator worker.
    pub fn take_priority_chunk(&self) -> Option<usize> {
        let idx = self.priority_chunk.swap(usize::MAX, Ordering::AcqRel);
        (idx != usize::MAX).then_some(idx)
    }

    /// Returns whether `chunk_idx` has already been pushed and is ready to read
    /// (resident in RAM or spilled on disk).
    #[must_use]
    pub fn is_chunk_ready(&self, chunk_idx: usize) -> bool {
        if chunk_idx >= self.total_chunks {
            return false;
        }
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.chunks[chunk_idx].is_ready()
    }

    /// Number of distinct chunks currently populated.
    #[must_use]
    pub fn ready_chunks(&self) -> usize {
        self.ready_count.load(Ordering::Acquire)
    }

    /// Maps a source `frame` index to its owning chunk index.
    #[must_use]
    pub fn chunk_for_frame(&self, frame: usize) -> usize {
        (frame / self.chunk_frames).min(self.total_chunks.saturating_sub(1))
    }

    /// Whether [`Self::cancel`] has been called.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Whether [`Self::mark_finished`] has been called.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }

    /// Returns the recorded error message, if [`Self::mark_failed`] was called.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        let st = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.error.clone()
    }

    fn resolve_ready(st: &mut ProgressiveState, chunk_idx: usize, cursor_chunk: usize) -> Option<WaitChunk> {
        if st.cancelled {
            return Some(WaitChunk::Cancelled);
        }
        if let Some(entry) = st.chunks.get(chunk_idx) {
            if let Some(chunk) = entry.resident.as_ref() {
                return Some(WaitChunk::Ready(Arc::clone(chunk)));
            }
            if let Some(slot) = entry.spilled {
                let loaded = match st.spill.as_mut() {
                    Some(spill) => load_chunk_from_disk(spill, slot),
                    None => Err(std::io::Error::other("missing progressive spill file")),
                };
                return match loaded {
                    Ok(chunk) => {
                        let chunk = Arc::new(chunk);
                        st.chunks[chunk_idx].resident = Some(Arc::clone(&chunk));
                        st.resident_order.retain(|&i| i != chunk_idx);
                        st.resident_order.push_back(chunk_idx);
                        st.maybe_evict(chunk_idx, cursor_chunk);
                        Some(WaitChunk::Ready(chunk))
                    }
                    Err(e) => Some(WaitChunk::Error(format!("spill reload failed: {e}"))),
                };
            }
        }
        if let Some(err) = &st.error {
            return Some(WaitChunk::Error(err.clone()));
        }
        if st.finished {
            return Some(WaitChunk::Eof);
        }
        None
    }

    fn wait_for_chunk(&self, chunk_idx: usize, max_wait: Duration) -> WaitChunk {
        self.cursor_chunk.store(chunk_idx, Ordering::Release);
        let mut st = self.state.lock().unwrap_or_else(PoisonError::into_inner);

        if let Some(res) = Self::resolve_ready(&mut st, chunk_idx, chunk_idx) {
            return res;
        }
        if max_wait.is_zero() {
            return WaitChunk::Waiting;
        }

        let Some(deadline) = Instant::now().checked_add(max_wait) else {
            return WaitChunk::Waiting;
        };
        loop {
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Self::resolve_ready(&mut st, chunk_idx, chunk_idx)
                    .unwrap_or(WaitChunk::Waiting);
            };
            if rem.is_zero() {
                return Self::resolve_ready(&mut st, chunk_idx, chunk_idx)
                    .unwrap_or(WaitChunk::Waiting);
            }
            let (guard, timeout) = self
                .cv
                .wait_timeout(st, rem)
                .unwrap_or_else(PoisonError::into_inner);
            st = guard;
            if let Some(res) = Self::resolve_ready(&mut st, chunk_idx, chunk_idx) {
                return res;
            }
            if timeout.timed_out() {
                return WaitChunk::Waiting;
            }
        }
    }
}

/// Outcome of one [`ProgressiveStemPair::read_pair`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProgressiveRead {
    /// This many whole stereo frames were written into `inst_out` and `voc_out`.
    Frames(usize),
    /// The chunk at the current cursor was not ready within `max_wait`.
    Waiting,
    /// Streaming was cancelled via [`ProgressiveStems::cancel`].
    Cancelled,
    /// Reached the end of the track.
    Eof,
}

/// Decoder-thread reader over a shared [`ProgressiveStems`] chunk buffer.
pub(crate) struct ProgressiveStemPair {
    stems: Arc<ProgressiveStems>,
    cursor: usize,
    last_requested_chunk: Option<usize>,
}

impl ProgressiveStemPair {
    /// Creates a reader starting at frame 0.
    pub(crate) fn new(stems: Arc<ProgressiveStems>) -> Result<Self, DecodeError> {
        if stems.sample_rate() == 0 {
            return Err(DecodeError::Unsupported(
                "progressive stem source with zero sample rate".into(),
            ));
        }
        Ok(Self {
            stems,
            cursor: 0,
            last_requested_chunk: None,
        })
    }

    /// `(sample_rate, channels)` of this progressive stem source.
    pub(crate) fn spec(&self) -> (u32, usize) {
        (self.stems.sample_rate(), CHANNELS)
    }

    /// Playable length in frames, when non-zero.
    pub(crate) fn total_frames(&self) -> Option<u64> {
        let total = self.stems.total_frames();
        (total > 0).then_some(total as u64)
    }

    /// Total track duration, when known.
    pub(crate) fn duration(&self) -> Option<Duration> {
        let rate = self.stems.sample_rate();
        let total = self.stems.total_frames();
        if rate == 0 || total == 0 {
            return None;
        }
        Some(Duration::from_secs_f64(total as f64 / f64::from(rate)))
    }

    /// Seeks to `pos` on the source timeline, updating the frame cursor and
    /// immediately requesting a priority chunk if the target chunk is not yet
    /// computed. Returns the clamped source frame landed on.
    pub(crate) fn seek(&mut self, pos: Duration) -> u64 {
        let ns = u64::try_from(pos.as_nanos()).unwrap_or(u64::MAX);
        let frame = ns_to_frames(ns, self.stems.sample_rate());
        self.seek_frame(frame)
    }

    /// Seeks to `frame` on the source timeline, requesting a priority chunk if
    /// the target chunk is not yet ready. Returns the clamped source frame.
    pub(crate) fn seek_frame(&mut self, frame: u64) -> u64 {
        let total = self.stems.total_frames();
        let clamped = usize::try_from(frame).unwrap_or(usize::MAX).min(total);
        self.cursor = clamped;
        if clamped < total && self.stems.total_chunks() > 0 {
            let chunk_idx = self.stems.chunk_for_frame(clamped);
            if !self.stems.is_chunk_ready(chunk_idx) {
                self.stems.request_priority_chunk(chunk_idx);
            }
            self.last_requested_chunk = Some(chunk_idx);
        }
        clamped as u64
    }

    /// Reads interleaved stereo frames into `inst_out` and `voc_out` in exact
    /// lockstep, seamlessly spanning adjacent ready chunks.
    ///
    /// Waits up to `max_wait` for the first chunk when none is immediately
    /// ready so the decoder command loop stays responsive to `Pause` / `Seek` /
    /// `DetachStems` / `Play`.
    pub(crate) fn read_pair(
        &mut self,
        inst_out: &mut [f32],
        voc_out: &mut [f32],
        max_wait: Duration,
    ) -> Result<ProgressiveRead, DecodeError> {
        if self.stems.is_cancelled() {
            return Ok(ProgressiveRead::Cancelled);
        }
        let total_frames = self.stems.total_frames();
        if self.cursor >= total_frames || self.stems.total_chunks() == 0 {
            return Ok(ProgressiveRead::Eof);
        }
        let cap_frames = inst_out.len().min(voc_out.len()) / CHANNELS;
        if cap_frames == 0 {
            return Ok(ProgressiveRead::Frames(0));
        }

        let mut written = 0usize;
        while written < cap_frames && self.cursor < total_frames {
            let chunk_idx = self.stems.chunk_for_frame(self.cursor);
            let wait = if written == 0 {
                max_wait
            } else {
                Duration::ZERO
            };
            if self.last_requested_chunk != Some(chunk_idx)
                && !self.stems.is_chunk_ready(chunk_idx)
            {
                self.stems.request_priority_chunk(chunk_idx);
                self.last_requested_chunk = Some(chunk_idx);
            }
            match self.stems.wait_for_chunk(chunk_idx, wait) {
                WaitChunk::Ready(chunk) => {
                    self.last_requested_chunk = Some(chunk_idx);
                    let offset = self.cursor.saturating_sub(chunk.start_frame);
                    let chunk_frames = chunk.frames;
                    if offset >= chunk_frames {
                        let next_cursor = chunk.start_frame.saturating_add(chunk_frames);
                        if next_cursor <= self.cursor {
                            break;
                        }
                        self.cursor = next_cursor;
                        continue;
                    }
                    let take = (cap_frames - written)
                        .min(chunk_frames - offset)
                        .min(total_frames - self.cursor);
                    if take == 0 {
                        break;
                    }
                    let inst_dst =
                        &mut inst_out[written * CHANNELS..(written + take) * CHANNELS];
                    let voc_dst = &mut voc_out[written * CHANNELS..(written + take) * CHANNELS];
                    match &chunk.data {
                        StemChunkData::Both {
                            inst_l,
                            inst_r,
                            voc_l,
                            voc_r,
                        } => {
                            let il = &inst_l[offset..offset + take];
                            let ir = &inst_r[offset..offset + take];
                            let vl = &voc_l[offset..offset + take];
                            let vr = &voc_r[offset..offset + take];
                            for (dst, (&l, &r)) in inst_dst
                                .as_chunks_mut::<CHANNELS>()
                                .0
                                .iter_mut()
                                .zip(il.iter().zip(ir))
                            {
                                dst[0] = l;
                                dst[1] = r;
                            }
                            for (dst, (&l, &r)) in voc_dst
                                .as_chunks_mut::<CHANNELS>()
                                .0
                                .iter_mut()
                                .zip(vl.iter().zip(vr))
                            {
                                dst[0] = l;
                                dst[1] = r;
                            }
                        }
                        StemChunkData::VocalsOnly { voc_l, voc_r } => {
                            let vl = &voc_l[offset..offset + take];
                            let vr = &voc_r[offset..offset + take];
                            let abs_start = chunk.start_frame + offset;
                            if let Some((mix_l, mix_r)) = &self.stems.mix {
                                for (i, (idst, vdst)) in inst_dst
                                    .as_chunks_mut::<CHANNELS>()
                                    .0
                                    .iter_mut()
                                    .zip(voc_dst.as_chunks_mut::<CHANNELS>().0.iter_mut())
                                    .enumerate()
                                {
                                    let ml = mix_l.get(abs_start + i).copied().unwrap_or(0.0);
                                    let mr = mix_r.get(abs_start + i).copied().unwrap_or(0.0);
                                    idst[0] = subtract_mix(ml, vl[i]);
                                    idst[1] = subtract_mix(mr, vr[i]);
                                    vdst[0] = vl[i];
                                    vdst[1] = vr[i];
                                }
                            } else {
                                inst_dst.fill(0.0);
                                for (dst, (&l, &r)) in voc_dst
                                    .as_chunks_mut::<CHANNELS>()
                                    .0
                                    .iter_mut()
                                    .zip(vl.iter().zip(vr))
                                {
                                    dst[0] = l;
                                    dst[1] = r;
                                }
                            }
                        }
                    }
                    written += take;
                    self.cursor += take;
                }
                WaitChunk::Waiting => {
                    if written > 0 {
                        return Ok(ProgressiveRead::Frames(written));
                    }
                    return Ok(ProgressiveRead::Waiting);
                }
                WaitChunk::Cancelled => {
                    if written > 0 {
                        return Ok(ProgressiveRead::Frames(written));
                    }
                    return Ok(ProgressiveRead::Cancelled);
                }
                WaitChunk::Eof => {
                    if written > 0 {
                        return Ok(ProgressiveRead::Frames(written));
                    }
                    return Ok(ProgressiveRead::Eof);
                }
                WaitChunk::Error(msg) => {
                    if written > 0 {
                        return Ok(ProgressiveRead::Frames(written));
                    }
                    return Err(DecodeError::Stream(msg));
                }
            }
        }
        if written > 0 {
            Ok(ProgressiveRead::Frames(written))
        } else {
            Ok(ProgressiveRead::Eof)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    fn make_chunk_data(
        start: usize,
        len: usize,
        inst_bias: f32,
        voc_bias: f32,
    ) -> (Vec<f32>, Vec<f32>, Vec<f32>, Vec<f32>) {
        let mut il = Vec::with_capacity(len);
        let mut ir = Vec::with_capacity(len);
        let mut vl = Vec::with_capacity(len);
        let mut vr = Vec::with_capacity(len);
        for i in 0..len {
            let f = (start + i) as f32 * 1e-4;
            il.push(inst_bias + f);
            ir.push(-(inst_bias + f));
            vl.push(voc_bias + f);
            vr.push(-(voc_bias + f));
        }
        (il, ir, vl, vr)
    }

    #[test]
    fn metadata_send_sync_and_edge_cases() {
        assert_send_sync::<ProgressiveStems>();

        let stems = ProgressiveStems::new(44_100, 10_000, 4_000);
        assert_eq!(stems.sample_rate(), 44_100);
        assert_eq!(stems.total_frames(), 10_000);
        assert_eq!(stems.chunk_frames(), 4_000);
        assert_eq!(stems.total_chunks(), 3);
        assert_eq!(stems.ready_chunks(), 0);
        assert!(!stems.is_chunk_ready(0));
        assert!(!stems.is_chunk_ready(99));
        assert!(!stems.is_cancelled());
        assert!(!stems.is_finished());
        assert_eq!(stems.error(), None);
        assert_eq!(stems.chunk_for_frame(0), 0);
        assert_eq!(stems.chunk_for_frame(3_999), 0);
        assert_eq!(stems.chunk_for_frame(4_000), 1);
        assert_eq!(stems.chunk_for_frame(8_000), 2);
        assert_eq!(stems.chunk_for_frame(999_999), 2);

        let pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();
        assert_eq!(pair.spec(), (44_100, 2));
        assert_eq!(pair.total_frames(), Some(10_000));
        let dur = pair.duration().unwrap();
        assert!((dur.as_secs_f64() - 10_000.0 / 44_100.0).abs() < 1e-6);

        // Zero sample rate is rejected cleanly.
        let bad = ProgressiveStems::new(0, 1000, 500);
        assert!(matches!(
            ProgressiveStemPair::new(bad),
            Err(DecodeError::Unsupported(_))
        ));

        // Zero total frames yields immediate EOF without panicking.
        let empty = ProgressiveStems::new(44_100, 0, 0);
        assert_eq!(empty.chunk_frames(), 1);
        assert_eq!(empty.total_chunks(), 0);
        let mut empty_pair = ProgressiveStemPair::new(empty).unwrap();
        assert_eq!(empty_pair.duration(), None);
        let mut inst = [0.0f32; 8];
        let mut voc = [0.0f32; 8];
        assert_eq!(
            empty_pair
                .read_pair(&mut inst, &mut voc, Duration::from_millis(5))
                .unwrap(),
            ProgressiveRead::Eof
        );
    }

    #[test]
    fn out_of_order_mid_track_chunk_5_plays_immediately_and_spans_seam() {
        let rate = 44_100u32;
        let chunk_frames = 4_410usize; // 0.1 s per chunk
        let total_frames = chunk_frames * 11 + 1_234; // 12 chunks (last partial)
        let stems = ProgressiveStems::new(rate, total_frames, chunk_frames);
        assert_eq!(stems.total_chunks(), 12);

        // Push chunk #5 first (out of order, chunks 0..4 are NOT computed).
        let start5 = 5 * chunk_frames;
        let (mut il5, ir5, mut vl5, vr5) = make_chunk_data(start5, chunk_frames, 0.1, 0.3);
        // Inject non-finite samples to verify NaN/Inf sanitization.
        il5[10] = f32::NAN;
        vl5[11] = f32::INFINITY;
        stems.push_chunk(5, start5, il5, ir5, vl5, vr5);
        assert!(stems.is_chunk_ready(5));
        assert!(!stems.is_chunk_ready(0));
        assert_eq!(stems.ready_chunks(), 1);

        // Seeking straight into chunk #5 plays immediately with zero priority request.
        let mut pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();
        let landed = pair.seek(Duration::from_millis(500)); // frame 22_050 == start5
        assert_eq!(landed as usize, start5);
        assert_eq!(stems.take_priority_chunk(), None);

        let mut inst = vec![0.0f32; 64 * 2];
        let mut voc = vec![0.0f32; 64 * 2];
        let res = pair
            .read_pair(&mut inst, &mut voc, Duration::ZERO)
            .unwrap();
        assert_eq!(res, ProgressiveRead::Frames(64));
        // Verify exact sample values and NaN sanitization.
        assert!((inst[0] - (0.1 + start5 as f32 * 1e-4)).abs() < 1e-6);
        assert!((inst[1] + (0.1 + start5 as f32 * 1e-4)).abs() < 1e-6);
        assert_eq!(inst[10 * 2], 0.0, "NaN in inst_l must be sanitized");
        assert_eq!(voc[11 * 2], 0.0, "Inf in voc_l must be sanitized");

        // Push chunk #6 and read across the chunk #5 -> #6 boundary in one call.
        let start6 = 6 * chunk_frames;
        let (il6, ir6, vl6, vr6) = make_chunk_data(start6, chunk_frames, 0.1, 0.3);
        stems.push_chunk(6, start6, il6, ir6, vl6, vr6);
        assert_eq!(stems.ready_chunks(), 2);

        // Seek 32 frames before the seam and read 64 frames across it.
        pair.seek_frame((start6 - 32) as u64);
        let res = pair
            .read_pair(&mut inst, &mut voc, Duration::ZERO)
            .unwrap();
        assert_eq!(res, ProgressiveRead::Frames(64));
        for i in 0..64 {
            let abs_frame = start6 - 32 + i;
            let expected_i = 0.1 + abs_frame as f32 * 1e-4;
            let expected_v = 0.3 + abs_frame as f32 * 1e-4;
            assert!(
                (inst[i * 2] - expected_i).abs() < 1e-5,
                "inst L mismatch at seam offset {i}"
            );
            assert!(
                (inst[i * 2 + 1] + expected_i).abs() < 1e-5,
                "inst R mismatch at seam offset {i}"
            );
            assert!(
                (voc[i * 2] - expected_v).abs() < 1e-5,
                "voc L mismatch at seam offset {i}"
            );
            assert!(
                (voc[i * 2 + 1] + expected_v).abs() < 1e-5,
                "voc R mismatch at seam offset {i}"
            );
        }
    }

    #[test]
    fn seek_to_uncomputed_chunk_9_sets_priority_waits_and_wakes_on_arrival() {
        let rate = 44_100u32;
        let chunk_frames = 4_410usize;
        let total_frames = chunk_frames * 12;
        let stems = ProgressiveStems::new(rate, total_frames, chunk_frames);
        let mut pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();

        // Seek to uncomputed chunk #9 (0.9 s -> frame 39_690).
        pair.seek(Duration::from_millis(900));
        assert_eq!(stems.take_priority_chunk(), Some(9));
        assert_eq!(stems.take_priority_chunk(), None);

        let mut inst = vec![0.0f32; 128 * 2];
        let mut voc = vec![0.0f32; 128 * 2];
        let t0 = Instant::now();
        let res = pair
            .read_pair(&mut inst, &mut voc, Duration::from_millis(20))
            .unwrap();
        assert_eq!(res, ProgressiveRead::Waiting);
        assert!(
            t0.elapsed() < Duration::from_millis(500),
            "Waiting read blocked too long: {:?}",
            t0.elapsed()
        );
        // Must not re-spam priority chunk while still waiting on the same chunk.
        assert_eq!(stems.take_priority_chunk(), None);

        // Push chunk #9 from another thread after 15 ms -> reader wakes immediately.
        let producer = Arc::clone(&stems);
        let start9 = 9 * chunk_frames;
        let handle = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            producer.push_chunk(
                9,
                start9,
                vec![0.25; chunk_frames],
                vec![-0.25; chunk_frames],
                vec![0.60; chunk_frames],
                vec![-0.60; chunk_frames],
            );
        });

        let t1 = Instant::now();
        let res = pair
            .read_pair(&mut inst, &mut voc, Duration::from_secs(2))
            .unwrap();
        handle.join().unwrap();
        assert_eq!(res, ProgressiveRead::Frames(128));
        assert!(
            t1.elapsed() < Duration::from_secs(1),
            "did not wake promptly on push_chunk: {:?}",
            t1.elapsed()
        );
        assert_eq!(inst[0], 0.25);
        assert_eq!(inst[1], -0.25);
        assert_eq!(voc[0], 0.60);
        assert_eq!(voc[1], -0.60);
    }

    #[test]
    fn cancel_error_and_finished_wake_waiting_reader_immediately() {
        let chunk_frames = 1024usize;
        let total_frames = chunk_frames * 4;

        // 1. cancel() wakes a waiting reader promptly with ProgressiveRead::Cancelled.
        let stems = ProgressiveStems::new(44_100, total_frames, chunk_frames);
        let mut pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();
        let canceller = Arc::clone(&stems);
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            canceller.cancel();
        });
        let mut inst = vec![0.0f32; 64 * 2];
        let mut voc = vec![0.0f32; 64 * 2];
        let t0 = Instant::now();
        let res = pair
            .read_pair(&mut inst, &mut voc, Duration::from_secs(2))
            .unwrap();
        h.join().unwrap();
        assert_eq!(res, ProgressiveRead::Cancelled);
        assert!(stems.is_cancelled());
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "cancel did not wake reader promptly: {:?}",
            t0.elapsed()
        );

        // 2. mark_failed() wakes a waiting reader promptly with DecodeError::Stream.
        let stems = ProgressiveStems::new(44_100, total_frames, chunk_frames);
        let mut pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();
        let failer = Arc::clone(&stems);
        let h = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(15));
            failer.mark_failed("directml oom".into());
        });
        let t1 = Instant::now();
        let err = pair
            .read_pair(&mut inst, &mut voc, Duration::from_secs(2))
            .unwrap_err();
        h.join().unwrap();
        assert!(matches!(err, DecodeError::Stream(ref m) if m == "directml oom"));
        assert_eq!(stems.error().as_deref(), Some("directml oom"));
        assert!(t1.elapsed() < Duration::from_secs(1));

        // 3. Reaching total_frames after mark_finished() returns Eof cleanly.
        let stems = ProgressiveStems::new(44_100, 128, 128);
        stems.push_chunk(0, 0, vec![0.1; 128], vec![0.1; 128], vec![0.2; 128], vec![0.2; 128]);
        stems.mark_finished();
        assert!(stems.is_finished());
        let mut pair = ProgressiveStemPair::new(stems).unwrap();
        let mut full_i = vec![0.0f32; 128 * 2];
        let mut full_v = vec![0.0f32; 128 * 2];
        assert_eq!(
            pair.read_pair(&mut full_i, &mut full_v, Duration::ZERO).unwrap(),
            ProgressiveRead::Frames(128)
        );
        assert_eq!(
            pair.read_pair(&mut full_i, &mut full_v, Duration::ZERO).unwrap(),
            ProgressiveRead::Eof
        );
    }

    #[test]
    fn vocals_only_derives_instrumental_from_mix_and_encodes_chunks() {
        let chunk_frames = 128usize;
        let total_frames = 300usize;
        let mix_l: Arc<[f32]> = (0..total_frames).map(|i| 0.4 + (i as f32) * 1e-3).collect();
        let mix_r: Arc<[f32]> = (0..total_frames).map(|i| -0.3 - (i as f32) * 1e-3).collect();
        let stems = ProgressiveStems::new_with_mix(
            44_100,
            total_frames,
            chunk_frames,
            Arc::clone(&mix_l),
            Arc::clone(&mix_r),
        );
        assert_eq!(stems.total_chunks(), 3);

        for k in 0..3 {
            let start = k * chunk_frames;
            let len = (total_frames - start).min(chunk_frames);
            let voc_l: Vec<f32> = (0..len).map(|i| 0.1 + (start + i) as f32 * 5e-4).collect();
            let voc_r: Vec<f32> = (0..len).map(|i| -0.05 - (start + i) as f32 * 5e-4).collect();
            stems.push_vocal_chunk(k, start, voc_l, voc_r);
        }
        stems.mark_finished();

        let mut pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();
        let mut inst = vec![0.0f32; total_frames * 2];
        let mut voc = vec![0.0f32; total_frames * 2];
        let mut got = 0usize;
        while got < total_frames {
            let mut ib = vec![0.0f32; 64 * 2];
            let mut vb = vec![0.0f32; 64 * 2];
            match pair.read_pair(&mut ib, &mut vb, Duration::ZERO).unwrap() {
                ProgressiveRead::Frames(n) => {
                    inst[got * 2..(got + n) * 2].copy_from_slice(&ib[..n * 2]);
                    voc[got * 2..(got + n) * 2].copy_from_slice(&vb[..n * 2]);
                    got += n;
                }
                other => panic!("unexpected read: {other:?}"),
            }
        }
        for i in 0..total_frames {
            let exp_vl = 0.1 + i as f32 * 5e-4;
            let exp_vr = -0.05 - i as f32 * 5e-4;
            let exp_il = (mix_l[i] - exp_vl).clamp(-1.0, 1.0);
            let exp_ir = (mix_r[i] - exp_vr).clamp(-1.0, 1.0);
            assert!((voc[i * 2] - exp_vl).abs() < 1e-6);
            assert!((voc[i * 2 + 1] - exp_vr).abs() < 1e-6);
            assert!((inst[i * 2] - exp_il).abs() < 1e-6);
            assert!((inst[i * 2 + 1] - exp_ir).abs() < 1e-6);
        }

        // Verify streaming encode reader returns identical derived inst & vocals.
        let mut enc_l = Vec::new();
        let mut enc_r = Vec::new();
        assert!(stems.read_chunk_for_encode(2, true, &mut enc_l, &mut enc_r).unwrap());
        assert_eq!(enc_l.len(), total_frames - 2 * chunk_frames);
        for (j, &s) in enc_l.iter().enumerate() {
            let i = 2 * chunk_frames + j;
            assert!((s - inst[i * 2]).abs() < 1e-6);
        }
    }

    #[test]
    fn spilled_progressive_stems_evicts_to_disk_reloads_on_seek_and_cleans_up_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let spill_path = dir.path().join("stems.spill");
        let chunk_frames = 256usize;
        let total_chunks = 6usize;
        let total_frames = chunk_frames * total_chunks;

        {
            let stems = ProgressiveStems::new_spilled(
                44_100,
                total_frames,
                chunk_frames,
                spill_path.clone(),
                2,
            )
            .unwrap();
            for k in 0..total_chunks {
                let val_i = 0.1 + k as f32 * 0.05;
                let val_v = -0.2 - k as f32 * 0.05;
                stems.push_chunk(
                    k,
                    k * chunk_frames,
                    vec![val_i; chunk_frames],
                    vec![-val_i; chunk_frames],
                    vec![val_v; chunk_frames],
                    vec![-val_v; chunk_frames],
                );
            }
            stems.mark_finished();
            assert_eq!(stems.ready_chunks(), total_chunks);
            assert!(
                stems.resident_chunks() <= 2,
                "resident chunks must stay bounded: {}",
                stems.resident_chunks()
            );
            assert!(spill_path.exists());

            // Seek back to chunk #0 (evicted to disk) and verify exact reload.
            let mut pair = ProgressiveStemPair::new(Arc::clone(&stems)).unwrap();
            pair.seek_frame(0);
            let mut inst = vec![0.0f32; 64 * 2];
            let mut voc = vec![0.0f32; 64 * 2];
            assert_eq!(
                pair.read_pair(&mut inst, &mut voc, Duration::ZERO).unwrap(),
                ProgressiveRead::Frames(64)
            );
            assert!((inst[0] - 0.1).abs() < 1e-6);
            assert!((voc[0] + 0.2).abs() < 1e-6);
            assert!(stems.resident_chunks() <= 2);

            // Verify read_chunk_for_encode reads spilled chunks seamlessly.
            let mut enc_l = Vec::new();
            let mut enc_r = Vec::new();
            assert!(stems.read_chunk_for_encode(4, true, &mut enc_l, &mut enc_r).unwrap());
            assert_eq!(enc_l.len(), chunk_frames);
            assert!((enc_l[0] - 0.3).abs() < 1e-6);
            assert!((enc_r[0] + 0.3).abs() < 1e-6);
        }

        // Spill file must be unlinked once the last Arc<ProgressiveStems> drops.
        assert!(!spill_path.exists(), "spill file should be removed on drop");
    }
}
