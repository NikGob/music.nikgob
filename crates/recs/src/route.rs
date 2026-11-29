//! Geodesic audio routes («Звуковой маршрут» A → B) and energy-descending
//! sleep ramps («Плавно ко сну»).
//!
//! Both run purely over the in-memory [`Recs`] snapshot (bliss vectors, DJ
//! tempo/harmony cost, taste affinity and artist diversity) with zero I/O.

use std::collections::HashSet;

use nikgob_core::model::TrackId;

use crate::analysis::{DIM, Vector};
use crate::index::euclid;
use crate::mood::Axes;
use crate::pick::{Dj, Recs, dj_cost};

/// Default length of a Sonic Route (including start and end).
pub const DEFAULT_ROUTE_LEN: usize = 10;
/// Minimum and maximum Sonic Route lengths.
pub const MIN_ROUTE_LEN: usize = 4;
pub const MAX_ROUTE_LEN: usize = 20;

/// Typical track duration assumed when a catalog entry lacks duration metadata
/// (3 minutes 30 seconds).
const FALLBACK_TRACK_MS: u64 = 210_000;

/// Builds a smooth geodesic bridge of `steps` tracks from `start` to `end`
/// through the normalized sound space (bliss features + DJ tempo/harmony
/// continuity + artist spacing + user taste).
///
/// Always starts with `start` and finishes with `end` (when `start != end`).
/// Falls back gracefully when either endpoint lacks a sound vector.
pub fn sonic_route(recs: &Recs<'_>, start: TrackId, end: TrackId, steps: usize) -> Vec<TrackId> {
    if start == end {
        return vec![start];
    }
    let steps = steps.clamp(MIN_ROUTE_LEN, MAX_ROUTE_LEN);
    let inner_count = steps.saturating_sub(2);
    if inner_count == 0 {
        return vec![start, end];
    }

    let v_start = recs.embedded(start);
    let v_end = recs.embedded(end);

    let mut used: HashSet<TrackId> = HashSet::with_capacity(steps);
    used.insert(start);
    used.insert(end);
    let mut used_songs: HashSet<TrackId> = HashSet::with_capacity(steps);
    for id in [start, end] {
        if let Some(pos) = recs.catalog.position(id) {
            if let Some(song) = recs.info(pos).song {
                used_songs.insert(song);
            }
        }
    }

    // Gather eligible intermediate catalog indices.
    let candidates: Vec<usize> = (0..recs.catalog.len())
        .filter(|&i| {
            let info = recs.info(i);
            if used.contains(&info.id) || info.song.is_some_and(|s| used_songs.contains(&s)) {
                return false;
            }
            !recs.blocked(i)
        })
        .collect();

    if candidates.is_empty() {
        return vec![start, end];
    }

    let mut path: Vec<TrackId> = Vec::with_capacity(steps);
    path.push(start);

    let mut recent_artists: Vec<Vec<nikgob_core::model::ArtistId>> = Vec::with_capacity(steps);
    if let Some(pos) = recs.catalog.position(start) {
        recent_artists.push(recs.info(pos).artists.clone());
    }
    let end_artists: Vec<nikgob_core::model::ArtistId> = recs
        .catalog
        .position(end)
        .map(|p| recs.info(p).artists.clone())
        .unwrap_or_default();

    let mut prev_id = start;
    let mut prev_vec = v_start;
    let mut prev_dj = recs.index.get(start).map(Dj::of);
    let end_dj = recs.index.get(end).map(Dj::of);

    // Typical chord distance between start and end for normalization.
    let span = match (v_start, v_end) {
        (Some(a), Some(b)) => euclid(&a, &b).max(0.5),
        _ => 4.0,
    };

    for step in 1..=inner_count {
        let frac = step as f32 / (inner_count + 1) as f32;
        let target: Option<Vector> = match (v_start, v_end) {
            (Some(a), Some(b)) => {
                let mut v = [0.0; DIM];
                for k in 0..DIM {
                    v[k] = a[k] * (1.0 - frac) + b[k] * frac;
                }
                Some(v)
            }
            (Some(a), None) => Some(a),
            (None, Some(b)) => Some(b),
            (None, None) => None,
        };

        let is_last_inner = step == inner_count;
        let mut best: Option<(usize, f32)> = None;

        for &i in &candidates {
            let info = recs.info(i);
            if used.contains(&info.id) || info.song.is_some_and(|s| used_songs.contains(&s)) {
                continue;
            }
            let cand_vec = recs.embedded(info.id);
            let cand_dj = recs.index.get(info.id).map(Dj::of);

            // 1. Geodesic closeness to interpolated target vector.
            let target_cost = match (target, cand_vec) {
                (Some(t), Some(c)) => euclid(&t, &c) / span,
                (Some(_), None) => 1.35,
                (None, _) => 0.5,
            };

            // 2. Smooth step from previous track (+ step into `end` on the final bridge track).
            let step_cost = match (prev_vec, cand_vec) {
                (Some(p), Some(c)) => euclid(&p, &c) / span,
                _ => {
                    let shares_artist = recent_artists
                        .last()
                        .is_some_and(|ra| info.artists.iter().any(|a| ra.contains(a)));
                    if shares_artist { 0.45 } else { 0.9 }
                }
            };
            let end_step_cost = if is_last_inner {
                match (v_end, cand_vec) {
                    (Some(e), Some(c)) => 0.45 * (euclid(&e, &c) / span),
                    _ => 0.0,
                }
            } else {
                0.0
            };

            // 3. DJ tempo & harmony transition smoothness.
            let dj = match (prev_dj, cand_dj) {
                (Some(a), Some(b)) => dj_cost(&a, &b),
                _ => 0.0,
            } + if is_last_inner {
                match (cand_dj, end_dj) {
                    (Some(a), Some(b)) => 0.5 * dj_cost(&a, &b),
                    _ => 0.0,
                }
            } else {
                0.0
            };

            // 4. Artist diversity penalty (avoid back-to-back or tight repeats).
            let window_start = recent_artists.len().saturating_sub(2);
            let repeat_artist = recent_artists[window_start..]
                .iter()
                .any(|ra| info.artists.iter().any(|a| ra.contains(a)));
            let clashes_end = is_last_inner && info.artists.iter().any(|a| end_artists.contains(a));
            let artist_penalty = if repeat_artist { 0.65 } else { 0.0 } + if clashes_end { 0.35 } else { 0.0 };

            // 5. Mild taste pull so familiar/loved tracks win ties cleanly.
            let aff = recs.taste.affinity_at(i).clamp(-1.0, 2.0);
            let taste_bonus = -0.14 * aff.max(0.0);

            // 6. Neural embedding cosine continuity when model embeddings exist.
            let emb_cost = match (recs.index.embedding(prev_id), recs.index.embedding(info.id)) {
                (Some(a), Some(b)) => 0.25 * (1.0 - a.cosine(&b)).clamp(0.0, 2.0),
                _ => 0.0,
            };

            let total_cost = 1.15 * target_cost
                + 0.75 * step_cost
                + end_step_cost
                + 0.35 * dj
                + artist_penalty
                + emb_cost
                + taste_bonus;

            if best.is_none_or(|(_, best_cost)| total_cost < best_cost) {
                best = Some((i, total_cost));
            }
        }

        let Some((chosen_idx, _)) = best else { break };
        let chosen = recs.info(chosen_idx);
        path.push(chosen.id);
        used.insert(chosen.id);
        if let Some(song) = chosen.song {
            used_songs.insert(song);
        }
        recent_artists.push(chosen.artists.clone());
        prev_id = chosen.id;
        prev_vec = recs.embedded(chosen.id);
        prev_dj = recs.index.get(chosen.id).map(Dj::of);
    }

    path.push(end);
    path
}

