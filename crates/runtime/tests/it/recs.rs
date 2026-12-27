//! Recommendations in the runtime over a library
//! with a listening history and sound vectors, and the fake services: the
//! home's hero, moods and style mixes, the daily mix kept for the day,
//! mixes and radios that play, extend themselves, learn from skips and
//! survive a restart, «Не рекомендовать» with its undo, and the discovery
//! pass (budget, rate limits, known songs, persistence, new releases), and
//! the services' own suggestions (cadence, budget, cache, the snapshot and
//! the discoveries they change, signed-out and switched-off services).

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use nikgob_core::model::{
    Analysis, AnalysisSource, Artist, ArtistCredit, ArtistId, Codec, Event, EventContext, EventType, Release, Source,
    SourceKind, Track, TrackId,
};
use nikgob_core::streaming::{FakeService, Service, StreamService};
use nikgob_library::{Library, now_ms};
use nikgob_runtime::{PlayRequest, Playback, PlaybackEvent, Runtime, RuntimeConfig, StreamSchedule};
use nikgob_view::{Command, Locale, MixId, MixTitle, Mood, Prefs, RadioSeed, RadioTitle, RecTarget, Repeat, TileKind, ViewState};

const DAY: i64 = 24 * 3600 * 1000;

struct Recorder(Arc<Mutex<Vec<PlayRequest>>>);

impl Playback for Recorder {
    fn play(&mut self, item: PlayRequest) {
        self.0.lock().unwrap().push(item);
    }
    fn set_next(&mut self, _: Option<PlayRequest>) {}
    fn pause(&mut self) {}
    fn resume(&mut self) {}
    fn stop(&mut self) {}
    fn seek(&mut self, _: Duration) {}
    fn set_volume(&mut self, _: f32) {}
    fn position(&self) -> Duration {
        Duration::ZERO
    }
}

fn schedule() -> StreamSchedule {
    StreamSchedule {
        tick: Duration::from_millis(50),
        analysis_start: Duration::ZERO,
        analysis_idle: Duration::from_secs(60),
        recs_debounce: Duration::from_millis(20),
        discover_gap: (Duration::from_millis(1), Duration::from_millis(5)),
        listener_recheck: Duration::from_millis(200),
        ..StreamSchedule::default()
    }
}

/// [`schedule`] with the wave's refill explicitly on.
fn refill_schedule() -> StreamSchedule {
    StreamSchedule { wave_refill: true, ..schedule() }
}

struct Started {
    rt: Runtime,
    asked: Arc<Mutex<Vec<PlayRequest>>>,
    _dir: Option<tempfile::TempDir>,
}

fn start(lib: &Library, streams: Vec<Arc<dyn StreamService>>, prefs: Prefs, prefs_path: Option<&Path>) -> Started {
    let dir = tempfile::tempdir().unwrap();
    let mut started = start_in_with(lib, dir.path(), streams, prefs, prefs_path, schedule());
    started._dir = Some(dir);
    started
}

fn start_in(
    lib: &Library,
    library_dir: &Path,
    streams: Vec<Arc<dyn StreamService>>,
    prefs: Prefs,
    prefs_path: Option<&Path>,
) -> Started {
    start_in_with(lib, library_dir, streams, prefs, prefs_path, schedule())
}

fn start_with(
    lib: &Library,
    streams: Vec<Arc<dyn StreamService>>,
    prefs: Prefs,
    prefs_path: Option<&Path>,
    schedule: StreamSchedule,
) -> Started {
    let dir = tempfile::tempdir().unwrap();
    let mut started = start_in_with(lib, dir.path(), streams, prefs, prefs_path, schedule);
    started._dir = Some(dir);
    started
}

fn start_in_with(
    lib: &Library,
    library_dir: &Path,
    streams: Vec<Arc<dyn StreamService>>,
    prefs: Prefs,
    prefs_path: Option<&Path>,
    schedule: StreamSchedule,
) -> Started {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let rt = Runtime::start_scheduled(
        RuntimeConfig {
            library: lib.clone(),
            streams,
            library_dir: library_dir.to_path_buf(),
            prefs,
            prefs_path: prefs_path.map(Path::to_path_buf),
            settings_path: None,
            import: None,
        },
        Box::new(Recorder(asked.clone())),
        Arc::new(|| {}),
        schedule,
    );
    Started { rt, asked, _dir: None }
}

fn wait_for(rt: &Runtime, what: &str, f: impl Fn(&ViewState) -> bool) {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(60) {
        if f(&rt.state()) {
            return;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let s = rt.state();
    panic!(
        "timed out waiting for {what}: hero {:?}, moods {}, styles {}, discover {}, queue {:?}",
        s.home.hero.as_ref().map(|h| &h.subtitle),
        s.home.moods.len(),
        s.home.style_mixes.len(),
        s.home.discover.len(),
        s.queue.radio
    );
}

fn wait_until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(60), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn f32(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as f32) / (1u64 << 31) as f32
    }
}

struct Lib {
    lib: Library,
    tracks: Vec<TrackId>,
    artists: Vec<ArtistId>,
}

/// `styles` groups of artists, each with its own sound, `per` tracks per
/// artist over `artists` artists a group; every track played in the last
/// weeks (the first track of each artist also liked). Titles are
/// `{artist} {n}`, unless `named` gives real ones.
fn library(styles: usize, artists: usize, per: usize, named: &[(&str, &[&str])]) -> Lib {
    let lib = Library::open_in_memory().unwrap();
    let mut rng = Lcg(7);
    let now = now_ms();
    let mut tracks = Vec::new();
    let mut artist_ids = Vec::new();
    let mut add = |name: &str, titles: Vec<String>, style: usize, lib: &Library, rng: &mut Lcg| {
        let a = lib.upsert_artist(&Artist::new(name)).unwrap();
        artist_ids.push(a.id);
        let credit = ArtistCredit::single(name, Some(a.id));
        let mut r = Release::new(format!("{name} album"), credit.clone());
        r.cover_ref = Some(format!("https://fake.invalid/{}.jpg", artist_ids.len()));
        let r = lib.upsert_release(&r).unwrap();
        for (n, title) in titles.iter().enumerate() {
            let mut t = Track::new(title.as_str(), credit.clone());
            t.release_id = Some(r.id);
            t.track_no = n as u32 + 1;
            t.duration_ms = Some(200_000);
            let t = lib.upsert_track(&t).unwrap();
            let s = Source::new(t.id, SourceKind::LocalFile, format!("missing/{name}/{n}.flac"), Codec::Flac);
            lib.add_source(&s).unwrap();
            // The style's sound: its own centre, a little spread.
            let v: Vec<f32> = (0..nikgob_recs::DIM)
                .map(|i| ((style * 7 + i * 3) % 11) as f32 * 0.8 + rng.f32() * 0.3)
                .collect();
            lib.put_analysis(&Analysis {
                track_id: t.id,
                bliss_vector: v,
                analyzed_with: nikgob_recs::ANALYZED_WITH.to_owned(),
                source: AnalysisSource::File,
            })
            .unwrap();
            for k in 0..(1 + n % 3) {
                let ts = now - (5 + (n * 3 + k * 7) as i64 % 20) * DAY - (k as i64) * 3_600_000;
                for kind in [EventType::Start, EventType::Complete] {
                    let mut e = Event::new(t.id, kind, ts + i64::from(kind == EventType::Complete) * 200_000, lib.device_id());
                    e.context = EventContext::Album;
                    lib.record_event_raw(&e).unwrap();
                }
            }
            if n == 0 {
                lib.like(t.id).unwrap();
            }
            tracks.push(t.id);
        }
    };
    for (style, (name, titles)) in named.iter().enumerate() {
        add(name, titles.iter().map(|t| (*t).to_owned()).collect(), style, &lib, &mut rng);
    }
    for style in 0..styles {
        for a in 0..artists {
            let name = format!("Artist {style}-{a}");
            let titles = (0..per).map(|n| format!("{name} song {n}")).collect();
            add(&name, titles, style, &lib, &mut rng);
        }
    }
    Lib {
        lib,
        tracks,
        artists: artist_ids,
    }
}

fn hero_mix(s: &ViewState) -> Vec<TrackId> {
    s.home.mix.iter().map(|t| t.id).collect()
}

fn home_ready(s: &ViewState) -> bool {
    s.home.hero.is_some() && s.home.moods.len() == 6 && s.home.style_mixes.len() >= 2
}

#[test]
fn the_home_gets_a_hero_moods_and_style_mixes() {
    let l = library(3, 6, 5, &[]);
    let s = start(
        &l.lib,
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::Ru, ..Prefs::default() },
        None,
    );
    wait_for(&s.rt, "the home's mixes", home_ready);
    let st = s.rt.state();
    let hero = st.home.hero.as_ref().unwrap();
    assert_eq!(hero.id, MixId::Daily);
    assert_eq!(hero.title, "Твой микс");
    assert_eq!((hero.kicker.as_str(), hero.subtitle.as_str()), ("НА СЕГОДНЯ", "30 треков · любимое и похожее"));
    assert!(!hero.covers.is_empty() && hero.covers.len() <= 4);
    assert_eq!(st.home.mix.len(), 30);
    let moods: Vec<Mood> = st
        .home
        .moods
        .iter()
        .map(|m| match m.id {
            MixId::Mood(m) => m,
            other => panic!("{other:?}"),
        })
        .collect();
    let mut sorted = moods.clone();
    sorted.sort();
    assert_eq!(sorted, Mood::ALL.to_vec(), "six moods, each once");
    assert!(st.home.moods.iter().all(|m| !m.covers.is_empty() && !m.subtitle.is_empty()));
    for (i, m) in st.home.style_mixes.iter().enumerate() {
        assert_eq!(m.id, MixId::Style(i as u8));
        assert!(m.title.contains(" и другие"), "{}", m.title);
        // What binds the artists: the sound in words, or that it is alike.
        assert!(m.subtitle.starts_with("по звуку: ") || m.subtitle.ends_with(" похожего звука"), "{}", m.subtitle);
        assert!(!m.covers.is_empty());
    }
}

#[test]
fn the_daily_mix_stays_the_same_all_day_until_refreshed() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the hero", |s| s.home.mix.len() == 30);
    let first = hero_mix(&s.rt.state());
    // Another build (a like changes the library) and a restart keep it.
    s.rt.send(Command::Like(nikgob_core::model::LikeTarget::Track(l.tracks[5]), true));
    std::thread::sleep(Duration::from_millis(400));
    s.rt.send(Command::LoadHome);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(hero_mix(&s.rt.state()), first);
    drop(s);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the hero again", |s| s.home.mix.len() == 30);
    assert_eq!(hero_mix(&s.rt.state()), first, "kept for the day");
    // «Обновить» picks again.
    s.rt.send(Command::RefreshMix { id: MixId::Daily });
    wait_for(&s.rt, "a new daily mix", |st| st.home.mix.len() == 30 && hero_mix(st) != first);
}

/// The start event of the track playing now: the queue is published before
/// the event is written, so it is waited for.
fn current_start(lib: &Library, rt: &Runtime) -> Event {
    let playing = || rt.state().player.current.as_ref().map(|t| t.id);
    let latest = || {
        lib.recent_events(50)
            .unwrap()
            .into_iter()
            .find(|e| e.event_type == EventType::Start && e.ts > now_ms() - 60_000)
    };
    wait_until("the start of the track playing", || {
        latest().is_some_and(|e| Some(e.track_id) == playing())
    });
    latest().expect("a start just now")
}

#[test]
fn play_mix_plays_and_records_the_home_context() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home's mixes", home_ready);

    s.rt.send(Command::PlayMix { id: MixId::Daily });
    wait_until("the daily mix plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "its queue", |st| st.queue.next.len() == 29);
    assert_eq!(current_start(&l.lib, &s.rt).context, EventContext::HomeSection);
    assert!(s.rt.state().queue.radio.is_none(), "the daily mix is not endless");
    // Mixes play shuffled by default («Перемешивание» of mixes): the mix's
    // songs, from any of them.
    let (mut mix, mut queued) = {
        let st = s.rt.state();
        let queued: Vec<TrackId> = st.player.current.iter().map(|t| t.id).chain(st.queue.next.iter().map(|e| e.track.id)).collect();
        (hero_mix(&st), queued)
    };
    mix.sort();
    queued.sort();
    assert_eq!(queued, mix, "the queue is the mix");

    s.rt.send(Command::PlayMix { id: MixId::Mood(Mood::Calm) });
    wait_for(&s.rt, "the mood's radio", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Mix(MixTitle::Mood(Mood::Calm.kind())))
            && st.queue.next.len() >= 3
    });
    assert_eq!(current_start(&l.lib, &s.rt).context, EventContext::HomeSection);
    assert_eq!(s.rt.state().player.context_header(nikgob_view::Locale::Ru).0, "Играет из микса «Спокойное»");

    s.rt.send(Command::PlayMix { id: MixId::Style(0) });
    wait_for(&s.rt, "the style's radio", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.title.title_in(Locale::Ru).contains(" и другие")) && st.queue.next.len() >= 3
    });

    // Playing anything else ends the radio (a lone track goes on by
    // autoplay, with a radio of its own).
    s.rt.send(Command::PlayTracks {
        tracks: vec![l.tracks[0]],
        start: 0,
        context: "test".into(),
    });
    wait_for(&s.rt, "the radio to end", |st| st.queue.radio.as_ref().is_none_or(|r| r.autoplay));
}

#[test]
fn autoplay_goes_on_after_the_last_track_with_nothing_the_queue_had() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let album = vec![l.tracks[0], l.tracks[1], l.tracks[2]];
    s.rt.send(Command::PlayTracks { tracks: album.clone(), start: 0, context: "Альбом".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "the queue", |st| st.queue.next.len() == 2);
    assert!(s.rt.state().queue.radio.is_none(), "no radio before the last track");
    let context = s.rt.state().player.context_header(nikgob_view::Locale::Ru).0;
    end_current(&s);
    end_current(&s);
    // The last track plays: similar ones join the queue behind it.
    wait_for(&s.rt, "autoplay", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && st.queue.next.len() == 3
    });
    let st = s.rt.state();
    assert_eq!(
        st.queue.radio.as_ref().unwrap().title,
        RadioTitle::Autoplay(st.player.current.as_ref().unwrap().title.clone())
    );
    assert_eq!(st.player.current.as_ref().map(|t| t.id), Some(album[2]));
    assert!(st.queue.next.iter().all(|e| !album.contains(&e.track.id)), "nothing the queue had");
    assert_eq!(st.player.context_header(nikgob_view::Locale::Ru).0, context, "the queue keeps its name");
    drop(st);

    // Off: a queue simply ends, and the radio it had stops picking.
    let prefs = Prefs { autoplay: false, ..s.rt.state().prefs.clone() };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    wait_for(&s.rt, "autoplay off", |st| st.queue.radio.is_none());
    s.rt.send(Command::PlayTracks { tracks: vec![l.tracks[4]], start: 0, context: "test".into() });
    wait_for(&s.rt, "the lone track", |st| st.player.current.as_ref().is_some_and(|t| t.id == l.tracks[4]));
    std::thread::sleep(Duration::from_millis(300));
    let st = s.rt.state();
    assert!(st.queue.radio.is_none() && st.queue.next.is_empty(), "{:?}", st.queue.radio);
}

#[test]
fn repeat_all_suspends_autoplay_and_loops_strictly_the_album() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let album = vec![l.tracks[0], l.tracks[1], l.tracks[2]];
    s.rt.send(Command::PlayTracks { tracks: album.clone(), start: 0, context: "Альбом".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "the album queue", |st| st.queue.next.len() == 2);

    end_current(&s);
    end_current(&s);
    wait_for(&s.rt, "autoplay active on last track", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == album[2])
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });

    // Repeat All suspends autoplay and strips its picks while preserving prefs.autoplay.
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat all strips autoplay", |st| {
        st.player.repeat == Repeat::All && st.queue.radio.is_none() && st.queue.next.is_empty()
    });
    {
        let st = s.rt.state();
        assert!(st.prefs.autoplay, "prefs.autoplay must stay intact");
        assert_eq!(st.player.current.as_ref().map(|t| t.id), Some(album[2]));
        let prev_ids: Vec<TrackId> = st.queue.prev.iter().map(|e| e.track.id).collect();
        assert_eq!(prev_ids, vec![album[0], album[1]]);
    }

    // Finishing the last track loops directly back to track 1 of the album.
    end_current(&s);
    wait_for(&s.rt, "wrapped to track 1", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == album[0]) && st.queue.next.len() == 2
    });
    {
        let st = s.rt.state();
        assert!(st.queue.radio.is_none());
        assert!(st.queue.prev.is_empty());
        let next_ids: Vec<TrackId> = st.queue.next.iter().map(|e| e.track.id).collect();
        assert_eq!(next_ids, vec![album[1], album[2]]);
    }

    // Explicit user-started radios are untouched when cycling Repeat on.
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat one before explicit radio", |st| st.player.repeat == Repeat::One);
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat off before explicit radio", |st| st.player.repeat == Repeat::Off);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(l.tracks[5]) });
    wait_for(&s.rt, "explicit radio active", |st| {
        st.queue.radio.as_ref().is_some_and(|r| !r.autoplay && !r.extending) && st.queue.next.len() == 3
    });
    let explicit_next: Vec<TrackId> = {
        let st = s.rt.state();
        st.queue.next.iter().map(|e| e.track.id).collect()
    };
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "explicit radio preserved under repeat all", |st| st.player.repeat == Repeat::All);
    {
        let st = s.rt.state();
        assert!(st.queue.radio.as_ref().is_some_and(|r| !r.autoplay));
        let next_ids: Vec<TrackId> = st.queue.next.iter().map(|e| e.track.id).collect();
        assert_eq!(next_ids, explicit_next);
    }
}

