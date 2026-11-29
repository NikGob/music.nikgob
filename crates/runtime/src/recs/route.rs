//! Runtime integration for «Звуковой маршрут» (Sonic Route A → B) and
//! «Плавно ко сну» (Sleep Ramp).

use std::collections::HashMap;
use std::sync::Arc;

use nikgob_core::i18n::activity::{
    activity_in, fmt_sleep_ramp_started_in, fmt_sleep_ramp_tracks_in, fmt_sonic_route_ready_in,
};
use nikgob_core::model::{EventContext, EventOrigin, TrackId};
use nikgob_view as v;

use crate::{Later, Worker};

enum SonicRoutePlan {
    /// Selected track(s) are not yet in the recommendations catalog or lack sound analysis.
    NotAnalyzed,
    /// Valid route built; `direct_only` is true when no intermediate tracks could bridge A → B.
    Tracks { tracks: Vec<TrackId>, direct_only: bool },
}

impl Worker {
    /// Builds a geodesic audio bridge from `start` to `end` off the worker
    /// loop using the active recommendation snapshot, then starts playing it.
    pub(crate) fn start_sonic_route(&mut self, start: TrackId, end: TrackId, length: u8) {
        let len = usize::from(length).clamp(nikgob_recs::MIN_ROUTE_LEN, nikgob_recs::MAX_ROUTE_LEN);
        let intent = self.bump_play_intent();
        let snap = self.recs.snap.clone();
        let local_only = self.state.read().prefs.mixes_downloaded_only;
        let lib = self.lib.clone();
        let later = self.later_tx.clone();

        let from_title = lib
            .get_track(start)
            .ok()
            .flatten()
            .map(|t| t.title)
            .unwrap_or_default();
        let to_title = lib
            .get_track(end)
            .ok()
            .flatten()
            .map(|t| t.title)
            .unwrap_or_default();

        let spawned = std::thread::Builder::new()
            .name("nikgob-route".into())
            .spawn(move || {
                let plan = match snap {
                    Some(s) => {
                        let recs = s.recs().local_only(local_only);
                        let start_ok = recs.catalog.position(start).is_some() && recs.index.get(start).is_some();
                        let end_ok = recs.catalog.position(end).is_some() && recs.index.get(end).is_some();
                        if !start_ok || !end_ok {
                            SonicRoutePlan::NotAnalyzed
                        } else {
                            let tracks = nikgob_recs::sonic_route(&recs, start, end, len);
                            let direct_only = start != end && tracks.len() <= 2;
                            SonicRoutePlan::Tracks { tracks, direct_only }
                        }
                    }
                    None => SonicRoutePlan::NotAnalyzed,
                };
                let _ = later.send(Later::new("sonic route", move |w| {
                    if w.play_intent_gen != intent {
                        return;
                    }
                    let loc = w.locale();
                    let (tracks, direct_only) = match plan {
                        SonicRoutePlan::NotAnalyzed => {
                            w.toast_info(activity_in(loc).sonic_route_not_analyzed, None);
                            return;
                        }
                        SonicRoutePlan::Tracks { tracks, direct_only } => {
                            if tracks.is_empty() {
                                return;
                            }
                            (tracks, direct_only)
                        }
                    };
                    let count = tracks.len();
                    let origin = v::QueueOrigin::SonicRoute {
                        from: from_title,
                        to: to_title,
                    };
                    // If track A is already actively playing, keep it going seamlessly and replace the upcoming tail.
                    let seamless_start = w.playing.is_some_and(|e| e.track == start)
                        && w.queue.current().is_some_and(|e| e.track == start)
                        && matches!(w.status, v::Status::Playing | v::Status::Buffering);
                    if seamless_start {
                        w.stop_radio();
                        let upcoming_ids: Vec<u64> = w.queue.upcoming().iter().map(|e| e.id).collect();
                        for eid in upcoming_ids {
                            w.queue.remove(eid);
                        }
                        if tracks.len() > 1 {
                            w.queue.enqueue(&tracks[1..]);
                        }
                        w.queue.set_origin(origin);
                        w.preload_next();
                        w.publish_player();
                    } else {
                        w.user_switch(EventOrigin::Manual);
                        w.stop_radio();
                        w.queue.new_list(v::ListShuffle::InOrder, None);
                        w.queue.set_ordered(&tracks, 0, origin);
                        w.play_context = EventContext::HomeSection;
                        w.play_context_id = None;
                        if let Some(e) = w.queue.current() {
                            w.start(e);
                        }
                    }
                    if direct_only {
                        w.toast_info(activity_in(loc).sonic_route_direct_only, None);
                    } else {
                        w.toast_ok(fmt_sonic_route_ready_in(loc, count), None);
                    }
                }));
            });
        if let Err(e) = spawned {
            log::warn!("sonic route: could not start worker thread: {e}");
        }
    }

