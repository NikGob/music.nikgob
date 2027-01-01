use super::*;

/// A niche is few songs or few artists; it raises the share of new
/// music only when new music is asked for at all.
#[test]
fn a_niche_is_few_songs_or_artists() {
    assert!(is_niche(3, 1) && is_niche(24, 10) && is_niche(200, 3));
    assert!(!is_niche(25, 4));
    let calm = WaveFilter { novelty: 0.2, character: Character::Calm, ..WaveFilter::default() };
    assert_eq!(share_of(&calm, false), 0.2);
    assert_eq!(share_of(&calm, true), crate::mix_new::NICHE_SHARE);
    assert_eq!(share_of(&WaveFilter { novelty: 0.0, ..calm }, true), 0.0, "«Знакомое» stays familiar");
    assert_eq!(share_of(&WaveFilter { novelty: 1.0, ..calm }, true), 1.0);
}

use crate::eval::synthetic::{Kind, user};
use crate::model::{F, FEATURES};
use crate::radio::{RadioSeed, RadioState};
use nikgob_core::streaming::{ArtistRef, RemoteId, Service};

fn listener() -> UserModel {
    let p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    p.model_at(last + 1)
}

/// Weights that care for one feature alone, far over the rest of the
/// value.
fn caring_for(model: &UserModel, feature: &str, w: f32) -> Weights {
    let mut weights = model.weights;
    weights.next.w = [0.0; F];
    weights.next.w[FEATURES.iter().position(|f| *f == feature).unwrap()] = w;
    weights
}

/// A pool of `n` new songs of new artists without a preview, each
/// beside one of the library's songs.
fn pool_of(model: &UserModel, n: usize) -> Vec<OpenCandidate> {
    (0..n)
        .map(|k| {
            let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("n{k}")), format!("New {k}"));
            track.artists.push(ArtistRef::new(None, format!("Artist {k}")));
            OpenCandidate { key: crate::stream_song_key(&track), track, vector: None, embedding: None, lane: None, near: vec![(k * 7) % model.len()], weight: 0.8 }
        })
        .collect()
}

/// The wave's library songs are ranked by the user model, by the
/// weights it was handed: positive `liked` weights play liked songs first,
/// the default sign-guard clamps negative `liked` drift to `0.0` so noisy
/// history cannot purge favorites, and turning `guard_liked` off explicitly
/// honors negative weights.
#[test]
fn the_library_is_ranked_by_the_model() {
    let model = listener();
    let cands = model.candidates(&model.moment(&Session::default(), model.now()), &|_| true);
    let liked = cands.iter().filter(|&&i| model.tracks[i].liked(model.now())).count();
    assert!(liked >= 8 && liked + 8 <= cands.len(), "{liked} liked of {} candidates", cands.len());
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };

    let weights_pos = caring_for(&model, "liked", 50.0);
    let ctx_pos = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: Some(&weights_pos) };
    let next_pos = next_ranked(&ctx_pos, &[], &familiar, &Session::default(), 8, &HashSet::new(), true, WaveTurn::default());
    assert_eq!(next_pos.picks.len(), 8);
    for p in &next_pos.picks {
        let Item::Track(id) = p.item else { panic!("a library pick") };
        let i = model.position(id).unwrap();
        assert!(model.tracks[i].liked(model.now()), "positive w[liked] selects liked tracks");
    }

    let weights_neg = caring_for(&model, "liked", -50.0);
    let ctx_neg = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: Some(&weights_neg) };
    let guarded = next_ranked(&ctx_neg, &[], &familiar, &Session::default(), 8, &HashSet::new(), true, WaveTurn::default());
    assert_eq!(guarded.picks.len(), 8);
    assert!(
        guarded.picks.iter().any(|p| matches!(p.item, Item::Track(id) if model.tracks[model.position(id).unwrap()].liked(model.now()))),
        "default guard_liked clamps negative w[liked] instead of purging liked tracks"
    );

    let unguarded = next_with(
        &ctx_neg,
        &[],
        &familiar,
        &Session::default(),
        8,
        &HashSet::new(),
        true,
        WaveTurn::default(),
        WaveTuning { guard_liked: false, ..WaveTuning::DEFAULT },
    );
    assert_eq!(unguarded.picks.len(), 8);
    for p in &unguarded.picks {
        let Item::Track(id) = p.item else { panic!("a library pick") };
        let i = model.position(id).unwrap();
        assert!(!model.tracks[i].liked(model.now()), "unguarded negative w[liked] avoids liked tracks");
    }
}

/// A wave's radio ranks by the weights the runtime attuned it with
/// when the model ranks the wave ([`WAVE_MODEL_RANKING`]); else the
/// weights change nothing.
#[test]
fn a_wave_ranks_by_the_weights_learnt_since() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let picks = |w: f32| {
        let mut radio = RadioState::new(RadioSeed::Wave(crate::wave::WaveSeed::plain(0.0)));
        radio.attune(Session::default(), Some(caring_for(&model, "liked", w)));
        radio.extend_wave(&ctx, &[], 6, 1)
    };
    let favored = picks(50.0);
    assert!(!favored.is_empty());
    if model_ranking() {
        assert!(favored.iter().all(|p| matches!(p.item, Item::Track(id) if model.tracks[model.position(id).unwrap()].liked(model.now()))));
    } else {
        assert_eq!(favored, picks(0.0));
    }
}

/// The new songs a wave is about to play without a preview are told
/// (the picked and the next in line), and a pool with few new songs
/// left says it is short, with the filter's songs to look around; a big
/// pool is not short, and «Знакомое» never is.
#[test]
fn a_wave_tells_its_unheard_and_its_shortage() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let balance = WaveFilter { novelty: 0.5, ..WaveFilter::default() };
    let small = pool_of(&model, 4);
    let w = next(&ctx, &small, &balance, &Session::default(), 4, &HashSet::new());
    let new: Vec<usize> = w.picks.iter().filter(|p| p.new).filter_map(|p| small.iter().position(|c| Item::Stream(c.track.id.clone()) == p.item)).collect();
    assert_eq!(new.len(), 2);
    assert!(new.iter().all(|k| w.unheard.contains(k)), "{new:?} {:?}", w.unheard);
    assert_eq!(w.unheard.len(), 4, "the picked two and the two left");
    assert!(w.short && !w.seeds.is_empty());
    let big = pool_of(&model, 40);
    let w = next(&ctx, &big, &balance, &Session::default(), 4, &HashSet::new());
    assert!(!w.short);
    assert_eq!(w.unheard.len(), 2 + UNHEARD_AHEAD);
    let w = next(&ctx, &small, &WaveFilter { novelty: 0.0, ..balance }, &Session::default(), 4, &HashSet::new());
    assert!(!w.short && w.unheard.is_empty());
    // The radio of the wave hands it on to the runtime, once: a wave
    // of one taste profile, its pool beside that profile's songs.
    let j = (0..model.profiles.list.len()).max_by_key(|&j| (0..model.len()).filter(|&i| model.profile_at(i) == Some(j)).count()).unwrap();
    let of_j: Vec<usize> = (0..model.len()).filter(|&i| model.profile_at(i) == Some(j)).collect();
    let mut seed = crate::wave::WaveSeed::plain(0.5);
    seed.filter.scene = Scene::Profile(model.profiles.list[j].key);
    let pool: Vec<OpenCandidate> = small.into_iter().zip(&of_j).map(|(c, &i)| OpenCandidate { near: vec![i], ..c }).collect();
    let mut radio = RadioState::new(RadioSeed::Wave(seed));
    radio.attune(Session::default(), None);
    radio.extend_wave(&ctx, &pool, 4, 1);
    let asks = radio.take_wave_asks();
    assert!(!asks.previews.is_empty() && asks.previews.len() <= 6);
    assert!(asks.short.as_ref().is_some_and(|(token, seeds)| !token.is_empty() && !seeds.is_empty()));
    assert_eq!(radio.take_wave_asks(), crate::wave::WaveAsks::default());
}

