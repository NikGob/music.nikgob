use super::*;

/// One timed piece spans its own glyph advances, even across frozen rows.
pub(super) struct Syllable {
    pub(super) start: f32,
    pub(super) end: f32,
    pub(super) from: f32,
    pub(super) to: f32,
    pub(super) letters: usize,
    /// Its whitespace-delimited word ([`Timing::words`]).
    pub(super) word: usize,
    /// Its first and one past its last glyph.
    pub(super) glyphs: (usize, usize),
}

/// A written unit for «По словам»: a word, or a part of a hyphenated word
/// as it is written («do-», «dodge»), from its first letter's time to its
/// last one's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Unit {
    pub(super) start: f32,
    pub(super) end: f32,
}

pub(super) struct Timing {
    pub(super) syllables: Vec<Syllable>,
    /// Syllable index for each glyph (spaces have none).
    pub(super) glyphs: Vec<Option<usize>>,
    pub(super) units: Vec<Unit>,
    /// Unit index for each glyph (spaces have none).
    pub(super) glyph_units: Vec<Option<usize>>,
    /// Each letter's own part of its syllable's time, weighted by
    /// [`letter_weight`] (spaces have none).
    #[cfg(test)]
    pub(super) letter_times: Vec<Option<(f32, f32)>>,
    /// When each letter starts to light (and to jump) under the look the
    /// timing is for: as the front's way comes to it in the wave, or to its
    /// syllable or written word where those light whole; never before a
    /// letter written ahead of it. None for spaces, and for every letter
    /// where nothing lights by itself: karaoke follows the front, Focus by
    /// letters lights the whole line.
    pub(super) lit: Vec<Option<f32>>,
    /// Each glyph's span on the line's run of advances.
    #[cfg(test)]
    pub(super) xs: Vec<(f32, f32)>,
    /// First syllable of each whitespace-delimited word.
    pub(super) words: Vec<usize>,
    /// Total flattened glyph advance of the galley this timing was built from,
    /// used to map scale-invariant front coordinates onto scaled galleys.
    pub(super) span_x: f32,
    /// True when the line's paragraph resolves to right-to-left (Hebrew/Arabic),
    /// so karaoke sweeps and glyph onset assignment run right-to-left per row.
    pub(super) rtl: bool,
    /// The way the light goes along the line.
    pub(super) front: Front,
}

/// The light's way along a line under a look: a [`Run`] for the pieces sung
/// one after another without a pause (a whole line, when it is sung in one
/// breath), each with a front of its own that crosses it in one motion: no
/// stop and no step in its speed at a letter, a syllable or a word, and
/// never back. It waits only where the singing does, at the end of a run,
/// with the run lit whole and the next one not begun.
///
/// What it keeps time by is the look's unit: by syllables and by letters
/// the timed pieces with vowel-weighted letter marks inside them (so a held
/// syllable glides past its consonants and lingers on its vowel); by words
/// each written word, crossed evenly from its first sound to its last.
pub(super) struct Front {
    pub(super) runs: Vec<Run>,
    /// Run index for each glyph (spaces have none).
    pub(super) of: Vec<Option<usize>>,
    /// The width of the light's soft edge, px: the front is its middle.
    pub(super) edge: f32,
}

impl Front {
    /// The front for `look` over a line's pieces, and when each letter
    /// starts to light under it ([`Timing::lit`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn over(
        look: Look,
        syllables: &[Syllable],
        glyphs: &[Option<usize>],
        units: &[Unit],
        glyph_units: &[Option<usize>],
        times: &[Option<(f32, f32)>],
        xs: &[(f32, f32)],
        edge: f32,
        ease: Ease,
    ) -> (Self, Vec<Option<f32>>) {
        let n = glyphs.len();
        // Focus by letters lights the line whole: nothing goes along it.
        if look.style == Style::Focus && look.by == By::Letters {
            return (Front { runs: Vec::new(), of: vec![None; n], edge: 0.0 }, vec![None; n]);
        }
        let sweeping = look.style == Style::Karaoke;
        // Only karaoke draws the front's edge; the other looks take its
        // times.
        let edge = if sweeping { edge.max(0.0) } else { 0.0 };
        let owners = if look.words() { glyph_units } else { glyphs };
        let mut pieces: Vec<Piece> = Vec::new();
        let mut marks: Vec<(f32, f32)> = Vec::new();
        let mut piece_of: Vec<Option<usize>> = vec![None; n];
        let mut filling = None;
        for k in 0..n {
            let Some(o) = owners[k] else { continue };
            if filling != Some(o) {
                let (start, end) = if look.words() {
                    units.get(o).map_or((0.0, 0.0), |u| (u.start, u.end))
                } else {
                    (syllables[o].start, syllables[o].end)
                };
                pieces.push(Piece { start, end, from: xs[k].0, to: xs[k].1, marks: marks.len()..marks.len() });
                filling = Some(o);
            } else if let Some(piece) = pieces.last_mut() {
                // Inside a syllable (by syllables or by letters): mark each
                // letter's vowel-weighted boundary so a held syllable lingers
                // on its vowel instead of dragging across its consonants.
                if !look.words()
                    && let Some((at, _)) = times[k]
                {
                    marks.push((xs[k].0, at));
                    piece.marks.end = marks.len();
                }
                piece.to = xs[k].1;
            }
            piece_of[k] = Some(pieces.len() - 1);
        }
        let (runs, run_of) = lyrics_front::runs(&pieces, &marks, edge, ease);
        let of = piece_of.iter().map(|p| p.map(|i| run_of[i])).collect();
        let lit = if sweeping {
            vec![None; n]
        } else {
            // The wave lights letter by letter (by words the word whole).
            let by_letter = look.style == Style::Wave && !look.words();
            (0..n)
                .map(|k| piece_of[k].map(|i| runs[run_of[i]].left(if by_letter { xs[k].0 } else { pieces[i].from })))
                .collect()
        };
        (Front { runs, of, edge }, lit)
    }

    /// The unlit end of run `run`'s soft edge at `p` seconds, px along the
    /// line: the light is whole an edge's width behind it. −∞ before the run
    /// is sung (nothing of it lit), +∞ once its front has come to rest (all
    /// of it lit); the edge is past either end of the run by then, so
    /// neither is a step.
    pub(super) fn head(&self, run: usize, p: f64) -> f32 {
        let Some(run) = self.runs.get(run) else { return f32::INFINITY };
        let (start, rest) = run.times();
        if p <= start {
            f32::NEG_INFINITY
        } else if p >= rest {
            f32::INFINITY
        } else {
            run.at(p) + 0.5 * self.edge
        }
    }
}

/// The timings of the lines being sung, kept from frame to frame: a line's
/// timing and its front's way are worked out once for its layout, look and
/// settings, not every frame.
#[derive(Clone, Default)]
pub(super) struct Timings(pub(super) Vec<(u64, Arc<Timing>)>);

/// How many timings are kept: the lines sung or fading at once, twice over
/// for a change of look.
pub(super) const TIMINGS: usize = 12;

/// [`Timing::of`], kept ([`Timings`]).
pub(super) fn timing_of(ctx: &egui::Context, l: &LyricLine, g: &Galley, look: Look, pace: Pace, size: f32) -> Option<Arc<Timing>> {
    use std::hash::{Hash, Hasher};
    if l.words.is_empty() {
        return None;
    }
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (look.style as u8, look.by as u8, pace.edge(size).to_bits(), pace.smooth.to_bits()).hash(&mut h);
    for w in &l.words {
        (w.start, w.end, &w.text).hash(&mut h);
    }
    for gl in g.rows.iter().flat_map(|r| &r.row.glyphs) {
        (gl.chr, gl.advance_width.to_bits()).hash(&mut h);
    }
    let key = h.finish();
    let id = egui::Id::new("lyrics-timings");
    let kept = ctx.data(|d| {
        d.get_temp::<Arc<Timings>>(id)
            .and_then(|t| t.0.iter().find(|(k, _)| *k == key).map(|(_, v)| v.clone()))
    });
    if kept.is_some() {
        return kept;
    }
    let timing = Arc::new(Timing::of(l, g, look, pace, size)?);
    ctx.data_mut(|d| {
        let mut next = d
            .get_temp::<Arc<Timings>>(id)
            .map_or_else(Timings::default, |t| (*t).clone());
        if next.0.len() >= TIMINGS {
            next.0.remove(0);
        }
        next.0.push((key, timing.clone()));
        d.insert_temp(id, Arc::new(next));
    });
    Some(timing)
}

