//! How new music is received: every new track
//! of a service that started from a mix, a radio or «Новое для тебя» and
//! how it ended, kept as a short log ([`NewLog`], the library's cache keeps
//! it) and read four ways.
//!
//! * **Taste profiles**. Each event keeps the key of the
//!   profile it was heard for ([`NewEvent::profile`]; a log of an older
//!   [`NOVELTY_VERSION`] has them told again from its sounds,
//!   [`NewLog::upgrade`]). A complete is `α + 1` of its profile, an early
//!   skip `β + 1`, from `Beta(2, 14)` (about an eighth new); a background
//!   profile starts from `Beta(2, 18)` and a song heard out in the
//!   background counts half (heard out, not listened to). The share of new
//!   music of a mix is drawn from it (Thompson), between [`MIN_SHARE`] and
//!   [`MAX_SHARE`] (every fifth at most, as «С новым» always said): it
//!   grows where the new is heard out and shrinks where it is skipped.
//! * **Sources.** The same counts per source of discovery, `Beta(completes
//!   + 1, early skips + 1)`; a pass gives each source the share of its
//!   requests its draw says ([`NewLog::source_shares`]).
//! * **Artists.** An early skip of a new song puts its artist
//!   [`ARTIST_PENALTY`] lower for a week; two in a month keep the artist
//!   out of new music for the month.
//! * **«Оставить у себя».** A new song played to the end twice (or liked)
//!   is offered once to be kept: a like, which downloads it.

use std::collections::{BTreeMap, HashSet};

use nikgob_core::model::{TrackId, UnixMs};
use serde::{Deserialize, Serialize};

use crate::analysis::Vector;
use crate::rng::Rng;
use crate::taste::DAY_MS;

/// The prior of a profile's appetite: about an eighth new…
pub const PRIOR: (f32, f32) = (2.0, 14.0);
/// …of a background profile's, about a tenth; a song heard out in the
/// background counts this much.
pub const BG_PRIOR: (f32, f32) = (2.0, 18.0);
pub const BG_COMPLETE: f32 = 0.5;
/// The log keyed by the taste profiles.
pub const NOVELTY_VERSION: u32 = 1;
pub const MIN_SHARE: f32 = 0.05;
pub const MAX_SHARE: f32 = 0.2;
/// An early skip of a new song: its artist this much lower…
pub const ARTIST_PENALTY: f32 = 0.5;
/// …for this long;
pub const PENALTY_MS: i64 = 7 * DAY_MS;
/// two of them within this long keep the artist out.
pub const BAN_MS: i64 = 30 * DAY_MS;
/// Completes of a new song before it is offered to keep.
pub const KEEP_AFTER: u32 = 2;
/// How far a library song's finds are to be trusted starts from
/// `Beta(3, 1)` ([`NewLog::seed_trust`])…
pub const SEED_PRIOR: (f32, f32) = (3.0, 1.0);
/// …and an event keeps this many of the songs that found it.
pub const SEEDS_KEPT: usize = 3;
/// Negative weight of a late skip (< 50% heard) in novelty feedback.
pub const LATE_WEIGHT: f32 = 0.5;
/// Half-life for exponential decay of novelty events (`appetite`, `sources`, `seed_trust`).
pub const DECAY_HALF_MS: i64 = 30 * DAY_MS;
/// Events kept.
const LOG_CAP: usize = 2_000;

/// Where a discovery came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Source {
    /// YouTube Music's radio of a seed song.
    YoutubeRadio,
    /// The similar artists of Deezer or YouTube Music and their tops,
    /// Deezer's related lists.
    Similar,
    /// A song a service suggests itself.
    Service,
    /// Another album of a world's composer or franchise.
    Doppelganger,
}

pub const SOURCES: [Source; 4] = [Source::YoutubeRadio, Source::Similar, Source::Service, Source::Doppelganger];

/// How a start of a new song ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Heard {
    Complete,
    Early,
    Liked,
    /// Skipped past the early window but before half of the track was heard.
    Late,
}

