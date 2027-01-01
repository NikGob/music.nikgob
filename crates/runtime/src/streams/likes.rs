//! Likes both ways.
//!
//! * Push: a like / unlike here (a track, or an album = its tracks) goes to
//!   every logged-in service the track has an id in, when
//!   [`nikgob_view::Prefs::push_likes`] is on. Pushes wait in a queue per
//!   service for [`StreamSchedule::like_delay`] and go out together (Spotify:
//!   40 per request; YouTube: one at a time); a like and its unlike within
//!   that time cancel out and send nothing.
//! * Pull: each logged-in service's liked list is compared with the one the
//!   last pull saw (`remote_like`): as soon as its login is up, then every
//!   [`StreamSchedule::likes_every`] (± jitter), and on window focus or a
//!   playback start when the last check is older than
//!   [`StreamSchedule::likes_fresh`]. A check reads only the first page
//!   and the list's length ([`StreamService::liked_head`]): when every
//!   track of it is known and the counts add up, nothing else is asked
//!   (one request); new likes at the top come from that page; anything else
//!   (an unlike, more than a page of news) and once a day read the whole
//!   list. A new remote like becomes a like here (origin `sync`, so it
//!   downloads like a new like); a remote unlike takes the like back only
//!   if that like came from this service. Pulled likes are never pushed
//!   back, so nothing echoes.
//! * An unlike sent from here is remembered ([`nikgob_library::RemoteUnlike`])
//!   until the service's list stops showing the track: a check never brings
//!   it back as a new like, even when the service ignores the unlike. A
//!   whole-list read that still shows it sends the unlike again, at most
//!   [`UNLIKE_TRIES`] times in all; a like here forgets it.
//! * The very first pull of a service behaves like an import: its likes land
//!   in the library with wishlist items that wait (`import`, "ждёт") for the
//!   user's "скачать" instead of starting hundreds of downloads. The API
//!   import ([`super::cold`]) goes through the same code, so whichever runs
//!   first takes the likes and the other finds them known.
//!
//! [`StreamSchedule::like_delay`]: super::StreamSchedule::like_delay
//! [`StreamSchedule::likes_every`]: super::StreamSchedule::likes_every
//! [`StreamSchedule::likes_fresh`]: super::StreamSchedule::likes_fresh
//! [`StreamService::liked_head`]: nikgob_core::streaming::StreamService::liked_head

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use nikgob_core::i18n::activity::{fmt_first_likes_in, fmt_like_failed_in};
use nikgob_core::i18n::{activity_in, common_in};
use nikgob_core::model::{TrackId, WishlistOrigin};
use nikgob_core::streaming::{LikedHead, RemoteId, Service, StreamError, StreamTrack};
use nikgob_library::{RemoteLike, RemoteLikeItem};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::Msg;
use crate::Worker;

/// Library meta key: when the whole liked list of a service was last read
/// (plus cached remote header metadata for `judge_head_with`).
fn full_key(service: Service) -> String {
    format!("likes_full.{service}")
}

/// Number of newest remote track IDs kept in `FullHeadMeta` so services that
/// omit `head.total` can still detect page-1 changes without full pagination.
const HEAD_PREFIX_MAX: usize = 100;

/// Cached summary of the last reconciled full liked-list pull, persisted as
/// the value of `likes_full.<service>`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct FullHeadMeta {
    /// Observed `head.total` reported right before the reconciled full pull
    /// (`Some` when >= `known_len`, capturing unavailable/ghost playlist items).
    #[serde(default)]
    pub(crate) header_total: Option<u32>,
    /// Number of unique playable remote track IDs returned by that full pull.
    #[serde(default)]
    pub(crate) known_len: usize,
    /// Leading newest-first remote IDs from that pull (used when a service
    /// returns `head.total == None`).
    #[serde(default)]
    pub(crate) top_prefix: Vec<String>,
}

impl FullHeadMeta {
    fn parse(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        serde_json::from_str(trimmed).ok()
    }

    fn ghost_offset(&self) -> usize {
        self.header_total
            .and_then(|h| (h as usize).checked_sub(self.known_len))
            .unwrap_or(0)
    }
}

/// Library cache key: signature of a suspicious mass drop waiting for a second
/// consecutive confirmation before unliking tracks.
fn drop_guard_key(service: Service) -> String {
    format!("likes_drop_guard.{service}")
}

/// How long a drop-guard confirmation stays valid (48 hours).
const DROP_GUARD_TTL_MS: i64 = 48 * 3600 * 1000;

/// Stable digest of a suspicious mass drop (`liked_len`, `raw_gone.len()`, and
/// the SHA-256 of the sorted missing remote IDs) so two distinct truncated
/// responses with equal counts never confirm each other.
fn drop_signature(liked_len: usize, raw_gone: &[RemoteLike]) -> String {
    let mut ids: Vec<&str> = raw_gone.iter().map(|k| k.remote.id.as_str()).collect();
    ids.sort_unstable();
    let mut h = Sha256::new();
    h.update((liked_len as u64).to_le_bytes());
    h.update((ids.len() as u64).to_le_bytes());
    for id in ids {
        h.update(id.as_bytes());
        h.update([0u8]);
    }
    let digest = h.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    format!("{liked_len}:{}:{hex}", raw_gone.len())
}

/// Whether a non-partial full pull lost suspiciously many previously known
/// likes at once (e.g. an empty YouTube shelf response or truncated pagination):
/// * an empty response when at least 5 likes were previously known, or
/// * more than half of at least 20 previously known likes vanished in one pull.
pub(crate) fn is_suspicious_mass_drop(known_len: usize, liked_len: usize, gone_len: usize) -> bool {
    (known_len >= 5 && liked_len == 0) || (known_len >= 20 && gone_len.saturating_mul(2) > known_len)
}

/// Likes and unlikes waiting to be sent, per service.
#[derive(Default)]
pub(crate) struct LikeQueue {
    pending: HashMap<Service, Vec<(RemoteId, bool)>>,
    /// A flush is on its way.
    armed: HashSet<Service>,
    /// `head.total` observed on the `liked_head` response that triggered an
    /// in-flight full `liked()` pull, saved once that pull reconciles cleanly.
    pending_head_total: HashMap<Service, Option<u32>>,
}

impl LikeQueue {
    fn set_pending_head_total(&mut self, service: Service, total: Option<u32>) {
        self.pending_head_total.insert(service, total);
    }

    fn take_pending_head_total(&mut self, service: Service) -> Option<u32> {
        self.pending_head_total.remove(&service).flatten()
    }

    fn clear_pending_head_total(&mut self, service: Service) {
        self.pending_head_total.remove(&service);
    }
    fn push_entry(&mut self, remote: RemoteId, on: bool) -> bool {
        let q = self.pending.entry(remote.service).or_default();
        if let Some(i) = q.iter().position(|(r, _)| *r == remote) {
            if q[i].1 != on {
                q.remove(i);
            }
            return false;
        }
        q.push((remote, on));
        true
    }

    /// Queues `remote` → `on`; a pending opposite cancels out (nothing is
    /// sent). Returns whether the queue was empty (a flush must be armed).
    pub(crate) fn push(&mut self, remote: RemoteId, on: bool) -> bool {
        let service = remote.service;
        if !self.push_entry(remote, on) {
            return false;
        }
        self.armed.insert(service)
    }

    /// Queues `remote` → `on` without arming a flush timer (used while
    /// offline; `likes_tick` flushes unarmed entries once back online).
    fn push_unarmed(&mut self, remote: RemoteId, on: bool) {
        self.push_entry(remote, on);
    }

    /// Whether `service` has queued likes waiting without an armed flush timer.
    fn has_unarmed(&self, service: Service) -> bool {
        !self.armed.contains(&service)
            && self.pending.get(&service).is_some_and(|q| !q.is_empty())
    }

    fn take(&mut self, service: Service) -> Vec<(RemoteId, bool)> {
        self.armed.remove(&service);
        self.pending.remove(&service).unwrap_or_default()
    }

    fn put_back_entries(&mut self, service: Service, taken: Vec<(RemoteId, bool)>) {
        let q = self.pending.entry(service).or_default();
        let since = std::mem::replace(q, taken);
        for (remote, on) in since {
            if let Some(i) = q.iter().position(|(r, _)| *r == remote) {
                if q[i].1 != on {
                    q.remove(i);
                }
            } else {
                q.push((remote, on));
            }
        }
    }

    /// Puts what [`Self::take`] took back in front of anything queued
    /// since, a flush armed for it (the caller sends it later).
    fn put_back(&mut self, service: Service, taken: Vec<(RemoteId, bool)>) {
        self.put_back_entries(service, taken);
        self.armed.insert(service);
    }

