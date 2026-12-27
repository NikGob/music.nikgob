//! Runtime integration for «Плавно ко сну» (Sleep Ramp).

use std::collections::HashMap;
use std::sync::Arc;

use nikgob_core::i18n::activity::{fmt_sleep_ramp_started_in, fmt_sleep_ramp_tracks_in};
use nikgob_core::model::{EventContext, TrackId};
use nikgob_view as v;

use crate::{Later, Worker};

impl Worker {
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