    /// Builds an energy-descending track sequence («Плавно ко сну») covering
    /// `minutes` minutes and places it smoothly after the currently playing
    /// track (or starts playing it if stopped).
    pub(crate) fn start_sleep_ramp(&mut self, minutes: u16) {
        let duration_ms = u64::from(minutes.max(5)) * 60_000;
        let current = self.queue.current().map(|e| e.track);
        let expected_current = self.queue.current().map(|e| e.id);
        let was_active = matches!(self.status, v::Status::Playing | v::Status::Buffering);
        let local_only = self.state.read().prefs.mixes_downloaded_only;
        let ramp_gen = self.sleep.ramp_gen;
        let snap: Option<Arc<super::Snapshot>> = self.recs.snap.clone();
        let lib = self.lib.clone();
        let later = self.later_tx.clone();
        let expected_gen = self.queue.generation();
        let loc = self.locale();

        let Some(snap) = snap else {
            // Snapshot not built yet: timer still runs with standard fade-out.
            self.toast_ok(fmt_sleep_ramp_started_in(loc, minutes), None);
            return;
        };

        let spawned = std::thread::Builder::new()
            .name("nikgob-sleep-ramp".into())
            .spawn(move || {
                let ids: Vec<TrackId> = (0..snap.catalog.len()).map(|i| snap.catalog.tracks()[i].id).collect();
                let durations: HashMap<TrackId, u64> = lib
                    .get_track_rows(&ids)
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|(id, row)| row.duration_ms.map(|ms| (id, u64::from(ms))))
                    .collect();
                let recs = snap.recs().local_only(local_only);
                let ramp = nikgob_recs::sleep_ramp(&recs, current, duration_ms, |id| durations.get(&id).copied());
                let _ = later.send(Later::new("sleep ramp", move |w| {
                    if w.sleep.ramp_gen != ramp_gen || !w.sleep_is_ramp() || ramp.is_empty() {
                        return;
                    }
                    // Abort if playback was stopped or the queue/track changed while computing.
                    if w.queue.generation() != expected_gen {
                        return;
                    }
                    if was_active && w.status == v::Status::Stopped {
                        return;
                    }
                    if expected_current.is_some() && w.queue.current().map(|e| e.id) != expected_current {
                        return;
                    }
                    w.stop_radio();
                    if w.queue.current().is_some() {
                        // Keep the currently playing song uninterrupted; replace upcoming queue with the ramp.
                        let upcoming_ids: Vec<u64> = w.queue.upcoming().iter().map(|e| e.id).collect();
                        for eid in upcoming_ids {
                            w.queue.remove(eid);
                        }
                        w.queue.enqueue(&ramp);
                        w.queue.set_origin(v::QueueOrigin::SleepRamp);
                        w.preload_next();
                        w.publish_player();
                    } else {
                        w.queue.new_list(v::ListShuffle::InOrder, None);
                        w.queue.set_ordered(&ramp, 0, v::QueueOrigin::SleepRamp);
                        w.play_context = EventContext::HomeSection;
                        w.play_context_id = None;
                        if let Some(e) = w.queue.current() {
                            w.start(e);
                        }
                    }
                    w.toast_ok(fmt_sleep_ramp_tracks_in(w.locale(), minutes, ramp.len()), None);
                }));
            });
        if let Err(e) = spawned {
            log::warn!("sleep ramp: could not start worker thread: {e}");
        }
    }
}