    /// Puts what [`Self::take`] took back without arming a flush timer
    /// (while offline; `likes_tick` flushes them once connectivity returns).
    fn put_back_unarmed(&mut self, service: Service, taken: Vec<(RemoteId, bool)>) {
        self.put_back_entries(service, taken);
    }
}

/// Queued likes of a service that is gone for a moment (switched off, an
/// account change) are tried again this long after.
const LIKES_AGAIN: Duration = Duration::from_secs(60);

/// An unlike the service's list still shows this long after it was sent is
/// sent again (by the next whole-list read).
const UNLIKE_AGAIN: Duration = Duration::from_secs(10 * 60);
/// How many times an unlike is sent in all.
const UNLIKE_TRIES: u32 = 3;

/// What a head check says.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum HeadVerdict {
    /// Nothing new, nothing gone.
    Same,
    /// Only these (from the head, newest first) are new.
    New(Vec<StreamTrack>),
    /// Something else changed: read the whole list.
    Full,
}

/// Compares the head of a liked list with what the last pull saw.
#[cfg(test)]
pub(crate) fn judge_head(head: &LikedHead, known: &HashSet<String>) -> HeadVerdict {
    judge_head_with(head, known, None)
}

/// Compares the head of a liked list with `known`, accounting for any
/// unavailable/ghost playlist items cached from the last full pull in `cached`.
pub(crate) fn judge_head_with(
    head: &LikedHead,
    known: &HashSet<String>,
    cached: Option<&FullHeadMeta>,
) -> HeadVerdict {
    let new: Vec<StreamTrack> = head
        .tracks
        .iter()
        .filter(|t| !known.contains(&t.id.id))
        .cloned()
        .collect();
    // The newest likes are on top: news below a known track, or a last
    // track that is news too (more news on the next page), is not a clean
    // addition.
    let first_known = head.tracks.iter().position(|t| known.contains(&t.id.id));
    let clean_top = match first_known {
        Some(i) => head.tracks[i..].iter().all(|t| known.contains(&t.id.id)),
        None => head.complete,
    };
    if !clean_top {
        return HeadVerdict::Full;
    }
    match head.total {
        Some(total) => {
            let ghost_offset = cached.map_or(0, FullHeadMeta::ghost_offset);
            let expected = known.len().saturating_add(new.len()).saturating_add(ghost_offset);
            if total as usize != expected {
                return HeadVerdict::Full;
            }
        }
        None => {
            let Some(meta) = cached.filter(|m| m.header_total.is_none() && !m.top_prefix.is_empty()) else {
                return HeadVerdict::Full;
            };
            let Some(start) = first_known else {
                return HeadVerdict::Full;
            };
            let known_tail = &head.tracks[start..];
            let check_len = known_tail.len().min(meta.top_prefix.len());
            if check_len == 0
                || !known_tail[..check_len]
                    .iter()
                    .zip(&meta.top_prefix[..check_len])
                    .all(|(t, id)| t.id.id == *id)
            {
                return HeadVerdict::Full;
            }
        }
    }
    if new.is_empty() {
        HeadVerdict::Same
    } else {
        HeadVerdict::New(new)
    }
}

impl Worker {
    /// From the tick: each logged-in service whose check is due (as soon as
    /// its login is up: the Spotify login is restored in the background).
    pub(crate) fn likes_tick(&mut self) {
        if self.effective_offline() {
            return;
        }
        for &s in Service::ALL {
            if self.streaming.like_queue.has_unarmed(s) {
                self.flush_likes(s);
            }
        }
        if !self.background_sync() {
            return;
        }
        let now = Instant::now();
        for &s in Service::ALL {
            let due = self
                .streaming
                .likes
                .get(&s)
                .is_none_or(|l| !l.pulling && l.next_at.is_none_or(|at| now >= at));
            if due {
                self.pull_likes(s);
            }
        }
    }

    /// Window focus, a playback start: a check older than
    /// [`super::StreamSchedule::likes_fresh`] runs now.
    pub(crate) fn likes_if_stale(&mut self) {
        if !self.background_sync() {
            return;
        }
        let fresh = self.streaming.schedule.likes_fresh;
        for &s in Service::ALL {
            let stale = self
                .streaming
                .likes
                .get(&s)
                .is_some_and(|l| {
                    // A rate-limited check already has its retry set.
                    !l.pulling && l.limited == 0 && l.last.is_some_and(|t| t.elapsed() >= fresh)
                });
            if stale {
                self.pull_likes(s);
            }
        }
    }

    /// Checks a service's likes now: its head, or the whole list when that
    /// is due (first pull, once a day).
    pub(crate) fn pull_likes(&mut self, service: Service) {
        if !self.background_sync() {
            return;
        }
        let Some(svc) = self.service(service) else { return };
        if svc.catalogue_only() || !svc.account().is_logged_in() {
            return;
        }
        // The listener's YouTube Music first: the check looks again later.
        if service == Service::Youtube && self.youtube_listened() {
            let again = Instant::now() + self.streaming.schedule.listener_recheck;
            let l = self.streaming.likes.entry(service).or_default();
            if !l.pulling {
                l.next_at = Some(again);
            }
            return;
        }
        let every = self.streaming.schedule.jittered(self.streaming.schedule.likes_every);
        let full_every = self.streaming.schedule.likes_full_every;
        let l = self.streaming.likes.entry(service).or_default();
        if l.pulling {
            return;
        }
        let initial = l.last.is_none();
        l.pulling = true;
        l.last = Some(Instant::now());
        l.next_at = Some(Instant::now() + every);
        let first = !self.lib.likes_pulled(service).unwrap_or(true);
        let now = nikgob_library::now_ms();
        let full_due = self
            .lib
            .cache_get(&full_key(service))
            .ok()
            .flatten()
            .is_none_or(|(at, _)| now - at >= full_every.as_millis() as i64);
        let stagger = if initial { self.like_stagger(service) } else { Duration::ZERO };
        if first || full_due {
            log::debug!("{service}: reading the whole liked list");
            let state = self.state.clone();
            self.streaming.spawn(async move {
                if !stagger.is_zero() {
                    tokio::time::sleep(stagger).await;
                }
                if !Self::sync_allowed(&state.read()) {
                    return Msg::LikesPulled(service, Err(StreamError::Unavailable));
                }
                Msg::LikesPulled(service, svc.liked().await)
            });
        } else {
            let state = self.state.clone();
            self.streaming.spawn(async move {
                if !stagger.is_zero() {
                    tokio::time::sleep(stagger).await;
                }
                if !Self::sync_allowed(&state.read()) {
                    return Msg::LikesPulled(service, Err(StreamError::Unavailable));
                }
                Msg::LikesHead(service, svc.liked_head().await)
            });
        }
    }

    fn like_stagger(&self, service: Service) -> Duration {
        let slot = Service::ALL.iter().position(|s| *s == service).unwrap_or_default();
        let schedule = &self.streaming.schedule;
        schedule.jittered(schedule.sync_stagger.min(Duration::from_millis(350)) * slot as u32)
    }