#[test]
fn repeat_cycle_off_all_one_off_on_last_track_restores_stashed_autoplay() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let album = vec![l.tracks[0], l.tracks[1], l.tracks[2]];
    s.rt.send(Command::PlayTracks { tracks: album.clone(), start: 0, context: "Альбом".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "the album queue", |st| st.queue.next.len() == 2);

    end_current(&s);
    end_current(&s);
    wait_for(&s.rt, "autoplay ready", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == album[2])
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });

    let (stashed_tracks, stashed_whys, radio_title) = {
        let st = s.rt.state();
        let tracks: Vec<TrackId> = st.queue.next.iter().map(|e| e.track.id).collect();
        let whys: Vec<Option<String>> = st.queue.next.iter().map(|e| e.why.clone()).collect();
        let title = st.queue.radio.as_ref().unwrap().title.clone();
        (tracks, whys, title)
    };

    // Off -> All -> One -> Off while remaining on the last track.
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat all", |st| {
        st.player.repeat == Repeat::All && st.queue.radio.is_none() && st.queue.next.is_empty()
    });
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat one", |st| {
        st.player.repeat == Repeat::One && st.queue.radio.is_none() && st.queue.next.is_empty()
    });
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat off restores stashed autoplay", |st| {
        st.player.repeat == Repeat::Off
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });
    {
        let st = s.rt.state();
        assert!(st.prefs.autoplay);
        assert_eq!(st.queue.radio.as_ref().unwrap().title, radio_title);
        let restored_tracks: Vec<TrackId> = st.queue.next.iter().map(|e| e.track.id).collect();
        let restored_whys: Vec<Option<String>> = st.queue.next.iter().map(|e| e.why.clone()).collect();
        assert_eq!(restored_tracks, stashed_tracks, "exact stashed tracks restored in order");
        assert_eq!(restored_whys, stashed_whys, "exact stashed explanations restored");
    }

    // Stepping into an autoplay track before Repeat keeps it playing uninterrupted while stripping upcoming picks.
    let first_pick = stashed_tracks[0];
    end_current(&s);
    wait_for(&s.rt, "first autoplay pick playing", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == first_pick)
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });
    let upcoming_after_pick: Vec<TrackId> = {
        let st = s.rt.state();
        st.queue.next.iter().map(|e| e.track.id).collect()
    };
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat all keeps playing autoplay track", |st| {
        st.player.repeat == Repeat::All && st.queue.radio.is_none() && st.queue.next.is_empty()
    });
    assert_eq!(s.rt.state().player.current.as_ref().map(|t| t.id), Some(first_pick));
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat one on autoplay track", |st| st.player.repeat == Repeat::One);
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat off restores tail behind playing autoplay track", |st| {
        st.player.repeat == Repeat::Off
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });
    let restored_tail: Vec<TrackId> = {
        let st = s.rt.state();
        st.queue.next.iter().map(|e| e.track.id).collect()
    };
    assert_eq!(restored_tail, upcoming_after_pick);
}

#[test]
fn turning_repeat_off_mid_album_after_wrap_waits_for_last_track() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let album = vec![l.tracks[0], l.tracks[1], l.tracks[2]];
    s.rt.send(Command::PlayTracks { tracks: album.clone(), start: 0, context: "Альбом".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "the album queue", |st| st.queue.next.len() == 2);

    end_current(&s);
    end_current(&s);
    wait_for(&s.rt, "autoplay active", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && st.queue.next.len() == 3
    });

    // Enable Repeat All, wrap back to track 1, then disable Repeat mid-album.
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat all active", |st| {
        st.player.repeat == Repeat::All && st.queue.radio.is_none() && st.queue.next.is_empty()
    });
    end_current(&s);
    wait_for(&s.rt, "wrapped back to track 1", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == album[0]) && st.queue.next.len() == 2
    });

    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat one", |st| st.player.repeat == Repeat::One);
    s.rt.send(Command::CycleRepeat);
    wait_for(&s.rt, "repeat off mid-album", |st| st.player.repeat == Repeat::Off);
    std::thread::sleep(Duration::from_millis(250));
    {
        let st = s.rt.state();
        assert!(st.queue.radio.is_none(), "stash must be dropped mid-album");
        let next_ids: Vec<TrackId> = st.queue.next.iter().map(|e| e.track.id).collect();
        assert_eq!(next_ids, vec![album[1], album[2]], "no premature autoplay entries mid-album");
    }

    // Track 2 still has track 3 ahead: no autoplay yet.
    end_current(&s);
    wait_for(&s.rt, "track 2 playing", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == album[1]) && st.queue.next.len() == 1
    });
    assert!(s.rt.state().queue.radio.is_none());

    // Reaching track 3 (last track) again triggers autoplay normally.
    end_current(&s);
    wait_for(&s.rt, "autoplay fires again at album end", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == album[2])
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });
    {
        let st = s.rt.state();
        assert!(st.queue.next.iter().all(|e| !album.contains(&e.track.id)));
    }
}

#[test]
fn a_radio_switched_to_downloaded_only_drops_what_streams_and_picks_again() {
    let l = library(3, 6, 5, &[]);
    let streams = add_streams(&l);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(streams[1]) });
    wait_for(&s.rt, "the stream's radio", |st| st.queue.radio.is_some() && st.queue.next.len() >= 3);
    let streamed = |st: &ViewState| st.queue.next.iter().filter(|e| streams.contains(&e.track.id)).count();
    assert!(streamed(&s.rt.state()) > 0, "the radio of a streamed song plays its neighbours");

    let prefs = Prefs { mixes_downloaded_only: true, ..s.rt.state().prefs.clone() };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    wait_for(&s.rt, "only files ahead", |st| streamed(st) == 0 && st.queue.next.len() >= 2);
    assert!(s.rt.state().queue.next.iter().all(|e| e.track.has_local));
}

/// Ends the playing item; returns once the next one was asked for.
fn end_current(s: &Started) {
    let (id, n) = {
        let asked = s.asked.lock().unwrap();
        (asked.last().unwrap().id, asked.len())
    };
    s.rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
    s.rt.playback_sender().send(PlaybackEvent::Ended { id }).unwrap();
    wait_until("the next track", || s.asked.lock().unwrap().len() > n);
}

#[test]
fn a_radio_extends_itself_and_survives_a_restart() {
    let l = library(3, 6, 5, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the home", home_ready);
    let seed = l.tracks[3];
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(seed) });
    wait_until("the seed plays", || !s.asked.lock().unwrap().is_empty());
    assert_eq!(s.rt.state().player.current.as_ref().map(|t| t.id), Some(seed));
    wait_for(&s.rt, "three ahead", |st| st.queue.next.len() == 3);
    let title = s.rt.state().queue.radio.clone().unwrap().title;
    assert!(matches!(title, RadioTitle::Seed(_)), "{title:?}");
    assert_eq!(current_start(&l.lib, &s.rt).context, EventContext::Radio);

    // Two left: the short buffer fills up to three again by itself.
    for _ in 0..7 {
        end_current(&s);
    }
    wait_for(&s.rt, "the queue to extend", |st| st.queue.next.len() == 3 && st.queue.prev.len() == 7);
    let upcoming: Vec<TrackId> = s.rt.state().queue.next.iter().map(|e| e.track.id).collect();
    let played: Vec<TrackId> = s.rt.state().queue.prev.iter().map(|e| e.track.id).collect();
    assert!(upcoming.iter().all(|t| !played.contains(t)), "nothing served twice");
    drop(s);

    // The radio goes on after a restart.
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the radio back", |st| st.queue.radio.as_ref().is_some_and(|r| r.title == title));
    let left = s.rt.state().queue.next.len();
    assert_eq!(left, 3);
    let restored: Vec<u64> = s.rt.state().queue.next.iter().map(|e| e.entry).collect();
    s.rt.send(Command::TogglePlay);
    wait_until("the restored track plays", || !s.asked.lock().unwrap().is_empty());
    // The restored tail is still the radio's: a skip picks it again.
    s.rt.send(Command::Next);
    wait_for(&s.rt, "the restored tail picked again", |st| {
        st.queue.current_entry == Some(restored[0])
            && st.queue.radio.as_ref().is_some_and(|r| !r.extending)
            && st.queue.next.len() == 3
            && !st.queue.next.iter().any(|e| restored[1..].contains(&e.entry))
    });
    for _ in 0..10 {
        end_current(&s);
    }
    wait_for(&s.rt, "the restored radio to extend", |st| st.queue.next.len() == 3 && st.queue.prev.len() >= 17);
}

#[test]
fn track_radio_on_current_track_continues_without_restarting() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);

    // Play an album from its second track so both history and upcoming are populated.
    let album = l.tracks[0..5].to_vec();
    let seed = album[2];
    let other = l.tracks[10];
    s.rt.send(Command::PlayTracks {
        tracks: album.clone(),
        start: 2,
        context: nikgob_view::QueueOrigin::Album("Album".into()),
    });
    wait_until("album track plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "album queue ready", |st| {
        st.player.current.as_ref().map(|t| t.id) == Some(seed)
            && st.queue.prev.len() == 2
            && st.queue.next.len() == 2
    });

    // Advance into the track, then start track radio on the same playing track.
    s.rt.send(Command::Seek(Duration::from_secs(42)));
    wait_for(&s.rt, "seek landed", |st| st.player.position >= Duration::from_secs(42));
    let entry_id = s.rt.state().queue.current_entry.expect("current entry");
    let plays_before = s.asked.lock().unwrap().len();
    let ends_before = l
        .lib
        .recent_events(50)
        .unwrap()
        .into_iter()
        .filter(|e| e.track_id == seed && matches!(e.event_type, EventType::Skip | EventType::Complete))
        .count();

    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(seed) });
    wait_for(&s.rt, "radio picks queued around playing track", |st| {
        st.queue.radio.as_ref().is_some_and(|r| matches!(r.title, RadioTitle::Seed(_)))
            && st.queue.next.len() == 3
    });
    let st = s.rt.state();
    assert_eq!(st.queue.current_entry, Some(entry_id), "same queue entry kept");
    assert_eq!(st.player.current.as_ref().map(|t| t.id), Some(seed));
    assert_eq!(st.player.status, nikgob_view::Status::Playing);
    assert!(st.player.position >= Duration::from_secs(42), "position preserved: {:?}", st.player.position);
    assert!(st.queue.prev.is_empty(), "old album history cleared");
    assert!(!st.queue.next.iter().any(|e| e.track.id == seed), "seed not duplicated ahead");
    drop(st);
    assert_eq!(s.asked.lock().unwrap().len(), plays_before, "playback must not restart from 0:00");
    let ends_after = l
        .lib
        .recent_events(50)
        .unwrap()
        .into_iter()
        .filter(|e| e.track_id == seed && matches!(e.event_type, EventType::Skip | EventType::Complete))
        .count();
    assert_eq!(ends_after, ends_before, "must not record a spurious skip on the playing seed");

    // Pausing mid-track and starting track radio on the same track resumes in place without restarting.
    s.rt.send(Command::Pause);
    wait_for(&s.rt, "paused", |st| st.player.status == nikgob_view::Status::Paused);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(seed) });
    wait_for(&s.rt, "resumed with new radio", |st| {
        st.player.status == nikgob_view::Status::Playing && st.queue.next.len() == 3
    });
    assert_eq!(s.asked.lock().unwrap().len(), plays_before, "paused seed must resume, not restart");
    assert!(s.rt.state().player.position >= Duration::from_secs(42));
    assert_eq!(s.rt.state().queue.current_entry, Some(entry_id));

    // Finishing the seed advances directly into the radio's first pick.
    let next_expected = s.rt.state().queue.next[0].track.id;
    end_current(&s);
    wait_for(&s.rt, "radio pick plays next", |st| {
        st.player.current.as_ref().map(|t| t.id) == Some(next_expected)
    });

    // Starting track radio on a different track still starts that track immediately.
    let plays_now = s.asked.lock().unwrap().len();
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(other) });
    wait_until("different seed starts", || s.asked.lock().unwrap().len() > plays_now);
    wait_for(&s.rt, "different seed is current", |st| {
        st.player.current.as_ref().map(|t| t.id) == Some(other) && st.queue.next.len() == 3
    });
}

/// «Моя волна»: it starts from nothing, keeps three ahead; «↻ Другой
/// вайб» replaces its whole tail and, once the new tail is there, moves on
/// to its first song (the song left is no skip: nothing of it ended); a
/// chip of its header replaces the tail while the track playing goes on;
/// the novelty chosen is kept, and a card of «Миксы для тебя» starts it
/// with the card's filter.
#[test]
fn the_wave_plays_and_turns_without_a_skip() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayWave { preset: None });
    wait_until("the wave plays", || !s.asked.lock().unwrap().is_empty());
    let settled = |st: &ViewState| st.queue.radio.as_ref().is_some_and(|r| !r.extending && r.wave.is_some()) && st.queue.next.len() == 3;
    wait_for(&s.rt, "three ahead", settled);
    let st = s.rt.state();
    let radio = st.queue.radio.clone().unwrap();
    assert_eq!(radio.title, RadioTitle::Wave);
    let wave = radio.wave.unwrap();
    assert_eq!(wave.filter, nikgob_view::WaveFilter::default());
    assert_eq!(wave.preset, None);
    let entries = |st: &ViewState| st.queue.next.iter().map(|e| e.entry).collect::<Vec<u64>>();

    // «Другой вайб»: a new tail, and its first song plays; no end recorded
    // for the song left.
    let left = st.queue.current_entry;
    let left_track = st.player.current.as_ref().map(|t| t.id).unwrap();
    let before = entries(&st);
    // The worker publishes under the lock: no guard held while it works.
    drop(st);
    let events = l.lib.recent_events(10_000).unwrap().len();
    let asked = s.asked.lock().unwrap().len();
    s.rt.send(Command::OtherVibe);
    wait_for(&s.rt, "the new vibe playing", |st| {
        st.queue.current_entry.is_some_and(|c| Some(c) != left && !before.contains(&c))
            && settled(st)
            && !entries(st).iter().any(|e| before.contains(e))
    });
    assert!(s.asked.lock().unwrap().len() > asked, "the new vibe's first song was asked for");
    let new = l.lib.recent_events(10_000).unwrap();
    let added = &new[..new.len() - events];
    assert!(added.iter().all(|e| e.event_type == nikgob_core::model::EventType::Start), "{added:?}");
    assert!(!added.iter().any(|e| e.track_id == left_track), "nothing ended for the song left");
    let current = s.rt.state().queue.current_entry;

    // A chip: the filter is the wave's, the tail new, the novelty kept.
    let before = entries(&s.rt.state());
    let familiar = nikgob_view::WaveFilter { novelty: nikgob_view::WaveNovelty::Familiar, ..Default::default() };
    let t0 = Instant::now();
    s.rt.send(Command::SetWave(familiar));
    wait_for(&s.rt, "the familiar tail", |st| {
        st.queue.current_entry == current
            && settled(st)
            && !entries(st).iter().any(|e| before.contains(e))
            && st.queue.radio.as_ref().and_then(|r| r.wave.as_ref()).is_some_and(|w| w.filter == familiar)
    });
    eprintln!("a chip rebuilt the tail in {:?}", t0.elapsed());
    assert_eq!(s.rt.state().prefs.wave_novelty, nikgob_view::WaveNovelty::Familiar);

    // A character this library has nothing of: it holds (the chip shows
    // it), the tail is empty, the track playing goes on, and the wave
    // does not ask again and again.
    let calm = nikgob_view::WaveFilter { character: nikgob_view::WaveCharacter::Calm, ..familiar };
    let before = entries(&s.rt.state());
    s.rt.send(Command::SetWave(calm));
    wait_for(&s.rt, "the calm answer", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        st.toasts.iter().any(|t| t.text == nothing)
            || st.queue.radio.as_ref().is_some_and(|r| !r.extending) && st.queue.next.len() == 3 && !entries(st).iter().any(|e| before.contains(e))
    });
    let st = s.rt.state();
    assert_eq!(st.queue.radio.as_ref().and_then(|r| r.wave.as_ref()).map(|w| w.filter), Some(calm), "the character holds");
    assert_eq!(st.queue.current_entry, current);
    if st.queue.next.is_empty() {
        drop(st);
        // Not picking again and again: idle whenever looked at.
        for _ in 0..5 {
            std::thread::sleep(Duration::from_millis(60));
            let st = s.rt.state();
            let r = st.queue.radio.as_ref().expect("the wave goes on");
            assert!(!r.extending, "the dry wave picks again");
        }
        // Another chip asks again.
        s.rt.send(Command::SetWave(familiar));
        wait_for(&s.rt, "the familiar tail back", settled);
    } else {
        drop(st);
    }

    // A card of the row: its own filter.
    s.rt.send(Command::PlayWave { preset: Some(nikgob_view::MixKey::Everything) });
    wait_for(&s.rt, "the card's wave", |st| {
        settled(st)
            && st.queue.radio.as_ref().and_then(|r| r.wave.as_ref()).is_some_and(|w| {
                w.preset == Some(nikgob_view::MixKey::Everything)
                    && w.filter == nikgob_view::WaveFilter { novelty: nikgob_view::WaveNovelty::Familiar, ..Default::default() }
            })
    });
}

