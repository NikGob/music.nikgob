use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Cfg {
    pub(super) rate: u32,
    pub(super) channels: usize,
    pub(super) gen_id: u32,
}

/// Frames pulled per progressive chunk read into the resampling staging buffer.
const PROGRESSIVE_READ_FRAMES: usize = 2048;
/// Maximum time a progressive read waits for an uncomputed chunk before
/// yielding back to the decoder command loop so commands never block.
const PROGRESSIVE_WAIT: Duration = Duration::from_millis(16);

/// Active decoded frame source of an [`Item`]: a single normal source, a
/// synchronized file-based stem pair, or a progressive chunk-streaming pair.
pub(super) enum ActiveSource {
    Single(Box<dyn FrameSource>),
    Stems(StemPair),
    Progressive(ProgressiveStemPair),
}

impl ActiveSource {
    pub(super) fn seek(&mut self, frame: u64) -> Result<(), DecodeError> {
        match self {
            Self::Single(src) => src.seek(frame),
            Self::Stems(pair) => pair.seek(frame),
            Self::Progressive(pair) => {
                pair.seek_frame(frame);
                Ok(())
            }
        }
    }
}

/// Original single-source audio preserved while an item plays from stems, so
/// [`Player::detach_stems`](crate::Player::detach_stems) can revert mid-track
/// without losing the item or reopening an active network stream.
pub(super) enum OriginalSource {
    /// Already-opened single source stashed by `attach_stems` or opened
    /// asynchronously on an opener thread for a deferred backup.
    Opened {
        src: Box<dyn FrameSource>,
        src_rate: u32,
        src_channels: usize,
        total_src: Option<u64>,
        gain_override: Option<f32>,
    },
    /// Primary `PlayItem::source` not yet opened because the item started
    /// directly in dual-stem mode via `PlayItem::stems`.
    Deferred(ItemSource),
}

/// Result of opening a deferred original backup source on an opener thread.
pub(crate) struct OpenedBackup {
    pub(super) src: Box<dyn FrameSource>,
    pub(super) src_rate: u32,
    pub(super) src_channels: usize,
    pub(super) total_src: Option<u64>,
    pub(super) gain_override: Option<f32>,
}

/// Opens a deferred original backup source while preserving `ItemSource`
/// whenever opening was skipped before consuming the opener (or on `File` error).
pub(super) fn open_backup_source(
    source: ItemSource,
    slot: Option<Arc<Slot>>,
    fallback_total: Option<(u64, u32)>,
) -> Result<OpenedBackup, (Option<ItemSource>, DecodeError)> {
    if cancelled(slot.as_ref()) {
        return Err((Some(source), DecodeError::Stream("cancelled".into())));
    }
    let (src, gain_override, dur_override) = match source {
        ItemSource::File(path) => match decode::open_file(&path) {
            Ok(s) => (Box::new(s) as Box<dyn FrameSource>, None, None),
            Err(e) => return Err((Some(ItemSource::File(path)), e)),
        },
        ItemSource::Pcm(pcm) => match PcmFrames::new(pcm) {
            Ok(s) => (Box::new(s) as Box<dyn FrameSource>, None, None),
            Err(e) => return Err((None, e)),
        },
        ItemSource::Stream(open) => {
            if cancelled(slot.as_ref()) {
                return Err((
                    Some(ItemSource::Stream(open)),
                    DecodeError::Stream("cancelled".into()),
                ));
            }
            let bytes = match opening(slot.clone(), open) {
                Ok(b) => b,
                Err(e) => return Err((None, DecodeError::Stream(e))),
            };
            if let Some(s) = &slot
                && !s.attach(bytes.interrupter())
            {
                return Err((None, DecodeError::Stream("cancelled".into())));
            }
            match decode::open_stream(bytes, slot) {
                Ok((s, info)) => (
                    Box::new(s) as Box<dyn FrameSource>,
                    info.gain_db,
                    info.duration,
                ),
                Err(e) => return Err((None, e)),
            }
        }
    };
    let src_rate = src.sample_rate();
    let src_channels = src.channels();
    let total_src = src
        .total_frames()
        .or_else(|| dur_override.map(|d| (d.as_secs_f64() * f64::from(src_rate)).round() as u64))
        .filter(|&n| n > 0)
        .or_else(|| {
            fallback_total.map(|(old, old_rate)| {
                let old_ns = frames_to_ns(old, old_rate);
                ns_to_frames(old_ns, src_rate)
            })
        });
    Ok(OpenedBackup {
        src,
        src_rate,
        src_channels,
        total_src,
        gain_override,
    })
}

fn open_single_source(
    source: ItemSource,
    slot: Option<Arc<Slot>>,
) -> Result<(Box<dyn FrameSource>, Option<f32>, Option<Duration>), DecodeError> {
    match source {
        ItemSource::File(path) => Ok((Box::new(decode::open_file(&path)?), None, None)),
        ItemSource::Pcm(pcm) => Ok((Box::new(PcmFrames::new(pcm)?), None, None)),
        ItemSource::Stream(open) => {
            // Superseded while it waited for a thread: not even begun.
            if cancelled(slot.as_ref()) {
                return Err(DecodeError::Stream("cancelled".into()));
            }
            let bytes = opening(slot.clone(), open).map_err(DecodeError::Stream)?;
            // From here on a cancel reaches the reads of the probe too.
            if let Some(s) = &slot
                && !s.attach(bytes.interrupter())
            {
                return Err(DecodeError::Stream("cancelled".into()));
            }
            let (src, info) = decode::open_stream(bytes, slot)?;
            Ok((Box::new(src), info.gain_db, info.duration))
        }
    }
}

fn set_reuse_stems(key: &mut Option<ReuseKey>, stems: Option<StemPaths>) {
    match key {
        Some(ReuseKey::File { stems: s, .. } | ReuseKey::Stream { stems: s, .. }) => *s = stems,
        None => {}
    }
}

