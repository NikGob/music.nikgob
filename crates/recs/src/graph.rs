//! The graph of similar music: what stands in
//! for collaborative filtering in a player of one user. Two graphs, kept
//! apart:
//!
//! * **The collective graph** ([`SimGraph`]): what other listeners know —
//!   YouTube Music's radio of a track, the similar artists of YouTube Music,
//!   Deezer, ListenBrainz and Last.fm, ListenBrainz's similar recordings and
//!   the tags of MusicBrainz — fetched by the runtime, cached and resolved
//!   to the catalog ([`GraphInput`]). An edge weighs by its place in its
//!   list ([`rank_weight`]) times the trust of its source; the sources join
//!   as a noisy or, an edge back counts [`BACK`] of one forth. Track → track
//!   keeps the best [`TRACK_TOP`] of each track, artist → artist the best
//!   [`ARTIST_TOP`] of each artist, with the likeness of the artists' tags
//!   ([`TAG_WEIGHT`] of their IDF cosine) joining the lists.
//! * **Bridges through the music the library lacks**: two of the library's tracks (or artists) whose lists name the
//!   same songs (artists) the library does not hold are linked by them —
//!   co-citation `A → X ← B` — each shared node weighing as Adamic–Adar
//!   says, `1 / ln(2 + deg X)` (a hit every list names says little, a
//!   niche song two lists share says much); the sum joins the lists at
//!   [`CO_WEIGHT`] at most. A node named by more than [`CO_MAX_DEG`] of
//!   them is left out (its pairs would cost much and weigh nothing).
//! * **The walk** ([`SimGraph::walk`]): three steps of a random walk with
//!   restart from the session's tracks — the first step the edges
//!   themselves (what one hop always said), the next two each
//!   [`WALK_DAMP`] of the step before spread over the neighbours by their
//!   edges — so a track two or three hops from what plays is linked too,
//!   without a matrix: the strongest [`WALK_KEEP`] of each step go on.
//! * **The prior** of each track ([`SimGraph::prior`]): how much of the
//!   graph of the rest of the library meets on it and where it stands in
//!   its artist's popularity, ranked within the catalog to 0…1 — the
//!   library is a taste too: a track the collection gathers around, and a
//!   well known song of its artist, stand higher.
//! * **The personal graph** ([`personal`]): the user's own knowledge that
//!   the session pairs of the app's history do not hold — the sessions of
//!   an imported history ([`IMPORT_GAP_MS`], `0.5^(k−1)` for the k-th start
//!   after, k ≤ 3) and the neighbours in the order of the user's playlists
//!   (1, 0.5, 0.25 for one, two, three apart), both ways.
//!
//! No network, no database here; an empty input is an empty graph and
//! every lookup is 0.

use std::collections::HashMap;

use nikgob_core::model::{ArtistId, EventOrigin, EventType, TrackId, UnixMs};
use serde::{Deserialize, Serialize};

use crate::taste::{Catalog, Play};

/// Neighbours kept per track…
pub const TRACK_TOP: usize = 50;
/// …and per artist.
pub const ARTIST_TOP: usize = 30;
/// An edge back counts this much of one forth.
pub const BACK: f32 = 0.8;
/// The likeness of two artists' tags joins their edge at this weight.
pub const TAG_WEIGHT: f32 = 0.6;
/// Tags alike below this cosine are no edge.
const TAG_MIN: f32 = 0.2;
/// A tag held by more artists than this is not indexed (it says nothing).
const TAG_POSTINGS: usize = 2_000;
/// The prior: how much an artist's centrality and a track's popularity
/// weigh beside the track's own centrality.
const PRIOR_ARTIST: f32 = 0.5;
const PRIOR_POPULAR: f32 = 0.7;
/// Co-citation through nodes the library lacks joins at this weight at
/// most…
pub const CO_WEIGHT: f32 = 0.6;
/// …a node named by more of the library's tracks or artists than this is
/// left out.
pub const CO_MAX_DEG: usize = 80;
/// The walk: its steps, the share each step past the first passes on, and
/// the strongest tracks of a step that go on.
pub const WALK_STEPS: usize = 3;
pub const WALK_DAMP: f32 = 0.5;
pub const WALK_KEEP: usize = 200;
/// A pause this long ends a session of an imported history.
pub const IMPORT_GAP_MS: i64 = 30 * 60_000;