impl Timing {
    /// The timing of `l` laid out as `g`, by letters and on its times
    /// exactly.
    #[cfg(test)]
    pub(super) fn new(l: &LyricLine, g: &Galley) -> Option<Self> {
        Self::build(l, g, Look { style: Style::Wave, by: By::Letters }, 0.0, Ease::EXACT)
    }

    /// The timing of `l` laid out as `g` at text `size`, for `look` at
    /// `pace`: «Плавность» is how closely the front keeps to the times
    /// (for Karaoke; Wave and Focus already smooth through [`smooth_window`]
    /// and stay on the vocal beat via [`Ease::on_beat`]),
    /// «Скорость подсветки» how wide the karaoke edge is.
    pub(super) fn of(l: &LyricLine, g: &Galley, look: Look, pace: Pace, size: f32) -> Option<Self> {
        let ease = if look.style == Style::Karaoke { Ease::of(pace.smooth) } else { Ease::on_beat(pace.smooth) };
        Self::build(l, g, look, pace.edge(size), ease)
    }

    pub(super) fn build(l: &LyricLine, g: &Galley, look: Look, edge: f32, ease: Ease) -> Option<Self> {
        // By words each word crosses evenly by advance; by syllables and by
        // letters each piece's letters share its time with held duration
        // flowing onto the vowel nucleus.
        let even = look.words();
        if l.words.is_empty() {
            return None;
        }
        let mut syllables = Vec::new();
        let mut letters = Vec::new();
        let mut words = Vec::new();
        for (i, w) in l.words.iter().enumerate() {
            if i == 0 || l.words[i - 1].text.ends_with(char::is_whitespace)
                || w.text.starts_with(char::is_whitespace)
            {
                words.push(i);
            }
            let n = w.text.chars().filter(|c| !c.is_whitespace()).count();
            syllables.push(Syllable {
                start: w.start.as_secs_f32(), end: w.end.as_secs_f32().max(w.start.as_secs_f32()),
                from: 0.0, to: 0.0, letters: n, word: words.len() - 1, glyphs: (0, 0),
            });
            letters.extend(std::iter::repeat_n(i, n));
        }
        let rtl = crate::typography::is_rtl_paragraph(&l.text);
        let flat_glyphs: Vec<(char, f32)> = g
            .rows
            .iter()
            .flat_map(|r| r.row.glyphs.iter().map(|gl| (gl.chr, gl.advance_width)))
            .collect();
        let total_glyphs = flat_glyphs.len();
        // Reading/singing order of visual glyph indices: top-to-bottom across
        // rows, and right-to-left within each row for RTL paragraphs.
        let mut order: Vec<usize> = Vec::with_capacity(total_glyphs);
        let mut row_start = 0usize;
        for r in &g.rows {
            let row_end = row_start + r.row.glyphs.len();
            if rtl {
                order.extend((row_start..row_end).rev());
            } else {
                order.extend(row_start..row_end);
            }
            row_start = row_end;
        }
        let mut letters = letters.into_iter();
        let mut x = 0.0;
        let mut glyphs_ord = Vec::with_capacity(total_glyphs);
        let mut xs_ord = Vec::with_capacity(total_glyphs);
        let mut seen = vec![false; syllables.len()];
        let mut syllable_chars: Vec<Vec<char>> = vec![Vec::new(); syllables.len()];
        for &vis_k in &order {
            let (chr, adv) = flat_glyphs[vis_k];
            let syllable = if chr.is_whitespace() { None } else { letters.next() };
            if let Some(i) = syllable {
                if !seen[i] {
                    syllables[i].from = x;
                    syllables[i].glyphs.0 = vis_k;
                    seen[i] = true;
                }
                syllables[i].to = x + adv;
                syllables[i].glyphs.1 = vis_k + 1;
                syllable_chars[i].push(chr);
            }
            glyphs_ord.push(syllable);
            xs_ord.push((x, x + adv));
            x += adv;
        }
        // Each letter's own part of its syllable's time: vowels carry sustained
        // holds while consonants stay crisp and bounded (evenly by advance
        // under `even`).
        let mut per_syllable: Vec<Vec<f32>> = if even {
            Vec::new()
        } else {
            syllables
                .iter()
                .zip(&syllable_chars)
                .map(|(s, chars)| syllable_letter_durations(chars, (s.end - s.start).max(0.0)))
                .collect()
        };
        let mut pos_in_syllable = vec![0usize; syllables.len()];
        let mut elapsed = vec![0.0f32; syllables.len()];
        let times_ord: Vec<Option<(f32, f32)>> = glyphs_ord
            .iter()
            .zip(&xs_ord)
            .map(|(syllable, &(x0, x1))| {
                let i = (*syllable)?;
                let s = &syllables[i];
                if even {
                    let at = |x: f32| s.start + (s.end - s.start) * ((x - s.from) / (s.to - s.from).max(f32::EPSILON)).clamp(0.0, 1.0);
                    // The last letter ends exactly with its syllable.
                    return Some((at(x0), if x1 >= s.to - 1e-3 { s.end } else { at(x1) }));
                }
                let idx = pos_in_syllable[i];
                pos_in_syllable[i] += 1;
                let durs = &mut per_syllable[i];
                let dt = durs.get(idx).copied().unwrap_or(0.0);
                let at = (s.start + elapsed[i]).min(s.end);
                elapsed[i] += dt;
                // The last letter ends exactly with its syllable.
                let to = if idx + 1 >= durs.len() { s.end } else { (s.start + elapsed[i]).min(s.end) };
                Some((at, to))
            })
            .collect();
        let glyph_units_ord = written_units(order.iter().map(|&vis_k| flat_glyphs[vis_k].0));
        let mut spans: Vec<Option<Unit>> = vec![None; glyph_units_ord.iter().flatten().max().map_or(0, |n| n + 1)];
        for (u, t) in glyph_units_ord.iter().zip(&times_ord) {
            if let (Some(u), Some((a, b))) = (*u, *t) {
                let span = spans[u].get_or_insert(Unit { start: a, end: b });
                span.start = span.start.min(a);
                span.end = span.end.max(b);
            }
        }
        // A unit none of whose letters is timed (a text that differs from
        // its timing) lights with the one before it.
        let first = syllables.first().map_or(0.0, |s| s.start);
        let mut last = Unit { start: first, end: first };
        // Letters and units light in the order they are written: a piece
        // timed to start before one written ahead of it (a timing slip)
        // waits for it, so the light never runs back along the line.
        let mut latest = f32::NEG_INFINITY;
        let units: Vec<Unit> = spans
            .into_iter()
            .map(|u| {
                last = u.unwrap_or(last);
                latest = latest.max(last.start);
                Unit { start: latest, end: last.end.max(latest) }
            })
            .collect();
        let (front_ord, lit_ord) = Front::over(look, &syllables, &glyphs_ord, &units, &glyph_units_ord, &times_ord, &xs_ord, edge, ease);
        // Scatter reading-order vectors back into visual glyph indices.
        let mut glyphs = vec![None; total_glyphs];
        let mut glyph_units = vec![None; total_glyphs];
        let mut lit = vec![None; total_glyphs];
        let mut front_of = vec![None; total_glyphs];
        #[cfg(test)]
        let mut letter_times = vec![None; total_glyphs];
        #[cfg(test)]
        let mut xs = vec![(0.0, 0.0); total_glyphs];
        for (ord_i, &vis_k) in order.iter().enumerate() {
            glyphs[vis_k] = glyphs_ord[ord_i];
            glyph_units[vis_k] = glyph_units_ord[ord_i];
            lit[vis_k] = lit_ord[ord_i];
            front_of[vis_k] = front_ord.of[ord_i];
            #[cfg(test)]
            {
                letter_times[vis_k] = times_ord[ord_i];
                xs[vis_k] = xs_ord[ord_i];
            }
        }
        let front = Front { runs: front_ord.runs, of: front_of, edge: front_ord.edge };
        Some(Self {
            syllables,
            glyphs,
            units,
            glyph_units,
            #[cfg(test)]
            letter_times,
            lit,
            #[cfg(test)]
            xs,
            words,
            span_x: x,
            rtl,
            front,
        })
    }