/// A filter's token is what it plays, not its novelty.
#[test]
fn a_filters_token_is_its_character_and_scene() {
    let a = WaveFilter { novelty: 0.3, character: Character::Calm, scene: Scene::Profile(7) };
    assert_eq!(a.token(), "calm.p7");
    assert_eq!(WaveFilter { novelty: 0.6, ..a }.token(), a.token());
    assert_ne!(WaveFilter { scene: Scene::Genre(7), ..a }.token(), a.token());
}

fn by_model(model: &UserModel, weights: Option<&Weights>, session: &Session, n: usize, turn: WaveTurn<'_>) -> Vec<usize> {
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: weights };
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };
    next_ranked(&ctx, &[], &familiar, session, n, &HashSet::new(), true, turn)
        .picks
        .iter()
        .map(|p| match p.item {
            Item::Track(id) => model.position(id).unwrap(),
            Item::Stream(_) => panic!("a library pick"),
        })
        .collect()
}

/// The model's picks keep a radio's rules: no artist twice within
/// three picks (two for a user who often plays an artist twice
/// running), no album a third time within ten, no world thrice
/// running — the queue before them counted.
#[test]
fn the_models_picks_keep_apart() {
    let model = listener();
    let avoid = if model.artist_again(ARTIST_AGAIN_PRIOR) >= ARTIST_AGAIN { 1 } else { 2 };
    let picks = by_model(&model, None, &Session::default(), 12, WaveTurn::default());
    assert_eq!(picks.len(), 12);
    for k in 1..picks.len() {
        let a = model.main_artist_at(picks[k]);
        for j in k.saturating_sub(avoid)..k {
            assert!(a.is_none() || model.main_artist_at(picks[j]) != a, "{picks:?}");
        }
        if k >= 2 {
            let w = model.world_at(picks[k]);
            assert!(w.is_none() || !(model.world_at(picks[k - 1]) == w && model.world_at(picks[k - 2]) == w), "a world thrice running");
        }
    }
    // A song queued: its artist does not come right after it.
    let queued = [Ahead::Track(model.id(picks[0]))];
    let after = by_model(&model, None, &Session::default(), 3, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert!(!after.contains(&picks[0]), "the queued song is not picked again");
    assert!(model.main_artist_at(picks[0]).is_none_or(|a| model.main_artist_at(after[0]) != Some(a)));
}

/// A new song queued (or placed between the model's picks) plays in its
/// simulated session: the library's next pick is not of its artist.
#[test]
fn a_new_song_counts_in_the_models_session() {
    let model = listener();
    let picks = by_model(&model, None, &Session::default(), 1, WaveTurn::default());
    let a = model.main_artist_at(picks[0]).expect("an artist");
    let queued = [Ahead::New(ArtistKey::Library(a))];
    let after = by_model(&model, None, &Session::default(), 2, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert!(after.iter().all(|&i| model.main_artist_at(i) != Some(a)), "{after:?}");
    // One the library does not know keeps nobody out.
    let unknown = [Ahead::New(ArtistKey::Unknown)];
    assert_eq!(by_model(&model, None, &Session::default(), 1, WaveTurn { queued: &unknown, seed: 0, ..WaveTurn::default() }), picks);
}

fn by_pull(model: &UserModel, session: &Session, n: usize, turn: WaveTurn<'_>) -> Vec<usize> {
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };
    next_ranked(&ctx, &[], &familiar, session, n, &HashSet::new(), false, turn)
        .picks
        .iter()
        .map(|p| match p.item {
            Item::Track(id) => model.position(id).unwrap(),
            Item::Stream(_) => panic!("a library pick"),
        })
        .collect()
}

/// The wave by its pull keeps the last artist out of its next pick
/// across its calls too: the queue's last song (or the session's), then
/// the picks of this call.
#[test]
fn the_last_artist_waits_across_the_waves_calls() {
    let model = listener();
    let first = by_pull(&model, &Session::default(), 3, WaveTurn::default());
    let a = model.main_artist_at(first[0]).expect("an artist");
    let queued = [Ahead::Track(model.id(first[0]))];
    let next = by_pull(&model, &Session::default(), 3, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert_ne!(model.main_artist_at(next[0]), Some(a), "{first:?} {next:?}");
    let mut session = Session::default();
    let t0 = model.now() - 10 * 60_000;
    session.start(model.id(first[0]), t0, EventContext::Radio, Some(EventOrigin::Radio));
    session.end(model.id(first[0]), Ended::Complete);
    let after = by_pull(&model, &session, 3, WaveTurn::default());
    assert_ne!(model.main_artist_at(after[0]), Some(a), "{after:?}");
}

/// A library song and a new song of the same artist are one artist to
/// the wave, either way round and across its calls; a new song of an
/// artist the library lacks is its artist by name.
#[test]
fn a_library_artist_and_their_new_song_are_one_artist() {
    use nikgob_core::streaming::{ArtistRef, RemoteId, Service};
    let model = listener();
    let first = by_pull(&model, &Session::default(), 1, WaveTurn::default())[0];
    let a = model.main_artist_at(first).expect("an artist");
    let of_a: Vec<usize> = (0..model.len()).filter(|&i| model.main_artist_at(i) == Some(a)).collect();
    let song = |k: usize, artist: &str| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("n{k}")), format!("New {k}"));
        track.artists = vec![ArtistRef { name: artist.to_owned(), id: None }];
        OpenCandidate { key: format!("n{k}"), track, weight: 1.0, near: vec![], vector: None, embedding: None, lane: None }
    };
    let pool = vec![song(0, "Of A"), song(1, "Someone Else"), song(2, "")];
    let tracks_of = |t: &StreamTrack| if t.artists.first().is_some_and(|x| x.name == "Of A") { of_a.clone() } else { Vec::new() };
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &tracks_of, index: None, learned: None };
    assert_eq!(ArtistKey::of_new(&ctx, &pool[0]), ArtistKey::Library(a));
    assert_eq!(ArtistKey::of_new(&ctx, &pool[1]), ArtistKey::of_new(&ctx, &song(9, "someone else")));
    assert_eq!(ArtistKey::of_new(&ctx, &pool[2]), ArtistKey::Unknown);
    assert_eq!(ArtistKey::of_new(&ctx, &pool[0]).label(String::new), ArtistKey::of_track(&model, first).label(String::new));
    // Library → new: A's new song waits after A's library song.
    let only = WaveFilter { novelty: 1.0, ..WaveFilter::default() };
    let queued = [Ahead::Track(model.id(first))];
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 1, &HashSet::new(), false, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert_ne!(w.picks[0].item, Item::Stream(pool[0].track.id.clone()), "A again right after A");
    // New → library: A's library song waits after A's new song queued.
    let queued = [Ahead::of_new(&ctx, &pool[0])];
    let after = by_pull(&model, &Session::default(), 1, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert_ne!(model.main_artist_at(after[0]), Some(a));
    // New → new across calls: a named artist queued keeps their next song out.
    let queued = [Ahead::of_new(&ctx, &pool[1])];
    let pool2 = vec![song(3, "Someone Else"), song(4, "Third")];
    let w = next_ranked(&ctx, &pool2, &only, &Session::default(), 1, &HashSet::new(), false, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert_eq!(w.picks[0].item, Item::Stream(pool2[1].track.id.clone()));
}

/// One pick at a time: each next pick follows the moment the picks
/// before it make. Weights that care for the sound alone pick each next
/// song near the one before it (the session's anchor moves with them),
/// so the steps are short; songs queued lead the first pick so too.
#[test]
fn the_model_picks_one_at_a_time() {
    let model = listener();
    let weights = caring_for(&model, "sound", 20.0);
    let picks = by_model(&model, Some(&weights), &Session::default(), 6, WaveTurn::default());
    let d = |a: usize, b: usize| euclid(model.embedded_at(a).unwrap(), model.embedded_at(b).unwrap()) / model.scale();
    let steps: f32 = picks.windows(2).map(|w| d(w[0], w[1])).sum::<f32>() / (picks.len() - 1) as f32;
    // Random pairs of the library are about one median distance apart.
    assert!(steps < 0.8, "{steps}");
    let far = (0..model.len()).filter(|&i| model.embedded_at(i).is_some()).max_by(|&a, &b| d(a, picks[0]).total_cmp(&d(b, picks[0]))).unwrap();
    let queued = [Ahead::Track(model.id(far))];
    let after = by_model(&model, Some(&weights), &Session::default(), 1, WaveTurn { queued: &queued, seed: 0, ..WaveTurn::default() });
    assert!(d(after[0], far) < d(picks[0], far), "the queue leads the first pick");
}

/// A wave started again goes otherwise (the run's seed jitters the
/// value a little), the same run the same way.
#[test]
fn a_wave_started_again_opens_otherwise() {
    let model = listener();
    let start = |seed: u64| -> Vec<usize> { by_model(&model, None, &Session::default(), 12, WaveTurn { queued: &[], seed, ..WaveTurn::default() }) };
    assert_eq!(start(3), start(3));
    let differ = (1..6u64).filter(|&s| start(s) != start(s + 100)).count();
    assert!(differ >= 3, "{differ}");
}

/// Two versions of one song (an off vocal, a TV size: one work) never
/// play in one session of the wave: of the library's, the second is
/// not picked beside the first, nor after it was served or played;
/// of the new songs, «Song (Off Vocal)» is «Song».
#[test]
fn one_version_of_a_song_a_session() {
    let p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    let plain = p.model_at(last + 1);
    let first = by_pull(&plain, &Session::default(), 10, WaveTurn::default());
    // The second pick becomes a version of the first.
    let (a, b) = (plain.id(first[0]), plain.id(first[1]));
    let tracks: Vec<crate::taste::TrackInfo> = p.catalog.tracks().iter().map(|t| if t.id == b { t.clone().with_song(a) } else { t.clone() }).collect();
    let catalog = crate::taste::Catalog::new(tracks);
    let model = UserModel::build(&catalog, &p.before(last + 1), p.model_input(), last + 1);
    assert_eq!(model.work_at(model.position(b).unwrap()), a);
    let picks = by_pull(&model, &Session::default(), 10, WaveTurn::default());
    assert!(picks.contains(&model.position(a).unwrap()), "{picks:?}");
    assert!(!picks.contains(&model.position(b).unwrap()), "both versions in one call: {picks:?}");
    // Served before (a call earlier), or played in the session.
    let served: HashSet<String> = [a.to_string()].into_iter().collect();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };
    let again = next_ranked(&ctx, &[], &familiar, &Session::default(), 10, &served, false, WaveTurn::default());
    assert!(again.picks.iter().all(|p| p.item != Item::Track(b) && p.item != Item::Track(a)));
    let mut session = Session::default();
    session.start(a, model.now() - 4 * HOUR_MS, EventContext::Radio, Some(EventOrigin::Radio));
    session.end(a, Ended::Complete);
    let after = next_ranked(&ctx, &[], &familiar, &session, 10, &HashSet::new(), false, WaveTurn::default());
    assert!(after.picks.iter().all(|p| p.item != Item::Track(b)), "a version of a song the session played");
    // New songs: one work, two titles.
    let song = |k: usize, title: &str| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("v{k}")), title);
        track.artists.push(ArtistRef::new(None, "Singer"));
        OpenCandidate { key: crate::stream_song_key(&track), track, vector: None, embedding: None, lane: None, near: vec![first[2]], weight: 1.0 - k as f32 * 0.1 }
    };
    let pool = vec![song(0, "Sora"), song(1, "Sora (Off Vocal)"), song(2, "Umi")];
    let only = WaveFilter { novelty: 1.0, ..WaveFilter::default() };
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 3, &HashSet::new(), false, WaveTurn::default());
    let ids: Vec<&Item> = w.picks.iter().map(|p| &p.item).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(!ids.contains(&&Item::Stream(pool[1].track.id.clone())));
    let served: HashSet<String> = [pool[0].key.clone()].into_iter().collect();
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 3, &served, false, WaveTurn::default());
    assert_eq!(w.picks.iter().map(|p| &p.item).collect::<Vec<_>>(), vec![&Item::Stream(pool[2].track.id.clone())]);
}

