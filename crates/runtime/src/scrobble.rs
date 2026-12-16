//! Scrobbling to ListenBrainz and Last.fm (Now Playing + completed listens),
//! with an offline retry queue persisted in the library cache and Last.fm
//! desktop browser authentication.

use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nikgob_core::i18n::activity::{activity_in, fmt_lastfm_connected_in};
use nikgob_core::model::TrackId;
use nikgob_core::settings::{ApiActor, MetadataSettings, Settings};
use nikgob_metadata::{Http, LastFm, ListenBrainz, MetadataError, ScrobbleTrack};
use serde::{Deserialize, Serialize};

use crate::{Later, Worker};

/// Library cache key storing failed scrobbles awaiting retry.
const PENDING_KEY: &str = "scrobble.pending";
/// Maximum queued failed scrobbles kept on disk.
const MAX_PENDING: usize = 64;
/// Drop a pending service delivery after this many failed retry attempts on that service.
const MAX_ATTEMPTS: u8 = 12;
/// Minimum playback time before sending Now Playing (avoids rapid-skip spam).
const NOW_PLAYING_AFTER_MS: u64 = 3_000;
/// Minimum track duration required to scrobble (Last.fm & ListenBrainz standard: 30s).
const MIN_SCROBBLE_DUR_MS: u32 = 30_000;
/// Scrobble cap: 4 minutes (240 seconds) or 50% of duration, whichever is shorter.
const MAX_SCROBBLE_WAIT_MS: u64 = 240_000;
/// Fallback threshold when a track's duration is unknown.
const UNKNOWN_DUR_SCROBBLE_MS: u64 = 60_000;
/// Minimum interval between background retry sweeps.
const RETRY_INTERVAL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PendingItem {
    #[serde(default)]
    id: u64,
    track: ScrobbleTrack,
    listenbrainz: bool,
    lastfm: bool,
    #[serde(default)]
    lb_attempts: u8,
    #[serde(default)]
    lfm_attempts: u8,
}

#[derive(Clone, Debug)]
struct ActiveTrack {
    entry_id: u64,
    track: ScrobbleTrack,
    heard_ms: u64,
    last_tick: Instant,
    now_playing_sent: bool,
    scrobbled: bool,
    guest: bool,
}

#[derive(Default)]
pub(crate) struct Scrobbler {
    active: Option<ActiveTrack>,
    /// Last.fm unauthorized token awaiting browser confirmation.
    pending_lastfm_token: Option<String>,
    /// Last time we checked or attempted to flush queued offline scrobbles.
    last_retry: Option<Instant>,
    /// Avoid overlapping retry sweeps.
    retrying: bool,
    /// Cached knowledge that the persisted pending queue is empty, avoiding
    /// synchronous settings/SQLite polls every 5 seconds.
    pending_known_empty: bool,
    /// Prevents repeating permanent-auth-failure toasts until auth succeeds or changes.
    auth_warned_lb: bool,
    auth_warned_lfm: bool,
    /// Monotonic id allocator for offline pending items.
    next_pending_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScrobbleDelivery {
    None,
    SendNow,
    QueuePending,
}

fn plan_scrobble_poll(can_send: bool, want_np: bool, want_scrobble: bool) -> (bool, ScrobbleDelivery) {
    let send_np = can_send && want_np;
    let scrobble = if !want_scrobble {
        ScrobbleDelivery::None
    } else if can_send {
        ScrobbleDelivery::SendNow
    } else {
        ScrobbleDelivery::QueuePending
    };
    (send_np, scrobble)
}

/// Standard scrobble eligibility check (ListenBrainz & Last.fm rules):
/// - Track must be at least 30 seconds long (if duration is known)
/// - Listened for at least `min(duration / 2, 240s)` (or 60s if duration unknown)
/// - Never scrobble guest playback.
pub fn should_scrobble(duration_ms: Option<u32>, heard_ms: u64, guest: bool) -> bool {
    if guest {
        return false;
    }
    match duration_ms.filter(|&d| d > 0) {
        Some(dur) if dur < MIN_SCROBBLE_DUR_MS => false,
        Some(dur) => {
            let need = (u64::from(dur) / 2).min(MAX_SCROBBLE_WAIT_MS);
            heard_ms >= need
        }
        None => heard_ms >= UNKNOWN_DUR_SCROBBLE_MS,
    }
}

fn unix_now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Outcome of delivering a scrobble to a single service.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeliveryOutcome {
    /// Delivered cleanly.
    Sent,
    /// Transient failure (network, 5xx, 429): keep in retry queue up to [`MAX_ATTEMPTS`].
    Retryable,
    /// Permanent auth/client rejection (e.g. Last.fm 4/9/10/26, ListenBrainz 400/401/403):
    /// drop immediately instead of retrying silently.
    Permanent,
}

fn is_permanent_lastfm_error(err: &MetadataError) -> bool {
    match err {
        MetadataError::InvalidArgument(_) => true,
        _ => matches!(nikgob_metadata::lastfm::error_code(err), Some(4 | 9 | 10 | 26)),
    }
}

fn is_permanent_listenbrainz_error(err: &MetadataError) -> bool {
    nikgob_metadata::listenbrainz::is_permanent_error(err)
}

fn is_listenbrainz_auth_error(err: &MetadataError) -> bool {
    nikgob_metadata::listenbrainz::is_auth_error(err)
}

/// Snapshot of scrobble credentials read from `settings.toml` & `Prefs`.
#[derive(Clone, Default)]
struct ScrobbleCreds {
    contact: String,
    listenbrainz_token: Option<String>,
    lastfm_key: Option<String>,
    lastfm_secret: Option<String>,
    lastfm_session: Option<String>,
}

impl ScrobbleCreds {
    fn has_lb(&self) -> bool {
        self.listenbrainz_token.as_deref().is_some_and(|s| !s.is_empty())
    }