/// An opened but not yet started item.
pub(crate) struct Item {
    pub(super) id: u64,
    pub(super) gain_db: f32,
    pub(super) src: ActiveSource,
    pub(super) src_rate: u32,
    pub(super) src_channels: usize,
    /// Playable length in source frames, from the file or the caller's hint.
    pub(super) total_src: Option<u64>,
    /// Original single-source audio preserved while playing from stems.
    pub(super) backup: Option<OriginalSource>,
    /// Attached stem file paths when playing in dual-stem mode.
    pub(super) stems: Option<StemPaths>,
    pub(super) fx: ItemFx,
    pub(super) speed: Speed,
    /// What the player knows about its reads (see [`crate::cancel`]).
    pub(super) slot: Option<Arc<Slot>>,
    /// Source identity for reusing a preloaded next item on manual `Play`.
    pub(super) reuse_key: Option<ReuseKey>,
    /// Non-fatal stem open failure when `Item::open` fell back to original audio.
    pub(super) stem_open_error: Option<String>,
}

impl Item {
    pub(super) fn open(item: PlayItem, slot: Option<Arc<Slot>>) -> Result<Self, (u64, DecodeError)> {
        let id = item.id;
        let fx = item.fx;
        let mut reuse_key = item.reuse_key();
        let mut hint = item.duration_hint;
        let mut gain_db = item.gain_db;

        let (src, src_rate, src_channels, total_src, backup, stems, stem_open_error) =
            if let Some(stems) = item.stems {
                match StemPair::open(&stems.inst, &stems.vocals) {
                    Ok(pair) => {
                        let src_rate = pair.sample_rate();
                        let src_channels = pair.channels();
                        let total_src = pair
                            .total_frames()
                            .or_else(|| {
                                hint.map(|d| (d.as_secs_f64() * f64::from(src_rate)).round() as u64)
                            })
                            .filter(|&n| n > 0);
                        (
                            ActiveSource::Stems(pair),
                            src_rate,
                            src_channels,
                            total_src,
                            Some(OriginalSource::Deferred(item.source)),
                            Some(stems),
                            None,
                        )
                    }
                    Err(e) => {
                        log::warn!(
                            "karaoke stems failed to open for item {id}, falling back to original audio: {e}"
                        );
                        set_reuse_stems(&mut reuse_key, None);
                        let (src, gain_override, dur_override) =
                            open_single_source(item.source, slot.clone()).map_err(|e| (id, e))?;
                        gain_db = gain_override.unwrap_or(gain_db);
                        hint = dur_override.or(hint);
                        let src_rate = src.sample_rate();
                        let src_channels = src.channels();
                        let total_src = src
                            .total_frames()
                            .or_else(|| {
                                hint.map(|d| (d.as_secs_f64() * f64::from(src_rate)).round() as u64)
                            })
                            .filter(|&n| n > 0);
                        (
                            ActiveSource::Single(src),
                            src_rate,
                            src_channels,
                            total_src,
                            None,
                            None,
                            Some(e.to_string()),
                        )
                    }
                }
            } else {
                let (src, gain_override, dur_override) =
                    open_single_source(item.source, slot.clone()).map_err(|e| (id, e))?;
                gain_db = gain_override.unwrap_or(gain_db);
                hint = dur_override.or(hint);
                let src_rate = src.sample_rate();
                let src_channels = src.channels();
                // A zero length means "unknown" (an unset tag, a FLAC without a
                // sample count), not an empty item: it would clamp every seek to 0.
                let total_src = src
                    .total_frames()
                    .or_else(|| hint.map(|d| (d.as_secs_f64() * f64::from(src_rate)).round() as u64))
                    .filter(|&n| n > 0);
                (
                    ActiveSource::Single(src),
                    src_rate,
                    src_channels,
                    total_src,
                    None,
                    None,
                    None,
                )
            };

        Ok(Self {
            id,
            gain_db: if gain_db.is_finite() {
                gain_db.clamp(-60.0, 30.0)
            } else {
                0.0
            },
            src,
            src_rate,
            src_channels,
            total_src,
            backup,
            stems,
            fx,
            speed: Speed::new(fx.speed),
            slot,
            reuse_key,
            stem_open_error,
        })
        .inspect(|item| {
            if let Some(s) = &item.slot {
                s.mark_opened();
            }
        })
    }

    pub(super) fn has_stems(&self) -> bool {
        matches!(
            self.src,
            ActiveSource::Stems(_) | ActiveSource::Progressive(_)
        )
    }

    pub(super) fn is_progressive_stems(&self) -> bool {
        matches!(self.src, ActiveSource::Progressive(_))
    }

    /// Attaches a progressive chunk-streaming dual-stem source at `pos_ns` on
    /// its own sample rate grid, stashing any previous single source in
    /// `self.backup` (and preserving an existing backup across stem upgrades).
    /// On error `self` is untouched. Returns the source frame landed on.
    pub(super) fn attach_progressive_stems_at(
        &mut self,
        stems: Arc<ProgressiveStems>,
        pos_ns: u64,
    ) -> Result<u64, DecodeError> {
        let mut pair = ProgressiveStemPair::new(stems)?;
        let (new_rate, new_channels) = pair.spec();
        let new_total = pair.total_frames().or_else(|| {
            self.total_src.map(|old| {
                let old_ns = frames_to_ns(old, self.src_rate);
                ns_to_frames(old_ns, new_rate)
            })
        });
        let target = pair.seek(Duration::from_nanos(pos_ns));
        let old_src = std::mem::replace(&mut self.src, ActiveSource::Progressive(pair));
        if let ActiveSource::Single(orig) = old_src {
            self.backup = Some(OriginalSource::Opened {
                src: orig,
                src_rate: self.src_rate,
                src_channels: self.src_channels,
                total_src: self.total_src,
                gain_override: None,
            });
        }
        self.src_rate = new_rate;
        self.src_channels = new_channels;
        self.total_src = new_total;
        self.stems = None;
        self.reuse_key = None;
        Ok(target)
    }