/// A chip changed while the wave's first picks are on their way: the
/// newer filter wins, the picks of the old one never start. («Только
/// новое» with no new music found: nothing plays at all.)
#[test]
fn a_chip_while_the_wave_starts_wins() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayWave { preset: None });
    let only_new = nikgob_view::WaveFilter { novelty: nikgob_view::WaveNovelty::OnlyNew, ..Default::default() };
    s.rt.send(Command::SetWave(only_new));
    wait_for(&s.rt, "the newer filter's answer", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        st.queue.current_entry.is_some() || st.toasts.iter().any(|t| t.text == nothing)
    });
    let st = s.rt.state();
    assert!(st.queue.current_entry.is_none(), "the library picks of «Баланс» started");
    assert!(st.queue.radio.is_none());
}

/// With the refill explicitly off: «Только новое» with no new music of
/// its filter ends at once and asks the services nothing for it.
#[test]
fn a_dry_wave_ends_at_once_without_the_refill() {
    let l = library(3, 6, 5, &[]);
    let yt = Arc::new(FakeService::youtube());
    let dz = Arc::new(FakeService::deezer());
    let prefs = Prefs {
        mixes_with_new: false,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::OnlyNew,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, StreamSchedule { wave_refill: false, ..schedule() });
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "the wave's end", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        st.toasts.iter().any(|t| t.text == nothing)
    });
    let st = s.rt.state();
    assert!(st.queue.current_entry.is_none() && st.queue.radio.is_none());
    drop(st);
    drop(s);
    assert!(l.lib.cache_get("niche.day").unwrap().is_none(), "no top-up asked");
    for k in std::iter::once("all".to_owned()).chain((0..12).map(|k| format!("p{k}"))) {
        assert!(l.lib.cache_get(&format!("niche.wave.any.{k}")).unwrap().is_none(), "{k}");
    }
}

/// «Только новое» with no new music of its filter yet, the refill on: the
/// wave does not give up at once, it waits while its filter is topped up
/// from the services (even with the mixes playing no new music), and ends
/// cleanly when the top-up brings nothing.
#[test]
fn a_dry_only_new_wave_waits_for_its_refill_then_ends() {
    let l = library(3, 6, 5, &[]);
    let yt = Arc::new(FakeService::youtube());
    let dz = Arc::new(FakeService::deezer());
    let prefs = Prefs {
        mixes_with_new: false,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::OnlyNew,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, refill_schedule());
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "the wave's end", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        st.toasts.iter().any(|t| t.text == nothing)
    });
    let st = s.rt.state();
    assert!(st.queue.current_entry.is_none() && st.queue.radio.is_none());
    drop(st);
    // The services were asked for the wave's filter before it ended (the
    // niches' day budget counts the requests; the home asks none here),
    // and the count is kept at shutdown at the latest.
    drop(s);
    let day: Option<(String, u32)> = l.lib.cache_get("niche.day").unwrap().and_then(|(_, v)| serde_json::from_str(&v).ok());
    assert!(day.is_some_and(|d| d.1 >= 1), "{:?} {:?}", yt.all_calls(), dz.all_calls());
}

/// The same with the window hidden and nothing playing: the top-up a wave
/// waits for goes on (it is not left for the window to show again).
#[test]
fn a_dry_wave_waits_for_its_refill_with_the_window_hidden() {
    let l = library(3, 6, 5, &[]);
    let yt = Arc::new(FakeService::youtube());
    let dz = Arc::new(FakeService::deezer());
    let prefs = Prefs {
        mixes_with_new: false,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::OnlyNew,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, refill_schedule());
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::WindowState { visible: false, focused: false });
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "the wave's end", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        st.toasts.iter().any(|t| t.text == nothing)
    });
    let day: Option<(String, u32)> = l.lib.cache_get("niche.day").unwrap().and_then(|(_, v)| serde_json::from_str(&v).ok());
    assert!(day.is_some_and(|d| d.1 >= 1), "{:?} {:?}", yt.all_calls(), dz.all_calls());
}

/// A wave started after a restart, whose filter has no new songs in the
/// pool yet but was topped up lately: it plays what that top-up kept, at
/// once, without asking the services again (not «Нечего играть»).
#[test]
fn a_dry_wave_plays_what_its_filter_was_topped_up_with_lately() {
    // One taste style keeps the wave on a single deterministic cluster across
    // restart so the second run hits the filter topped up in the first run
    // instead of randomly picking a different un-topped cluster.
    let l = library(1, 6, 5, &[]);
    let yt = Arc::new(
        FakeService::youtube()
            .with_track("nw1", "Far Away Song", "Unknown Stranger", 200)
            .with_track("nw2", "Another Far Song", "Other Stranger", 210),
    );
    let dz = Arc::new(FakeService::deezer());
    let prefs = || Prefs {
        mixes_with_new: false,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::OnlyNew,
        ..Prefs::default()
    };
    let services = || -> Vec<Arc<dyn StreamService>> { vec![yt.clone(), dz.clone()] };
    {
        let s = start_with(&l.lib, services(), prefs(), None, refill_schedule());
        wait_for(&s.rt, "the home", |st| st.home.hero.is_some());
        s.rt.send(Command::PlayWave { preset: None });
        wait_for(&s.rt, "the wave's end", |st| {
            let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
            st.toasts.iter().any(|t| t.text == nothing)
        });
    }
    // What the top-ups of the wave's filters (one a cluster) kept
    // (nothing): as if each had found two new songs.
    let keys: Vec<String> = std::iter::once("all".to_owned()).chain((0..12).map(|k| format!("p{k}"))).map(|s| format!("niche.wave.any.{s}")).collect();
    let mut topped = 0;
    for key in &keys {
        let Some((at, json)) = l.lib.cache_get(key).unwrap() else { continue };
        let mut kept: serde_json::Value = serde_json::from_str(&json).unwrap();
        let seed = kept["seeds"][0].clone();
        kept["tracks"] = serde_json::Value::Array(yt.tracks().into_iter().map(|t| serde_json::json!([t, [seed.clone()]])).collect());
        l.lib.cache_put(key, at, &kept.to_string()).unwrap();
        topped += 1;
    }
    assert!(topped > 0, "the wave's top-ups are kept");
    let asked = |lib: &Library| -> u32 {
        lib.cache_get("niche.day").unwrap().and_then(|(_, v)| serde_json::from_str::<(String, u32)>(&v).ok()).map_or(0, |d| d.1)
    };
    let before = asked(&l.lib);

    let s = start_with(&l.lib, services(), prefs(), None, refill_schedule());
    wait_for(&s.rt, "the home", |st| st.home.hero.is_some());
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "the kept songs", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        assert!(!st.toasts.iter().any(|t| t.text == nothing), "wave gave up instead of playing cached refill");
        st.queue.current_entry.is_some() && st.queue.radio.is_some()
    });
    let st = s.rt.state();
    let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
    assert!(!st.toasts.iter().any(|t| t.text == nothing));
    drop(st);
    assert_eq!(asked(&l.lib), before, "nothing asked again");
}

/// Starting a new wave while an earlier dry wave's refill is in flight:
/// the older wave's empty refill ending never aborts the newer wave.
#[test]
fn a_new_wave_ignores_an_older_waves_refill_ending() {
    let l = library(3, 6, 5, &[]);
    let yt = Arc::new(FakeService::youtube());
    let dz = Arc::new(FakeService::deezer());
    let prefs = Prefs {
        mixes_with_new: false,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::OnlyNew,
        ..Prefs::default()
    };
    let sched = StreamSchedule { discover_gap: (Duration::from_millis(80), Duration::from_millis(120)), ..refill_schedule() };
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, sched);
    wait_for(&s.rt, "the home", home_ready);
    // Start a dry OnlyNew wave that waits for its top-up.
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "first wave waiting", |st| st.queue.radio.as_ref().is_some_and(|r| r.extending && r.wave.is_some()));
    // Switch novelty to Familiar and start a brand-new wave (new run_id)
    // before the old top-up finishes.
    s.rt.send(Command::SetWave(nikgob_view::WaveFilter { novelty: nikgob_view::WaveNovelty::Familiar, ..nikgob_view::WaveFilter::default() }));
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "fresh wave playing", |st| st.queue.current_entry.is_some() && st.queue.radio.is_some());
    // Let any in-flight top-up from the first filter finish and confirm the new wave stays alive without «Нечего играть».
    std::thread::sleep(Duration::from_millis(350));
    let st = s.rt.state();
    let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
    assert!(st.queue.radio.is_some() && st.queue.current_entry.is_some(), "new wave must keep playing");
    assert!(!st.toasts.iter().any(|t| t.text == nothing), "stale refill must not toast nothing_to_play");
}

/// A like of a familiar track teaches the wave its cluster (α), as one of
/// a new track does; the wave's state is saved with the queue.
#[test]
fn a_wave_learns_a_like_of_a_familiar_track() {
    let l = library(3, 6, 5, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let alphas = || -> f64 {
        let session: serde_json::Value = serde_json::from_slice(&std::fs::read(dir.path().join("session.json")).unwrap()).unwrap();
        let arms = session["radio"]["state"]["wave"]["arms"].as_array().cloned().unwrap_or_default();
        assert!(!arms.is_empty(), "the wave's arms are saved");
        arms.iter().map(|a| a["alpha"].as_f64().unwrap()).sum()
    };
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "three ahead", |st| st.queue.radio.as_ref().is_some_and(|r| !r.extending && r.wave.is_some()) && st.queue.next.len() == 3);
    drop(s);
    let before = alphas();

    // Back after a restart; every track of this library was heard out.
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the wave back", |st| st.queue.radio.as_ref().is_some_and(|r| r.wave.is_some()));
    s.rt.send(Command::TogglePlay);
    wait_until("it plays", || !s.asked.lock().unwrap().is_empty());
    let track = s.rt.state().player.current.as_ref().unwrap().id;
    s.rt.send(Command::Like(nikgob_core::model::LikeTarget::Track(track), true));
    s.rt.send(Command::SetVolume(0.5));
    wait_for(&s.rt, "the like", |st| (st.player.volume - 0.5).abs() < 1e-3);
    drop(s);
    assert_eq!(alphas(), before + 1.0, "its cluster's α grew");
}

/// Every start says who chose it and what plays it, every end why it
/// ended, and closing the app ends the track that plays.
#[test]
fn plays_record_who_chose_them_and_why_they_ended() {
    use nikgob_core::model::{EndReason, EventOrigin};
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    // The model is kept as the first build learnt it, and learns online.
    let kept = || -> serde_json::Value {
        serde_json::from_str(&l.lib.cache_get("recs.model").unwrap().expect("the model is kept").1).unwrap()
    };
    let before = kept();
    let album = l.lib.get_track(l.tracks[0]).unwrap().unwrap().release_id.unwrap();
    let last = |kind: EventType| {
        l.lib.recent_events(100).unwrap().into_iter().find(|e| e.event_type == kind && e.ts > now_ms() - 60_000)
    };
    s.rt.send(Command::PlayRelease { id: album, start: None, shuffle: false });
    let first = current_start(&l.lib, &s.rt);
    assert_eq!(first.origin, Some(EventOrigin::Manual));
    assert_eq!(first.context_id, Some(format!("release:{album}")));
    s.rt.send(Command::Next);
    wait_until("the second start", || current_start(&l.lib, &s.rt).id != first.id);
    let skip = last(EventType::Skip).unwrap();
    assert_eq!((skip.track_id, skip.end_reason), (first.track_id, Some(EndReason::UserNext)));
    let second = current_start(&l.lib, &s.rt);
    assert_eq!(second.origin, Some(EventOrigin::Queue));
    end_current(&s);
    wait_until("the third start", || current_start(&l.lib, &s.rt).id != second.id);
    assert_eq!(last(EventType::Complete).unwrap().end_reason, Some(EndReason::Ended));
    assert_eq!(current_start(&l.lib, &s.rt).origin, Some(EventOrigin::Queue));
    let third = current_start(&l.lib, &s.rt);
    // An early-skipped manual pick must NOT teach `weights.next` (07-REC-1).
    s.rt.send(Command::PlayTracks { tracks: vec![l.tracks[6]], start: 0, context: "test".into() });
    wait_until("the early-skipped picked track", || current_start(&l.lib, &s.rt).track_id == l.tracks[6]);
    let skip = last(EventType::Skip).unwrap();
    assert_eq!((skip.track_id, skip.end_reason), (third.track_id, Some(EndReason::UserPick)));
    assert_eq!(current_start(&l.lib, &s.rt).origin, Some(EventOrigin::Manual));

    // A manual pick that plays to completion DOES teach `weights.next`, while
    // skipping `l.tracks[6]` early via `UserPick` discards its deferred lesson.
    s.rt.send(Command::PlayTracks { tracks: vec![l.tracks[7], l.tracks[8]], start: 0, context: "test".into() });
    wait_until("the completed picked track", || current_start(&l.lib, &s.rt).track_id == l.tracks[7]);
    assert_eq!(current_start(&l.lib, &s.rt).origin, Some(EventOrigin::Manual));
    end_current(&s);
    wait_until("the queued track after picked", || current_start(&l.lib, &s.rt).track_id == l.tracks[8]);
    assert_eq!(last(EventType::Complete).unwrap().track_id, l.tracks[7]);
    drop(s);
    let closed = last(EventType::Skip).unwrap();
    assert_eq!((closed.track_id, closed.end_reason), (l.tracks[8], Some(EndReason::AppClosed)));
    // Early skips and completes taught the skip model; only the completed
    // manual pick (not the early-skipped one) taught the next-start model.
    let after = kept();
    let seen = |w: &serde_json::Value, m: &str| w[m]["seen"].as_u64().unwrap();
    assert!(seen(&after, "skip") >= seen(&before, "skip") + 2, "{before} {after}");
    assert_eq!(seen(&after, "next"), seen(&before, "next") + 1, "{before} {after}");
}

/// Each start records the context it plays in: an album started from a
/// service's page after a mix is the album's, not the mix's, and what
/// autoplay adds after the album plays in autoplay, not in the album.
#[test]
fn plays_record_the_context_they_play_in() {
    use nikgob_core::model::EventOrigin;
    use nikgob_core::streaming::RemoteId;
    let l = library(3, 6, 5, &[]);
    let yt: Arc<dyn StreamService> = Arc::new(FakeService::new(Service::Youtube).with_album("hm3", "Heavy Metal 3", 2));
    let s = start(&l.lib, vec![yt], Prefs::default(), None);
    wait_for(&s.rt, "the home's mixes", home_ready);

    s.rt.send(Command::PlayMix { id: MixId::Daily });
    wait_until("the daily mix plays", || !s.asked.lock().unwrap().is_empty());
    let mix = current_start(&l.lib, &s.rt);
    assert_eq!(mix.context, EventContext::HomeSection);
    assert!(mix.context_id.as_deref().is_some_and(|c| c.starts_with("mix:")), "{:?}", mix.context_id);

    let album = RemoteId::new(Service::Youtube, "yt-alb-hm3");
    s.rt.send(Command::PlayStreamAlbum { id: album.clone(), start: None, shuffle: false });
    wait_until("the album plays", || current_start(&l.lib, &s.rt).id != mix.id);
    let first = current_start(&l.lib, &s.rt);
    assert_eq!(first.context, EventContext::Album);
    let release = l.lib.release_by_remote(&album).unwrap().expect("the album is known now");
    assert_eq!(first.context_id, Some(format!("release:{release}")), "not the mix's");

    // The album's last track: autoplay joins behind it.
    end_current(&s);
    wait_for(&s.rt, "autoplay", |st| st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && !st.queue.next.is_empty());
    let last = current_start(&l.lib, &s.rt);
    assert_eq!((last.context, last.context_id.clone()), (EventContext::Album, Some(format!("release:{release}"))));
    end_current(&s);
    wait_until("autoplay's first pick", || current_start(&l.lib, &s.rt).id != last.id);
    let picked = current_start(&l.lib, &s.rt);
    assert_eq!(picked.origin, Some(EventOrigin::Autoplay));
    assert_eq!(picked.context, EventContext::Radio, "autoplay, not the album");
    assert!(picked.context_id.as_deref().is_some_and(|c| c.starts_with("autoplay:")), "{:?}", picked.context_id);
}

