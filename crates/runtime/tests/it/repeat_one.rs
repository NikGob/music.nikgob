//! Repeating one track resets progress. Repeating a playlist reuses its
//! queue entries, each with a fresh playback and retry budget.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track, TrackId};
use nikgob_core::streaming::{FakeService, Service, StreamService};
use nikgob_library::Library;
use nikgob_runtime::{PlayRequest, PlaySource, Playback, PlaybackEvent, Runtime, RuntimeConfig};
use nikgob_view::{Command, Prefs, Repeat, Status};

/// Remembers which entries were handed to the engine.
#[derive(Clone, Default)]
struct Recorder {
    played: Arc<Mutex<Vec<PlayRequest>>>,
    prepared: Arc<Mutex<Vec<u64>>>,
    seeks: Arc<Mutex<Vec<Duration>>>,
}

impl Recorder {
    fn request(&self, index: usize) -> PlayRequest {
        wait_for("the engine's play request", || self.played.lock().unwrap().len() > index);
        self.played.lock().unwrap()[index].clone()
    }
}

impl Playback for Recorder {
    fn play(&mut self, item: PlayRequest) {
        self.played.lock().unwrap().push(item);
    }
    fn set_next(&mut self, item: Option<PlayRequest>) {
        if let Some(item) = item {
            self.prepared.lock().unwrap().push(item.id);
        }
    }
    fn pause(&mut self) {}
    fn resume(&mut self) {}
    fn stop(&mut self) {}
    fn seek(&mut self, position: Duration) {
        self.seeks.lock().unwrap().push(position);
    }
    fn set_volume(&mut self, _: f32) {}
    fn position(&self) -> Duration {
        Duration::ZERO
    }
}

