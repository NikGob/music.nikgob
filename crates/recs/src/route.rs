//! Energy-descending sleep ramps («Плавно ко сну»).
//!
//! Runs purely over the in-memory [`Recs`] snapshot (bliss vectors, DJ
//! tempo/harmony cost, taste affinity and artist diversity) with zero I/O.

use std::collections::HashSet;

use nikgob_core::model::TrackId;

use crate::mood::Axes;
use crate::pick::{Dj, Recs, dj_cost};

/// Typical track duration assumed when a catalog entry lacks duration metadata
/// (3 minutes 30 seconds).
const FALLBACK_TRACK_MS: u64 = 210_000;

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
    use crate::analysis::{DIM, Vector};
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