/// The end of a play says how far the window was while it played (hidden
/// 1, in view behind another 0.5) and the player's volume; before the
/// window said anything, the attention is unknown.
#[test]
fn a_play_records_how_far_the_window_was() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let album = l.lib.get_track(l.tracks[0]).unwrap().unwrap().release_id.unwrap();
    let complete = || {
        l.lib.recent_events(100).unwrap().into_iter().find(|e| e.event_type == EventType::Complete && e.ts > now_ms() - 60_000)
    };
    let play_out = |s: &Started| {
        let id = s.asked.lock().unwrap().last().unwrap().id;
        s.rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        end_current(s);
    };
    s.rt.send(Command::PlayRelease { id: album, start: None, shuffle: false });
    let first = current_start(&l.lib, &s.rt);
    play_out(&s);
    wait_until("the first complete", || complete().is_some_and(|e| e.track_id == first.track_id));
    let e = complete().unwrap();
    assert_eq!(e.attention, None, "the window said nothing yet");
    assert!(e.volume.is_some_and(|v| (v - 0.8).abs() < 1e-3), "{:?}", e.volume);
    for (visible, want) in [(false, 1.0), (true, 0.5)] {
        s.rt.send(Command::WindowState { visible, focused: false });
        let playing = current_start(&l.lib, &s.rt);
        play_out(&s);
        wait_until("its complete", || complete().is_some_and(|e| e.track_id == playing.track_id));
        let e = complete().unwrap();
        assert!(e.attention.is_some_and(|a| (a - want).abs() < 0.1), "visible {visible}: {:?}", e.attention);
    }
}

#[test]
fn an_early_skip_teaches_the_radio() {
    let l = library(3, 6, 5, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Artist(l.artists[0]) });
    wait_for(&s.rt, "the artist's radio", |st| st.queue.next.len() >= 3 && st.player.current.is_some());
    let skipped = s.rt.state().player.current.as_ref().unwrap().id;
    s.rt.send(Command::Next);
    wait_for(&s.rt, "the next one", |st| st.player.current.as_ref().is_some_and(|t| t.id != skipped));
    drop(s);
    let session: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("session.json")).unwrap()).unwrap();
    let lessons = &session["radio"]["state"]["skipped"];
    assert_eq!(lessons[0]["Track"], serde_json::json!(skipped.to_string()), "{lessons}");
}

/// The radio's short tail follows what the user does:
/// an early skip keeps the next track (it is preloaded) and picks the rest
/// again; a second one running replaces the whole tail, and playback waits
/// for the new picks; a pick taken out by hand replaces the radio's tail
/// too, and what the user queued stays where it is.
#[test]
fn the_radio_tail_follows_skips_and_removals() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(l.tracks[3]) });
    wait_until("the seed plays", || !s.asked.lock().unwrap().is_empty());
    let settled = |st: &ViewState| st.queue.radio.as_ref().is_some_and(|r| !r.extending) && st.queue.next.len() == 3;
    wait_for(&s.rt, "three ahead", settled);
    let entries = |st: &ViewState| st.queue.next.iter().map(|e| e.entry).collect::<Vec<u64>>();
    let before = entries(&s.rt.state());

    // One early skip: the next one plays, the two after it are picked again.
    s.rt.send(Command::Next);
    wait_for(&s.rt, "the tail picked again", |st| {
        st.queue.current_entry == Some(before[0]) && settled(st) && !entries(st).iter().any(|e| before[1..].contains(e))
    });

    // A second skip running STILL plays the visible #1 track in «Далее» so
    // pressing Next never deletes what is visibly next, while replacing the
    // remaining tail behind it.
    let before = entries(&s.rt.state());
    s.rt.send(Command::Next);
    wait_for(&s.rt, "plays visible next and replaces tail behind it", |st| {
        st.queue.current_entry == Some(before[0]) && settled(st) && !entries(st).iter().any(|e| before[1..].contains(e))
    });

    // Pressing Previous and then Next preserves the visited track and queue
    // order (Previous never counts as a skip and never wipes «Далее»).
    let visited_entry = s.rt.state().queue.current_entry.unwrap();
    let prev_entry = s.rt.state().queue.prev.last().unwrap().entry;
    s.rt.send(Command::Previous);
    wait_for(&s.rt, "stepped back to previous", |st| {
        st.queue.current_entry == Some(prev_entry) && st.queue.next.first().map(|e| e.entry) == Some(visited_entry)
    });
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(s.rt.state().queue.next.first().map(|e| e.entry), Some(visited_entry), "Previous must not delete visited track from Далее");
    s.rt.send(Command::Next);
    wait_for(&s.rt, "stepped forward back to visited entry", |st| {
        st.queue.current_entry == Some(visited_entry)
    });

    // The user's own track behind the radio's; one of the radio's taken
    // out: the radio's others go, the user's stays.
    let queued: Vec<TrackId> = queued(&s.rt.state());
    let own = *l.tracks.iter().find(|t| !queued.contains(t)).unwrap();
    s.rt.send(Command::Enqueue(vec![own]));
    wait_for(&s.rt, "the user's track", |st| st.queue.next.iter().any(|e| e.track.id == own));
    let radios: Vec<u64> = s.rt.state().queue.next.iter().filter(|e| e.track.id != own).map(|e| e.entry).collect();
    s.rt.send(Command::RemoveFromQueue(radios[0]));
    wait_for(&s.rt, "the radio's tail replaced", |st| {
        st.queue.radio.as_ref().is_some_and(|r| !r.extending)
            && st.queue.next.len() == 3
            && st.queue.next[0].track.id == own
            && !entries(st).iter().any(|e| radios.contains(e))
    });
}

fn daylist_picks(lib: &Library) -> serde_json::Value {
    let (_, json) = lib.cache_get("recs.daylist").unwrap().expect("the daylist is kept");
    serde_json::from_str::<serde_json::Value>(&json).unwrap()["picks"].clone()
}

#[test]
fn the_home_gets_a_daylist_and_tiles_that_play() {
    let l = library(3, 6, 5, &[]);
    let s = start(
        &l.lib,
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::Ru, ..Prefs::default() },
        None,
    );
    wait_for(&s.rt, "the daylist and the tiles", |st| st.home.daylist.is_some() && !st.home.tiles.is_empty());
    let st = s.rt.state().home.clone();
    let daylist = st.daylist.clone().unwrap();
    assert_eq!(daylist.id, MixId::Daylist);
    assert_eq!(daylist.title.split(' ').count(), 3, "«Тягучий вечер четверга»: {}", daylist.title);
    assert!(daylist.subtitle.ends_with(" трек") || daylist.subtitle.ends_with(" трека") || daylist.subtitle.ends_with(" треков"), "{}", daylist.subtitle);
    assert!(!daylist.subtitle.contains(" · "), "the number of songs alone: {}", daylist.subtitle);
    assert!(!daylist.covers.is_empty());
    // Up to eight kinds of the day, each once, each with its kicker, its
    // length and covers; «На повторе», the lottery and the languages are
    // not among them (they are mixes of the home).
    let tiles: Vec<MixId> = st.tiles.iter().map(|t| t.id).collect();
    assert!((1..=8).contains(&tiles.len()), "{tiles:?}");
    assert!(
        tiles.iter().all(|t| !matches!(t, MixId::Tile(TileKind::OnRepeat | TileKind::Lottery | TileKind::Language))),
        "{tiles:?}"
    );
    assert_eq!(tiles.iter().collect::<std::collections::HashSet<_>>().len(), tiles.len());
    assert!(
        st.tiles.iter().all(|t| !t.kicker.is_empty() && (t.subtitle.ends_with(" мин") || t.subtitle.ends_with(" ч")) && !t.covers.is_empty()),
        "{:?}",
        st.tiles.iter().map(|t| (&t.kicker, &t.subtitle)).collect::<Vec<_>>()
    );
    assert!(daylist.kicker.starts_with("НА "), "{}", daylist.kicker);
    // The board is kept for the day: a restart shows the same tiles.
    drop(s);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the tiles again", |st| !st.home.tiles.is_empty());
    assert_eq!(s.rt.state().home.tiles.iter().map(|t| t.id).collect::<Vec<_>>(), tiles);

    // A tile plays as it is.
    let first = st.tiles[0].clone();
    s.rt.send(Command::PlayMix { id: first.id });
    wait_until("the tile plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "its queue", |st| !st.queue.next.is_empty());
    assert!(s.rt.state().queue.radio.is_none(), "a tile is not endless");
    assert_eq!(s.rt.state().player.context_header(nikgob_view::Locale::Ru).0, format!("Играет из микса «{}»", first.title));
    assert_eq!(current_start(&l.lib, &s.rt).context, EventContext::HomeSection);

    // The daylist plays the picks shown, then goes on as a radio.
    s.rt.send(Command::PlayMix { id: MixId::Daylist });
    wait_for(&s.rt, "the daylist", |st| {
        st.queue
            .radio
            .as_ref()
            .is_some_and(|r| r.title.title_in(nikgob_view::Locale::Ru) == daylist.title)
            && st.queue.next.len() == 29
    });
    assert_eq!(current_start(&l.lib, &s.rt).context, EventContext::HomeSection);
    for _ in 0..27 {
        end_current(&s);
    }
    wait_for(&s.rt, "the daylist to extend", |st| st.queue.next.len() == 3 && st.queue.prev.len() == 27);
    let upcoming: Vec<TrackId> = s.rt.state().queue.next.iter().map(|e| e.track.id).collect();
    let played: Vec<TrackId> = s.rt.state().queue.prev.iter().map(|e| e.track.id).collect();
    assert!(upcoming.iter().all(|t| !played.contains(t)), "nothing served twice");

    // «Обновить» picks another selection.
    let before = daylist_picks(&l.lib);
    s.rt.send(Command::RefreshMix { id: MixId::Daylist });
    wait_until("another daylist", || daylist_picks(&l.lib) != before);
}

/// Ten liked songs by «Stream Band» that only stream (no file), played as
/// much as the rest, in the sound of the first style.
fn add_streams(l: &Lib) -> Vec<TrackId> {
    let lib = &l.lib;
    let a = lib.upsert_artist(&Artist::new("Stream Band")).unwrap();
    let credit = ArtistCredit::single("Stream Band", Some(a.id));
    let now = now_ms();
    let mut rng = Lcg(11);
    (0..10)
        .map(|n| {
            let t = lib.upsert_track(&Track::new(format!("Stream song {n}").as_str(), credit.clone())).unwrap();
            let s = Source::new(t.id, SourceKind::Youtube, format!("yt-{n}"), Codec::Opus);
            lib.add_source(&s).unwrap();
            lib.like(t.id).unwrap();
            let v: Vec<f32> = (0..nikgob_recs::DIM).map(|i| ((i * 3) % 11) as f32 * 0.8 + rng.f32() * 0.3).collect();
            lib.put_analysis(&Analysis {
                track_id: t.id,
                bliss_vector: v,
                analyzed_with: nikgob_recs::ANALYZED_WITH.to_owned(),
                source: AnalysisSource::Youtube,
            })
            .unwrap();
            for k in 0..3i64 {
                let ts = now - (2 + k * 5) * DAY;
                for kind in [EventType::Start, EventType::Complete] {
                    let e = Event::new(t.id, kind, ts + i64::from(kind == EventType::Complete) * 200_000, lib.device_id());
                    lib.record_event_raw(&e).unwrap();
                }
            }
            t.id
        })
        .collect()
}

/// The ids of what plays now and next.
fn queued(st: &ViewState) -> Vec<TrackId> {
    st.queue.current.iter().chain(st.queue.next.iter().map(|e| &e.track)).map(|t| t.id).collect()
}

#[test]
fn downloaded_only_keeps_every_mix_to_files_at_once() {
    let l = library(3, 6, 5, &[]);
    let streams = add_streams(&l);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home's mixes", home_ready);
    let streamed = |ids: &[TrackId]| ids.iter().filter(|t| streams.contains(t)).count();
    // A favourite of the day's mix streams, for now.
    assert!(streamed(&hero_mix(&s.rt.state())) > 0, "the fixture's streams are favourites too");

    let prefs = Prefs { mixes_downloaded_only: true, ..s.rt.state().prefs.clone() };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    wait_for(&s.rt, "the home built again", |st| home_ready(st) && streamed(&hero_mix(st)) == 0 && st.home.mix.len() == 30);
    let st = s.rt.state().home.clone();
    assert!(st.mix.iter().all(|t| t.has_local));
    assert!(!st.tiles.iter().any(|t| t.id == MixId::Tile(TileKind::NotDownloaded)));
    // Nothing else on the home plays without a file either.
    assert!(st.discover.is_empty() && st.new_releases.is_empty());
    assert!(st.continue_listening.iter().all(|c| matches!(c, nikgob_view::ContinueCard::Release(r) if r.local_tracks > 0)));
    assert!(st.long_unplayed.iter().chain(&st.recently_added).all(|r| r.local_tracks > 0));

    // Moods, style mixes, an artist's radio, the daylist and the lottery.
    let mixes = [
        MixId::Mood(Mood::Calm),
        MixId::Style(0),
        MixId::Artist(l.artists[0]),
        MixId::Daylist,
        MixId::Tile(TileKind::Lottery),
    ];
    for id in mixes {
        let before = queued(&s.rt.state());
        s.rt.send(Command::PlayMix { id });
        wait_for(&s.rt, &format!("{id:?} plays"), |st| queued(st).len() >= 4 && queued(st) != before);
        let q = queued(&s.rt.state());
        assert_eq!(streamed(&q), 0, "{id:?} plays a stream");
    }
    // The radio of a streamed song: the song (it cannot play here without
    // a service), then only files.
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(streams[0]) });
    let radio = |st: &ViewState| st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Seed("Stream song 0".into()));
    // The song cannot play: the radio's three picks wait.
    wait_for(&s.rt, "the stream's radio", |st| radio(st) && queued(st).len() >= 3);
    let q: Vec<TrackId> = queued(&s.rt.state()).into_iter().filter(|t| *t != streams[0]).collect();
    assert_eq!(streamed(&q), 0);
}

#[test]
fn the_lottery_draws_again_at_every_click_and_shows_nothing() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home's mixes", home_ready);
    let mut draws: Vec<Vec<TrackId>> = Vec::new();
    for _ in 0..4 {
        s.rt.send(Command::PlayMix { id: MixId::Tile(TileKind::Lottery) });
        let before = draws.last().cloned();
        wait_for(&s.rt, "a draw", |st| queued(st).len() == 30 && Some(queued(st)) != before);
        assert!(s.rt.state().queue.radio.is_none(), "the lottery is not endless");
        draws.push(queued(&s.rt.state()));
    }
    let firsts: std::collections::HashSet<TrackId> = draws.iter().map(|d| d[0]).collect();
    assert!(firsts.len() >= 3, "the first song is known before: {firsts:?}");
}

#[test]
fn a_dislike_leaves_the_home_and_its_undo_brings_it_back() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the hero", |s| s.home.mix.len() == 30);
    let t = hero_mix(&s.rt.state())[4];
    s.rt.send(Command::RecFeedback {
        target: RecTarget::Track(t),
        dislike: true,
    });
    wait_for(&s.rt, "the track to leave", |st| !hero_mix(st).contains(&t) && !st.home.mix.is_empty());
    let st = s.rt.state();
    let undo_label = nikgob_core::i18n::common_in(st.prefs.resolved_locale()).undo;
    let undo = st
        .toasts
        .iter()
        .find_map(|toast| toast.action.clone().filter(|(label, _)| label == undo_label))
        .expect("an undo toast");
    drop(st);
    assert_eq!(
        undo.1,
        Command::RecFeedback {
            target: RecTarget::Track(t),
            dislike: false
        }
    );
    assert!(l.lib.is_rec_disliked("track", &t.to_string()).unwrap());
    s.rt.send(undo.1);
    wait_for(&s.rt, "the track back", |st| hero_mix(st).contains(&t));
    assert!(!l.lib.is_rec_disliked("track", &t.to_string()).unwrap());
}

