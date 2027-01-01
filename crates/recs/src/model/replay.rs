//! The prequential replay of a history: every start predicted before it is learnt, and the metrics of the predictions.

use std::collections::HashSet;

use super::stats::*;
use super::*;

/// The best `n` of `v` by `cmp` (a total order, the best first), in no
/// order: what sorting and taking `n` keeps, in linear time.
pub(super) fn best_n<T>(mut v: Vec<T>, n: usize, cmp: impl Fn(&T, &T) -> std::cmp::Ordering) -> Vec<T> {
    if n == 0 {
        v.clear();
    } else if v.len() > n {
        v.select_nth_unstable_by(n - 1, &cmp);
        v.truncate(n);
    }
    v
}

/// The [`EXPECT_OVER`] highest-scoring candidate feature vectors under `next`.
pub(super) fn top_candidates(next: &Model, cands: Vec<[f32; F]>) -> Vec<[f32; F]> {
    let mut scored: Vec<(f32, [f32; F])> = cands.into_iter().map(|f| (next.score(&f), f)).collect();
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(EXPECT_OVER);
    scored.into_iter().map(|(_, f)| f).collect()
}

/// One step of `next` towards `target` over the [`EXPECT_OVER`] best of
/// the other candidates' features.
pub(super) fn step(next: &mut Model, target: [f32; F], cands: Vec<[f32; F]>) {
    let cands = top_candidates(next, cands);
    next.observe(&target, &cands);
}

/// The area under the ROC curve of `(score, positive)` (ties count half).
pub fn auc(rows: &[(f32, bool)]) -> Option<f32> {
    let pos: Vec<f32> = rows.iter().filter(|r| r.1).map(|r| r.0).collect();
    let neg: Vec<f32> = rows.iter().filter(|r| !r.1).map(|r| r.0).collect();
    if pos.is_empty() || neg.is_empty() {
        return None;
    }
    let mut win = 0.0f64;
    for a in &pos {
        for b in &neg {
            win += if a > b { 1.0 } else if a == b { 0.5 } else { 0.0 };
        }
    }
    Some((win / (pos.len() * neg.len()) as f64) as f32)
}

/// Hits of a replay: how many of the real next starts were first, in the
/// first ten, in the first fifty, the mean reciprocal rank and the NDCG of
/// the first ten (one relevant track: `1 / log2(rank + 1)` within ten).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hits {
    pub n: usize,
    pub hit1: f32,
    pub hit10: f32,
    pub hit50: f32,
    pub mrr: f32,
    pub ndcg10: f32,
}

impl Hits {
    fn of(ranks: &[f32]) -> Self {
        let n = ranks.len().max(1) as f32;
        Self {
            n: ranks.len(),
            hit1: ranks.iter().filter(|r| **r <= 1.0).count() as f32 / n,
            hit10: ranks.iter().filter(|r| **r <= 10.0).count() as f32 / n,
            hit50: ranks.iter().filter(|r| **r <= 50.0).count() as f32 / n,
            mrr: ranks.iter().map(|r| 1.0 / r).sum::<f32>() / n,
            ndcg10: ranks.iter().filter(|r| **r <= 10.0).map(|r| 1.0 / (r + 1.0).log2()).sum::<f32>() / n,
        }
    }
}

/// What [`replay`] measured: the next start among the whole
/// catalog by the affinity of phase 1, the hand weights and the learnt
/// ones, on every next start, the free ones (not the next on the album),
/// the next ones on the album and the completed ones; the early skip on
/// the second half of the history.
#[derive(Clone, Debug, Default)]
pub struct ReplayReport {
    pub splits: Vec<(&'static str, &'static str, Hits)>,
    pub skip_auc: Option<f32>,
    pub skip_auc_affinity: Option<f32>,
    pub skip_auc_history: Option<f32>,
    pub skip_test: usize,
    pub weights: Weights,
    /// The share of the catalog the learnt model's first ten ever held.
    pub coverage: f32,
    /// The share of the scored starts whose track was among the candidates
    /// of the moment ([`UserModel::candidates`]: what a radio ranks).
    pub cand_recall: f32,
}

