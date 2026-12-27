//! Whether a track suits listening in the background: under it one can
//! think, read, work.
//!
//! Everything that needs to know — the background cards of the home and
//! their mixes, the radio of a background session, what new music «does
//! not get in the way» — asks [`BackgroundScore`] and nothing else, so the
//! full design (`background-v1`: the evenness of the sound and the user's
//! own behaviour, per user) replaces the [`Basic`] rule here without
//! touching them.
//!
//! The basic rule (the user's decision of 2026-10-26): ambient, lo-fi or a
//! game's soundtrack, without lyrics. A song with words is not background
//! however calm, nor is any track without words as such: a soundtrack of a
//! film or a series is often listened to as a song, so it stands below the
//! line. What the user really plays in the background is the listening
//! modes' business ([`crate::listening`]), not this one's; but a playlist
//! the user plays mostly in their own background sessions
//! ([`background_playlists`]) is a hint for its tracks without words,
//! whatever it is called. A track whose sketch says it is loud or explodes
//! out of quiet parts ([`SongType::background_dynamics`]) is none, however
//! it is named: the background is what stays under one's thoughts.

use std::collections::{HashMap, HashSet};

use nikgob_core::model::{ArtistId, UnixMs};

use crate::analysis::Vector;
use crate::index::euclid;
use crate::listening::{EXPLICIT_STARTS, Listening};
use crate::profiles::LaneKey;
use crate::session::Ended;
use crate::songtype::{SongType, Voice};

/// A track suits the background from this score up.
pub const SUITS: f32 = 0.5;
/// A playlist is played in the background with this many plays from it at
/// least ([`EXPLICIT_STARTS`], a plainly background session's)…
pub const PLAYLIST_PLAYS: usize = EXPLICIT_STARTS;
/// …and this mean `p_bg` of their sessions.
pub const PLAYLIST_P_BG: f32 = 0.5;
/// Passive listening mass at which the cold-start acoustic prior halves.
pub const BG_COLD_MASS: f32 = 25.0;
/// Per-track smoothing for passive listening evidence (`bg_good / (bg_good + K)`).
pub const BG_TRACK_K: f32 = 1.5;
/// Per-artist smoothing for passive listening evidence.
pub const BG_ARTIST_K: f32 = 3.0;
/// Maximum number of top passive tracks used as acoustic neighbours for
/// generalising behavioral background to unheard tracks.
pub const BG_SOUND_SEEDS: usize = 64;
/// Minimum tracks scoring [`SUITS`] behaviorally before behavioral mode takes
/// precedence over static cold-start rules.
pub const BG_MIN_BEHAVIORAL_TRACKS: usize = 5;
/// Nearest passive seeds averaged for acoustic propagation (keeps multimodal
/// passive tastes separate).
const BG_SOUND_TOP_K: usize = 3;

/// What the rule reads of a track.
#[derive(Clone, Copy, Debug)]
pub struct BackgroundTrack<'a> {
    pub song: &'a SongType,
    pub title: &'a str,
    pub album: Option<&'a str>,
    pub artist: &'a str,
    /// It is in a playlist the user plays in the background
    /// ([`background_playlists`]).
    pub background_playlist: bool,
}