/// A library song and a new song of one work are one song: either
/// served, the other is not picked after it, nor both in one call.
#[test]
fn a_library_song_and_its_new_version_are_one_song() {
    let p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    let mut model = p.model_at(last + 1);
    let first = by_pull(&model, &Session::default(), 10, WaveTurn::default());
    let a = model.id(first[0]);
    let song = |k: usize, title: &str| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("v{k}")), title);
        track.artists.push(ArtistRef::new(None, "Singer"));
        OpenCandidate { key: crate::stream_song_key(&track), track, vector: None, embedding: None, lane: None, near: vec![first[2]], weight: 1.0 - k as f32 * 0.1 }
    };
    let pool = vec![song(0, "Sora (TV Size)"), song(1, "Umi")];
    // The library's track `a` is «Sora» by «Singer».
    model.set_song_works([(crate::discover::stream_work_key(&song(9, "Sora").track), a)]);
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let only = WaveFilter { novelty: 1.0, ..WaveFilter::default() };
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };
    let half = WaveFilter { novelty: 0.5, ..WaveFilter::default() };
    let stream = |i: usize| Item::Stream(pool[i].track.id.clone());
    // Unrelated: the new version may play, the library one leads.
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 2, &HashSet::new(), false, WaveTurn::default());
    assert!(w.picks.iter().any(|p| p.item == stream(0)));
    // The library's served (an extension before): not its new version.
    let served: HashSet<String> = [a.to_string()].into_iter().collect();
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 2, &served, false, WaveTurn::default());
    assert!(w.picks.iter().all(|p| p.item != stream(0)), "library then new");
    // Played in the session: the same.
    let mut session = Session::default();
    session.start(a, model.now() - 4 * HOUR_MS, EventContext::Radio, Some(EventOrigin::Radio));
    session.end(a, Ended::Complete);
    let w = next_ranked(&ctx, &pool, &only, &session, 2, &HashSet::new(), false, WaveTurn::default());
    assert!(w.picks.iter().all(|p| p.item != stream(0)), "session then new");
    // The new one served: not the library's.
    let served: HashSet<String> = [pool[0].key.clone()].into_iter().collect();
    let w = next_ranked(&ctx, &pool, &familiar, &Session::default(), 10, &served, false, WaveTurn::default());
    assert!(!w.picks.is_empty());
    assert!(w.picks.iter().all(|p| p.item != Item::Track(a)), "new then library");
    // One call of both kinds: one of the two.
    let w = next_ranked(&ctx, &pool, &half, &Session::default(), 6, &HashSet::new(), false, WaveTurn::default());
    let both = w.picks.iter().any(|p| p.item == Item::Track(a)) && w.picks.iter().any(|p| p.item == stream(0));
    assert!(!both, "{:?}", w.picks);
    assert!(w.picks.iter().any(|p| p.item == Item::Track(a)) || w.picks.iter().any(|p| p.item == stream(0)));
}