    fn has_lfm(&self) -> bool {
        self.lastfm_key.as_deref().is_some_and(|s| !s.is_empty())
            && self.lastfm_secret.as_deref().is_some_and(|s| !s.is_empty())
            && self.lastfm_session.as_deref().is_some_and(|s| !s.is_empty())
    }

    fn any(&self) -> bool {
        self.has_lb() || self.has_lfm()
    }
}

impl Worker {
    fn scrobble_http(&mut self, contact: &str) -> Option<Http> {
        self.metadata_http(contact)
    }

    fn scrobble_creds(&self) -> ScrobbleCreds {
        let (lb_on, lfm_on) = {
            let st = self.state.read();
            (st.prefs.scrobble_listenbrainz, st.prefs.scrobble_lastfm)
        };
        if !lb_on && !lfm_on {
            return ScrobbleCreds::default();
        }
        let meta: MetadataSettings = self
            .settings_path
            .as_deref()
            .and_then(|p| Settings::load(p).ok())
            .map(|s| s.metadata)
            .unwrap_or_default();
        let clean = |o: Option<String>| o.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
        ScrobbleCreds {
            contact: if meta.contact.trim().is_empty() {
                "music.nikgob".to_owned()
            } else {
                meta.contact
            },
            listenbrainz_token: lb_on.then(|| clean(meta.listenbrainz_token)).flatten(),
            lastfm_key: lfm_on.then(|| clean(meta.lastfm_key)).flatten(),
            lastfm_secret: lfm_on.then(|| clean(meta.lastfm_secret)).flatten(),
            lastfm_session: lfm_on.then(|| clean(meta.lastfm_session_key)).flatten(),
        }
    }

    fn scrobble_notify_permanent(&mut self, lb_auth_failed: bool, lfm_auth_failed: bool) {
        let s = activity_in(self.locale());
        if lb_auth_failed && !self.scrobble.auth_warned_lb {
            self.scrobble.auth_warned_lb = true;
            self.toast_err(s.listenbrainz_scrobble_auth_error, None);
        }
        if lfm_auth_failed && !self.scrobble.auth_warned_lfm {
            self.scrobble.auth_warned_lfm = true;
            self.toast_err(s.lastfm_scrobble_auth_error, None);
        }
    }

    /// Called when a new track starts playing.
    pub(crate) fn scrobble_track_started(&mut self, entry: crate::queue::Entry) {
        let Ok(Some(row)) = self.lib.get_track_row(entry.track) else {
            self.scrobble.active = None;
            return;
        };
        let artist = row.artist;
        let title = row.title;
        if artist.trim().is_empty() || title.trim().is_empty() {
            self.scrobble.active = None;
            return;
        }
        let album = row.album.filter(|a| !a.trim().is_empty());
        let guest = self.play_actor == Some(ApiActor::Guest);
        self.scrobble.active = Some(ActiveTrack {
            entry_id: entry.id,
            track: ScrobbleTrack {
                artist,
                title,
                album,
                duration_ms: row.duration_ms,
                started_unix_s: unix_now_s(),
            },
            heard_ms: 0,
            last_tick: Instant::now(),
            now_playing_sent: false,
            scrobbled: false,
            guest,
        });
    }

    /// Called when playback stops completely.
    pub(crate) fn scrobble_stopped(&mut self) {
        self.scrobble.active = None;
    }