/// One start of a new song that ended (or a like of one).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NewEvent {
    /// [`crate::song_key`] and [`crate::artist_key`].
    pub song: String,
    pub artist: String,
    pub source: Option<Source>,
    /// Its sound (an analysed preview, embedded in the model's space), for
    /// its region.
    pub vector: Option<Vector>,
    /// The track it played as (a seed of the next pass when heard out).
    pub track: Option<TrackId>,
    pub at: UnixMs,
    pub heard: Heard,
    /// The key of the taste profile it was heard for
    /// ([`crate::profiles::Profile::key`]).
    #[serde(default)]
    pub profile: Option<u32>,
    /// It ended in a background session.
    #[serde(default)]
    pub background: bool,
    /// The library's songs whose radios or neighbours found it
    /// ([`SEEDS_KEPT`] at most): how far each one's finds are to be
    /// trusted ([`NewLog::seed_trust`]).
    #[serde(default)]
    pub seeds: Vec<TrackId>,
}

/// The log of new music heard (see the module docs).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NewLog {
    pub events: Vec<NewEvent>,
    /// Songs offered to keep (never twice).
    #[serde(default)]
    pub offered: HashSet<String>,
    /// [`NOVELTY_VERSION`] of its keys.
    #[serde(default)]
    pub version: u32,
}

/// A draw of `Beta(a, b)` (two gammas, Marsaglia and Tsang).
pub fn beta(rng: &mut Rng, a: f32, b: f32) -> f32 {
    if !a.is_finite() || !b.is_finite() {
        return 0.5;
    }
    let x = gamma(rng, f64::from(a.clamp(1e-3, 1e6)));
    let y = gamma(rng, f64::from(b.clamp(1e-3, 1e6)));
    if !x.is_finite() || !y.is_finite() || x + y <= 0.0 { 0.5 } else { (x / (x + y)) as f32 }
}

fn normal(rng: &mut Rng) -> f64 {
    let u = rng.f64().max(1e-12);
    let v = rng.f64();
    (-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * v).cos()
}

fn gamma(rng: &mut Rng, k: f64) -> f64 {
    let k = if k.is_finite() { k.clamp(1e-3, 1e6) } else { 1.0 };
    if k < 1.0 {
        let u = rng.f64().max(1e-12);
        return gamma(rng, k + 1.0) * u.powf(1.0 / k);
    }
    let d = k - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = normal(rng);
        let v = (1.0 + c * x).powi(3);
        if v <= 0.0 {
            continue;
        }
        let u = rng.f64();
        if u.ln() < 0.5 * x * x + d - d * v + d * v.ln() {
            return d * v;
        }
    }
}

impl NewLog {
    pub fn push(&mut self, e: NewEvent) {
        self.events.push(e);
        if self.events.len() > LOG_CAP {
            let over = self.events.len() - LOG_CAP;
            self.events.drain(..over);
        }
    }

    /// Keys a log of an older [`NOVELTY_VERSION`] by the taste profiles:
    /// each event without a profile gets the one `key_of` tells from its
    /// sound or track. Returns whether it changed.
    pub fn upgrade(&mut self, key_of: impl Fn(&NewEvent) -> Option<u32>) -> bool {
        if self.version >= NOVELTY_VERSION {
            return false;
        }
        for e in &mut self.events {
            if e.profile.is_none() {
                e.profile = key_of(e);
            }
        }
        self.version = NOVELTY_VERSION;
        true
    }

    fn latest_at(&self) -> UnixMs {
        self.events.iter().map(|e| e.at).max().unwrap_or(0)
    }

    fn anchor_at(&self, now: UnixMs) -> UnixMs {
        now.max(self.latest_at())
    }

    fn event_weight(at: UnixMs, anchor: UnixMs) -> f32 {
        let age = anchor.saturating_sub(at);
        if age <= 0 {
            1.0
        } else {
            (-(age as f64) / DECAY_HALF_MS as f64).exp2() as f32
        }
    }