    /// Opens `stems`, seeks both stem decoders to `pos_ns` on their own sample
    /// rate grid, and swaps them in as the active source (stashing any
    /// previous single source in `self.backup`). On error `self` is untouched.
    /// Returns the source frame landed on.
    pub(super) fn attach_stems_at(
        &mut self,
        stems: StemPaths,
        pos_ns: u64,
    ) -> Result<u64, DecodeError> {
        let mut pair = StemPair::open(&stems.inst, &stems.vocals)?;
        let new_rate = pair.sample_rate();
        let new_channels = pair.channels();
        let new_total = pair.total_frames().filter(|&n| n > 0).or_else(|| {
            self.total_src.map(|old| {
                let old_ns = frames_to_ns(old, self.src_rate);
                ns_to_frames(old_ns, new_rate)
            })
        });
        let mut target = ns_to_frames(pos_ns, new_rate);
        if let Some(total) = new_total {
            target = target.min(total);
        }
        if target > 0 {
            pair.seek(target)?;
        }
        let old_src = std::mem::replace(&mut self.src, ActiveSource::Stems(pair));
        if let ActiveSource::Single(orig) = old_src {
            self.backup = Some(OriginalSource::Opened {
                src: orig,
                src_rate: self.src_rate,
                src_channels: self.src_channels,
                total_src: self.total_src,
                gain_override: None,
            });
        }
        self.src_rate = new_rate;
        self.src_channels = new_channels;
        self.total_src = new_total;
        self.stems = Some(stems.clone());
        set_reuse_stems(&mut self.reuse_key, Some(stems));
        Ok(target)
    }

    pub(super) fn has_deferred_stream_backup(&self) -> bool {
        self.has_stems()
            && matches!(
                self.backup,
                Some(OriginalSource::Deferred(ItemSource::Stream(_)))
            )
    }

    pub(super) fn take_deferred_backup(&mut self) -> Option<(ItemSource, Option<(u64, u32)>)> {
        if !matches!(self.backup, Some(OriginalSource::Deferred(_))) {
            return None;
        }
        let Some(OriginalSource::Deferred(source)) = self.backup.take() else {
            return None;
        };
        let fallback_total = self.total_src.map(|t| (t, self.src_rate));
        Some((source, fallback_total))
    }

    pub(super) fn restore_deferred_backup(&mut self, source: ItemSource) {
        if self.backup.is_none() {
            self.backup = Some(OriginalSource::Deferred(source));
        }
    }

    pub(super) fn install_opened_backup(&mut self, opened: OpenedBackup) {
        self.backup = Some(OriginalSource::Opened {
            src: opened.src,
            src_rate: opened.src_rate,
            src_channels: opened.src_channels,
            total_src: opened.total_src,
            gain_override: opened.gain_override,
        });
    }

    /// Reverts from dual-stem playback back to the preserved original source
    /// positioned at `pos_ns`. Returns `Ok(None)` when not playing from stems
    /// (or when no original source exists). On error stems remain active.
    pub(super) fn detach_stems_at(&mut self, pos_ns: u64) -> Result<Option<u64>, DecodeError> {
        if !self.has_stems() {
            return Ok(None);
        }
        let Some(backup) = self.backup.take() else {
            return Ok(None);
        };
        match backup {
            OriginalSource::Opened {
                mut src,
                src_rate,
                src_channels,
                total_src,
                gain_override,
            } => {
                let mut target = ns_to_frames(pos_ns, src_rate);
                if let Some(total) = total_src {
                    target = target.min(total);
                }
                if let Err(e) = src.seek(target) {
                    self.backup = Some(OriginalSource::Opened {
                        src,
                        src_rate,
                        src_channels,
                        total_src,
                        gain_override,
                    });
                    return Err(e);
                }
                if let Some(g) = gain_override
                    && g.is_finite()
                {
                    self.gain_db = g.clamp(-60.0, 30.0);
                }
                self.src = ActiveSource::Single(src);
                self.src_rate = src_rate;
                self.src_channels = src_channels;
                self.total_src = total_src;
                self.stems = None;
                set_reuse_stems(&mut self.reuse_key, None);
                Ok(Some(target))
            }
            OriginalSource::Deferred(source) => {
                if self.cancelled() {
                    self.backup = Some(OriginalSource::Deferred(source));
                    return Err(DecodeError::Stream("cancelled".into()));
                }
                let reopened = if let Some(slot) = &self.slot {
                    if !slot.begin_reopen() {
                        self.backup = Some(OriginalSource::Deferred(source));
                        return Err(DecodeError::Stream("cancelled".into()));
                    }
                    true
                } else {
                    false
                };
                let open_res = open_backup_source(
                    source,
                    self.slot.clone(),
                    self.total_src.map(|t| (t, self.src_rate)),
                );
                if reopened && let Some(slot) = &self.slot {
                    slot.finish_reopen();
                }
                let opened = match open_res {
                    Ok(v) => v,
                    Err((maybe_source, e)) => {
                        if let Some(s) = maybe_source {
                            self.backup = Some(OriginalSource::Deferred(s));
                        }
                        return Err(e);
                    }
                };
                let OpenedBackup {
                    mut src,
                    src_rate,
                    src_channels,
                    total_src,
                    gain_override,
                } = opened;
                let mut target = ns_to_frames(pos_ns, src_rate);
                if let Some(total) = total_src {
                    target = target.min(total);
                }
                if target > 0
                    && let Err(e) = src.seek(target)
                {
                    self.backup = Some(OriginalSource::Opened {
                        src,
                        src_rate,
                        src_channels,
                        total_src,
                        gain_override,
                    });
                    return Err(e);
                }
                if let Some(g) = gain_override
                    && g.is_finite()
                {
                    self.gain_db = g.clamp(-60.0, 30.0);
                }
                self.src = ActiveSource::Single(src);
                self.src_rate = src_rate;
                self.src_channels = src_channels;
                self.total_src = total_src;
                self.stems = None;
                set_reuse_stems(&mut self.reuse_key, None);
                Ok(Some(target))
            }
        }
    }