/// Builds a sleep-ramp track list («Плавно ко сну») whose target energy and
/// tempo descend smoothly from `start`'s energy down toward the calmest
/// ambient tracks in the library over `duration_ms`.
///
/// `durations` provides optional track durations in ms so the list fills the
/// timer window without overshooting wildly. Returns only the upcoming tracks
/// (never includes `start` itself).
pub fn sleep_ramp<F>(
    recs: &Recs<'_>,
    start: Option<TrackId>,
    duration_ms: u64,
    duration_of: F,
) -> Vec<TrackId>
where
    F: Fn(TrackId) -> Option<u64>,
{
    let target_ms = duration_ms.max(60_000);
    // Estimate how many tracks we need (add a small safety margin so playback
    // never runs out before the sleep timer pauses).
    let est_tracks = ((target_ms / FALLBACK_TRACK_MS) as usize + 3).clamp(4, 36);

    let mut used: HashSet<TrackId> = HashSet::with_capacity(est_tracks + 2);
    let mut used_songs: HashSet<TrackId> = HashSet::with_capacity(est_tracks + 2);
    if let Some(s) = start {
        used.insert(s);
        if let Some(pos) = recs.catalog.position(s) {
            if let Some(song) = recs.info(pos).song {
                used_songs.insert(song);
            }
        }
    }

    // Precompute axes for every eligible candidate.
    struct Cand {
        idx: usize,
        id: TrackId,
        axes: Option<Axes>,
        dj: Option<Dj>,
        bg: bool,
    }

    let mut cands: Vec<Cand> = Vec::new();
    let mut min_energy = f32::INFINITY;
    for i in 0..recs.catalog.len() {
        let info = recs.info(i);
        if used.contains(&info.id) || info.song.is_some_and(|s| used_songs.contains(&s)) || recs.blocked(i) {
            continue;
        }
        let raw = recs.index.get(info.id);
        let axes = raw.map(|v| Axes::of(&recs.norm.z(v)));
        if let Some(a) = axes {
            min_energy = min_energy.min(a.energy);
        }
        cands.push(Cand {
            idx: i,
            id: info.id,
            axes,
            dj: raw.map(Dj::of),
            bg: recs.suits_background(i),
        });
    }
    if cands.is_empty() {
        return Vec::new();
    }

    let floor_energy = if min_energy.is_finite() { min_energy.clamp(-2.5, -0.5) } else { -1.2 };
    let start_axes = start
        .and_then(|s| recs.index.get(s))
        .map(|v| Axes::of(&recs.norm.z(v)));
    let start_energy = start_axes.map_or(0.2, |a| a.energy.max(floor_energy + 0.4));

    let mut prev_dj = start.and_then(|s| recs.index.get(s)).map(Dj::of);
    let mut recent_artists: Vec<Vec<nikgob_core::model::ArtistId>> = Vec::new();
    if let Some(pos) = start.and_then(|s| recs.catalog.position(s)) {
        recent_artists.push(recs.info(pos).artists.clone());
    }

    let mut out = Vec::with_capacity(est_tracks);
    let mut filled_ms = 0u64;

    for step in 0..est_tracks {
        if filled_ms >= target_ms + 120_000 && out.len() >= 3 {
            break;
        }
        // Smooth ease-out descent from start_energy down to floor_energy.
        let progress = ((step + 1) as f32 / est_tracks as f32).clamp(0.0, 1.0);
        let desired_energy = start_energy + (floor_energy - start_energy) * progress.powf(0.85);
        // Steadiness grows toward the end (avoid sudden loud drops before sleep).
        let want_steady = 0.25 + 0.65 * progress;

        let mut best: Option<(usize, f32)> = None;
        for (ci, c) in cands.iter().enumerate() {
            let info = recs.info(c.idx);
            if used.contains(&c.id) || info.song.is_some_and(|s| used_songs.contains(&s)) {
                continue;
            }
            let energy_cost = match c.axes {
                Some(a) => {
                    // Penalize tracks much louder/more energetic than the curve more heavily
                    // than slightly calmer ones so sleep never jolts awake.
                    let diff = a.energy - desired_energy;
                    let energy_err = if diff > 0.0 { diff * 1.4 } else { -diff * 0.85 };
                    let steady_bonus = -want_steady * a.steadiness.clamp(-1.5, 1.5) * 0.28;
                    energy_err + steady_bonus
                }
                None => 0.9,
            };
            let bg_bonus = if c.bg { -0.25 * progress } else { 0.0 };
            let dj = match (prev_dj, c.dj) {
                (Some(a), Some(b)) => 0.35 * dj_cost(&a, &b),
                _ => 0.0,
            };
            let window_start = recent_artists.len().saturating_sub(2);
            let repeat_artist = recent_artists[window_start..]
                .iter()
                .any(|ra| info.artists.iter().any(|a| ra.contains(a)));
            let artist_penalty = if repeat_artist { 0.7 } else { 0.0 };
            let aff = recs.taste.affinity_at(c.idx).clamp(-1.0, 2.0);
            let taste_bonus = -0.15 * aff.max(0.0);

            let score = energy_cost + bg_bonus + dj + artist_penalty + taste_bonus;
            if best.is_none_or(|(_, b)| score < b) {
                best = Some((ci, score));
            }
        }
        let Some((ci, _)) = best else { break };
        let chosen = &cands[ci];
        let info = recs.info(chosen.idx);
        out.push(chosen.id);
        used.insert(chosen.id);
        if let Some(song) = info.song {
            used_songs.insert(song);
        }
        recent_artists.push(info.artists.clone());
        prev_dj = chosen.dj;
        filled_ms += duration_of(chosen.id).unwrap_or(FALLBACK_TRACK_MS);
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::DIM;
    use crate::index::VectorIndex;
    use crate::taste::{Catalog, DAY_MS, Taste, TasteInput};
    use crate::test_util::{info, tid};

    fn make_vec(energy: f32) -> Vector {
        let mut v = [0.0; DIM];
        // Fill tempo, ZCR, centroid, loudness so Axes::energy tracks `energy`.
        v[0] = energy;
        v[1] = energy;
        v[2] = energy;
        v[8] = energy;
        v
    }

    #[test]
    fn sonic_route_bridges_monotonically_between_endpoints() {
        let tracks: Vec<_> = (1..=12).map(|i| info(i, &[i as u32], Some(i))).collect();
        let catalog = Catalog::new(tracks);
        let taste = Taste::build(&catalog, &TasteInput::default(), 10 * DAY_MS);
        let mut idx = VectorIndex::new();
        for i in 1..=12u128 {
            // Linear energy spectrum from -1.0 (track 1) to +1.0 (track 12).
            let e = -1.0 + 2.0 * (i as f32 - 1.0) / 11.0;
            idx.insert(tid(i), make_vec(e));
        }
        let recs = Recs::new(&catalog, &taste, &idx);
        let route = sonic_route(&recs, tid(12), tid(1), 6);
        assert_eq!(route.len(), 6);
        assert_eq!(route.first(), Some(&tid(12)));
        assert_eq!(route.last(), Some(&tid(1)));
        // All tracks unique.
        let uniq: HashSet<_> = route.iter().copied().collect();
        assert_eq!(uniq.len(), 6);
        // Intermediate energies should generally descend from high to low.
        let energies: Vec<f32> = route.iter().map(|id| idx.get(*id).unwrap()[0]).collect();
        assert!(energies[1] > energies[4], "route should step from high to low energy: {energies:?}");
    }

    #[test]
    fn sleep_ramp_descends_toward_calmest_tracks() {
        let tracks: Vec<_> = (1..=10).map(|i| info(i, &[i as u32], Some(i))).collect();
        let catalog = Catalog::new(tracks);
        let taste = Taste::build(&catalog, &TasteInput::default(), 10 * DAY_MS);
        let mut idx = VectorIndex::new();
        for i in 1..=10u128 {
            let e = -1.0 + 2.0 * (i as f32 - 1.0) / 9.0;
            idx.insert(tid(i), make_vec(e));
        }
        let recs = Recs::new(&catalog, &taste, &idx);
        let ramp = sleep_ramp(&recs, Some(tid(10)), 18 * 60_000, |_| Some(180_000));
        assert!(ramp.len() >= 4, "ramp should cover the sleep duration: {ramp:?}");
        assert!(!ramp.contains(&tid(10)), "should not repeat the currently playing track");
        let first_e = idx.get(ramp[0]).unwrap()[0];
        let last_e = idx.get(*ramp.last().unwrap()).unwrap()[0];
        assert!(first_e > last_e, "sleep ramp must descend in energy: first={first_e}, last={last_e}");
    }

    #[test]
    fn sleep_ramp_honors_local_only() {
        let tracks: Vec<_> = (1..=10)
            .map(|i| {
                // Odd tracks are local files; even tracks are stream-only.
                info(i, &[i as u32], Some(i)).with_local(i % 2 == 1)
            })
            .collect();
        let catalog = Catalog::new(tracks);
        let taste = Taste::build(&catalog, &TasteInput::default(), 10 * DAY_MS);
        let mut idx = VectorIndex::new();
        for i in 1..=10u128 {
            let e = -1.0 + 2.0 * (i as f32 - 1.0) / 9.0;
            idx.insert(tid(i), make_vec(e));
        }
        let recs = Recs::new(&catalog, &taste, &idx).local_only(true);
        let ramp = sleep_ramp(&recs, Some(tid(9)), 15 * 60_000, |_| Some(180_000));
        assert!(!ramp.is_empty());
        for id in &ramp {
            let pos = catalog.position(*id).unwrap();
            assert!(catalog.tracks()[pos].local, "sleep_ramp picked non-local track under local_only");
        }
    }
}