    /// The appetite `Beta(α, β)` of the profile keyed `profile` (`None`:
    /// the whole taste) at `now`, a background one's (`background`) from its
    /// own prior.
    pub fn appetite(&self, profile: Option<u32>, background: bool, now: UnixMs) -> (f32, f32) {
        let mut ab = if background { BG_PRIOR } else { PRIOR };
        let anchor = self.anchor_at(now);
        for e in self.events.iter().filter(|e| profile.is_none() || e.profile == profile) {
            let w = Self::event_weight(e.at, anchor);
            match e.heard {
                Heard::Complete => ab.0 += w * if e.background { BG_COMPLETE } else { 1.0 },
                Heard::Liked => ab.0 += w,
                Heard::Early => ab.1 += w,
                Heard::Late => ab.1 += LATE_WEIGHT * w,
            }
        }
        ab
    }

    /// The share of new music of a mix of the profile keyed `profile`
    /// (`None`: the whole taste) at `now`, drawn by Thompson from its
    /// appetite.
    pub fn share(&self, profile: Option<u32>, background: bool, now: UnixMs, rng: &mut Rng) -> f32 {
        let (a, b) = self.appetite(profile, background, now);
        beta(rng, a, b).clamp(MIN_SHARE, MAX_SHARE)
    }

    /// `Beta(completes + 1, early skips + 1)` of each source at `now`.
    pub fn sources(&self, now: UnixMs) -> BTreeMap<Source, (f32, f32)> {
        let mut out: BTreeMap<Source, (f32, f32)> = SOURCES.iter().map(|s| (*s, (1.0, 1.0))).collect();
        let anchor = self.anchor_at(now);
        for e in &self.events {
            let Some(s) = e.source else { continue };
            let ab = out.entry(s).or_insert((1.0, 1.0));
            let w = Self::event_weight(e.at, anchor);
            match e.heard {
                Heard::Complete | Heard::Liked => ab.0 += w,
                Heard::Early => ab.1 += w,
                Heard::Late => ab.1 += LATE_WEIGHT * w,
            }
        }
        out
    }

    /// The share of a pass's requests of each source at `now`: one draw of
    /// each source's Beta, normalised, at least a tenth each (no source is
    /// ever left untried).
    pub fn source_shares(&self, now: UnixMs, rng: &mut Rng) -> BTreeMap<Source, f32> {
        let draws: Vec<(Source, f32)> = self.sources(now).into_iter().map(|(s, (a, b))| (s, beta(rng, a, b))).collect();
        let total: f32 = draws.iter().map(|d| d.1).sum::<f32>().max(1e-6);
        let floor = 0.1;
        let n = draws.len() as f32;
        draws.into_iter().map(|(s, d)| (s, floor + (1.0 - floor * n) * d / total)).collect()
    }

    /// How much lower `artist` stands in new music at `now`: −∞ while kept
    /// out, [`ARTIST_PENALTY`] for a week after an early skip, else 0.
    pub fn artist_penalty(&self, artist: &str, now: UnixMs) -> f32 {
        let early: Vec<UnixMs> = self
            .events
            .iter()
            .filter(|e| e.heard == Heard::Early && e.artist == artist && now - e.at < BAN_MS)
            .map(|e| e.at)
            .collect();
        if early.len() >= 2 {
            return f32::INFINITY;
        }
        if early.iter().any(|t| now - t < PENALTY_MS) { ARTIST_PENALTY } else { 0.0 }
    }

    /// How much lower a song crediting the artists `keys` stands at `now`
    /// ([`crate::credit_keys`]): its most kept down artist's
    /// [`Self::artist_penalty`] (−∞ when any of them is kept out).
    pub fn credit_penalty(&self, keys: &[String], now: UnixMs) -> f32 {
        keys.iter().map(|k| self.artist_penalty(k, now)).fold(0.0, f32::max)
    }

    /// Times `song` was played to the end.
    pub fn completes(&self, song: &str) -> u32 {
        self.events.iter().filter(|e| e.song == song && e.heard == Heard::Complete).count() as u32
    }