    pub(crate) fn likes_head(&mut self, service: Service, r: Result<LikedHead, StreamError>) {
        let head = match r {
            Ok(h) => h,
            Err(e) => {
                log::warn!("{service}: checking likes: {e}");
                self.likes_failed(service, &e);
                return;
            }
        };
        self.streaming.likes.entry(service).or_default().limited = 0;
        if head.complete {
            // Guard against a truncated page falsely marked complete (e.g. a
            // missed YouTube continuation token while the header still reports
            // more tracks): ingest any new top tracks as partial without
            // unliking the rest of the list.
            if head.total.is_some_and(|total| (total as usize) > head.tracks.len()) {
                log::warn!(
                    "{service}: liked_head marked complete with {} tracks but header reports {}; treating as partial",
                    head.tracks.len(),
                    head.total.unwrap_or_default()
                );
                self.streaming.likes.entry(service).or_default().pulling = false;
                self.take_likes(service, head.tracks, true);
                return;
            }
            self.likes_pulled(service, Ok(head.tracks));
            return;
        }
        // Unliked here and still listed there: not news either.
        let known: HashSet<String> = self
            .lib
            .remote_likes(service)
            .unwrap_or_default()
            .into_iter()
            .map(|k| k.remote.id)
            .chain(self.lib.remote_unlikes(service).unwrap_or_default().into_keys())
            .collect();
        let cached_full = self.lib.cache_get(&full_key(service)).ok().flatten();
        let cached_meta = cached_full.as_ref().and_then(|(_, raw)| FullHeadMeta::parse(raw));
        match judge_head_with(&head, &known, cached_meta.as_ref()) {
            HeadVerdict::Same => {
                log::debug!("{service}: likes unchanged ({} known)", known.len());
                self.streaming.likes.entry(service).or_default().pulling = false;
            }
            HeadVerdict::New(new) => {
                log::debug!("{service}: {} new likes at top of head", new.len());
                self.streaming.likes.entry(service).or_default().pulling = false;
                if let (Some((at, _)), Some(mut meta)) = (cached_full, cached_meta)
                    && head.total.is_none()
                {
                    let mut seen = HashSet::with_capacity(head.tracks.len());
                    let mut prefix = Vec::with_capacity(HEAD_PREFIX_MAX);
                    for id in head
                        .tracks
                        .iter()
                        .map(|t| t.id.id.as_str())
                        .chain(meta.top_prefix.iter().map(String::as_str))
                    {
                        if seen.insert(id) {
                            prefix.push(id.to_owned());
                            if prefix.len() >= HEAD_PREFIX_MAX {
                                break;
                            }
                        }
                    }
                    meta.top_prefix = prefix;
                    meta.known_len = meta.known_len.saturating_add(new.len());
                    if let Ok(payload) = serde_json::to_string(&meta) {
                        let _ = self.lib.cache_put(&full_key(service), at, &payload);
                    }
                }
                // Pass the full head page (including known tracks below the new
                // ones) so `apply_remote_likes_with` retains full positional
                // anchors while treating the pull as partial.
                self.take_likes(service, head.tracks, true);
            }
            HeadVerdict::Full => {
                log::debug!("{service}: likes changed beyond their first page: reading them all");
                if !self.background_sync() {
                    let l = self.streaming.likes.entry(service).or_default();
                    l.pulling = false;
                    l.next_at = None;
                    return;
                }
                let Some(svc) = self.service(service) else {
                    self.streaming.likes.entry(service).or_default().pulling = false;
                    return;
                };
                self.streaming.like_queue.set_pending_head_total(service, head.total);
                self.streaming
                    .spawn(async move { Msg::LikesPulled(service, svc.liked().await) });
            }
        }
    }

    pub(crate) fn likes_pulled(&mut self, service: Service, r: Result<Vec<StreamTrack>, StreamError>) {
        let liked = match r {
            Ok(l) => l,
            Err(e) => {
                self.streaming.like_queue.clear_pending_head_total(service);
                log::warn!("{service}: pulling likes: {e}");
                self.likes_failed(service, &e);
                return;
            }
        };
        let l = self.streaming.likes.entry(service).or_default();
        l.pulling = false;
        l.limited = 0;
        let now = nikgob_library::now_ms();
        // A list cut at the service's cap says nothing about what is gone.
        let capped = self.service(service).is_some_and(|s| s.liked_partial());
        let pending_total = self.streaming.like_queue.take_pending_head_total(service);
        let payload = self.build_full_head_payload(service, &liked, capped, pending_total);
        let _ = self.lib.cache_put(&full_key(service), now, &payload);
        self.take_likes(service, liked, capped);
    }

    /// Builds the serialized [`FullHeadMeta`] payload for `likes_full.<service>`
    /// when a full pull is complete and trustworthy (neither capped nor a
    /// suspicious mass drop).
    fn build_full_head_payload(
        &self,
        service: Service,
        liked: &[StreamTrack],
        capped: bool,
        pending_total: Option<u32>,
    ) -> String {
        if capped {
            return String::new();
        }
        let mut seen = HashSet::with_capacity(liked.len());
        let mut unique_ids = Vec::with_capacity(liked.len());
        for t in liked {
            if seen.insert(t.id.id.as_str()) {
                unique_ids.push(t.id.id.clone());
            }
        }
        let known_before = self.lib.remote_likes(service).unwrap_or_default();
        let gone_len = known_before
            .iter()
            .filter(|k| !seen.contains(k.remote.id.as_str()))
            .count();
        if is_suspicious_mass_drop(known_before.len(), unique_ids.len(), gone_len) {
            return String::new();
        }
        let known_len = unique_ids.len();
        let header_total = pending_total.filter(|&total| (total as usize) >= known_len);
        let top_prefix = unique_ids.into_iter().take(HEAD_PREFIX_MAX).collect();
        let meta = FullHeadMeta {
            header_total,
            known_len,
            top_prefix,
        };
        serde_json::to_string(&meta).unwrap_or_default()
    }

    /// Stores a pull's likes; a few new YouTube clips first ask for their
    /// songs (see [`super::clips`]).
    fn take_likes(&mut self, service: Service, liked: Vec<StreamTrack>, partial: bool) {
        let videos = if !self.background_enrichment() {
            Vec::new()
        } else {
            self.videos_to_convert(service, &liked)
        };
        if videos.is_empty() {
            self.apply_remote_likes(service, &liked, false, partial);
        } else {
            self.convert_then_apply(service, liked, videos, partial);
        }
    }

    /// A check failed. A rate limit tries again when the service's pause
    /// ends, then after 2× and 4× it (so the first likes after a login come
    /// within a minute or two even under 429s), then at the normal
    /// interval; anything else waits for the normal interval.
    fn likes_failed(&mut self, service: Service, e: &StreamError) {
        if !self.background_sync() {
            let l = self.streaming.likes.entry(service).or_default();
            l.pulling = false;
            l.limited = 0;
            l.next_at = None;
            return;
        }
        let pause = match e {
            StreamError::RateLimited { retry_after } => Some(retry_after.or_else(|| self.pause_left(service))),
            _ => None,
        };
        let schedule = self.streaming.schedule.clone();
        let l = self.streaming.likes.entry(service).or_default();
        l.pulling = false;
        let Some(pause) = pause else {
            l.limited = 0;
            return;
        };
        l.limited += 1;
        match schedule.rate_limit_retry(pause, l.limited) {
            Some(after) => {
                log::info!(
                    "{service}: checking likes again in {} s (rate limit {} of {})",
                    after.as_secs(),
                    l.limited,
                    super::schedule::RATE_LIMIT_RETRIES
                );
                l.next_at = Some(Instant::now() + after);
            }
            None => {
                log::info!("{service}: likes still rate limited: next check at the usual time");
                l.limited = 0;
            }
        }
    }

    /// Brings the service's liked list in (see the module docs). New likes
    /// wait in the wishlist on the first pull; with `import` (the API
    /// import of part B, which never touches the wishlist) they are likes
    /// alone. With `partial`, `liked` is only the news (nothing is gone).
    /// Returns how many likes are new here.
    pub(crate) fn apply_remote_likes(
        &mut self,
        service: Service,
        liked: &[StreamTrack],
        import: bool,
        partial: bool,
    ) -> usize {
        self.apply_remote_likes_with(service, liked, import, partial, &super::clips::Songs::new())
    }