/// Songs the fake services know, as library tracks: seeds of a discovery.
const KNOWN: &[(&str, &[&str])] = &[
    ("Кино", &["Группа крови", "Война", "Спокойная ночь", "Закрой за мной дверь, я ухожу"]),
    ("Daft Punk", &["One More Time", "Aerodynamic", "Digital Love"]),
];

fn fakes() -> (Arc<FakeService>, Arc<FakeService>) {
    let yt = Arc::new(FakeService::youtube().logged_out());
    let dz = Arc::new(FakeService::deezer().with_new_release("daft", "voyager2", "Voyager 2", 10));
    (yt, dz)
}

const DISCOVERY_CALLS: &[&str] = &["related", "radio", "similar_artists", "artist_top", "artist_radio", "search_kind", "artist"];

fn discovery_calls(f: &FakeService) -> usize {
    DISCOVERY_CALLS.iter().map(|c| f.calls(c)).sum()
}

#[test]
fn discovery_finds_new_songs_within_its_budget_and_keeps_them() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    // The graph's pass asks the same services for itself (tests/graph.rs).
    let prefs = || Prefs { graph_services: false, graph_open_data: false, ..Prefs::default() };
    let s = start(&l.lib, vec![yt.clone(), dz.clone()], prefs(), None);
    wait_for(&s.rt, "discoveries", |st| !st.home.discover.is_empty() && !st.home.new_releases.is_empty());
    let st = s.rt.state();
    let artists: Vec<&str> = st.home.discover.iter().map(|r| r.artist.as_str()).collect();
    assert!(
        artists.iter().any(|a| ["Аквариум", "Наутилус Помпилиус", "Justice"].contains(a)),
        "{artists:?}"
    );
    for r in &st.home.discover {
        for (_, titles) in KNOWN {
            assert!(!titles.contains(&r.title.as_str()), "a library song came back: {}", r.title);
        }
    }
    assert!(st.home.new_releases.iter().any(|a| a.title == "Voyager 2"), "{:?}", st.home.new_releases);
    let used = discovery_calls(&yt) + discovery_calls(&dz);
    assert!(used <= 100, "{used}: {:?} {:?}", yt.all_calls(), dz.all_calls());
    let shown = st.home.discover.len();
    drop(st);

    // «Слушать всё»: the discoveries play as a radio.
    s.rt.send(Command::PlayMix { id: MixId::Discover });
    wait_for(&s.rt, "the discoveries' radio", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Discover) && st.player.current.is_some()
    });

    // A dislike of a discovery takes it off the home at once.
    let first = s.rt.state().home.discover[0].remote.clone();
    s.rt.send(Command::RecFeedback {
        target: RecTarget::StreamTrack(first.clone()),
        dislike: true,
    });
    wait_for(&s.rt, "the discovery to leave", |st| st.home.discover.iter().all(|r| r.remote != first));
    s.rt.send(Command::RecFeedback {
        target: RecTarget::StreamTrack(first.clone()),
        dislike: false,
    });
    wait_for(&s.rt, "the discovery back", |st| st.home.discover.iter().any(|r| r.remote == first));
    drop(s);

    // Kept for the day: a restart shows them without asking again.
    yt.reset_calls();
    dz.reset_calls();
    let s = start(&l.lib, vec![yt.clone(), dz.clone()], prefs(), None);
    wait_for(&s.rt, "the kept discoveries", |st| st.home.discover.len() == shown);
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(discovery_calls(&yt) + discovery_calls(&dz), 0, "{:?} {:?}", yt.all_calls(), dz.all_calls());
}

#[test]
fn downloaded_only_hides_new_music_on_the_home_and_plays_none() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    let s = start(&l.lib, vec![yt.clone(), dz.clone()], Prefs::default(), None);
    wait_for(&s.rt, "discoveries", |st| !st.home.discover.is_empty() && !st.home.new_releases.is_empty());
    let prefs = Prefs { mixes_downloaded_only: true, ..s.rt.state().prefs.clone() };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    wait_for(&s.rt, "the new rows gone", |st| st.home.discover.is_empty() && st.home.new_releases.is_empty());
    // «Слушать всё» of the discoveries plays nothing new.
    s.rt.send(Command::PlayMix { id: MixId::Discover });
    std::thread::sleep(Duration::from_millis(300));
    let st = s.rt.state();
    assert!(st.queue.radio.is_none() && st.player.current.is_none(), "{:?}", st.queue.radio);
    let expected = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).downloaded_only_no_new;
    assert!(st.toasts.iter().any(|t| t.text == expected), "{:?}", st.toasts);
    drop(st);
    // Off again: they are back at once.
    let prefs = Prefs { mixes_downloaded_only: false, ..s.rt.state().prefs.clone() };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    wait_for(&s.rt, "the new rows back", |st| !st.home.discover.is_empty());
}

#[test]
fn discovery_waits_out_a_rate_limit() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    yt.rate_limit_next_paused("radio", 1, Duration::from_millis(2500));
    // The graph's pass asks Deezer in a lane of its own meanwhile (tests/graph.rs).
    let prefs = Prefs { graph_services: false, graph_open_data: false, ..Prefs::default() };
    let s = start(&l.lib, vec![yt.clone(), dz.clone()], prefs, None);
    wait_until("the limited radio call", || yt.calls("radio") >= 1);
    let pause_until = yt.paused_until();
    let at = (yt.total_calls(), dz.total_calls());
    if let Some(until) = pause_until {
        let left = until.duration_since(SystemTime::now()).unwrap_or_default();
        let safe = left.saturating_sub(Duration::from_millis(500));
        if !safe.is_zero() {
            std::thread::sleep(safe.min(Duration::from_millis(1000)));
            if until.duration_since(SystemTime::now()).unwrap_or_default() > Duration::from_millis(150) {
                assert_eq!((yt.total_calls(), dz.total_calls()), at, "nothing while paused");
            }
        }
    }
    wait_for(&s.rt, "discoveries after the pause", |st| !st.home.discover.is_empty());
    assert!(yt.calls("radio") >= 2, "the same request again: {:?}", yt.all_calls());
}

// ---- The services' own suggestions ----------------

/// Suggestions read at once, the discovery quick.
fn suggest_schedule() -> StreamSchedule {
    StreamSchedule {
        suggest_first: Duration::ZERO,
        ..schedule()
    }
}

fn line(st: &ViewState, service: Service) -> Option<String> {
    st.account(service).and_then(|a| a.suggestions.clone())
}

fn read(st: &ViewState, service: Service) -> bool {
    line(st, service).is_some_and(|l| l.starts_with("Подсказки: ") && l.contains("обновлено"))
}

#[test]
fn suggestions_are_read_within_their_budget_kept_and_change_the_recommendations() {
    let l = library(0, 0, 0, KNOWN);
    let yt = Arc::new(FakeService::youtube());
    let sp = Arc::new(FakeService::spotify());
    let dz = Arc::new(FakeService::deezer());
    let streams: Vec<Arc<dyn StreamService>> = vec![yt.clone(), sp.clone(), dz.clone()];
    let s = start_with(&l.lib, streams.clone(), Prefs::default(), None, suggest_schedule());
    wait_for(&s.rt, "both services' suggestions", |st| read(st, Service::Youtube) && read(st, Service::Spotify));
    let st = s.rt.state();
    let yt_line = line(&st, Service::Youtube).unwrap();
    assert!(yt_line.starts_with("Подсказки: 7 треков, 2 исполнителя · обновлено в "), "{yt_line}");
    assert!(line(&st, Service::Spotify).unwrap().contains("4 исполнителя"), "{:?}", line(&st, Service::Spotify));
    assert_eq!(st.account(Service::Spotify).unwrap().suggestions_note, None);
    assert_eq!(line(&st, Service::Deezer), None, "Deezer has none");
    drop(st);
    assert_eq!(yt.calls("suggestions"), 2, "{:?}", yt.all_calls());
    assert_eq!(sp.calls("suggestions"), 5, "{:?}", sp.all_calls());
    assert!(l.lib.cache_get("suggest.youtube").unwrap().is_some());
    assert!(l.lib.cache_get("suggest.spotify").unwrap().is_some());

    // The songs only the services suggest (Sigur Rós on YouTube Music,
    // 椎名林檎 on Spotify: the library's seeds never lead to them) become
    // discoveries once the recommendations are built again.
    wait_for(&s.rt, "the suggested songs among the discoveries", |st| {
        let titles: Vec<&str> = st.home.discover.iter().map(|r| r.title.as_str()).collect();
        titles.contains(&"Svefn-g-englar") && titles.contains(&"丸の内サディスティック")
    });
    drop(s);

    // The snapshot matches the kept suggestions against the library.
    let preview_dir = tempfile::tempdir().unwrap();
    let preview = nikgob_runtime::preview_home(&l.lib, preview_dir.path()).unwrap();
    assert!(preview.suggested_library >= 4, "{}", preview.suggested_library);
    assert!(preview.suggested_new >= 3, "{}", preview.suggested_new);

    // Kept for six hours: a restart asks nothing.
    yt.reset_calls();
    sp.reset_calls();
    let s = start_with(&l.lib, streams, Prefs::default(), None, suggest_schedule());
    wait_for(&s.rt, "the kept suggestions", |st| read(st, Service::Youtube) && read(st, Service::Spotify));
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(yt.calls("suggestions") + sp.calls("suggestions"), 0, "{:?} {:?}", yt.all_calls(), sp.all_calls());
}

#[test]
fn signed_out_or_switched_off_services_are_asked_for_no_suggestions() {
    let l = library(0, 0, 0, KNOWN);
    let yt = Arc::new(FakeService::youtube().logged_out());
    let sp = Arc::new(FakeService::spotify());
    let prefs = Prefs {
        spotify_enabled: false,
        deezer_enabled: false,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone(), sp.clone()], prefs, None, suggest_schedule());
    wait_for(&s.rt, "the quiet line of a signed-out YouTube Music", |st| {
        line(st, Service::Youtube).as_deref() == Some("Подсказки — после входа в аккаунт")
    });
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(yt.calls("suggestions") + sp.calls("suggestions"), 0, "{:?} {:?}", yt.all_calls(), sp.all_calls());
    assert_eq!(line(&s.rt.state(), Service::Spotify), None, "switched off");
}

#[test]
fn a_rate_limited_feed_is_asked_again_after_the_pause() {
    let l = library(0, 0, 0, KNOWN);
    let yt = Arc::new(FakeService::youtube());
    yt.rate_limit_next_paused("suggestions", 1, Duration::from_millis(2500));
    let prefs = Prefs {
        spotify_enabled: false,
        deezer_enabled: false,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone()], prefs, None, suggest_schedule());
    wait_until("the limited call", || yt.calls("suggestions") >= 1);
    let pause_until = yt.paused_until();
    let at = yt.calls("suggestions");
    if let Some(until) = pause_until {
        let left = until.duration_since(SystemTime::now()).unwrap_or_default();
        let safe = left.saturating_sub(Duration::from_millis(500));
        if !safe.is_zero() {
            std::thread::sleep(safe.min(Duration::from_millis(1000)));
            if until.duration_since(SystemTime::now()).unwrap_or_default() > Duration::from_millis(150) {
                assert_eq!(yt.calls("suggestions"), at, "nothing while paused");
            }
        }
    }
    wait_for(&s.rt, "the suggestions after the pause", |st| read(st, Service::Youtube));
    assert_eq!(yt.calls("suggestions"), 3, "the same feed again, then the other: {:?}", yt.all_calls());
}

#[test]
fn an_old_spotify_sign_in_asks_quietly_for_a_new_one() {
    let l = library(0, 0, 0, KNOWN);
    let sp = Arc::new(FakeService::spotify().without_top_scope());
    let prefs = Prefs {
        youtube_enabled: false,
        deezer_enabled: false,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![sp.clone()], prefs, None, suggest_schedule());
    wait_for(&s.rt, "the reconnect note", |st| {
        st.account(Service::Spotify).is_some_and(|a| a.suggestions_note.is_some())
    });
    let st = s.rt.state();
    let a = st.account(Service::Spotify).unwrap();
    assert_eq!(a.suggestions_note.as_deref(), Some("Переподключи Spotify, чтобы брать твой топ"));
    assert!(a.suggestions.as_deref().unwrap().starts_with("Подсказки: 3 трека"), "{:?}", a.suggestions);
    assert!(
        !st.toasts.iter().any(|t| t.kind == nikgob_view::ToastKind::Error || t.text.contains("топ")),
        "no error toast: {:?}",
        st.toasts
    );
}

#[test]
fn nothing_goes_to_the_network_without_a_usable_service() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    let prefs = Prefs {
        youtube_enabled: false,
        deezer_enabled: false,
        ..Prefs::default()
    };
    let sp = Arc::new(FakeService::spotify().logged_out());
    let s = start(&l.lib, vec![yt.clone(), dz.clone(), sp.clone()], prefs, None);
    wait_for(&s.rt, "the hero", |st| st.home.hero.is_some());
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(l.tracks[0]) });
    wait_for(&s.rt, "the radio", |st| st.queue.next.len() >= 3);
    s.rt.send(Command::PlayMix { id: MixId::Discover });
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(yt.total_calls() + dz.total_calls() + sp.total_calls(), 0);
    assert!(s.rt.state().home.discover.is_empty());
}

/// Every mix of «Миксы для тебя» names its artists, no two are called
/// alike, and a library of Russian and Japanese songs gets the Russian
/// ones' mix and the Japanese ones in a mix.
#[test]
fn every_lane_names_its_artists() {
    let ru = ["снова страшно", "пустой вокзал", "красный флаг", "апельсин", "дом"];
    let ja = ["よるのうた", "あいのうた", "ひかりのなか", "さくらのみち", "なつのおわり"];
    let mut named: Vec<(String, Vec<String>)> = Vec::new();
    for a in ["Серега Пират", "mzlff", "nyan.mp3", "MORGENSHTERN"] {
        named.push((a.to_owned(), ru.iter().map(|t| format!("{t} {a}")).collect()));
    }
    for a in ["Eve", "ammo", "大原ゆい子", "リコ", "Ado", "Yorushika", "sakanaction", "ヒトリエ", "9Lana"] {
        named.push((a.to_owned(), ja.iter().map(|t| format!("{t}・{a}")).collect()));
    }
    let named_ref: Vec<(&str, Vec<&str>)> = named.iter().map(|(a, t)| (a.as_str(), t.iter().map(String::as_str).collect())).collect();
    let named_ref: Vec<(&str, &[&str])> = named_ref.iter().map(|(a, t)| (*a, t.as_slice())).collect();
    let l = library(2, 4, 5, &named_ref);
    let preview_dir = tempfile::tempdir().unwrap();
    let preview = nikgob_runtime::preview_home(&l.lib, preview_dir.path()).unwrap();
    let lanes = &preview.home.lanes;
    let titles: Vec<&str> = lanes.iter().map(|c| c.title.as_str()).collect();
    // The Russian songs: their own mix by its name, or (the moments are
    // drawn by lot) a mix of their artists alone.
    let ru_only = |c: &nikgob_view::LaneCard| !c.artists.is_empty() && c.artists.iter().all(|a| ["Серега Пират", "mzlff", "nyan.mp3", "MORGENSHTERN"].contains(&a.as_str()));
    assert!(titles.iter().any(|t| t.contains("Русские")) || lanes.iter().any(ru_only), "{titles:?}");
    // The Japanese songs: their own mix or the cross ones.
    let ja = |c: &nikgob_view::LaneCard| c.artists.iter().any(|a| ["Eve", "Ado", "Yorushika", "ヒトリエ"].contains(&a.as_str()));
    assert!(lanes.iter().any(|c| c.key != nikgob_view::MixKey::OnRepeat && ja(c)), "{titles:?}");
    let unique: std::collections::HashSet<&str> = titles.iter().copied().collect();
    assert_eq!(unique.len(), titles.len(), "{titles:?}");
    for c in lanes {
        assert!(!c.artists.is_empty(), "«{}» names no artist", c.title);
    }
}