/// A stream queued or played that the pool no longer holds (the user's
/// own, or one served before the pool was built again) keeps its work:
/// no other version of it is picked, new or of the library, in this
/// call or the next ones; its own recording let in again may play.
#[test]
fn a_stream_queued_outside_the_pool_keeps_its_work() {
    let p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    let mut model = p.model_at(last + 1);
    let first = by_pull(&model, &Session::default(), 10, WaveTurn::default());
    let a = model.id(first[0]);
    let song = |k: usize, title: &str, artist: &str| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("v{k}")), title);
        track.artists.push(ArtistRef::new(None, artist));
        OpenCandidate { key: crate::stream_song_key(&track), track, vector: None, embedding: None, lane: None, near: vec![first[2]], weight: 1.0 - k as f32 * 0.1 }
    };
    // Queued by the user, never in the pool: «Sora» by «Singer».
    let queued = crate::discover::stream_work_key(&song(9, "Sora", "Singer").track);
    model.set_song_works([(queued.clone(), a)]);
    let pool = vec![song(0, "Sora (Off Vocal)", "Singer"), song(1, "Umi", "Singer")];
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let only = WaveFilter { novelty: 1.0, ..WaveFilter::default() };
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };
    let works = [queued];
    let turn = WaveTurn { works: &works, ..WaveTurn::default() };
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 2, &HashSet::new(), false, turn);
    assert!(w.picks.iter().all(|p| p.item != Item::Stream(pool[0].track.id.clone())), "a new version of the queued stream");
    let w = next_ranked(&ctx, &pool, &familiar, &Session::default(), 10, &HashSet::new(), false, turn);
    assert!(!w.picks.is_empty());
    assert!(w.picks.iter().all(|p| p.item != Item::Track(a)), "the library's version of the queued stream");
    // Without it both may play.
    let w = next_ranked(&ctx, &pool, &only, &Session::default(), 2, &HashSet::new(), false, WaveTurn::default());
    assert!(w.picks.iter().any(|p| p.item == Item::Stream(pool[0].track.id.clone())));
}

/// A wave's radio keeps the works of the new songs it served once its
/// pool is built again without them, and of the streams the runtime
/// tells it the session queued.
#[test]
fn a_wave_keeps_the_works_it_served_across_pools() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let song = |k: usize, title: &str| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("w{k}")), title);
        track.artists.push(ArtistRef::new(None, "Singer"));
        OpenCandidate { key: crate::stream_song_key(&track), track, vector: None, embedding: None, lane: None, near: vec![0], weight: 1.0 - k as f32 * 0.1 }
    };
    let mut radio = RadioState::new(RadioSeed::Wave(crate::wave::WaveSeed::plain(1.0)));
    radio.attune(Session::default(), None);
    let first = radio.extend_wave(&ctx, &[song(0, "Sora")], 1, 1);
    assert_eq!(first.len(), 1);
    // The pool built again: the song gone, its off vocal there.
    let next = radio.extend_wave(&ctx, &[song(1, "Sora (Off Vocal)"), song(2, "Umi")], 2, 1);
    assert!(next.iter().all(|p| p.item != Item::Stream(song(1, "x").track.id)), "{next:?}");
    // Told by the runtime: a stream the user queued.
    radio.note_stream_works([crate::discover::stream_work_key(&song(3, "Kaze").track)]);
    let after = radio.extend_wave(&ctx, &[song(4, "Kaze (TV Size)"), song(5, "Hoshi")], 2, 1);
    assert!(after.iter().all(|p| p.item != Item::Stream(song(4, "x").track.id)), "{after:?}");
}

/// Picks the runtime did not queue (YouTube Music began to ask to wait
/// while they were picked) are forgotten: the next extension may pick
/// them again and the cluster's block has its places back; partly so
/// too.
#[test]
fn picks_not_queued_are_forgotten() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let mut radio = RadioState::new(RadioSeed::Wave(crate::wave::WaveSeed::plain(0.0)));
    radio.attune(Session::default(), None);
    let mut twin = radio.clone();
    let first = radio.extend_wave(&ctx, &[], 3, 1);
    assert_eq!(first.len(), 3);
    let left = radio.wave_bandit().unwrap().block_left();
    radio.forget(&first.iter().map(|p| p.item.clone()).collect::<Vec<_>>());
    assert!(radio.served().next().is_none(), "nothing stays served");
    assert!(radio.wave_bandit().unwrap().block_left() >= left);
    let again = radio.extend_wave(&ctx, &[], 3, 1);
    assert!(again.iter().any(|p| first.contains(p)), "the forgotten may come again");
    // One of three dropped: only it leaves the served.
    let picks = twin.extend_wave(&ctx, &[], 3, 1);
    twin.forget(std::slice::from_ref(&picks[1].item));
    let served: Vec<&Item> = twin.served().collect();
    assert_eq!(served, vec![&picks[0].item, &picks[2].item]);
}

/// Unplayed stream picks dropped by `forget` (e.g. tail rebuild after skip
/// or chip switch) also release their works from `stream_works` so they are
/// not permanently blacklisted from an «Только новое» wave, while works
/// recorded externally via `note_stream_works` stay blocked.
#[test]
fn forgotten_stream_picks_release_their_works() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let song = |k: usize, title: &str, artist: &str| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, format!("fw{k}")), title);
        track.artists.push(ArtistRef::new(None, artist));
        OpenCandidate { key: crate::stream_song_key(&track), track, vector: None, embedding: None, lane: None, near: vec![0], weight: 1.0 - k as f32 * 0.1 }
    };
    let pool = vec![song(0, "Sora", "Artist A"), song(1, "Umi", "Artist B"), song(2, "Kaze", "Artist C")];
    let mut radio = RadioState::new(RadioSeed::Wave(crate::wave::WaveSeed::plain(1.0)));
    radio.attune(Session::default(), None);
    // An externally noted work stays blocked even after forgetting wave picks.
    radio.note_stream_works([crate::discover::stream_work_key(&pool[2].track)]);
    let first = radio.extend_wave(&ctx, &pool, 2, 1);
    assert_eq!(first.len(), 2);
    let items: Vec<Item> = first.iter().map(|p| p.item.clone()).collect();
    radio.forget(&items);
    let again = radio.extend_wave(&ctx, &pool, 3, 1);
    assert_eq!(again.len(), 2, "forgotten stream tracks must be pickable again: {again:?}");
    assert!(again.iter().all(|p| p.item != Item::Stream(pool[2].track.id.clone())), "externally noted work must remain blocked");
}

/// The wave goes on from the queue as the runtime tells it: a song
/// passed over (waiting for its service) still ahead keeps its artist
/// out of the next pick, though in the served order it came before the
/// song that played.
#[test]
fn the_wave_goes_on_from_the_queue_as_it_stands() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let mut radio = RadioState::new(RadioSeed::Wave(crate::wave::WaveSeed::plain(0.0)));
    radio.attune(Session::default(), None);
    let first = radio.extend_wave(&ctx, &[], 2, 1);
    let (a, b) = (first[0].item.clone(), first[1].item.clone());
    // `b` overtook `a` and played; `a` waits ahead.
    radio.note_played(b);
    radio.set_upcoming(vec![a.clone()]);
    let Item::Track(at) = a else { panic!("a library pick") };
    let artist = model.main_artist_at(model.position(at).unwrap());
    let next = radio.extend_wave(&ctx, &[], 1, 1);
    let Item::Track(n) = next[0].item else { panic!("a library pick") };
    assert!(artist.is_none() || model.main_artist_at(model.position(n).unwrap()) != artist, "the waiting song's artist right after it");
}

