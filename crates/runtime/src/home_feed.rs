//! Endless vertical feed shelves appended on scroll at the bottom of Главная
//! (YouTube Music style): curated, epoch-seeded, non-repeating shelves of
//! albums, circular artist cards, and track rows drawn from the library and
//! listening history.

use std::collections::{HashMap, HashSet};

use nikgob_core::i18n::home_recs::{
    fmt_decade_in, fmt_feed_artist_albums_in, fmt_feed_artist_tracks_in, fmt_feed_year_in, home_recs_in,
};
use nikgob_core::i18n::Locale;
use nikgob_core::model::{ArtistId, ReleaseId, TrackId};
use nikgob_library::{
    ArtistRow, ArtistSortKey, Library, RecTrack, ReleaseRow, ReleaseSortKey, Sort, TrackFactsRow, TrackStats, now_ms,
};
use nikgob_recs::rng::Rng;
use nikgob_view as v;

use crate::convert::Resolver;

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
/// Shelves appended per scroll batch.
pub(crate) const FEED_BATCH: usize = 3;
/// Maximum total shelves per session/epoch to keep memory bounded.
const MAX_SHELVES: usize = 36;
const ALBUMS_PER_SHELF: usize = 16;
const ARTISTS_PER_SHELF: usize = 16;
const TRACKS_PER_SHELF: usize = 16;

/// Declarative recipe for one endless-feed shelf before cover/row resolution.
enum Recipe {
    RecentAlbums,
    TopArtists,
    ForgottenTracks,
    ContinueAlbums,
    FreshLikes,
    ForgottenAlbums,
    DeepCuts,
    ArtistTracks { id: ArtistId, name: String },
    ArtistAlbums { id: ArtistId, name: String },
    DecadeAlbums(i32),
    YearAlbums(i32),
    DiscoverArtists,
    ShortTracks,
    LongTracks,
    ExploreAlbums(usize),
    ExploreTracks(usize),
}

impl Recipe {
    fn id(&self) -> String {
        match self {
            Self::RecentAlbums => "feed:recent-albums".into(),
            Self::TopArtists => "feed:top-artists".into(),
            Self::ForgottenTracks => "feed:forgotten-tracks".into(),
            Self::ContinueAlbums => "feed:continue-albums".into(),
            Self::FreshLikes => "feed:fresh-likes".into(),
            Self::ForgottenAlbums => "feed:forgotten-albums".into(),
            Self::DeepCuts => "feed:deep-cuts".into(),
            Self::ArtistTracks { id, .. } => format!("feed:artist-tracks:{id}"),
            Self::ArtistAlbums { id, .. } => format!("feed:artist-albums:{id}"),
            Self::DecadeAlbums(d) => format!("feed:decade:{d}"),
            Self::YearAlbums(y) => format!("feed:year:{y}"),
            Self::DiscoverArtists => "feed:discover-artists".into(),
            Self::ShortTracks => "feed:short-tracks".into(),
            Self::LongTracks => "feed:long-tracks".into(),
            Self::ExploreAlbums(wave) => format!("feed:explore-albums:{wave}"),
            Self::ExploreTracks(wave) => format!("feed:explore-tracks:{wave}"),
        }
    }
}

/// One catalog snapshot per builder, replaced on the first request with
/// different inputs. Only the requested shelves are converted to view rows.
#[derive(Default)]
pub(crate) struct Cache {
    plan: Option<Plan>,
    next: usize,
    shown: HashSet<String>,
    #[cfg(test)]
    builds: usize,
}

#[derive(Clone, Copy, PartialEq)]
struct Key {
    seed: u64,
    local_only: bool,
    loc: Locale,
    revision: u64,
}

struct Plan {
    key: Key,
    recipes: Vec<Recipe>,
    albums: Vec<ReleaseRow>,
    albums_by_id: HashMap<ReleaseId, usize>,
    rec_tracks: Vec<RecTrack>,
    track_by_id: HashMap<TrackId, usize>,
    stats: HashMap<TrackId, TrackStats>,
    liked_times: Vec<(TrackId, i64)>,
    liked: HashSet<TrackId>,
    facts: HashMap<TrackId, TrackFactsRow>,
    imported_releases: HashSet<ReleaseId>,
    artist_plays: HashMap<ArtistId, u32>,
    artist_tracks: HashMap<ArtistId, Vec<TrackId>>,
    artists_all: Vec<ArtistRow>,
    ranked_artists: Vec<usize>,
    artist_albums: HashMap<ArtistId, Vec<usize>>,
    album_order: Vec<usize>,
    track_order: Vec<usize>,
}

