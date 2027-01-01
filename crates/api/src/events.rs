//! `GET /v1/events`: Server-Sent Events. The state at once, then whenever
//! it changes (a song, a pause, the volume, the duck, a seek) and never
//! for the clock alone: a client moves the position by `at_ms` and `rate`.
//! Bursts are folded into one event, at most ten a second; `id` is the
//! state's revision; `: keepalive` every 15 s of silence.
//!
//! Each client's stream makes its next event only when the connection has
//! taken the last one, from the state as it is then: nothing piles up for
//! a slow client. A stream ends when its token is revoked or removed (the
//! revoke wakes every stream).
//!
//! `?zone=1` (a paired device driving this one) sends `event: zone`
//! instead: the zone's player with its queue, by the same rules.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use axum::Extension;
use axum::extract::{RawQuery, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use tokio::sync::watch;

use nikgob_view::ZoneState;

use crate::auth::Caller;
use crate::error::{ApiError, query_value};
use crate::state::PlayerState;
use crate::{Closing, Shared};

/// At most this many external HTTP event streams at once.
pub const MAX_CLIENTS: usize = 16;
/// At most this many concurrent event streams per external API token.
pub const MAX_CLIENTS_PER_TOKEN: usize = 4;
/// Separate cap for in-process paired mesh/connect streams so external HTTP
/// clients can never starve device-to-device control streams.
pub const MAX_PAIRED_CLIENTS: usize = 32;
/// At most one event per this.
pub const MIN_GAP: Duration = Duration::from_millis(100);
/// A position this far (ms) from where the last event's clock puts it is
/// a seek.
pub const JUMP_MS: f64 = 1500.0;

/// Tells what is news to a client: anything but the clock, or a position
/// that jumped.
#[derive(Default)]
pub struct Coalescer {
    key: Option<String>,
    anchor: Option<(i64, i64, f32)>,
}

impl Coalescer {
    /// Whether `s` is to be sent; if so it becomes what the client knows.
    pub fn news(&mut self, s: &PlayerState) -> bool {
        self.news_of(s.change_key(), s.position_ms, s.at_ms, s.rate)
    }

    /// [`Self::news`] of a zone's state.
    pub fn zone_news(&mut self, s: &ZoneState) -> bool {
        self.news_of(s.change_key(), i64::try_from(s.position_ms).unwrap_or(i64::MAX), s.server_time_ms, s.rate)
    }

    fn news_of(&mut self, key: String, position_ms: i64, at_ms: i64, rate: f32) -> bool {
        let jumped = match self.anchor {
            Some((pos, at, rate)) => {
                let expected = pos as f64 + (at_ms - at) as f64 * f64::from(rate);
                (position_ms as f64 - expected).abs() > JUMP_MS
            }
            None => true,
        };
        let news = jumped || self.key.as_deref() != Some(key.as_str());
        if news {
            self.key = Some(key);
            self.anchor = Some((position_ms, at_ms, rate));
        }
        news
    }
}

/// Counts a client while its stream lives.
struct Client {
    sh: Arc<Shared>,
    /// `None` for in-process paired streams; `Some(token_id)` for external HTTP tokens.
    external_token: Option<String>,
}

impl Drop for Client {
    fn drop(&mut self) {
        match &self.external_token {
            Some(token_id) => {
                let mut map = self.sh.sse_external.lock();
                if let Some(count) = map.get_mut(token_id) {
                    *count = count.saturating_sub(1);
                    if *count == 0 {
                        map.remove(token_id);
                    }
                }
            }
            None => {
                self.sh.sse_paired_clients.fetch_sub(1, Ordering::AcqRel);
            }
        }
    }
}

fn try_acquire_sse(sh: &Arc<Shared>, token_id: &str, paired: bool) -> Option<Client> {
    if paired {
        if sh.sse_paired_clients.fetch_add(1, Ordering::AcqRel) >= MAX_PAIRED_CLIENTS {
            sh.sse_paired_clients.fetch_sub(1, Ordering::AcqRel);
            return None;
        }
        return Some(Client { sh: sh.clone(), external_token: None });
    }
    let mut map = sh.sse_external.lock();
    let total: usize = map.values().sum();
    let per_token = map.get(token_id).copied().unwrap_or(0);
    if total >= MAX_CLIENTS || per_token >= MAX_CLIENTS_PER_TOKEN {
        return None;
    }
    *map.entry(token_id.to_owned()).or_insert(0) += 1;
    Some(Client { sh: sh.clone(), external_token: Some(token_id.to_owned()) })
}

struct Feed {
    client: Client,
    /// The token the stream was opened with.
    token: String,
    /// True only for in-process paired mesh/connect callers (`Extension<Paired>`).
    paired: bool,
    changes: watch::Receiver<u64>,
    closing: watch::Receiver<bool>,
    known: Coalescer,
    first: bool,
    sent_at: Option<tokio::time::Instant>,
    /// `event: zone` (`?zone=1`) instead of `event: state`.
    zone: bool,
    /// Scrub owner-only markers (such as `liked`) for Guest callers.
    guest: bool,
}

async fn closed(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|c| *c).await;
}