/// A new song rejected unheard teaches at once: another new song found
/// beside the same library song stands far lower for the rest of the
/// session (last of the new picks here), one found elsewhere does not.
#[test]
fn a_rejected_unheard_song_damps_its_seeds_finds() {
    let model = listener();
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let mut pool = pool_of(&model, 6);
    // The first two were found beside one library song.
    pool[1].near = pool[0].near.clone();
    for c in &mut pool {
        c.weight = 0.8;
    }
    let only = WaveFilter { novelty: 1.0, ..WaveFilter::default() };
    let served: HashSet<String> = [pool[0].key.clone()].into_iter().collect();
    let order = |skipped: &[RemoteId]| -> Vec<Item> {
        next_ranked(&ctx, &pool, &only, &Session::default(), 5, &served, false, WaveTurn { skipped_new: skipped, ..WaveTurn::default() }).picks.into_iter().map(|p| p.item).collect()
    };
    let plain = order(&[]);
    let taught = order(std::slice::from_ref(&pool[0].track.id));
    let sibling = Item::Stream(pool[1].track.id.clone());
    assert_eq!(plain.len(), 5);
    assert_eq!(taught.last(), Some(&sibling), "{taught:?}");
    assert!(plain.iter().position(|x| *x == sibling) < taught.iter().position(|x| *x == sibling));
}

/// A song rests the user's own time: a song fallen for lately less than
/// an old staple, never below the floor.
#[test]
fn a_song_rests_by_the_users_habit() {
    let model = listener();
    let now = model.now();
    let loved: Vec<usize> = (0..model.len()).filter(|&i| model.tracks[i].aff_long(now) > 0.0).collect();
    let lately = |i: usize| model.tracks[i].aff_hot(now).max(0.0) / model.tracks[i].aff_long(now);
    let fresh = *loved.iter().max_by(|a, b| lately(**a).total_cmp(&lately(**b))).unwrap();
    let staple = *loved.iter().min_by(|a, b| lately(**a).total_cmp(&lately(**b))).unwrap();
    let day = 24 * HOUR_MS;
    assert!(rest_of(&model, fresh, day) < rest_of(&model, staple, day), "{} {}", rest_of(&model, fresh, day), rest_of(&model, staple, day));
    assert!(rest_of(&model, staple, day) <= (day as f32 * STAPLE_REST) as i64);
    assert_eq!(rest_of(&model, fresh, 60_000), RESTED_FLOOR_MS);
    // A user whose songs come back after a day rests them 3 hours, one
    // who plays them again within hours less, one who waits a week more.
    assert_eq!(rest_by_habit(24 * HOUR_MS), 3 * HOUR_MS);
    assert_eq!(rest_by_habit(2 * HOUR_MS), REST_RANGE_MS.0);
    assert_eq!(rest_by_habit(168 * HOUR_MS), REST_RANGE_MS.1);
}

/// A new song picked unheard for a calm wave and heard to be loud no
/// longer fits; one heard calm does; unheard, it fits; a wave of any
/// character takes the loud one.
#[test]
fn a_new_song_heard_is_looked_at_again() {
    let p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    let model = p.model_at(last + 1);
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: Some(&p.index), learned: None };
    let calm = WaveFilter { novelty: 0.6, character: Character::Calm, scene: Scene::All };
    let quiet = (0..model.len()).find(|&i| fits_filter(&ctx, &calm, i)).expect("a calm song");
    let loud = (0..model.len()).filter(|&i| model.energy_at(i).is_some()).max_by(|a, b| model.energy_at(*a).unwrap().total_cmp(&model.energy_at(*b).unwrap())).unwrap();
    let heard = |i: usize| {
        let mut c = pool_of(&model, 1).remove(0);
        c.vector = p.index.get(model.id(i)).copied();
        c.near = vec![quiet];
        c
    };
    assert!(still_fits(&ctx, &calm, &heard(quiet)));
    assert!(!still_fits(&ctx, &calm, &heard(loud)));
    assert!(still_fits(&ctx, &calm, &pool_of(&model, 1).remove(0)), "unheard");
    let any = WaveFilter { character: Character::Any, ..calm };
    assert!(still_fits(&ctx, &any, &heard(loud)));
}

/// An ordinary radio's new song heard is looked at as the radio picks
/// one heard: with «Подмешивать случайное» limiting what does not sound
/// like the seed, one heard far from the seed no longer fits, one near
/// it does; unheard, or with no limit, it stays.
#[test]
fn a_radios_new_song_heard_far_from_its_seed_no_longer_fits() {
    let p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    let model = p.model_at(last + 1);
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: Some(&p.index), learned: None };
    let seed = (0..model.len()).find(|&i| model.embedded_at(i).is_some() && p.index.get(model.id(i)).is_some()).unwrap();
    let d = |i: usize| euclid(model.embedded_at(i).unwrap(), model.embedded_at(seed).unwrap());
    let far = (0..model.len()).filter(|&i| model.embedded_at(i).is_some() && p.index.get(model.id(i)).is_some()).max_by(|a, b| d(*a).total_cmp(&d(*b))).unwrap();
    let heard = |i: usize| {
        let mut c = pool_of(&model, 1).remove(0);
        c.vector = p.index.get(model.id(i)).copied();
        c
    };
    let mut radio = RadioState::new(RadioSeed::Track(model.id(seed)));
    assert!(radio.still_fits(&ctx, &heard(far)), "no limit on what does not sound like the seed");
    radio.set_explore(Some(0.2));
    assert!(!radio.still_fits(&ctx, &heard(far)));
    assert!(radio.still_fits(&ctx, &heard(seed)));
    assert!(radio.still_fits(&ctx, &pool_of(&model, 1).remove(0)), "unheard");
}

/// The active pull path opens differently on different run seeds and
/// identically on the same seed.
#[test]
fn a_wave_by_pull_opens_otherwise_on_new_seeds() {
    let model = listener();
    let start = |seed: u64| -> Vec<usize> { by_pull(&model, &Session::default(), 10, WaveTurn { seed, ..WaveTurn::default() }) };
    assert_eq!(start(7), start(7));
    let differ = (1..=5u64).filter(|&s| start(s) != start(s + 50)).count();
    assert!(differ >= 3, "expected varied starts across seeds, got {differ}");
}

/// Repeated wave plays of an artist in `recent_artists` damp that artist
/// across calls so other loved artists step in instead of ping-ponging.
#[test]
fn cross_call_artist_fatigue_breaks_ping_pong() {
    let model = listener();
    let first = by_pull(&model, &Session::default(), 3, WaveTurn::default());
    let top = model.main_artist_at(first[0]).expect("an artist");
    let top_label = ArtistKey::of_track(&model, first[0]).label(String::new);
    let other = ArtistKey::of_track(&model, first[1]).label(String::new);
    // Simulate top artist already played 5 times in the recent window,
    // NOT in the last two slots so `avoid` alone would pick them again.
    let recent = vec![
        top_label.clone(),
        other.clone(),
        top_label.clone(),
        other.clone(),
        top_label.clone(),
        other.clone(),
        top_label.clone(),
        top_label.clone(),
        "filler-a".to_owned(),
        "filler-b".to_owned(),
    ];
    let next = by_pull(&model, &Session::default(), 1, WaveTurn { recent_artists: &recent, ..WaveTurn::default() });
    assert_ne!(model.main_artist_at(next[0]), Some(top), "fatigued artist should yield to another loved artist");
}