fn plan(lib: &Library, key: Key) -> Plan {
    let Key { seed, local_only, .. } = key;
    // «Не рекомендовать»: a disliked track, and everything of an artist not
    // recommended, is out of every shelf, as it is out of every pick.
    let marks = lib.rec_dislikes().unwrap_or_default();
    let disliked_tracks: HashSet<TrackId> =
        marks.iter().filter(|m| m.target_kind == "track").filter_map(|m| m.target_id.parse().ok()).collect();
    let disliked_artists: HashSet<ArtistId> =
        marks.iter().filter(|m| m.target_kind == "artist").filter_map(|m| m.target_id.parse().ok()).collect();
    let releases_all = lib
        .releases(0, 20_000, Sort::desc(ReleaseSortKey::Added))
        .unwrap_or_default();
    let albums: Vec<ReleaseRow> = releases_all
        .into_iter()
        .filter(|r| r.is_added() && (r.local_tracks > 0 || (!local_only && r.known_tracks > 0)))
        .filter(|r| !r.release.artist_credit.artist_ids().any(|a| disliked_artists.contains(&a)))
        .collect();
    let albums_by_id: HashMap<ReleaseId, usize> = albums
        .iter()
        .enumerate()
        .map(|(i, r)| (r.release.id, i))
        .collect();

    let rec_tracks: Vec<RecTrack> = lib
        .rec_tracks()
        .unwrap_or_default()
        .into_iter()
        .filter(|t| t.in_library && (t.has_local || !local_only))
        .filter(|t| !disliked_tracks.contains(&t.id) && !t.artists.iter().any(|a| disliked_artists.contains(a)))
        .collect();
    let track_by_id: HashMap<TrackId, usize> = rec_tracks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id, i))
        .collect();

    let stats: HashMap<TrackId, TrackStats> = lib.all_track_stats().unwrap_or_default().into_iter().collect();
    let liked_times = lib.liked_track_times().unwrap_or_default();
    let liked: HashSet<TrackId> = liked_times.iter().map(|(id, _)| *id).collect();
    let facts: HashMap<TrackId, TrackFactsRow> = lib
        .track_facts()
        .unwrap_or_default()
        .into_iter()
        .map(|f| (f.id, f))
        .collect();
    let imported_releases = lib.releases_of_imported_playlists().unwrap_or_default();

    // Aggregate per-artist plays & track counts.
    let mut artist_plays: HashMap<ArtistId, u32> = HashMap::new();
    let mut artist_tracks: HashMap<ArtistId, Vec<TrackId>> = HashMap::new();
    for t in &rec_tracks {
        let p = stats.get(&t.id).map_or(0, |s| s.plays);
        let l = u32::from(liked.contains(&t.id)) * 2;
        for &a in &t.artists {
            *artist_plays.entry(a).or_default() += p + l;
            artist_tracks.entry(a).or_default().push(t.id);
        }
    }
    let artists_all: Vec<ArtistRow> = lib
        .artists(0, 20_000, Sort::asc(ArtistSortKey::Name))
        .unwrap_or_default()
        .into_iter()
        .filter(|a| !disliked_artists.contains(&a.artist.id))
        .filter(|a| a.local_track_count > 0 || (!local_only && artist_tracks.contains_key(&a.artist.id)))
        .collect();
    let mut artist_albums: HashMap<ArtistId, Vec<usize>> = HashMap::new();
    for (idx, r) in albums.iter().enumerate() {
        if let Some(a) = r.release.artist_credit.artist_ids().next() {
            artist_albums.entry(a).or_default().push(idx);
        }
    }

    // Rank artists by engagement (plays + likes) then library size.
    let mut ranked_artists: Vec<usize> = (0..artists_all.len())
        .filter(|&i| !artists_all[i].artist.name.trim().eq_ignore_ascii_case("various artists"))
        .collect();
    ranked_artists.sort_by(|&a, &b| {
        let (a, b) = (&artists_all[a], &artists_all[b]);
        let pa = artist_plays.get(&a.artist.id).copied().unwrap_or(0);
        let pb = artist_plays.get(&b.artist.id).copied().unwrap_or(0);
        pb.cmp(&pa)
            .then_with(|| b.local_track_count.cmp(&a.local_track_count))
            .then_with(|| a.artist.name.cmp(&b.artist.name))
    });

    // Build ordered deterministic shelf recipes: first 7 are high-signal anchor
    // shelves, followed by an interleaved dynamic stream of artist spotlights,
    // decades, years, vibes, and seeded collection discovery waves.
    let mut recipes: Vec<Recipe> = vec![
        Recipe::RecentAlbums,
        Recipe::TopArtists,
        Recipe::ForgottenTracks,
        Recipe::ContinueAlbums,
        Recipe::FreshLikes,
        Recipe::ForgottenAlbums,
        Recipe::DeepCuts,
    ];

    let mut artist_spotlights: Vec<Recipe> = Vec::new();
    for &i in ranked_artists.iter().take(14) {
        let a = &artists_all[i];
        let id = a.artist.id;
        let has_tracks = artist_tracks.get(&id).is_some_and(|v| v.len() >= 4);
        let has_albums = artist_albums.get(&id).is_some_and(|v| v.len() >= 3);
        if has_albums && (artist_spotlights.len() % 3 == 1 || !has_tracks) {
            artist_spotlights.push(Recipe::ArtistAlbums { id, name: a.artist.name.clone() });
        } else if has_tracks {
            artist_spotlights.push(Recipe::ArtistTracks { id, name: a.artist.name.clone() });
        }
    }
    let mut rng = Rng::derive(seed, 0x6665_6564);
    rng.shuffle(&mut artist_spotlights);

    // Decades with >= 4 albums.
    let mut by_decade: HashMap<i32, usize> = HashMap::new();
    let mut by_year: HashMap<i32, usize> = HashMap::new();
    for r in &albums {
        if let Some(y) = r.release.year.filter(|&y| (1950..=2035).contains(&y)) {
            *by_decade.entry((y / 10) * 10).or_default() += 1;
            *by_year.entry(y).or_default() += 1;
        }
    }
    let mut decades: Vec<i32> = by_decade
        .into_iter()
        .filter(|(_, n)| *n >= 4)
        .map(|(d, _)| d)
        .collect();
    decades.sort_unstable_by(|a, b| b.cmp(a));

    let mut years: Vec<(usize, i32)> = by_year
        .into_iter()
        .filter(|(_, n)| *n >= 5)
        .map(|(y, n)| (n, y))
        .collect();
    years.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)));
    let mut top_years: Vec<i32> = years.into_iter().take(6).map(|(_, y)| y).collect();
    rng.shuffle(&mut top_years);

    let mut extras: Vec<Recipe> = vec![Recipe::DiscoverArtists, Recipe::ShortTracks, Recipe::LongTracks];
    for d in decades {
        extras.push(Recipe::DecadeAlbums(d));
    }
    for y in top_years {
        extras.push(Recipe::YearAlbums(y));
    }
    rng.shuffle(&mut extras);

    // Interleave artist spotlights and thematic/era shelves so consecutive rows vary cleanly.
    let (mut a_it, mut e_it) = (artist_spotlights.into_iter(), extras.into_iter());
    loop {
        let a = a_it.next();
        let e = e_it.next();
        if a.is_none() && e.is_none() {
            break;
        }
        if let Some(r) = a {
            recipes.push(r);
        }
        if let Some(r) = e {
            recipes.push(r);
        }
    }

    // Seeded collection waves at the tail so scrolling stays rich and deep.
    let album_waves = (albums.len() / ALBUMS_PER_SHELF).min(8);
    let track_waves = (rec_tracks.len() / TRACKS_PER_SHELF).min(8);
    for w in 0..album_waves.max(track_waves) {
        if w < album_waves {
            recipes.push(Recipe::ExploreAlbums(w));
        }
        if w < track_waves {
            recipes.push(Recipe::ExploreTracks(w));
        }
    }

    // Precompute seeded orderings for ExploreAlbums & ExploreTracks.
    let mut album_order: Vec<usize> = (0..albums.len()).collect();
    Rng::derive(seed, 0x616c_6277).shuffle(&mut album_order);
    let mut track_order: Vec<usize> = (0..rec_tracks.len()).collect();
    Rng::derive(seed, 0x7472_6b77).shuffle(&mut track_order);

    Plan {
        key, recipes, albums, albums_by_id, rec_tracks, track_by_id, stats, liked_times, liked, facts,
        imported_releases, artist_plays, artist_tracks, artists_all, ranked_artists, artist_albums,
        album_order, track_order,
    }
}