impl ReplayReport {
    pub fn get(&self, split: &str, model: &str) -> Hits {
        self.splits.iter().find(|(s, m, _)| *s == split && *m == model).map_or_else(Hits::default, |x| x.2)
    }
}

/// 1-based rank of `scores[target]`, ties counted half.
fn rank_of(scores: &[f32], target: usize) -> f32 {
    let s = scores[target];
    let above = scores.iter().filter(|v| **v > s).count();
    let ties = scores.iter().filter(|v| **v == s).count().saturating_sub(1);
    above as f32 + 1.0 + ties as f32 / 2.0
}

/// Replays `input`'s history in order of time, prequentially, from the
/// hand weights (see [`ReplayReport`]).
pub fn replay(catalog: &Catalog, input: &TasteInput, extra: ModelInput<'_>) -> ReplayReport {
    replay_with(catalog, input, extra, &[], &HashSet::new())
}

/// Causal incremental builder for [`Listening`] inside [`replay_with`].
/// Tracks only the owner's personal non-import sessions and flushes completed
/// sessions (`>= MIN_STARTS` starts) into `completed` strictly after a
/// [`SESSION_GAP_MS`] boundary, so future sessions and future likes never
/// influence past `p_bg` predictions.
struct CausalListening {
    likes: Vec<(UnixMs, TrackId)>,
    like_idx: usize,
    cur: Vec<Heard>,
    cur_tracks: Vec<TrackId>,
    open: HashMap<TrackId, usize>,
    completed: Vec<SessionSignals>,
    dirty: bool,
}

impl CausalListening {
    fn new(like_times: &[(TrackId, UnixMs)]) -> Self {
        let mut likes: Vec<(UnixMs, TrackId)> = like_times.iter().map(|&(t, ts)| (ts, t)).collect();
        likes.sort_unstable();
        Self {
            likes,
            like_idx: 0,
            cur: Vec::new(),
            cur_tracks: Vec::new(),
            open: HashMap::new(),
            completed: Vec::new(),
            dirty: false,
        }
    }

    /// Applies likes with timestamp strictly `< ts` to the currently open
    /// session before flushing or predicting at `ts`.
    fn advance_likes(&mut self, ts: UnixMs) {
        while self.like_idx < self.likes.len() && self.likes[self.like_idx].0 < ts {
            let (at, track) = self.likes[self.like_idx];
            self.like_idx += 1;
            if let Some(idx) = self
                .cur_tracks
                .iter()
                .enumerate()
                .rev()
                .find(|&(j, t)| *t == track && self.cur[j].ts <= at && at - self.cur[j].ts <= LIKE_IN_PLAY_MS)
                .map(|(j, _)| j)
            {
                self.cur[idx].touches += 1;
            }
        }
    }

    fn flush(&mut self) {
        if self.cur.len() >= crate::listening::MIN_STARTS {
            self.completed.push(SessionSignals::of(&self.cur));
            self.dirty = true;
        }
        self.cur.clear();
        self.cur_tracks.clear();
        self.open.clear();
    }

    /// Flushes `cur` if `ts` is past a [`SESSION_GAP_MS`] gap. `force` is true
    /// on an own personal `Start` (which always closes any previous personal
    /// session); otherwise flush only when no track is currently open.
    fn sync_before(&mut self, ts: UnixMs, force: bool, target: &mut Listening) {
        self.advance_likes(ts);
        if let Some(last) = self.cur.last()
            && ts - last.ts >= SESSION_GAP_MS
            && (force || self.open.is_empty())
        {
            self.flush();
        }
        if self.dirty {
            *target = Listening::from_signals(&self.completed);
            self.dirty = false;
        }
    }