/// Skipping a track in the session temporarily cools down its artist even
/// after two intervening tracks clear the immediate `avoid` window.
#[test]
fn a_skipped_artist_cools_down_in_the_session() {
    let model = listener();
    let first = by_pull(&model, &Session::default(), 3, WaveTurn::default());
    let skipped = first[0];
    let a = model.main_artist_at(skipped).expect("an artist");
    let mut session = Session::default();
    let t0 = model.now() - 20 * 60_000;
    session.start(model.id(skipped), t0, EventContext::Radio, Some(EventOrigin::Radio));
    session.end_at(model.id(skipped), Ended::Early, 8_000, model.duration_at(skipped), None);
    // Two other artists played after so `avoid` no longer blocks `a`.
    for (k, &i) in first[1..3].iter().enumerate() {
        session.start(model.id(i), t0 + ((k + 1) as i64) * 200_000, EventContext::Radio, Some(EventOrigin::Radio));
        session.end(model.id(i), Ended::Complete);
    }
    let after = by_pull(&model, &session, 1, WaveTurn::default());
    assert_ne!(model.main_artist_at(after[0]), Some(a), "recently skipped artist should stay cooled down");
}

/// A previewed new song next to a user dislike is rejected before picking,
/// and immediately after a skip a balanced wave stabilizes on a familiar
/// track before introducing a new one.
#[test]
fn preview_near_dislike_is_skipped_and_after_skip_stabilizes_on_familiar() {
    let mut p = user(Kind::Omnivore, 5).parts();
    let last = p.input.events.iter().map(|e| e.ts).max().unwrap();
    let disliked = (0..p.catalog.len()).find(|&i| p.index.get(p.catalog.tracks()[i].id).is_some()).unwrap();
    let disliked_id = p.catalog.tracks()[disliked].id;
    p.input.disliked_tracks.push(disliked_id);
    p.input.dislike_neighbours = true;
    let model = p.model_at(last + 1);
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: Some(&p.index), learned: None };
    let mut bad = pool_of(&model, 1).remove(0);
    bad.vector = p.index.get(disliked_id).copied();
    bad.weight = 10.0;
    let mut good = pool_of(&model, 2).remove(1);
    good.weight = 1.0;
    let only = WaveFilter { novelty: 1.0, ..WaveFilter::default() };
    let picked = next_ranked(&ctx, &[bad.clone(), good.clone()], &only, &Session::default(), 2, &HashSet::new(), false, WaveTurn::default());
    assert_eq!(picked.picks.len(), 1);
    assert_eq!(picked.picks[0].item, Item::Stream(good.track.id.clone()));

    // Right after a skip, a balanced wave with novelty 0.6 opens with a
    // familiar library song instead of dropping a new song on slot 0.
    let more = WaveFilter { novelty: 0.6, ..WaveFilter::default() };
    let pool = pool_of(&model, 6);
    let plain = next_ranked(&ctx, &pool, &more, &Session::default(), 3, &HashSet::new(), false, WaveTurn::default());
    assert!(plain.picks[0].new, "normally novelty 0.6 places a new song first");
    let after = next_ranked(&ctx, &pool, &more, &Session::default(), 3, &HashSet::new(), false, WaveTurn { after_skip: true, ..WaveTurn::default() });
    assert!(!after.picks[0].new, "after a skip, slot 0 stabilizes on a familiar song");
    assert_eq!(after.picks.iter().filter(|x| x.new).count(), plain.picks.iter().filter(|x| x.new).count(), "batch novelty share is preserved");
}

/// Poisoned learned weights (inverted `skip_push`, negative `aff_long` /
/// `sound`, positive `recent3h` / `interlude`) are sanitized inside
/// [`LibStepper`] so a skipped song always repels nearby sounds rather than
/// pulling them in.
#[test]
fn model_ranking_guards_poisoned_weights() {
    use crate::model::ModelInput;
    use crate::taste::{Catalog, TasteInput};
    use crate::test_util::{info, line, tid};
    let cat = Catalog::new((0..4u128).map(|i| info(i, &[i as u32], Some(i)).with_duration(Some(200_000))));
    let mut idx = VectorIndex::new();
    // Track 0 is skipped at x=0; track 1 sits right next to it (x=0.05);
    // track 2 sits far away (x=6.0); track 3 anchors scale.
    idx.insert(tid(0), line(0.0));
    idx.insert(tid(1), line(0.05));
    idx.insert(tid(2), line(6.0));
    idx.insert(tid(3), line(12.0));
    let now = 20_000 * crate::taste::DAY_MS;
    let m = UserModel::build(&cat, &TasteInput::default(), ModelInput { index: &idx, types: None, weights: None, graph: None }, now);
    let mut session = Session::default();
    session.start(tid(0), now - 60_000, EventContext::Radio, Some(EventOrigin::Radio));
    session.end_at(tid(0), Ended::Early, 8_000, Some(200_000), None);
    let mut poisoned = m.weights;
    poisoned.next.w = [0.0; F];
    poisoned.next.w[F_SKIP_PUSH] = -20.0;
    poisoned.next.w[F_AFF_LONG] = -10.0;
    poisoned.next.w[F_SOUND] = -10.0;
    poisoned.next.w[F_RECENT3H] = 20.0;
    poisoned.next.w[F_INTERLUDE] = 20.0;
    let picks = by_model(&m, Some(&poisoned), &session, 1, WaveTurn::default());
    assert_eq!(picks.len(), 1);
    assert_ne!(picks[0], 1, "inverted skip_push must never pull the twin of a skipped song to rank 0");
}

/// Smooth cross-call and intra-batch artist fatigue inside [`LibStepper`]
/// breaks artist ping-pong on the model path just as on the pull path.
#[test]
fn model_ranking_intra_batch_artist_fatigue_breaks_ping_pong() {
    let model = listener();
    let picks = by_model(&model, None, &Session::default(), 12, WaveTurn::default());
    assert_eq!(picks.len(), 12);
    let distinct: HashSet<Option<ArtistId>> = picks.iter().map(|&i| model.main_artist_at(i)).collect();
    assert!(distinct.len() >= 7, "expected broad intra-batch artist spread on model path, got {} of 12", distinct.len());
    // Heavily loaded top artist in `recent_artists` yields even when outside
    // the immediate `artist_window`.
    let top = model.main_artist_at(picks[0]).expect("an artist");
    let top_label = ArtistKey::of_track(&model, picks[0]).label(String::new);
    let recent = vec![
        top_label.clone(),
        "other-1".to_owned(),
        top_label.clone(),
        "other-2".to_owned(),
        top_label.clone(),
        "other-3".to_owned(),
        top_label.clone(),
        "filler-a".to_owned(),
        "filler-b".to_owned(),
    ];
    let next = by_model(&model, None, &Session::default(), 1, WaveTurn { recent_artists: &recent, ..WaveTurn::default() });
    assert_ne!(model.main_artist_at(next[0]), Some(top), "fatigued artist should yield on model path");
}