pub(crate) fn build_batch(
    cache: &mut Cache,
    res: &mut Resolver,
    seed: u64,
    local_only: bool,
    loc: Locale,
    existing_ids: &HashSet<String>,
    batch: usize,
) -> (Vec<v::HomeShelf>, bool) {
    if existing_ids.len() >= MAX_SHELVES || batch == 0 {
        return (Vec::new(), false);
    }
    let lib = res.library().clone();
    let key = Key { seed, local_only, loc, revision: lib.change_log_rev() };
    if cache.plan.as_ref().is_some_and(|p| p.key != key) {
        cache.plan = None;
    }
    if cache.plan.is_none() || &cache.shown != existing_ids {
        // The UI can discard an in-flight batch or reset its feed.
        cache.next = 0;
        cache.shown.clone_from(existing_ids);
    }
    let Plan {
        recipes, albums, albums_by_id, rec_tracks, track_by_id, stats, liked_times, liked, facts,
        imported_releases, artist_plays, artist_tracks, artists_all, ranked_artists, artist_albums,
        album_order, track_order, ..
    } = &*cache.plan.get_or_insert_with(|| {
        #[cfg(test)]
        { cache.builds += 1; }
        plan(&lib, key)
    });
    let hr = home_recs_in(loc);
    let now = now_ms();
    let limit = batch.min(MAX_SHELVES - existing_ids.len());
    let mut out = Vec::with_capacity(limit);
    for recipe in &recipes[cache.next..] {
        if out.len() == limit {
            break;
        }
        cache.next += 1;
        let id = recipe.id();
        if existing_ids.contains(&id) {
            continue;
        }

        let shelf = match recipe {
            Recipe::RecentAlbums => {
                let cards: Vec<v::ReleaseCard> = albums
                    .iter()
                    .filter(|r| !imported_releases.contains(&r.release.id))
                    .take(ALBUMS_PER_SHELF)
                    .map(|r| res.release(r))
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: hr.feed_recently_added.to_owned(),
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::TopArtists => {
                let cards: Vec<v::ArtistCard> = ranked_artists
                    .iter()
                    .map(|&i| {
                        let a = &artists_all[i];
                        let mut card = res.artist(a);
                        if card.track_count == 0 {
                            card.track_count = artist_tracks.get(&a.artist.id).map_or(0, |v| v.len() as u32);
                        }
                        card
                    })
                    .filter(|c| !c.character)
                    .take(ARTISTS_PER_SHELF)
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: hr.feed_top_artists.to_owned(),
                    subtitle: None,
                    kind: v::HomeShelfKind::Artists(cards),
                })
            }
            Recipe::ForgottenTracks => {
                let mut cand: Vec<(f32, TrackId)> = rec_tracks
                    .iter()
                    .filter_map(|t| {
                        let st = stats.get(&t.id);
                        let plays = st.map_or(0, |s| s.plays);
                        let completes = st.map_or(0, |s| s.completes);
                        let loved = liked.contains(&t.id);
                        if !loved && plays < 2 && completes < 2 {
                            return None;
                        }
                        let last = st.and_then(|s| s.last_played).unwrap_or(0);
                        if last > 0 && now - last < 21 * DAY_MS {
                            return None;
                        }
                        let score = if loved { 4.0 } else { 0.0 } + (plays as f32).sqrt() + completes as f32 * 0.6;
                        Some((score, t.id))
                    })
                    .collect();
                cand.sort_by(|a, b| b.0.total_cmp(&a.0));
                let ids: Vec<TrackId> = take_diverse_tracks(
                    cand.into_iter().map(|(_, id)| id),
                    rec_tracks,
                    track_by_id,
                    TRACKS_PER_SHELF,
                    2,
                );
                resolve_tracks_shelf(&lib, res, loc, id, hr.feed_forgotten_tracks.to_owned(), ids)
            }
            Recipe::ContinueAlbums => {
                let mut seen = HashSet::new();
                let mut cards = Vec::new();
                for e in lib.recent_events(400).unwrap_or_default() {
                    if cards.len() >= ALBUMS_PER_SHELF {
                        break;
                    }
                    if !matches!(
                        e.event_type,
                        nikgob_core::model::EventType::Start | nikgob_core::model::EventType::Complete
                    ) {
                        continue;
                    }
                    let Some(rid) = track_by_id
                        .get(&e.track_id)
                        .and_then(|&idx| rec_tracks[idx].release)
                    else {
                        continue;
                    };
                    if seen.insert(rid)
                        && let Some(&ai) = albums_by_id.get(&rid)
                    {
                        cards.push(res.release(&albums[ai]));
                    }
                }
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: hr.feed_continue.to_owned(),
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::FreshLikes => {
                let mut liked_sorted = liked_times.clone();
                liked_sorted.sort_by(|a, b| b.1.cmp(&a.1));
                let ids: Vec<TrackId> = take_diverse_tracks(
                    liked_sorted
                        .into_iter()
                        .map(|(tid, _)| tid)
                        .filter(|tid| track_by_id.contains_key(tid)),
                    rec_tracks,
                    track_by_id,
                    TRACKS_PER_SHELF,
                    2,
                );
                resolve_tracks_shelf(&lib, res, loc, id, hr.feed_fresh_likes.to_owned(), ids)
            }
            Recipe::ForgottenAlbums => {
                let mut last_rel: HashMap<ReleaseId, i64> = HashMap::new();
                for (tid, st) in stats {
                    if let (Some(lp), Some(&idx)) = (st.last_played, track_by_id.get(tid))
                        && let Some(rid) = rec_tracks[idx].release
                    {
                        let e = last_rel.entry(rid).or_insert(lp);
                        *e = (*e).max(lp);
                    }
                }
                let mut aged: Vec<(i64, usize)> = last_rel
                    .into_iter()
                    .filter(|(_, lp)| now - *lp >= 30 * DAY_MS)
                    .filter_map(|(rid, lp)| albums_by_id.get(&rid).map(|&ai| (lp, ai)))
                    .collect();
                aged.sort_by_key(|(lp, _)| *lp);
                let cards: Vec<v::ReleaseCard> = aged
                    .into_iter()
                    .take(ALBUMS_PER_SHELF)
                    .map(|(_, ai)| res.release(&albums[ai]))
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: hr.feed_forgotten_albums.to_owned(),
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::DeepCuts => {
                let top_artist_set: HashSet<ArtistId> =
                    ranked_artists.iter().take(18).map(|&i| artists_all[i].artist.id).collect();
                let mut deep: Vec<TrackId> = rec_tracks
                    .iter()
                    .filter(|t| {
                        t.artists.iter().any(|a| top_artist_set.contains(a))
                            && stats.get(&t.id).map_or(0, |s| s.plays) <= 1
                            && !liked.contains(&t.id)
                    })
                    .map(|t| t.id)
                    .collect();
                Rng::derive(seed, 0x6465_6570).shuffle(&mut deep);
                let ids = take_diverse_tracks(deep, rec_tracks, track_by_id, TRACKS_PER_SHELF, 2);
                resolve_tracks_shelf(&lib, res, loc, id, hr.feed_deep_cuts.to_owned(), ids)
            }
            Recipe::ArtistTracks { id: aid, name } => {
                let mut list = artist_tracks.get(aid).cloned().unwrap_or_default();
                list.sort_by(|a, b| {
                    let score = |tid: &TrackId| {
                        let st = stats.get(tid);
                        u32::from(liked.contains(tid)) * 4 + st.map_or(0, |s| s.completes * 2 + s.plays)
                    };
                    score(b).cmp(&score(a))
                });
                let ids = take_diverse_tracks(list, rec_tracks, track_by_id, TRACKS_PER_SHELF, TRACKS_PER_SHELF);
                resolve_tracks_shelf(&lib, res, loc, id, fmt_feed_artist_tracks_in(loc, name), ids)
            }
            Recipe::ArtistAlbums { id: aid, name } => {
                let cards: Vec<v::ReleaseCard> = artist_albums
                    .get(aid)
                    .into_iter()
                    .flatten()
                    .take(ALBUMS_PER_SHELF)
                    .map(|&ai| res.release(&albums[ai]))
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: fmt_feed_artist_albums_in(loc, name),
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::DecadeAlbums(decade) => {
                let mut indices: Vec<usize> = albums
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.release.year.is_some_and(|y| y >= *decade && y < decade + 10))
                    .map(|(i, _)| i)
                    .collect();
                Rng::derive(seed, *decade as u64).shuffle(&mut indices);
                let cards: Vec<v::ReleaseCard> = indices
                    .into_iter()
                    .take(ALBUMS_PER_SHELF)
                    .map(|i| res.release(&albums[i]))
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: fmt_decade_in(loc, *decade),
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::YearAlbums(year) => {
                let mut indices: Vec<usize> = albums
                    .iter()
                    .enumerate()
                    .filter(|(_, r)| r.release.year == Some(*year))
                    .map(|(i, _)| i)
                    .collect();
                Rng::derive(seed, (*year as u64) ^ 0x7965_6172).shuffle(&mut indices);
                let cards: Vec<v::ReleaseCard> = indices
                    .into_iter()
                    .take(ALBUMS_PER_SHELF)
                    .map(|i| res.release(&albums[i]))
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: fmt_feed_year_in(loc, *year),
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::DiscoverArtists => {
                let mut unplayed: Vec<&ArtistRow> = artists_all
                    .iter()
                    .filter(|a| {
                        !a.artist.name.trim().eq_ignore_ascii_case("various artists")
                            && a.local_track_count >= 3
                            && artist_plays.get(&a.artist.id).copied().unwrap_or(0) <= 2
                    })
                    .collect();
                Rng::derive(seed, 0x6469_7363).shuffle(&mut unplayed);
                // Exclude fictional anime roles and prefer artists with real portraits,
                // then artists with local album artwork, so the shelf looks rich and alive.
                let mut resolved: Vec<(u8, v::ArtistCard)> = unplayed
                    .into_iter()
                    .filter_map(|a| {
                        let has_portrait = res.photo(a.artist.id).is_some();
                        let card = res.artist(a);
                        if card.character {
                            return None;
                        }
                        let tier = if has_portrait {
                            0
                        } else if card.image.is_some() {
                            1
                        } else {
                            2
                        };
                        Some((tier, card))
                    })
                    .collect();
                resolved.sort_by_key(|(tier, _)| *tier);
                let cards: Vec<v::ArtistCard> = resolved
                    .into_iter()
                    .take(ARTISTS_PER_SHELF)
                    .map(|(_, c)| c)
                    .collect();
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title: hr.feed_discover_artists.to_owned(),
                    subtitle: None,
                    kind: v::HomeShelfKind::Artists(cards),
                })
            }
            Recipe::ShortTracks => {
                let mut short: Vec<TrackId> = rec_tracks
                    .iter()
                    .filter(|t| {
                        facts
                            .get(&t.id)
                            .and_then(|f| f.duration_ms)
                            .is_some_and(|ms| (60_000..=165_000).contains(&ms))
                    })
                    .map(|t| t.id)
                    .collect();
                Rng::derive(seed, 0x7368_6f72).shuffle(&mut short);
                let ids = take_diverse_tracks(short, rec_tracks, track_by_id, TRACKS_PER_SHELF, 2);
                resolve_tracks_shelf(&lib, res, loc, id, hr.feed_short_tracks.to_owned(), ids)
            }
            Recipe::LongTracks => {
                let mut long: Vec<TrackId> = rec_tracks
                    .iter()
                    .filter(|t| {
                        facts
                            .get(&t.id)
                            .and_then(|f| f.duration_ms)
                            .is_some_and(|ms| ms >= 300_000)
                    })
                    .map(|t| t.id)
                    .collect();
                Rng::derive(seed, 0x6c6f_6e67).shuffle(&mut long);
                let ids = take_diverse_tracks(long, rec_tracks, track_by_id, TRACKS_PER_SHELF, 2);
                resolve_tracks_shelf(&lib, res, loc, id, hr.feed_long_tracks.to_owned(), ids)
            }
            Recipe::ExploreAlbums(wave) => {
                let start = wave * ALBUMS_PER_SHELF;
                let cards: Vec<v::ReleaseCard> = album_order
                    .iter()
                    .skip(start)
                    .take(ALBUMS_PER_SHELF)
                    .map(|&ai| res.release(&albums[ai]))
                    .collect();
                let title = if *wave == 0 {
                    hr.feed_explore_albums.to_owned()
                } else {
                    format!("{} · {}", hr.feed_explore_albums, wave + 1)
                };
                (cards.len() >= 3).then(|| v::HomeShelf {
                    id,
                    title,
                    subtitle: None,
                    kind: v::HomeShelfKind::Albums(cards),
                })
            }
            Recipe::ExploreTracks(wave) => {
                let window = explore_window(*wave);
                let slice = track_order
                    .iter()
                    .skip(window.start)
                    .take(window.len())
                    .map(|&ti| rec_tracks[ti].id);
                let ids = take_diverse_tracks(slice, rec_tracks, track_by_id, TRACKS_PER_SHELF, 2);
                let title = if *wave == 0 {
                    hr.feed_explore_tracks.to_owned()
                } else {
                    format!("{} · {}", hr.feed_explore_tracks, wave + 1)
                };
                resolve_tracks_shelf(&lib, res, loc, id, title, ids)
            }
        };

        if let Some(s) = shelf {
            cache.shown.insert(s.id.clone());
            out.push(s);
        }
    }

    (out, cache.next < recipes.len() && cache.shown.len() < MAX_SHELVES)
}

/// The window of explore wave `wave` in the seeded order of all tracks:
/// `TRACKS_PER_SHELF * 3` places from `wave` times that many, so two waves
/// never share a song and no track is in two waves' shelves.
fn explore_window(wave: usize) -> std::ops::Range<usize> {
    let start = wave * TRACKS_PER_SHELF * 3;
    start..start + TRACKS_PER_SHELF * 3
}

fn take_diverse_tracks(
    ids: impl IntoIterator<Item = TrackId>,
    rec_tracks: &[RecTrack],
    track_by_id: &HashMap<TrackId, usize>,
    limit: usize,
    per_artist: usize,
) -> Vec<TrackId> {
    let mut picked = Vec::with_capacity(limit);
    let mut by_artist: HashMap<Option<ArtistId>, usize> = HashMap::new();
    let mut seen_song: HashSet<&str> = HashSet::new();
    for id in ids {
        if picked.len() >= limit {
            break;
        }
        let Some(&idx) = track_by_id.get(&id) else { continue };
        let r = &rec_tracks[idx];
        let a = r.artists.first().copied();
        if by_artist.get(&a).copied().unwrap_or(0) >= per_artist {
            continue;
        }
        if !r.song.is_empty() && !seen_song.insert(r.song.as_str()) {
            continue;
        }
        *by_artist.entry(a).or_default() += 1;
        picked.push(id);
    }
    picked
}

fn resolve_tracks_shelf(
    lib: &Library,
    res: &mut Resolver,
    loc: Locale,
    id: String,
    title: String,
    ids: Vec<TrackId>,
) -> Option<v::HomeShelf> {
    let found = lib.get_track_rows(&ids).unwrap_or_default();
    let rows: Vec<v::TrackRow> = ids
        .iter()
        .filter_map(|tid| found.get(tid))
        .map(|row| res.track_in(row, loc))
        .collect();
    (rows.len() >= 4).then(|| v::HomeShelf {
        id,
        title,
        subtitle: None,
        kind: v::HomeShelfKind::Tracks(rows),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::model::{Artist, ArtistCredit, Codec, EventContext, EventType, Release, Source, SourceKind, Track};

    #[test]
    fn builds_paginated_non_repeating_shelves() {
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut res = Resolver::new(lib.clone(), dir.path().to_path_buf());

        for a_idx in 0..5 {
            let artist = lib.upsert_artist(&Artist::new(&format!("Artist {a_idx}"))).unwrap();
            let credit = ArtistCredit::single(&artist.name, Some(artist.id));
            let mut rel = Release::new(&format!("Album {a_idx}"), credit.clone());
            rel.year = Some(2020 + a_idx as i32);
            let rel = lib.upsert_release(&rel).unwrap();
            for t_idx in 0..5 {
                let mut tr = Track::new(&format!("Song {a_idx}-{t_idx}"), credit.clone());
                tr.release_id = Some(rel.id);
                tr.track_no = t_idx + 1;
                let tr = lib.upsert_track(&tr).unwrap();
                lib.add_source(&Source::new(
                    tr.id,
                    SourceKind::LocalFile,
                    &format!("m/{a_idx}/{t_idx}.flac"),
                    Codec::Flac,
                ))
                .unwrap();
            }
        }

        let mut seen = HashSet::new();
        let mut cache = Cache::default();
        let (batch1, more1) = build_batch(&mut cache, &mut res, 42, true, Locale::Ru, &seen, FEED_BATCH);
        assert!(!batch1.is_empty(), "first batch should produce curated shelves");
        for s in &batch1 {
            assert!(seen.insert(s.id.clone()), "shelf ids must be unique");
        }
        if more1 {
            let (batch2, _) = build_batch(&mut cache, &mut res, 42, true, Locale::Ru, &seen, FEED_BATCH);
            for s in &batch2 {
                assert!(seen.insert(s.id.clone()), "second batch must not repeat first batch");
            }
        }
    }

    #[test]
    fn recipe_cache_tracks_each_input_across_batches() {
        let (lib, dir, _, _) = feed_library(&["One", "Two", "Three", "Four"], 6);
        let mut res = Resolver::new(lib.clone(), dir.path().to_owned());
        let mut cache = Cache::default();
        let mut seen = HashSet::new();
        for (seed, local, locale, builds) in [
            (1, true, Locale::Ru, 1),
            (1, true, Locale::Ru, 1),
            (2, true, Locale::Ru, 2),
            (2, false, Locale::Ru, 3),
            (2, false, Locale::En, 4),
        ] {
            let (rows, _) = build_batch(&mut cache, &mut res, seed, local, locale, &seen, 1);
            assert_eq!(cache.builds, builds);
            seen.extend(rows.into_iter().map(|s| s.id));
        }
        lib.create_playlist("Revision").unwrap();
        build_batch(&mut cache, &mut res, 2, false, Locale::En, &seen, 1);
        assert_eq!(cache.builds, 5);
    }

    /// A library of `artists` by `tracks_each` local songs each, one album
    /// per artist: its ids back, for the tests to mark and to look for.
    fn feed_library(artists: &[&str], tracks_each: u32) -> (Library, tempfile::TempDir, Vec<ArtistId>, Vec<Vec<TrackId>>) {
        let lib = Library::open_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut artist_ids = Vec::new();
        let mut track_ids = Vec::new();
        for (a_idx, name) in artists.iter().enumerate() {
            let artist = lib.upsert_artist(&Artist::new(*name)).unwrap();
            artist_ids.push(artist.id);
            let credit = ArtistCredit::single(&artist.name, Some(artist.id));
            let mut rel = Release::new(&format!("Album {name}"), credit.clone());
            rel.year = Some(2020 + a_idx as i32);
            let rel = lib.upsert_release(&rel).unwrap();
            let mut tracks = Vec::new();
            for t_idx in 0..tracks_each {
                let mut tr = Track::new(&format!("Song {name}-{t_idx}"), credit.clone());
                tr.release_id = Some(rel.id);
                tr.track_no = t_idx + 1;
                let tr = lib.upsert_track(&tr).unwrap();
                lib.add_source(&Source::new(
                    tr.id,
                    SourceKind::LocalFile,
                    &format!("m/{a_idx}/{t_idx}.flac"),
                    Codec::Flac,
                ))
                .unwrap();
                tracks.push(tr.id);
            }
            track_ids.push(tracks);
        }
        (lib, dir, artist_ids, track_ids)
    }

    /// Every shelf of the feed for `seed`, batch after batch.
    fn all_shelves(res: &mut Resolver, seed: u64) -> Vec<v::HomeShelf> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let mut cache = Cache::default();
        for _ in 0..40 {
            let (batch, more) = build_batch(&mut cache, res, seed, true, Locale::Ru, &seen, FEED_BATCH);
            let empty = batch.is_empty();
            for s in batch {
                seen.insert(s.id.clone());
                out.push(s);
            }
            if !more || empty {
                break;
            }
        }
        out
    }

    /// A disliked song and a «Не рекомендовать исполнителя» artist are out
    /// of every shelf: no track row of them, no album of theirs, no artist
    /// card of theirs, whatever the recipe.
    #[test]
    fn disliked_tracks_and_banned_artists_never_appear_in_the_feed() {
        let (lib, dir, artists, tracks) = feed_library(&["Ok One", "Ok Two", "Ok Three", "Banned Artist"], 8);
        let mut res = Resolver::new(lib.clone(), dir.path().to_path_buf());
        // A song played to the end a few times, then disliked: it would be
        // «forgotten tracks» and «continue» material otherwise.
        let disliked = tracks[0][0];
        for _ in 0..3 {
            lib.record_event(disliked, EventType::Complete, None, None, EventContext::Other).unwrap();
        }
        lib.set_rec_feedback("track", &disliked.to_string(), true).unwrap();
        let banned = artists[3];
        lib.set_rec_feedback("artist", &banned.to_string(), true).unwrap();
        assert!(lib.is_rec_disliked("track", &disliked.to_string()).unwrap());
        assert!(lib.is_rec_disliked("artist", &banned.to_string()).unwrap());

        let shelves = all_shelves(&mut res, 42);
        assert!(!shelves.is_empty());
        for shelf in &shelves {
            match &shelf.kind {
                v::HomeShelfKind::Tracks(rows) => {
                    for row in rows {
                        assert_ne!(row.id, disliked, "the disliked song in {}", shelf.id);
                        assert!(
                            row.artists.0.iter().all(|c| c.id != Some(banned)),
                            "the banned artist's song in {}",
                            shelf.id
                        );
                    }
                }
                v::HomeShelfKind::Albums(cards) => {
                    for c in cards {
                        assert!(c.artists.0.iter().all(|a| a.id != Some(banned)), "the banned artist's album in {}", shelf.id);
                    }
                }
                v::HomeShelfKind::Artists(cards) => {
                    for c in cards {
                        assert_ne!(c.id, banned, "the banned artist's card in {}", shelf.id);
                    }
                }
            }
        }
    }

    /// The explore waves' windows are disjoint, and no song is in two
    /// explore shelves, whatever the seed.
    #[test]
    fn explore_track_waves_do_not_repeat_songs() {
        for i in 0..8 {
            let w = explore_window(i);
            assert_eq!(w.len(), TRACKS_PER_SHELF * 3);
            assert_eq!(w.start, i * TRACKS_PER_SHELF * 3);
            for j in i + 1..8 {
                let o = explore_window(j);
                assert!(w.end <= o.start, "waves {i} and {j} overlap: {w:?} {o:?}");
            }
        }
        // End to end: 6 artists × 20 songs give several explore waves.
        let (lib, dir, _, _) = feed_library(&["A1", "A2", "A3", "A4", "A5", "A6"], 20);
        let mut res = Resolver::new(lib.clone(), dir.path().to_path_buf());
        let shelves = all_shelves(&mut res, 7);
        let mut seen: HashSet<TrackId> = HashSet::new();
        let mut waves = 0;
        for shelf in &shelves {
            if !shelf.id.starts_with("feed:explore-tracks:") {
                continue;
            }
            waves += 1;
            let v::HomeShelfKind::Tracks(rows) = &shelf.kind else { continue };
            for row in rows {
                assert!(seen.insert(row.id), "song {} in two explore shelves ({})", row.id, shelf.id);
            }
        }
        assert!(waves >= 2, "expected several explore waves, got {waves}");
    }
}