    pub(super) fn cancelled(&self) -> bool {
        cancelled(self.slot.as_ref())
    }

    /// A read of it failed because it was cancelled or interrupted (not
    /// the stream's own failure); the note is taken.
    pub(super) fn gave_way(&self) -> bool {
        self.slot.as_ref().is_some_and(|s| s.take_gave_way())
    }

    /// A seek that interrupted it is on its way.
    pub(super) fn interrupted(&self) -> bool {
        self.slot.as_ref().is_some_and(|s| s.interrupted())
    }

    /// It takes over as the next item; false when it was superseded.
    pub(super) fn start(&self) -> bool {
        self.slot.as_ref().is_none_or(|s| s.start())
    }

    pub(super) fn set_fx(&mut self, fx: ItemFx) {
        self.fx = fx;
        self.speed = Speed::new(fx.speed);
    }

    /// Source frames in and device frames out, as the smallest ratio: the
    /// source rate times the speed against the device rate. Everything
    /// that converts between the two timelines uses this one ratio, so the
    /// end of the item, the crossfade and the join to the next item fall
    /// where the sound really is.
    pub(super) fn ratio(&self, device_rate: u32) -> (u64, u64) {
        let a = u64::from(self.src_rate) * u64::from(self.speed.num);
        let b = u64::from(device_rate) * u64::from(self.speed.den);
        let g = gcd(a, b);
        (a / g, b / g)
    }

    /// Whether the timbre stage runs for this item.
    pub(super) fn keeps_formants(&self) -> bool {
        self.fx.keep_formants && !self.speed.is_one()
    }

    pub(super) fn duration(&self) -> Option<Duration> {
        if let ActiveSource::Progressive(pair) = &self.src
            && let Some(dur) = pair.duration()
        {
            return Some(dur);
        }
        self.total_src
            .map(|f| Duration::from_secs_f64(f as f64 / f64::from(self.src_rate)))
    }
}

/// One conversion lane (resampler + channel layout + optional formant stage).
/// Normal items use a single lane (`Stream::inst`); dual-stem items run an
/// identical companion lane (`Stream::vocals`) in sample lockstep.
pub(super) struct Lane {
    pub(super) resampler: Option<StreamResampler>,
    /// Puts the voice's timbre back after a speed change; like the
    /// resampler it runs on through a chained item, so the join stays
    /// continuous.
    pub(super) post: Option<Formant>,
    pub(super) raw: Vec<f32>,
    pub(super) tmp: Vec<f32>,
    /// Device-format frames on their way into `post`.
    pub(super) stage: Vec<f32>,
    /// Ready device-format frames and how many of them were handed out.
    pub(super) ready: Vec<f32>,
    pub(super) ready_pos: usize,
}

impl Lane {
    fn new(
        item: &Item,
        cfg: Cfg,
        ratio: (u64, u64),
        map_first: bool,
    ) -> Result<Self, DecodeError> {
        let needs_resample = ratio.0 != ratio.1;
        let rs_channels = if map_first {
            cfg.channels
        } else {
            item.src_channels
        };
        let resampler = if needs_resample {
            let narrow = |v: u64| {
                u32::try_from(v)
                    .map_err(|_| DecodeError::Unsupported("sample rate ratio too large".into()))
            };
            // As rates, not as the reduced ratio: the resampler sizes its
            // filter from them.
            let rate_in = u64::from(item.src_rate) * u64::from(item.speed.num);
            let rate_out = u64::from(cfg.rate) * u64::from(item.speed.den);
            Some(StreamResampler::new(
                narrow(rate_in)?,
                narrow(rate_out)?,
                rs_channels,
            )?)
        } else {
            None
        };
        let post = item.keeps_formants().then(|| {
            let speed = item.speed.num as f32 / item.speed.den as f32;
            Formant::new(cfg.rate, cfg.channels, speed)
        });
        Ok(Self {
            resampler,
            post,
            raw: Vec::new(),
            tmp: Vec::new(),
            stage: Vec::new(),
            ready: Vec::new(),
            ready_pos: 0,
        })
    }

    fn reset(&mut self) {
        if let Some(rs) = &mut self.resampler {
            rs.reset();
        }
        if let Some(post) = &mut self.post {
            post.reset();
        }
        self.raw.clear();
        self.tmp.clear();
        self.stage.clear();
        self.ready.clear();
        self.ready_pos = 0;
    }

    fn ready_frames(&self, dev_channels: usize) -> usize {
        (self.ready.len() - self.ready_pos) / dev_channels
    }

    fn ingest(
        &mut self,
        src_channels: usize,
        dev_channels: usize,
        map_first: bool,
    ) -> Result<(), DecodeError> {
        let Self {
            resampler,
            post,
            raw,
            tmp,
            stage,
            ready,
            ..
        } = self;
        // With the timbre stage on, the converted audio passes through it.
        let dst: &mut Vec<f32> = if post.is_some() {
            stage.clear();
            &mut *stage
        } else {
            &mut *ready
        };
        match resampler {
            None => channels::convert(raw, src_channels, dev_channels, dst),
            Some(rs) if map_first => {
                tmp.clear();
                channels::convert(raw, src_channels, dev_channels, tmp);
                rs.process(tmp, dst)?;
            }
            Some(rs) => {
                tmp.clear();
                rs.process(raw, tmp)?;
                channels::convert(tmp, src_channels, dev_channels, dst);
            }
        }
        if let Some(post) = post {
            post.process(stage, ready);
        }
        raw.clear();
        Ok(())
    }