/// `Character::Background` adopts behavioral passive listening once the user
/// has passive sessions (allowing sung tracks they genuinely play passively)
/// and falls back to acoustic/wordless rules on cold start.
#[test]
fn behavioral_background_filter_accepts_sung_passive_tracks() {
    use crate::model::ModelInput;
    use crate::songtype::{SongType, SongTypes, Voice};
    use crate::taste::{Catalog, DAY_MS, Play, TasteInput};
    use crate::test_util::{info, line, tid};
    use nikgob_core::model::EventType;

    let n = 20usize;
    let cat = Catalog::new((0..n as u128).map(|i| info(i, &[(i / 4) as u32], Some(i / 4)).with_duration(Some(200_000))));
    let mut idx = VectorIndex::new();
    let mut types = SongTypes::default();
    for i in 0..n {
        idx.insert(tid(i as u128), line(if i < 10 { i as f32 * 0.05 } else { 10.0 + i as f32 * 0.05 }));
        types.by_track.insert(tid(i as u128), SongType { voice: Voice::Sung, ..SongType::default() });
    }
    let t0 = 20_000 * DAY_MS - 40 * DAY_MS;
    let mut events = Vec::new();
    let mut at = t0;
    for s in 0..18 {
        let passive = s % 3 == 0;
        let len = if passive { 16 } else { 6 };
        for k in 0..len {
            let track_i = if passive { k % 8 } else { 10 + (k % 8) };
            let ts = at + k as i64 * 200_000;
            let origin = if passive && k > 0 { EventOrigin::Autoplay } else { EventOrigin::Manual };
            events.push(Play { origin: Some(origin), ..Play::new(tid(track_i as u128), ts, EventType::Start, Some(0)) });
            let skip = !passive && k % 2 == 1;
            let (kind, pos) = if skip { (EventType::Skip, 10_000) } else { (EventType::Complete, 200_000) };
            events.push(Play {
                attention: Some(if passive { 1.0 } else { 0.1 }),
                ..Play::new(tid(track_i as u128), ts + i64::from(pos), kind, Some(pos))
            });
        }
        at += 2 * DAY_MS;
    }
    let now = at + HOUR_MS;
    let model = UserModel::build(&cat, &TasteInput { events, ..TasteInput::default() }, ModelInput { index: &idx, types: Some(&types), weights: None, graph: None }, now);
    assert!(model.has_behavioral_background());
    let (ok, no) = (|_: usize| true, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &no, artist_tracks: &none, index: Some(&idx), learned: None };
    let bg_filter = WaveFilter { novelty: 0.0, character: Character::Background, scene: Scene::All };
    assert!(fits_filter(&ctx, &bg_filter, 0), "passive sung track must fit Character::Background");
    assert!(!fits_filter(&ctx, &bg_filter, 15), "active-only sung track must stay out of Character::Background");
}

/// CR-02: `Character::Background` validates external audio previews in both
/// `next` and `still_fits`, rejecting loud/aggressive or cold-start vocal
/// previews while keeping calm instrumental previews.
#[test]
fn background_character_validates_audio_previews() {
    use crate::model::ModelInput;
    use crate::songtype::{Lang, SongType, SongTypes, Voice};
    use crate::taste::{Catalog, DAY_MS, TasteInput};
    use crate::test_util::{info, tid};

    let cat = Catalog::new((0..6u128).map(|i| info(i, &[i as u32], Some(i)).with_duration(Some(200_000))));
    let mut idx = VectorIndex::new();
    let mut types = SongTypes::default();
    let calm_vec: Vector = {
        let mut v = [0.0f32; crate::analysis::DIM];
        for f in crate::mood::ENERGY_FEATURES {
            v[f] = -0.4;
        }
        v[crate::mood::LOUDNESS] = 0.25;
        v
    };
    let loud_vec: Vector = {
        let mut v = [0.0f32; crate::analysis::DIM];
        for f in crate::mood::ENERGY_FEATURES {
            v[f] = 1.5;
        }
        v[crate::mood::LOUDNESS] = 0.92;
        v
    };
    for i in 0..6u128 {
        idx.insert(tid(i), if i < 3 { calm_vec } else { loud_vec });
        types.by_track.insert(tid(i), SongType { voice: if i < 3 { Voice::Instrumental } else { Voice::Sung }, ..SongType::default() });
    }
    let now = 20_000 * DAY_MS;
    let model = UserModel::build(&cat, &TasteInput::default(), ModelInput { index: &idx, types: Some(&types), weights: None, graph: None }, now);
    let (ok, basic) = (|_: usize| true, |i: usize| i < 3);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &basic, artist_tracks: &none, index: Some(&idx), learned: None };
    let bg_filter = WaveFilter { novelty: 1.0, character: Character::Background, scene: Scene::All };

    let mk = |id: &str, vec: Option<Vector>, lane: Option<LaneKey>| {
        let mut track = StreamTrack::new(RemoteId::new(Service::Youtube, id), id);
        track.artists.push(ArtistRef::new(None, format!("Art {id}")));
        OpenCandidate { key: crate::stream_song_key(&track), track, vector: vec, embedding: None, lane, near: vec![0, 1], weight: 1.0 }
    };
    let loud_cand = mk("loud", Some(loud_vec), Some(LaneKey::Instrumental));
    let vocal_unheard = mk("vocal_blind", None, Some(LaneKey::Sung(Lang::English)));
    let calm_cand = mk("calm", Some(calm_vec), Some(LaneKey::Instrumental));

    assert!(!still_fits(&ctx, &bg_filter, &loud_cand), "loud preview must fail still_fits for Character::Background");
    assert!(still_fits(&ctx, &bg_filter, &calm_cand), "calm instrumental preview must pass still_fits");

    let picked = next_ranked(&ctx, &[loud_cand, vocal_unheard, calm_cand.clone()], &bg_filter, &Session::default(), 3, &HashSet::new(), false, WaveTurn::default());
    assert_eq!(picked.picks.len(), 1);
    assert_eq!(picked.picks[0].item, Item::Stream(calm_cand.track.id));
}

/// CR-03: `fits_filter` for `Character::Background` transitions smoothly
/// without a cliff at `BG_MIN_BEHAVIORAL_TRACKS` (4 vs 5): a user with 3
/// passive sung tracks already sees those tracks admitted alongside unheard
/// metadata-matched background tracks.
#[test]
fn background_filter_has_no_cliff_below_five_behavioral_tracks() {
    use crate::model::ModelInput;
    use crate::songtype::{SongType, SongTypes, Voice};
    use crate::taste::{Catalog, DAY_MS, Play, TasteInput};
    use crate::test_util::{info, line, tid};
    use nikgob_core::model::EventType;

    // Only 3 distinct passive sung tracks (below BG_MIN_BEHAVIORAL_TRACKS = 5),
    // plus an unheard lo-fi/metadata track at index 10.
    let n = 12usize;
    let cat = Catalog::new((0..n as u128).map(|i| info(i, &[i as u32], Some(i)).with_duration(Some(200_000))));
    let mut idx = VectorIndex::new();
    let mut types = SongTypes::default();
    for i in 0..n {
        idx.insert(tid(i as u128), line(i as f32 * 5.0));
        types.by_track.insert(tid(i as u128), SongType { voice: if i == 10 { Voice::Instrumental } else { Voice::Sung }, ..SongType::default() });
    }
    let t0 = 20_000 * DAY_MS - 30 * DAY_MS;
    let mut events = Vec::new();
    let mut at = t0;
    for s in 0..12 {
        let passive = s % 3 == 0;
        let len = if passive { 12 } else { 6 };
        for k in 0..len {
            let track_i = if passive { k % 3 } else { 4 + (k % 5) };
            let ts = at + k as i64 * 200_000;
            let origin = if passive && k > 0 { EventOrigin::Autoplay } else { EventOrigin::Manual };
            events.push(Play { origin: Some(origin), ..Play::new(tid(track_i as u128), ts, EventType::Start, Some(0)) });
            let skip = !passive && k % 2 == 1;
            let (kind, pos) = if skip { (EventType::Skip, 10_000) } else { (EventType::Complete, 200_000) };
            events.push(Play {
                attention: Some(if passive { 1.0 } else { 0.1 }),
                ..Play::new(tid(track_i as u128), ts + i64::from(pos), kind, Some(pos))
            });
        }
        at += 2 * DAY_MS;
    }
    let model = UserModel::build(&cat, &TasteInput { events, ..TasteInput::default() }, ModelInput { index: &idx, types: Some(&types), weights: None, graph: None }, at + HOUR_MS);
    assert!(!model.has_behavioral_background(), "only 3 behavioral tracks (< 5)");
    let (ok, basic) = (|_: usize| true, |i: usize| i == 10);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &ok, genre: None, background: &basic, artist_tracks: &none, index: Some(&idx), learned: None };
    let bg_filter = WaveFilter { novelty: 0.0, character: Character::Background, scene: Scene::All };
    assert!(fits_filter(&ctx, &bg_filter, 0), "proven passive sung track fits smoothly even below 5 hits");
    assert!(fits_filter(&ctx, &bg_filter, 10), "unheard basic background track stays eligible smoothly");
    assert!(!fits_filter(&ctx, &bg_filter, 5), "active-only sung track stays excluded");
}

