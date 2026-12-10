//! Pure seed-policy decision logic (no librqbit types, easy to test).

use std::cmp::Ordering;
use std::time::Duration;

const GIB: u64 = 1024 * 1024 * 1024;

/// The subset of the client config that drives seeding decisions.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolicyConfig {
    pub no_seed: bool,
    /// Uploaded / selected bytes at which to stop; 0 = no limit.
    pub seed_ratio: f32,
    /// Seed at most this many days after completion; 0 = no limit.
    pub seed_days: u32,
    /// Cap on bytes uploaded by all held torrents together; 0 = none.
    pub seed_limit_gb: u32,
    /// Maximum completed torrents actively seeding at once; 0 = unlimited.
    pub max_active_seeds: usize,
}

/// One torrent as seen by the policy.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PolicyItem {
    pub id: u64,
    /// Selected files are fully downloaded (and the torrent is healthy).
    pub complete: bool,
    /// Torrent is currently live (actively downloading or seeding).
    pub live: bool,
    /// Paused automatically by the active-seed cap (never set for user pauses).
    pub auto_paused: bool,
    /// Selected bytes.
    pub total: u64,
    /// Bytes uploaded over the torrent's lifetime (persisted across restarts).
    pub uploaded: u64,
    /// Time since completion, if known.
    pub completed_age: Option<Duration>,
}

/// Seed-slot transitions needed to keep at most `max_active_seeds` completed
/// torrents actively seeding at once.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeedSlotActions {
    /// Live completed seeds to pause and mark `auto_paused = true`.
    pub pause: Vec<u64>,
    /// Auto-paused completed seeds to resume and clear `auto_paused = false`.
    pub resume: Vec<u64>,
}

/// Ids of torrents that should stop seeding (be removed from the session).
///
/// Only complete torrents are ever returned (including auto-paused ones so
/// they still age out under `seed_days`, `seed_limit_gb`, or `no_seed`). The
/// total-GB cap sums uploads of every held torrent; once reached, all complete
/// ones are stopped.
pub fn torrents_to_stop(items: &[PolicyItem], cfg: &PolicyConfig) -> Vec<u64> {
    let cap = u64::from(cfg.seed_limit_gb) * GIB;
    let over_cap = cap > 0 && items.iter().map(|i| i.uploaded).sum::<u64>() >= cap;
    let max_age = Duration::from_secs(u64::from(cfg.seed_days) * 86_400);

    items
        .iter()
        .filter(|i| i.complete)
        .filter(|i| {
            cfg.no_seed
                || over_cap
                || (cfg.seed_ratio > 0.0
                    && i.total > 0
                    && i.uploaded as f64 >= f64::from(cfg.seed_ratio) * i.total as f64)
                || (cfg.seed_days > 0 && i.completed_age.is_some_and(|age| age >= max_age))
        })
        .map(|i| i.id)
        .collect()
}

fn seed_ratio(item: &PolicyItem) -> f64 {
    if item.total == 0 {
        f64::INFINITY
    } else {
        item.uploaded as f64 / item.total as f64
    }
}

fn cmp_seed_priority(a: &PolicyItem, b: &PolicyItem) -> Ordering {
    let age_a = a.completed_age.unwrap_or(Duration::MAX);
    let age_b = b.completed_age.unwrap_or(Duration::MAX);
    age_a
        .cmp(&age_b)
        .then_with(|| seed_ratio(a).total_cmp(&seed_ratio(b)))
        .then_with(|| a.id.cmp(&b.id))
}