    /// How high (in rest heights) the written word of syllable `s` stands
    /// at `p` by syllables: it goes up with each of its syllables, a share
    /// at a time and each with its own jump, so it is up in full once the
    /// last is sung. With the seconds since that last one's onset
    /// (negative before it), for its settling onto whole pixels.
    pub(super) fn word_jump(&self, s: usize, p: f32, speed: f32, window: f32) -> (f32, f32) {
        let w = self.syllables[s].word;
        let first = self.words[w];
        let end = self.words.get(w + 1).copied().unwrap_or(self.syllables.len()).max(first + 1);
        let onset = |i: usize| {
            let sy = &self.syllables[i];
            if sy.letters == 0 { sy.start } else { self.lit.get(sy.glyphs.0).copied().flatten().unwrap_or(sy.start) }
        };
        let height = (first..end).map(|i| jump_over(p - onset(i), speed, window)).sum::<f32>() / (end - first) as f32;
        (height, p - onset(end - 1))
    }

    fn tail_hold(&self, look: Look) -> f64 {
        let last_dur = if look.words() {
            self.units.last().map(|u| (u.end - u.start).max(0.0))
        } else {
            self.syllables.last().map(|s| (s.end - s.start).max(0.0))
        };
        last_dur.map_or(0.0, |d| final_tail_hold(d, look))
    }

    /// When the highlight finishes lighting the line's last letter under `look`
    /// and `pace` (seconds). Used so a retiring line holds its highlight until
    /// its trailing sweep finishes naturally at 1.0× playback speed, with a
    /// gentle perceptual tail-hold on fast/clipped final syllables.
    pub(super) fn finish_time(&self, look: Look, pace: Pace) -> Option<f64> {
        let tail = self.tail_hold(look);
        match look.style {
            Style::Karaoke => self.front.runs.last().map(|r| r.times().1 + tail),
            Style::Wave => {
                let last = self.lit.iter().flatten().copied().fold(f32::NEG_INFINITY, f32::max);
                last.is_finite().then(|| f64::from(last + pace.rise(Style::Wave) + smooth_window(look, pace) * 0.5) + tail)
            }
            Style::Focus => {
                let last = if look.words() {
                    self.units.iter().map(|u| u.end).fold(f32::NEG_INFINITY, f32::max)
                } else {
                    self.syllables.iter().map(|s| s.end).fold(f32::NEG_INFINITY, f32::max)
                };
                last.is_finite().then(|| f64::from(last))
            }
        }
    }
}

/// Upper duration (seconds) below which a line's final piece is treated as a
/// fast/clipped ending and granted a gentle perceptual tail-hold before retirement.
const FAST_END_CEIL: f32 = 0.22;
/// Maximum perceptual tail-hold (seconds) added for an instant/clipped final piece.
const FAST_END_HOLD: f64 = 0.14;

/// Smooth perceptual tail-hold (seconds) for rapid/clipped line endings so the
/// final syllable/word settles cleanly before retirement instead of cutting off
/// mid-word; normal endings (`>= FAST_END_CEIL`) and Focus mode add zero delay.
pub(super) fn final_tail_hold(last_dur: f32, look: Look) -> f64 {
    if look.style == Style::Focus {
        return 0.0;
    }
    let dur = last_dur.max(0.0);
    if dur >= FAST_END_CEIL {
        return 0.0;
    }
    FAST_END_HOLD * f64::from(smoothstep(1.0 - dur / FAST_END_CEIL))
}

const VOWELS: &str = "aeiouyàáâãäåæèéêëìíîïòóôõöøùúûüýÿœāăąēĕėęěīĭįıōŏőūŭůűųаеёиоуыэюяіїєўαεηιουωάέήίόύώϊϋ";

/// Asymptotic duration cap (seconds) for a single consonant unit inside a
/// genuinely sustained syllable: normal syllables flow evenly, while long
/// held notes spend their extra duration on the vowel nucleus.
const CONSONANT_HOLD_CAP: f32 = 0.135;

fn lower_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

/// Base weight for non-vowel characters: full letters weigh 1.0, while silent
/// Cyrillic modifiers (`ь`, `ъ`) and punctuation stay slightly lighter
/// without creating jarring speed jumps.
fn non_vowel_weight(c: char) -> f32 {
    if !c.is_alphanumeric() {
        0.5
    } else if matches!(lower_char(c), 'ь' | 'ъ') {
        0.6
    } else {
        1.0
    }
}

/// How much of a sustained syllable's time a letter takes: vowels, which
/// carry a held sound, more than consonants; signs and marks slightly less.
/// Letters that are syllables already (kana, hangul, hanzi) share evenly.
#[cfg(test)]
pub(super) fn letter_weight(c: char) -> f32 {
    if !c.is_alphanumeric() {
        return non_vowel_weight(c);
    }
    let lower = lower_char(c);
    if VOWELS.contains(lower) {
        2.5
    } else {
        non_vowel_weight(c)
    }
}

/// Which characters in a syllable act as the sung vowel nucleus: excludes
/// prevocalic Latin `y` («you», «yes») and silent trailing English `e`
/// («love», «time») whenever an earlier vowel carries the syllable.
fn held_vowel_mask(chars: &[char]) -> Vec<bool> {
    let lowers: Vec<char> = chars.iter().map(|&c| lower_char(c)).collect();
    let mut vowels: Vec<bool> = lowers.iter().map(|&c| VOWELS.contains(c)).collect();
    // Prevocalic Latin 'y' («you», «yes») is a consonant glide, not a held vowel.
    for i in 0..lowers.len() {
        if lowers[i] == 'y' && lowers.get(i + 1).is_some_and(|&n| VOWELS.contains(n) && n != 'y') {
            vowels[i] = false;
        }
    }
    // Silent trailing ASCII 'e' after a consonant when an earlier vowel exists
    // in the same piece («love», «time», «shine»).
    if let Some(last_alpha) = lowers.iter().rposition(|c| c.is_alphabetic())
        && lowers[last_alpha] == 'e'
        && last_alpha > 0
        && lowers[last_alpha - 1].is_alphabetic()
        && !vowels[last_alpha - 1]
        && vowels[..last_alpha].iter().any(|&v| v)
    {
        vowels[last_alpha] = false;
    }
    vowels
}

/// How strongly (0..1) a piece of `dur` seconds with `alpha_count` letters
/// shifts sustained duration onto its vowel nucleus: 0 for normal or quick
/// singing (even flow across all letters), ramping smoothly in only on
/// genuinely sustained syllables (`dur > 0.45 s` and `dur / alpha > 0.11 s`)
/// up to full vowel hold on long notes (`>= 1.05 s`, `>= 0.25 s/letter`).
fn vowel_hold_amount(dur: f32, alpha_count: usize) -> f32 {
    let per_letter = dur / alpha_count.max(1) as f32;
    smoothstep((dur - 0.45) / 0.60) * smoothstep((per_letter - 0.11) / 0.14)
}

/// Distributes `dur` seconds across `chars` of one timed syllable/piece:
/// normal/short pieces share time smoothly and evenly across letters (no
/// abrupt vowel/consonant speed whipsaw), while genuinely sustained notes
/// smoothly ramp into vowel-holding where each consonant saturates toward
/// [`CONSONANT_HOLD_CAP`] so the sustained hold flows onto the vowel(s).
pub(super) fn syllable_letter_durations(chars: &[char], dur: f32) -> Vec<f32> {
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }
    if dur <= 0.0 {
        return vec![0.0; n];
    }
    let vowels = held_vowel_mask(chars);
    let mut even_w = Vec::with_capacity(n);
    let mut total_even = 0.0f32;
    let mut alpha_count = 0usize;
    let (mut w_vowel, mut w_non) = (0.0f32, 0.0f32);
    for (&c, &is_v) in chars.iter().zip(&vowels) {
        if c.is_alphanumeric() {
            alpha_count += 1;
        }
        let w_e = if is_v { 1.0 } else { non_vowel_weight(c) };
        total_even += w_e;
        even_w.push(w_e);
        if is_v {
            w_vowel += 2.5;
        } else {
            w_non += w_e;
        }
    }
    let total_even = total_even.max(f32::EPSILON);
    let hold = vowel_hold_amount(dur, alpha_count);
    if hold <= 0.0 || w_vowel <= 0.0 || w_non <= 0.0 {
        return even_w.into_iter().map(|w| dur * w / total_even).collect();
    }
    let total_held = (w_vowel + w_non).max(f32::EPSILON);
    let t_lin = dur / total_held;
    let ratio = t_lin / CONSONANT_HOLD_CAP;
    let r2 = ratio * ratio;
    let t_non_unit = t_lin / (1.0 + r2 * r2).sqrt().sqrt();
    let non_total = (t_non_unit * w_non).min(dur);
    let t_vowel_unit = (dur - non_total).max(0.0) / w_vowel;
    even_w
        .into_iter()
        .zip(&vowels)
        .map(|(w_e, &is_v)| {
            let d_even = dur * w_e / total_even;
            let d_held = if is_v { 2.5 * t_vowel_unit } else { w_e * t_non_unit };
            d_even + (d_held - d_even) * hold
        })
        .collect()
}