    /// `song` is to be offered to keep now: played to the end
    /// [`KEEP_AFTER`] times, or liked, and never offered.
    pub fn keep_offer_due(&self, song: &str) -> bool {
        !self.offered.contains(song)
            && (self.completes(song) >= KEEP_AFTER || self.events.iter().any(|e| e.song == song && e.heard == Heard::Liked))
    }

    /// How far the finds of the library's song `seed` are to be trusted at
    /// `now`: the mean of `Beta(3 + heard out or liked, 1 + skipped early)`
    /// over the new songs it found that were played ([`SEED_PRIOR`]): a song
    /// whose finds keep flopping seeds less.
    pub fn seed_trust(&self, seed: TrackId, now: UnixMs) -> f32 {
        let (mut a, mut b) = SEED_PRIOR;
        let anchor = self.anchor_at(now);
        for e in self.events.iter().filter(|e| e.seeds.contains(&seed)) {
            let w = Self::event_weight(e.at, anchor);
            match e.heard {
                Heard::Complete | Heard::Liked => a += w,
                Heard::Early => b += w,
                Heard::Late => b += LATE_WEIGHT * w,
            }
        }
        a / (a + b)
    }

    /// [`Self::seed_trust`] of every seed the log knows at `now`, relative
    /// to the prior's (1: nothing known; below 1: finds that flopped).
    pub fn seed_trusts(&self, now: UnixMs) -> std::collections::HashMap<TrackId, f32> {
        let mut counts: std::collections::HashMap<TrackId, (f32, f32)> = std::collections::HashMap::new();
        let anchor = self.anchor_at(now);
        for e in &self.events {
            let w = Self::event_weight(e.at, anchor);
            for s in &e.seeds {
                let c = counts.entry(*s).or_insert(SEED_PRIOR);
                match e.heard {
                    Heard::Complete | Heard::Liked => c.0 += w,
                    Heard::Early => c.1 += w,
                    Heard::Late => c.1 += LATE_WEIGHT * w,
                }
            }
        }
        let prior = SEED_PRIOR.0 / (SEED_PRIOR.0 + SEED_PRIOR.1);
        counts.into_iter().map(|(s, (a, b))| (s, a / (a + b) / prior)).collect()
    }