/// 07-REC-3: On the pull path (`WAVE_MODEL_RANKING = false`), tracks from the
/// same OST/compilation release with different artists are separated across a
/// sliding `RELEASE_WINDOW` instead of playing back-to-back, while a single-
/// album filter still falls back cleanly and returns all requested tracks.
#[test]
fn pull_path_separates_consecutive_tracks_from_same_ost_release() {
    use crate::model::ModelInput;
    use crate::taste::{Catalog, DAY_MS, Play, TasteInput};
    use crate::test_util::{info, tid};
    use nikgob_core::model::EventType;

    // 4 high-affinity tracks on OST release 100 (distinct artists 0..4), plus
    // 5 tracks on distinct releases 200..205 (distinct artists 10..15).
    let mut infos = Vec::new();
    for i in 0..4u128 {
        infos.push(info(i, &[i as u32], Some(100)).with_duration(Some(200_000)));
    }
    for i in 0..5u128 {
        infos.push(info(10 + i, &[(10 + i) as u32], Some(200 + i)).with_duration(Some(200_000)));
    }
    let cat = Catalog::new(infos);
    let idx = VectorIndex::new();
    let t0 = 20_000 * DAY_MS - 10 * DAY_MS;
    let mut events = Vec::new();
    let mut ts = t0;
    // Give the OST tracks higher affinity so without the release guard they
    // would otherwise be picked back-to-back first.
    for _ in 0..4 {
        for i in 0..4u128 {
            events.push(Play { origin: Some(EventOrigin::Manual), ..Play::new(tid(i), ts, EventType::Start, Some(0)) });
            events.push(Play::new(tid(i), ts + 200_000, EventType::Complete, Some(200_000)));
            ts += 201_000;
        }
    }
    for i in 0..5u128 {
        events.push(Play { origin: Some(EventOrigin::Manual), ..Play::new(tid(10 + i), ts, EventType::Start, Some(0)) });
        events.push(Play::new(tid(10 + i), ts + 200_000, EventType::Complete, Some(200_000)));
        ts += 201_000;
    }
    let now = ts + 10 * HOUR_MS;
    let model = UserModel::build(&cat, &TasteInput { events, ..TasteInput::default() }, ModelInput { index: &idx, types: None, weights: None, graph: None }, now);
    let picks = by_pull(&model, &Session::default(), 6, WaveTurn::default());
    assert_eq!(picks.len(), 6);
    // First pick may be from OST 100; the next RELEASE_WINDOW picks must come
    // from distinct releases instead of back-to-back OST 100 tracks.
    let ost_rel = model.release_at(0).unwrap();
    let rels: Vec<Option<u64>> = picks.iter().map(|&i| model.release_at(i)).collect();
    assert_eq!(rels[0], Some(ost_rel));
    for slot in 1..=RELEASE_WINDOW {
        assert_ne!(rels[slot], Some(ost_rel), "OST release repeated within RELEASE_WINDOW at slot {slot}: {rels:?}");
    }
    // Single-album fallback: filtering only OST tracks still returns all 4.
    let (only_ost, no) = (|i: usize| i < 4, |_: usize| false);
    let none = |_: &StreamTrack| Vec::new();
    let ctx = WaveContext { model: &model, ok: &only_ost, genre: None, background: &no, artist_tracks: &none, index: None, learned: None };
    let familiar = WaveFilter { novelty: 0.0, ..WaveFilter::default() };
    let narrow = next_ranked(&ctx, &[], &familiar, &Session::default(), 4, &HashSet::new(), false, WaveTurn::default());
    assert_eq!(narrow.picks.len(), 4, "single-album pool must fall back cleanly without dropping picks");
}

#[test]
fn open_world_anchor_is_not_double_embedded() {
    use crate::analysis::DIM;
    use crate::index::VectorIndex;
    use crate::model::ModelInput;
    use crate::session::{Ended, Session};
    use crate::taste::{Catalog, DAY_MS, HOUR_MS, Play, TasteInput};
    use crate::test_util::{info, tid};
    use nikgob_core::model::{EventContext, EventOrigin, EventType};

    // Non-zero raw feature mean (100.0) and small std-dev so double-embedding
    // pushes the anchor to ~(-200, ...) while single-embedded points sit near 0.
    let mut infos = Vec::new();
    let mut idx = VectorIndex::with_weights([1.0; DIM]);
    let vec_at = |x: f32| {
        let mut v = [100.0f32; DIM];
        v[0] = 100.0 + x;
        v[1] = 100.0 + x * 0.5;
        v
    };
    for i in 0..8u128 {
        infos.push(info(i, &[i as u32], Some(i)).with_duration(Some(200_000)));
        idx.insert(tid(i), vec_at(if i < 4 { 0.0 } else { 10.0 }));
    }
    let cat = Catalog::new(infos);
    let now = 20_000 * DAY_MS;
    let mut events = Vec::new();
    for i in 0..8u128 {
        let ts = now - 5 * DAY_MS + (i as i64) * HOUR_MS;
        events.push(Play::new(tid(i), ts, EventType::Start, Some(0)));
        events.push(Play::new(tid(i), ts + 200_000, EventType::Complete, Some(200_000)));
    }
    let model = UserModel::build(
        &cat,
        &TasteInput { events, ..TasteInput::default() },
        ModelInput { index: &idx, types: None, weights: None, graph: None },
        now,
    );
    // Session approved track 0 at x = 0.0 (embedded near -1, not -200).
    let mut session = Session::default();
    session.start(tid(0), now - 200_000, EventContext::Radio, Some(EventOrigin::Manual));
    session.end_at(tid(0), Ended::Complete, 200_000, Some(200_000), None);
    let anchor = session.anchor(&model).unwrap();
    let close_emb = model.embed(&vec_at(0.0));
    let far_emb = model.embed(&vec_at(10.0));
    // Anchor must match track 0's embedded vector directly (distance ~0).
    let d_close: f32 = close_emb.iter().zip(&anchor).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt();
    let d_far: f32 = far_emb.iter().zip(&anchor).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt();
    assert!(d_close < 1e-4 && d_far > 0.5, "anchor must live in embedded space: d_close={d_close} d_far={d_far}");

    // In open-world ranking, tracks near x = 0.0 (1..4) must outrank distant x = 10.0 (4..8).
    let picks = by_pull(&model, &session, 3, WaveTurn::default());
    assert_eq!(picks.len(), 3);
    assert!(picks.iter().all(|&i| (1..4).contains(&i)), "acoustic continuity should pick nearby tracks first: {picks:?}");
}