    fn observe(&mut self, p: &Play, w: f32, duration_ms: Option<u32>) {
        if w <= 0.0 || p.origin == Some(EventOrigin::Import) || p.actor != PlayActor::Owner || p.device != PlayDevice::Personal {
            return;
        }
        match p.kind {
            EventType::Start => {
                if let Some(last) = self.cur.last()
                    && p.ts - last.ts >= SESSION_GAP_MS
                {
                    self.flush();
                }
                let manual = match p.origin {
                    Some(o) => o == EventOrigin::Manual,
                    None => self.cur.last().is_some_and(|prev| {
                        p.ts - prev.ts < SESSION_GAP_MS && prev.ended != Ended::Complete && p.context != EventContext::Radio
                    }),
                };
                let idx = self.cur.len();
                self.open.insert(p.track, idx);
                self.cur.push(Heard {
                    ts: p.ts,
                    end: None,
                    ended: Ended::Open,
                    manual,
                    touches: 0,
                    attention: None,
                    duration_ms,
                });
                self.cur_tracks.push(p.track);
            }
            EventType::Complete | EventType::Skip => {
                if let Some(idx) = self.open.remove(&p.track) {
                    let h = &mut self.cur[idx];
                    h.end = Some(p.ts);
                    h.attention = p.attention;
                    h.ended = play_ended(p.kind, p.end_reason, p.position_ms, duration_ms);
                }
            }
            EventType::Seek => {
                if let Some(&idx) = self.open.get(&p.track) {
                    self.cur[idx].touches += 1;
                }
            }
            _ => {}
        }
    }
}

/// Causal incremental builder for `m.personal` inside [`replay_with`].
/// Admits imported play transitions only as those imported `Start` events
/// occur chronologically, and admits playlist co-order edges only for tracks
/// carrying an explicit `playlist_entries` timestamp strictly `< ts`
/// (untimestamped final-snapshot playlists are excluded to guarantee zero
/// future leakage).
struct CausalPersonal {
    enabled: bool,
    n: usize,
    import_session: Vec<(UnixMs, usize)>,
    import_edges: Vec<(u32, u32, f32)>,
    playlists: Vec<Vec<(usize, UnixMs)>>,
    playlist_times: Vec<UnixMs>,
    pl_idx: usize,
    dirty: bool,
}

impl CausalPersonal {
    fn new(catalog: &Catalog, input: &TasteInput) -> Self {
        let n = catalog.len();
        if !input.personal_graph {
            return Self {
                enabled: false,
                n,
                import_session: Vec::new(),
                import_edges: Vec::new(),
                playlists: Vec::new(),
                playlist_times: Vec::new(),
                pl_idx: 0,
                dirty: false,
            };
        }
        let mut earliest: HashMap<TrackId, UnixMs> = HashMap::new();
        for &(track, added_at) in &input.playlist_entries {
            earliest
                .entry(track)
                .and_modify(|cur| *cur = (*cur).min(added_at))
                .or_insert(added_at);
        }
        let mut playlists = Vec::new();
        let mut playlist_times = Vec::new();
        for list in &input.playlists {
            let tracks: Vec<(usize, UnixMs)> = list
                .iter()
                .filter_map(|t| Some((catalog.position(*t)?, *earliest.get(t)?)))
                .collect();
            if tracks.len() >= 2 {
                for &(_, at) in &tracks {
                    playlist_times.push(at);
                }
                playlists.push(tracks);
            }
        }
        playlist_times.sort_unstable();
        playlist_times.dedup();
        Self {
            enabled: true,
            n,
            import_session: Vec::new(),
            import_edges: Vec::new(),
            playlists,
            playlist_times,
            pl_idx: 0,
            dirty: false,
        }
    }

    fn observe_import(&mut self, ts: UnixMs, pos: usize) {
        if !self.enabled {
            return;
        }
        if self.import_session.last().is_some_and(|(l, _)| ts - l >= crate::graph::IMPORT_GAP_MS) {
            self.import_session.clear();
        }
        for (k, &(_, s)) in self.import_session.iter().rev().take(3).enumerate() {
            if s != pos {
                self.import_edges.push((s as u32, pos as u32, 0.5f32.powi(k as i32)));
                self.dirty = true;
            }
        }
        self.import_session.push((ts, pos));
    }