/// The next event of a client: the first state at once, then the next
/// change that is news.
async fn next_event(mut f: Feed) -> Option<(Result<Event, Infallible>, Feed)> {
    loop {
        if !f.first {
            tokio::select! {
                r = f.changes.changed() => {
                    if r.is_err() {
                        return None;
                    }
                }
                () = closed(&mut f.closing) => return None,
            }
            if let Some(at) = f.sent_at {
                let due = at + MIN_GAP;
                if tokio::time::Instant::now() < due {
                    tokio::time::sleep_until(due).await;
                }
            }
            // What changed meanwhile is in the state read now.
            f.changes.borrow_and_update();
        }
        if !f.paired && !f.client.sh.token_works(&f.token) {
            return None;
        }
        let (name, data, revision) = if f.zone {
            let (state, revision) = {
                let st = f.client.sh.rt.state();
                (ZoneState::of(&st, nikgob_library::now_ms()), st.revision)
            };
            let send = f.known.zone_news(&state) || f.first;
            ("zone", send.then(|| serde_json::to_string(&state).unwrap_or_default()), revision)
        } else {
            let (state, revision) = {
                let st = f.client.sh.rt.state();
                let mut s = PlayerState::of(&st, nikgob_library::now_ms());
                if f.guest {
                    s = s.for_actor(nikgob_view::ApiActor::Guest);
                }
                (s, st.revision)
            };
            let send = f.known.news(&state) || f.first;
            ("state", send.then(|| serde_json::to_string(&state).unwrap_or_default()), revision)
        };
        if let Some(data) = data {
            f.first = false;
            f.sent_at = Some(tokio::time::Instant::now());
            let ev = Event::default().event(name).id(revision.to_string()).data(data);
            return Some((Ok(ev), f));
        }
    }
}