/// The written unit of each char (whitespace has none): words, and the
/// parts of a hyphenated word as written, the hyphen ending its part
/// («do-dodge» is «do-» and «dodge»). A hyphen with no letter before it
/// («-то») does not split.
pub(super) fn written_units(chars: impl IntoIterator<Item = char>) -> Vec<Option<usize>> {
    let mut out = Vec::new();
    let mut count = 0;
    // The last char of the unit being read, and whether it has a letter.
    let mut prev: Option<char> = None;
    let mut lettered = false;
    for c in chars {
        if c.is_whitespace() {
            out.push(None);
            prev = None;
            continue;
        }
        let split = prev.is_some_and(|p| matches!(p, '-' | '\u{2010}' | '\u{2011}') && lettered && c.is_alphanumeric());
        if prev.is_none() || split {
            count += 1;
            lettered = false;
        }
        lettered |= c.is_alphanumeric();
        out.push(Some(count - 1));
        prev = Some(c);
    }
    out
}

/// How a letter or word moves and lights up as it is sung: «Скорость
/// прыжка» and «Скорость подсветки».
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Pace {
    /// How fast a jump goes up and settles (1: Material's expressive fast
    /// spatial spring).
    pub(super) jump: f32,
    /// 0 lights up smoothly .. 1 at once.
    pub(super) light: f32,
    /// «Плавность»: 0 by the times exactly .. 1 smooth.
    pub(super) smooth: f32,
}

impl Pace {
    pub(super) fn of(prefs: &Prefs) -> Self {
        Pace {
            jump: prefs.lyrics_jump_speed.clamp(0.5, 2.0),
            light: prefs.lyrics_light_speed.clamp(0.0, 1.0),
            smooth: prefs.lyrics_smooth.clamp(0.0, 1.0),
        }
    }

    /// The seconds every motion is averaged over («Плавность»): a letter's
    /// pop or step spreads over it, so neighbouring letters move together.
    pub(super) fn window(self) -> f32 {
        self.smooth * SMOOTH_WINDOW
    }

    /// Seconds a letter or word takes to light up (90 % of the way), never
    /// less than [`LIGHT_FLOOR`]; focus brightens [`FOCUS_CALM`] times slower.
    pub(super) fn rise(self, style: Style) -> f32 {
        let rise = (0.5 * (1.0 - self.light) * (1.0 - self.light)).max(LIGHT_FLOOR);
        if style == Style::Focus { rise * FOCUS_CALM } else { rise }
    }

    /// The soft edge of the karaoke front at text `size`, which is how long
    /// a letter it crosses takes to light up: about a letter wide at the
    /// default «Скорость подсветки» (a letter is some 0.55 of the size), a
    /// fifth of one at once (still no hard cut), two and a half at the
    /// smoothest.
    pub(super) fn edge(self, size: f32) -> f32 {
        size * (0.12 + 1.3 * (1.0 - self.light))
    }
}

/// The shortest a letter or word takes to light up, at the fastest
/// «Скорость подсветки»: three frames or so, a quick ease where lighting at
/// once was a switch.
pub(super) const LIGHT_FLOOR: f32 = 0.05;
/// Focus brightens words this many times slower than the others light them.
pub(super) const FOCUS_CALM: f32 = 2.2;
/// How lit (0..1 from the unsung tone to the lit one) the whole current
/// line is under Focus by syllables or words: readable, and plainly dimmer
/// than the piece being sung, which alone is lit in full.
pub(super) const FOCUS_LINE: f32 = 0.3;
/// Seconds a piece takes to go back to the line's tone once it is sung.
pub(super) const FOCUS_FALL: f32 = 0.25;
/// A piece stands out for at least this long, however short it is sung.
pub(super) const FOCUS_HOLD: f32 = 0.25;

/// How much (0..1) a piece sung from `start` to `end` stands out at `p`
/// under Focus: up as it starts (see [`light_over`]), back down over
/// [`FOCUS_FALL`] once it is sung. Nothing stays lit behind it: Focus has
/// no fill.
pub(super) fn focus_pulse(p: f32, start: f32, end: f32, rise: f32, window: f32) -> f32 {
    let end = end.max(start + FOCUS_HOLD) + 0.5 * window;
    let down = ((p - end) / FOCUS_FALL).clamp(0.0, 1.0);
    light_over(p - start, rise, window) * (1.0 - down * down * (3.0 - 2.0 * down))
}

/// A run of pieces closer together than [`FOCUS_HOLD`] is a quick one:
/// each piece goes back as the next one starts to light, over at least
/// this long, so two never stand out in full together.
pub(super) const FOCUS_QUICK_FALL: f32 = 0.1;
/// In a quick run a piece stands out for at least this long, so a piece
/// sung in a blink still shows.
pub(super) const FOCUS_QUICK_LIT: f32 = 0.05;
/// A next piece this close to one's start is sung with it, not after it.
pub(super) const FOCUS_TOGETHER: f32 = 0.01;

/// [`focus_pulse`] for a piece the next one of its line starts after at
/// `next`. In a quick run (the next one starting before [`FOCUS_HOLD`] is
/// over) the piece stands out until the next one starts to light (for
/// [`FOCUS_QUICK_LIT`] at least) and goes back as quickly as the run goes
/// on, never quicker than [`FOCUS_QUICK_FALL`]: the light passes from one
/// to the next instead of a row of them staying lit. A piece with room
/// after it is lit as [`focus_pulse`] lights it.
pub(super) fn focus_pulse_before(p: f32, start: f32, end: f32, next: Option<f32>, rise: f32, window: f32) -> f32 {
    let Some(next) = next.filter(|&n| n > start + FOCUS_TOGETHER && n < start + FOCUS_HOLD) else {
        return focus_pulse(p, start, end, rise, window);
    };
    let hold = (next - ONSET_LEAD).max(start + FOCUS_QUICK_LIT);
    let fall = (next - start).clamp(FOCUS_QUICK_FALL, FOCUS_FALL);
    light_over(p - start, rise, window) * (1.0 - smoothstep((p - hold) / fall))
}

/// The averaging window at full «Плавность», in seconds: two or three sung
/// letters.
pub(super) const SMOOTH_WINDOW: f32 = 0.4;

/// «Плавность» for the lights and jumps of the wave and of Focus: the
/// window each is spread over. Karaoke has none: its front takes
/// «Плавность» as how closely it keeps to the times ([`Ease`]).
pub(super) fn smooth_window(look: Look, pace: Pace) -> f32 {
    if look.style == Style::Karaoke { 0.0 } else { pace.window() }
}

/// A letter or word starts lighting up (and jumping) this long before its
/// time, so the motion lands on the voice.
pub(super) const ONSET_LEAD: f32 = 0.03;

/// How lit (0..1) a letter or word is `t` seconds after its onset: from just
/// before it, up on a critically damped spring that is 90 % there after
/// `rise` seconds (at once for 0). Only ever rises.
pub(super) fn light_up(t: f32, rise: f32) -> f32 {
    let t = t + ONSET_LEAD;
    if t <= 0.0 {
        return 0.0;
    }
    if rise < 0.005 {
        return 1.0;
    }
    // (1 + ωt)·e^(−ωt) falls to 0.1 at ωt ≈ 3.89.
    let w = 3.89 / rise;
    (1.0 - Spring::new(1.0, w * w).solve(1.0, 0.0, t).0).clamp(0.0, 1.0)
}