/// How well a track suits the background, 0…1 (see the module docs).
pub trait BackgroundScore {
    fn score(&self, t: &BackgroundTrack<'_>) -> f32;

    fn suits(&self, t: &BackgroundTrack<'_>) -> bool {
        self.score(t) >= SUITS
    }
}

/// Words of a title, an album or an artist of music made to stay in the
/// background.
const AMBIENT: &[&str] = &[
    "ambient", "lo-fi", "lofi", "lo fi", "chillhop", "chill", "study", "sleep", "relax", "relaxing", "meditation",
    "calm", "drone", "focus",
];
/// …of a game's soundtrack.
const GAME: &[&str] = &["game", "video game", "gamerip", "bgm", "ゲーム"];
/// …of a film's or a series' (listened to as songs as often as not).
const SCREEN: &[&str] = &["anime", "tv animation", "the movie", "movie", "film", "series", "アニメ", "劇場版", "ドラマ"];

/// The basic rule (see the module docs): no words at all (instrumental,
/// or a soundtrack's track of unknown voice), then ambient or lo-fi words
/// or a playlist played in the background 0.9, a soundtrack of a game or
/// of no screen named 0.6, of a film or a series 0.3, any other
/// instrumental 0.2; anything with words 0.
#[derive(Clone, Copy, Debug, Default)]
pub struct Basic;

impl BackgroundScore for Basic {
    fn score(&self, t: &BackgroundTrack<'_>) -> f32 {
        let s = t.song;
        let wordless = s.voice == Voice::Instrumental || (s.ost && s.voice == Voice::Unknown);
        if !wordless || s.theme.is_some() || !s.background_dynamics() {
            return 0.0;
        }
        let text = format!(" {} {} {} ", t.title, t.album.unwrap_or_default(), t.artist).to_lowercase();
        let words: String = text.chars().map(|c| if c.is_alphanumeric() || c == '-' { c } else { ' ' }).collect();
        let words = format!(" {} ", words.split_whitespace().collect::<Vec<_>>().join(" "));
        let has = |list: &[&str]| list.iter().any(|w| if w.is_ascii() { words.contains(&format!(" {w} ")) } else { text.contains(w) });
        if has(AMBIENT) || t.background_playlist {
            0.9
        } else if s.ost && has(SCREEN) && !has(GAME) {
            0.3
        } else if s.ost || has(GAME) {
            0.6
        } else {
            0.2
        }
    }
}

/// The playlists the user plays in the background (by the caller's
/// numbers): of `plays` (a playlist and when a play from it started), one
/// with [`PLAYLIST_PLAYS`] plays whose sessions are background by
/// [`PLAYLIST_P_BG`] on the mean ([`Listening::p_at`]). None for a user who
/// never listens so; nothing about a playlist's name.
pub fn background_playlists(plays: &[(usize, UnixMs)], listening: &Listening) -> HashSet<usize> {
    if !listening.has_background {
        return HashSet::new();
    }
    let mut by: HashMap<usize, (usize, f32)> = HashMap::new();
    for &(list, ts) in plays {
        let e = by.entry(list).or_default();
        e.0 += 1;
        e.1 += listening.p_at(ts);
    }
    by.into_iter().filter(|(_, (n, p))| *n >= PLAYLIST_PLAYS && *p / *n as f32 >= PLAYLIST_P_BG).map(|(l, _)| l).collect()
}

/// One own play at a personal device, as [`BehavioralBackground::build`] reads it.
#[derive(Clone, Copy, Debug)]
pub struct BackgroundPlay {
    /// Catalog position of the track.
    pub pos: usize,
    /// Recency weight (`0..=1`, e.g. 90-day half-life decay).
    pub decay: f32,
    /// Background probability of the play's session (`Listening::of`, `0..=1`).
    pub p_bg: f32,
    /// How the play ended.
    pub ended: Ended,
    /// Seeks and likes while it played.
    pub touches: u32,
}

/// Inputs to [`BehavioralBackground::build`].
pub struct BehavioralInput<'a> {
    pub len: usize,
    pub types: &'a [SongType],
    pub emb: &'a [Option<Vector>],
    pub energy: &'a [Option<f32>],
    pub steadiness: &'a [Option<f32>],
    pub artist: &'a [Option<ArtistId>],
    pub profile_of: &'a [Option<u16>],
    pub profile_bg: &'a [f32],
    pub scale: f32,
    pub has_background: bool,
    pub plays: &'a [BackgroundPlay],
}

/// Behavioral-first «на фон» scorer (`background-v1`): learns per-track,
/// per-artist, per-profile and sound-neighbour background suitability directly
/// from the user's passive sessions (allowing sung tracks when the user plays
/// sung music passively), while penalising tracks skipped or touched during
/// passive sessions and keeping per-track local cold-start priors for unheard
/// calm instrumental tracks even as passive history grows.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct BehavioralBackground {
    scores: Vec<f32>,
    /// Per-track local cold-start prior weight (`0..=1`): stays at `1.0` for
    /// unheard tracks without negative evidence and decays locally on active-
    /// only plays or passive disruptions (never globally dropping unheard calm
    /// instrumentals when `total_bg` grows).
    local_cold: Vec<f32>,
    /// Top proven passive sound seeds `(embedded_vector, normalized_weight)`
    /// kept for validating new-track audio previews in [`Self::score_preview`].
    sound_seeds: Vec<(Vector, f32)>,
    sigma: f32,
    cold: f32,
    has_behavior: bool,
}