    fn sync_before(&mut self, ts: UnixMs, personal: &mut Vec<Vec<(u32, f32)>>) {
        if !self.enabled {
            return;
        }
        while self.pl_idx < self.playlist_times.len() && self.playlist_times[self.pl_idx] < ts {
            self.pl_idx += 1;
            self.dirty = true;
        }
        if !self.dirty {
            return;
        }
        self.dirty = false;
        if self.import_edges.is_empty() && self.pl_idx == 0 {
            personal.clear();
            return;
        }
        let mut forth: Vec<Vec<(u32, f32)>> = vec![Vec::new(); self.n];
        for &(a, b, w) in &self.import_edges {
            forth[a as usize].push((b, w));
        }
        if self.pl_idx > 0 {
            let mut at: Vec<usize> = Vec::new();
            for list in &self.playlists {
                at.clear();
                at.extend(list.iter().filter(|&&(_, added)| added < ts).map(|&(pos, _)| pos));
                for (k, &a) in at.iter().enumerate() {
                    for (d, &b) in at.iter().skip(k + 1).take(3).enumerate() {
                        if a != b {
                            forth[a].push((b as u32, 0.5f32.powi(d as i32)));
                        }
                    }
                }
            }
        }
        for row in &mut forth {
            crate::graph::collapse_row(row, |slot, w| *slot += w);
        }
        *personal = crate::graph::symmetric_dense(forth, crate::graph::TRACK_TOP);
    }
}

#[cfg(test)]
#[derive(Clone, Debug, PartialEq)]
struct TraceStep {
    ts: UnixMs,
    target: usize,
    p_bg: f32,
    p_skip: f32,
    learned_rank: f32,
    hand_rank: f32,
    pgraph_weight: f32,
}

/// [`replay`] with `dislikes` as the runtime has them (out of every
/// ranking, their sound neighbours a little lower, [`crate::dislike`]),
/// and the starts of `unscored` left out of the hits (to compare runs with
/// and without dislikes on the same starts).
pub fn replay_with(
    catalog: &Catalog,
    input: &TasteInput,
    extra: ModelInput<'_>,
    dislikes: &[TrackId],
    unscored: &HashSet<TrackId>,
) -> ReplayReport {
    replay_core(catalog, input, extra, dislikes, unscored, None)
}