    fn flush(
        &mut self,
        src_channels: usize,
        dev_channels: usize,
        map_first: bool,
    ) -> Result<(), DecodeError> {
        let Self {
            resampler,
            post,
            tmp,
            stage,
            ready,
            ..
        } = self;
        let dst: &mut Vec<f32> = if post.is_some() {
            stage.clear();
            &mut *stage
        } else {
            &mut *ready
        };
        if let Some(rs) = resampler {
            if map_first {
                rs.finish(dst)?;
            } else {
                tmp.clear();
                rs.finish(tmp)?;
                channels::convert(tmp, src_channels, dev_channels, dst);
            }
        }
        if let Some(post) = post {
            post.process(stage, ready);
            post.finish(ready);
        }
        Ok(())
    }

    fn drain_frames(&mut self, n: usize, dev_channels: usize, out: Option<&mut Vec<f32>>) {
        let samples = n * dev_channels;
        if let Some(out) = out {
            out.extend_from_slice(&self.ready[self.ready_pos..self.ready_pos + samples]);
        }
        self.ready_pos += samples;
        if self.ready_pos >= self.ready.len() / 2 {
            self.ready.drain(..self.ready_pos);
            self.ready_pos = 0;
        }
    }
}

/// Decoded, resampled, channel-mapped audio of one item at the device format.
pub(super) struct Stream {
    pub(super) cfg: Cfg,
    /// Source rate and channel count this stream was constructed for.
    pub(super) src_rate: u32,
    pub(super) src_channels: usize,
    /// Source frames in, device frames out (see [`Item::ratio`]).
    pub(super) ratio: (u64, u64),
    /// Map to the device channel count before resampling (cheaper when
    /// downmixing).
    pub(super) map_first: bool,
    pub(super) inst: Lane,
    pub(super) vocals: Option<Lane>,
    pub(super) src_done: bool,
    /// Source frames fed into the resampler since it was built (this item plus
    /// any chained follower).
    pub(super) src_in: u64,
    /// Device frames handed out since the stream (or the last rebase) began.
    pub(super) handed: u64,
    /// Device frames of the items before the last rebase, so a boundary
    /// computed from `src_in` is relative to the current item.
    pub(super) out_base: u64,
    /// Where this item's own output ends once the stream has chained on
    /// into the next item.
    pub(super) boundary: Option<u64>,
    /// The resampler is being fed from the next item's source, so it never
    /// sees a false silence at the join (gapless across a rate conversion).
    pub(super) chained: bool,
    pub(super) chain_id: Option<u64>,
}

pub(super) enum StreamRead {
    /// This many frames were appended.
    Frames(usize),
    Pending,
    /// A progressive stem source was cancelled mid-stream.
    Cancelled,
    Eof,
}

/// A decoder failure can belong to the item being output or to the item that
/// was read ahead through its resampler at a gapless join.
#[derive(Debug)]
pub(super) struct ActiveReadError {
    pub(super) next_id: Option<u64>,
    pub(super) error: DecodeError,
}

impl From<DecodeError> for ActiveReadError {
    fn from(error: DecodeError) -> Self {
        Self { next_id: None, error }
    }
}

impl Stream {
    pub(super) fn new(item: &Item, cfg: Cfg) -> Result<Self, DecodeError> {
        let ratio = item.ratio(cfg.rate);
        let map_first = item.src_channels > cfg.channels;
        let inst = Lane::new(item, cfg, ratio, map_first)?;
        let vocals = if item.has_stems() {
            Some(Lane::new(item, cfg, ratio, map_first)?)
        } else {
            None
        };
        Ok(Self {
            cfg,
            src_rate: item.src_rate,
            src_channels: item.src_channels,
            ratio,
            map_first,
            inst,
            vocals,
            src_done: false,
            src_in: 0,
            handed: 0,
            out_base: 0,
            boundary: None,
            chained: false,
            chain_id: None,
        })
    }

    pub(super) fn reset(&mut self) {
        self.inst.reset();
        if let Some(voc) = &mut self.vocals {
            voc.reset();
        }
        self.src_done = false;
        self.src_in = 0;
        self.handed = 0;
        self.out_base = 0;
        self.boundary = None;
        self.chained = false;
        self.chain_id = None;
    }

    pub(super) fn ready_frames(&self) -> usize {
        let ch = self.cfg.channels;
        let inst = self.inst.ready_frames(ch);
        match &self.vocals {
            Some(voc) => inst.min(voc.ready_frames(ch)),
            None => inst,
        }
    }

    /// The stream now belongs to the item it chained on into.
    pub(super) fn rebase(&mut self) {
        // `src_in` keeps counting: part of the new item was already fed to
        // the resampler while it was chained on.
        self.out_base += self.boundary.unwrap_or(self.handed);
        self.handed = 0;
        self.boundary = None;
        self.chained = false;
        self.chain_id = None;
    }

    /// Converts freshly decoded source frames and queues them.
    pub(super) fn ingest(&mut self, src_channels: usize) -> Result<(), DecodeError> {
        let dev = self.cfg.channels;
        let map_first = self.map_first;
        self.src_in += (self.inst.raw.len() / src_channels) as u64;
        self.inst.ingest(src_channels, dev, map_first)?;
        if let Some(voc) = &mut self.vocals {
            voc.ingest(src_channels, dev, map_first)?;
        }
        Ok(())
    }

    pub(super) fn flush(&mut self, src_channels: usize) -> Result<(), DecodeError> {
        let dev = self.cfg.channels;
        let map_first = self.map_first;
        self.inst.flush(src_channels, dev, map_first)?;
        if let Some(voc) = &mut self.vocals {
            voc.flush(src_channels, dev, map_first)?;
        }
        self.src_done = true;
        Ok(())
    }