/// The day's mixes stand in «Миксы для тебя»: one «Микс дня», the genre
/// mixes and the named ones, no two cards of one name, none numbered, no
/// song in two of the named ones nor in two genre mixes, and another build
/// of the same day shows the same ones (they are kept for the day in the
/// library's cache). The whole row is ten cards at most beside «На
/// повторе», no two of one name, and the liked songs' mix is not there.
#[test]
fn the_mixes_of_the_day_stay_for_the_day() {
    let l = library(3, 6, 12, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs = Prefs { language: nikgob_view::LangPref::Ru, ..Prefs::default() };
    let daily = |h: &nikgob_view::HomeView| -> Vec<(nikgob_view::MixKey, String, Vec<TrackId>)> {
        h.lanes.iter().filter(|c| c.key.is_daily()).map(|c| (c.key, c.title.clone(), c.tracks.iter().map(|t| t.id).collect())).collect()
    };
    let first = daily(&nikgob_runtime::preview_home_with(&l.lib, dir.path(), &prefs).unwrap().home);
    assert!(!first.is_empty(), "a library with a history has its mixes of the day");
    assert_eq!(first.iter().filter(|m| m.1.starts_with("Микс дня")).count(), 1, "one mix of the day");
    assert_eq!((first[0].0, first[0].1.as_str()), (nikgob_view::MixKey::Daily(0), "Микс дня"));
    let (mut seen, mut seen_genre) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    let mut names = std::collections::HashSet::new();
    for (key, title, tracks) in &first {
        assert!(!title.trim().is_empty() && names.insert(title.clone()), "{key:?}: «{title}»");
        assert!(tracks.len() >= 12, "«{title}»: {}", tracks.len());
        if *key == nikgob_view::MixKey::Daily(0) {
            continue;
        }
        assert!(!title.starts_with("Микс дня"), "{key:?}: «{title}» is numbered");
        let seen = if matches!(key, nikgob_view::MixKey::Genre(_)) { &mut seen_genre } else { &mut seen };
        for t in tracks {
            assert!(seen.insert(*t), "«{title}»: a song of another mix of its sort");
        }
    }
    let home = nikgob_runtime::preview_home_with(&l.lib, dir.path(), &prefs).unwrap().home;
    assert_eq!(daily(&home), first);
    let row: Vec<&nikgob_view::LaneCard> = home.lanes.iter().filter(|c| c.key != nikgob_view::MixKey::OnRepeat).collect();
    assert!(row.len() <= 10, "{}", row.len());
    let titles: std::collections::HashSet<String> = row.iter().map(|c| c.title.trim().to_lowercase()).collect();
    assert_eq!(titles.len(), row.len(), "no two cards of one name");
    assert!(row.iter().all(|c| c.key != nikgob_view::MixKey::Liked && c.title != "Микс любимых"));
}

/// Autoplay after an album played from its page as streams (tracks the
/// library does not hold): the service's radio of its last track brings the
/// album's other tracks first, and none of them joins the queue as new
/// music, since they just played.
#[test]
fn autoplay_brings_back_nothing_the_queue_played_as_new_music() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    let prefs = Prefs { graph_services: false, graph_open_data: false, ..Prefs::default() };
    let album = tokio::runtime::Runtime::new().unwrap().block_on(yt.album("yt-alb-firstlove")).unwrap();
    let ids = l.lib.upsert_stream_tracks(&album.tracks).unwrap();
    assert!(ids.len() >= 3);
    let s = start(&l.lib, vec![yt.clone(), dz.clone()], prefs, None);
    wait_for(&s.rt, "the hero", |st| st.home.hero.is_some());
    s.rt.send(Command::PlayTracks { tracks: ids.clone(), start: 0, context: "Альбом".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    for _ in 1..ids.len() {
        end_current(&s);
    }
    wait_for(&s.rt, "autoplay", |st| st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && !st.queue.next.is_empty());
    // YouTube Music is asked nothing in the background while it plays: the
    // service's radio is asked once it pauses.
    s.rt.send(Command::Pause);
    wait_until("the service's radio", || yt.calls("radio") > 0);
    std::thread::sleep(Duration::from_millis(500));
    let st = s.rt.state();
    assert!(st.queue.next.iter().all(|e| !ids.contains(&e.track.id)), "{:?}", st.queue.next.iter().map(|e| &e.track.title).collect::<Vec<_>>());
}

/// New music the service's radio brings after the queue was picked joins
/// the three ahead in the place of the radio's own picks: never more than
/// three.
#[test]
fn new_music_keeps_the_radio_to_three_ahead() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    let prefs = Prefs {
        graph_services: false,
        graph_open_data: false,
        radio_new_share: nikgob_view::RadioNewShare::None,
        // Its album going on first is another rule.
        autoplay_continue_world: false,
        ..Prefs::default()
    };
    let album = tokio::runtime::Runtime::new().unwrap().block_on(yt.album("yt-alb-firstlove")).unwrap();
    // One song of the album: the rest of it is new music.
    let ids = l.lib.upsert_stream_tracks(&album.tracks[..1]).unwrap();
    let s = start(&l.lib, vec![yt.clone(), dz.clone()], prefs, None);
    wait_for(&s.rt, "the hero", |st| st.home.hero.is_some());
    s.rt.send(Command::PlayTracks { tracks: ids.clone(), start: 0, context: "Трек".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    let entry_id = s.asked.lock().unwrap().last().unwrap().id;
    s.rt.playback_sender().send(PlaybackEvent::Started { id: entry_id }).unwrap();
    wait_for(&s.rt, "playing", |st| st.player.status == nikgob_view::Status::Playing);
    wait_for(&s.rt, "autoplay of the library", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && st.queue.next.len() == 3
    });
    // New music on: the service's radio answers after the three were
    // picked, its share owed.
    // (The fake's songs have no sound: they come in as blind picks.)
    let prefs = Prefs {
        radio_new_share: nikgob_view::RadioNewShare::More,
        radio_explore: nikgob_view::RadioExplore::Often,
        ..s.rt.state().prefs.clone()
    };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    let (mut most, mut joined) = (0, None);
    let t = Instant::now();
    while joined.is_none_or(|at: Instant| at.elapsed() < Duration::from_secs(1)) {
        assert!(t.elapsed() < Duration::from_secs(60), "no new music joined the queue");
        let st = s.rt.state();
        most = most.max(st.queue.next.len());
        if joined.is_none() && st.queue.next.iter().any(|e| !ids.contains(&e.track.id) && !e.track.has_local) {
            joined = Some(Instant::now());
        }
        drop(st);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(most <= 3, "{most} ahead");
}

/// A lone stream the library does not hold (played from its album's page),
/// started before the first build of the recommendations: autoplay still
/// knows it by its artist and keeps to that artist's sound, not to the
/// library's favourites of every sound.
#[test]
fn autoplay_of_a_lone_stream_before_the_first_build_keeps_to_its_artist() {
    let l = library(3, 6, 5, &[]);
    let yt = Arc::new(FakeService::youtube().logged_out());
    let mut t = tokio::runtime::Runtime::new().unwrap().block_on(yt.album("yt-alb-firstlove")).unwrap().tracks.remove(0);
    let style = 1;
    t.artists = vec![nikgob_core::streaming::ArtistRef::new(None, format!("Artist {style}-0"))];
    let seed = l.lib.upsert_stream_tracks(&[t]).unwrap()[0];
    let prefs = Prefs {
        radio_new_share: nikgob_view::RadioNewShare::None,
        // Its album going on first is another rule.
        autoplay_continue_world: false,
        graph_services: false,
        graph_open_data: false,
        ..Prefs::default()
    };
    let s = start(&l.lib, vec![yt.clone()], prefs, None);
    s.rt.send(Command::PlayTracks { tracks: vec![seed], start: 0, context: "Трек".into() });
    // Its first ten picks, three at a time as they play.
    let deadline = Instant::now();
    let mut seen: Vec<String> = Vec::new();
    while seen.len() < 10 {
        assert!(deadline.elapsed() < Duration::from_secs(120), "timed out collecting autoplay picks: {seen:?}");
        wait_for(&s.rt, "autoplay", |st| st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && st.queue.next.len() >= 3);
        for e in s.rt.state().queue.next.iter() {
            if !seen.contains(&e.track.title) {
                seen.push(e.track.title.clone());
            }
        }
        end_current(&s);
    }
    // Titles are `Artist {style}-{a} song {n}` (the stream's album may lend
    // the artist its own name).
    let of_style = seen.iter().take(10).filter(|t| t.starts_with(&format!("Artist {style}-"))).count();
    assert!(of_style >= 8, "{seen:?}");
}

/// The wave is settled: three ahead, no picks on their way.
fn wave_settled(st: &ViewState) -> bool {
    st.queue.radio.as_ref().is_some_and(|r| !r.extending && r.wave.is_some()) && st.queue.next.len() == 3
}

/// Ends the playing item where the sleep timer stops: it waits paused and
/// nothing else starts.
fn ends_with_the_timer(s: &Started) {
    let (id, n) = {
        let asked = s.asked.lock().unwrap();
        (asked.last().unwrap().id, asked.len())
    };
    s.rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
    s.rt.playback_sender().send(PlaybackEvent::Ended { id }).unwrap();
    wait_for(&s.rt, "the timer to end", |st| st.player.sleep.is_none());
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(s.asked.lock().unwrap().len(), n, "nothing after the boundary started");
    assert_eq!(s.rt.state().player.status, nikgob_view::Status::Paused);
}

/// «До конца очереди» in «Моя волна»: «↻ Другой вайб» replaces the
/// picks the timer waited for and moves on to the new vibe's first song;
/// the boundary stays as many tracks after the one that plays (the new
/// pick at its place), never the queue's new end.
#[test]
fn a_new_vibe_keeps_the_sleep_timer_where_it_was() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayWave { preset: None });
    wait_until("the wave plays", || !s.asked.lock().unwrap().is_empty());
    wait_for(&s.rt, "three ahead", wave_settled);
    // The third ahead is the end.
    s.rt.send(Command::SleepTimer(nikgob_view::SleepChoice::ContextEnd));
    wait_for(&s.rt, "the timer", |st| st.player.sleep.is_some());
    // One on: two to the end, the buffer topped up behind them.
    end_current(&s);
    wait_for(&s.rt, "topped up", wave_settled);
    let entries = |st: &ViewState| st.queue.next.iter().map(|e| e.entry).collect::<Vec<u64>>();
    let st = s.rt.state();
    let (current, before) = (st.queue.current_entry, entries(&st));
    drop(st);
    s.rt.send(Command::OtherVibe);
    wait_for(&s.rt, "the new vibe playing", |st| {
        st.queue.current_entry.is_some_and(|c| Some(c) != current && !before.contains(&c))
            && wave_settled(st)
            && !entries(st).iter().any(|e| before.contains(e))
    });
    // The timer's poll (once a second) has seen the new tail.
    std::thread::sleep(Duration::from_millis(1500));
    assert!(s.rt.state().player.sleep.is_some());
    end_current(&s);
    end_current(&s);
    // The second of the new tail is the end.
    ends_with_the_timer(&s);
}

/// «До конца альбома» on an album's last track once autoplay has queued
/// its radio's picks: the album's end is the boundary, not the radio's.
#[test]
fn the_album_timer_ends_with_the_album_not_with_autoplay() {
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlayTracks { tracks: vec![l.tracks[0], l.tracks[1]], start: 0, context: "Альбом".into() });
    wait_until("the first plays", || !s.asked.lock().unwrap().is_empty());
    end_current(&s);
    wait_for(&s.rt, "autoplay", |st| st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending) && st.queue.next.len() == 3);
    s.rt.send(Command::SleepTimer(nikgob_view::SleepChoice::ContextEnd));
    // Nothing after the playing track counts.
    wait_for(&s.rt, "the timer", |st| st.player.sleep.as_ref().is_some_and(|t| t.after_current == Some(Duration::ZERO)));
    assert_eq!(s.rt.state().player.current.as_ref().map(|t| t.id), Some(l.tracks[1]));
    ends_with_the_timer(&s);
}

/// A wave started from a card of «Миксы для тебя» comes back after a
/// restart as that card's, not as the plain «Моя волна».
#[test]
fn a_card_wave_comes_back_as_its_card() {
    let l = library(3, 6, 5, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the home", home_ready);
    let card = nikgob_view::MixKey::Everything;
    let of_card = |st: &ViewState| st.queue.radio.as_ref().and_then(|r| r.wave.as_ref()).is_some_and(|w| w.preset == Some(card));
    s.rt.send(Command::PlayWave { preset: Some(card) });
    wait_for(&s.rt, "the card's wave", |st| wave_settled(st) && of_card(st));
    drop(s);
    let s = start(&l.lib, Vec::new(), Prefs::default(), Some(&prefs_path));
    wait_for(&s.rt, "the card's wave back", of_card);
}

/// The shuffle button while what autoplay added after an album plays sets
/// no rule of albums; back on the album's own track, it does.
#[test]
fn the_shuffle_button_in_autoplay_after_an_album_changes_no_rule() {
    use nikgob_view::{ListKind, ListShuffle};
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let last = l.tracks[4];
    let album = l.lib.get_track(last).unwrap().unwrap().release_id.unwrap();
    let rule = |rt: &Runtime| rt.state().prefs.list_shuffle.of(ListKind::Album);
    assert_eq!(rule(&s.rt), ListShuffle::InOrder);
    s.rt.send(Command::PlayRelease { id: album, start: Some(last), shuffle: false });
    wait_for(&s.rt, "autoplay behind the album's last track", |st| {
        st.player.current.as_ref().map(|t| t.id) == Some(last)
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && !st.queue.next.is_empty()
    });
    end_current(&s);
    wait_for(&s.rt, "autoplay's first pick", |st| st.player.current.as_ref().is_some_and(|t| t.id != last));

    s.rt.send(Command::ToggleShuffle);
    wait_for(&s.rt, "shuffle on", |st| st.player.shuffle);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(rule(&s.rt), ListShuffle::InOrder, "autoplay's pick changes no rule");
    s.rt.send(Command::ToggleShuffle);
    wait_for(&s.rt, "shuffle off", |st| !st.player.shuffle);

    s.rt.send(Command::Previous);
    wait_for(&s.rt, "the album's last track again", |st| st.player.current.as_ref().map(|t| t.id) == Some(last));
    s.rt.send(Command::ToggleShuffle);
    wait_for(&s.rt, "shuffle on again", |st| st.player.shuffle);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(rule(&s.rt), ListShuffle::InOrder, "the button never sets the rule of albums");
}

/// «Трек из поиска → Радио по треку» (the default): a song started from
/// the results plays alone and autoplay fills «Далее» from it, never the
/// other results; with autoplay off it is «Радио по треку» of it. The
/// header says «Играет из поиска», not the query.
#[test]
fn a_song_from_the_search_plays_alone_and_its_radio_goes_on() {
    use nikgob_view::SearchPick;
    let l = library(3, 6, 5, &[]);
    let s = start(&l.lib, Vec::new(), Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    let results = [l.tracks[0], l.tracks[1], l.tracks[2], l.tracks[3]];
    let picks: Vec<SearchPick> = results.iter().map(|t| SearchPick::Library(*t)).collect();
    s.rt.send(Command::PlaySearch { tracks: picks.clone(), start: 1, context: "поиска".into() });
    wait_for(&s.rt, "autoplay from the song", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == results[1])
            && st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
            && st.queue.next.len() == 3
    });
    let st = s.rt.state();
    assert!(st.queue.prev.is_empty(), "the song alone: nothing before it");
    assert_eq!(
        st.queue.radio.as_ref().unwrap().title,
        RadioTitle::Autoplay(st.player.current.as_ref().unwrap().title.clone())
    );
    assert_eq!(st.player.context_header(nikgob_view::Locale::Ru).0, "Играет из поиска");
    drop(st);

    // Autoplay off: the song's own radio.
    let prefs = Prefs { autoplay: false, ..s.rt.state().prefs.clone() };
    s.rt.send(Command::SetPrefs(Box::new(prefs)));
    wait_for(&s.rt, "autoplay off", |st| !st.prefs.autoplay);
    s.rt.send(Command::PlaySearch { tracks: picks, start: 2, context: "поиска".into() });
    wait_for(&s.rt, "the song's radio", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == results[2])
            && st.queue.radio.as_ref().is_some_and(|r| !r.autoplay && !r.extending)
            && !st.queue.next.is_empty()
    });
    assert_eq!(s.rt.state().player.context_header(nikgob_view::Locale::Ru).0, "Играет из поиска", "the radio's queue keeps the search's name");
}