fn wait_for(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(10), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A runtime repeating one playing entry; returns the entry's id.
fn playing_on_repeat_one() -> (crate::common::TestRuntime, u64) {
    let lib = Library::open_in_memory().unwrap();
    let artist = lib.upsert_artist(&Artist::new("A")).unwrap();
    let track = lib
        .upsert_track(&Track::new("t", ArtistCredit::single("A", Some(artist.id))))
        .unwrap();
    lib.add_source(&Source::new(track.id, SourceKind::LocalFile, "t.opus", Codec::Opus))
        .unwrap();
    let recorder = Recorder::default();
    let rt = crate::common::TestRuntime::start(
        RuntimeConfig {
            library: lib,
            streams: Vec::new(),
            library_dir: std::path::PathBuf::new(),
            prefs: Prefs::default(),
            prefs_path: None,
            settings_path: None,
            import: None,
        },
        Box::new(recorder.clone()),
        Arc::new(|| {}),
    );
    rt.send(Command::CycleRepeat); // off -> all
    rt.send(Command::CycleRepeat); // all -> one
    rt.send(Command::PlayTracks {
        tracks: vec![track.id],
        start: 0,
        context: "test".into(),
    });
    let id = recorder.request(0).id;
    rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
    wait_for("playing on repeat one", || {
        let s = rt.state();
        s.player.status == Status::Playing && s.player.repeat == Repeat::One
    });
    // Far-off reports right after a start are taken for stale ones.
    std::thread::sleep(Duration::from_millis(600));
    (rt, id)
}

fn shown(rt: &Runtime) -> Duration {
    rt.state().player.position_now()
}

#[test]
fn the_engine_reporting_the_start_again_moves_the_progress_back() {
    let (rt, id) = playing_on_repeat_one();
    let tx = rt.playback_sender();
    tx.send(PlaybackEvent::Position { id, position: Duration::from_secs(100) }).unwrap();
    wait_for("the view to follow the engine forward", || shown(&rt) >= Duration::from_secs(99));
    // The loop was not announced (or its announcement was swallowed): the
    // next position report alone must pull the view back.
    tx.send(PlaybackEvent::Position { id, position: Duration::from_millis(500) }).unwrap();
    wait_for("the view to follow the engine back", || shown(&rt) < Duration::from_secs(3));
}

#[test]
fn a_report_from_before_a_seek_does_not_pull_the_progress_back() {
    let (rt, id) = playing_on_repeat_one();
    rt.send(Command::Seek(Duration::from_secs(60)));
    wait_for("the seek to show", || shown(&rt) >= Duration::from_secs(59));
    // Sent by the engine before it got the seek.
    rt.playback_sender().send(PlaybackEvent::Position { id, position: Duration::from_secs(1) }).unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert!(shown(&rt) >= Duration::from_secs(59), "a stale report moved the progress back");
}

#[test]
fn a_gapless_repeat_one_loop_restarts_the_progress() {
    let (rt, id) = playing_on_repeat_one();
    let tx = rt.playback_sender();
    tx.send(PlaybackEvent::Position { id, position: Duration::from_secs(100) }).unwrap();
    wait_for("the view to follow the engine forward", || shown(&rt) >= Duration::from_secs(99));
    tx.send(PlaybackEvent::TrackChanged { from: Some(id), to: id }).unwrap();
    wait_for("the loop to restart the progress", || shown(&rt) < Duration::from_secs(3));
}

/// A report a little behind ours (the sound came late) slows the shown
/// position down instead of moving it back.
#[test]
fn a_small_difference_is_made_up_without_moving_back() {
    let (rt, id) = playing_on_repeat_one();
    let tx = rt.playback_sender();
    tx.send(PlaybackEvent::Position { id, position: Duration::from_secs(10) }).unwrap();
    wait_for("the jump to 10 s", || shown(&rt) >= Duration::from_secs(10));
    std::thread::sleep(Duration::from_millis(300));
    let before = shown(&rt);
    tx.send(PlaybackEvent::Position { id, position: before.saturating_sub(Duration::from_millis(150)) }).unwrap();
    wait_for("a slower pace", || rt.state().player.rate < 1.0);
    let mut last = before;
    for _ in 0..30 {
        let now = shown(&rt);
        assert!(now >= last, "moved back from {last:?} to {now:?}");
        last = now;
        std::thread::sleep(Duration::from_millis(10));
    }
}

struct RepeatAll {
    rt: crate::common::TestRuntime,
    recorder: Recorder,
    // The chosen first track stays first. The other two can come in either order.
    order: [(u64, TrackId); 3],
}

impl RepeatAll {
    fn start(gapless: bool, youtube: Option<Arc<FakeService>>) -> Self {
        let lib = Library::open_in_memory().unwrap();
        let playlist = lib.create_playlist("Repeat all").unwrap();
        let tracks: Vec<_> = if let Some(yt) = &youtube {
            yt.tracks().iter().take(3).map(|t| lib.upsert_stream_track(t).unwrap()).collect()
        } else {
            let artist = lib.upsert_artist(&Artist::new("A")).unwrap();
            (0..3).map(|i| {
                let track = Track::new(format!("t{i}"), ArtistCredit::single("A", Some(artist.id)));
                let id = lib.upsert_track(&track).unwrap().id;
                lib.add_source(&Source::new(id, SourceKind::LocalFile, format!("t{i}.opus"), Codec::Opus)).unwrap();
                id
            }).collect()
        };
        for &track in &tracks {
            lib.playlist_add(playlist.id, track).unwrap();
        }
        let recorder = Recorder::default();
        let rt = crate::common::TestRuntime::start(
            RuntimeConfig {
                library: lib,
                streams: youtube.into_iter().map(|yt| yt as Arc<dyn StreamService>).collect(),
                library_dir: Default::default(),
                prefs: Prefs { autoplay: false, stream_analysis: false, gapless, ..Prefs::default() },
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(recorder.clone()),
            Arc::new(|| {}),
        );
        rt.send(Command::CycleRepeat);
        rt.send(Command::PlayPlaylist { id: playlist.id, start: Some(tracks[0]), shuffle: true });
        let first = recorder.request(0);
        wait_for("the shuffled playlist", || {
            let s = rt.state();
            s.player.repeat == Repeat::All && s.player.shuffle
                && s.queue.current_entry == Some(first.id) && s.queue.next.len() == 2
        });
        let order = {
            let s = rt.state();
            let next = &s.queue.next;
            [(first.id, tracks[0]), (next[0].entry, next[0].track.id), (next[1].entry, next[1].track.id)]
        };
        let rig = Self { rt, recorder, order };
        rig.confirm_play(0, &first);
        rig
    }

    fn wait_playing(&self, index: usize) {
        let (entry, track) = self.order[index];
        wait_for(&format!("playing entry {entry}"), || {
            let s = self.rt.state();
            s.queue.current_entry == Some(entry) && s.player.current.as_ref().is_some_and(|t| t.id == track)
                && s.player.status == Status::Playing && s.player.repeat == Repeat::All
        });
    }

    fn confirm_play(&self, index: usize, request: &PlayRequest) {
        assert_eq!(request.id, self.order[index].0);
        // A local backend can play without ever sending Started.
        if matches!(&request.source, PlaySource::Stream { .. }) {
            self.rt.playback_sender().send(PlaybackEvent::Started { id: request.id }).unwrap();
        }
        self.wait_playing(index);
    }

    fn change(&self, from: usize, to: usize) {
        let (from, to_id) = (self.order[from].0, self.order[to].0);
        wait_for(&format!("preload of {to_id}"), || {
            self.recorder.prepared.lock().unwrap().last() == Some(&to_id)
        });
        self.rt.playback_sender().send(PlaybackEvent::TrackChanged { from: Some(from), to: to_id }).unwrap();
        self.wait_playing(to);
    }

    fn end(&self, from: usize, to: usize) -> PlayRequest {
        let n = self.recorder.played.lock().unwrap().len();
        self.rt.playback_sender().send(PlaybackEvent::Ended { id: self.order[from].0 }).unwrap();
        let request = self.recorder.request(n);
        self.confirm_play(to, &request);
        request
    }
}

#[test]
fn repeat_all_gapless_wrap_without_the_initial_started_event() {
    let rig = RepeatAll::start(true, None);
    for (from, to) in [(0, 1), (1, 2), (2, 0), (0, 1)] {
        rig.change(from, to);
    }
    assert_eq!(rig.recorder.played.lock().unwrap().len(), 1);
}

#[test]
fn repeat_all_ended_wraps_the_shuffled_playlist_twice() {
    let rig = RepeatAll::start(false, None);
    for _ in 0..2 {
        rig.end(0, 1);
        rig.end(1, 2);
        rig.end(2, 0);
    }
    assert_eq!(rig.recorder.played.lock().unwrap().len(), 7);
    assert!(rig.recorder.prepared.lock().unwrap().is_empty());
}

#[test]
fn repeat_all_youtube_retry_is_available_again_on_the_next_pass() {
    for gapless in [true, false] {
        let rig = RepeatAll::start(gapless, Some(Arc::new(FakeService::youtube().logged_out())));
        let first = rig.recorder.request(0);
        let retry = |at: Duration| {
            rig.rt.send(Command::Seek(at));
            wait_for("progress before the refusal", || rig.rt.state().player.position >= at);
            let plays = rig.recorder.played.lock().unwrap().len();
            let seeks = rig.recorder.seeks.lock().unwrap().len();
            rig.rt.playback_sender().send(PlaybackEvent::Error {
                id: first.id,
                message: "stream URL refused (HTTP 403)".into(),
            }).unwrap();
            let reopened = rig.recorder.request(plays);
            assert_eq!(reopened.id, first.id);
            assert_eq!(reopened.source, first.source);
            wait_for("retry at the interrupted position", || rig.recorder.seeks.lock().unwrap().len() > seeks);
            assert_eq!(rig.recorder.seeks.lock().unwrap()[seeks], at);
            rig.confirm_play(0, &reopened);
        };
        retry(Duration::from_secs(10));
        for (from, to) in [(0, 1), (1, 2), (2, 0)] {
            if gapless {
                // Long streams defer the next request until playback has advanced.
                rig.rt.send(Command::Seek(Duration::from_secs(30)));
                rig.change(from, to);
            } else {
                rig.end(from, to);
            }
        }
        retry(Duration::from_secs(12));
        assert_eq!(rig.recorder.played.lock().unwrap().len(), if gapless { 3 } else { 6 });
    }
}

#[test]
fn repeat_all_reconnect_restores_uncached_streams_on_the_next_wrap() {
    let yt = Arc::new(FakeService::youtube().logged_out());
    let rig = RepeatAll::start(false, Some(yt.clone()));
    let first = rig.recorder.request(0);
    let second = rig.end(0, 1);
    let last = rig.end(1, 2);
    // The recorder never opens audio. Populate only the last entry in the fake cache.
    let PlaySource::Stream { service: Service::Youtube, id } = &last.source else {
        panic!("expected YouTube audio");
    };
    drop(yt.open_audio(id).unwrap());
    assert_eq!(yt.cached_ids(), [id.clone()]);
    rig.rt.send(Command::SetNetworkOnline(false));
    wait_for("offline", || rig.rt.state().network_offline);
    assert_eq!(rig.end(2, 2).source, last.source);
    rig.rt.send(Command::SetNetworkOnline(true));
    wait_for("back online", || !rig.rt.state().network_offline);
    assert_eq!(rig.end(2, 0).source, first.source);
    assert_eq!(rig.end(0, 1).source, second.source);
    assert_eq!(rig.rt.state().player.audio_service, Some(Service::Youtube));
}

#[test]
fn restoring_offline_does_not_seek_the_next_playable_entry() {
    let dir = tempfile::tempdir().unwrap();
    let lib = Library::open_in_memory().unwrap();
    let yt = Arc::new(FakeService::youtube().logged_out());
    let unavailable = lib.upsert_stream_track(&yt.tracks()[0]).unwrap();
    let local = lib.upsert_track(&Track::new("local", ArtistCredit::single("A", None))).unwrap().id;
    lib.add_source(&Source::new(local, SourceKind::LocalFile, "local.opus", Codec::Opus)).unwrap();
    let session = serde_json::json!({
        "queue": { "items": [unavailable, local], "pos": 0, "repeat": 1 },
        "position_ms": 42_000,
    });
    std::fs::write(dir.path().join("session.json"), session.to_string()).unwrap();
    let recorder = Recorder::default();
    let rt = crate::common::TestRuntime::start(
        RuntimeConfig {
            library: lib,
            streams: vec![yt],
            library_dir: Default::default(),
            prefs: Prefs { offline_mode: true, autoplay: false, gapless: false, ..Prefs::default() },
            prefs_path: Some(dir.path().join("prefs.json")),
            settings_path: None,
            import: None,
        },
        Box::new(recorder.clone()),
        Arc::new(|| {}),
    );
    wait_for("the saved position", || {
        let s = rt.state();
        s.player.status == Status::Paused && s.player.position == Duration::from_secs(42)
            && s.player.current.as_ref().is_some_and(|t| t.id == unavailable)
    });
    rt.send(Command::Play);
    assert!(matches!(recorder.request(0).source, PlaySource::File(_)));
    // Pause runs after start_restored has finished applying any seek.
    rt.send(Command::Pause);
    wait_for("the local track to pause", || {
        let s = rt.state();
        s.player.status == Status::Paused && s.player.current.as_ref().is_some_and(|t| t.id == local)
    });
    assert!(recorder.seeks.lock().unwrap().is_empty());
}

#[test]
fn repeat_all_stops_after_every_entry_fails_asynchronously() {
    let rig = RepeatAll::start(false, None);
    let tx = rig.rt.playback_sender();
    // Fail all 3 entries asynchronously in turn — even if each emits `Started`
    // and <3s position before erroring, playback must stop after one pass.
    let mut plays = rig.recorder.played.lock().unwrap().len();
    for step in 0..3 {
        let entry_id = rig.order[step].0;
        tx.send(PlaybackEvent::Started { id: entry_id }).unwrap();
        tx.send(PlaybackEvent::Position {
            id: entry_id,
            position: Duration::from_millis(500),
        })
        .unwrap();
        tx.send(PlaybackEvent::Error {
            id: entry_id,
            message: "corrupt audio".into(),
        })
        .unwrap();
        if step < 2 {
            let next_req = rig.recorder.request(plays);
            assert_eq!(next_req.id, rig.order[step + 1].0);
            plays += 1;
        }
    }
    wait_for("playback to stop instead of cycling forever", || {
        rig.rt.state().player.status == Status::Stopped
    });
    assert_eq!(rig.recorder.played.lock().unwrap().len(), 3);
}