    /// Updates the active track's duration once the playback engine learns it
    /// (for example, on streams whose initial metadata lacked a duration).
    pub(crate) fn scrobble_on_duration_known(&mut self, track: TrackId, duration_ms: u32) {
        if duration_ms == 0 {
            return;
        }
        if let Some(active) = self.scrobble.active.as_mut()
            && self.playing.is_some_and(|e| e.id == active.entry_id && e.track == track)
        {
            active.track.duration_ms = Some(duration_ms);
        }
    }

    /// Called on play/pause transitions and once every second in the worker loop.
    pub(crate) fn scrobble_poll(&mut self) {
        let playing = self.status == nikgob_view::Status::Playing;
        let now = Instant::now();
        let (want_np, want_scrobble) = {
            let Some(active) = self.scrobble.active.as_mut() else {
                return;
            };
            // Verify the playing entry still matches.
            if self.playing.map(|e| e.id) != Some(active.entry_id) {
                self.scrobble.active = None;
                return;
            }
            let elapsed_ms = now.saturating_duration_since(active.last_tick).as_millis() as u64;
            active.last_tick = now;
            if playing {
                // Clamp a single tick (e.g. after system sleep/wake) to 5 seconds.
                active.heard_ms = active.heard_ms.saturating_add(elapsed_ms.min(5_000));
            }
            if active.guest {
                return;
            }
            let np = playing && !active.now_playing_sent && active.heard_ms >= NOW_PLAYING_AFTER_MS;
            let scrobble = !active.scrobbled && should_scrobble(active.track.duration_ms, active.heard_ms, active.guest);
            (np, scrobble)
        };

        if !want_np && !want_scrobble {
            return;
        }
        let creds = self.scrobble_creds();
        if !creds.any() {
            return;
        }
        let (do_np, delivery) = plan_scrobble_poll(self.background_sync(), want_np, want_scrobble);
        let (send_np, send_scrobble) = {
            let Some(active) = self.scrobble.active.as_mut() else {
                return;
            };
            let np = do_np.then(|| {
                active.now_playing_sent = true;
                active.track.clone()
            });
            let scrobble = (delivery != ScrobbleDelivery::None).then(|| {
                active.scrobbled = true;
                active.track.clone()
            });
            (np, scrobble)
        };
        if let Some(track) = send_np {
            self.dispatch_now_playing(track, creds.clone());
        }
        if let Some(track) = send_scrobble {
            match delivery {
                ScrobbleDelivery::SendNow => self.dispatch_scrobble(track, creds),
                ScrobbleDelivery::QueuePending => {
                    // Offline, Data Saver, or buffering: persist the earned listen
                    // into the retry queue so `scrobble_retry_due` flushes it later.
                    self.push_pending_scrobble(PendingItem {
                        id: 0,
                        track,
                        listenbrainz: creds.has_lb(),
                        lastfm: creds.has_lfm(),
                        lb_attempts: 0,
                        lfm_attempts: 0,
                    });
                }
                ScrobbleDelivery::None => {}
            }
        }
    }