fn replay_core(
    catalog: &Catalog,
    input: &TasteInput,
    extra: ModelInput<'_>,
    dislikes: &[TrackId],
    unscored: &HashSet<TrackId>,
    #[cfg(test)] mut trace: Option<&mut Vec<TraceStep>>,
    #[cfg(not(test))] _trace: Option<&mut ()>,
) -> ReplayReport {
    let order = ordered(&input.events);
    let weights = event_weights(&input.events, input.target_device);
    let events: Vec<&Play> = order.iter().map(|&k| &input.events[k]).collect();
    // The user's own history: imported plays are walked, never scored.
    let own: Vec<UnixMs> = events.iter().filter(|p| p.origin != Some(EventOrigin::Import)).map(|p| p.ts).collect();
    let (Some(&first), Some(&last)) = (own.first(), own.last()) else {
        return ReplayReport::default();
    };
    let mid = first + (last - first) / 2;
    // The outcome of every start (for evaluation splits and skip AUC labels
    // only — never fed back into the model), unified with live `play_ended`.
    let mut outcome: HashMap<usize, Ended> = HashMap::new();
    let mut open: HashMap<(TrackId, crate::context::PlayDevice), usize> = HashMap::new();
    for (k, p) in events.iter().enumerate() {
        match p.kind {
            EventType::Start => {
                open.insert((p.track, p.device), k);
                outcome.insert(k, Ended::Open);
            }
            EventType::Complete | EventType::Skip => {
                if let Some(j) = open.remove(&(p.track, p.device)) {
                    let duration = catalog.get(p.track).and_then(|t| t.duration_ms);
                    outcome.insert(j, play_ended(p.kind, p.end_reason, p.position_ms, duration));
                }
            }
            _ => {}
        }
    }
    let taste = Taste::build(catalog, &TasteInput::default(), first);
    let mut m = UserModel::empty(catalog, taste, extra, input.utc_offset_min, first);
    m.learn = true;
    m.device = input.target_device;
    m.offsets = input.utc_offsets.clone();
    let mut causal_listening = CausalListening::new(&input.like_times);
    let mut causal_personal = CausalPersonal::new(catalog, input);
    let disliked: Vec<usize> = dislikes.iter().filter_map(|t| m.position(*t)).collect();
    let near = crate::dislike::near_dislikes(&m.emb, &disliked, m.scale);
    let mut shown: HashSet<usize> = HashSet::new();
    let mut ranks: HashMap<(&'static str, &'static str), Vec<f32>> = HashMap::new();
    let mut skips: Vec<(f32, f32, f32, bool)> = Vec::new();
    let mut held: Vec<bool> = Vec::new();
    for (k, p) in events.iter().enumerate() {
        let w = weights[order[k]];
        let ended = outcome.get(&k).copied().unwrap_or(Ended::Open);
        let duration = catalog.get(p.track).and_then(|t| t.duration_ms);
        if p.kind == EventType::Start && p.origin != Some(EventOrigin::Import) {
            let own_personal = w > 0.0 && p.actor == PlayActor::Owner && p.device == PlayDevice::Personal;
            causal_listening.sync_before(p.ts, own_personal, &mut m.listening);
            causal_personal.sync_before(p.ts, &mut m.personal);
        }
        // The skip model's prediction before it learns from this start.
        let mut pred_skip: Option<f32> = None;
        if p.kind == EventType::Start
            && p.origin != Some(EventOrigin::Import)
            && let Some(i) = m.position(p.track)
        {
            let need_skip = (p.ts >= mid && matches!(ended, Ended::Complete | Ended::Early)) || {
                #[cfg(test)]
                {
                    trace.is_some()
                }
                #[cfg(not(test))]
                {
                    false
                }
            };
            if need_skip {
                let src_walk = if p.device == m.walk_device { &m.walk } else { &m.walk_other.0 };
                let walk = if src_walk.last_ts().is_none_or(|l| p.ts - l >= SESSION_GAP_MS) {
                    Session::default()
                } else {
                    src_walk.clone()
                };
                let mo = m.moment_light(&walk, p.ts);
                let x = m.skip_features(&mo, i, p.context);
                let ps = m.weights.skip.p(&x);
                pred_skip = Some(ps);
                if p.ts >= mid && matches!(ended, Ended::Complete | Ended::Early) {
                    skips.push((ps, -x[1], -x[2] + x[4], ended == Ended::Early));
                }
            }
        }
        let mut hook = |model: &UserModel, mo: &Moment, target: usize, _: &Play| {
            if unscored.contains(&model.id(target)) || disliked.contains(&target) {
                return;
            }
            let free = mo.next_album != Some(target);
            let mut splits: Vec<&'static str> = vec!["all", if free { "free" } else { "album_next" }];
            if ended == Ended::Complete {
                splits.push("completed");
                if free {
                    splits.push("completed_free");
                }
            }
            if p.ts >= mid {
                splits.push(if free { "free:second_half" } else { "album_next:second_half" });
            }
            // Listened: not skipped early (what the user went on with).
            if ended != Ended::Early {
                splits.push("listened");
                if free {
                    splits.push("listened_free");
                }
                if p.ts >= mid {
                    splits.push("listened:second_half");
                }
            }
            held.push(model.candidates(mo, &|_| true).binary_search(&target).is_ok());
            let feats: Vec<[f32; F]> = (0..model.len()).map(|c| model.features(mo, c)).collect();
            let hand = Model::default();
            // A disliked track is out, its neighbours a little lower.
            let calibrated = |mut s: Vec<f32>| -> Vec<f32> {
                for (c, x) in s.iter_mut().enumerate() {
                    *x -= near[c];
                }
                for &d in &disliked {
                    s[d] = f32::NEG_INFINITY;
                }
                s
            };
            let scores = |w: &Model| -> Vec<f32> { calibrated(feats.iter().map(|f| w.score(f)).collect()) };
            let today: Vec<f32> =
                calibrated((0..model.len()).map(|c| model.tracks[c].aff_today(mo.now) + 1e-6 * (c as f32 / model.len() as f32)).collect());
            let hand_scores = scores(&hand);
            let learned = scores(&model.weights.next);
            let mut top: Vec<usize> = (0..learned.len()).collect();
            let k_top = 10.min(top.len());
            if k_top > 0 {
                top.select_nth_unstable_by(k_top - 1, |a, b| learned[*b].total_cmp(&learned[*a]));
                shown.extend(top[..k_top].iter().copied());
            }
            #[cfg(test)]
            if let Some(tr) = trace.as_mut() {
                tr.push(TraceStep {
                    ts: p.ts,
                    target,
                    p_bg: mo.p_bg,
                    p_skip: pred_skip.unwrap_or(0.0),
                    learned_rank: rank_of(&learned, target),
                    hand_rank: rank_of(&hand_scores, target),
                    pgraph_weight: feats[target][F_PGRAPH],
                });
            }
            let _ = pred_skip;
            for (name, s) in [("phase1_affinity", today), ("hand", hand_scores), ("learned", learned)] {
                let r = rank_of(&s, target);
                for split in &splits {
                    ranks.entry((split, name)).or_default().push(r);
                }
            }
        };
        m.event(p, w, Some(&mut hook));
        if p.origin == Some(EventOrigin::Import) && p.kind == EventType::Start && let Some(pos) = m.position(p.track) {
            causal_personal.observe_import(p.ts, pos);
        }
        causal_listening.observe(p, w, duration);
    }
    let mut splits: Vec<(&'static str, &'static str, Hits)> = ranks.into_iter().map(|((s, n), r)| (s, n, Hits::of(&r))).collect();
    splits.sort_by_key(|(s, n, _)| (*s, *n));
    let rows = |pick: fn(&(f32, f32, f32, bool)) -> f32| -> Vec<(f32, bool)> { skips.iter().map(|r| (pick(r), r.3)).collect() };
    ReplayReport {
        splits,
        skip_auc: auc(&rows(|r| r.0)),
        skip_auc_affinity: auc(&rows(|r| r.1)),
        skip_auc_history: auc(&rows(|r| r.2)),
        skip_test: skips.len(),
        weights: m.weights,
        coverage: shown.len() as f32 / m.len().max(1) as f32,
        cand_recall: held.iter().filter(|h| **h).count() as f32 / held.len().max(1) as f32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::taste::HOUR_MS;
    use crate::test_util::{info, line, tid};

    fn model_input<'a>(idx: &'a VectorIndex<TrackId>) -> ModelInput<'a> {
        ModelInput { index: idx, types: None, weights: None, graph: None }
    }

    /// Strict causality invariant: injecting future passive marathon sessions,
    /// future imported plays, future likes, future timestamped playlist
    /// additions, and untimestamped final-snapshot playlists after `t_cut`
    /// MUST NOT change a single past prediction (`p_bg`, `p_skip`,
    /// `learned_rank`, `hand_rank`, or `F_PGRAPH`) at `ts < t_cut`.
    /// Meanwhile, past passive sessions, past imports, and past timestamped
    /// playlists DO take effect strictly after their timestamps.
    #[test]
    fn replay_has_no_future_leakage() {
        const T0: UnixMs = 20_000 * DAY_MS - 60 * DAY_MS;
        let cat = Catalog::new((0..24u128).map(|i| info(i, &[(i / 4) as u32], Some(i / 4)).with_duration(Some(200_000))));
        let mut idx = VectorIndex::new();
        for i in 0..24u128 {
            idx.insert(tid(i), line(i as f32 * 0.25));
        }

        // Prefix history (days 0..10): active sessions + one early passive
        // session (not enough for `EXPLICIT_SESSIONS = 2` yet).
        let mut prefix_events = Vec::new();
        let mut ts = T0;
        for sess in 0..6 {
            for k in 0..5u128 {
                let id = tid((sess as u128 * 2 + k) % 16);
                prefix_events.push(Play {
                    origin: Some(EventOrigin::Manual),
                    context: EventContext::Library,
                    ..Play::new(id, ts, EventType::Start, Some(0))
                });
                let skip = k % 2 == 1;
                let dur = if skip { 8_000 } else { 200_000 };
                let kind = if skip { EventType::Skip } else { EventType::Complete };
                prefix_events.push(Play {
                    attention: Some(0.1),
                    ..Play::new(id, ts + dur, kind, Some(dur as u32))
                });
                ts += dur + 1_000;
            }
            ts += 8 * HOUR_MS;
        }
        // One past passive session (10 untouched completes) before t_cut.
        for k in 0..10u128 {
            let id = tid(k % 8);
            let origin = if k == 0 { EventOrigin::Manual } else { EventOrigin::Autoplay };
            prefix_events.push(Play {
                origin: Some(origin),
                context: EventContext::Radio,
                ..Play::new(id, ts, EventType::Start, Some(0))
            });
            prefix_events.push(Play {
                attention: Some(1.0),
                ..Play::new(id, ts + 200_000, EventType::Complete, Some(200_000))
            });
            ts += 201_000;
        }
        let t_cut = ts + 4 * HOUR_MS;

        let prefix_input = TasteInput {
            events: prefix_events.clone(),
            personal_graph: true,
            ..TasteInput::default()
        };
        let mut prefix_trace = Vec::new();
        replay_core(&cat, &prefix_input, model_input(&idx), &[], &HashSet::new(), Some(&mut prefix_trace));
        assert!(!prefix_trace.is_empty());
        assert!(prefix_trace.iter().all(|s| s.ts < t_cut));
        assert!(prefix_trace.iter().all(|s| s.p_bg == 0.0), "only 1 passive session in prefix -> no background mode yet");
        assert!(prefix_trace.iter().all(|s| s.pgraph_weight == 0.0), "no past imports/playlists -> zero pgraph");

        // Now append massive future artifacts strictly AFTER `t_cut`:
        // 1. 4 long untouched passive marathons (would trigger `has_background = true` if leaked!)
        // 2. Future imported session pairing tracks 0..16 (would leak `F_PGRAPH`!)
        // 3. Future timestamped playlist + untimestamped final-snapshot playlist pairing tracks 0..16
        // 4. Future likes on prefix tracks
        let mut future_input = prefix_input.clone();
        let mut fts = t_cut;
        for _ in 0..4 {
            for k in 0..15u128 {
                let id = tid(k % 16);
                let origin = if k == 0 { EventOrigin::Manual } else { EventOrigin::Autoplay };
                future_input.events.push(Play {
                    origin: Some(origin),
                    context: EventContext::Radio,
                    ..Play::new(id, fts, EventType::Start, Some(0))
                });
                future_input.events.push(Play {
                    attention: Some(1.0),
                    ..Play::new(id, fts + 200_000, EventType::Complete, Some(200_000))
                });
                fts += 201_000;
            }
            fts += 12 * HOUR_MS;
        }
        for k in 0..16u128 {
            future_input.events.push(Play {
                origin: Some(EventOrigin::Import),
                ..Play::new(tid(k), fts + k as i64 * 200_000, EventType::Start, Some(0))
            });
            future_input.events.push(Play {
                origin: Some(EventOrigin::Import),
                ..Play::new(tid(k), fts + k as i64 * 200_000 + 200_000, EventType::Complete, Some(200_000))
            });
        }
        // Future timestamped playlist (added at `t_cut + HOUR_MS`).
        future_input.playlists.push((0..16u128).map(tid).collect());
        for k in 0..16u128 {
            future_input.playlist_entries.push((tid(k), t_cut + HOUR_MS));
        }
        // Untimestamped final-snapshot playlist (must never leak into past).
        future_input.playlists.push((0..16u128).rev().map(tid).collect());
        // Future likes on tracks played in prefix.
        for k in 0..16u128 {
            future_input.like_times.push((tid(k), t_cut + 2 * HOUR_MS));
        }

        let mut future_trace = Vec::new();
        replay_core(&cat, &future_input, model_input(&idx), &[], &HashSet::new(), Some(&mut future_trace));
        let past_of_future: Vec<TraceStep> = future_trace.iter().filter(|s| s.ts < t_cut).cloned().collect();
        assert_eq!(past_of_future, prefix_trace, "future events/playlists/likes/imports must not alter past predictions");
        // Verify that AFTER the future passive sessions complete, causal
        // `Listening` DOES activate (confirming we did not simply disable it).
        assert!(
            future_trace.iter().any(|s| s.ts >= t_cut && s.p_bg > 0.0),
            "causal Listening must activate once >= EXPLICIT_SESSIONS passive sessions have completed"
        );

        // Verify that a past timestamped playlist and past import DO populate
        // `F_PGRAPH` strictly for starts after their timestamp.
        let mut with_past_pl = prefix_input.clone();
        with_past_pl.playlists.push(vec![tid(0), tid(1), tid(2), tid(3)]);
        for k in 0..4u128 {
            with_past_pl.playlist_entries.push((tid(k), T0 - DAY_MS));
        }
        let mut pl_trace = Vec::new();
        replay_core(&cat, &with_past_pl, model_input(&idx), &[], &HashSet::new(), Some(&mut pl_trace));
        assert!(
            pl_trace.iter().any(|s| s.pgraph_weight > 0.0),
            "past timestamped playlist must take effect causally in F_PGRAPH"
        );
    }

    /// Unified `skip_ended` (CR-05): skipping a 25 s short track at 20 s
    /// (80% heard — its outro) is a `Late` skip, NOT an `Early` skip, in both
    /// `replay_with` (splits & skip AUC) and `UserModel::build`.
    #[test]
    fn short_track_outro_skip_is_unified_across_model_and_replay() {
        const T0: UnixMs = 20_000 * DAY_MS - 2 * DAY_MS;
        let cat = Catalog::new([
            info(0, &[0], Some(0)).with_duration(Some(200_000)),
            info(1, &[1], Some(1)).with_duration(Some(25_000)),
            info(2, &[2], Some(2)).with_duration(Some(200_000)),
        ]);
        let idx = VectorIndex::new();
        let events = vec![
            Play { origin: Some(EventOrigin::Manual), ..Play::new(tid(0), T0, EventType::Start, Some(0)) },
            Play::new(tid(0), T0 + 200_000, EventType::Complete, Some(200_000)),
            // Short 25 s track skipped at 20 s (80% heard -> Late, NOT Early).
            Play { origin: Some(EventOrigin::Manual), ..Play::new(tid(1), T0 + 201_000, EventType::Start, Some(0)) },
            Play::new(tid(1), T0 + 221_000, EventType::Skip, Some(20_000)),
            // Normal 200 s track skipped at 10 s -> Early.
            Play { origin: Some(EventOrigin::Manual), ..Play::new(tid(2), T0 + 222_000, EventType::Start, Some(0)) },
            Play::new(tid(2), T0 + 232_000, EventType::Skip, Some(10_000)),
        ];
        let history = TasteInput { events, ..TasteInput::default() };
        let r = replay(&cat, &history, model_input(&idx));
        // Track 1 (short outro skip -> Late) counts as "listened", while track 2 (Early) does not.
        assert_eq!(r.get("all", "learned").n, 2);
        assert_eq!(r.get("listened", "learned").n, 1, "short track outro skip must be classified as Late (listened), not Early");
        let m = UserModel::build(&cat, &history, model_input(&idx), T0 + 300_000);
        assert_eq!(m.tracks[1].early, 0, "short track outro skip must not count as early in UserModel");
        assert_eq!(m.tracks[1].late, 1, "short track outro skip must count as late in UserModel");
        assert_eq!(m.tracks[2].early, 1);
    }
}