/// [`light_up`] averaged over `window` seconds around `t` («Плавность»),
/// exactly (by its integral): it starts half a window early and takes a
/// window longer, still rising only and continuous even when lighting at once.
pub(super) fn light_over(t: f32, rise: f32, window: f32) -> f32 {
    if window <= 0.0 {
        return light_up(t, rise);
    }
    // ∫ light_up from its start: s + (2 + ωs)·e^(−ωs)/ω − 2/ω, or s at once.
    let area = |t: f32| {
        let s = t + ONSET_LEAD;
        if s <= 0.0 {
            0.0
        } else if rise < 0.005 {
            s
        } else {
            let w = 3.89 / rise;
            s + ((2.0 + w * s) * (-w * s).exp() - 2.0) / w
        }
    };
    ((area(t + window * 0.5) - area(t - window * 0.5)) / window).clamp(0.0, 1.0)
}

/// [`jump_height`] averaged over `window` seconds around `t`: the pop
/// spreads into a gentle rise, so the letters around the one being sung
/// rise and settle with it, a bump travelling along the line.
pub(super) fn jump_over(t: f32, speed: f32, window: f32) -> f32 {
    const SAMPLES: usize = 9;
    if window <= 0.0 {
        return jump_height(t, speed);
    }
    (0..SAMPLES).map(|i| jump_height(t - window * 0.5 + window * i as f32 / (SAMPLES - 1) as f32, speed)).sum::<f32>()
        / SAMPLES as f32
}

/// How high a jump is `t` seconds after its onset, in rest heights: off the
/// line at once with a kick, over the top (about 1.6) some 70 ms later, then
/// down onto its rest height (1) on Material's expressive fast spatial
/// spring; `speed` times faster or slower.
pub(super) fn jump_height(t: f32, speed: f32) -> f32 {
    let t = t + ONSET_LEAD;
    if t <= 0.0 {
        return 0.0;
    }
    let k = speed.clamp(0.25, 4.0);
    let base = nikgob_motion::tokens::EXPRESSIVE_FAST_SPATIAL;
    let spring = Spring::new(base.damping_ratio, base.stiffness * k * k);
    1.0 + spring.solve(-1.0, JUMP_KICK * k, t).0
}

/// The jump's upward speed at its onset, in rest heights a second.
pub(super) const JUMP_KICK: f32 = 60.0;
/// A jump is averaged over at least this many seconds, whatever «Плавность»
/// is: its kick comes in over a few frames instead of in one.
pub(super) const JUMP_EASE: f32 = 0.05;
/// A jump at speed 1 is at rest (within a hundredth of a pixel) after this.
pub(super) const JUMP_SETTLE: f32 = 0.4;
/// A sung wave letter (or word) rests this high, in text sizes, at jump 1.
pub(super) const RISE: f32 = 0.15;

/// How far (0..1) a wave lift is drawn on whole pixels: from none while it
/// moves to all within [`CRISP`] seconds of coming to rest (`rested`
/// seconds ago, negative while it still moves), and back to none as its
/// line's `hold` leaves 1 (it moves again then, going down).
pub(super) fn crisp_lift(rested: f32, hold: f32) -> f32 {
    let smooth = |x: f32| {
        let x = x.clamp(0.0, 1.0);
        x * x * (3.0 - 2.0 * x)
    };
    smooth(rested / CRISP) * smooth((hold - 0.9) / 0.1)
}

/// Seconds a lift at rest takes to settle onto whole pixels.
pub(super) const CRISP: f32 = 0.15;

/// How long a held note's extra glow takes to settle after it ends.
pub(super) const SETTLE: f32 = 0.3;
/// Seconds a held note takes to come up to what sets it apart.
pub(super) const HELD_IN: f32 = 0.35;
/// How far (0..1 from the unsung tone to the lit one) the letters of a held
/// note brighten ahead of the karaoke front while the note is held: the
/// front goes through it slowly, and the note reads as held, not as stuck.
pub(super) const HELD_WARM: f32 = 0.25;