#[test]
fn restoring_autoplay_and_search_radio_preserves_queue_origin() {
    use nikgob_view::SearchPick;
    let l = library(3, 6, 5, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let picks: Vec<SearchPick> = [l.tracks[0], l.tracks[1], l.tracks[2], l.tracks[3]]
        .into_iter()
        .map(SearchPick::Library)
        .collect();

    // 1. Autoplay from a search pick preserves `QueueOrigin::Search` across restart.
    let s = start_in(
        &l.lib,
        dir.path(),
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::En, ..Prefs::default() },
        Some(&prefs_path),
    );
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::PlaySearch { tracks: picks.clone(), start: 1, context: "поиска".into() });
    wait_for(&s.rt, "autoplay active from search", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.autoplay && !r.extending)
    });
    drop(s);

    let s = start_in(
        &l.lib,
        dir.path(),
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::En, ..Prefs::default() },
        Some(&prefs_path),
    );
    wait_for(&s.rt, "autoplay radio restored", |st| st.queue.radio.as_ref().is_some_and(|r| r.autoplay));
    assert_eq!(s.rt.state().player.origin, nikgob_view::QueueOrigin::Search { service: None });
    assert_eq!(s.rt.state().player.context_header(Locale::En).0, "Playing from search");
    assert_eq!(s.rt.state().player.context_header(Locale::Ru).0, "Играет из поиска");

    // 2. Search-started radio with autoplay off also preserves `QueueOrigin::Search` across restart.
    let prefs = Prefs { autoplay: false, language: nikgob_view::LangPref::En, ..Prefs::default() };
    s.rt.send(Command::SetPrefs(Box::new(prefs.clone())));
    wait_for(&s.rt, "autoplay disabled", |st| !st.prefs.autoplay);
    s.rt.send(Command::PlaySearch { tracks: picks, start: 2, context: "поиска".into() });
    wait_for(&s.rt, "search radio active", |st| {
        st.queue.radio.as_ref().is_some_and(|r| !r.autoplay && !r.extending)
    });
    drop(s);

    let s = start_in(&l.lib, dir.path(), Vec::new(), prefs, Some(&prefs_path));
    wait_for(&s.rt, "search radio restored", |st| st.queue.radio.as_ref().is_some_and(|r| !r.autoplay));
    assert_eq!(s.rt.state().player.origin, nikgob_view::QueueOrigin::Search { service: None });
    assert_eq!(s.rt.state().player.context_header(Locale::En).0, "Playing from search");
}

/// «Трек из поиска → Остальные результаты поиска»: the results shown play
/// as one queue from the song on, no radio until the last of them.
#[test]
fn a_song_from_the_search_can_play_with_the_other_results() {
    use nikgob_view::SearchPick;
    let l = library(3, 6, 5, &[]);
    let prefs = Prefs { search_play: nikgob_view::SearchPlay::Results, ..Prefs::default() };
    let s = start(&l.lib, Vec::new(), prefs, None);
    wait_for(&s.rt, "the home", home_ready);
    let results = [l.tracks[0], l.tracks[1], l.tracks[2], l.tracks[3]];
    let picks: Vec<SearchPick> = results.iter().map(|t| SearchPick::Library(*t)).collect();
    s.rt.send(Command::PlaySearch { tracks: picks, start: 1, context: "поиска".into() });
    wait_for(&s.rt, "the results", |st| {
        st.player.current.as_ref().is_some_and(|t| t.id == results[1]) && st.queue.next.len() == 2
    });
    std::thread::sleep(Duration::from_millis(300));
    let st = s.rt.state();
    assert_eq!(st.queue.next.iter().map(|e| e.track.id).collect::<Vec<_>>(), [results[2], results[3]]);
    assert!(st.queue.radio.is_none());
}

#[test]
fn a_radio_tops_up_with_files_while_youtube_music_asks_to_wait() {
    let l = library(3, 6, 5, &[]);
    let streams = add_streams(&l);
    let yt = Arc::new(FakeService::youtube());
    let s = start(&l.lib, vec![yt.clone() as Arc<dyn StreamService>], Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(streams[1]) });
    wait_for(&s.rt, "the stream's radio", |st| {
        st.queue.radio.as_ref().is_some_and(|r| !r.extending) && st.queue.next.len() >= 3
    });
    wait_until("the seed plays", || !s.asked.lock().unwrap().is_empty());
    let before: std::collections::HashSet<u64> = s.rt.state().queue.next.iter().map(|e| e.entry).collect();
    // YouTube's bot check: every call fails for ten minutes.
    yt.rate_limit_next_paused("open_audio", 1, Duration::from_secs(600));
    assert!(yt.open_audio("yt-gruppa-1").is_err());

    // The seed ends: the queue runs low and the radio picks more, only
    // what plays now (files), not more of YouTube Music.
    let id = s.asked.lock().unwrap().last().unwrap().id;
    s.rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
    s.rt.playback_sender().send(PlaybackEvent::Ended { id }).unwrap();
    wait_for(&s.rt, "a top-up", |st| {
        st.queue.radio.as_ref().is_some_and(|r| !r.extending) && st.queue.next.iter().any(|e| !before.contains(&e.entry))
    });
    let st = s.rt.state();
    let added: Vec<_> = st.queue.next.iter().filter(|e| !before.contains(&e.entry)).collect();
    assert!(added.iter().all(|e| e.track.has_local), "{:?}", added.iter().map(|e| &e.track.title).collect::<Vec<_>>());
}

#[test]
fn discovery_asks_nothing_of_youtube_music_while_it_plays() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    let song = l.lib.upsert_stream_track(&yt.tracks().into_iter().find(|t| t.id.id == "yt-gruppa-1").unwrap()).unwrap();
    let prefs = Prefs { graph_services: false, graph_open_data: false, autoplay: false, ..Prefs::default() };
    let recheck = Duration::from_millis(200);
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, StreamSchedule { listener_recheck: recheck, ..schedule() });
    s.rt.send(Command::PlayTracks { tracks: vec![song], start: 0, context: "test".into() });
    wait_until("the play request", || !s.asked.lock().unwrap().is_empty());
    let id = s.asked.lock().unwrap()[0].id;
    s.rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
    wait_for(&s.rt, "the playing state", |st| st.player.status == nikgob_view::Status::Playing);
    // Let any discovery call already spawned before playback began finish first.
    std::thread::sleep(Duration::from_millis(150));
    let before = discovery_calls(&yt);
    // While it plays: no YouTube Music call at all (Deezer is asked).
    std::thread::sleep(Duration::from_millis(1500));
    let during = discovery_calls(&yt) - before;
    assert_eq!(during, 0, "calls while YouTube Music played: {:?}", yt.all_calls());
    // Paused: the pass goes on.
    s.rt.send(Command::Pause);
    wait_until("discovery goes on", || discovery_calls(&yt) > before + during);
}

/// Ten liked songs of `yt` (no file), each played before so its whole
/// audio is on disk, in one sound.
fn add_cached_streams(l: &Lib, yt: &FakeService) -> Vec<TrackId> {
    let lib = &l.lib;
    let now = now_ms();
    let mut rng = Lcg(13);
    // Plain songs that play (no clips: those wait for their song).
    let songs: Vec<_> = yt
        .tracks()
        .into_iter()
        .filter(|t| t.playable && t.kind == nikgob_core::streaming::TrackKind::Song)
        .take(10)
        .collect();
    assert_eq!(songs.len(), 10);
    songs
        .iter()
        .map(|song| {
            let t = lib.upsert_stream_track(song).unwrap();
            drop(yt.open_audio(&song.id.id).unwrap());
            lib.like(t).unwrap();
            let v: Vec<f32> = (0..nikgob_recs::DIM).map(|i| ((i * 3) % 11) as f32 * 0.8 + rng.f32() * 0.3).collect();
            lib.put_analysis(&Analysis {
                track_id: t,
                bliss_vector: v,
                analyzed_with: nikgob_recs::ANALYZED_WITH.to_owned(),
                source: AnalysisSource::Youtube,
            })
            .unwrap();
            for k in 0..3i64 {
                let ts = now - (2 + k * 5) * DAY;
                for kind in [EventType::Start, EventType::Complete] {
                    let e = Event::new(t, kind, ts + i64::from(kind == EventType::Complete) * 200_000, lib.device_id());
                    lib.record_event_raw(&e).unwrap();
                }
            }
            t
        })
        .collect()
}

#[test]
fn a_radio_that_ran_out_during_a_pause_plays_on_by_itself_after_it() {
    let l = library(0, 0, 0, &[]);
    // Signed out: its own likes do not come in and take the songs' copies.
    let yt = Arc::new(FakeService::youtube().logged_out());
    let songs = add_cached_streams(&l, &yt);
    let prefs = Prefs { radio_new_share: nikgob_view::RadioNewShare::None, ..Prefs::default() };
    let s = start(&l.lib, vec![yt.clone() as Arc<dyn StreamService>], prefs, None);
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(songs[1]) });
    wait_for(&s.rt, "the radio", |st| st.queue.radio.as_ref().is_some_and(|r| !r.extending) && st.queue.next.len() >= 3);
    wait_until("the seed plays", || !s.asked.lock().unwrap().is_empty());
    // YouTube's bot check: the queued songs still play (on disk), but a
    // top-up finds nothing that plays now (no files).
    let pause = Duration::from_secs(10);
    yt.rate_limit_next_paused("open_audio", 1, pause);
    assert!(yt.open_audio("yt-gruppa-1").is_err());
    let pause_until = yt.paused_until().expect("paused");
    let paused_at = Instant::now();
    // Everything queued plays to its end: the radio runs out.
    while !s.rt.state().queue.next.is_empty() {
        assert!(SystemTime::now() < pause_until, "ran out within the pause (the test is too slow)");
        end_current(&s);
    }
    let last = s.asked.lock().unwrap().last().unwrap().id;
    let asked = s.asked.lock().unwrap().len();
    s.rt.playback_sender().send(PlaybackEvent::Started { id: last }).unwrap();
    s.rt.playback_sender().send(PlaybackEvent::Ended { id: last }).unwrap();
    assert!(SystemTime::now() < pause_until, "ran out within the pause (the test is too slow)");
    // No one touches anything: after the pause it picks again and plays.
    wait_until("the radio plays on", || s.asked.lock().unwrap().len() > asked);
    let early = pause_until.duration_since(SystemTime::now()).unwrap_or_default();
    assert!(
        early <= Duration::from_millis(100),
        "not before the pause ends ({early:?} early, elapsed {:?})",
        paused_at.elapsed()
    );
    assert!(s.rt.state().queue.radio.is_some());
}

#[test]
fn a_radio_started_during_the_pause_queues_what_plays_now() {
    let l = library(3, 6, 5, &[]);
    let streams = add_streams(&l);
    let yt = Arc::new(FakeService::youtube().logged_out());
    let s = start(&l.lib, vec![yt.clone() as Arc<dyn StreamService>], Prefs::default(), None);
    wait_for(&s.rt, "the home", home_ready);
    // YouTube's bot check first, then the radio of a streamed song.
    yt.rate_limit_next_paused("open_audio", 1, Duration::from_secs(600));
    assert!(yt.open_audio("yt-gruppa-1").is_err());
    s.rt.send(Command::StartRadio { seed: RadioSeed::Track(streams[1]) });
    wait_for(&s.rt, "the radio", |st| st.queue.radio.as_ref().is_some_and(|r| !r.extending) && st.queue.next.len() >= 2);
    let st = s.rt.state();
    assert!(st.queue.next.iter().all(|e| e.track.has_local), "{:?}", st.queue.next.iter().map(|e| &e.track.title).collect::<Vec<_>>());
}

#[test]
fn active_daylist_and_style_mix_relocalize_on_language_switch() {
    let l = library(3, 6, 5, &[]);
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let s = start(&l.lib, Vec::new(), Prefs { language: nikgob_view::LangPref::Ru, ..Prefs::default() }, Some(&prefs_path));
    wait_for(&s.rt, "daylist and style mixes", |st| st.home.daylist.is_some() && !st.home.style_mixes.is_empty());

    let ru_daylist = s.rt.state().home.daylist.clone().unwrap();
    s.rt.send(Command::PlayMix { id: MixId::Daylist });
    wait_for(&s.rt, "daylist playing in Ru", |st| {
        st.queue
            .radio
            .as_ref()
            .is_some_and(|r| r.title.title_in(Locale::Ru) == ru_daylist.title)
            && st.player.cached_context().0 == format!("Играет из микса «{}»", ru_daylist.title)
    });

    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::En)));
    wait_for(&s.rt, "daylist relocalized in En", |st| {
        st.prefs.language == nikgob_view::LangPref::En
            && st.home.daylist.as_ref().is_some_and(|d| {
                d.title != ru_daylist.title
                    && st.queue.radio.as_ref().is_some_and(|r| {
                        r.title.title_in(Locale::En) == d.title && r.title_text == d.title
                    })
                    && st.player.cached_context().0 == format!("Playing from mix “{}”", d.title)
            })
    });

    let en_daylist_title = s.rt.state().home.daylist.as_ref().unwrap().title.clone();
    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::Ru)));
    wait_for(&s.rt, "daylist relocalized back to Ru before restart", |st| {
        st.prefs.language == nikgob_view::LangPref::Ru
            && st
                .queue
                .radio
                .as_ref()
                .is_some_and(|r| r.title.title_in(Locale::Ru) == ru_daylist.title)
    });
    drop(s);

    // Restart directly into En before Home rebuilds: persisted ActiveMixNaming relocalizes
    // the restored Daylist run immediately without touching any Home card index.
    let s = start(&l.lib, Vec::new(), Prefs { language: nikgob_view::LangPref::En, ..Prefs::default() }, Some(&prefs_path));
    wait_for(&s.rt, "restored daylist relocalized in En before Home reliance", |st| {
        st.queue
            .radio
            .as_ref()
            .is_some_and(|r| r.title.title_in(Locale::En) == en_daylist_title)
            && st.player.cached_context().0 == format!("Playing from mix “{}”", en_daylist_title)
    });
    wait_for(&s.rt, "home rebuilt after daylist restart", |st| !st.home.style_mixes.is_empty());

    let en_style = s.rt.state().home.style_mixes[0].clone();
    s.rt.send(Command::PlayMix { id: MixId::Style(0) });
    wait_for(&s.rt, "style mix playing in En", |st| {
        st.queue
            .radio
            .as_ref()
            .is_some_and(|r| r.title.title_in(Locale::En) == en_style.title)
            && st.player.cached_context().0 == format!("Playing from mix “{}”", en_style.title)
    });

    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::Ru)));
    wait_for(&s.rt, "style mix relocalized in Ru", |st| {
        st.prefs.language == nikgob_view::LangPref::Ru
            && st.home.style_mixes.first().is_some_and(|m| {
                m.title != en_style.title
                    && st.queue.radio.as_ref().is_some_and(|r| {
                        r.title.title_in(Locale::Ru) == m.title && r.title_text == m.title
                    })
                    && st.player.cached_context().0 == format!("Играет из микса «{}»", m.title)
            })
    });
    let ru_style_title = s.rt.state().home.style_mixes[0].title.clone();
    drop(s);

    // Restart directly into En before Home rebuilds: persisted ActiveMixNaming relocalizes
    // the restored Style run immediately without touching any Home card index.
    let s = start(&l.lib, Vec::new(), Prefs { language: nikgob_view::LangPref::En, ..Prefs::default() }, Some(&prefs_path));
    wait_for(&s.rt, "restored style mix relocalized in En before Home reliance", |st| {
        st.queue
            .radio
            .as_ref()
            .is_some_and(|r| r.title.title_in(Locale::En) == en_style.title)
            && st.player.cached_context().0 == format!("Playing from mix “{}”", en_style.title)
            && r_title_differs(&st.player.origin, Locale::En, &ru_style_title)
    });
}