impl BehavioralBackground {
    /// Builds per-track behavioral background scores over the catalog.
    pub fn build(input: &BehavioralInput<'_>) -> Self {
        let n = input.len;
        let sigma = (0.65 * input.scale.max(1e-6)).max(1e-6);
        if n == 0 {
            return Self {
                scores: Vec::new(),
                local_cold: Vec::new(),
                sound_seeds: Vec::new(),
                sigma,
                cold: 1.0,
                has_behavior: false,
            };
        }
        let cold_scores: Vec<f32> = (0..n)
            .map(|i| {
                let song = input.types.get(i).copied().unwrap_or_default();
                let e = input.energy.get(i).copied().flatten();
                let st = input.steadiness.get(i).copied().flatten();
                cold_sound(&song, e, st)
            })
            .collect();
        if !input.has_background {
            return Self {
                scores: cold_scores,
                local_cold: vec![1.0; n],
                sound_seeds: Vec::new(),
                sigma,
                cold: 1.0,
                has_behavior: false,
            };
        }

        let mut bg_good = vec![0.0f32; n];
        let mut bg_bad = vec![0.0f32; n];
        let mut fg_mass = vec![0.0f32; n];
        for p in input.plays {
            if p.pos >= n || p.decay <= 0.0 {
                continue;
            }
            let p_bg = p.p_bg.clamp(0.0, 1.0);
            if p.ended == Ended::Early {
                if p_bg >= 0.5 {
                    bg_bad[p.pos] += p_bg * p.decay * 1.5;
                }
                continue;
            }
            let out_w = match p.ended {
                Ended::Complete => 1.0,
                Ended::Late => 0.4,
                Ended::Open => 0.3,
                Ended::Early => 0.0,
            };
            if p.touches == 0 {
                bg_good[p.pos] += p_bg * p.decay * out_w;
                fg_mass[p.pos] += (1.0 - p_bg) * p.decay * out_w;
            } else {
                fg_mass[p.pos] += p.decay * out_w;
                if p_bg >= 0.5 {
                    bg_bad[p.pos] += p_bg * p.decay * 0.5;
                }
            }
        }

        let total_bg: f32 = bg_good.iter().sum();
        if total_bg <= 1e-6 {
            return Self {
                scores: cold_scores,
                local_cold: vec![1.0; n],
                sound_seeds: Vec::new(),
                sigma,
                cold: 1.0,
                has_behavior: false,
            };
        }
        let cold = 1.0 / (1.0 + total_bg / BG_COLD_MASS);

        let mut art_good: HashMap<ArtistId, f32> = HashMap::new();
        let mut art_bad: HashMap<ArtistId, f32> = HashMap::new();
        for (i, (&g, &b)) in bg_good.iter().zip(&bg_bad).enumerate() {
            if let Some(a) = input.artist.get(i).copied().flatten() {
                if g > 0.0 {
                    *art_good.entry(a).or_default() += g;
                }
                if b > 0.0 {
                    *art_bad.entry(a).or_default() += b;
                }
            }
        }

        // Top proven passive tracks with embeddings act as sound anchors for
        // unheard / lightly played tracks and new-track previews.
        let mut seeds: Vec<(usize, f32)> = (0..n)
            .filter(|&i| bg_good[i] > 0.0 && input.emb.get(i).is_some_and(Option::is_some))
            .map(|i| {
                let disrupt = bg_bad[i] / (bg_good[i] + bg_bad[i] + 1.0);
                (i, bg_good[i] * (1.0 - disrupt))
            })
            .filter(|&(_, w)| w > 0.1)
            .collect();
        seeds.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        seeds.truncate(BG_SOUND_SEEDS);
        let sound_seeds: Vec<(Vector, f32)> = seeds
            .iter()
            .filter_map(|&(si, sw)| Some((*input.emb[si].as_ref()?, sw / (sw + 1.0))))
            .collect();

        let mut scores = Vec::with_capacity(n);
        let mut local_cold = Vec::with_capacity(n);
        let mut behav_hits = 0usize;
        for i in 0..n {
            let disrupt = (bg_bad[i] / (bg_good[i] + bg_bad[i] + 1.0)).clamp(0.0, 1.0);
            let bg_ev = bg_good[i] / (bg_good[i] + BG_TRACK_K);
            let share = bg_good[i] / (bg_good[i] + fg_mass[i] + 1.0);
            let direct = 0.75 * bg_ev + 0.25 * share;
            // Tracks played predominantly in active sessions should not leak
            // into «на фон» via neighbour propagation or cold prior alone;
            // unheard and dual-use passive tracks keep full weight.
            let fg_damp = 1.0 / (1.0 + 0.5 * (fg_mass[i] - bg_good[i]).max(0.0));

            let (art_ev, art_disrupt) = input.artist.get(i).copied().flatten().map_or((0.0, 0.0), |a| {
                let g = art_good.get(&a).copied().unwrap_or(0.0);
                let b = art_bad.get(&a).copied().unwrap_or(0.0);
                let ad = (b / (g + b + 1.5)).clamp(0.0, 1.0);
                let ev = if g <= 0.0 { 0.0 } else { (g / (g + BG_ARTIST_K)) * (1.0 - ad) };
                (ev, ad)
            });
            let prof_bg = input
                .profile_of
                .get(i)
                .copied()
                .flatten()
                .and_then(|j| input.profile_bg.get(usize::from(j)).copied())
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            let group_prior = 0.65 * art_ev + 0.35 * prof_bg;

            let sound_behav = if let Some(e) = input.emb.get(i).and_then(Option::as_ref)
                && !seeds.is_empty()
            {
                let mut top = [0.0f32; BG_SOUND_TOP_K];
                let mut count = 0usize;
                for &(si, sw) in &seeds {
                    if si == i {
                        continue;
                    }
                    let Some(se) = input.emb[si].as_ref() else { continue };
                    let d = euclid(e, se) / sigma;
                    let sim = (-(d * d)).exp() * (sw / (sw + 1.0));
                    count += 1;
                    if sim > top[BG_SOUND_TOP_K - 1] {
                        top[BG_SOUND_TOP_K - 1] = sim;
                        let mut k = BG_SOUND_TOP_K - 1;
                        while k > 0 && top[k] > top[k - 1] {
                            top.swap(k, k - 1);
                            k -= 1;
                        }
                    }
                }
                let denom = count.min(BG_SOUND_TOP_K);
                if denom == 0 { 0.0 } else { top[..denom].iter().sum::<f32>() / denom as f32 }
            } else {
                0.0
            };

            let prop = (0.75 * group_prior).max(0.72 * sound_behav) * fg_damp;
            let mut behav = direct.max(prop) * (1.0 - disrupt);
            let song = input.types.get(i).copied().unwrap_or_default();
            if !song.background_dynamics() && bg_good[i] < 2.0 {
                behav *= 0.35;
            }
            if behav >= SUITS {
                behav_hits += 1;
            }
            // Decay the acoustic cold prior locally per track based on active-
            // only evidence and passive disruptions rather than globally by
            // `total_bg`, so unheard calm instrumentals remain eligible even
            // in large libraries with heavy passive history.
            let local_cold_i = (fg_damp * (1.0 - disrupt) * (1.0 - 0.5 * art_disrupt)).clamp(0.0, 1.0);
            let prior = local_cold_i * cold_scores[i];
            let score = behav.max(prior).clamp(0.0, 1.0);
            local_cold.push(local_cold_i);
            scores.push(score);
        }

        let has_behavior = behav_hits >= BG_MIN_BEHAVIORAL_TRACKS;
        Self { scores, local_cold, sound_seeds, sigma, cold, has_behavior }
    }