pub(super) fn smoothstep(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

/// How much of a held note (0..1) a piece sung over `secs` seconds with
/// `letters` letters is: none at a speaking pace, whole from 1.2 s on with
/// a quarter of a second or more a letter (a long word sung at its usual
/// pace is none). No threshold: a note a little shorter is set apart a
/// little less.
pub(super) fn held_note(secs: f32, letters: usize) -> f32 {
    smoothstep((secs - 0.6) / 0.6) * smoothstep((secs / letters.max(1) as f32 - 0.12) / 0.13)
}

/// How far (0..1) a note held from `start` has come up at `pos`.
pub(super) fn held_in(start: f32, pos: f32) -> f32 {
    smoothstep((pos - start) / HELD_IN)
}

/// 1 while the note is held, then down to 0 over [`SETTLE`].
pub(super) fn held_envelope(end: f32, pos: f32) -> f32 {
    smoothstep(1.0 - (pos - end) / SETTLE)
}

#[allow(clippy::too_many_arguments)]
/// `pos` is where the line is sung up to: the position while it is
/// current, and after that on as it fades ([`RetireState`]), so nothing in it
/// jumps when it stops being current; it only goes back with `hold`: how
/// far (0..1) its sung pieces are lit (and its wave pieces up), 1 while it
/// is current and eased down after its highlight completes. `timing` is the
/// line's for `look` ([`Timing::of`]).
pub(super) fn timed_line(painter: &egui::Painter, g: &Arc<Galley>, line: Rect, timing: &Timing, pos: Duration,
    focus: f32, hold: f32, size: f32, look: Look, base: Color32, lit: Color32, prefs: &Prefs, fade: Option<Fade>)
{
    timed_line_scaled(painter, g, line, timing, 1.0, pos, focus, hold, size, look, base, lit, prefs, fade);
}

#[allow(clippy::too_many_arguments)]
/// Like [`timed_line`], mapping `timing`'s front coordinates by `scale_x` onto
/// a scaled copy `g` of the galley `timing` was built from.
pub(super) fn timed_line_scaled(painter: &egui::Painter, g: &Arc<Galley>, line: Rect, timing: &Timing, scale_x: f32, pos: Duration,
    focus: f32, hold: f32, size: f32, look: Look, base: Color32, lit: Color32, prefs: &Prefs, fade: Option<Fade>)
{
    let style = look.style;
    let pace = Pace::of(prefs);
    // A piece under Focus lights as fast as any other (the calm rise is the
    // whole line's, by letters).
    let rise = pace.rise(if style == Style::Focus { Style::Wave } else { style });
    let window = smooth_window(look, pace);
    let p = pos.as_secs_f32();
    // Karaoke: each run of pieces is lit up to its own soft front, whatever
    // the step ([`Front`]); a piece never lights at once.
    let sweeping = style == Style::Karaoke;
    let front = &timing.front;
    let feather = front.edge * scale_x;
    let at = pos.as_secs_f64();
    let theme = Theme::get(painter.ctx());
    let glow_color = crate::lerp_color(lit, theme.scheme.primary, 0.3);
    let ppp = super::super::stage::ppp(painter.ctx());
    let hold = hold.clamp(0.0, 1.0);
    // Karaoke: the sung words float up as the light comes to them
    // («Подъём спетого»), easing onto whole physical pixels only as the line
    // settles at rest so size and hold transitions never jump by 1 px.
    let float_up = if sweeping && !theme.reduced_motion {
        let raw = KARAOKE_RISE * size * prefs.lyrics_lift.clamp(0.0, 1.0) * hold;
        let snapped = (raw * ppp).round() / ppp;
        let rest_snap = smoothstep((focus - 0.92) / 0.08) * smoothstep((hold - 0.92) / 0.08);
        raw + (snapped - raw) * rest_snap
    } else {
        0.0
    };
    let n = timing.glyphs.len();
    let mut inks = Vec::with_capacity(n);
    let mut glows = if prefs.lyrics_glow { Vec::with_capacity(n) } else { Vec::new() };
    // «Высота прыжка», within its row's range whatever was stored.
    let jump = wave_jump(prefs);
    let mut words = WordJumps::default();
    // The run of the last glyph that had one, and where its front is: a
    // glyph with no run of its own (a space, a letter past the timed text)
    // goes with the run before it.
    let mut run = (usize::MAX, f32::NEG_INFINITY);
    for (k, glyph) in timing.glyphs.iter().enumerate() {
        let syllable = glyph.map(|s| &timing.syllables[s]);
        // A note held long stands out while it is held: under karaoke, and
        // in every look by syllables. It goes with the line's hold.
        let held = syllable
            .filter(|s| (sweeping || look.by == By::Syllables) && p > s.start)
            .map_or(0.0, |s| held_note(s.end - s.start, s.letters) * held_in(s.start, p) * hold);
        let swell = syllable.map_or(0.0, |s| held * held_envelope(s.end, p));
        // When the piece this glyph goes with starts to light.
        let onset = timing.lit.get(k).copied().flatten();
        // Focus has no fill: the line is bright as a whole and the piece
        // being sung a little brighter, only while it is sung.
        let on = onset.map(|at| match piece_end(timing, k, look).filter(|_| style == Style::Focus) {
            Some(end) => FOCUS_LINE + (1.0 - FOCUS_LINE) * focus_pulse_before(p, at, end, piece_next(timing, k, look), rise, window),
            None => light_over(p - at, rise, window),
        });
        // Karaoke and Focus keep one baseline: sung and unsung words never
        // drift apart (that read as broken text), a word with a held note
        // too (it glows instead). Reduced motion keeps the wave down as
        // well (it only lights up).
        // How much (0..1) of the wave's crest this glyph is on.
        let mut crest = 0.0;
        // How much bigger the glyph is drawn: a wave piece swells a little
        // on its pop.
        let mut grow = 0.0;
        let lift = match onset {
            Some(at) if style == Style::Wave && !theme.reduced_motion => {
                // The jump's speed scales its smoothing window too; with
                // no window it still eases off the line ([`JUMP_EASE`]).
                let spread = (window / pace.jump).max(JUMP_EASE);
                // The piece's own jump: its height by letters and words,
                // its pop by syllables too.
                let own = jump_over(p - at, pace.jump, spread);
                // By syllables the whole written word goes up with them
                // (worked out once for all its letters).
                let (height, t) = match glyph.filter(|_| look.by == By::Syllables) {
                    Some(s) => words.get(timing, s, p, pace.jump, spread),
                    None => (own, p - at),
                };
                // Up while it is sung, then down to where sung text rests:
                // the crest goes along the line with the voice, and a held
                // note stays up for as long as it is held.
                // It comes down on a spring that lands a touch below where
                // sung text rests and bounces back ([`land`]).
                let sinks = wave_end(timing, k, look).map_or(f32::INFINITY, |end| end + WAVE_STAY);
                let sunk = land(p - sinks, pace.jump);
                crest = (1.0 - sunk).clamp(0.0, 1.0);
                let lift = height * (1.0 - (1.0 - WAVE_REST) * sunk) * RISE * size * jump * hold;
                // The piece's own pop over the top swells it a little.
                let pop = (own - 1.0).max(0.0);
                grow = (JUMP_SWELL * pop).min(SWELL_MAX) * crest * hold * jump.min(1.0);
                // At rest on whole pixels, so a raised word is as crisp as
                // the rest; in motion to the fraction, so it never steps.
                // It eases between the two, so it never steps onto or off
                // the pixel either: off them before it sinks, onto them
                // again once it is down.
                let up = crisp_lift(t + ONSET_LEAD - (JUMP_SETTLE / pace.jump + spread), hold) * smoothstep((sinks - p) / WAVE_STAY);
                let crisp = up.max(crisp_lift(p - (sinks + WAVE_FALL / pace.jump), hold));
                lift + ((lift * ppp).round() / ppp - lift) * crisp
            }
            _ => 0.0,
        };
        if sweeping
            && let Some(r) = front.of.get(k).copied().flatten()
            && r != run.0
        {
            run = (r, front.head(r, at));
        }
        // A glyph of the line the front goes along: in `ahead` until its
        // run's front comes to it and in `behind` once the front is past.
        let head = if run.1.is_finite() { run.1 * scale_x } else { run.1 };
        // Lit, it has floated up by the whole `float_up`; under the front's
        // soft edge by as much as the light at its middle.
        let swept = |ahead: Color32, behind: Color32| {
            if head == f32::INFINITY {
                Ink::solid(behind, lift + float_up)
            } else if head == f32::NEG_INFINITY {
                Ink::solid(ahead, lift)
            } else {
                Ink { lift, base: ahead, lit: behind, head, feather, rise: float_up, grow: 0.0 }
            }
        };
        let ink = match on {
            Some(on) => Ink::solid(crate::lerp_color(base, lit, on * hold), lift),
            // A held note warms up ahead of the front, and only ever gets
            // brighter: the front lights it whole as it goes through.
            None if sweeping => swept(crate::lerp_color(base, lit, HELD_WARM * held), lit),
            None => Ink::solid(lit, lift),
        };
        inks.push(Ink { grow, ..ink });
        if prefs.lyrics_glow {
            // Total normalized glow budget spread evenly across all 8 symmetric taps.
            let strength = (focus * (0.18 + 0.10 * swell)).clamp(0.0, 0.28);
            let glow_ink = |s: f32| glow_color.gamma_multiply(s.clamp(0.0, 0.28));
            let glow_of = match (on, style) {
                // The wave's light is strongest on its crest.
                (Some(on), Style::Wave) => Ink::solid(glow_ink(strength * on * (WAVE_GLOW_REST + (WAVE_GLOW_CREST - WAVE_GLOW_REST) * crest)), lift),
                (Some(on), _) => Ink::solid(glow_ink(strength * on), lift),
                (None, Style::Karaoke) => swept(Color32::TRANSPARENT, glow_ink(strength)),
                (None, Style::Focus) if !look.words() => Ink::solid(glow_ink(strength), lift),
                _ => Ink::solid(Color32::TRANSPARENT, lift),
            };
            glows.push(Ink { grow, ..glow_of });
        }
    }
    // Every glyph is drawn once, whole, in its own place and colour: no clip
    // edge between pieces, so no seam, cut overhang or second copy shows.
    // In a soft band at the view's edge the colours thin by height too.
    let put = |pos: egui::Pos2, g: Arc<Galley>, fallback: Color32| {
        let (pos, g) = afloat(painter, pos, &g);
        let g = through(&g, pos, None, fade).unwrap_or(g);
        painter.galley(pos, g, fallback);
    };
    if prefs.lyrics_glow && glows.iter().any(|i| i.lit.a() > 0) {
        let g = inked_dir(g, timing.rtl, |k| glows.get(k).copied().unwrap_or_else(|| Ink::solid(Color32::TRANSPARENT, 0.0)));
        let radius = GLOW_RADIUS_PX / ppp.max(0.5);
        put(line.min, glow_galley(&g, None, radius), glow_color);
    }
    put(line.min, inked_dir(g, timing.rtl, |k| inks.get(k).copied().unwrap_or_else(|| Ink::solid(lit, 0.0))), lit);
}

/// When the piece glyph `k` lights with under `look` ([`Timing::lit`]) is
/// sung: its written unit by words, else its syllable.
pub(super) fn piece_end(timing: &Timing, k: usize, look: Look) -> Option<f32> {
    if look.words() {
        timing.glyph_units.get(k).copied().flatten().map(|u| timing.units[u].end)
    } else {
        timing.glyphs.get(k).copied().flatten().map(|s| timing.syllables[s].end)
    }
}

/// When the piece after the one glyph `k` lights with under `look` starts
/// (its next written unit by words, else its next syllable); `None` for
/// the last of its line.
pub(super) fn piece_next(timing: &Timing, k: usize, look: Look) -> Option<f32> {
    if look.words() {
        let u = timing.glyph_units.get(k).copied().flatten()?;
        timing.units.get(u + 1).map(|n| n.start)
    } else {
        let s = timing.glyphs.get(k).copied().flatten()?;
        timing.syllables.get(s + 1).map(|n| n.start)
    }
}

/// The highest «Высота прыжка» the setting has.
pub(super) const WAVE_JUMP_MAX: f32 = 2.0;

/// «Высота прыжка» as drawn: within `0..=`[`WAVE_JUMP_MAX`] whatever the
/// prefs file says, nothing for one that is not a finite number.
pub(super) fn wave_jump(prefs: &Prefs) -> f32 {
    let v = prefs.lyrics_wave_jump;
    if v.is_finite() { v.clamp(0.0, WAVE_JUMP_MAX) } else { 0.0 }
}

/// The jumps of a line's written words by syllables within one frame:
/// each worked out once ([`Timing::word_jump`]) for all its letters, which
/// come one after another.
#[derive(Default)]
pub(super) struct WordJumps {
    last: Option<(usize, (f32, f32))>,
}

impl WordJumps {
    /// [`Timing::word_jump`] for syllable `s`, from the last one when `s`
    /// is in the same word (`p`, `speed` and `window` are the frame's, the
    /// same for every letter).
    pub(super) fn get(&mut self, timing: &Timing, s: usize, p: f32, speed: f32, window: f32) -> (f32, f32) {
        let w = timing.syllables[s].word;
        if let Some((was, jump)) = self.last
            && was == w
        {
            return jump;
        }
        let jump = timing.word_jump(s, p, speed, window);
        self.last = Some((w, jump));
        jump
    }
}

/// When the piece glyph `k` rises with in the wave is sung: its letter's
/// syllable by letters, its whole written word by syllables (the word goes
/// up with them) and by words.
pub(super) fn wave_end(timing: &Timing, k: usize, look: Look) -> Option<f32> {
    let s = timing.glyphs.get(k).copied().flatten();
    match look.by {
        By::Letters => s.map(|s| timing.syllables[s].end),
        By::Words => piece_end(timing, k, look).or_else(|| s.map(|s| timing.syllables[s].end)),
        By::Syllables => s.map(|s| {
            let w = timing.syllables[s].word;
            let first = timing.words[w];
            let end = timing.words.get(w + 1).copied().unwrap_or(timing.syllables.len()).max(first + 1);
            timing.syllables[end - 1].end
        }),
    }
}

/// A sung wave piece stays on the crest this long after it is sung.
pub(super) const WAVE_STAY: f32 = 0.08;
/// Seconds it takes to come down from the crest to where sung text rests.
pub(super) const WAVE_FALL: f32 = 0.45;
/// Where sung text rests, as a share of the crest's height.
pub(super) const WAVE_REST: f32 = 0.35;
/// The glow of sung text at rest and on the crest, against the other looks'.
pub(super) const WAVE_GLOW_REST: f32 = 0.6;
pub(super) const WAVE_GLOW_CREST: f32 = 1.8;
/// How much a wave piece swells for each rest height its pop goes over
/// the top (the pop goes some 0.6 over), and at most.
pub(super) const JUMP_SWELL: f32 = 0.12;
pub(super) const SWELL_MAX: f32 = 0.08;
/// How high sung karaoke text floats at «Подъём спетого» 100 %, in text
/// sizes: two or three pixels.
pub(super) const KARAOKE_RISE: f32 = 0.06;

/// How far (0..1, a little past 1 on its bounce) a wave piece has come
/// down from its crest `t` seconds after it starts down: on a spring with
/// the expressive spatial springs' bounce (fast spatial damping, default
/// spatial stiffness), which lands a touch below where sung text rests and
/// settles back within [`WAVE_FALL`]; `speed` times faster or slower.
pub(super) fn land(t: f32, speed: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    let k = speed.clamp(0.25, 4.0);
    let spring = Spring::new(
        nikgob_motion::tokens::EXPRESSIVE_FAST_SPATIAL.damping_ratio,
        nikgob_motion::tokens::EXPRESSIVE_DEFAULT_SPATIAL.stiffness * k * k,
    );
    1.0 + spring.solve(-1.0, 0.0, t).0
}

/// Physical-pixel radius of the symmetric lyric glow halo.
const GLOW_RADIUS_PX: f32 = 0.95;

/// Symmetric 8-direction normalized glow kernel (3x3 binomial outer ring:
/// cardinals carry 2/12 each, diagonals carry 1/12 each, sum = 1.0).
pub(super) const GLOW_TAPS: [(egui::Vec2, f32); 8] = {
    let d = std::f32::consts::FRAC_1_SQRT_2;
    [
        (vec2(1.0, 0.0), 2.0 / 12.0),
        (vec2(-1.0, 0.0), 2.0 / 12.0),
        (vec2(0.0, 1.0), 2.0 / 12.0),
        (vec2(0.0, -1.0), 2.0 / 12.0),
        (vec2(d, d), 1.0 / 12.0),
        (vec2(-d, d), 1.0 / 12.0),
        (vec2(d, -d), 1.0 / 12.0),
        (vec2(-d, -d), 1.0 / 12.0),
    ]
};

/// Combines all 8 symmetric weighted glow copies of `g` into a single galley
/// mesh so the glow composites once with identical subpixel offsets on every
/// axis and zero directional bias.
pub(super) fn glow_galley(g: &Galley, color: Option<Color32>, radius: f32) -> Arc<Galley> {
    let mut out = g.clone();
    let (mut vertices_all, mut indices_all) = (0usize, 0usize);
    for placed in &mut out.rows {
        let mut row = (*placed.row).clone();
        let src = &row.visuals.mesh;
        let base_verts = &src.vertices;
        let base_indices = &src.indices;
        let mut mesh = egui::epaint::Mesh::with_texture(src.texture_id);
        mesh.vertices.reserve(base_verts.len() * GLOW_TAPS.len());
        mesh.indices.reserve(base_indices.len() * GLOW_TAPS.len());
        for (dir, weight) in GLOW_TAPS {
            let offset = dir * radius;
            let base = mesh.vertices.len() as u32;
            for v in base_verts {
                let c = color.unwrap_or(v.color).gamma_multiply(weight);
                mesh.vertices.push(egui::epaint::Vertex {
                    pos: v.pos + offset,
                    uv: v.uv,
                    color: c,
                });
            }
            mesh.indices.extend(base_indices.iter().map(|&idx| base + idx));
        }
        row.visuals.glyph_index_start = 0;
        row.visuals.glyph_vertex_range = 0..mesh.vertices.len();
        row.visuals.mesh_bounds = row.visuals.mesh_bounds.expand(radius);
        vertices_all += mesh.vertices.len();
        indices_all += mesh.indices.len();
        row.visuals.mesh = mesh;
        placed.row = Arc::new(row);
    }
    out.mesh_bounds = out.mesh_bounds.expand(radius);
    out.num_vertices = vertices_all;
    out.num_indices = indices_all;
    Arc::new(out)
}

/// A soft symmetric light around the whole line `g` in `color` at `strength`,
/// spread evenly across all 8 directions in a single physical-pixel halo mesh.
pub(super) fn glow(painter: &egui::Painter, g: &Arc<Galley>, line: Rect, color: Color32, strength: f32, fade: Option<Fade>) {
    if strength <= 0.001 {
        return;
    }
    let ppp = super::super::stage::ppp(painter.ctx()).max(0.5);
    let total = (strength * 1.8).clamp(0.0, 0.26);
    let halo = glow_galley(g, Some(color.gamma_multiply(total)), GLOW_RADIUS_PX / ppp);
    let (pos, halo) = afloat(painter, line.min, &halo);
    let halo = through(&halo, pos, None, fade).unwrap_or(halo);
    painter.galley(pos, halo, color);
}

/// The small line under a lyric line: its translation, else romanization.
pub(super) fn sub(l: &LyricLine) -> Option<&str> {
    l.translation.as_deref().or(l.romanization.as_deref())
}

#[cfg(test)]
pub(super) fn glyph_count(g: &Galley) -> usize {
    g.rows.iter().map(|r| r.row.glyphs.len()).sum::<usize>().max(1)
}

/// How one glyph is painted: raised by `lift` px and lit along the line: in
/// `lit` up to `head - feather` px of its advances (rows flattened), fading
/// to `base` at `head` (a hard edge when `feather` is 0). It floats up
/// `rise` px more as lit as its middle is, and is drawn `grow` bigger
/// about the middle of its foot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Ink {
    pub(super) lift: f32,
    pub(super) base: Color32,
    pub(super) lit: Color32,
    pub(super) head: f32,
    pub(super) feather: f32,
    pub(super) rise: f32,
    pub(super) grow: f32,
}