    /// Retries any failed scrobbles stored in the library cache.
    pub(crate) fn scrobble_retry_due(&mut self) {
        if !self.background_sync() {
            return;
        }
        if self.scrobble.retrying || self.scrobble.pending_known_empty {
            return;
        }
        if self.scrobble.last_retry.is_some_and(|t| t.elapsed() < RETRY_INTERVAL) {
            return;
        }
        let creds = self.scrobble_creds();
        if !creds.any() {
            self.scrobble.last_retry = Some(Instant::now());
            return;
        }
        let mut items = self.load_pending_scrobbles();
        if items.is_empty() {
            self.scrobble.pending_known_empty = true;
            self.scrobble.last_retry = Some(Instant::now());
            return;
        }
        if self.normalize_pending_ids(&mut items) {
            self.save_pending_scrobbles(&items);
        }
        let to_retry: Vec<PendingItem> = items
            .into_iter()
            .filter(|item| (item.listenbrainz && creds.has_lb()) || (item.lastfm && creds.has_lfm()))
            .collect();
        if to_retry.is_empty() {
            self.scrobble.last_retry = Some(Instant::now());
            return;
        }
        let Some(http) = self.scrobble_http(&creds.contact) else {
            self.scrobble.last_retry = Some(Instant::now());
            return;
        };
        self.scrobble.last_retry = Some(Instant::now());
        self.scrobble.retrying = true;
        let later = self.later_tx.clone();
        let state = self.state.clone();
        self.streaming.rt.spawn(nikgob_metadata::in_background(async move {
            let lb = creds.listenbrainz_token.as_deref().map(|t| ListenBrainz::new(http.clone()).with_token(Some(t)));
            let lfm = match (&creds.lastfm_key, &creds.lastfm_secret, &creds.lastfm_session) {
                (Some(k), Some(sec), Some(sk)) => LastFm::new(http, k).map(|c| c.with_auth(Some(sec), Some(sk))),
                _ => None,
            };
            let mut outcomes: HashMap<u64, Option<PendingItem>> = HashMap::with_capacity(to_retry.len());
            let mut lb_auth_failed = false;
            let mut lfm_auth_failed = false;
            let mut lb_succeeded = false;
            let mut lfm_succeeded = false;
            // Leave unsent entries on disk for the next retry interval.
            for item in to_retry.into_iter().take(8) {
                if !Self::sync_allowed(&state.read()) {
                    break;
                }
                let id = item.id;
                let lb_res = if item.listenbrainz && let Some(c) = &lb {
                    if lb_auth_failed {
                        Some(DeliveryOutcome::Permanent)
                    } else {
                        match c.submit_listen(&item.track).await {
                            Ok(()) => {
                                lb_succeeded = true;
                                Some(DeliveryOutcome::Sent)
                            }
                            Err(e) if is_permanent_listenbrainz_error(&e) => {
                                if is_listenbrainz_auth_error(&e) {
                                    lb_auth_failed = true;
                                }
                                log::warn!("scrobble retry listenbrainz permanent failure (dropping): {e}");
                                Some(DeliveryOutcome::Permanent)
                            }
                            Err(e) => {
                                log::debug!("scrobble retry listenbrainz failed: {e}");
                                Some(DeliveryOutcome::Retryable)
                            }
                        }
                    }
                } else {
                    None
                };
                let lfm_res = if item.lastfm && let Some(c) = &lfm {
                    if lfm_auth_failed {
                        Some(DeliveryOutcome::Permanent)
                    } else {
                        match c.scrobble(&item.track).await {
                            Ok(()) => {
                                lfm_succeeded = true;
                                Some(DeliveryOutcome::Sent)
                            }
                            Err(e) if is_permanent_lastfm_error(&e) => {
                                lfm_auth_failed = true;
                                log::warn!("scrobble retry last.fm permanent failure (dropping): {e}");
                                Some(DeliveryOutcome::Permanent)
                            }
                            Err(e) => {
                                log::debug!("scrobble retry last.fm failed: {e}");
                                Some(DeliveryOutcome::Retryable)
                            }
                        }
                    }
                } else {
                    None
                };
                outcomes.insert(id, apply_retry_result(item, lb_res, lfm_res));
                if [lb_res, lfm_res].contains(&Some(DeliveryOutcome::Retryable)) {
                    break;
                }
            }
            let _ = later.send(Later::new("scrobble retry", move |w| {
                w.scrobble.retrying = false;
                if lb_succeeded {
                    w.scrobble.auth_warned_lb = false;
                }
                if lfm_succeeded {
                    w.scrobble.auth_warned_lfm = false;
                }
                w.merge_retry_outcomes(outcomes);
                w.scrobble_notify_permanent(lb_auth_failed, lfm_auth_failed);
            }));
        }));
    }

    fn dispatch_now_playing(&mut self, track: ScrobbleTrack, creds: ScrobbleCreds) {
        let Some(http) = self.scrobble_http(&creds.contact) else {
            return;
        };
        self.streaming.rt.spawn(async move {
            if let Some(tok) = creds.listenbrainz_token.as_deref() {
                let lb = ListenBrainz::new(http.clone()).with_token(Some(tok));
                if let Err(e) = lb.submit_playing_now(&track).await {
                    log::debug!("listenbrainz playing_now failed: {e}");
                }
            }
            if let (Some(k), Some(sec), Some(sk)) = (&creds.lastfm_key, &creds.lastfm_secret, &creds.lastfm_session)
                && let Some(lfm) = LastFm::new(http, k).map(|c| c.with_auth(Some(sec), Some(sk)))
                && let Err(e) = lfm.update_now_playing(&track).await
            {
                log::debug!("last.fm updateNowPlaying failed: {e}");
            }
        });
    }

