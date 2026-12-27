use super::*;

impl Worker {
    /// How a track of the radio ended (see [`Engine::feedback`]), after
    /// the session learnt it: a rejection picks the tail again (see the
    /// module docs).
    pub(crate) fn radio_feedback(&mut self, track: TrackId, complete: bool, position_ms: u32, duration_ms: Option<u32>) {
        if !self.radio_alive() {
            return;
        }
        // What the session says of it, and of the skips running.
        let song = self.recs.snap.as_ref().and_then(|s| s.catalog.get(track)).map_or(track, |t| t.id);
        let snap = self.snapshot();
        let played = self.recs.session.last_of(song).cloned();
        let scrub = played.as_ref().and_then(|p| p.dragged());
        let outcome = outcome_of(complete, position_ms, duration_ms, scrub);
        let (verdict, streak) = match (&snap, &played) {
            (Some(s), Some(p)) => (Session::verdict(p, &s.model), self.recs.session.skip_streak(&s.model)),
            _ => (outcome.verdict(), u8::from(outcome.verdict().rejects())),
        };
        let rejected = verdict.rejects();
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        if run.queue_gen.is_none() {
            return;
        }
        let item = run.streams.get(&track).map_or(Item::Track(track), |r| Item::Stream(r.clone()));
        if outcome == Outcome::Complete {
            run.heard.retain(|t| *t != track);
            run.heard.push(track);
            let over = run.heard.len().saturating_sub(HEARD_KEEP);
            run.heard.drain(..over);
        }
        run.state.judged(item.clone(), outcome, verdict);
        self.session_saved.mark_dirty();
        if run.extending {
            run.marks.push(Mark::Ended(item, outcome, verdict));
        }
        // What the wave learnt stays for the next waves.
        if let Some(mem) = run.state.wave_memory().filter(|m| !m.is_empty()) {
            super::super::cache_write(&self.lib, WAVE_MEMORY_KEY, nikgob_library::now_ms(), mem);
        }
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        let stepping_through_visited = self.queue.upcoming().first().is_some_and(|e| run.visited.contains(&e.id));
        if rejected && !stepping_through_visited {
            // Waves consult `Bandit::keep_next` (keep = 1 on first skip of a
            // held cluster to preserve the visible #1 «Далее» preview, 0 on
            // 2nd+ consecutive skip or cluster switch); other radios preserve
            // the visible #1 upcoming track while re-picking the tail behind it.
            let keep = if let Some(bandit) = run.state.wave_bandit() {
                let next_item = self
                    .queue
                    .upcoming()
                    .iter()
                    .find(|e| !run.visited.contains(&e.id))
                    .filter(|e| run.added.contains(&e.id))
                    .map(|e| run.streams.get(&e.track).map_or(Item::Track(e.track), |r| Item::Stream(r.clone())));
                usize::from(bandit.keep_next(next_item.as_ref()))
            } else {
                1usize
            };
            log::info!("radio «{}»: a skip ({streak} running), the tail past {keep} is picked again", run.title.title_in(v::Locale::Ru));
            run.redo = Some(run.redo.map_or(keep, |k| k.min(keep)));
        }
        // What a dislike of it asked waits for its end too.
        self.radio_redo();
    }