    /// The follower failed before the join. Flush the current item's tail,
    /// discarding any output past the join from earlier successful read-ahead.
    pub(super) fn finish_without_next(&mut self) -> Result<(), DecodeError> {
        self.chained = false;
        self.chain_id = None;
        let boundary = self.boundary.take();
        self.inst.raw.clear();
        self.flush(self.src_channels)?;
        if let Some(end) = boundary {
            let remaining = end.saturating_sub(self.handed) as usize;
            let keep = self.ready_frames().min(remaining) * self.cfg.channels;
            self.inst.ready.truncate(self.inst.ready_pos + keep);
        }
        Ok(())
    }

    /// Appends up to `want` frames to `out` (and identically to `voc_out`
    /// when dual-stem playback is active). With `chain`, the end of a single-
    /// source `item` flows straight into the start of the next item (same
    /// rate, channels and speed) through the same resampler. Items at
    /// different speeds or carrying stems join as two flushed streams, with
    /// no silence between them.
    pub(super) fn read(
        &mut self,
        item: &mut Item,
        mut chain: Option<&mut Item>,
        want: usize,
        out: &mut Vec<f32>,
        voc_out: Option<&mut Vec<f32>>,
    ) -> Result<StreamRead, ActiveReadError> {
        loop {
            let limit = self.boundary.map(|b| b.saturating_sub(self.handed));
            let target = limit.map_or(want, |l| want.min(l as usize));
            if self.ready_frames() >= target || self.src_done {
                break;
            }
            let ready_now = self.ready_frames();
            let status = if self.chained {
                match chain.as_deref_mut() {
                    Some(next) => match &mut next.src {
                        ActiveSource::Single(src) => src
                            .read(&mut self.inst.raw)
                            .map_err(|error| ActiveReadError {
                                next_id: Some(next.id),
                                error,
                            })?,
                        ActiveSource::Stems(_) | ActiveSource::Progressive(_) => ReadStatus::Eof,
                    },
                    None => ReadStatus::Eof,
                }
            } else {
                match (&mut item.src, &mut self.vocals) {
                    (ActiveSource::Single(src), _) => src.read(&mut self.inst.raw)?,
                    (ActiveSource::Stems(pair), Some(voc)) => {
                        pair.read_pair(&mut self.inst.raw, &mut voc.raw)?
                    }
                    (ActiveSource::Progressive(pair), Some(voc)) => {
                        let max_wait = if ready_now > 0 {
                            Duration::ZERO
                        } else {
                            PROGRESSIVE_WAIT
                        };
                        let ch = item.src_channels.max(1);
                        let start_inst = self.inst.raw.len();
                        let start_voc = voc.raw.len();
                        let cap_samples = PROGRESSIVE_READ_FRAMES * ch;
                        self.inst.raw.resize(start_inst + cap_samples, 0.0);
                        voc.raw.resize(start_voc + cap_samples, 0.0);
                        match pair.read_pair(
                            &mut self.inst.raw[start_inst..],
                            &mut voc.raw[start_voc..],
                            max_wait,
                        ) {
                            Ok(ProgressiveRead::Frames(frames)) => {
                                let written = frames * ch;
                                self.inst.raw.truncate(start_inst + written);
                                voc.raw.truncate(start_voc + written);
                                if frames > 0 {
                                    ReadStatus::Data
                                } else {
                                    ReadStatus::Pending
                                }
                            }
                            Ok(ProgressiveRead::Waiting) => {
                                self.inst.raw.truncate(start_inst);
                                voc.raw.truncate(start_voc);
                                ReadStatus::Pending
                            }
                            Ok(ProgressiveRead::Cancelled) => {
                                self.inst.raw.truncate(start_inst);
                                voc.raw.truncate(start_voc);
                                return Ok(StreamRead::Cancelled);
                            }
                            Ok(ProgressiveRead::Eof) => {
                                self.inst.raw.truncate(start_inst);
                                voc.raw.truncate(start_voc);
                                ReadStatus::Eof
                            }
                            Err(e) => {
                                self.inst.raw.truncate(start_inst);
                                voc.raw.truncate(start_voc);
                                return Err(e.into());
                            }
                        }
                    }
                    (ActiveSource::Stems(_) | ActiveSource::Progressive(_), None) => {
                        ReadStatus::Eof
                    }
                }
            };
            match status {
                ReadStatus::Data => self.ingest(item.src_channels)?,
                ReadStatus::Pending => {
                    if self.ready_frames() > 0 {
                        break;
                    }
                    return Ok(StreamRead::Pending);
                }
                ReadStatus::Eof => {
                    let next = chain.as_deref();
                    let can_chain = !self.chained
                        && self.vocals.is_none()
                        && (self.inst.resampler.is_some() || self.inst.post.is_some())
                        && next.is_some_and(|n| {
                            !n.has_stems()
                                && n.src_rate == item.src_rate
                                && n.src_channels == item.src_channels
                                && n.speed == item.speed
                                && n.keeps_formants() == item.keeps_formants()
                        });
                    if can_chain {
                        let rs_in = u128::from(self.src_in) * u128::from(self.ratio.1);
                        let end = rs_in.div_ceil(u128::from(self.ratio.0)) as u64;
                        self.boundary = Some(end.saturating_sub(self.out_base));
                        self.chained = true;
                        self.chain_id = next.map(|n| n.id);
                    } else {
                        self.flush(item.src_channels)?;
                    }
                }
            }
        }
        let limit = self.boundary.map(|b| b.saturating_sub(self.handed));
        let target = limit.map_or(want, |l| want.min(l as usize));
        let n = self.ready_frames().min(target);
        if n == 0 {
            return Ok(if self.src_done || limit == Some(0) {
                StreamRead::Eof
            } else {
                StreamRead::Pending
            });
        }
        let ch = self.cfg.channels;
        self.inst.drain_frames(n, ch, Some(out));
        if let Some(voc) = &mut self.vocals {
            voc.drain_frames(n, ch, voc_out);
        }
        self.handed += n as u64;
        Ok(StreamRead::Frames(n))
    }
}