    fn dispatch_scrobble(&mut self, track: ScrobbleTrack, creds: ScrobbleCreds) {
        let Some(http) = self.scrobble_http(&creds.contact) else {
            return;
        };
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let mut lb_retry = false;
            let mut lfm_retry = false;
            let mut lb_auth_failed = false;
            let mut lfm_auth_failed = false;
            let mut lb_succeeded = false;
            let mut lfm_succeeded = false;
            if let Some(tok) = creds.listenbrainz_token.as_deref() {
                let lb = ListenBrainz::new(http.clone()).with_token(Some(tok));
                match lb.submit_listen(&track).await {
                    Ok(()) => lb_succeeded = true,
                    Err(e) if is_permanent_listenbrainz_error(&e) => {
                        if is_listenbrainz_auth_error(&e) {
                            lb_auth_failed = true;
                        }
                        log::warn!("listenbrainz scrobble rejected permanently: {e}");
                    }
                    Err(e) => {
                        log::warn!("listenbrainz scrobble failed (will retry): {e}");
                        lb_retry = true;
                    }
                }
            }
            if let (Some(k), Some(sec), Some(sk)) = (&creds.lastfm_key, &creds.lastfm_secret, &creds.lastfm_session)
                && let Some(lfm) = LastFm::new(http, k).map(|c| c.with_auth(Some(sec), Some(sk)))
            {
                match lfm.scrobble(&track).await {
                    Ok(()) => lfm_succeeded = true,
                    Err(e) if is_permanent_lastfm_error(&e) => {
                        lfm_auth_failed = true;
                        log::warn!("last.fm scrobble rejected permanently: {e}");
                    }
                    Err(e) => {
                        log::warn!("last.fm scrobble failed (will retry): {e}");
                        lfm_retry = true;
                    }
                }
            }
            if lb_retry || lfm_retry || lb_auth_failed || lfm_auth_failed || lb_succeeded || lfm_succeeded {
                let pending = (lb_retry || lfm_retry).then(|| PendingItem {
                    id: 0,
                    track,
                    listenbrainz: lb_retry,
                    lastfm: lfm_retry,
                    lb_attempts: u8::from(lb_retry),
                    lfm_attempts: u8::from(lfm_retry),
                });
                let _ = later.send(Later::new("scrobble queue", move |w| {
                    if lb_succeeded {
                        w.scrobble.auth_warned_lb = false;
                    }
                    if lfm_succeeded {
                        w.scrobble.auth_warned_lfm = false;
                    }
                    if let Some(item) = pending {
                        w.push_pending_scrobble(item);
                    }
                    w.scrobble_notify_permanent(lb_auth_failed, lfm_auth_failed);
                }));
            }
        });
    }

    fn alloc_pending_id(&mut self, existing: &[PendingItem]) -> u64 {
        let max_existing = existing.iter().map(|i| i.id).max().unwrap_or(0);
        self.scrobble.next_pending_id = self.scrobble.next_pending_id.max(max_existing).saturating_add(1);
        self.scrobble.next_pending_id
    }

    fn normalize_pending_ids(&mut self, items: &mut [PendingItem]) -> bool {
        let max_existing = items.iter().map(|i| i.id).max().unwrap_or(0);
        if max_existing > self.scrobble.next_pending_id {
            self.scrobble.next_pending_id = max_existing;
        }
        let mut changed = false;
        for item in items.iter_mut() {
            if item.id == 0 {
                self.scrobble.next_pending_id = self.scrobble.next_pending_id.saturating_add(1);
                item.id = self.scrobble.next_pending_id;
                changed = true;
            }
        }
        changed
    }

    fn load_pending_scrobbles(&self) -> Vec<PendingItem> {
        let Ok(Some((_, raw))) = self.lib.cache_get(PENDING_KEY) else {
            return Vec::new();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    fn save_pending_scrobbles(&self, items: &[PendingItem]) {
        if items.is_empty() {
            let _ = self.lib.cache_drop(PENDING_KEY);
            return;
        }
        if let Ok(json) = serde_json::to_string(items) {
            let _ = self.lib.cache_put(PENDING_KEY, unix_now_ms(), &json);
        }
    }

    fn push_pending_scrobble(&mut self, mut item: PendingItem) {
        self.scrobble.pending_known_empty = false;
        let mut items = self.load_pending_scrobbles();
        self.normalize_pending_ids(&mut items);
        if item.id == 0 {
            item.id = self.alloc_pending_id(&items);
        }
        items.push(item);
        if items.len() > MAX_PENDING {
            let excess = items.len() - MAX_PENDING;
            items.drain(0..excess);
        }
        self.save_pending_scrobbles(&items);
    }

    fn merge_retry_outcomes(&mut self, outcomes: HashMap<u64, Option<PendingItem>>) {
        let current = self.load_pending_scrobbles();
        let merged = merge_pending(current, outcomes, MAX_PENDING);
        self.scrobble.pending_known_empty = merged.is_empty();
        self.save_pending_scrobbles(&merged);
    }

    // ---- Last.fm desktop OAuth flow --------------------------------------

    /// Step 1: Fetches a Last.fm request token and opens the approval page in the browser.
    pub(crate) fn lastfm_auth_start(&mut self) {
        let loc = self.locale();
        let meta = self
            .settings_path
            .as_deref()
            .and_then(|p| Settings::load(p).ok())
            .map(|s| s.metadata)
            .unwrap_or_default();
        let key = meta.lastfm_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let secret = meta.lastfm_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let (Some(key), Some(secret)) = (key, secret) else {
            self.toast_err(activity_in(loc).lastfm_need_keys, None);
            return;
        };
        let contact = if meta.contact.trim().is_empty() { "music.nikgob".to_owned() } else { meta.contact };
        let Some(http) = self.scrobble_http(&contact) else {
            self.toast_err(activity_in(loc).lastfm_auth_start_failed, None);
            return;
        };
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let result = async {
                let lfm = LastFm::new(http, &key)
                    .ok_or_else(|| MetadataError::InvalidArgument("empty key".into()))?
                    .with_auth(Some(&secret), None);
                let token = lfm.get_token().await?;
                let url = lfm.auth_url(&token);
                Ok::<(String, String), MetadataError>((token, url))
            }
            .await;
            let _ = later.send(Later::new("lastfm auth start", move |w| match result {
                Ok((token, url)) => {
                    w.scrobble.pending_lastfm_token = Some(token);
                    w.publish(|s| s.prefs.lastfm_auth_pending = true);
                    open_browser_url(&url);
                    w.toast_info(activity_in(w.locale()).lastfm_approve_browser, None);
                }
                Err(e) => {
                    log::warn!("last.fm auth.getToken failed: {e}");
                    w.toast_err(activity_in(w.locale()).lastfm_auth_start_failed, None);
                }
            }));
        });
    }

    /// Step 2: Exchanges the browser-approved token for a permanent session key.
    pub(crate) fn lastfm_auth_finish(&mut self) {
        let loc = self.locale();
        let Some(token) = self.scrobble.pending_lastfm_token.clone() else {
            self.toast_err(activity_in(loc).lastfm_start_first, None);
            return;
        };
        let meta = self
            .settings_path
            .as_deref()
            .and_then(|p| Settings::load(p).ok())
            .map(|s| s.metadata)
            .unwrap_or_default();
        let key = meta.lastfm_key.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let secret = meta.lastfm_secret.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
        let (Some(key), Some(secret)) = (key, secret) else {
            self.scrobble.pending_lastfm_token = None;
            self.publish(|s| s.prefs.lastfm_auth_pending = false);
            self.toast_err(activity_in(loc).lastfm_need_keys, None);
            return;
        };
        let contact = if meta.contact.trim().is_empty() { "music.nikgob".to_owned() } else { meta.contact };
        let Some(http) = self.scrobble_http(&contact) else {
            self.toast_err(activity_in(loc).lastfm_auth_not_confirmed, None);
            return;
        };
        let later = self.later_tx.clone();
        self.streaming.rt.spawn(async move {
            let result = async {
                let lfm = LastFm::new(http, &key)
                    .ok_or_else(|| MetadataError::InvalidArgument("empty key".into()))?
                    .with_auth(Some(&secret), None);
                lfm.get_session(&token).await
            }
            .await;
            let _ = later.send(Later::new("lastfm auth finish", move |w| match result {
                Ok((session_key, username)) => {
                    if w.set_lastfm_session_key(&session_key) {
                        w.scrobble.pending_lastfm_token = None;
                        w.scrobble.auth_warned_lfm = false;
                        w.publish(|s| {
                            s.prefs.lastfm_session_configured = true;
                            s.prefs.lastfm_auth_pending = false;
                            s.prefs.scrobble_lastfm = true;
                        });
                        w.save_prefs();
                        w.toast_ok(fmt_lastfm_connected_in(w.locale(), &username), None);
                    }
                }
                Err(e) => {
                    log::warn!("last.fm auth.getSession failed: {e}");
                    w.toast_err(activity_in(w.locale()).lastfm_auth_not_confirmed, None);
                }
            }));
        });
    }

    /// Disconnects the saved Last.fm scrobbling session.
    pub(crate) fn lastfm_logout(&mut self) {
        self.scrobble.pending_lastfm_token = None;
        self.scrobble.auth_warned_lfm = false;
        let _ = self.set_lastfm_session_key("");
        self.publish(|s| {
            s.prefs.lastfm_session_configured = false;
            s.prefs.lastfm_auth_pending = false;
            s.prefs.scrobble_lastfm = false;
        });
        self.save_prefs();
        self.toast_info(activity_in(self.locale()).lastfm_logged_out, None);
    }
}