#[test]
fn calm_wave_relocalizes_on_language_switch_and_restart() {
    // Enough artists/tracks so Daily/Part mixes don't exceed OVERLAP against Calm,
    // plus varied energy across tracks so Calm and Lively form distinct pools.
    let ru_calm_titles = [
        "тихая ночь", "дождь за окном", "медленный свет", "сон у реки", "мягкий ветер", "тёплый вечер",
    ];
    let mut named: Vec<(String, Vec<String>)> = Vec::new();
    for a in 0..8 {
        let name = format!("Тихий {a}");
        let titles = ru_calm_titles.iter().map(|t| format!("{t} {a}")).collect();
        named.push((name, titles));
    }
    let named_ref: Vec<(&str, Vec<&str>)> = named.iter().map(|(a, t)| (a.as_str(), t.iter().map(String::as_str).collect())).collect();
    let named_ref: Vec<(&str, &[&str])> = named_ref.iter().map(|(a, t)| (*a, t.as_slice())).collect();
    let l = library(5, 6, 6, &named_ref);
    for (idx, &t) in l.tracks.iter().enumerate() {
        if idx < 48 {
            let v: Vec<f32> = (0..nikgob_recs::DIM).map(|i| -0.8 + ((idx + i) % 5) as f32 * 0.02).collect();
            l.lib
                .put_analysis(&Analysis {
                    track_id: t,
                    bliss_vector: v,
                    analyzed_with: nikgob_recs::ANALYZED_WITH.to_owned(),
                    source: AnalysisSource::File,
                })
                .unwrap();
        }
        let mut q = [3i8; nikgob_recs::embedding::COMPACT_DIM];
        q[0] = ((idx % 40) as i8) - 20;
        let c = nikgob_recs::Compact { scale: 0.01, q };
        l.lib
            .put_embedding(t, Some(&c.to_bytes()), nikgob_recs::EMBEDDED_WITH, AnalysisSource::File)
            .unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let prefs_path = dir.path().join("prefs.json");
    let base_prefs = Prefs {
        mixes_profiles: false,
        mixes_everything: false,
        mixes_on_repeat: false,
        ..Prefs::default()
    };
    let s = start_in(
        &l.lib,
        dir.path(),
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::Ru, ..base_prefs.clone() },
        Some(&prefs_path),
    );
    wait_for(&s.rt, "home ready", home_ready);
    let lanes: Vec<_> = s.rt.state().home.lanes.iter().map(|l| (l.key, l.title.clone())).collect();
    let ru_calm = s
        .rt
        .state()
        .home
        .lanes
        .iter()
        .find(|lane| lane.key == nikgob_view::MixKey::Calm)
        .unwrap_or_else(|| panic!("no Calm lane in {lanes:?}"))
        .clone();
    s.rt.send(Command::PlayWave { preset: Some(nikgob_view::MixKey::Calm) });
    wait_for(&s.rt, "calm wave playing in Ru", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Mix(ru_calm.mix_title()))
            && st.player.origin == ru_calm.origin()
    });
    assert!(matches!(ru_calm.mix_title(), MixTitle::Side { calm: true, .. }));

    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::En)));
    wait_for(&s.rt, "calm wave relocalized to En", |st| {
        st.prefs.language == nikgob_view::LangPref::En
            && st.home.lanes.iter().find(|lane| lane.key == nikgob_view::MixKey::Calm).is_some_and(|lane| {
                lane.display_title_in(Locale::En) != ru_calm.title
                    && lane.display_title_in(Locale::En) != "Calm Mix"
                    && st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Mix(ru_calm.mix_title()))
                    && st.player.origin == lane.origin()
            })
    });
    let en_calm = s.rt.state().home.lanes.iter().find(|lane| lane.key == nikgob_view::MixKey::Calm).unwrap().clone();
    assert_eq!(en_calm.mix_title(), ru_calm.mix_title());
    let (en_header, _) = s.rt.state().player.context_header(Locale::En);
    assert_eq!(en_header, format!("Playing from mix “{}”", en_calm.display_title_in(Locale::En)));

    // Shuffling a Calm card passes `en_calm.origin()` through `Command::PlayTracks`
    // and must also relocalize live when switching En -> Ru.
    let calm_ids: Vec<_> = en_calm.tracks.iter().map(|t| t.id).collect();
    s.rt.send(Command::PlayTracks { tracks: calm_ids, start: 0, context: en_calm.origin() });
    wait_for(&s.rt, "shuffled calm card playing in En", |st| st.player.origin == en_calm.origin());

    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::Ru)));
    wait_for(&s.rt, "shuffled calm card relocalized back to Ru", |st| {
        st.prefs.language == nikgob_view::LangPref::Ru && st.player.origin == ru_calm.origin()
    });
    let (ru_header, _) = s.rt.state().player.context_header(Locale::Ru);
    assert_eq!(ru_header, format!("Играет из микса «{}»", ru_calm.display_title_in(Locale::Ru)));

    // Start Calm wave again before shutdown so restart tests persisted `MixTitle::Side` radio restoration.
    s.rt.send(Command::PlayWave { preset: Some(nikgob_view::MixKey::Calm) });
    wait_for(&s.rt, "calm wave active again in Ru", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Mix(ru_calm.mix_title()))
            && st.player.origin == ru_calm.origin()
    });
    drop(s);

    // Restart directly into En: typed MixTitle::Side relocalizes the restored Calm wave immediately.
    let s = start_in(
        &l.lib,
        dir.path(),
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::En, ..base_prefs },
        Some(&prefs_path),
    );
    wait_for(&s.rt, "restored calm wave relocalized in En before Home reliance", |st| {
        st.queue.radio.as_ref().is_some_and(|r| r.title == RadioTitle::Mix(en_calm.mix_title()))
            && st.player.origin == nikgob_view::QueueOrigin::Mix(en_calm.mix_title())
    });
    let (restored_header, _) = s.rt.state().player.context_header(Locale::En);
    assert_eq!(restored_header, format!("Playing from mix “{}”", en_calm.display_title_in(Locale::En)));
}

#[test]
fn queue_explanations_relocalize_on_language_switch() {
    let l = library(0, 0, 0, KNOWN);
    let (yt, dz) = fakes();
    let prefs = Prefs {
        language: nikgob_view::LangPref::Ru,
        graph_services: false,
        graph_open_data: false,
        ..Prefs::default()
    };
    let s = start(&l.lib, vec![yt, dz], prefs, None);
    wait_for(&s.rt, "discoveries ready", |st| !st.home.discover.is_empty());

    s.rt.send(Command::PlayMix { id: MixId::Discover });
    wait_for(&s.rt, "discovery explanation in Ru", |st| {
        st.queue.current_why.as_deref().is_some_and(|w| w.starts_with("Новое: "))
            && st.queue.next.iter().any(|e| e.why.as_deref().is_some_and(|w| w.starts_with("Новое: ")))
    });

    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::En)));
    wait_for(&s.rt, "discovery explanation relocalized to En", |st| {
        st.prefs.language == nikgob_view::LangPref::En
            && st.queue.current_why.as_deref().is_some_and(|w| w.starts_with("New: "))
            && st.queue.next.iter().any(|e| e.why.as_deref().is_some_and(|w| w.starts_with("New: ")))
            && st.queue.next.iter().all(|e| e.why.as_deref().is_none_or(|w| !w.starts_with("Новое: ")))
    });

    s.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::Ru)));
    wait_for(&s.rt, "discovery explanation relocalized back to Ru", |st| {
        st.prefs.language == nikgob_view::LangPref::Ru
            && st.queue.current_why.as_deref().is_some_and(|w| w.starts_with("Новое: "))
            && st.queue.next.iter().any(|e| e.why.as_deref().is_some_and(|w| w.starts_with("Новое: ")))
    });
    drop(s);

    // Local radio pick explanation (`why_pick_pair`) also switches live with language.
    let local = library(3, 6, 5, &[]);
    let rs = start(
        &local.lib,
        Vec::new(),
        Prefs { language: nikgob_view::LangPref::Ru, ..Prefs::default() },
        None,
    );
    wait_for(&rs.rt, "local home ready", home_ready);
    rs.rt.send(Command::StartRadio { seed: RadioSeed::Track(local.tracks[0]) });
    wait_for(&rs.rt, "radio pick explanation in Ru", |st| {
        st.queue.next.iter().any(|e| e.why.is_some())
    });
    let (explained_entry, ru_why) = rs
        .rt
        .state()
        .queue
        .next
        .iter()
        .find_map(|e| e.why.clone().map(|w| (e.entry, w)))
        .unwrap();
    assert!(
        ru_why == "Следующий на альбоме"
            || ru_why == "Похоже по звуку"
            || ru_why.starts_with("После ")
            || ru_why.starts_with("Часто "),
        "unexpected Ru radio why: {ru_why}"
    );

    rs.rt.send(Command::SetPref(nikgob_view::PrefPatch::Language(nikgob_view::LangPref::En)));
    wait_for(&rs.rt, "radio pick explanation relocalized to En", |st| {
        st.prefs.language == nikgob_view::LangPref::En
            && st.queue.next.iter().any(|e| {
                e.entry == explained_entry
                    && e.why.as_deref().is_some_and(|w| {
                        w == "Next on album" || w == "Similar sound" || w.starts_with("Often ")
                    })
            })
    });
}

fn r_title_differs(origin: &nikgob_view::QueueOrigin, loc: Locale, ru: &str) -> bool {
    match origin {
        nikgob_view::QueueOrigin::Mix(mt) => mt.title_in(loc) != ru,
        _ => false,
    }
}

/// Regression: enabling the Library page's «Только скачанное» filter
/// (`library_only_downloaded: true`) while «Миксы только из скачанного» is off
/// (`mixes_downloaded_only: false`) must NOT starve «Моя волна» / «Только новое»
/// into a 0-track open pool or «Нечего играть».
#[test]
fn only_new_wave_plays_and_refills_when_library_only_downloaded_is_on() {
    const ALL_KNOWN: &[(&str, &[&str])] = &[
        ("Кино", &["Группа крови", "Война", "Спокойная ночь", "Закрой за мной дверь, я ухожу"]),
        ("Daft Punk", &["One More Time", "Aerodynamic", "Digital Love"]),
        ("Björk", &["Hunter", "Jóga"]),
        ("宇多田ヒカル", &["Automatic", "First Love"]),
    ];
    let l = library(0, 0, 0, ALL_KNOWN);
    let (yt, dz) = fakes();
    let prefs = Prefs {
        library_only_downloaded: true,
        mixes_downloaded_only: false,
        mixes_with_new: true,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::More,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, refill_schedule());
    wait_for(&s.rt, "discoveries ready", |st| !st.home.discover.is_empty());

    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "wave started", |st| st.queue.current_entry.is_some() && st.queue.radio.is_some());

    let only_new = nikgob_view::WaveFilter { novelty: nikgob_view::WaveNovelty::OnlyNew, ..Default::default() };
    s.rt.send(Command::SetWave(only_new));
    wait_for(&s.rt, "only-new wave upcoming tracks", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        assert!(!st.toasts.iter().any(|t| t.text == nothing), "wave popped nothing_to_play under library_only_downloaded");
        st.queue
            .radio
            .as_ref()
            .and_then(|r| r.wave.as_ref())
            .is_some_and(|w| w.filter.novelty == nikgob_view::WaveNovelty::OnlyNew)
            && !st.queue.next.is_empty()
            && st.queue.next.iter().all(|e| !l.tracks.contains(&e.track.id))
    });

    // Advance several tracks and verify «Только новое» keeps refilling fresh
    // unseen tracks without ever popping «Нечего играть».
    for step in 0..4 {
        let before_entry = s.rt.state().queue.current_entry;
        s.rt.send(Command::Next);
        wait_for(&s.rt, &format!("only-new step {step} advanced and refilled"), |st| {
            let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
            assert!(!st.toasts.iter().any(|t| t.text == nothing), "step {step}: unexpected nothing_to_play");
            st.queue.current_entry != before_entry && st.queue.current_entry.is_some() && !st.queue.next.is_empty()
        });
        let cur = s.rt.state().queue.current.as_ref().map(|t| t.id);
        assert!(cur.is_some_and(|id| !l.tracks.contains(&id)), "step {step}: expected new track, got library track");
    }
}

/// Regression: switching an already-playing wave mid-stream to «Только новое»
/// when the open pool is empty must wait for its filter top-up instead of
/// immediately setting `wave_dry` and popping «Нечего играть».
#[test]
fn mid_stream_switch_to_only_new_waits_for_wave_refill_instead_of_dying() {
    let l = library(1, 2, 4, &[]);
    let yt = Arc::new(
        FakeService::youtube()
            .logged_out()
            .with_track("mw1", "Mid Wave One", "Fresh Artist One", 200)
            .with_track("mw2", "Mid Wave Two", "Fresh Artist Two", 205)
            .with_track("mw3", "Mid Wave Three", "Fresh Artist Three", 210)
            .with_track("mw4", "Mid Wave Four", "Fresh Artist Four", 215)
            .with_track("mw5", "Mid Wave Five", "Fresh Artist Five", 220)
            .with_track("mw6", "Mid Wave Six", "Fresh Artist Six", 225),
    );
    let dz = Arc::new(FakeService::deezer());

    // Pre-seed the wave filter top-up cache (not loaded into the initial pool
    // until `niche_want_wave` asks for this filter mid-stream).
    let now = now_ms();
    let mut seeds = l.tracks.clone();
    seeds.sort_unstable();
    let seed = seeds[0];
    let tracks_json: Vec<serde_json::Value> = yt
        .tracks()
        .into_iter()
        .filter(|t| t.title.starts_with("Mid Wave"))
        .map(|t| serde_json::json!([t, [seed]]))
        .collect();
    assert_eq!(tracks_json.len(), 6);
    let kept = serde_json::json!({
        "at": now,
        "seeds": seeds,
        "tracks": tracks_json,
    })
    .to_string();
    for suffix in std::iter::once("all".to_owned()).chain((0..12).map(|k| format!("p{k}"))) {
        l.lib.cache_put(&format!("niche.wave.any.{suffix}"), now, &kept).unwrap();
    }

    let prefs = Prefs {
        mixes_with_new: false,
        graph_services: false,
        graph_open_data: false,
        wave_novelty: nikgob_view::WaveNovelty::Familiar,
        ..Prefs::default()
    };
    let s = start_with(&l.lib, vec![yt.clone(), dz.clone()], prefs, None, refill_schedule());
    wait_for(&s.rt, "home ready", |st| st.home.hero.is_some());

    // Start playing a Familiar wave (`queue_gen` becomes `Some`).
    s.rt.send(Command::PlayWave { preset: None });
    wait_for(&s.rt, "familiar wave playing", |st| st.queue.current_entry.is_some() && !st.queue.next.is_empty());

    // Switch mid-stream to «Только новое»: open pool starts empty, so the wave
    // must trigger and wait for its filter top-up rather than popping «Нечего играть».
    let only_new = nikgob_view::WaveFilter { novelty: nikgob_view::WaveNovelty::OnlyNew, ..Default::default() };
    s.rt.send(Command::SetWave(only_new));
    wait_for(&s.rt, "mid-stream only-new refilled", |st| {
        let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
        assert!(!st.toasts.iter().any(|t| t.text == nothing), "mid-stream switch popped nothing_to_play before refill");
        st.queue
            .radio
            .as_ref()
            .and_then(|r| r.wave.as_ref())
            .is_some_and(|w| w.filter.novelty == nikgob_view::WaveNovelty::OnlyNew)
            && !st.queue.next.is_empty()
            && st.queue.next.iter().all(|e| !l.tracks.contains(&e.track.id))
    });

    // Stepping to Next plays the freshly refilled new track.
    let before = s.rt.state().queue.current_entry;
    s.rt.send(Command::Next);
    wait_for(&s.rt, "advanced to refilled new track", |st| {
        st.queue.current_entry != before
            && st.queue.current.as_ref().is_some_and(|c| !l.tracks.contains(&c.id))
    });
    let st = s.rt.state();
    let nothing = nikgob_core::i18n::errors_in(st.prefs.resolved_locale()).nothing_to_play;
    assert!(!st.toasts.iter().any(|t| t.text == nothing));
}

/// Regression: unattended `--autostart` (`RuntimeOptions { autostart: true }`)
/// must stay lightweight in tray — deferring home/library builds, recs
/// snapshots, likes sync, and discovery passes across passive system commands
/// until the window is opened (or an interactive command arrives).
#[test]
fn autostart_defers_heavy_startup_until_window_opens() {
    let l = library(1, 2, 4, KNOWN);
    let (yt, dz) = fakes();
    let dir = tempfile::tempdir().unwrap();
    let prefs = Prefs {
        mixes_with_new: true,
        graph_services: false,
        graph_open_data: false,
        ..Prefs::default()
    };
    let asked = Arc::new(Mutex::new(Vec::new()));
    let rt = Runtime::start_with(
        RuntimeConfig {
            library: l.lib.clone(),
            library_dir: dir.path().to_owned(),
            prefs,
            prefs_path: None,
            settings_path: None,
            import: None,
            streams: vec![yt.clone(), dz.clone()],
        },
        Box::new(Recorder(asked)),
        Arc::new(|| {}),
        schedule(),
        nikgob_runtime::RuntimeOptions {
            autostart: true,
            ..nikgob_runtime::RuntimeOptions::default()
        },
    );

    // Passive startup events must not wake the deferred autostart tasks.
    rt.send(Command::WindowState { visible: false, focused: false });
    rt.send(Command::SetNetworkOnline(true));
    std::thread::sleep(Duration::from_millis(250));
    {
        let st = rt.state();
        assert!(st.home.hero.is_none(), "autostart must not build recs snapshot while hidden");
        assert!(st.library.releases.is_empty(), "autostart must not run full library load while hidden");
    }
    assert_eq!(discovery_calls(&yt), 0, "autostart must not launch discovery while hidden");
    assert_eq!(yt.calls("likes"), 0, "autostart must not pull likes while hidden");

    // Opening the window wakes deferred library, home, and recs builds cleanly.
    rt.send(Command::WindowState { visible: true, focused: true });
    wait_for(&rt, "autostart woke library and recs", |st| {
        !st.library.releases.is_empty() && st.home.hero.is_some()
    });
}