#[utoipa::path(
    get,
    path = "/v1/events",
    tag = "player",
    responses(
        (status = 200, description = "text/event-stream: `event: state` with the same JSON as GET /v1/state"),
        (status = 429, body = crate::error::ErrorBody),
    ),
    security(("bearer" = []), ("token" = []))
)]
pub async fn events(
    State(sh): State<Arc<Shared>>,
    Extension(closing): Extension<Closing>,
    Extension(caller): Extension<Caller>,
    paired: Option<Extension<crate::Paired>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let zone = query_value(raw.as_deref(), "zone").is_some_and(|v| v == "1" || v == "true");
    let guest = caller.actor == nikgob_view::ApiActor::Guest;
    if zone && guest {
        return ApiError::of(axum::http::StatusCode::FORBIDDEN, "forbidden", "Zone stream is not available in guest mode").into_response();
    }
    let is_paired = paired.is_some();
    let Some(client) = try_acquire_sse(&sh, &caller.token_id, is_paired) else {
        return ApiError::rate_limited().into_response();
    };
    let feed = Feed {
        token: caller.token_id,
        paired: is_paired,
        changes: sh.wake.subscribe(),
        client,
        closing: closing.0,
        known: Coalescer::default(),
        first: true,
        sent_at: None,
        zone,
        guest,
    };
    let stream = futures_util::stream::unfold(feed, next_event);
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("keepalive")).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{OutputRef, PlayStatus, RepeatMode};

    fn state(status: PlayStatus, pos: i64, at: i64, volume: f32) -> PlayerState {
        PlayerState {
            status,
            track: None,
            next: None,
            position_ms: pos,
            at_ms: at,
            server_time_ms: at,
            rate: if status == PlayStatus::Playing { 1.0 } else { 0.0 },
            volume,
            muted: false,
            shuffle: false,
            repeat: RepeatMode::Off,
            output: OutputRef { id: "local:default".into(), name: "Default".into() },
            duck: None,
        }
    }

    /// The first state is news; the clock moving on is not; a pause, the
    /// volume and a seek are.
    #[test]
    fn only_changes_are_news() {
        let mut c = Coalescer::default();
        assert!(c.news(&state(PlayStatus::Playing, 1_000, 10_000, 0.5)));
        assert!(!c.news(&state(PlayStatus::Playing, 2_000, 11_000, 0.5)), "the clock alone");
        assert!(!c.news(&state(PlayStatus::Playing, 6_100, 15_000, 0.5)), "a little drift");
        assert!(c.news(&state(PlayStatus::Playing, 6_000, 15_000, 0.6)), "the volume");
        assert!(c.news(&state(PlayStatus::Playing, 60_000, 15_100, 0.6)), "a seek");
        assert!(c.news(&state(PlayStatus::Paused, 60_100, 15_200, 0.6)), "a pause");
        assert!(!c.news(&state(PlayStatus::Paused, 60_100, 25_000, 0.6)), "paused, time passing");
        assert!(c.news(&state(PlayStatus::Paused, 0, 25_100, 0.6)), "a seek while paused");
    }

    /// A zone's state is news by the same rules; its queue changing is.
    #[test]
    fn a_zones_changes_are_news() {
        let zone = |pos: u64, at: i64, next: usize| ZoneState {
            status: nikgob_view::ZoneStatus::Playing,
            position_ms: pos,
            server_time_ms: at,
            rate: 1.0,
            next: (0..next)
                .map(|i| nikgob_view::ZoneEntry {
                    entry: i as u64,
                    track: nikgob_view::ZoneTrack {
                        id: nikgob_core::model::TrackId::new(),
                        title: "T".into(),
                        artist: "A".into(),
                        album: None,
                        duration_ms: None,
                        liked: false,
                    },
                })
                .collect(),
            ..ZoneState::default()
        };
        let mut c = Coalescer::default();
        let first = zone(1_000, 10_000, 1);
        assert!(c.zone_news(&first));
        let mut later = first.clone();
        later.position_ms = 3_000;
        later.server_time_ms = 12_000;
        assert!(!c.zone_news(&later), "the clock alone");
        later.position_ms = 90_000;
        assert!(c.zone_news(&later), "a seek");
        let mut more = later.clone();
        more.next.extend(zone(0, 0, 1).next);
        assert!(c.zone_news(&more), "the queue");
    }

    #[test]
    fn sse_slots_enforce_per_token_cap_and_isolate_paired_streams() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let rt = nikgob_runtime::Runtime::start(
            nikgob_runtime::RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: tmp.path().to_path_buf(),
                prefs: nikgob_view::Prefs::default(),
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(nikgob_runtime::NullPlayback),
            Arc::new(|| {}),
        );
        let sh = Arc::new(Shared::new(crate::ApiContext {
            runtime: rt.handle(),
            library: lib,
            wake: crate::Wake::new(),
            media_roots: Vec::new(),
        }));

        // A single external token hits the per-token cap at MAX_CLIENTS_PER_TOKEN + 1.
        let mut tok1 = Vec::new();
        for _ in 0..MAX_CLIENTS_PER_TOKEN {
            tok1.push(try_acquire_sse(&sh, "tok_1", false).expect("within per-token cap"));
        }
        assert!(try_acquire_sse(&sh, "tok_1", false).is_none(), "5th stream on same token must be rejected");

        // Other external tokens can fill the remaining global external slots.
        let mut others = Vec::new();
        for t in 2..=4 {
            for _ in 0..MAX_CLIENTS_PER_TOKEN {
                others.push(try_acquire_sse(&sh, &format!("tok_{t}"), false).expect("within global cap"));
            }
        }
        assert!(try_acquire_sse(&sh, "tok_5", false).is_none(), "global external cap reached");

        // Even with external SSE completely saturated, paired mesh/connect streams still succeed.
        let paired_stream = try_acquire_sse(&sh, "mesh:pi", true);
        assert!(paired_stream.is_some(), "paired stream must not be starved by external HTTP tokens");

        // Dropping a client frees its slot and cleans up empty map entries.
        drop(tok1.pop());
        assert!(try_acquire_sse(&sh, "tok_1", false).is_some());
        drop(tok1);
        drop(others);
        drop(paired_stream);
        assert!(sh.sse_external.lock().is_empty());
        assert_eq!(sh.sse_paired_clients.load(Ordering::Acquire), 0);
        drop(rt);
    }
}