/// Validates that `url` is a clean `https://` URL safe to hand directly to the
/// OS browser launcher (no non-HTTPS schemes, whitespace, or control chars).
fn is_safe_browser_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
        && host.contains('.')
        && !url.chars().any(|c| c.is_control() || c.is_whitespace())
}

pub(crate) fn open_browser_url(url: &str) {
    if cfg!(test) || !is_safe_browser_url(url) {
        return;
    }
    // Never invoke `cmd /C start` on Windows: cmd interprets `&` (e.g. `&token=`)
    // as a command separator, truncating OAuth URLs and enabling injection.
    let mut cmd = if cfg!(windows) {
        let mut c = std::process::Command::new("explorer");
        c.arg(url);
        c
    } else if cfg!(target_os = "macos") {
        let mut c = std::process::Command::new("open");
        c.arg(url);
        c
    } else {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(url);
        c
    };
    if let Ok(child) = cmd.spawn() {
        #[cfg(unix)]
        let _ = std::thread::Builder::new().name("url-opener".into()).spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
        #[cfg(not(unix))]
        drop(child);
    }
}

/// Applies per-service retry outcomes to one pending item.
/// `None` = service disabled (untouched).
fn apply_retry_result(
    mut item: PendingItem,
    lb_res: Option<DeliveryOutcome>,
    lfm_res: Option<DeliveryOutcome>,
) -> Option<PendingItem> {
    match lb_res {
        Some(DeliveryOutcome::Sent | DeliveryOutcome::Permanent) => item.listenbrainz = false,
        Some(DeliveryOutcome::Retryable) => {
            item.lb_attempts = item.lb_attempts.saturating_add(1);
            if item.lb_attempts >= MAX_ATTEMPTS {
                item.listenbrainz = false;
            }
        }
        None => {}
    }
    match lfm_res {
        Some(DeliveryOutcome::Sent | DeliveryOutcome::Permanent) => item.lastfm = false,
        Some(DeliveryOutcome::Retryable) => {
            item.lfm_attempts = item.lfm_attempts.saturating_add(1);
            if item.lfm_attempts >= MAX_ATTEMPTS {
                item.lastfm = false;
            }
        }
        None => {}
    }
    (item.listenbrainz || item.lastfm).then_some(item)
}