/// An item being produced.
pub(super) struct Active {
    pub(super) item: Item,
    pub(super) stream: Option<Stream>,
    /// Source frame the stream (re)started from.
    pub(super) start_src: u64,
    /// Device frames handed out since then.
    pub(super) produced: u64,
    /// The item's tone and reverb, built for `fx_cfg` on the first read.
    pub(super) fx: Option<Chain>,
    /// Companion tone and reverb for the vocal stem when stems are active
    /// (linear, so `fx(inst) + g * voc_fx(vocals) == fx(inst + g * vocals)`).
    pub(super) voc_fx: Option<Chain>,
    pub(super) fx_cfg: Option<Cfg>,
    /// The item is over and its reverb plays out: frames left, and of how
    /// many.
    pub(super) ring: Option<(u64, u64)>,
    /// A change of the item's gain gliding in ([`Self::set_gain_db`]).
    pub(super) glide: Option<Glide>,
    /// A read failed because a seek interrupted it, and the seek did not
    /// come: the demuxer may have stopped inside a packet, so the item
    /// starts again where the listener is before it is read on.
    pub(super) stalled: bool,
}

/// A gain change on its way: from `from_db` to the item's own gain over
/// `len` device frames, `done` of them out so far.
#[derive(Clone, Copy, Debug)]
pub(super) struct Glide {
    pub(super) from_db: f32,
    pub(super) done: u64,
    pub(super) len: u64,
}

impl Active {
    pub(super) fn new(item: Item) -> Self {
        Self {
            item,
            stream: None,
            start_src: 0,
            produced: 0,
            fx: None,
            voc_fx: None,
            fx_cfg: None,
            ring: None,
            glide: None,
            stalled: false,
        }
    }

    pub(super) fn has_stems(&self) -> bool {
        self.item.has_stems()
    }

    /// The gain in dB `done` frames into the glide (the item's own when
    /// nothing glides).
    pub(super) fn gain_db_at(&self, done: u64) -> f32 {
        match self.glide {
            Some(g) => {
                let t = (done as f32 / g.len.max(1) as f32).min(1.0);
                g.from_db + (self.item.gain_db - g.from_db) * t
            }
            None => self.item.gain_db,
        }
    }

    /// The item's gain becomes `gain_db`: at once when `glide` is false
    /// (nothing of it is out yet), else from where it is now over
    /// [`GAIN_GLIDE`] at `rate`.
    pub(super) fn set_gain_db(&mut self, gain_db: f32, rate: u32, glide: bool) {
        let now = self.gain_db_at(self.glide.map_or(0, |g| g.done));
        self.item.gain_db = gain_db;
        let len = (u128::from(rate.max(1)) * GAIN_GLIDE.as_millis() / 1000) as u64;
        self.glide = (glide && (now - gain_db).abs() > 0.01).then_some(Glide {
            from_db: now,
            done: 0,
            len: len.max(1),
        });
    }

    /// The linear gain at the start and at the end of the next `frames`
    /// frames (the same unless a change glides); the glide moves on by them.
    pub(super) fn gains(&mut self, normalization: bool, frames: usize) -> (f32, f32) {
        let Some(g) = self.glide else {
            let gain = self.gain(normalization);
            return (gain, gain);
        };
        let end = g.done + frames as u64;
        let linear = |db: f32| {
            if normalization {
                10f32.powf(db / 20.0)
            } else {
                1.0
            }
        };
        let pair = (
            linear(self.gain_db_at(g.done)),
            linear(self.gain_db_at(end)),
        );
        self.glide = (end < g.len).then_some(Glide { done: end, ..g });
        pair
    }

    pub(super) fn id(&self) -> u64 {
        self.item.id
    }

    /// Builds the conversion stream for `cfg` if there is none or if source
    /// parameters / stem mode changed.
    pub(super) fn prepare(&mut self, cfg: Cfg) -> Result<(), DecodeError> {
        let needs_new = self.stream.as_ref().is_none_or(|s| {
            s.cfg != cfg
                || s.src_rate != self.item.src_rate
                || s.src_channels != self.item.src_channels
                || s.vocals.is_some() != self.item.has_stems()
        });
        if needs_new {
            self.stream = Some(Stream::new(&self.item, cfg)?);
        }
        Ok(())
    }

    /// Appends up to `want` device-format frames to `out` (and identically to
    /// `voc_out` when dual-stem playback is active).
    pub(super) fn read(
        &mut self,
        cfg: Cfg,
        want: usize,
        out: &mut Vec<f32>,
        mut voc_out: Option<&mut Vec<f32>>,
        chain: Option<&mut Item>,
    ) -> Result<StreamRead, ActiveReadError> {
        if self.ring.is_some() {
            return Ok(self.read_ring(cfg, want, out, voc_out));
        }
        self.prepare(cfg)?;
        let Some(stream) = self.stream.as_mut() else {
            return Ok(StreamRead::Eof);
        };
        let from = out.len();
        let vfrom = voc_out.as_ref().map_or(0, |v| v.len());
        let r = stream.read(&mut self.item, chain, want, out, voc_out.as_deref_mut())?;
        if let StreamRead::Frames(n) = r {
            self.produced += n as u64;
            let vslice = voc_out.map(|v| &mut v[vfrom..]);
            self.apply_fx(cfg, &mut out[from..], vslice);
        }
        Ok(r)
    }

    /// Runs the item's tone and reverb over freshly read frames (or over
    /// silence after its end, which lets the reverb ring on).
    pub(super) fn apply_fx(&mut self, cfg: Cfg, buf: &mut [f32], voc_buf: Option<&mut [f32]>) {
        let has_stems = self.item.has_stems();
        let needs_rebuild =
            self.fx_cfg != Some(cfg) || (has_stems && self.fx.is_some() && self.voc_fx.is_none());
        if needs_rebuild {
            self.fx = Chain::new(&self.item.fx, cfg.rate, cfg.channels);
            self.voc_fx = if has_stems {
                Chain::new(&self.item.fx, cfg.rate, cfg.channels)
            } else {
                None
            };
            self.fx_cfg = Some(cfg);
        }
        if let Some(fx) = &mut self.fx {
            fx.process(buf);
        }
        if let (Some(vfx), Some(vbuf)) = (&mut self.voc_fx, voc_buf) {
            vfx.process(vbuf);
        }
    }