/// Where an edge comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum GraphSource {
    /// YouTube Music's radio of a track.
    YoutubeRadio,
    /// YouTube Music's similar artists.
    YoutubeArtists,
    /// Deezer's related artists.
    DeezerArtists,
    /// ListenBrainz's similar artists and recordings (its listeners'
    /// sessions).
    ListenBrainz,
    /// Last.fm's similar tracks and artists (scrobbles).
    LastFm,
}

impl GraphSource {
    pub const ALL: [Self; 5] = [Self::YoutubeRadio, Self::YoutubeArtists, Self::DeezerArtists, Self::ListenBrainz, Self::LastFm];

    /// How much an edge of the source is believed.
    pub const fn trust(self) -> f32 {
        match self {
            Self::YoutubeRadio => 1.0,
            Self::ListenBrainz | Self::LastFm => 0.9,
            Self::YoutubeArtists | Self::DeezerArtists => 0.8,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::YoutubeRadio => "youtube_radio",
            Self::YoutubeArtists => "youtube_artists",
            Self::DeezerArtists => "deezer_artists",
            Self::ListenBrainz => "listenbrainz",
            Self::LastFm => "lastfm",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.as_str() == s)
    }
}

/// The weight of the neighbour at `rank` (0 first) of a list of `of`.
pub fn rank_weight(rank: u32, of: u32) -> f32 {
    let n = of.max(rank + 1) as f32;
    (1.0 - rank as f32 / (n + 1.0)).max(0.0).powf(0.7)
}

/// One edge of a source's list, resolved to the catalog.
#[derive(Clone, Debug, PartialEq)]
pub struct Edge<T> {
    pub from: T,
    pub to: T,
    /// Its place in the list (0 first) of `of`.
    pub rank: u32,
    pub of: u32,
    pub source: GraphSource,
}

/// The collective graph as the runtime resolved it.
#[derive(Clone, Debug, Default)]
pub struct GraphInput {
    pub tracks: Vec<Edge<TrackId>>,
    pub artists: Vec<Edge<ArtistId>>,
    /// An artist's tags and their weights (MusicBrainz's counts).
    pub tags: Vec<(ArtistId, String, f32)>,
    /// A track's place in its artist's popularity (0 the best known) of
    /// how many listed.
    pub popular: Vec<(TrackId, u32, u32)>,
    /// Edges to songs the catalog lacks: the library's track, the song (a
    /// number the runtime gives each song it names) and the edge's weight
    /// ([`rank_weight`] times the source's trust): co-citation.
    pub outside_tracks: Vec<(TrackId, u32, f32)>,
    /// The same of artists the library lacks.
    pub outside_artists: Vec<(ArtistId, u32, f32)>,
}

impl GraphInput {
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
            && self.artists.is_empty()
            && self.tags.is_empty()
            && self.popular.is_empty()
            && self.outside_tracks.is_empty()
            && self.outside_artists.is_empty()
    }
}

/// The collective graph over a catalog (see the module docs).
#[derive(Clone, Debug, Default)]
pub struct SimGraph {
    /// By catalog position: the neighbours, the strongest first.
    track: Vec<Vec<(u32, f32)>>,
    artist: HashMap<ArtistId, Vec<(ArtistId, f32)>>,
    prior: Vec<f32>,
}

/// Noisy or of `w` into `slot`.
fn join(slot: &mut f32, w: f32) {
    *slot = 1.0 - (1.0 - *slot) * (1.0 - w.clamp(0.0, 1.0));
}

