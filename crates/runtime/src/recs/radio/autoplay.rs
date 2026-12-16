use super::*;

/// Autoplay state suspended while repeat (`All` or `One`) is active, keyed by
/// the queue generation it belonged to so turning repeat back off at the end of
/// the same queue restores the removed picks without re-querying the picker.
pub(super) struct SuspendedAutoplay {
    pub(super) queue_gen: u64,
    pub(super) run: Option<RadioRun>,
    pub(super) radio_tracks: Vec<(TrackId, Option<nikgob_core::i18n::PerLocale<String>>)>,
    pub(super) world_tracks: Vec<TrackId>,
}


impl Worker {
    /// playing: the next albums of the world it continues, or its radio's
    /// picks.
    pub(crate) fn autoplay_owns(&self, entry: u64) -> bool {
        let generation = self.queue.generation();
        (self.autoplay_gen == Some(generation) && self.autoplay_entries.contains(&entry))
            || self.recs.radio.run.as_ref().is_some_and(|r| r.autoplay && r.queue_gen == Some(generation) && r.added.contains(&entry))
    }

    /// Marks a queue entry as already visited/played so tail repicks never


    /// The world's next album that autoplay added, as `session.json` keeps it.
    pub(crate) fn autoplay_save(&self) -> Vec<(usize, TrackId)> {
        if self.autoplay_gen != Some(self.queue.generation()) {
            return Vec::new();
        }
        places_of(&queue_order(&self.queue), &self.autoplay_entries)
    }

    /// The world's next album that autoplay added, of the restored queue.
    pub(crate) fn autoplay_restore(&mut self, places: &[(usize, TrackId)]) {
        self.autoplay_entries = entries_at(&queue_order(&self.queue), places);
        self.autoplay_gen = Some(self.queue.generation());
        self.recs.radio.suspended_autoplay = None;
    }

    /// Where the queue entry `entry` plays and what plays it, when the

    /// «Автовоспроизведение»: the last track of a queue that is no radio
    /// plays (repeat off), so a radio of it continues the queue.
    pub(super) fn autoplay_start(&mut self) {
        if !self.state.read().prefs.autoplay || self.queue.repeat != v::Repeat::Off || !self.queue.upcoming().is_empty() {
            return;
        }
        self.recs.radio.suspended_autoplay = None;
        let Some(e) = self.playing else { return };
        let generation = self.queue.generation();
        if self.recs.radio.autoplay_dry == Some(generation) {
            return;
        }
        // After an album its world goes on first, album by album.
        let local_only = self.radio_local_only();
        let continue_world = self.state.read().prefs.autoplay_continue_world;
        if continue_world && self.play_context == EventContext::Album {
            let queued: HashSet<TrackId> = self.queue.tracks().into_iter().collect();
            let next = crate::home_v2::world_next(&self.lib, e.track, &queued, local_only);
            if !next.is_empty() {
                log::info!("autoplay: the world goes on with {} tracks of its next album", next.len());
                let shuffled = self.shuffle_radio();
                let added = self.queue.enqueue_path(&next, shuffled);
                if self.autoplay_gen != Some(generation) {
                    self.autoplay_entries.clear();
                    self.autoplay_gen = Some(generation);
                }
                self.autoplay_entries.extend(added.iter().map(|e| e.id));
                self.preload_next();
                self.publish_player();
                return;
            }
        }
        let title = self.lib.get_track(e.track).ok().flatten().map_or_else(String::new, |t| t.title);
        // It keeps to the profile the session is pure in (the album's,
        // after its world), or to none after a mixed queue.
        let mut state = Engine::new(RadioSeed::Track(e.track)).continuing();
        // A stream the catalog lacks (played from its album's page) is
        // known by its artists, sound and title.
        if let Some(facts) = self.seed_facts(e.track) {
            state = state.with_seed_facts(facts);
        }
        // Nothing the queue had comes back.
        state.mark_served(self.queue.tracks().into_iter().map(Item::Track));
        let r = &mut self.recs.radio;
        r.seq += 1;
        r.run = Some(RadioRun {
            id: r.seq,
            state,
            title: v::RadioTitle::Autoplay(title.clone()),
            ctx: EventContext::Radio,
            seed: fastrand::u64(..),
            queue_gen: Some(generation),
            streams: HashMap::new(),
            pool: HashMap::new(),
            extending: false,
            want: false,
            marks: Vec::new(),
            pending_new: Vec::new(),
            resume: false,
            vibe_skip: None,
            autoplay: true,
            added: HashSet::new(),
            visited: HashSet::new(),
            heard: Vec::new(),
            asked: HashSet::new(),
            queued: (0, 0),
            via: HashMap::new(),
            seeds: HashMap::new(),
            redo: None,
            stale: false,
            forgotten: Vec::new(),
            heard_later: Vec::new(),
            slots: Vec::new(),
            wave_dry: None,
            refill: None,
            mix_naming: None,
        });
        log::info!("autoplay: the queue goes on with a radio of «{title}»");
        if !self.radio_local_only() {
            self.radio_fetch_new();
        }
        self.radio_extend();
    }