impl Ink {
    pub(super) fn solid(color: Color32, lift: f32) -> Self {
        Ink { lift, base: color, lit: color, head: f32::INFINITY, feather: 0.0, rise: 0.0, grow: 0.0 }
    }

    pub(super) fn uniform(self) -> bool {
        self.base == self.lit || self.head == f32::INFINITY
    }

    /// How lit (0..1) the line is `x` px along its advances.
    pub(super) fn light(self, x: f32) -> f32 {
        if self.head == f32::INFINITY {
            1.0
        } else if self.feather <= 0.0 {
            f32::from(x < self.head)
        } else {
            ((self.head - x) / self.feather).clamp(0.0, 1.0)
        }
    }

    pub(super) fn at(self, x: f32) -> Color32 {
        if self.uniform() { self.lit } else { crate::lerp_color(self.base, self.lit, self.light(x)) }
    }
}

/// `g` with each glyph (numbered over all rows) painted as `ink` says, as
/// one galley for one draw: vertex colours instead of clip rects, which the
/// renderer rounds to whole pixels (a front that stepped, slivers of a
/// neighbour's ink in the wrong colour or height) and which cut glyphs that
/// reach past their advance.
#[cfg(test)]
pub(super) fn inked(g: &Galley, ink: impl Fn(usize) -> Ink) -> Arc<Galley> {
    inked_dir(g, false, ink)
}