/// Co-citation (see the module docs): of `edges` (a subject of the
/// catalog, the outside node it names, the edge's weight), each subject
/// `held` with the best `top` of the others, by the sum over the nodes
/// they share of the product of their weights over `ln(2 + deg)`, as an
/// edge of [`CO_WEIGHT`] at most. Each subject's row is summed and cut on
/// its own, so no table of all pairs is ever held.
pub fn cocite<K: Copy + Eq + std::hash::Hash + Ord>(edges: &[(K, u32, f32)], held: &dyn Fn(K) -> bool, top: usize) -> Vec<(K, Vec<(K, f32)>)> {
    let mut by_node: HashMap<u32, Vec<(K, f32)>> = HashMap::new();
    for &(k, x, w) in edges {
        if w > 0.0 && held(k) {
            by_node.entry(x).or_default().push((k, w.min(1.0)));
        }
    }
    // The nodes two to [`CO_MAX_DEG`] subjects name, each subject once
    // (the best of its edges to the node), with their weight.
    let mut nodes: Vec<(f32, Vec<(K, f32)>)> = Vec::new();
    let mut by_subject: HashMap<K, Vec<(u32, f32)>> = HashMap::new();
    for mut citers in by_node.into_values() {
        citers.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.total_cmp(&a.1)));
        citers.dedup_by(|a, b| a.0 == b.0);
        let d = citers.len();
        if !(2..=CO_MAX_DEG).contains(&d) {
            continue;
        }
        let at = nodes.len() as u32;
        for &(k, w) in &citers {
            by_subject.entry(k).or_default().push((at, w));
        }
        nodes.push((1.0 / (2.0 + d as f32).ln(), citers));
    }
    let mut subjects: Vec<K> = by_subject.keys().copied().collect();
    subjects.sort_unstable();
    let mut out = Vec::with_capacity(subjects.len());
    let mut sum: HashMap<K, f32> = HashMap::new();
    for a in subjects {
        sum.clear();
        for &(x, wa) in &by_subject[&a] {
            let (idf, citers) = &nodes[x as usize];
            for &(b, wb) in citers {
                if b != a {
                    *sum.entry(b).or_default() += wa * wb * idf;
                }
            }
        }
        let mut row: Vec<(K, f32)> = sum.drain().map(|(b, s)| (b, CO_WEIGHT * (1.0 - (-s).exp()))).collect();
        row.sort_by(|x, y| y.1.total_cmp(&x.1).then(x.0.cmp(&y.0)));
        row.truncate(top);
        out.push((a, row));
    }
    out
}

/// Collapses duplicate targets in a dense adjacency row in place using `combine`.
pub(crate) fn collapse_row(row: &mut Vec<(u32, f32)>, combine: impl Fn(&mut f32, f32)) {
    if row.is_empty() {
        return;
    }
    if row.len() == 1 {
        let mut slot = 0.0f32;
        combine(&mut slot, row[0].1);
        if slot > 0.0 {
            row[0].1 = slot;
        } else {
            row.clear();
        }
        return;
    }
    row.sort_by_key(|&(b, _)| b);
    let mut out = 0usize;
    for k in 0..row.len() {
        let (b, w) = row[k];
        if out > 0 && row[out - 1].0 == b {
            combine(&mut row[out - 1].1, w);
        } else {
            let mut slot = 0.0f32;
            combine(&mut slot, w);
            row[out] = (b, slot);
            out += 1;
        }
    }
    row.truncate(out);
    row.retain(|(_, w)| *w > 0.0);
}

/// Symmetrizes a dense adjacency list `forth` (`0..n`, already collapsed per row)
/// in place by adding reverse edges at [`BACK`] and keeping the best `top` per node.
pub(crate) fn symmetric_dense(mut forth: Vec<Vec<(u32, f32)>>, top: usize) -> Vec<Vec<(u32, f32)>> {
    let n = forth.len();
    let mut back_deg = vec![0u32; n];
    let mut orig_len = Vec::with_capacity(n);
    for row in &forth {
        orig_len.push(row.len());
        for &(b, _) in row {
            back_deg[b as usize] += 1;
        }
    }
    for (row, &deg) in forth.iter_mut().zip(&back_deg) {
        if deg > 0 {
            row.reserve_exact(deg as usize);
        }
    }
    for a in 0..n {
        let len = orig_len[a];
        for k in 0..len {
            let (b, w) = forth[a][k];
            forth[b as usize].push((a as u32, BACK * w));
        }
    }
    for row in &mut forth {
        if row.is_empty() {
            continue;
        }
        collapse_row(row, |slot, w| *slot = slot.max(w));
        row.sort_by(|x, y| y.1.total_cmp(&x.1).then(x.0.cmp(&y.0)));
        row.truncate(top);
        row.shrink_to_fit();
    }
    forth
}