    /// What a track the snapshot's catalog lacks is to a radio of it: its
    /// library artists, its sound if analysed, the language its title
    /// shows. None for a track of the catalog.
    pub(super) fn seed_facts(&self, track: TrackId) -> Option<nikgob_recs::SeedFacts> {
        self.seed_facts_in(&*self.snapshot()?, track)
    }

    pub(super) fn seed_facts_in(&self, snap: &super::super::Snapshot, track: TrackId) -> Option<nikgob_recs::SeedFacts> {
        if snap.catalog.get(track).is_some() {
            return None;
        }
        let t = self.lib.get_track(track).ok().flatten()?;
        let mut artists: Vec<ArtistId> = t.artist_credit.artist_ids().collect();
        for a in &t.artist_credit.0 {
            if let Some(id) = snap.artist_keys.get(&artist_key(&a.name)).copied()
                && !artists.contains(&id)
            {
                artists.push(id);
            }
        }
        // The index of the sound may not have it yet: the library has.
        let vector = self.analysis.index().read().get(track).copied().or_else(|| {
            let a = self.lib.get_analysis(track).ok().flatten()?;
            (a.analyzed_with == nikgob_recs::ANALYZED_WITH).then(|| <[f32; nikgob_recs::DIM]>::try_from(a.bliss_vector.as_slice()).ok()).flatten()
        });
        let lane = nikgob_recs::songtype::title_language(&t.title).map(|l| match l {
            nikgob_recs::Lang::Russian => nikgob_recs::SongLane::Russian,
            nikgob_recs::Lang::Japanese => nikgob_recs::SongLane::Japanese,
            nikgob_recs::Lang::English | nikgob_recs::Lang::Spanish | nikgob_recs::Lang::French | nikgob_recs::Lang::German => {
                nikgob_recs::SongLane::Western
            }
            _ => nikgob_recs::SongLane::Unknown,
        });
        Some(nikgob_recs::SeedFacts { artists, vector, lane })
    }

    /// What the radio must not bring back as new music: the tracks of the
    /// queue, of the session, and what started within «Не повторять
    /// сыгранное».
    pub(super) fn played_lately(&self) -> HashSet<TrackId> {
        let hours = i64::from(self.state.read().prefs.radio_no_repeat_hours);
        let since = nikgob_library::now_ms() - hours * 3_600_000;
        let mut out: HashSet<TrackId> = self.queue.tracks().into_iter().collect();
        out.extend(self.recs.session.tracks().map(|p| p.track));
        for e in self.lib.recent_events(500).unwrap_or_default() {
            if e.ts >= since && e.event_type == nikgob_core::model::EventType::Start {
                out.insert(e.track_id);
            }
        }
        out
    }

    /// «Автовоспроизведение» was switched off: its radio stops picking (what
    /// it queued stays).
    pub(crate) fn autoplay_off(&mut self) {
        self.recs.radio.suspended_autoplay = None;
        if self.recs.radio.run.as_ref().is_some_and(|r| r.autoplay) {
            log::info!("autoplay switched off: its radio ends");
            self.recs.radio.run = None;
            self.session_saved.mark_dirty();
            self.publish_player();
        }
    }

    /// Drops any repeat-suspended autoplay stash (e.g. on queue clear).
    pub(crate) fn autoplay_clear_suspended(&mut self) {
        self.recs.radio.suspended_autoplay = None;
    }