/// Decides which live completed seeds to auto-pause and which auto-paused seeds
/// to resume so at most `max_active_seeds` completed torrents seed at once.
///
/// - Incomplete torrents (`!complete`) are never paused or resumed.
/// - User-paused completed torrents (`!live && !auto_paused`) are never
///   auto-resumed.
/// - `max_active_seeds == 0` means unlimited: nothing is paused, and any
///   previously auto-paused seeds are resumed.
/// - Priority favours the most recently completed torrents, then lowest upload
///   ratio, with a deterministic tie-break by id.
pub fn seeds_to_pause_and_resume(
    items: &[PolicyItem],
    max_active_seeds: usize,
) -> SeedSlotActions {
    let mut live_seeds: Vec<&PolicyItem> = items.iter().filter(|i| i.complete && i.live).collect();
    let mut auto_paused: Vec<&PolicyItem> = items
        .iter()
        .filter(|i| i.complete && !i.live && i.auto_paused)
        .collect();

    if max_active_seeds == 0 {
        auto_paused.sort_by(|a, b| cmp_seed_priority(a, b));
        return SeedSlotActions {
            pause: Vec::new(),
            resume: auto_paused.into_iter().map(|i| i.id).collect(),
        };
    }

    if live_seeds.len() > max_active_seeds {
        live_seeds.sort_by(|a, b| cmp_seed_priority(a, b));
        let pause = live_seeds[max_active_seeds..]
            .iter()
            .map(|i| i.id)
            .collect();
        return SeedSlotActions {
            pause,
            resume: Vec::new(),
        };
    }

    let free_slots = max_active_seeds - live_seeds.len();
    if free_slots > 0 && !auto_paused.is_empty() {
        auto_paused.sort_by(|a, b| cmp_seed_priority(a, b));
        let resume = auto_paused
            .into_iter()
            .take(free_slots)
            .map(|i| i.id)
            .collect();
        return SeedSlotActions {
            pause: Vec::new(),
            resume,
        };
    }

    SeedSlotActions::default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const OFF: PolicyConfig = PolicyConfig {
        no_seed: false,
        seed_ratio: 0.0,
        seed_days: 0,
        seed_limit_gb: 0,
        max_active_seeds: 0,
    };

    fn item(id: u64) -> PolicyItem {
        PolicyItem {
            id,
            complete: true,
            live: true,
            auto_paused: false,
            total: 1000,
            uploaded: 0,
            completed_age: Some(Duration::from_secs(10)),
        }
    }

    #[test]
    fn everything_off_stops_nothing() {
        assert!(torrents_to_stop(&[item(1), item(2)], &OFF).is_empty());
    }

    #[test]
    fn no_seed_stops_only_complete() {
        let cfg = PolicyConfig {
            no_seed: true,
            ..OFF
        };
        let mut downloading = item(2);
        downloading.complete = false;
        assert_eq!(torrents_to_stop(&[item(1), downloading], &cfg), vec![1]);
    }

    #[test]
    fn ratio_threshold() {
        let cfg = PolicyConfig {
            seed_ratio: 1.5,
            ..OFF
        };
        let mut a = item(1);
        a.uploaded = 1499;
        let mut b = item(2);
        b.uploaded = 1500;
        assert_eq!(torrents_to_stop(&[a, b], &cfg), vec![2]);
    }

    #[test]
    fn ratio_ignores_empty_selection() {
        let cfg = PolicyConfig {
            seed_ratio: 1.0,
            ..OFF
        };
        let mut a = item(1);
        a.total = 0;
        assert!(torrents_to_stop(&[a], &cfg).is_empty());
    }

    #[test]
    fn days_threshold_and_unknown_age() {
        let cfg = PolicyConfig {
            seed_days: 2,
            ..OFF
        };
        let mut old = item(1);
        old.completed_age = Some(Duration::from_secs(2 * 86_400));
        let mut young = item(2);
        young.completed_age = Some(Duration::from_secs(86_400));
        let mut unknown = item(3);
        unknown.completed_age = None;
        assert_eq!(torrents_to_stop(&[old, young, unknown], &cfg), vec![1]);
    }

    #[test]
    fn total_cap_counts_incomplete_uploads_but_stops_only_complete() {
        let cfg = PolicyConfig {
            seed_limit_gb: 1,
            ..OFF
        };
        let mut a = item(1);
        a.uploaded = GIB / 2;
        let mut b = item(2);
        b.complete = false;
        b.uploaded = GIB / 2;
        let c = item(3);
        assert_eq!(torrents_to_stop(&[a, b, c], &cfg), vec![1, 3]);
    }

    #[test]
    fn under_total_cap_keeps_all() {
        let cfg = PolicyConfig {
            seed_limit_gb: 1,
            ..OFF
        };
        let mut a = item(1);
        a.uploaded = GIB - 1;
        assert!(torrents_to_stop(&[a], &cfg).is_empty());
    }

    #[test]
    fn auto_paused_seeds_still_age_out_in_torrents_to_stop() {
        let mut aged = item(1);
        aged.live = false;
        aged.auto_paused = true;
        aged.completed_age = Some(Duration::from_secs(3 * 86_400));

        let mut fresh = item(2);
        fresh.live = false;
        fresh.auto_paused = true;
        fresh.completed_age = Some(Duration::from_secs(86_400));

        assert_eq!(
            torrents_to_stop(
                &[aged, fresh],
                &PolicyConfig {
                    seed_days: 2,
                    ..OFF
                }
            ),
            vec![1]
        );
        assert_eq!(
            torrents_to_stop(
                &[aged, fresh],
                &PolicyConfig {
                    no_seed: true,
                    ..OFF
                }
            ),
            vec![1, 2]
        );
        let mut capped = fresh;
        capped.uploaded = GIB;
        assert_eq!(
            torrents_to_stop(
                &[aged, capped],
                &PolicyConfig {
                    seed_limit_gb: 1,
                    ..OFF
                }
            ),
            vec![1, 2]
        );
    }

    #[test]
    fn seed_slots_unlimited_pauses_nothing_and_resumes_only_auto_paused() {
        let live = item(1);
        let mut auto_old = item(2);
        auto_old.live = false;
        auto_old.auto_paused = true;
        auto_old.completed_age = Some(Duration::from_secs(100));
        let mut auto_new = item(3);
        auto_new.live = false;
        auto_new.auto_paused = true;
        auto_new.completed_age = Some(Duration::from_secs(20));
        let mut user_paused = item(4);
        user_paused.live = false;
        user_paused.auto_paused = false;
        let mut downloading = item(5);
        downloading.complete = false;
        downloading.live = false;
        downloading.auto_paused = true;

        let actions = seeds_to_pause_and_resume(&[live, auto_old, auto_new, user_paused, downloading], 0);
        assert!(actions.pause.is_empty());
        assert_eq!(actions.resume, vec![3, 2]);
    }

    #[test]
    fn seed_slots_never_pauses_incomplete_torrents() {
        let mut dl1 = item(1);
        dl1.complete = false;
        let mut dl2 = item(2);
        dl2.complete = false;
        let seed = item(3);

        let actions = seeds_to_pause_and_resume(&[dl1, dl2, seed], 1);
        assert_eq!(actions, SeedSlotActions::default());
    }

    #[test]
    fn seed_slots_pauses_excess_prioritizing_recent_then_ratio_then_id() {
        let mut newest = item(10);
        newest.completed_age = Some(Duration::from_secs(5));
        newest.uploaded = 900;

        let mut tie_low_ratio = item(8);
        tie_low_ratio.completed_age = Some(Duration::from_secs(30));
        tie_low_ratio.uploaded = 100;

        let mut tie_same_ratio_low_id = item(3);
        tie_same_ratio_low_id.completed_age = Some(Duration::from_secs(30));
        tie_same_ratio_low_id.uploaded = 500;

        let mut tie_same_ratio_high_id = item(7);
        tie_same_ratio_high_id.completed_age = Some(Duration::from_secs(30));
        tie_same_ratio_high_id.uploaded = 500;

        let mut unknown_age = item(1);
        unknown_age.completed_age = None;

        let mut empty_total = item(2);
        empty_total.completed_age = Some(Duration::from_secs(30));
        empty_total.total = 0;

        let items = [
            unknown_age,
            empty_total,
            tie_same_ratio_high_id,
            tie_low_ratio,
            newest,
            tie_same_ratio_low_id,
        ];
        // Top 3 kept: newest (10), tie_low_ratio (8), tie_same_ratio_low_id (3).
        // Excess paused in priority order: tie_same_ratio_high_id (7), empty_total (2), unknown_age (1).
        let actions = seeds_to_pause_and_resume(&items, 3);
        assert_eq!(actions.pause, vec![7, 2, 1]);
        assert!(actions.resume.is_empty());
    }

    #[test]
    fn seed_slots_resumes_auto_paused_when_slots_open_and_ignores_user_paused() {
        let live = item(1);

        let mut user_paused = item(2);
        user_paused.live = false;
        user_paused.auto_paused = false;
        user_paused.completed_age = Some(Duration::from_secs(1));

        let mut auto_recent = item(3);
        auto_recent.live = false;
        auto_recent.auto_paused = true;
        auto_recent.completed_age = Some(Duration::from_secs(20));

        let mut auto_low_ratio = item(4);
        auto_low_ratio.live = false;
        auto_low_ratio.auto_paused = true;
        auto_low_ratio.completed_age = Some(Duration::from_secs(50));
        auto_low_ratio.uploaded = 100;

        let mut auto_high_ratio = item(5);
        auto_high_ratio.live = false;
        auto_high_ratio.auto_paused = true;
        auto_high_ratio.completed_age = Some(Duration::from_secs(50));
        auto_high_ratio.uploaded = 800;

        let actions = seeds_to_pause_and_resume(
            &[live, user_paused, auto_high_ratio, auto_recent, auto_low_ratio],
            3,
        );
        assert!(actions.pause.is_empty());
        assert_eq!(actions.resume, vec![3, 4]);
    }

    #[test]
    fn seed_slots_exact_cap_does_not_churn() {
        let mut live1 = item(1);
        live1.completed_age = Some(Duration::from_secs(200));
        live1.uploaded = 900;

        let mut live2 = item(2);
        live2.completed_age = Some(Duration::from_secs(300));
        live2.uploaded = 800;

        let mut waiting = item(3);
        waiting.live = false;
        waiting.auto_paused = true;
        waiting.completed_age = Some(Duration::from_secs(10));
        waiting.uploaded = 0;

        assert_eq!(
            seeds_to_pause_and_resume(&[live1, live2, waiting], 2),
            SeedSlotActions::default()
        );
    }

    #[test]
    fn seed_slots_rotate_after_active_seed_removed() {
        let mut items: Vec<PolicyItem> = (1..=5)
            .map(|id| {
                let mut it = item(id);
                it.completed_age = Some(Duration::from_secs(id * 10));
                it
            })
            .collect();

        let first = seeds_to_pause_and_resume(&items, 3);
        assert_eq!(first.pause, vec![4, 5]);
        assert!(first.resume.is_empty());

        for id in &first.pause {
            let it = items.iter_mut().find(|i| i.id == *id).unwrap();
            it.live = false;
            it.auto_paused = true;
        }
        // Remove active seed #1 (e.g. ratio reached).
        items.retain(|i| i.id != 1);

        let next = seeds_to_pause_and_resume(&items, 3);
        assert!(next.pause.is_empty());
        assert_eq!(next.resume, vec![4]);
    }
}