    /// Background suitability score (`0..=1`) of the catalog track at `i`.
    pub fn score_at(&self, i: usize) -> f32 {
        self.scores.get(i).copied().unwrap_or(0.0)
    }

    /// Whether the catalog track at `i` suits «на фон» (`>= SUITS`).
    pub fn suits_at(&self, i: usize) -> bool {
        self.score_at(i) >= SUITS
    }

    /// Per-track local cold-start weight (`0..=1`).
    pub fn local_cold_at(&self, i: usize) -> f32 {
        self.local_cold.get(i).copied().unwrap_or(self.cold)
    }

    /// Score at `i`, incorporating metadata-based [`Basic`] score weighted by
    /// the track's local cold-start prior (never dropping unheard metadata-
    /// matched background tracks as global passive history grows).
    pub fn score_with_fallback(&self, i: usize, fallback: &BackgroundTrack<'_>) -> f32 {
        let base = self.score_at(i);
        let lc = self.local_cold_at(i);
        if lc <= 0.0 {
            return base;
        }
        let meta = Basic.score(fallback);
        base.max(lc * meta).clamp(0.0, 1.0)
    }

    /// Smoothly blends behavioral suitability with a boolean [`Basic`]
    /// fallback verdict (`basic_suits`), eliminating any discontinuity at
    /// [`BG_MIN_BEHAVIORAL_TRACKS`].
    pub fn score_with_basic(&self, i: usize, basic_suits: bool) -> f32 {
        let base = self.score_at(i);
        if !basic_suits {
            return base;
        }
        base.max(self.local_cold_at(i) * 0.75).clamp(0.0, 1.0)
    }