    /// The source is over and nothing follows: lets a reverb play out
    /// instead of cutting it. False when there is nothing to play out (or
    /// it already did).
    pub(super) fn start_ring_out(&mut self) -> bool {
        if self.ring.is_some() {
            return false;
        }
        let Some(fx) = self.fx.as_ref().filter(|fx| fx.has_long_tail()) else {
            return false;
        };
        let frames = fx.tail_frames();
        self.ring = Some((frames, frames));
        frames > 0
    }

    pub(super) fn ringing(&self) -> bool {
        self.ring.is_some()
    }

    /// The next frames of the reverb playing out, eased to nothing at its
    /// end.
    pub(super) fn read_ring(
        &mut self,
        cfg: Cfg,
        want: usize,
        out: &mut Vec<f32>,
        voc_out: Option<&mut Vec<f32>>,
    ) -> StreamRead {
        let (Some((left, total)), Some(fx)) = (self.ring, self.fx.as_mut()) else {
            return StreamRead::Eof;
        };
        let n = (want as u64).min(left) as usize;
        if n == 0 || self.fx_cfg != Some(cfg) {
            return StreamRead::Eof;
        }
        let ch = cfg.channels;
        let from = out.len();
        out.resize(from + n * ch, 0.0);
        fx.process(&mut out[from..]);
        for (i, frame) in out[from..].chunks_exact_mut(ch).enumerate() {
            let g = (left - i as u64) as f32 / total as f32;
            for s in frame {
                *s *= g;
            }
        }
        if let Some(vout) = voc_out {
            let vfrom = vout.len();
            vout.resize(vfrom + n * ch, 0.0);
            if let Some(vfx) = &mut self.voc_fx {
                vfx.process(&mut vout[vfrom..]);
                for (i, frame) in vout[vfrom..].chunks_exact_mut(ch).enumerate() {
                    let g = (left - i as u64) as f32 / total as f32;
                    for s in frame {
                        *s *= g;
                    }
                }
            }
        }
        self.ring = Some((left - n as u64, total));
        self.produced += n as u64;
        StreamRead::Frames(n)
    }

    /// Positions the source at `src_frame` and drops buffered audio.
    pub(super) fn reposition(&mut self, src_frame: u64) -> Result<(), DecodeError> {
        self.item.src.seek(src_frame)?;
        self.stalled = false;
        // An FX edit or stem swap can change the input ratio, channel count,
        // formant stage, or vocal lane. Device format changes are handled by
        // prepare and apply_fx.
        if let Some(stream) = &mut self.stream {
            let ratio = self.item.ratio(stream.cfg.rate);
            if stream.ratio == ratio
                && stream.src_rate == self.item.src_rate
                && stream.src_channels == self.item.src_channels
                && stream.inst.post.is_some() == self.item.keeps_formants()
                && stream.vocals.is_some() == self.item.has_stems()
            {
                stream.reset();
            } else {
                self.stream = None;
            }
        }
        self.start_src = src_frame;
        self.produced = 0;
        if let Some(fx) = &mut self.fx {
            fx.reset();
        }
        if let Some(vfx) = &mut self.voc_fx {
            vfx.reset();
        }
        self.ring = None;
        Ok(())
    }

    /// Resets cached stream and FX state after a stem attach/detach that
    /// already positioned `self.item.src` at `src_frame`.
    pub(super) fn reset_after_source_swap(&mut self, src_frame: u64) {
        self.stalled = false;
        self.stream = None;
        self.fx = None;
        self.voc_fx = None;
        self.fx_cfg = None;
        self.start_src = src_frame;
        self.produced = 0;
        self.ring = None;
    }

    /// Back to its start: a next item the stream had read ahead into. One
    /// that cannot get there now starts over when it takes over.
    pub(super) fn rewind(&mut self) {
        if self.reposition(0).is_err() {
            self.item.gave_way();
            self.stalled = true;
        }
    }

    /// Device frames from the item's end, if its length is known.
    pub(super) fn remaining(&self, cfg: Cfg) -> Option<u64> {
        let total = self.item.total_src?;
        let (src, dev) = self.item.ratio(cfg.rate);
        let total_dev = (u128::from(total) * u128::from(dev)).div_ceil(u128::from(src));
        let start_dev = u128::from(self.start_src) * u128::from(dev) / u128::from(src);
        let done = start_dev + u128::from(self.produced);
        Some(u64::try_from(total_dev.saturating_sub(done)).unwrap_or(u64::MAX))
    }

    /// What starts when this item does, at `pos_ns` of its timeline.
    pub(super) fn start_at(&self, pos_ns: u64, announce: bool) -> Start {
        Start {
            id: self.item.id,
            pos_ns,
            announce,
            speed: self.item.speed,
            has_vocals: self.item.has_stems(),
        }
    }

    pub(super) fn gain(&self, normalization: bool) -> f32 {
        if normalization {
            10f32.powf(self.item.gain_db / 20.0)
        } else {
            1.0
        }
    }
}

pub(super) struct Crossfade {
    pub(super) to: Active,
    pub(super) len: u64,
    pub(super) done: u64,
}

/// The tone and reverb of an item that ended at a gapless join, still
/// sounding under what follows. It is fed silence; being linear, what it
/// gives added to the next item's own chain is exactly the uncut sound.
pub(super) struct Tail {
    pub(super) fx: Chain,
    pub(super) voc_fx: Option<Chain>,
    pub(super) gain_db: f32,
    pub(super) left: u64,
    pub(super) total: u64,
}