impl SimGraph {
    /// The graph of `input` over `catalog` (edges of tracks or artists it
    /// does not hold are left out).
    pub fn build(catalog: &Catalog, input: &GraphInput) -> Self {
        let n = catalog.len();
        // Track → track: flat dense adjacency list (no nested HashMaps).
        let mut forth: Vec<Vec<(u32, f32)>> = vec![Vec::new(); n];
        for e in &input.tracks {
            let (Some(a), Some(b)) = (catalog.position(e.from), catalog.position(e.to)) else { continue };
            if a == b {
                continue;
            }
            forth[a].push((b as u32, rank_weight(e.rank, e.of) * e.source.trust()));
        }
        // Bridges through the songs the catalog lacks.
        let outside: Vec<(u32, u32, f32)> =
            input.outside_tracks.iter().filter_map(|&(t, x, w)| Some((catalog.position(t)? as u32, x, w))).collect();
        for (a, row) in cocite(&outside, &|_| true, TRACK_TOP) {
            let dst = &mut forth[a as usize];
            dst.reserve(row.len());
            dst.extend(row);
        }
        for row in &mut forth {
            collapse_row(row, join);
        }
        let track = symmetric_dense(forth, TRACK_TOP);

        // Artist → artist: map active artists to dense u32 indices sorted by ArtistId
        // so u32 tie-break order matches ArtistId order identically without nested HashMaps.
        let held = |a: ArtistId| !catalog.of_artist(a).is_empty();
        let tag_pairs = tag_likeness(&input.tags, &held);
        let artist_cocite = cocite(&input.outside_artists, &held, ARTIST_TOP);
        let mut artist_ids: Vec<ArtistId> = Vec::new();
        for e in &input.artists {
            if e.from != e.to && held(e.from) && held(e.to) {
                artist_ids.push(e.from);
                artist_ids.push(e.to);
            }
        }
        for &(a, b, _) in &tag_pairs {
            artist_ids.push(a);
            artist_ids.push(b);
        }
        for (a, row) in &artist_cocite {
            if !row.is_empty() {
                artist_ids.push(*a);
                for &(b, _) in row {
                    artist_ids.push(b);
                }
            }
        }
        artist_ids.sort_unstable();
        artist_ids.dedup();
        let artist_pos: HashMap<ArtistId, u32> = artist_ids.iter().enumerate().map(|(i, &a)| (a, i as u32)).collect();
        let mut a_forth: Vec<Vec<(u32, f32)>> = vec![Vec::new(); artist_ids.len()];
        for e in &input.artists {
            if e.from == e.to {
                continue;
            }
            let (Some(&a), Some(&b)) = (artist_pos.get(&e.from), artist_pos.get(&e.to)) else { continue };
            a_forth[a as usize].push((b, rank_weight(e.rank, e.of) * e.source.trust()));
        }
        for (a, b, cos) in tag_pairs {
            if let (Some(&ia), Some(&ib)) = (artist_pos.get(&a), artist_pos.get(&b)) {
                a_forth[ia as usize].push((ib, TAG_WEIGHT * cos));
            }
        }
        for (a, row) in artist_cocite {
            let Some(&ia) = artist_pos.get(&a) else { continue };
            let dst = &mut a_forth[ia as usize];
            dst.reserve(row.len());
            for (b, w) in row {
                if let Some(&ib) = artist_pos.get(&b) {
                    dst.push((ib, w));
                }
            }
        }
        for row in &mut a_forth {
            collapse_row(row, join);
        }
        let a_rows = symmetric_dense(a_forth, ARTIST_TOP);
        let mut artist: HashMap<ArtistId, Vec<(ArtistId, f32)>> = HashMap::new();
        for (ia, row) in a_rows.into_iter().enumerate() {
            if !row.is_empty() {
                let mapped: Vec<(ArtistId, f32)> = row.into_iter().map(|(ib, w)| (artist_ids[ib as usize], w)).collect();
                artist.insert(artist_ids[ia], mapped);
            }
        }
        let mut g = Self { track, artist, prior: Vec::new() };
        g.prior = g.priors(catalog, input);
        g
    }

    /// Nothing known.
    pub fn is_empty(&self) -> bool {
        self.track.iter().all(Vec::is_empty) && self.artist.is_empty()
    }