    /// Background suitability score (`0..=1`) of an external preview with
    /// embedded vector `emb`, mood axes `energy`/`steadiness`, raw bliss
    /// `loudness`, and optional `lane`. Uses proven passive sound seeds when
    /// available and a conservative acoustic cold-start guard otherwise.
    pub fn score_preview(&self, emb: &Vector, energy: f32, steadiness: f32, loudness: f32, lane: Option<LaneKey>) -> f32 {
        let sound_behav = if !self.sound_seeds.is_empty() {
            let sigma = self.sigma.max(1e-6);
            let mut top = [0.0f32; BG_SOUND_TOP_K];
            let mut count = 0usize;
            for &(ref se, sw_norm) in &self.sound_seeds {
                let d = euclid(emb, se) / sigma;
                let sim = (-(d * d)).exp() * sw_norm;
                count += 1;
                if sim > top[BG_SOUND_TOP_K - 1] {
                    top[BG_SOUND_TOP_K - 1] = sim;
                    let mut k = BG_SOUND_TOP_K - 1;
                    while k > 0 && top[k] > top[k - 1] {
                        top.swap(k, k - 1);
                        k -= 1;
                    }
                }
            }
            let denom = count.min(BG_SOUND_TOP_K);
            if denom == 0 { 0.0 } else { 0.72 * (top[..denom].iter().sum::<f32>() / denom as f32) }
        } else {
            0.0
        };
        let preview_cold = match lane {
            Some(LaneKey::Instrumental) => {
                if energy <= 0.6 && steadiness >= -0.5 && loudness <= 0.78 {
                    0.75
                } else if energy <= 0.6 && loudness <= 0.78 {
                    0.35
                } else {
                    0.0
                }
            }
            Some(LaneKey::Sung(_)) => 0.0,
            None | Some(LaneKey::Unknown) => {
                if energy <= 0.3 && steadiness >= -0.3 && loudness <= 0.68 {
                    0.55
                } else if energy <= 0.6 && steadiness >= -0.5 && loudness <= 0.78 {
                    0.25
                } else {
                    0.0
                }
            }
        };
        sound_behav.max(preview_cold).clamp(0.0, 1.0)
    }

    /// Whether an external preview suits «на фон» (`>= SUITS`).
    pub fn suits_preview(&self, emb: &Vector, energy: f32, steadiness: f32, loudness: f32, lane: Option<LaneKey>) -> bool {
        self.score_preview(emb, energy, steadiness, loudness, lane) >= SUITS
    }

    /// Whether enough behavioral passive listening evidence exists for
    /// behavioral «на фон» to lead over static cold-start rules.
    pub fn has_behavior(&self) -> bool {
        self.has_behavior
    }

    /// Current global cold-start maturity weight (`1.0` without passive
    /// sessions, tending towards `0.0` as passive listening accumulates).
    pub fn cold_weight(&self) -> f32 {
        self.cold
    }
}