    /// Suspends active autoplay when repeat (`All` or `One`) is enabled so only
    /// the user's album/playlist loops, and restores the stashed picks when
    /// repeat turns back off while still at the end of the same queue.
    /// Leaves `prefs.autoplay` and explicit user-started radios untouched.
    pub(crate) fn autoplay_on_repeat_changed(&mut self) {
        let generation = self.queue.generation();
        if self.recs.radio.suspended_autoplay.as_ref().is_some_and(|s| s.queue_gen != generation) {
            self.recs.radio.suspended_autoplay = None;
        }
        if self.queue.repeat != v::Repeat::Off {
            let has_autoplay_run = self
                .recs
                .radio
                .run
                .as_ref()
                .is_some_and(|r| r.autoplay && r.queue_gen == Some(generation));
            let has_world_entries = self.autoplay_gen == Some(generation) && !self.autoplay_entries.is_empty();
            if !has_autoplay_run && !has_world_entries {
                return;
            }

            let current_is_autoplay = self.queue.current().is_some_and(|e| self.autoplay_owns(e.id));

            let mut removed_ids: Vec<u64> = Vec::new();
            let mut radio_tracks: Vec<(TrackId, Option<nikgob_core::i18n::PerLocale<String>>)> = Vec::new();
            let mut world_tracks: Vec<TrackId> = Vec::new();

            if !current_is_autoplay {
                for e in self.queue.history() {
                    if self.autoplay_owns(e.id) {
                        removed_ids.push(e.id);
                    }
                }
            }
            for e in self.queue.upcoming() {
                if self.autoplay_owns(e.id) {
                    removed_ids.push(e.id);
                    if self.autoplay_gen == Some(generation) && self.autoplay_entries.contains(&e.id) {
                        world_tracks.push(e.track);
                    } else {
                        radio_tracks.push((e.track, self.recs.why.get(&e.id).cloned()));
                    }
                }
            }

            if !removed_ids.is_empty() {
                self.sleep_replacing(&removed_ids);
                for &id in &removed_ids {
                    self.queue.remove(id);
                    self.recs.why.remove(&id);
                }
            }

            let mut run = if has_autoplay_run { self.recs.radio.run.take() } else { None };
            if let Some(r) = run.as_mut() {
                if self.recs.radio.paused_pick == Some(r.id) {
                    self.recs.radio.paused_pick = None;
                }
                if self.recs.radio.paused_dry.is_some_and(|(id, _)| id == r.id) {
                    self.recs.radio.paused_dry = None;
                }
                self.recs.radio.deferred.retain(|(id, ..)| *id != r.id);
                for &id in &removed_ids {
                    r.added.remove(&id);
                    r.visited.remove(&id);
                }
                r.extending = false;
                r.want = false;
                r.stale = false;
                r.resume = false;
                r.redo = None;
                r.marks.clear();
                r.pending_new.clear();
                r.forgotten.clear();
                r.heard_later.clear();
                r.slots.clear();
            }

            if has_world_entries {
                self.autoplay_entries.clear();
                self.autoplay_gen = None;
            }

            if run.is_some() || !radio_tracks.is_empty() || !world_tracks.is_empty() {
                log::info!(
                    "autoplay suspended for repeat {:?} ({} radio, {} world entries stashed)",
                    self.queue.repeat,
                    radio_tracks.len(),
                    world_tracks.len()
                );
                self.recs.radio.suspended_autoplay = Some(SuspendedAutoplay {
                    queue_gen: generation,
                    run,
                    radio_tracks,
                    world_tracks,
                });
            }
        } else {
            let Some(suspended) = self.recs.radio.suspended_autoplay.take() else { return };
            let autoplay_enabled = self.state.read().prefs.autoplay;
            if suspended.queue_gen != generation || !autoplay_enabled || self.recs.radio.run.is_some() {
                return;
            }
            if !self.queue.upcoming().is_empty() {
                return;
            }

            let mut in_queue: HashSet<TrackId> = self.queue.tracks().into_iter().collect();

            let mut world_restore: Vec<TrackId> = Vec::with_capacity(suspended.world_tracks.len());
            for t in suspended.world_tracks {
                if in_queue.insert(t) {
                    world_restore.push(t);
                }
            }
            if !world_restore.is_empty() {
                let added = self.queue.enqueue(&world_restore);
                if self.autoplay_gen != Some(generation) {
                    self.autoplay_entries.clear();
                    self.autoplay_gen = Some(generation);
                }
                self.autoplay_entries.extend(added.iter().map(|e| e.id));
            }

            let mut radio_ids: Vec<TrackId> = Vec::with_capacity(suspended.radio_tracks.len());
            let mut radio_whys: Vec<Option<nikgob_core::i18n::PerLocale<String>>> = Vec::with_capacity(suspended.radio_tracks.len());
            for (t, why) in suspended.radio_tracks {
                if in_queue.insert(t) {
                    radio_ids.push(t);
                    radio_whys.push(why);
                }
            }

            if let Some(mut run) = suspended.run {
                let entries: Vec<u64> = if radio_ids.is_empty() {
                    Vec::new()
                } else {
                    self.queue.enqueue(&radio_ids).iter().map(|e| e.id).collect()
                };
                self.explain_entries(&entries, radio_whys);
                run.added.extend(entries);
                self.recs.radio.seq += 1;
                run.id = self.recs.radio.seq;
                log::info!(
                    "autoplay restored after repeat off ({} radio, {} world entries)",
                    radio_ids.len(),
                    world_restore.len()
                );
                self.recs.radio.run = Some(run);
            }
        }
    }

}