    /// A new song's preview was just analysed: queued ahead by the radio
    /// playing (not playing yet), it is looked at again on the picks'
    /// thread against what the radio plays ([`Engine::still_fits`]: a
    /// wave's character, scene and niche, the dislikes), and replaced in its
    /// place when it no longer fits ([`Self::radio_heard`]).
    pub(crate) fn radio_preview_heard(&mut self, track: TrackId) {
        if !self.radio_alive() {
            return;
        }
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        // Picks on their way may hold it, or move the queue: it is looked
        // at once they are applied.
        if run.extending {
            if !run.heard_later.contains(&track) {
                run.heard_later.push(track);
                let over = run.heard_later.len().saturating_sub(HEARD_LATER_MAX);
                run.heard_later.drain(..over);
            }
            return;
        }
        let Some(run) = self.recs.radio.run.as_ref() else { return };
        let Some(remote) = run.streams.get(&track).cloned() else { return };
        if !self.queue.upcoming().iter().any(|e| e.track == track && run.added.contains(&e.id)) {
            return;
        }
        let (vector, embedding) = {
            let ix = self.analysis.index().read();
            (ix.get(track).copied(), ix.embedding(track))
        };
        let Some(vector) = vector else { return };
        let Some(snap) = self.snapshot() else { return };
        // The song as the wave's pool has it (its links), else bare.
        let pooled = self.recs.radio.wave_pool.as_ref().and_then(|p| p.cands.iter().find(|c| c.track.id == remote).cloned());
        let bare = run.pool.get(&remote).map(|t| nikgob_recs::open_world::OpenCandidate {
            key: nikgob_recs::stream_song_key(t),
            track: t.clone(),
            vector: None,
            embedding: None,
            lane: None,
            near: Vec::new(),
            weight: 0.0,
        });
        let Some(mut cand) = pooled.or(bare) else { return };
        cand.vector = Some(vector);
        cand.embedding = cand.embedding.or(embedding);
        let (id, state) = (run.id, run.state.clone());
        let local_only = self.radio_local_only();
        let tx = self.recs.tx.clone();
        let spawned = self.recs.picker.send(super::super::picker::Lane::Radio, move || {
            let fits = super::super::wave::with_context(&snap, local_only, |ctx| state.still_fits(ctx, &cand));
            let _ = tx.send(Internal::Recs(Msg::Radio(RadioMsg::Heard { id, track, fits })));
        });
        if let Err(e) = spawned {
            log::warn!("radio: cannot look at a preview: {e}");
        }
    }

    /// The new song `track` radio `id` queued was heard: one that no longer
    /// fits leaves the queue before it plays and the radio's next pick
    /// takes its very place ([`RadioRun::slots`]); the rest of the queue
    /// stays as it is, the song itself kept served (never picked again; not
    /// counted against anything: the user did nothing).
    pub(super) fn radio_heard(&mut self, id: u64, track: TrackId, fits: bool) {
        if fits || !self.radio_alive() {
            return;
        }
        let Some(run) = self.recs.radio.run.as_mut().filter(|r| r.id == id) else { return };
        if run.queue_gen.is_none() {
            return;
        }
        let up = self.queue.upcoming();
        let Some(at) = up.iter().position(|e| e.track == track && run.added.contains(&e.id)) else { return };
        let gone = up[at];
        log::info!("radio «{}»: a new song queued no longer fits by its preview; it is replaced", run.title.title_in(v::Locale::Ru));
        let own = misfit_slot(up, gone.id);
        reanchor(&mut run.slots, gone.id, own);
        run.added.remove(&gone.id);
        run.queued.0 = run.queued.0.saturating_sub(1);
        run.queued.1 = run.queued.1.saturating_sub(1);
        self.sleep_replacing(&[gone.id]);
        self.queue.remove(gone.id);
        self.recs.why.remove(&gone.id);
        if self.queue.upcoming().is_empty()
            && let Some(run) = self.recs.radio.run.as_mut()
        {
            run.resume = true;
        }
        // An extension on its way takes the place; else one now.
        self.radio_extend();
        self.preload_next();
        self.publish_player();
    }

    /// The upcoming entries of the radio past the first `keep` of the
    /// queue are to be picked again (the least `keep` asked wins), now or
    /// once the picks on their way come.
    pub(super) fn radio_repick(&mut self, keep: usize) {
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        run.redo = Some(run.redo.map_or(keep, |k| k.min(keep)));
        self.radio_redo();
    }

    /// Picks the radio's tail again ([`RadioRun::redo`]): its entries
    /// past the first `keep` upcoming leave the queue unplayed and the
    /// radio picks on from what is left; nothing left, playback waits for
    /// the picks. The user's own entries stay.
    pub(crate) fn radio_redo(&mut self) {
        if !self.radio_alive() {
            return;
        }
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        let Some(keep) = run.redo.take() else { return };
        if run.queue_gen.is_none() {
            return;
        }
        let gone: Vec<Entry> = self
            .queue
            .upcoming()
            .iter()
            .filter(|e| !run.visited.contains(&e.id))
            .skip(keep)
            .filter(|e| run.added.contains(&e.id))
            .copied()
            .collect();
        let gone_ids: HashSet<u64> = gone.iter().map(|e| e.id).collect();
        let kept_tracks: HashSet<TrackId> = self
            .queue
            .history()
            .iter()
            .chain(self.queue.current().iter())
            .chain(self.queue.upcoming().iter().filter(|e| !gone_ids.contains(&e.id)))
            .map(|e| e.track)
            .collect();
        let items: Vec<Item> = gone
            .iter()
            .filter(|e| !kept_tracks.contains(&e.track))
            .map(|e| run.streams.get(&e.track).map_or(Item::Track(e.track), |r| Item::Stream(r.clone())))
            .collect();
        run.state.forget(&items);
        // Picks on their way were picked before this: they go unplayed
        // when they come, and what left the queue now is forgotten by the
        // state they come with too.
        if run.extending {
            run.stale = true;
            run.forgotten.extend(items);
        }
        for e in &gone {
            run.added.remove(&e.id);
        }
        self.sleep_replacing(&gone.iter().map(|e| e.id).collect::<Vec<_>>());
        for e in &gone {
            self.queue.remove(e.id);
            self.recs.why.remove(&e.id);
        }
        if self.queue.upcoming().is_empty()
            && let Some(run) = self.recs.radio.run.as_mut()
        {
            run.resume = true;
        }
        self.radio_extend();
        self.preload_next();
        self.publish_player();
    }