    /// [`Self::apply_remote_likes`] storing each liked clip in `songs` as
    /// its song (see [`super::clips`]).
    pub(crate) fn apply_remote_likes_with(
        &mut self,
        service: Service,
        liked: &[StreamTrack],
        import: bool,
        partial: bool,
        songs: &super::clips::Songs,
    ) -> usize {
        let first = !self.lib.likes_pulled(service).unwrap_or(true);
        let known = self.lib.remote_likes(service).unwrap_or_default();
        let known_by_id: HashMap<&str, TrackId> = known
            .iter()
            .map(|k| (k.remote.id.as_str(), k.track_id))
            .collect();
        // Unliked here: no news while the service still lists them.
        let held = self.lib.remote_unlikes(service).unwrap_or_default();
        let now = nikgob_library::now_ms();
        let origin = if first {
            WishlistOrigin::Import
        } else {
            WishlistOrigin::Sync
        };
        // Deduplicate newest-first while preserving every known/held entry as
        // a chronological anchor for any unknown track appearing below it.
        // A like change sent from here a moment ago wins over a list that
        // does not show it yet (see `replace`): an id unliked here is no
        // news, an id liked here is not gone.
        let echo = &self.streaming.replace;
        let mut seen = HashSet::new();
        let mut items: Vec<RemoteLikeItem> = Vec::with_capacity(liked.len());
        let mut add_count = 0usize;
        let mut has_known_anchor = false;
        for t in liked {
            if !seen.insert(t.id.id.as_str()) {
                continue;
            }
            if let Some(&track_id) = known_by_id.get(t.id.id.as_str()) {
                has_known_anchor = true;
                items.push(RemoteLikeItem::Known(Some(track_id)));
            } else if held.contains_key(t.id.id.as_str()) || echo.echo(&t.id) == Some(false) {
                has_known_anchor = true;
                items.push(RemoteLikeItem::Known(None));
            } else {
                add_count += 1;
                items.push(RemoteLikeItem::Add(t.clone()));
            }
        }
        // Gone from the service: the like goes only if it came from there.
        let raw_gone: Vec<RemoteLike> = if partial {
            Vec::new()
        } else {
            let there: HashSet<&str> = liked.iter().map(|t| t.id.id.as_str()).collect();
            known
                .iter()
                .filter(|k| !there.contains(k.remote.id.as_str()) && echo.echo(&k.remote) != Some(true))
                .cloned()
                .collect()
        };
        // Guard against transient empty shelves or truncated pagination wiping
        // known likes (which would then re-import on the next pull at `now`):
        // require two consecutive matching observations before applying a mass drop.
        let guard_key = drop_guard_key(service);
        let (gone, treat_partial) =
            if !partial && !first && is_suspicious_mass_drop(known.len(), liked.len(), raw_gone.len()) {
                let sig = drop_signature(liked.len(), &raw_gone);
                let confirmed = self
                    .lib
                    .cache_get(&guard_key)
                    .ok()
                    .flatten()
                    .is_some_and(|(at, prev)| prev == sig && now.saturating_sub(at) <= DROP_GUARD_TTL_MS);
                if confirmed {
                    let _ = self.lib.cache_drop(&guard_key);
                    (raw_gone, false)
                } else {
                    log::warn!(
                        "{service}: suspicious liked list drop ({} known -> {} returned, {} missing); deferring unlikes until confirmed",
                        known.len(),
                        liked.len(),
                        raw_gone.len()
                    );
                    let _ = self.lib.cache_put(&guard_key, now, &sig);
                    (Vec::new(), true)
                }
            } else {
                if !partial && !first && self.lib.cache_get(&guard_key).ok().flatten().is_some() {
                    let _ = self.lib.cache_drop(&guard_key);
                }
                (raw_gone, partial)
            };
        // If a non-first pull has zero overlap with a substantial known list
        // and brings many unseen tracks at once (e.g. account switch or list
        // replacement), keep them historical rather than flooding the top.
        let zero_overlap_bulk = !first && known.len() >= 10 && !has_known_anchor && add_count >= 10;
        let historical = first || zero_overlap_bulk;
        if !treat_partial {
            self.settle_unlikes(service, liked, &held, now);
        }
        let (new, unliked) = if add_count == 0 && gone.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            self.log_err(
                activity_in(self.locale()).likes_err,
                self.lib.take_remote_likes_sync(&items, songs, &gone, now, historical),
            )
            .unwrap_or_default()
        };
        if !treat_partial {
            let _ = self.lib.sweep_overridden_remote_gone(service);
        }
        if !import {
            self.wish_for_likes(&new, origin);
        }
        for &t in &unliked {
            self.wish_drop_unstarted(t);
        }
        if first {
            let _ = self.lib.set_likes_pulled(service, now);
            // The first pull is an import the user did not ask for: say what
            // came and where it waits (an API import says it in its summary).
            if !import && !new.is_empty() {
                self.first_likes_toast(service, new.len());
            }
        }
        let changed = new.len() + unliked.len();
        log::info!(
            "{service}: {} liked{}, {changed} changes here",
            liked.len(),
            if partial { " (new ones)" } else { "" }
        );
        if changed > 0 {
            // The hearts of everything shown: the player and the queue, the
            // pages open, the home and the search results.
            self.publish_now_playing();
            self.after_like_change(crate::Held::Tracks(None), Vec::new());
            self.load_home();
            self.streaming.search.forget_links();
            self.rebuild_sections();
            let (artist, playlist) = {
                let s = self.state.read();
                (s.artist.as_ref().map(|a| a.card.id), s.playlist.as_ref().map(|p| p.card.id))
            };
            if let Some(id) = artist {
                self.load_artist(id);
            }
            if let Some(id) = playlist {
                self.load_playlist(id);
            }
            self.publish_wishlist();
            self.wish_tick();
        }
        new.len()
    }

    /// After a whole-list read: the unlikes no longer listed are forgotten
    /// (they went through); those still listed a while after they were sent
    /// go again, up to [`UNLIKE_TRIES`] times.
    fn settle_unlikes(
        &mut self,
        service: Service,
        liked: &[StreamTrack],
        held: &HashMap<String, nikgob_library::RemoteUnlike>,
        now: i64,
    ) {
        if held.is_empty() {
            return;
        }
        let there: HashSet<&str> = liked.iter().map(|t| t.id.id.as_str()).collect();
        let done: Vec<&str> = held.keys().map(String::as_str).filter(|id| !there.contains(id)).collect();
        if !done.is_empty() {
            log::debug!("{service}: {} unlikes went through", done.len());
            let _ = self.lib.drop_remote_unlikes(service, done);
        }
        let push = self.state.read().prefs.push_likes;
        let again_ms = UNLIKE_AGAIN.as_millis() as i64;
        for (id, u) in held.iter().filter(|(id, _)| there.contains(id.as_str())) {
            if u.tries >= UNLIKE_TRIES {
                log::debug!("{service}: {id} is still liked there after {} unlikes", u.tries);
                continue;
            }
            if !push || now - u.sent_at < again_ms {
                continue;
            }
            let remote = RemoteId::new(service, id.clone());
            log::info!("{service}: {id} is still liked there: unliking it again ({} of {UNLIKE_TRIES})", u.tries + 1);
            let _ = self.lib.put_remote_unlike(&remote, now, u.tries + 1);
            self.push_like_remote(remote, false);
        }
    }

    /// «Spotify: 312 лайков теперь в Любимых · ждут скачивания» with the way
    /// to «Хочу скачать».
    fn first_likes_toast(&mut self, service: Service, n: usize) {
        let loc = self.locale();
        let head = fmt_first_likes_in(loc, service.display_name(), n);
        if self.state.read().prefs.like_downloads {
            let text = format!("{head}{}", activity_in(loc).waiting_download);
            self.toast_open(
                nikgob_view::ToastKind::Success,
                text,
                common_in(loc).open,
                nikgob_view::Link::Route(nikgob_view::Route::Downloads(nikgob_view::DownloadsTab::Wishlist)),
            );
        } else {
            self.toast_ok(head, None);
        }
    }

    /// The ids of `track` a like / unlike goes to: one per service. An
    /// unlike goes to what the service likes (a liked clip that is a song
    /// here is unliked as the clip); a like to the id that plays (the
    /// song, not its clip), else the first known.
    fn like_targets(&self, track: TrackId, on: bool) -> Vec<RemoteId> {
        let mut remotes = self
            .lib
            .external_ids(nikgob_core::streaming::EntityKind::Track, *track.as_uuid())
            .unwrap_or_default();
        let liked_there = if on { Vec::new() } else { self.lib.remote_likes_of(track).unwrap_or_default() };
        let mut sources = self.lib.sources_of_track(track).unwrap_or_default();
        sources.retain(|s| s.available && s.trashed_at.is_none());
        sources.sort_by_key(|s| std::cmp::Reverse(s.quality_score));
        // Best first: liked there, then what plays, then the rest.
        remotes.sort_by_key(|r| {
            let liked = liked_there.iter().any(|l| l.remote == *r);
            let plays = sources.iter().position(|s| s.kind.service() == Some(r.service) && s.locator == r.id);
            (!liked, plays.unwrap_or(usize::MAX))
        });
        let mut out: Vec<RemoteId> = Vec::new();
        for r in remotes {
            let first = !out.iter().any(|o| o.service == r.service);
            // Every like there is taken back; else one id per service.
            if first || liked_there.iter().any(|l| l.remote == r) {
                out.push(r);
            }
        }
        out
    }

    /// Queues a like / unlike of a library track for its services (sent
    /// together a moment later, see the module docs).
    pub(crate) fn push_like(&mut self, track: TrackId, on: bool) {
        if on {
            // Liked again: the like checks may bring it in once more.
            for r in self
                .lib
                .external_ids(nikgob_core::streaming::EntityKind::Track, *track.as_uuid())
                .unwrap_or_default()
            {
                let _ = self.lib.drop_remote_unlikes(r.service, [r.id.as_str()]);
            }
        }
        if !self.state.read().prefs.push_likes {
            return;
        }
        let remotes = self.like_targets(track, on);
        let now = nikgob_library::now_ms();
        for remote in remotes {
            let Some(svc) = self.service(remote.service) else { continue };
            // A catalogue (Deezer) keeps no likes: they stay here.
            if svc.catalogue_only() || !svc.account().is_logged_in() {
                continue;
            }
            // Recorded now, so the next pull sees it as known, not as news.
            if on {
                let _ = self.lib.put_remote_like(&RemoteLike {
                    remote: remote.clone(),
                    track_id: track,
                    pulled: false,
                    seen_at: now,
                });
            } else {
                let _ = self.lib.delete_remote_like(&remote);
                // Until the service's list stops showing it, it is no news.
                let _ = self.lib.put_remote_unlike(&remote, now, 1);
            }
            self.queue_remote_like(remote, on);
        }
    }

    /// Queues `remote` → `on` for its service, unless that service keeps
    /// no likes or is not logged in; the flush follows a moment later.
    pub(crate) fn push_like_remote(&mut self, remote: RemoteId, on: bool) {
        let Some(svc) = self.service(remote.service) else { return };
        if svc.catalogue_only() || !svc.account().is_logged_in() {
            return;
        }
        self.queue_remote_like(remote, on);
    }

    fn queue_remote_like(&mut self, remote: RemoteId, on: bool) {
        let service = remote.service;
        if self.effective_offline() {
            self.streaming.like_queue.push_unarmed(remote, on);
            return;
        }
        if self.streaming.like_queue.push(remote, on) {
            let wait = self.streaming.schedule.like_wait();
            self.streaming.spawn(async move {
                tokio::time::sleep(wait).await;
                Msg::LikeFlush(service)
            });
        }
    }

    /// Sends what waits in the queue of `service`: one call per direction.
    pub(crate) fn flush_likes(&mut self, service: Service) {
        let queued = self.streaming.like_queue.take(service);
        if queued.is_empty() {
            return;
        }
        if self.effective_offline() {
            self.streaming.like_queue.put_back_unarmed(service, queued);
            return;
        }
        let Some(svc) = self.service(service) else {
            // Gone for a moment: they wait for it, not dropped (each is
            // already recorded here as sent).
            self.streaming.like_queue.put_back(service, queued);
            self.streaming.spawn(async move {
                tokio::time::sleep(LIKES_AGAIN).await;
                Msg::LikeFlush(service)
            });
            return;
        };
        for on in [true, false] {
            let remotes: Vec<RemoteId> = queued
                .iter()
                .filter(|(_, o)| *o == on)
                .map(|(r, _)| r.clone())
                .collect();
            if remotes.is_empty() {
                continue;
            }
            let ids: Vec<String> = remotes.iter().map(|r| r.id.clone()).collect();
            let svc = svc.clone();
            log::debug!("{service}: sending {} {}", ids.len(), if on { "likes" } else { "unlikes" });
            self.streaming.spawn(async move {
                let result = svc.set_liked_many(&ids, on).await;
                Msg::LikesPushed {
                    service,
                    remotes,
                    on,
                    result,
                }
            });
        }
    }

    pub(crate) fn likes_pushed(
        &mut self,
        service: Service,
        remotes: &[RemoteId],
        on: bool,
        r: Result<(), StreamError>,
    ) {
        if let Err(e) = r {
            if self.effective_offline() {
                log::debug!(
                    "{service}: deferring {} {} while offline: {e}",
                    remotes.len(),
                    if on { "likes" } else { "unlikes" }
                );
                let retry = remotes.iter().cloned().map(|r| (r, on)).collect();
                self.streaming.like_queue.put_back_unarmed(service, retry);
                return;
            }
            log::warn!("{service}: set_liked_many({on}, {}): {e}", remotes.len());
            if on {
                for remote in remotes {
                    let _ = self.lib.delete_remote_like(remote);
                }
            }
            let text = fmt_like_failed_in(self.locale(), on, service.display_name());
            self.toast_err(text, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::streaming::StreamTrack;

    fn t(id: &str) -> StreamTrack {
        StreamTrack::new(RemoteId::new(Service::Spotify, id), id)
    }

    fn known(ids: &[&str]) -> HashSet<String> {
        ids.iter().map(|s| (*s).to_owned()).collect()
    }

    fn head(ids: &[&str], total: u32) -> LikedHead {
        LikedHead {
            tracks: ids.iter().map(|i| t(i)).collect(),
            total: Some(total),
            complete: false,
        }
    }

    #[test]
    fn a_head_tells_same_new_or_read_everything() {
        let k = known(&["a", "b", "c", "d"]);
        assert_eq!(judge_head(&head(&["a", "b"], 4), &k), HeadVerdict::Same);
        let HeadVerdict::New(n) = judge_head(&head(&["x", "a", "b"], 5), &k) else { panic!() };
        assert_eq!(n.len(), 1);
        // An unlike: the count is short.
        assert_eq!(judge_head(&head(&["a", "b"], 3), &k), HeadVerdict::Full);
        // One like and one unlike: the count matches the known list, but
        // there is news: everything is read.
        assert_eq!(judge_head(&head(&["x", "a"], 4), &k), HeadVerdict::Full);
        // News below a known track (re-liked older song): everything.
        assert_eq!(judge_head(&head(&["a", "x", "b"], 5), &k), HeadVerdict::Full);
        // A whole page of news: more may follow.
        assert_eq!(judge_head(&head(&["x", "y"], 6), &k), HeadVerdict::Full);
    }

    #[test]
    fn judge_head_with_accounts_for_ghost_items_and_missing_totals() {
        let k = known(&["a", "b", "c", "d"]);
        // 2 unavailable/ghost items in YouTube LM header (header reports 6 for 4 playable).
        let ghost_meta = FullHeadMeta {
            header_total: Some(6),
            known_len: 4,
            top_prefix: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        };
        assert_eq!(judge_head_with(&head(&["a", "b"], 6), &k, Some(&ghost_meta)), HeadVerdict::Same);
        let HeadVerdict::New(n) = judge_head_with(&head(&["x", "a", "b"], 7), &k, Some(&ghost_meta)) else {
            panic!("expected New with ghost offset");
        };
        assert_eq!(n.len(), 1);
        // Real unlike on page 2 drops total from 6 -> 5 (or 6 -> 4): must still trigger Full.
        assert_eq!(judge_head_with(&head(&["a", "b"], 5), &k, Some(&ghost_meta)), HeadVerdict::Full);
        assert_eq!(judge_head_with(&head(&["a", "b"], 4), &k, Some(&ghost_meta)), HeadVerdict::Full);
        // One like + one unlike keeps total at 6 with 1 new track: must trigger Full.
        assert_eq!(judge_head_with(&head(&["x", "a"], 6), &k, Some(&ghost_meta)), HeadVerdict::Full);

        // Service omitting `head.total`: matches cached top prefix without full pagination,
        // and still catches page-1 unlikes.
        let no_total_meta = FullHeadMeta {
            header_total: None,
            known_len: 4,
            top_prefix: vec!["a".into(), "b".into(), "c".into(), "d".into()],
        };
        let head_no_total = |ids: &[&str]| LikedHead {
            tracks: ids.iter().map(|i| t(i)).collect(),
            total: None,
            complete: false,
        };
        assert_eq!(judge_head_with(&head_no_total(&["a", "b"]), &k, None), HeadVerdict::Full);
        assert_eq!(
            judge_head_with(&head_no_total(&["a", "b"]), &k, Some(&no_total_meta)),
            HeadVerdict::Same
        );
        let HeadVerdict::New(n) = judge_head_with(&head_no_total(&["x", "a", "b"]), &k, Some(&no_total_meta)) else {
            panic!("expected New when total is None and prefix matches");
        };
        assert_eq!(n.len(), 1);
        assert_eq!(
            judge_head_with(&head_no_total(&["a", "c"]), &k, Some(&no_total_meta)),
            HeadVerdict::Full,
            "missing item on page 1 must trigger Full"
        );
    }

    #[test]
    fn youtube_ghost_header_total_stops_repeated_full_pagination() {
        let (mut worker, _dir) = yt_worker();
        let list: Vec<StreamTrack> = (0..10)
            .map(|i| yt_track(&format!("yt-g-{i:02}"), &format!("Song {i:02}")))
            .collect();
        // Initial pull brings 10 playable tracks.
        worker.likes_pulled(Service::Youtube, Ok(list.clone()));
        assert_eq!(worker.lib.remote_likes(Service::Youtube).unwrap().len(), 10);

        // First head check reports 13 total (3 ghost/unavailable items) -> calibrates once via Full.
        worker.streaming.likes.entry(Service::Youtube).or_default().pulling = true;
        worker.likes_head(
            Service::Youtube,
            Ok(LikedHead {
                tracks: list[..4].to_vec(),
                total: Some(13),
                complete: false,
            }),
        );
        assert!(worker.streaming.likes[&Service::Youtube].pulling, "first mismatch triggers full pull");

        // Full pull returns the same 10 playable tracks and caches `header_total = 13`.
        worker.likes_pulled(Service::Youtube, Ok(list.clone()));
        assert!(!worker.streaming.likes[&Service::Youtube].pulling);

        // Next head check with the same ghost total (13) resolves as Same without triggering Full!
        worker.streaming.likes.entry(Service::Youtube).or_default().pulling = true;
        worker.likes_head(
            Service::Youtube,
            Ok(LikedHead {
                tracks: list[..4].to_vec(),
                total: Some(13),
                complete: false,
            }),
        );
        assert!(
            !worker.streaming.likes[&Service::Youtube].pulling,
            "cached ghost header_total must satisfy judge_head without full pagination"
        );
    }

    #[test]
    fn a_like_and_its_unlike_cancel_out() {
        let mut q = LikeQueue::default();
        let r = RemoteId::new(Service::Spotify, "a");
        assert!(q.push(r.clone(), true), "first in the queue: arm a flush");
        assert!(!q.push(RemoteId::new(Service::Spotify, "b"), true));
        assert!(!q.push(r.clone(), false), "cancelled");
        assert_eq!(q.take(Service::Spotify), vec![(RemoteId::new(Service::Spotify, "b"), true)]);
        assert!(q.push(r, true), "armed again after a flush");
    }

    /// Likes taken while their service was gone go back in front, and a
    /// like and its unlike still cancel out across the two.
    #[test]
    fn likes_put_back_wait_for_the_next_flush() {
        let mut q = LikeQueue::default();
        let (a, b, c) = (RemoteId::new(Service::Spotify, "a"), RemoteId::new(Service::Spotify, "b"), RemoteId::new(Service::Spotify, "c"));
        q.push(a.clone(), true);
        q.push(b.clone(), true);
        let taken = q.take(Service::Spotify);
        // Queued meanwhile: an unlike of «b», a like of «c».
        q.push(b, false);
        q.push(c.clone(), true);
        q.put_back(Service::Spotify, taken);
        assert!(!q.push(RemoteId::new(Service::Spotify, "d"), true), "a flush is armed already");
        assert_eq!(
            q.take(Service::Spotify),
            vec![(a, true), (c, true), (RemoteId::new(Service::Spotify, "d"), true)],
            "nothing dropped, «b» cancelled out"
        );
    }

    #[test]
    fn offline_likes_stay_unarmed_until_flushed_and_cancel_out() {
        let mut q = LikeQueue::default();
        let (a, b) = (RemoteId::new(Service::Youtube, "a"), RemoteId::new(Service::Youtube, "b"));
        q.push_unarmed(a.clone(), true);
        assert!(q.has_unarmed(Service::Youtube));
        q.push_unarmed(a.clone(), false);
        assert!(!q.has_unarmed(Service::Youtube), "cancelled while offline");
        q.push_unarmed(b.clone(), true);
        let taken = q.take(Service::Youtube);
        assert_eq!(taken, vec![(b.clone(), true)]);
        q.put_back_unarmed(Service::Youtube, taken);
        assert!(q.has_unarmed(Service::Youtube));
        // An online push arms the flush timer and carries the deferred entry too.
        assert!(q.push(a.clone(), true));
        assert!(!q.has_unarmed(Service::Youtube), "armed now");
        assert_eq!(q.take(Service::Youtube), vec![(b, true), (a, true)]);
    }

    fn yt_worker() -> (Worker, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let yt = std::sync::Arc::new(nikgob_core::streaming::FakeService::youtube());
        let (tx, _rx) = crossbeam_channel::unbounded();
        let prefs = nikgob_view::Prefs {
            like_downloads: false,
            ..nikgob_view::Prefs::default()
        };
        let worker = Worker::new(
            crate::RuntimeConfig {
                library: nikgob_library::Library::open_in_memory().unwrap(),
                streams: vec![yt as std::sync::Arc<dyn nikgob_core::streaming::StreamService>],
                library_dir: dir.path().to_path_buf(),
                prefs,
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(crate::NullPlayback),
            std::sync::Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default())),
            std::sync::Arc::new(|| {}),
            tx,
        );
        (worker, dir)
    }

    fn yt_track(id: &str, title: &str) -> StreamTrack {
        let mut s = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
        s.artists = vec![nikgob_core::streaming::ArtistRef::new(None, format!("Artist {id}"))];
        s.album = Some(nikgob_core::streaming::AlbumRef::new(None, format!("Album {id}")));
        s.duration_ms = Some(200_000);
        s
    }

    fn liked_ids(worker: &Worker) -> Vec<TrackId> {
        worker
            .lib
            .liked_tracks(0, 100)
            .unwrap()
            .into_iter()
            .map(|r| r.id)
            .collect()
    }

    #[test]
    fn initial_youtube_pull_keeps_newest_first_order_below_local_likes_and_is_idempotent() {
        let (mut worker, _dir) = yt_worker();
        let local_old = worker
            .lib
            .upsert_track(&nikgob_core::model::Track::new(
                "Local Old",
                nikgob_core::model::ArtistCredit::single("Local Band", None),
            ))
            .unwrap()
            .id;
        let local_recent = worker
            .lib
            .upsert_track(&nikgob_core::model::Track::new(
                "Local Recent",
                nikgob_core::model::ArtistCredit::single("Local Band", None),
            ))
            .unwrap()
            .id;
        worker.lib.like_at(local_old, 10_000_000).unwrap();
        worker.lib.like_at(local_recent, 10_010_000).unwrap();

        let yt1 = yt_track("yt-1", "Newest YT");
        let yt2 = yt_track("yt-2", "Middle YT");
        let yt3 = yt_track("yt-3", "Oldest YT");
        let list = vec![yt1.clone(), yt2.clone(), yt3.clone()];

        assert_eq!(worker.apply_remote_likes(Service::Youtube, &list, false, false), 3);
        let t1 = worker.lib.track_by_remote(&yt1.id).unwrap().unwrap();
        let t2 = worker.lib.track_by_remote(&yt2.id).unwrap().unwrap();
        let t3 = worker.lib.track_by_remote(&yt3.id).unwrap().unwrap();
        assert_eq!(
            liked_ids(&worker),
            vec![local_recent, local_old, t1, t2, t3],
            "initial YouTube pull must stay below local likes in newest-first order"
        );

        // Repeated full pulls must never change ordering or bump YouTube tracks.
        for _ in 0..3 {
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &list, false, false), 0);
            assert_eq!(liked_ids(&worker), vec![local_recent, local_old, t1, t2, t3]);
        }
    }

    #[test]
    fn youtube_reappeared_or_paginated_tracks_stay_below_while_new_top_like_lands_first() {
        let (mut worker, _dir) = yt_worker();
        let yt1 = yt_track("yt-1", "YT One");
        let yt2 = yt_track("yt-2", "YT Two");
        let yt3 = yt_track("yt-3", "YT Three");
        worker.apply_remote_likes(Service::Youtube, &[yt1.clone(), yt2.clone(), yt3.clone()], false, false);
        let t1 = worker.lib.track_by_remote(&yt1.id).unwrap().unwrap();
        let t2 = worker.lib.track_by_remote(&yt2.id).unwrap().unwrap();
        let t3 = worker.lib.track_by_remote(&yt3.id).unwrap().unwrap();

        // User likes a local song AFTER the YouTube pull -> sits at #1.
        let local_today = worker
            .lib
            .upsert_track(&nikgob_core::model::Track::new(
                "Local Today",
                nikgob_core::model::ArtistCredit::single("Today Band", None),
            ))
            .unwrap()
            .id;
        worker.lib.like(local_today).unwrap();
        assert_eq!(liked_ids(&worker), vec![local_today, t1, t2, t3]);

        // Later YouTube pull brings a reappeared old track between yt1 and yt2
        // AND a paginated older track below yt3: neither may jump above local_today!
        let yt_mid = yt_track("yt-1b", "YT Reappeared");
        let yt_tail = yt_track("yt-4", "YT Page 2");
        let shifted = vec![yt1.clone(), yt_mid.clone(), yt2.clone(), yt3.clone(), yt_tail.clone()];
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &shifted, false, false), 2);
        let t_mid = worker.lib.track_by_remote(&yt_mid.id).unwrap().unwrap();
        let t_tail = worker.lib.track_by_remote(&yt_tail.id).unwrap().unwrap();
        assert_eq!(
            liked_ids(&worker),
            vec![local_today, t1, t_mid, t2, t3, t_tail],
            "reappeared and backfilled YouTube likes must never jump above newer likes"
        );

        // Genuinely liking a brand-new song on YouTube Music puts ONLY that song at #1.
        let yt_fresh = yt_track("yt-fresh", "YT Fresh Like");
        let with_fresh = vec![
            yt_fresh.clone(),
            yt1,
            yt_mid,
            yt2,
            yt3,
            yt_tail,
        ];
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &with_fresh, false, false), 1);
        let t_fresh = worker.lib.track_by_remote(&yt_fresh.id).unwrap().unwrap();
        assert_eq!(
            liked_ids(&worker),
            vec![t_fresh, local_today, t1, t_mid, t2, t3, t_tail],
            "genuinely new YouTube like at index 0 must land at the top"
        );
    }

    #[test]
    fn empty_or_truncated_youtube_pull_never_wipes_or_bumps_likes() {
        assert!(!is_suspicious_mass_drop(4, 3, 1));
        assert!(!is_suspicious_mass_drop(4, 0, 4));
        assert!(is_suspicious_mass_drop(5, 0, 5));
        assert!(is_suspicious_mass_drop(25, 5, 20));
        assert!(!is_suspicious_mass_drop(20, 10, 10));

        let (mut worker, _dir) = yt_worker();
        let all_yt: Vec<StreamTrack> = (0..25)
            .map(|i| yt_track(&format!("yt-{i:02}"), &format!("YT Song {i:02}")))
            .collect();
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt, false, false), 25);

        let local_today = worker
            .lib
            .upsert_track(&nikgob_core::model::Track::new(
                "Local Top",
                nikgob_core::model::ArtistCredit::single("Local Act", None),
            ))
            .unwrap()
            .id;
        worker.lib.like(local_today).unwrap();
        let expected = liked_ids(&worker);
        assert_eq!(expected[0], local_today);

        // 1. Transient empty-shelf glitch: must NOT wipe the 25 likes.
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &[], false, false), 0);
        assert_eq!(liked_ids(&worker), expected);
        assert_eq!(worker.lib.remote_likes(Service::Youtube).unwrap().len(), 25);

        // 2. Truncated full pull returning only 5 of 25 likes: must NOT unlink the other 20.
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt[..5], false, false), 0);
        assert_eq!(liked_ids(&worker), expected);
        assert_eq!(worker.lib.remote_likes(Service::Youtube).unwrap().len(), 25);

        // 3. `likes_head` falsely marked complete while `total` reports more tracks:
        // must treat as partial and leave all 25 likes untouched.
        worker.likes_head(
            Service::Youtube,
            Ok(LikedHead {
                tracks: all_yt[..5].to_vec(),
                total: Some(25),
                complete: true,
            }),
        );
        assert_eq!(liked_ids(&worker), expected);

        // 4. Subsequent normal full pull: zero churn, `local_today` stays #1.
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt, false, false), 0);
        assert_eq!(liked_ids(&worker), expected);
    }

    #[test]
    fn distinct_equal_size_truncated_pulls_do_not_confirm_mass_drop() {
        let (mut worker, _dir) = yt_worker();
        let all_yt: Vec<StreamTrack> = (0..25)
            .map(|i| yt_track(&format!("yt-{i:02}"), &format!("YT Song {i:02}")))
            .collect();
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt, false, false), 25);

        let local_today = worker
            .lib
            .upsert_track(&nikgob_core::model::Track::new(
                "Local Top",
                nikgob_core::model::ArtistCredit::single("Local Act", None),
            ))
            .unwrap()
            .id;
        worker.lib.like(local_today).unwrap();
        let expected = liked_ids(&worker);

        // Two distinct truncated subsets of identical size (5 returned, 20 missing):
        // their missing ID sets differ, so the second pull must NOT confirm the first.
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt[..5], false, false), 0);
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt[5..10], false, false), 0);
        assert_eq!(liked_ids(&worker), expected);
        assert_eq!(worker.lib.remote_likes(Service::Youtube).unwrap().len(), 25);

        // Repeating the exact same drop set a second consecutive time confirms it.
        assert_eq!(worker.apply_remote_likes(Service::Youtube, &all_yt[5..10], false, false), 0);
        assert_eq!(worker.lib.remote_likes(Service::Youtube).unwrap().len(), 5);
        assert_eq!(liked_ids(&worker).len(), 6);
        assert_eq!(liked_ids(&worker)[0], local_today);
    }

    #[test]
    fn overridden_remote_gone_clears_after_remote_unlike_settles_and_allows_relike() {
        // 1. Pure `remote_unlike` settlement path (`gone` is empty when A disappears):
        // transient `gone` -> explicit local unlike + `push_like(false)` (`held`
        // recorded) -> full pull confirms A absent (`settle_unlikes` + sweep clears
        // `Overridden`) -> genuine remote re-like of A succeeds!
        {
            let (mut worker, _dir) = yt_worker();
            let yt_a = yt_track("yt-settle-a", "Settle A");
            let yt_other = yt_track("yt-settle-other", "Settle Other");
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                2
            );
            let tid = worker.lib.track_by_remote(&yt_a.id).unwrap().unwrap();
            let other_id = worker.lib.track_by_remote(&yt_other.id).unwrap().unwrap();

            // Transient omission removes A (`remote_gone` recorded, `remote_like(A)` gone).
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other.clone()], false, false), 0);
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Explicit local unlike + push_like(false) overrides `remote_gone` and records `held`.
            worker.lib.unlike(tid).unwrap();
            worker.push_like(tid, false);
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().contains_key("yt-settle-a"));
            assert!(worker.lib.remote_likes_of(tid).unwrap().is_empty());

            // While A is still listed on the service, `held` suppresses A and keeps `remote_gone`.
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().contains_key("yt-settle-a"));

            // Full pull confirms A is absent (`gone` is empty; `settle_unlikes` drops `held`
            // and `sweep_overridden_remote_gone` clears the stale `Overridden` marker).
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other.clone()], false, false), 0);
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().is_empty());
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Genuine re-like of A on YouTube Music now lands at the top!
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a, yt_other], false, false),
                1
            );
            assert!(worker.lib.is_liked(tid).unwrap());
            assert_eq!(liked_ids(&worker), vec![tid, other_id]);
        }

        // 2. While A is STILL held in `remote_unlike`, an alternate ID B for the
        // same track returning ahead of A MUST NOT resurrect; once both A and B
        // are confirmed absent, genuine re-like succeeds.
        {
            let (mut worker, _dir) = yt_worker();
            let mut yt_a = yt_track("yt-held-a", "Held Dual");
            yt_a.isrc = Some("USHLD2600001".into());
            let mut yt_b = yt_track("yt-held-b", "Held Dual");
            yt_b.artists = yt_a.artists.clone();
            yt_b.album = yt_a.album.clone();
            yt_b.isrc = yt_a.isrc.clone();
            let yt_other = yt_track("yt-held-other", "Held Other");

            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                2
            );
            let tid = worker.lib.track_by_remote(&yt_a.id).unwrap().unwrap();

            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other.clone()], false, false), 0);
            worker.lib.unlike(tid).unwrap();
            worker.push_like(tid, false);

            // Pull 1: A is still listed (`held` stays, `remote_gone` must stay intact).
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Pull 2: Alternate ID B appears ahead of held A in top-run -> must NOT resurrect!
            assert_eq!(
                worker.apply_remote_likes(
                    Service::Youtube,
                    &[yt_b.clone(), yt_a.clone(), yt_other.clone()],
                    false,
                    false
                ),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Pull 2b: B vanishes while A is STILL held -> `remote_gone` must stay intact!
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());
            // Pull 2c: B reappears while A is STILL held -> still must NOT resurrect!
            assert_eq!(
                worker.apply_remote_likes(
                    Service::Youtube,
                    &[yt_b, yt_a.clone(), yt_other.clone()],
                    false,
                    false
                ),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Pull 3: Full pull confirms both A and B absent -> clears `held` + `Overridden`.
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other.clone()], false, false), 0);
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().is_empty());
            assert!(worker.lib.remote_likes_of(tid).unwrap().is_empty());

            // Pull 4: Genuine re-like of A succeeds!
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a, yt_other], false, false),
                1
            );
            assert!(worker.lib.is_liked(tid).unwrap());
        }

        // 3. Cross-service settlement order: YT transient `gone` (`origin = youtube`)
        // -> explicit unlike queued on BOTH YT and Spotify -> YT confirms absence
        // first (releasing the `youtube` origin lock) -> Spotify confirms absence
        // second (dropping `remote_gone`) -> genuine re-like on Spotify succeeds
        // immediately without waiting for another YT pull.
        {
            let dir = tempfile::tempdir().unwrap();
            let yt = std::sync::Arc::new(nikgob_core::streaming::FakeService::youtube());
            let sp = std::sync::Arc::new(nikgob_core::streaming::FakeService::spotify());
            let (tx, _rx) = crossbeam_channel::unbounded();
            let prefs = nikgob_view::Prefs {
                like_downloads: false,
                ..nikgob_view::Prefs::default()
            };
            let mut worker = Worker::new(
                crate::RuntimeConfig {
                    library: nikgob_library::Library::open_in_memory().unwrap(),
                    streams: vec![
                        yt as std::sync::Arc<dyn nikgob_core::streaming::StreamService>,
                        sp as std::sync::Arc<dyn nikgob_core::streaming::StreamService>,
                    ],
                    library_dir: dir.path().to_path_buf(),
                    prefs,
                    prefs_path: None,
                    settings_path: None,
                    import: None,
                },
                Box::new(crate::NullPlayback),
                std::sync::Arc::new(parking_lot::RwLock::new(nikgob_view::ViewState::default())),
                std::sync::Arc::new(|| {}),
                tx,
            );

            let mut yt_a = yt_track("yt-xsettle-a", "Dual Settle");
            yt_a.isrc = Some("USXST2600001".into());
            let yt_other = yt_track("yt-xsettle-other", "YT Other");
            let mut sp_a = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-xsettle-a"), "Dual Settle");
            sp_a.artists = yt_a.artists.clone();
            sp_a.album = yt_a.album.clone();
            sp_a.duration_ms = yt_a.duration_ms;
            sp_a.isrc = yt_a.isrc.clone();
            let mut sp_b = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-xsettle-b"), "Dual Settle");
            sp_b.artists = yt_a.artists.clone();
            sp_b.album = yt_a.album.clone();
            sp_b.duration_ms = yt_a.duration_ms;
            sp_b.isrc = yt_a.isrc.clone();
            let mut sp_other = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-xsettle-other"), "SP Other");
            sp_other.artists = vec![nikgob_core::streaming::ArtistRef::new(None, "SP Band")];
            sp_other.album = Some(nikgob_core::streaming::AlbumRef::new(None, "SP Album"));
            sp_other.duration_ms = Some(190_000);

            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                2
            );
            let tid = worker.lib.track_by_remote(&yt_a.id).unwrap().unwrap();
            assert_eq!(worker.lib.upsert_stream_track(&sp_a).unwrap(), tid);
            assert_eq!(worker.apply_remote_likes(Service::Spotify, &[sp_other.clone()], false, false), 1);

            // YT transient `gone` records `remote_gone` with `origin = youtube`.
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other.clone()], false, false), 0);
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Explicit local unlike queues `unliked_here` for BOTH YouTube and Spotify.
            worker.lib.unlike(tid).unwrap();
            worker.push_like(tid, false);
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().contains_key("yt-xsettle-a"));
            assert!(worker.lib.remote_unlikes(Service::Spotify).unwrap().contains_key("sp-xsettle-a"));

            // Step A: YouTube confirms absence FIRST -> releases `youtube` origin lock
            // while keeping `remote_gone` alive because Spotify's unlike is still pending.
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other], false, false), 0);
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().is_empty());
            assert!(worker.lib.remote_unlikes(Service::Spotify).unwrap().contains_key("sp-xsettle-a"));

            // While Spotify still holds `sp-xsettle-a`, an alternate Spotify ID `sp_b`
            // returning ahead of it MUST NOT resurrect.
            assert_eq!(
                worker.apply_remote_likes(
                    Service::Spotify,
                    &[sp_b, sp_a.clone(), sp_other.clone()],
                    false,
                    false
                ),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());

            // Step B: Spotify confirms absence SECOND -> drops `remote_gone` immediately.
            assert_eq!(worker.apply_remote_likes(Service::Spotify, &[sp_other.clone()], false, false), 0);
            assert!(worker.lib.remote_unlikes(Service::Spotify).unwrap().is_empty());
            assert!(worker.lib.remote_likes_of(tid).unwrap().is_empty());

            // Step C: Genuine re-like on Spotify succeeds immediately (no extra YT pull)!
            assert_eq!(
                worker.apply_remote_likes(Service::Spotify, &[sp_a, sp_other], false, false),
                1
            );
            assert!(worker.lib.is_liked(tid).unwrap());
        }

        // 4. Reverse-order cross-service guard (`push_likes = false`): YT transient
        // `gone` (`origin = youtube`) -> explicit local unlike (no `unliked_here`)
        // -> Spotify returns B (`Overridden`, `remote_like(spotify, B, false)`)
        // -> Spotify removes B in `gone` -> `remote_gone` MUST stay alive because
        // `origin = youtube` has not confirmed absence yet -> YT returning A stays
        // unliked!
        {
            let dir = tempfile::tempdir().unwrap();
            let yt = std::sync::Arc::new(nikgob_core::streaming::FakeService::youtube());
            let sp = std::sync::Arc::new(nikgob_core::streaming::FakeService::spotify());
            let (tx, _rx) = crossbeam_channel::unbounded();
            let prefs = nikgob_view::Prefs {
                like_downloads: false,
                push_likes: false,
                ..nikgob_view::Prefs::default()
            };
            let mut view = nikgob_view::ViewState::default();
            view.prefs = prefs.clone();
            let mut worker = Worker::new(
                crate::RuntimeConfig {
                    library: nikgob_library::Library::open_in_memory().unwrap(),
                    streams: vec![
                        yt as std::sync::Arc<dyn nikgob_core::streaming::StreamService>,
                        sp as std::sync::Arc<dyn nikgob_core::streaming::StreamService>,
                    ],
                    library_dir: dir.path().to_path_buf(),
                    prefs,
                    prefs_path: None,
                    settings_path: None,
                    import: None,
                },
                Box::new(crate::NullPlayback),
                std::sync::Arc::new(parking_lot::RwLock::new(view)),
                std::sync::Arc::new(|| {}),
                tx,
            );

            let mut yt_a = yt_track("yt-rev-a", "Reverse Guard");
            yt_a.isrc = Some("USREV2600001".into());
            let yt_other = yt_track("yt-rev-other", "YT Rev Other");
            let mut sp_b = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-rev-b"), "Reverse Guard");
            sp_b.artists = yt_a.artists.clone();
            sp_b.album = yt_a.album.clone();
            sp_b.duration_ms = yt_a.duration_ms;
            sp_b.isrc = yt_a.isrc.clone();
            let mut sp_other = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-rev-other"), "SP Rev Other");
            sp_other.artists = vec![nikgob_core::streaming::ArtistRef::new(None, "SP Rev Band")];
            sp_other.album = Some(nikgob_core::streaming::AlbumRef::new(None, "SP Rev Album"));
            sp_other.duration_ms = Some(190_000);

            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a.clone(), yt_other.clone()], false, false),
                2
            );
            let tid = worker.lib.track_by_remote(&yt_a.id).unwrap().unwrap();
            assert_eq!(worker.apply_remote_likes(Service::Spotify, &[sp_other.clone()], false, false), 1);

            // YT transient `gone` (`origin = youtube`) -> explicit local unlike (`push_likes = false`).
            assert_eq!(worker.apply_remote_likes(Service::Youtube, &[yt_other.clone()], false, false), 0);
            worker.lib.unlike(tid).unwrap();
            worker.push_like(tid, false);
            assert!(worker.lib.remote_unlikes(Service::Youtube).unwrap().is_empty());

            // Spotify returns B (`Overridden` -> stays unliked, records `remote_like(spotify, B, false)`).
            assert_eq!(
                worker.apply_remote_likes(Service::Spotify, &[sp_b, sp_other.clone()], false, false),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());
            assert_eq!(worker.lib.remote_likes_of(tid).unwrap().len(), 1);

            // Spotify removes B in `gone` -> MUST NOT drop YouTube's `remote_gone`!
            assert_eq!(worker.apply_remote_likes(Service::Spotify, &[sp_other], false, false), 0);
            assert!(worker.lib.remote_likes_of(tid).unwrap().is_empty());

            // YouTube later returns A -> MUST STILL stay unliked (not resurrected)!
            assert_eq!(
                worker.apply_remote_likes(Service::Youtube, &[yt_a, yt_other], false, false),
                0
            );
            assert!(!worker.lib.is_liked(tid).unwrap());
        }
    }
}