/// Cold-start acoustic/type prior used only when the user lacks passive
/// listening history (and fading away as passive listening accumulates).
fn cold_sound(song: &SongType, energy: Option<f32>, steadiness: Option<f32>) -> f32 {
    if !song.background_dynamics() || song.theme.is_some() {
        return 0.0;
    }
    let wordless = song.voice == Voice::Instrumental || (song.ost && song.voice == Voice::Unknown);
    if wordless {
        let calm_band = energy.is_none_or(|e| e <= 0.6);
        let steady = steadiness.is_none_or(|s| s >= -0.5);
        if calm_band && steady {
            if song.ost { 0.65 } else { 0.75 }
        } else {
            0.35
        }
    } else {
        let quiet_steady = energy.is_some_and(|e| e <= -0.8) && steadiness.is_some_and(|s| s >= 0.0) && song.calm_dynamics();
        if quiet_steady { 0.35 } else { 0.0 }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track<'a>(song: &'a SongType, title: &'a str, album: Option<&'a str>) -> BackgroundTrack<'a> {
        BackgroundTrack { song, title, album, artist: "Someone", background_playlist: false }
    }

    /// Lo-fi and a game's soundtrack without words suit the background; a
    /// calm song with words, a theme song, a plain instrumental and an
    /// anime's score do not.
    #[test]
    fn the_basic_rule() {
        let inst = SongType { voice: Voice::Instrumental, ..SongType::default() };
        let ost = SongType { voice: Voice::Unknown, ost: true, ..SongType::default() };
        let sung = SongType { voice: Voice::Sung, ..SongType::default() };
        let b = Basic;
        assert!(b.suits(&track(&inst, "sleepless at midnight", Some("Lofi Girl - chill beats to study to"))));
        assert!(b.suits(&track(&ost, "Greenpath", Some("Hollow Knight (Original Soundtrack)"))));
        assert!(b.suits(&track(&inst, "Silent Gauntlet", Some("Big Walk Game Soundtrack"))));
        assert!(!b.suits(&track(&ost, "Hanezeve Caradhina", Some("TVアニメ「メイドインアビス」オリジナルサウンドトラック"))));
        assert!(!b.suits(&track(&ost, "Theme", Some("Made in Abyss Anime OST"))));
        assert!(!b.suits(&track(&sung, "a calm song", Some("Lofi songs to relax"))));
        assert!(!b.suits(&track(&inst, "Etude", Some("Piano works"))));
        let theme = SongType { theme: Some(crate::songtype::Theme::Opening), ..ost };
        assert!(!b.suits(&track(&theme, "Opening", Some("Hollow Knight OST"))));
        assert!(!b.suits(&track(&SongType::default(), "Ambient piece", None)), "the voice unknown: words may be in it");
        // A playlist the user plays in the background: its pieces without
        // words, never its songs.
        let kept = |song| BackgroundTrack { background_playlist: true, ..track(song, "Etude", Some("Piano works")) };
        assert!(b.suits(&kept(&inst)));
        assert!(!b.suits(&kept(&sung)));
    }

    /// A playlist played in long untouched sessions is the background's,
    /// whatever it is called; one played among skips and picks is not; a
    /// user who never listens so has none.
    #[test]
    fn a_playlist_played_in_the_background() {
        use crate::listening::Heard;
        use crate::session::Ended;
        const T0: UnixMs = 1_000_000_000_000;
        let mut starts = Vec::new();
        let mut plays = Vec::new();
        let mut at = T0;
        for k in 0..30 {
            let bg = k % 3 == 0;
            let n = if bg { 25 } else { 8 };
            for j in 0..n {
                let ts = at + j as i64 * 200_000;
                let skip = !bg && j % 2 == 1;
                starts.push(Heard {
                    ts,
                    end: Some(ts + if skip { 10_000 } else { 200_000 }),
                    ended: if skip { Ended::Early } else { Ended::Complete },
                    manual: !bg && j % 3 == 1,
                    touches: 0,
                    attention: Some(if bg { 1.0 } else { 0.1 }),
                    duration_ms: Some(200_000),
                });
                // Playlist 0 plays in the long runs, playlist 1 in the
                // others, playlist 2 a little in each.
                plays.push((usize::from(!bg), ts));
                if j == 0 {
                    plays.push((2, ts));
                }
            }
            at += 20 * 3_600_000;
        }
        let (l, _) = Listening::of(&starts);
        assert!(l.has_background);
        assert_eq!(background_playlists(&plays, &l), HashSet::from([0]));
        assert!(background_playlists(&plays, &Listening::default()).is_empty());
    }

    #[test]
    fn behavioral_captures_sung_passive_tracks_and_excludes_active_only() {
        use crate::test_util::{aid, line};
        const N: usize = 16;
        let sung = SongType { voice: Voice::Sung, ..SongType::default() };
        let types = [sung; N];
        // Tracks 0..8 sit near x=0 (passive sung songs), track 8 sits right
        // next to them acoustically but is played actively only, and tracks
        // 9..16 sit near x=10 (active-only sung songs).
        let emb: Vec<Option<Vector>> = (0..N)
            .map(|i| {
                let x = if i < 8 {
                    (i as f32) * 0.05
                } else if i == 8 {
                    0.05
                } else {
                    10.0 + (i as f32) * 0.05
                };
                Some(line(x))
            })
            .collect();
        let artist: Vec<Option<ArtistId>> = (0..N).map(|i| Some(aid((i / 4) as u32))).collect();
        let profile_of: Vec<Option<u16>> = (0..N).map(|i| Some(if i < 8 { 0 } else { 1 })).collect();
        let profile_bg = [0.85, 0.05];
        let mut plays = Vec::new();
        // Tracks 0..6 played passively 4 times each (plus 2 active plays to mirror real overlap).
        for i in 0..6 {
            for _ in 0..4 {
                plays.push(BackgroundPlay { pos: i, decay: 1.0, p_bg: 0.9, ended: Ended::Complete, touches: 0 });
            }
            for _ in 0..2 {
                plays.push(BackgroundPlay { pos: i, decay: 1.0, p_bg: 0.05, ended: Ended::Complete, touches: 0 });
            }
        }
        // Tracks 8..16 played actively only.
        for i in 8..N {
            for _ in 0..5 {
                plays.push(BackgroundPlay { pos: i, decay: 1.0, p_bg: 0.05, ended: Ended::Complete, touches: 0 });
            }
        }
        let bg = BehavioralBackground::build(&BehavioralInput {
            len: N,
            types: &types,
            emb: &emb,
            energy: &[Some(0.0); N],
            steadiness: &[Some(0.0); N],
            artist: &artist,
            profile_of: &profile_of,
            profile_bg: &profile_bg,
            scale: 1.0,
            has_background: true,
            plays: &plays,
        });
        assert!(bg.has_behavior());
        // Basic rejects all sung tracks; BehavioralBackground accepts the user's passive sung tracks.
        for i in 0..6 {
            assert!(!Basic.suits(&track(&sung, "Sung song", None)));
            assert!(bg.suits_at(i), "passive sung track {i} score {}", bg.score_at(i));
        }
        // Unheard tracks 6..8 sharing sound & profile with passive tracks propagate cleanly.
        assert!(bg.suits_at(6) && bg.suits_at(7), "unheard passive neighbours {} {}", bg.score_at(6), bg.score_at(7));
        // Active-only sung tracks stay out (even track 8 beside the passive sound).
        for i in 8..N {
            assert!(!bg.suits_at(i), "active-only track {i} should not suit background: {}", bg.score_at(i));
        }
    }

    #[test]
    fn behavioral_penalizes_passive_skips_and_touches() {
        use crate::test_util::{aid, line};
        const N: usize = 8;
        let sung = SongType { voice: Voice::Sung, ..SongType::default() };
        let types = [sung; N];
        let emb: Vec<Option<Vector>> = (0..N).map(|i| Some(line(i as f32 * 0.05))).collect();
        let artist: Vec<Option<ArtistId>> = (0..N).map(|i| Some(aid(i as u32))).collect();
        let mut plays = Vec::new();
        for i in 0..6 {
            for _ in 0..5 {
                plays.push(BackgroundPlay { pos: i, decay: 1.0, p_bg: 0.95, ended: Ended::Complete, touches: 0 });
            }
        }
        // Track 6 sounds identical to passive tracks, had 1 passive complete,
        // but was early-skipped 3 times during passive sessions -> disruptive!
        plays.push(BackgroundPlay { pos: 6, decay: 1.0, p_bg: 0.9, ended: Ended::Complete, touches: 0 });
        for _ in 0..3 {
            plays.push(BackgroundPlay { pos: 6, decay: 1.0, p_bg: 0.95, ended: Ended::Early, touches: 0 });
        }
        let bg = BehavioralBackground::build(&BehavioralInput {
            len: N,
            types: &types,
            emb: &emb,
            energy: &[Some(0.0); N],
            steadiness: &[Some(0.0); N],
            artist: &artist,
            profile_of: &[Some(0); N],
            profile_bg: &[0.9],
            scale: 1.0,
            has_background: true,
            plays: &plays,
        });
        assert!(bg.suits_at(0));
        assert!(!bg.suits_at(6), "repeatedly early-skipped in passive sessions must be excluded: {}", bg.score_at(6));
    }

    #[test]
    fn behavioral_cold_start_uses_acoustic_wordless_guard() {
        use crate::songtype::Dynamics;
        let inst = SongType { voice: Voice::Instrumental, ..SongType::default() };
        let sung = SongType { voice: Voice::Sung, ..SongType::default() };
        let bursty = SongType {
            voice: Voice::Instrumental,
            dynamics: Some(Dynamics { peak: -24, low: -120, max: -12 }),
            ..SongType::default()
        };
        let types = [inst, sung, bursty];
        let bg = BehavioralBackground::build(&BehavioralInput {
            len: 3,
            types: &types,
            emb: &[None, None, None],
            energy: &[Some(-0.2), Some(-1.0), Some(0.0)],
            steadiness: &[Some(0.4), Some(0.5), Some(-1.0)],
            artist: &[None, None, None],
            profile_of: &[None, None, None],
            profile_bg: &[],
            scale: 1.0,
            has_background: false,
            plays: &[],
        });
        assert!(!bg.has_behavior());
        assert_eq!(bg.cold_weight(), 1.0);
        assert!(bg.suits_at(0), "cold start keeps calm steady instrumental");
        assert!(!bg.suits_at(1), "cold start does not assume sung tracks are background");
        assert!(!bg.suits_at(2), "explosive dynamics stay out");
    }

    /// CR-04: Global passive mass (`total_bg >= BG_COLD_MASS`) must not erase
    /// the cold prior for unheard calm instrumentals; only per-track active-
    /// only evidence or passive disruptions decay a track's local prior.
    #[test]
    fn local_cold_prior_keeps_unheard_calm_instrumentals_in_large_history() {
        use crate::test_util::{aid, line};
        const N: usize = 8;
        let inst = SongType { voice: Voice::Instrumental, ..SongType::default() };
        let sung = SongType { voice: Voice::Sung, ..SongType::default() };
        // Tracks 0..6: heavily played passive sung tracks (total_bg >> 25).
        // Track 6: unheard calm instrumental far away in sound space.
        // Track 7: active-only calm instrumental far away in sound space.
        let types = [sung, sung, sung, sung, sung, sung, inst, inst];
        let emb: Vec<Option<Vector>> = (0..N)
            .map(|i| Some(line(if i < 6 { i as f32 * 0.05 } else { 20.0 + i as f32 })))
            .collect();
        let artist: Vec<Option<ArtistId>> = (0..N).map(|i| Some(aid(i as u32))).collect();
        let mut plays = Vec::new();
        for i in 0..6 {
            for _ in 0..10 {
                plays.push(BackgroundPlay { pos: i, decay: 1.0, p_bg: 0.95, ended: Ended::Complete, touches: 0 });
            }
        }
        // Track 7 played actively 5 times -> local cold prior decays.
        for _ in 0..5 {
            plays.push(BackgroundPlay { pos: 7, decay: 1.0, p_bg: 0.05, ended: Ended::Complete, touches: 0 });
        }
        let bg = BehavioralBackground::build(&BehavioralInput {
            len: N,
            types: &types,
            emb: &emb,
            energy: &[Some(0.0); N],
            steadiness: &[Some(0.2); N],
            artist: &artist,
            profile_of: &[Some(0), Some(0), Some(0), Some(0), Some(0), Some(0), Some(1), Some(1)],
            profile_bg: &[0.95, 0.0],
            scale: 1.0,
            has_background: true,
            plays: &plays,
        });
        assert!(bg.cold_weight() < 0.4, "global cold decayed: {}", bg.cold_weight());
        assert_eq!(bg.local_cold_at(6), 1.0);
        assert!(bg.suits_at(6), "unheard calm instrumental must survive high total_bg: {}", bg.score_at(6));
        assert!(bg.score_with_basic(6, true) >= SUITS);
        assert!(!bg.suits_at(7), "active-only instrumental must be excluded: {}", bg.score_at(7));
        assert!(bg.score_with_basic(7, true) < SUITS, "active-only metadata match must also decay locally");
    }

    /// CR-02: Audio preview validation rejects loud/active previews and
    /// vocal cold-start previews while accepting calm instrumentals and
    /// previews matching the user's proven passive seeds.
    #[test]
    fn preview_validation_guards_background_candidates() {
        use crate::songtype::Lang;
        use crate::test_util::{aid, line};
        let cold = BehavioralBackground::build(&BehavioralInput {
            len: 2,
            types: &[SongType::default(); 2],
            emb: &[Some(line(0.0)), Some(line(1.0))],
            energy: &[Some(0.0), Some(0.0)],
            steadiness: &[Some(0.0), Some(0.0)],
            artist: &[None, None],
            profile_of: &[None, None],
            profile_bg: &[],
            scale: 1.0,
            has_background: false,
            plays: &[],
        });
        // Cold start: loud preview rejected; vocal preview rejected; calm instrumental accepted.
        assert!(!cold.suits_preview(&line(0.0), 1.4, -0.8, 0.85, None));
        assert!(!cold.suits_preview(&line(0.0), -0.4, 0.4, 0.5, Some(LaneKey::Sung(Lang::English))));
        assert!(cold.suits_preview(&line(0.0), -0.2, 0.3, 0.5, Some(LaneKey::Instrumental)));
        assert!(cold.suits_preview(&line(0.0), -0.2, 0.2, 0.5, None));

        // Behavioral mode: a vocal preview near proven passive seeds is accepted;
        // a loud preview far from passive seeds is rejected.
        let sung = SongType { voice: Voice::Sung, ..SongType::default() };
        let plays: Vec<BackgroundPlay> = (0..6)
            .flat_map(|i| (0..6).map(move |_| BackgroundPlay { pos: i, decay: 1.0, p_bg: 0.95, ended: Ended::Complete, touches: 0 }))
            .collect();
        let behav = BehavioralBackground::build(&BehavioralInput {
            len: 6,
            types: &[sung; 6],
            emb: &(0..6).map(|i| Some(line(i as f32 * 0.05))).collect::<Vec<_>>(),
            energy: &[Some(0.0); 6],
            steadiness: &[Some(0.0); 6],
            artist: &(0..6).map(|i| Some(aid(i as u32))).collect::<Vec<_>>(),
            profile_of: &[Some(0); 6],
            profile_bg: &[0.95],
            scale: 1.0,
            has_background: true,
            plays: &plays,
        });
        assert!(behav.suits_preview(&line(0.1), 0.1, 0.0, 0.6, Some(LaneKey::Sung(Lang::English))));
        assert!(!behav.suits_preview(&line(15.0), 1.5, -0.9, 0.88, Some(LaneKey::Sung(Lang::English))));
    }
}