    /// The user's «Дальше» found nothing queued: true when the radio is
    /// picking what plays next (playback waits for it, buffering).
    pub(crate) fn radio_holds(&mut self) -> bool {
        if self.effective_offline() || !self.radio_alive() {
            return false;
        }
        let Some(r) = self.recs.radio.run.as_mut() else { return false };
        if r.refill.as_ref().is_some_and(|f| !f.done) {
            r.resume = true;
            return true;
        }
        r.resume && (r.extending || r.want)
    }

    /// The top-up of the wave's filter `token` ended with `found` songs
    /// (found now, or kept from a top-up of it lately): a wave waiting for
    /// its filters' top-ups (either before its first track or mid-stream; each
    /// pick of a wave of every scene asks for the cluster it is in) picks again
    /// from its pool with them (the pool is built again:
    /// [`super::niche::NicheState::topped_gen`] moved), or reports exhaustion
    /// when there are none and none of its filters is still to be topped up.
    pub(crate) fn wave_refill_ended(&mut self, run_id: u64, token: &str, found: usize) {
        let Some(run) = self.recs.radio.run.as_mut().filter(|r| r.id == run_id) else { return };
        let Some(refill) = run.refill.as_mut().filter(|r| !r.done) else { return };
        if !refill.empty.iter().any(|t| t == token) {
            refill.empty.push(token.to_owned());
        }
        let started = run.queue_gen.is_some();
        if found > 0 {
            refill.done = true;
            run.wave_dry = None;
            let want = run.want;
            log::info!("wave: the top-up of {token} brought {found} songs");
            if want {
                self.radio_extend();
            }
            return;
        }
        if self.niche_wave_pending(run_id) {
            log::info!("wave: the top-up of {token} brought nothing, another is under way");
            return;
        }
        log::info!("wave: its top-ups brought nothing");
        if started {
            let snap = self.snapshot();
            let upcoming_empty = self.queue.upcoming().is_empty();
            if let Some(run) = self.recs.radio.run.as_mut().filter(|r| r.id == run_id) {
                run.want = false;
                run.refill = None;
                run.wave_dry = snap.as_ref().map(Arc::downgrade);
            }
            if upcoming_empty {
                self.toast_nothing_to_play();
            }
            self.radio_stops_waiting();
            self.publish_player();
            return;
        }
        self.recs.radio.run = None;
        self.session_saved.mark_dirty();
        self.recs.radio.wave_pool = None;
        self.next_origin = None;
        self.toast_nothing_to_play();
        self.radio_stops_waiting();
        self.publish_player();
    }

    /// Whether the wave plays nothing yet and waits for the top-ups of its
    /// filters.
    pub(crate) fn wave_waits(&self) -> bool {
        self.recs.radio.run.as_ref().and_then(|r| r.refill.as_ref()).is_some_and(|r| !r.done)
    }

    /// Whether the waiting wave's filter `token` was already topped up for
    /// this startup wait (it is not asked again before playback starts).
    pub(crate) fn wave_refill_empty(&self, token: &str) -> bool {
        self.recs.radio.run.as_ref().and_then(|r| r.refill.as_ref()).is_some_and(|r| r.empty.iter().any(|t| t == token))
    }

    /// The radio found nothing to play after all: the player waiting for
    /// it stops.
    pub(super) fn radio_stops_waiting(&mut self) {
        if self.playing.is_none() && self.status == v::Status::Buffering {
            self.status = v::Status::Stopped;
        }
    }