    /// New songs heard out lately, the most recent first (seeds of the next
    /// pass).
    pub fn heard_out(&self, n: usize) -> Vec<TrackId> {
        let mut out: Vec<TrackId> = Vec::new();
        for e in self.events.iter().rev() {
            if e.heard == Heard::Complete
                && let Some(t) = e.track
                && !out.contains(&t)
            {
                out.push(t);
                if out.len() == n {
                    break;
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::point;

    fn ev(song: &str, artist: &str, source: Option<Source>, v: Option<Vector>, at: UnixMs, heard: Heard) -> NewEvent {
        NewEvent { song: song.into(), artist: artist.into(), source, vector: v, track: None, at, heard, profile: None, background: false, seeds: Vec::new() }
    }

    /// A seed whose finds keep being skipped is trusted less, one whose
    /// finds are heard out more; one never heard of stays at the prior.
    #[test]
    fn seeds_whose_finds_flop_are_trusted_less() {
        use crate::test_util::tid;
        let mut log = NewLog::default();
        for k in 0..4 {
            log.push(NewEvent { seeds: vec![tid(1)], ..ev(&format!("a{k}"), "a", None, None, k, Heard::Early) });
            log.push(NewEvent { seeds: vec![tid(2), tid(1)], ..ev(&format!("b{k}"), "b", None, None, k, Heard::Complete) });
            log.push(NewEvent { seeds: vec![tid(3)], ..ev(&format!("c{k}"), "c", None, None, k, Heard::Early) });
        }
        let prior = SEED_PRIOR.0 / (SEED_PRIOR.0 + SEED_PRIOR.1);
        assert_eq!(log.seed_trust(tid(9), 3), prior);
        assert!(log.seed_trust(tid(2), 3) > prior);
        assert!(log.seed_trust(tid(3), 3) < 0.5);
        assert!((log.seed_trust(tid(1), 3) - 7.0 / 12.0).abs() < 1e-6);
        let all = log.seed_trusts(3);
        assert!((all[&tid(3)] - log.seed_trust(tid(3), 3) / prior).abs() < 1e-6);
        assert!(!all.contains_key(&tid(9)));
    }


    /// Thompson over the sources: the one heard out wins most passes'
    /// budget, the skipped one keeps its floor.
    #[test]
    fn prefers_source_with_completes() {
        let mut log = NewLog::default();
        for k in 0..12 {
            log.push(ev(&format!("a{k}"), "x", Some(Source::YoutubeRadio), None, 0, Heard::Complete));
            log.push(ev(&format!("b{k}"), "y", Some(Source::Similar), None, 0, Heard::Early));
        }
        let mut rng = Rng::new(9);
        let mut wins = 0;
        for _ in 0..200 {
            let s = log.source_shares(0, &mut rng);
            assert!(s.values().all(|v| *v >= 0.1 - 1e-6));
            assert!((s.values().sum::<f32>() - 1.0).abs() < 1e-3);
            if s[&Source::YoutubeRadio] > s[&Source::Similar] {
                wins += 1;
            }
        }
        assert!(wins > 190, "{wins}");
    }

    /// A profile heard out takes more new music than one skipped, both
    /// within the bounds; a background profile starts lower and counts a
    /// song heard out in the background half; an old log is keyed from its
    /// sounds once; a skipping artist rests a week, two skips keep it out a
    /// month.
    #[test]
    fn appetite_and_artists_follow_reactions() {
        let mut log = NewLog::default();
        for k in 0..10 {
            log.push(ev(&format!("a{k}"), "a", None, Some(point(0.1, 0.0)), 0, Heard::Complete));
            log.push(ev(&format!("b{k}"), "b", None, Some(point(10.1, 0.0)), 0, Heard::Early));
        }
        // An old log: its events keyed by their sound, once.
        assert!(log.upgrade(|e| e.vector.map(|v| if v[0] < 5.0 { 1 } else { 2 })));
        assert!(!log.upgrade(|_| Some(9)));
        assert_eq!(log.events.iter().filter(|e| e.profile == Some(1)).count(), 10);
        let mut rng = Rng::new(1);
        let mean = |p: u32, bg: bool, rng: &mut Rng| (0..300).map(|_| log.share(Some(p), bg, 0, rng)).sum::<f32>() / 300.0;
        let (a, b) = (mean(1, false, &mut rng), mean(2, false, &mut rng));
        assert!(a > b + 0.05, "{a} {b}");
        assert!(a <= MAX_SHARE + 1e-4 && b >= MIN_SHARE - 1e-4, "{a} {b}");
        let fresh = NewLog::default();
        let start = (0..500).map(|_| fresh.share(Some(1), false, 0, &mut rng)).sum::<f32>() / 500.0;
        assert!((0.1..=0.15).contains(&start), "about 10–15 % at first: {start}");
        let calm = (0..500).map(|_| fresh.share(Some(1), true, 0, &mut rng)).sum::<f32>() / 500.0;
        assert!(calm < start, "a background profile takes less: {calm} {start}");
        let mut bg = NewLog::default();
        for k in 0..6 {
            bg.push(NewEvent { profile: Some(3), background: true, ..ev(&format!("c{k}"), "c", None, None, 0, Heard::Complete) });
        }
        assert_eq!(bg.appetite(Some(3), true, 0), (BG_PRIOR.0 + 3.0, BG_PRIOR.1), "heard out in the background: half");

        let mut log = NewLog::default();
        log.push(ev("s1", "artist", None, None, 0, Heard::Early));
        assert_eq!(log.artist_penalty("artist", DAY_MS), ARTIST_PENALTY);
        assert_eq!(log.artist_penalty("artist", 8 * DAY_MS), 0.0);
        log.push(ev("s2", "artist", None, None, 10 * DAY_MS, Heard::Early));
        assert!(log.artist_penalty("artist", 11 * DAY_MS).is_infinite());
        assert_eq!(log.artist_penalty("artist", 45 * DAY_MS), 0.0, "a month later");
    }

    /// Two completes of a new song: offered to keep, once.
    #[test]
    fn keep_is_offered_after_two_completes() {
        let mut log = NewLog::default();
        log.push(ev("song", "a", None, None, 0, Heard::Complete));
        assert!(!log.keep_offer_due("song"));
        log.push(ev("song", "a", None, None, 1, Heard::Early));
        assert!(!log.keep_offer_due("song"));
        log.push(ev("song", "a", None, None, 2, Heard::Complete));
        assert!(log.keep_offer_due("song"));
        log.offered.insert("song".into());
        assert!(!log.keep_offer_due("song"));
        log.push(ev("liked", "b", None, None, 3, Heard::Liked));
        assert!(log.keep_offer_due("liked"));
    }

    #[test]
    fn late_skips_weigh_half_and_events_decay_with_30_day_half_life() {
        use crate::test_util::tid;
        let mut log = NewLog::default();
        // Old event at t=0 (30 days before latest -> weight 0.5) and recent late skip at t=30d (weight 0.5).
        log.push(NewEvent {
            profile: Some(1),
            seeds: vec![tid(1)],
            ..ev("old", "a", Some(Source::YoutubeRadio), None, 0, Heard::Complete)
        });
        log.push(NewEvent {
            profile: Some(1),
            seeds: vec![tid(1)],
            ..ev("late", "a", Some(Source::YoutubeRadio), None, 30 * DAY_MS, Heard::Late)
        });

        let now = 30 * DAY_MS;
        let (a, b) = log.appetite(Some(1), false, now);
        assert!((a - (PRIOR.0 + 0.5)).abs() < 1e-5, "30-day old complete halves: {a}");
        assert!((b - (PRIOR.1 + 0.5)).abs() < 1e-5, "recent late skip adds 0.5 negative: {b}");

        // Clock behind latest event clamps to latest_at so weights stay <= 1.0.
        assert_eq!(log.appetite(Some(1), false, 0), (a, b));

        let sources = log.sources(now);
        let (sa, sb) = sources[&Source::YoutubeRadio];
        assert!((sa - 1.5).abs() < 1e-5, "{sa}");
        assert!((sb - 1.5).abs() < 1e-5, "{sb}");

        let trust = log.seed_trust(tid(1), now);
        let expected_trust = (SEED_PRIOR.0 + 0.5) / (SEED_PRIOR.0 + 0.5 + SEED_PRIOR.1 + 0.5);
        assert!((trust - expected_trust).abs() < 1e-5, "{trust} vs {expected_trust}");
        let all = log.seed_trusts(now);
        let prior = SEED_PRIOR.0 / (SEED_PRIOR.0 + SEED_PRIOR.1);
        assert!((all[&tid(1)] - trust / prior).abs() < 1e-5);

        // Idle period (another 30 days with no new events) decays feedback further toward priors.
        let later = 60 * DAY_MS;
        let (a_later, b_later) = log.appetite(Some(1), false, later);
        assert!((a_later - (PRIOR.0 + 0.25)).abs() < 1e-5, "60-day old complete quarters: {a_later}");
        assert!((b_later - (PRIOR.1 + 0.25)).abs() < 1e-5, "30-day old late skip halves to 0.25: {b_later}");
        let sources_later = log.sources(later);
        let (sa_later, sb_later) = sources_later[&Source::YoutubeRadio];
        assert!((sa_later - 1.25).abs() < 1e-5, "{sa_later}");
        assert!((sb_later - 1.25).abs() < 1e-5, "{sb_later}");
        let trust_later = log.seed_trust(tid(1), later);
        let expected_later = (SEED_PRIOR.0 + 0.25) / (SEED_PRIOR.0 + 0.25 + SEED_PRIOR.1 + 0.25);
        assert!((trust_later - expected_later).abs() < 1e-5, "{trust_later} vs {expected_later}");
        assert!((log.seed_trusts(later)[&tid(1)] - trust_later / prior).abs() < 1e-5);

        // Late skips do not trigger early-skip artist bans.
        assert_eq!(log.artist_penalty("a", 30 * DAY_MS + 1000), 0.0);
    }
}