    /// Edges of tracks and of artists.
    pub fn len(&self) -> (usize, usize) {
        (self.track.iter().map(Vec::len).sum(), self.artist.values().map(Vec::len).sum())
    }

    /// The neighbours of the track at `i`, the strongest first.
    pub fn near(&self, i: usize) -> &[(u32, f32)] {
        self.track.get(i).map_or(&[], Vec::as_slice)
    }

    /// The edge of the tracks at `a` and `b`.
    pub fn track(&self, a: usize, b: usize) -> f32 {
        self.near(a).iter().find(|(c, _)| *c as usize == b).map_or(0.0, |e| e.1)
    }

    /// The artists like `a`, the most first.
    pub fn similar_artists(&self, a: ArtistId) -> &[(ArtistId, f32)] {
        self.artist.get(&a).map_or(&[], Vec::as_slice)
    }

    /// The edge of artists `a` and `b`.
    pub fn artist(&self, a: ArtistId, b: ArtistId) -> f32 {
        self.similar_artists(a).iter().find(|(c, _)| *c == b).map_or(0.0, |e| e.1)
    }

    /// The walk from `seeds` (catalog positions and their weights; see the
    /// module docs): how much of it reaches each track, by catalog
    /// position. The first step is the edges times the seeds' weights, as
    /// the neighbours of each seed always counted.
    pub fn walk(&self, seeds: &[(usize, f32)]) -> HashMap<usize, f32> {
        let n = self.track.len();
        // Dense sums with the lists of what they touched: no hashing on
        // the way, a map of the reached tracks at the end.
        let mut out = vec![0.0f32; n];
        let mut reached: Vec<u32> = Vec::new();
        let (mut cur, mut next) = (vec![0.0f32; n], vec![0.0f32; n]);
        let (mut cur_at, mut next_at): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
        let add = |sum: &mut [f32], at: &mut Vec<u32>, c: u32, x: f32| {
            if sum[c as usize] == 0.0 {
                at.push(c);
            }
            sum[c as usize] += x;
        };
        for &(s, f) in seeds {
            for &(c, w) in self.near(s) {
                add(&mut cur, &mut cur_at, c, f * w);
            }
        }
        for step in 0..WALK_STEPS {
            for &c in &cur_at {
                add(&mut out, &mut reached, c, cur[c as usize]);
            }
            if step + 1 == WALK_STEPS || cur_at.is_empty() {
                break;
            }
            let mut list: Vec<(u32, f32)> = cur_at.iter().map(|&c| (c, cur[c as usize])).collect();
            for &c in &cur_at {
                cur[c as usize] = 0.0;
            }
            cur_at.clear();
            if list.len() > WALK_KEEP {
                list.select_nth_unstable_by(WALK_KEEP - 1, |a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
                list.truncate(WALK_KEEP);
            }
            for (c, p) in list {
                let row = self.near(c as usize);
                let total: f32 = row.iter().map(|x| x.1).sum();
                if total <= 0.0 {
                    continue;
                }
                let pass = WALK_DAMP * p / total;
                for &(d, w) in row {
                    add(&mut next, &mut next_at, d, pass * w);
                }
            }
            std::mem::swap(&mut cur, &mut next);
            std::mem::swap(&mut cur_at, &mut next_at);
        }
        reached.into_iter().map(|c| (c as usize, out[c as usize])).collect()
    }

    /// The prior of the track at `i`, 0…1 (0 with no graph around it).
    pub fn prior(&self, i: usize) -> f32 {
        self.prior.get(i).copied().unwrap_or(0.0)
    }

    /// How much of the graph meets on each track, its artist's and its
    /// popularity, ranked to 0…1 among the tracks with any.
    fn priors(&self, catalog: &Catalog, input: &GraphInput) -> Vec<f32> {
        let n = catalog.len();
        let mut central = vec![0.0f32; n];
        for row in &self.track {
            for &(b, w) in row {
                central[b as usize] += w;
            }
        }
        let mut artist_central: HashMap<ArtistId, f32> = HashMap::new();
        for row in self.artist.values() {
            for &(b, w) in row {
                *artist_central.entry(b).or_default() += w;
            }
        }
        let mut popular = vec![0.0f32; n];
        for (t, rank, of) in &input.popular {
            if let Some(i) = catalog.position(*t) {
                popular[i] = popular[i].max(rank_weight(*rank, *of));
            }
        }
        let raw: Vec<f32> = (0..n)
            .map(|i| {
                let a = catalog.tracks()[i].main_artist().and_then(|a| artist_central.get(&a)).copied().unwrap_or(0.0);
                central[i].ln_1p() + PRIOR_ARTIST * a.ln_1p() + PRIOR_POPULAR * popular[i]
            })
            .collect();
        let mut order: Vec<usize> = (0..n).filter(|&i| raw[i] > 0.0).collect();
        order.sort_by(|a, b| raw[*a].total_cmp(&raw[*b]).then(a.cmp(b)));
        let mut prior = vec![0.0f32; n];
        let m = order.len() as f32;
        for (k, &i) in order.iter().enumerate() {
            prior[i] = (k as f32 + 1.0) / m;
        }
        prior
    }
}

/// Pairs of artists `held` alike by their tags: the IDF cosine of the
/// tags' weights, from [`TAG_MIN`].
fn tag_likeness(tags: &[(ArtistId, String, f32)], held: &dyn Fn(ArtistId) -> bool) -> Vec<(ArtistId, ArtistId, f32)> {
    let mut by_artist: HashMap<ArtistId, HashMap<&str, f32>> = HashMap::new();
    for (a, t, w) in tags {
        if *w > 0.0 && held(*a) {
            let e = by_artist.entry(*a).or_default().entry(t.as_str()).or_insert(0.0);
            *e = e.max(*w);
        }
    }
    let n = by_artist.len() as f32;
    if n < 2.0 {
        return Vec::new();
    }
    let mut df: HashMap<&str, f32> = HashMap::new();
    for row in by_artist.values() {
        for t in row.keys() {
            *df.entry(t).or_default() += 1.0;
        }
    }
    // Each artist's vector: its tag's share of its strongest × IDF, unit
    // length.
    let mut vecs: Vec<(ArtistId, Vec<(&str, f32)>)> = by_artist
        .iter()
        .map(|(a, row)| {
            let top = row.values().copied().fold(0.0f32, f32::max).max(1e-6);
            let mut v: Vec<(&str, f32)> = row.iter().map(|(t, w)| (*t, (w / top) * (n / df[t]).ln())).filter(|(_, w)| *w > 0.0).collect();
            let len = v.iter().map(|(_, w)| w * w).sum::<f32>().sqrt().max(1e-6);
            for x in &mut v {
                x.1 /= len;
            }
            (*a, v)
        })
        .collect();
    vecs.sort_by_key(|(a, _)| *a);
    let mut postings: HashMap<&str, Vec<(usize, f32)>> = HashMap::new();
    for (k, (_, v)) in vecs.iter().enumerate() {
        for (t, w) in v {
            postings.entry(t).or_default().push((k, *w));
        }
    }
    let mut out = Vec::new();
    for (k, (a, v)) in vecs.iter().enumerate() {
        let mut dot: HashMap<usize, f32> = HashMap::new();
        for (t, w) in v {
            let Some(p) = postings.get(t).filter(|p| p.len() <= TAG_POSTINGS) else { continue };
            for &(o, x) in p {
                if o > k {
                    *dot.entry(o).or_default() += w * x;
                }
            }
        }
        for (o, c) in dot {
            if c >= TAG_MIN {
                out.push((*a, vecs[o].0, c.min(1.0)));
            }
        }
    }
    out.sort_by_key(|x| (x.0, x.1));
    out
}

/// The personal graph (see the module docs) over `catalog`: by catalog
/// position, the best [`TRACK_TOP`] of each track.
pub fn personal(catalog: &Catalog, events: &[Play], playlists: &[Vec<TrackId>]) -> Vec<Vec<(u32, f32)>> {
    let n = catalog.len();
    let mut forth: Vec<Vec<(u32, f32)>> = vec![Vec::new(); n];
    // The sessions of an imported history.
    let mut starts: Vec<(UnixMs, usize)> = events
        .iter()
        .filter(|p| p.origin == Some(EventOrigin::Import) && p.kind == EventType::Start)
        .filter_map(|p| Some((p.ts, catalog.position(p.track)?)))
        .collect();
    starts.sort_unstable();
    let mut session: Vec<(UnixMs, usize)> = Vec::new();
    for (ts, i) in starts {
        if session.last().is_some_and(|(l, _)| ts - l >= IMPORT_GAP_MS) {
            session.clear();
        }
        for (k, &(_, s)) in session.iter().rev().take(3).enumerate() {
            if s != i {
                forth[s].push((i as u32, 0.5f32.powi(k as i32)));
            }
        }
        session.push((ts, i));
    }
    // The order of the playlists.
    for list in playlists {
        let at: Vec<usize> = list.iter().filter_map(|t| catalog.position(*t)).collect();
        for (k, &a) in at.iter().enumerate() {
            for (d, &b) in at.iter().skip(k + 1).take(3).enumerate() {
                if a != b {
                    forth[a].push((b as u32, 0.5f32.powi(d as i32)));
                }
            }
        }
    }
    for row in &mut forth {
        collapse_row(row, |slot, w| *slot += w);
    }
    symmetric_dense(forth, TRACK_TOP)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::*;

    fn edge(a: u128, b: u128, rank: u32, source: GraphSource) -> Edge<TrackId> {
        Edge { from: tid(a), to: tid(b), rank, of: 25, source }
    }

    #[test]
    fn a_list_weighs_by_its_order_and_sources_add_up() {
        assert!(rank_weight(0, 25) > rank_weight(5, 25));
        assert!(rank_weight(24, 25) > 0.0);
        let cat = Catalog::new((0..6u128).map(|i| info(i, &[i as u32], None)));
        let input = GraphInput {
            tracks: vec![
                edge(0, 1, 0, GraphSource::YoutubeRadio),
                edge(0, 2, 10, GraphSource::YoutubeRadio),
                edge(0, 1, 2, GraphSource::LastFm),
                // Not in the catalog: left out.
                edge(0, 99, 0, GraphSource::YoutubeRadio),
            ],
            ..GraphInput::default()
        };
        let g = SimGraph::build(&cat, &input);
        let one = g.track(0, 1);
        assert!(one > g.track(0, 2), "{one} vs {}", g.track(0, 2));
        assert!(one > rank_weight(0, 25) * GraphSource::YoutubeRadio.trust() - 1e-6 && one <= 1.0);
        // Both ways, the edge back a little less.
        assert!((g.track(1, 0) - BACK * one).abs() < 1e-6);
        assert_eq!(g.near(0)[0].0, 1);
        assert_eq!(g.track(0, 3), 0.0);
        // The neighbours of the others meet on 0, 1 and 2.
        assert!(g.prior(0) > 0.0 && g.prior(3) == 0.0);
    }

    #[test]
    fn tags_link_artists_the_lists_do_not() {
        let cat = Catalog::new((0..8u128).map(|i| info(i, &[(i / 2) as u32], None)));
        let tag = |a: u32, t: &str, w: f32| (aid(a), t.to_owned(), w);
        let input = GraphInput {
            tags: vec![
                tag(0, "russian hip hop", 10.0),
                tag(0, "rap", 5.0),
                tag(1, "russian hip hop", 8.0),
                tag(1, "rap", 4.0),
                tag(2, "video game music", 9.0),
                tag(3, "video game music", 3.0),
                tag(3, "ambient", 3.0),
            ],
            artists: vec![Edge { from: aid(2), to: aid(3), rank: 0, of: 20, source: GraphSource::DeezerArtists }],
            ..GraphInput::default()
        };
        let g = SimGraph::build(&cat, &input);
        assert!(g.artist(aid(0), aid(1)) > 0.3, "{}", g.artist(aid(0), aid(1)));
        assert_eq!(g.artist(aid(0), aid(2)), 0.0);
        // The list and the tags together beat the list alone.
        assert!(g.artist(aid(2), aid(3)) > rank_weight(0, 20) * GraphSource::DeezerArtists.trust());
        assert_eq!(g.similar_artists(aid(1))[0].0, aid(0));
    }

    /// Two tracks whose radios name the same songs the library lacks are
    /// linked; a niche song two share links more than a hit every list
    /// names; a node named by too many is left out. Artists the same way.
    #[test]
    fn songs_the_library_lacks_bridge_its_tracks() {
        let cat = Catalog::new((0..120u128).map(|i| info(i, &[i as u32], None)));
        let mut outside = Vec::new();
        // 0 and 1 share two niche songs (100, 101).
        for x in [100, 101] {
            outside.push((tid(0), x, 0.9));
            outside.push((tid(1), x, 0.9));
        }
        // 2 and 3 share a hit (200) twenty tracks name.
        for t in 2..22u128 {
            outside.push((tid(t), 200, 0.9));
        }
        // Everyone names 300.
        for t in 0..100u128 {
            outside.push((tid(t), 300, 0.9));
        }
        // Not in the catalog: nothing.
        outside.push((tid(999), 100, 0.9));
        let input = GraphInput { outside_tracks: outside, ..GraphInput::default() };
        let g = SimGraph::build(&cat, &input);
        let niche = g.track(0, 1);
        let hit = g.track(2, 3);
        assert!(niche > hit && hit > 0.0, "niche {niche} vs hit {hit}");
        assert!(niche <= CO_WEIGHT);
        assert_eq!(g.track(0, 50), 0.0, "a node of a hundred says nothing");
        assert!((g.track(1, 0) - niche).abs() < 1e-6, "both ways alike");

        let a = |i: u32| aid(i);
        let input = GraphInput { outside_artists: vec![(a(0), 7, 1.0), (a(1), 7, 1.0), (a(5), 8, 1.0)], ..GraphInput::default() };
        let g = SimGraph::build(&cat, &input);
        assert!(g.artist(a(0), a(1)) > 0.0);
        assert_eq!(g.artist(a(0), a(5)), 0.0);
    }

    /// The walk's first step is the edges; a track two hops away is reached
    /// at less, three hops less again; nothing beyond.
    #[test]
    fn the_walk_reaches_two_and_three_hops() {
        let cat = Catalog::new((0..6u128).map(|i| info(i, &[i as u32], None)));
        // A chain 0 – 1 – 2 – 3 – 4, 5 alone.
        let input = GraphInput {
            tracks: (0..4u128).map(|i| Edge { from: tid(i), to: tid(i + 1), rank: 0, of: 10, source: GraphSource::YoutubeRadio }).collect(),
            ..GraphInput::default()
        };
        let g = SimGraph::build(&cat, &input);
        let w = g.walk(&[(0, 1.0)]);
        // The first step is the edge itself; the walk comes back to it a
        // little.
        assert!(w[&1] >= g.track(0, 1) - 1e-6 && w[&1] < g.track(0, 1) + WALK_DAMP, "{w:?}");
        assert!(w[&2] > 0.0 && w[&2] < w[&1]);
        assert!(w[&3] > 0.0 && w[&3] < w[&2]);
        assert!(!w.contains_key(&4) && !w.contains_key(&5), "{w:?}");
        assert!(g.walk(&[(5, 1.0)]).is_empty());
    }

    #[test]
    fn the_personal_graph_reads_imports_and_playlists_only() {
        let cat = Catalog::new((0..10u128).map(|i| info(i, &[1], None)));
        let start = |i: u128, ts: i64, origin: Option<EventOrigin>| Play { origin, ..Play::new(tid(i), ts, EventType::Start, Some(0)) };
        let events = vec![
            start(0, 0, Some(EventOrigin::Import)),
            start(1, 200_000, Some(EventOrigin::Import)),
            // A pause: another session.
            start(2, 200_000 + IMPORT_GAP_MS, Some(EventOrigin::Import)),
            // The app's own history is the model's pairs, not this graph.
            start(5, 300_000 + IMPORT_GAP_MS, Some(EventOrigin::Manual)),
            start(6, 400_000 + IMPORT_GAP_MS, Some(EventOrigin::Manual)),
        ];
        let p = personal(&cat, &events, &[vec![tid(7), tid(8), tid(9)]]);
        let w = |a: usize, b: usize| p[a].iter().find(|x| x.0 as usize == b).map_or(0.0, |x| x.1);
        assert!(w(0, 1) > 0.9 && w(1, 0) > 0.7);
        assert_eq!(w(1, 2), 0.0);
        assert_eq!(w(5, 6), 0.0);
        assert!(w(7, 8) > w(7, 9) && w(7, 9) > 0.0);
    }
}