    /// The user liked `track`: when the radio played it and it is new to
    /// them, the best of its neighbours follows the next track, and the
    /// services are asked around it.
    pub(crate) fn radio_liked(&mut self, track: TrackId) {
        if !self.radio_alive() || self.playing.map(|e| e.track) != Some(track) {
            return;
        }
        let snap = self.snapshot();
        let unfamiliar = snap.as_ref().is_none_or(|s| s.model.familiarity(track) == Familiarity::Unfamiliar);
        let vector = self.analysis.index().read().get(track).copied();
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        if run.queue_gen.is_none() {
            return;
        }
        let item = run.streams.get(&track).map_or(Item::Track(track), |r| Item::Stream(r.clone()));
        // A wave learns every like (its cluster's α); the neighbours follow
        // a track new to the user only.
        if !unfamiliar {
            if is_wave(&run.state.seed) {
                run.state.liked(item.clone(), vector);
                self.session_saved.mark_dirty();
                if run.extending {
                    run.marks.push(Mark::Liked(item, vector));
                }
            }
            return;
        }
        run.state.liked(item.clone(), vector);
        self.session_saved.mark_dirty();
        if run.extending {
            run.marks.push(Mark::Liked(item.clone(), vector));
        }
        log::info!("radio «{}»: an unfamiliar track liked, its neighbours come next", run.title.title_in(v::Locale::Ru));
        let call = match run.streams.get(&track) {
            Some(r) if r.service == Service::Youtube => Some(Call::Radio(r.id.clone())),
            Some(r) if matches!(r.service, Service::Deezer | Service::Soundcloud) => Some(Call::Related(r.service, r.id.clone())),
            Some(_) => None,
            None => self.lib.stream_refs(track).unwrap_or_default().into_iter().find(|r| r.id.service == Service::Youtube).map(|r| Call::Radio(r.id.id)),
        };
        let local_only = self.radio_local_only();
        let wants_new = self.recs.radio.run.as_ref().is_some_and(|r| !is_wave(&r.state.seed) && super::super::new_share(&self.state.read().prefs, r.kind()) > 0.0);
        if let Some(call) = call.filter(|_| wants_new && !local_only) {
            let key = match &call {
                Call::Radio(v) | Call::Related(_, v) => v.clone(),
                Call::ArtistRadio { name, .. } => name.clone(),
            };
            let title = self.lib.get_track(track).ok().flatten().map(|t| t.title).unwrap_or_default();
            if let Some(run) = self.recs.radio.run.as_mut()
                && run.asked.insert(key)
            {
                let id = run.id;
                self.radio_ask(id, vec![(call, title)]);
            }
        }
        self.radio_repick(1);
    }

    /// The user marked `track` «Не нравится»: the radio's whole tail is
    /// picked again, its sound pushing. Its skip, when it plays and is
    /// skipped for it, does so as it ends; else now.
    pub(crate) fn radio_disliked(&mut self, track: TrackId, skips: bool) {
        if !self.radio_alive() {
            return;
        }
        let playing = self.playing.map(|e| e.track) == Some(track);
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        if run.queue_gen.is_none() {
            return;
        }
        let item = run.streams.get(&track).map_or(Item::Track(track), |r| Item::Stream(r.clone()));
        if run.extending {
            run.marks.push(Mark::Removed(item.clone()));
        }
        run.state.removed(item);
        self.session_saved.mark_dirty();
        log::info!("radio «{}»: a dislike, its tail is picked again", run.title.title_in(v::Locale::Ru));
        if playing && skips {
            run.redo = Some(0);
        } else {
            self.radio_repick(0);
        }
    }

    /// The user took the queue entry `entry` (of `track`) out: one the
    /// radio added replaces the radio's whole tail, its sound pushing.
    pub(crate) fn radio_removed(&mut self, entry: u64, track: TrackId) {
        if !self.radio_alive() {
            return;
        }
        let Some(run) = self.recs.radio.run.as_mut() else { return };
        if run.queue_gen.is_none() || !run.added.remove(&entry) {
            return;
        }
        let item = run.streams.get(&track).map_or(Item::Track(track), |r| Item::Stream(r.clone()));
        if run.extending {
            run.marks.push(Mark::Removed(item.clone()));
        }
        run.state.removed(item);
        self.session_saved.mark_dirty();
        log::info!("radio «{}»: a pick taken out, its tail is picked again", run.title.title_in(v::Locale::Ru));
        self.radio_repick(0);
    }
}