/// Merges retry outcomes into the live on-disk queue by stable item id so items
/// pushed while the retry was in flight (or belonging to a disabled service) are never lost.
fn merge_pending(
    current: Vec<PendingItem>,
    mut outcomes: HashMap<u64, Option<PendingItem>>,
    cap: usize,
) -> Vec<PendingItem> {
    let mut merged: Vec<PendingItem> = Vec::with_capacity(current.len());
    for item in current {
        match outcomes.remove(&item.id) {
            Some(Some(updated)) => merged.push(updated),
            Some(None) => {}
            None => merged.push(item),
        }
    }
    if merged.len() > cap {
        let excess = merged.len() - cap;
        merged.drain(0..excess);
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_track(title: &str) -> ScrobbleTrack {
        ScrobbleTrack {
            artist: "Кино".into(),
            title: title.into(),
            album: None,
            duration_ms: Some(180_000),
            started_unix_s: 1_700_000_000,
        }
    }

    #[test]
    fn scrobble_threshold_rules() {
        // Tracks shorter than 30s never scrobble.
        assert!(!should_scrobble(Some(25_000), 25_000, false));
        // Standard 3-minute track: needs 90s (50%).
        assert!(!should_scrobble(Some(180_000), 89_000, false));
        assert!(should_scrobble(Some(180_000), 90_000, false));
        // Long 12-minute track: capped at 4 minutes (240s).
        assert!(!should_scrobble(Some(720_000), 239_000, false));
        assert!(should_scrobble(Some(720_000), 240_000, false));
        // Unknown duration: 60s threshold.
        assert!(!should_scrobble(None, 59_000, false));
        assert!(should_scrobble(None, 60_000, false));
        // Guest playback is never scrobbled.
        assert!(!should_scrobble(Some(180_000), 180_000, true));
    }

    #[test]
    fn merge_pending_preserves_items_appended_during_inflight_retry() {
        let old_done = PendingItem {
            id: 1,
            track: sample_track("Old Done"),
            listenbrainz: true,
            lastfm: false,
            lb_attempts: 1,
            lfm_attempts: 0,
        };
        let old_fail = PendingItem {
            id: 2,
            track: sample_track("Old Fail"),
            listenbrainz: true,
            lastfm: false,
            lb_attempts: 1,
            lfm_attempts: 0,
        };
        let arrived_during_retry = PendingItem {
            id: 3,
            track: sample_track("Arrived Mid-Retry"),
            listenbrainz: false,
            lastfm: true,
            lb_attempts: 0,
            lfm_attempts: 1,
        };
        let mut outcomes = HashMap::new();
        outcomes.insert(1, apply_retry_result(old_done.clone(), Some(DeliveryOutcome::Sent), None));
        outcomes.insert(2, apply_retry_result(old_fail.clone(), Some(DeliveryOutcome::Retryable), None));

        let merged = merge_pending(vec![old_done, old_fail, arrived_during_retry.clone()], outcomes, MAX_PENDING);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].id, 2);
        assert_eq!(merged[0].lb_attempts, 2);
        assert_eq!(merged[1], arrived_during_retry);
    }

    #[test]
    fn disabled_service_does_not_burn_attempts_or_drop_queued_scrobbles() {
        let mut item = PendingItem {
            id: 10,
            track: sample_track("Both Services"),
            listenbrainz: true,
            lastfm: true,
            lb_attempts: 1,
            lfm_attempts: 1,
        };
        // Simulate 20 sweeps where ListenBrainz keeps failing while Last.fm is temporarily disabled (`None`).
        for _ in 0..20 {
            let lb_attempt = item.listenbrainz.then_some(DeliveryOutcome::Retryable);
            item = apply_retry_result(item, lb_attempt, None).unwrap();
        }
        // ListenBrainz exhausted and dropped, while Last.fm stayed intact at 1 attempt!
        assert!(!item.listenbrainz);
        assert!(item.lastfm);
        assert_eq!(item.lfm_attempts, 1);
    }

    #[test]
    fn permanent_error_drops_service_immediately_without_12_retries() {
        let item = PendingItem {
            id: 42,
            track: sample_track("Auth Rejected"),
            listenbrainz: true,
            lastfm: true,
            lb_attempts: 1,
            lfm_attempts: 1,
        };
        let after = apply_retry_result(item, Some(DeliveryOutcome::Permanent), Some(DeliveryOutcome::Retryable)).unwrap();
        assert!(!after.listenbrainz);
        assert!(after.lastfm);
        assert_eq!(after.lfm_attempts, 2);

        let dropped = apply_retry_result(after, None, Some(DeliveryOutcome::Permanent));
        assert!(dropped.is_none());

        for code in [4, 9, 10, 26] {
            let err = MetadataError::Service(format!("Last.fm error {code}: bad auth"));
            assert!(is_permanent_lastfm_error(&err), "code {code} must be permanent");
        }
        assert!(!is_permanent_lastfm_error(&MetadataError::Service("Last.fm error 16: temporary".into())));
        assert!(!is_permanent_lastfm_error(&MetadataError::Status { status: 502, body: String::new() }));
        assert!(is_permanent_listenbrainz_error(&MetadataError::Status { status: 401, body: String::new() }));
        assert!(is_permanent_listenbrainz_error(&MetadataError::Status { status: 400, body: String::new() }));
        assert!(!is_permanent_listenbrainz_error(&MetadataError::Status { status: 503, body: String::new() }));
    }

    #[test]
    fn browser_url_validation_requires_clean_https() {
        assert!(is_safe_browser_url("https://www.last.fm/api/auth/?api_key=abc&token=def"));
        assert!(!is_safe_browser_url("http://www.last.fm/api/auth/?api_key=abc"));
        assert!(!is_safe_browser_url("file:///C:/Windows/calc.exe"));
        assert!(!is_safe_browser_url("https://www.last.fm/api/auth/?api_key=a\ncalc"));
        assert!(!is_safe_browser_url("https://www.last.fm/api/auth/ bad"));
    }

    #[test]
    fn offline_and_data_saver_queue_earned_scrobbles_instead_of_dropping() {
        assert_eq!(plan_scrobble_poll(true, true, false), (true, ScrobbleDelivery::None));
        assert_eq!(plan_scrobble_poll(true, true, true), (true, ScrobbleDelivery::SendNow));
        // Offline / Data Saver / buffering: skip now-playing, queue earned scrobble!
        assert_eq!(plan_scrobble_poll(false, true, false), (false, ScrobbleDelivery::None));
        assert_eq!(plan_scrobble_poll(false, true, true), (false, ScrobbleDelivery::QueuePending));
        assert_eq!(plan_scrobble_poll(false, false, true), (false, ScrobbleDelivery::QueuePending));

        let mut vs = nikgob_view::ViewState::default();
        vs.prefs.offline_mode = true;
        assert!(!Worker::sync_allowed(&vs));

        let mut vs_ds = nikgob_view::ViewState::default();
        vs_ds.prefs.low_bandwidth = true;
        assert!(!Worker::sync_allowed(&vs_ds));
    }
}