pub(super) fn inked_dir(g: &Galley, rtl: bool, ink: impl Fn(usize) -> Ink) -> Arc<Galley> {
    let mut out = g.clone();
    let (mut k, mut x) = (0, 0.0);
    let mut bounds = Rect::NOTHING;
    let (mut vertices, mut indices) = (0, 0);
    for placed in &mut out.rows {
        let row = &placed.row;
        let src = &row.visuals.mesh;
        let mut mesh = egui::epaint::Mesh::with_texture(src.texture_id);
        let mut firsts = Vec::with_capacity(row.glyphs.len());
        let row_offset = x;
        let row_w: f32 = if rtl { row.glyphs.iter().map(|gl| gl.advance_width).sum() } else { 0.0 };
        for gl in &row.glyphs {
            firsts.push(mesh.vertices.len() as u32);
            // The line's run of advances at this glyph's x is `along` + x.
            let along = x - gl.pos.x;
            x += gl.advance_width;
            let i = k;
            k += 1;
            if gl.uv_rect.is_nothing() {
                continue;
            }
            let first = gl.first_vertex as usize;
            if let Some(q) = src.vertices.get(first..first + 4) {
                if rtl {
                    ink_quad_rtl(&mut mesh, [q[0], q[1], q[2], q[3]], row_offset + row_w, ink(i));
                } else {
                    ink_quad(&mut mesh, [q[0], q[1], q[2], q[3]], along, ink(i));
                }
            }
        }
        let mut new = (**row).clone();
        // Each glyph's first vertex is that of its first piece now.
        for (gl, first) in new.glyphs.iter_mut().zip(firsts) {
            gl.first_vertex = first;
        }
        new.visuals.mesh_bounds = mesh.calc_bounds();
        new.visuals.glyph_index_start = 0;
        new.visuals.glyph_vertex_range = 0..mesh.vertices.len();
        bounds = bounds.union(new.visuals.mesh_bounds.translate(placed.pos.to_vec2()));
        vertices += mesh.vertices.len();
        indices += mesh.indices.len();
        new.visuals.mesh = mesh;
        placed.row = Arc::new(new);
    }
    out.mesh_bounds = bounds;
    out.num_vertices = vertices;
    out.num_indices = indices;
    Arc::new(out)
}

/// Right-to-left counterpart of [`ink_quad`]: visual x maps to reading coordinate
/// `row_end_read - px`, sweeping karaoke light cleanly from right to left.
fn ink_quad_rtl(mesh: &mut egui::epaint::Mesh, q: [egui::epaint::Vertex; 4], row_end_read: f32, ink: Ink) {
    let (left, right) = (q[2].pos.x, q[3].pos.x);
    let read_at = |px: f32| row_end_read - px;
    let lift = if ink.rise == 0.0 { ink.lift } else { ink.lift + ink.rise * ink.light(read_at(0.5 * (left + right))) };
    let foot = q[2].pos.lerp(q[3].pos, 0.5);
    let mut cuts = [0.0f32; 4];
    let mut n = 0;
    if !ink.uniform() && right > left {
        // Ascending t corresponds to descending read_x, so check `head` before `head - feather`.
        for edge in [ink.head, ink.head - ink.feather] {
            let t = (row_end_read - edge - left) / (right - left);
            if t > cuts[n] && t < 1.0 {
                n += 1;
                cuts[n] = t;
            }
        }
    }
    n += 1;
    cuts[n] = 1.0;
    let point = |t: f32, top: bool, inward: f32| {
        let (a, b) = if top { (q[0], q[1]) } else { (q[2], q[3]) };
        let at = a.pos.lerp(b.pos, t);
        let at = if ink.grow == 0.0 { at } else { foot + (at - foot) * (1.0 + ink.grow) };
        egui::epaint::Vertex {
            pos: at - vec2(0.0, lift),
            uv: a.uv.lerp(b.uv, t),
            color: ink.at(read_at(left + (right - left) * t) + inward),
        }
    };
    for w in cuts[..=n].windows(2) {
        let idx = mesh.vertices.len() as u32;
        mesh.vertices.extend([point(w[0], true, -1e-3), point(w[1], true, 1e-3), point(w[0], false, -1e-3), point(w[1], false, 1e-3)]);
        mesh.indices.extend([idx, idx + 1, idx + 2, idx + 2, idx + 1, idx + 3]);
    }
}

/// One glyph's quad (left top, right top, left bottom, right bottom, as
/// egui lays them out) into `mesh`, raised by `ink.lift`; where the light's
/// gradient bends inside it, it is split there, so the linearly blended
/// vertex colours draw the gradient exactly.
pub(super) fn ink_quad(mesh: &mut egui::epaint::Mesh, q: [egui::epaint::Vertex; 4], along: f32, ink: Ink) {
    let (left, right) = (q[2].pos.x, q[3].pos.x);
    // The whole glyph goes up together: its line's lift and its rise by the
    // light at its middle.
    let lift = if ink.rise == 0.0 { ink.lift } else { ink.lift + ink.rise * ink.light(along + 0.5 * (left + right)) };
    let foot = q[2].pos.lerp(q[3].pos, 0.5);
    let mut cuts = [0.0f32; 4];
    let mut n = 0;
    if !ink.uniform() && right > left {
        for edge in [ink.head - ink.feather, ink.head] {
            let t = (edge - along - left) / (right - left);
            if t > cuts[n] && t < 1.0 {
                n += 1;
                cuts[n] = t;
            }
        }
    }
    n += 1;
    cuts[n] = 1.0;
    // Each piece's colour is taken just inside it, so a hard edge stays hard.
    let point = |t: f32, top: bool, inward: f32| {
        let (a, b) = if top { (q[0], q[1]) } else { (q[2], q[3]) };
        let at = a.pos.lerp(b.pos, t);
        let at = if ink.grow == 0.0 { at } else { foot + (at - foot) * (1.0 + ink.grow) };
        egui::epaint::Vertex {
            pos: at - vec2(0.0, lift),
            uv: a.uv.lerp(b.uv, t),
            color: ink.at(along + left + (right - left) * t + inward),
        }
    };
    for w in cuts[..=n].windows(2) {
        let idx = mesh.vertices.len() as u32;
        mesh.vertices.extend([point(w[0], true, 1e-3), point(w[1], true, -1e-3), point(w[0], false, 1e-3), point(w[1], false, -1e-3)]);
        mesh.indices.extend([idx, idx + 1, idx + 2, idx + 2, idx + 1, idx + 3]);
    }
}

/// The line lit left to right (row by row when it wraps) up to `head`
/// pixels of its glyphs (rows flattened), the edge of the light a soft
/// gradient.
#[cfg(test)]
pub(super) fn karaoke(painter: &egui::Painter, g: &Arc<Galley>, line: Rect, head: f32, feather: f32, base: Color32, lit: Color32) {
    if head.is_infinite() {
        painter.galley_with_override_text_color(line.min, g.clone(), lit);
        return;
    }
    painter.galley(line.min, inked(g, |_| Ink { lift: 0.0, base, lit, head, feather, rise: 0.0, grow: 0.0 }), lit);
}

#[cfg(test)]
mod tail_tests {
    use super::*;

    #[test]
    fn fast_clipped_line_endings_get_bounded_perceptual_tail_hold() {
        let karaoke = Look { style: Style::Karaoke, by: By::Letters };
        let wave = Look { style: Style::Wave, by: By::Words };
        let focus = Look { style: Style::Focus, by: By::Words };

        let instant = final_tail_hold(0.0, karaoke);
        let clipped = final_tail_hold(0.06, karaoke);
        let quick = final_tail_hold(0.14, wave);
        assert!((instant - FAST_END_HOLD).abs() < 1e-6);
        assert!(clipped > quick && quick > 0.0 && clipped < instant);

        assert_eq!(final_tail_hold(0.22, karaoke), 0.0);
        assert_eq!(final_tail_hold(0.25, wave), 0.0);
        assert_eq!(final_tail_hold(0.0, focus), 0.0);
        assert_eq!(final_tail_hold(0.06, focus), 0.0);
    }
}
