    use super::*;
    use nikgob_core::model::{ArtistCredit, Track};

    #[test]
    fn deferred_next_waits_only_while_early_and_far_from_the_end() {
        let long = Some(REMOTE_NEXT_AFTER + REMOTE_NEXT_REMAINING + Duration::from_secs(5));
        assert!(defer_remote_next(Status::Buffering, None, Duration::ZERO, 1.0));
        assert!(!defer_remote_next(Status::Playing, None, Duration::ZERO, 1.0));
        assert!(defer_remote_next(Status::Playing, long, REMOTE_NEXT_AFTER - Duration::from_millis(1), 1.0));
        assert!(!defer_remote_next(Status::Playing, long, REMOTE_NEXT_AFTER, 1.0));
        assert!(!defer_remote_next(Status::Playing, Some(REMOTE_NEXT_REMAINING * 2), Duration::ZERO, 2.0));
    }

    #[test]
    fn event_writer_preserves_fifo_order_and_flushes_cleanly() {
        let lib = Library::open_in_memory().unwrap();
        let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single("Artist", None))).unwrap();
        let mut writer = EventWriter::default();
        let kinds = [EventType::Start, EventType::Seek, EventType::Skip, EventType::Start, EventType::Complete];
        for (i, kind) in kinds.iter().enumerate() {
            let ev = lib.make_event(t.id, *kind, None, Some(i as u32 * 1000), EventContext::Library, EventMeta::default());
            writer.enqueue(&lib, ev);
        }
        writer.flush();
        let mut recorded = lib.recent_events(16).unwrap();
        recorded.reverse();
        let got: Vec<EventType> = recorded.iter().map(|e| e.event_type).collect();
        assert_eq!(got, kinds);
        assert!(recorded.windows(2).all(|w| w[0].ts < w[1].ts));
        writer.shutdown();
    }

    struct CapturePlayback {
        played: Arc<parking_lot::Mutex<Vec<PlayRequest>>>,
    }

    impl Playback for CapturePlayback {
        fn play(&mut self, req: PlayRequest) {
            self.played.lock().push(req);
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

    #[test]
    fn linked_album_track_plays_prerelease_single_local_file_offline_and_downloaded_only() {
        use nikgob_core::model::{Artist, ArtistCredit, Codec, Release, Source, Track};
        use nikgob_core::streaming::{AlbumRef, ArtistRef, EntityKind, RemoteId, Service, StreamTrack};

        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let artist = lib.upsert_artist(&Artist::new("nyan.mp3")).unwrap();
        let credit = ArtistCredit::single("nyan.mp3", Some(artist.id));
        let title = "если я буду в средневековье у меня будет огромный меч";

        let single_rel = lib.upsert_release(&Release::new(title, credit.clone())).unwrap().id;
        let mut single = Track::new(title, credit);
        single.release_id = Some(single_rel);
        single.isrc = Some("RU1234567890".into());
        single.duration_ms = Some(142_000);
        let single = lib.upsert_track(&single).unwrap();
        let rel_path = "nyan/sword.flac";
        let full_path = dir.path().join(rel_path);
        std::fs::create_dir_all(full_path.parent().unwrap()).unwrap();
        std::fs::write(&full_path, b"fake-audio").unwrap();
        lib.add_source(&Source::new(single.id, SourceKind::LocalFile, rel_path, Codec::Flac)).unwrap();
        lib.add_source(&Source::new(single.id, SourceKind::Youtube, "yt-single-A", Codec::Opus)).unwrap();
        lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Youtube, "yt-single-A"), single.id.0).unwrap();

        let mut st = StreamTrack::new(RemoteId::new(Service::Youtube, "yt-album-B"), title);
        st.artists = vec![ArtistRef::new(None, "nyan.mp3")];
        st.album = Some(AlbumRef::new(Some(RemoteId::new(Service::Youtube, "MPREb_dc")), "digital.castle"));
        st.duration_ms = Some(142_476);
        st.track_no = Some(1);
        let album_track = lib.upsert_stream_track(&st).unwrap();
        let album_rel = lib.get_track(album_track).unwrap().unwrap().release_id.unwrap();
        lib.add_release_whole(album_rel).unwrap();
        assert!(lib.same_recording(single.id, album_track).unwrap());

        let played = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let rt = Runtime::start(
            RuntimeConfig {
                library: lib.clone(),
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs {
                    offline_mode: true,
                    library_only_downloaded: true,
                    ..nikgob_view::Prefs::default()
                },
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(CapturePlayback { played: Arc::clone(&played) }),
            Arc::new(|| {}),
        );

        rt.send(Command::PlayRelease { id: album_rel, start: Some(album_track), shuffle: false });

        let deadline = Instant::now() + Duration::from_secs(10);
        let req = loop {
            if let Some(req) = played.lock().first().cloned() {
                break req;
            }
            assert!(Instant::now() < deadline, "timed out waiting for linked album track to play offline");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(req.source, PlaySource::File(full_path));

        let current = loop {
            let cur = rt.state().player.current.clone();
            if cur.as_ref().is_some_and(|t| t.id == album_track) {
                break cur.unwrap();
            }
            assert!(Instant::now() < deadline, "timed out waiting for current track view state");
            std::thread::sleep(Duration::from_millis(20));
        };
        assert!(!current.has_local);
        assert!(current.recording_local);
        assert!(current.is_downloaded());
        assert_eq!(current.source, Some(SourceKind::LocalFile));
    }

    #[derive(Default)]
    struct AudibleMockState {
        calls: Vec<String>,
        played: Vec<PlayRequest>,
        next_calls: Vec<Option<u64>>,
        position: Duration,
    }

    #[derive(Clone, Default)]
    struct AudibleMockPlayback {
        inner: Arc<parking_lot::Mutex<AudibleMockState>>,
    }

    impl AudibleMockPlayback {
        fn set_position(&self, pos: Duration) {
            self.inner.lock().position = pos;
        }

        fn calls(&self) -> Vec<String> {
            self.inner.lock().calls.clone()
        }

        fn played(&self) -> Vec<PlayRequest> {
            self.inner.lock().played.clone()
        }

        fn next_calls(&self) -> Vec<Option<u64>> {
            self.inner.lock().next_calls.clone()
        }
    }

    impl Playback for AudibleMockPlayback {
        fn play(&mut self, req: PlayRequest) {
            let mut st = self.inner.lock();
            st.calls.push(format!("play {}", req.id));
            st.played.push(req);
            st.position = Duration::ZERO;
        }
        fn set_next(&mut self, item: Option<PlayRequest>) {
            self.inner.lock().next_calls.push(item.map(|r| r.id));
        }
        fn pause(&mut self) {
            self.inner.lock().calls.push("pause".into());
        }
        fn resume(&mut self) {
            self.inner.lock().calls.push("resume".into());
        }
        fn stop(&mut self) {
            self.inner.lock().calls.push("stop".into());
        }
        fn seek(&mut self, pos: Duration) {
            let mut st = self.inner.lock();
            st.calls.push(format!("seek {}", pos.as_millis()));
            st.position = pos;
        }
        fn set_volume(&mut self, _: f32) {}
        fn position(&self) -> Duration {
            self.inner.lock().position
        }
        fn audible_transport(&self) -> bool {
            true
        }
    }

    fn wait_until(label: &str, timeout: Duration, mut pred: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while !pred() {
            assert!(Instant::now() < deadline, "timed out waiting for {label}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn start_audible_runtime(track_count: usize) -> (tempfile::TempDir, Runtime, AudibleMockPlayback, Vec<TrackId>) {
        use nikgob_core::model::{Artist, Codec, Source};

        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let artist = lib.upsert_artist(&Artist::new("Test Artist")).unwrap();
        let credit = ArtistCredit::single("Test Artist", Some(artist.id));
        let mut ids = Vec::with_capacity(track_count);
        for i in 0..track_count {
            let mut t = Track::new(format!("Track {i}"), credit.clone());
            t.duration_ms = Some(180_000);
            let t = lib.upsert_track(&t).unwrap();
            let rel = format!("track_{i}.flac");
            std::fs::write(dir.path().join(&rel), b"fake-audio").unwrap();
            lib.add_source(&Source::new(t.id, SourceKind::LocalFile, &rel, Codec::Flac)).unwrap();
            ids.push(t.id);
        }
        let mock = AudibleMockPlayback::default();
        let rt = Runtime::start(
            RuntimeConfig {
                library: lib,
                streams: Vec::new(),
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs {
                    gapless: true,
                    ..nikgob_view::Prefs::default()
                },
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(mock.clone()),
            Arc::new(|| {}),
        );
        (dir, rt, mock, ids)
    }

    #[test]
    fn audible_transport_local_start_holds_buffering_until_started_and_defers_next_preload() {
        let (_dir, rt, mock, ids) = start_audible_runtime(2);
        rt.send(Command::PlayTracks {
            tracks: ids.clone(),
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });

        wait_until("first play request", Duration::from_secs(5), || !mock.played().is_empty());
        let req1 = mock.played()[0].clone();
        wait_until("buffering state published", Duration::from_secs(5), || {
            let st = rt.state();
            st.player.current.as_ref().is_some_and(|c| c.id == ids[0])
                && st.player.status == Status::Buffering
        });
        {
            let st = rt.state();
            assert_eq!(st.player.rate, 0.0);
            assert_eq!(st.player.position, Duration::ZERO);
        }
        assert!(
            !mock.next_calls().iter().any(|n| n.is_some()),
            "next track should stay deferred while current track is buffering: {:?}",
            mock.next_calls()
        );

        rt.playback_sender().send(PlaybackEvent::Started { id: req1.id }).unwrap();
        wait_until("playing after Started", Duration::from_secs(5), || {
            rt.state().player.status == Status::Playing
        });
        assert!(rt.state().player.rate > 0.0);
        wait_until("deferred local next preloaded", Duration::from_secs(5), || {
            mock.next_calls().iter().any(|n| n.is_some())
        });
    }

    #[test]
    fn audible_transport_pause_and_resume_wait_for_audio_events_and_lock_position() {
        let (_dir, rt, mock, ids) = start_audible_runtime(1);
        rt.send(Command::PlayTracks {
            tracks: ids,
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("play request", Duration::from_secs(5), || !mock.played().is_empty());
        let id = mock.played()[0].id;
        rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
        wait_until("playing", Duration::from_secs(5), || rt.state().player.status == Status::Playing);

        let pause_pos = Duration::from_millis(12_345);
        mock.set_position(pause_pos);
        rt.send(Command::Pause);
        wait_until("pause sent to engine", Duration::from_secs(5), || {
            mock.calls().iter().any(|c| c == "pause")
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Playing, "must not flip before PlaybackEvent::Paused");

        rt.playback_sender().send(PlaybackEvent::Paused).unwrap();
        wait_until("paused after event", Duration::from_secs(5), || {
            rt.state().player.status == Status::Paused
        });
        {
            let st = rt.state();
            assert_eq!(st.player.position, pause_pos);
            assert_eq!(st.player.rate, 0.0);
        }

        let resume_pos = Duration::from_millis(12_350);
        mock.set_position(resume_pos);
        rt.send(Command::Play);
        wait_until("resume sent to engine", Duration::from_secs(5), || {
            mock.calls().iter().any(|c| c == "resume")
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Paused, "must not flip before PlaybackEvent::Resumed");

        rt.playback_sender().send(PlaybackEvent::Resumed).unwrap();
        wait_until("playing after Resumed", Duration::from_secs(5), || {
            rt.state().player.status == Status::Playing
        });
        {
            let st = rt.state();
            assert!(st.player.position >= resume_pos);
            assert!(st.player.rate > 0.0);
        }
    }

    #[test]
    fn audible_transport_rapid_toggle_play_and_idempotent_commands_cancel_pending() {
        let (_dir, rt, mock, ids) = start_audible_runtime(1);
        rt.send(Command::PlayTracks {
            tracks: ids,
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("play request", Duration::from_secs(5), || !mock.played().is_empty());
        let id = mock.played()[0].id;
        rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
        wait_until("playing", Duration::from_secs(5), || rt.state().player.status == Status::Playing);

        // Double-tap TogglePlay while pending pause: cancels pause cleanly.
        rt.send(Command::TogglePlay);
        rt.send(Command::TogglePlay);
        wait_until("pause then resume", Duration::from_secs(5), || {
            let calls = mock.calls();
            calls.len() >= 3 && calls[calls.len() - 2] == "pause" && calls[calls.len() - 1] == "resume"
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Playing);

        // Triple-tap TogglePlay lands on pending pause -> Paused once confirmed.
        let before = mock.calls().len();
        rt.send(Command::TogglePlay);
        rt.send(Command::TogglePlay);
        rt.send(Command::TogglePlay);
        wait_until("triple toggle reached engine", Duration::from_secs(5), || {
            mock.calls().len() >= before + 3
        });
        assert_eq!(mock.calls().last().map(String::as_str), Some("pause"));
        rt.playback_sender().send(PlaybackEvent::Paused).unwrap();
        wait_until("paused", Duration::from_secs(5), || rt.state().player.status == Status::Paused);

        // From Paused: TogglePlay (pending resume) cancelled by idempotent Pause.
        let before = mock.calls().len();
        rt.send(Command::TogglePlay);
        rt.send(Command::Pause);
        wait_until("resume cancelled by pause", Duration::from_secs(5), || {
            let calls = mock.calls();
            calls.len() >= before + 2 && calls[calls.len() - 2] == "resume" && calls[calls.len() - 1] == "pause"
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Paused);

        // Confirm resume, then Pause cancelled by idempotent Play.
        let before = mock.calls().len();
        rt.send(Command::Play);
        wait_until("resume reached engine", Duration::from_secs(5), || {
            mock.calls().len() >= before + 1 && mock.calls().last().map(String::as_str) == Some("resume")
        });
        rt.playback_sender().send(PlaybackEvent::Resumed).unwrap();
        wait_until("playing again", Duration::from_secs(5), || rt.state().player.status == Status::Playing);
        let before = mock.calls().len();
        rt.send(Command::Pause);
        rt.send(Command::Play);
        wait_until("pause cancelled by play", Duration::from_secs(5), || {
            let calls = mock.calls();
            calls.len() >= before + 2 && calls[calls.len() - 2] == "pause" && calls[calls.len() - 1] == "resume"
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Playing);
    }

    #[test]
    fn audible_transport_next_holds_buffering_until_track_changed_and_ignores_stale_pause() {
        let (_dir, rt, mock, ids) = start_audible_runtime(2);
        rt.send(Command::PlayTracks {
            tracks: ids.clone(),
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("first play", Duration::from_secs(5), || !mock.played().is_empty());
        let id1 = mock.played()[0].id;
        rt.playback_sender().send(PlaybackEvent::Started { id: id1 }).unwrap();
        wait_until("track 1 playing", Duration::from_secs(5), || rt.state().player.status == Status::Playing);

        // Request pause on track 1, then immediately skip to track 2.
        rt.send(Command::Pause);
        rt.send(Command::Next);
        wait_until("second play", Duration::from_secs(5), || mock.played().len() >= 2);
        let id2 = mock.played()[1].id;
        wait_until("track 2 buffering", Duration::from_secs(5), || {
            let st = rt.state();
            st.player.current.as_ref().is_some_and(|c| c.id == ids[1])
                && st.player.status == Status::Buffering
        });

        // Stale Paused/Resumed from track 1 must not clobber track 2's Buffering state.
        rt.playback_sender().send(PlaybackEvent::Paused).unwrap();
        rt.playback_sender().send(PlaybackEvent::Resumed).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        {
            let st = rt.state();
            assert_eq!(st.player.status, Status::Buffering);
            assert_eq!(st.player.rate, 0.0);
            assert_eq!(st.player.position, Duration::ZERO);
        }

        rt.playback_sender().send(PlaybackEvent::TrackChanged { from: Some(id1), to: id2 }).unwrap();
        wait_until("track 2 playing", Duration::from_secs(5), || rt.state().player.status == Status::Playing);
        {
            let st = rt.state();
            assert!(st.player.rate > 0.0);
            assert!(st.player.position < Duration::from_millis(500));
        }
    }

    #[test]
    fn audible_transport_pause_during_buffering_keeps_paused_on_late_started() {
        let (_dir, rt, mock, ids) = start_audible_runtime(1);
        rt.send(Command::PlayTracks {
            tracks: ids,
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("buffering", Duration::from_secs(5), || {
            !mock.played().is_empty() && rt.state().player.status == Status::Buffering
        });
        let id = mock.played()[0].id;

        // Nothing is audible yet: pausing during Buffering flips to Paused immediately.
        rt.send(Command::Pause);
        wait_until("paused from buffering", Duration::from_secs(5), || {
            rt.state().player.status == Status::Paused
        });

        // A late Started event already in flight must not unpause the track.
        rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Paused);

        // Resuming now waits for audible Resumed before flipping to Playing.
        rt.send(Command::Play);
        wait_until("resume sent", Duration::from_secs(5), || {
            mock.calls().iter().any(|c| c == "resume")
        });
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Paused);
        rt.playback_sender().send(PlaybackEvent::Resumed).unwrap();
        wait_until("playing after Resumed", Duration::from_secs(5), || {
            rt.state().player.status == Status::Playing
        });
    }

    #[test]
    fn audible_transport_seek_while_buffering_ignores_echo_and_preserves_position_on_started() {
        let (_dir, rt, mock, ids) = start_audible_runtime(1);
        rt.send(Command::PlayTracks {
            tracks: ids,
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("buffering", Duration::from_secs(5), || {
            !mock.played().is_empty() && rt.state().player.status == Status::Buffering
        });
        let id = mock.played()[0].id;

        let target = Duration::from_secs(42);
        rt.send(Command::Seek(target));
        wait_until("seek reached engine", Duration::from_secs(5), || {
            mock.calls().iter().any(|c| c == "seek 42000")
        });
        // Immediate Position echo of the seek target must not end Buffering early.
        rt.playback_sender().send(PlaybackEvent::Position { id, position: target }).unwrap();
        std::thread::sleep(Duration::from_millis(40));
        assert_eq!(rt.state().player.status, Status::Buffering);

        rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
        wait_until("playing at sought position", Duration::from_secs(5), || {
            rt.state().player.status == Status::Playing
        });
        assert!(rt.state().player.position >= target);
    }

    #[test]
    fn audible_transport_watchdog_reconciles_unconfirmed_pause_and_resume() {
        let (_dir, rt, mock, ids) = start_audible_runtime(1);
        rt.send(Command::PlayTracks {
            tracks: ids,
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("play request", Duration::from_secs(5), || !mock.played().is_empty());
        let id = mock.played()[0].id;
        rt.playback_sender().send(PlaybackEvent::Started { id }).unwrap();
        wait_until("playing", Duration::from_secs(5), || rt.state().player.status == Status::Playing);

        let before = mock.calls().len();
        rt.send(Command::Pause);
        wait_until("pause sent to engine", Duration::from_secs(5), || {
            mock.calls().len() >= before + 1 && mock.calls().last().map(String::as_str) == Some("pause")
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(rt.state().player.status, Status::Playing);
        wait_until("watchdog reconciled pause", Duration::from_secs(3), || {
            rt.state().player.status == Status::Paused
        });

        let before = mock.calls().len();
        rt.send(Command::Play);
        wait_until("resume sent to engine", Duration::from_secs(5), || {
            mock.calls().len() >= before + 1 && mock.calls().last().map(String::as_str) == Some("resume")
        });
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(rt.state().player.status, Status::Paused);
        wait_until("watchdog reconciled resume", Duration::from_secs(3), || {
            rt.state().player.status == Status::Playing
        });
    }

    #[test]
    fn skip_settle_cancels_intermediate_online_enrichment_on_rapid_skips() {
        use nikgob_core::model::{Codec, Source, SourceKind};
        use nikgob_core::streaming::{FakeService, RemoteId, Service, StreamTrack};

        let dir = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let yt = Arc::new(
            FakeService::youtube()
                .with_track("skip-1", "Skip One", "Artist", 180)
                .with_track("skip-2", "Skip Two", "Artist", 190)
                .with_track("skip-3", "Settle Three", "Artist", 200),
        );
        let mut ids = Vec::new();
        for (vid, title) in [
            ("yt-x-skip-1", "Skip One"),
            ("yt-x-skip-2", "Skip Two"),
            ("yt-x-skip-3", "Settle Three"),
        ] {
            // Insert stream tracks without release or duration so `complete_playing`
            // wants to call `yt.track(vid)` once a track settles.
            let mut st = StreamTrack::new(RemoteId::new(Service::Youtube, vid), title);
            st.artists = vec![nikgob_core::streaming::ArtistRef::new(None, "Artist")];
            let tid = lib.upsert_stream_track(&st).unwrap();
            let _ = lib.add_source(&Source::new(tid, SourceKind::Youtube, vid, Codec::Opus));
            ids.push(tid);
        }

        let played = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let rt = Runtime::start(
            RuntimeConfig {
                library: lib.clone(),
                streams: vec![yt.clone()],
                library_dir: dir.path().to_path_buf(),
                prefs: nikgob_view::Prefs {
                    youtube_enabled: true,
                    stream_analysis: false,
                    net_bg_recs: false,
                    ..nikgob_view::Prefs::default()
                },
                prefs_path: None,
                settings_path: None,
                import: None,
            },
            Box::new(CapturePlayback { played: Arc::clone(&played) }),
            Arc::new(|| {}),
        );

        rt.send(Command::PlayTracks {
            tracks: ids.clone(),
            start: 0,
            context: nikgob_view::QueueOrigin::Library,
        });
        wait_until("track 1 shown", Duration::from_secs(5), || {
            rt.state().player.current.as_ref().map(|r| r.id) == Some(ids[0])
        });
        rt.send(Command::Next);
        wait_until("track 2 shown", Duration::from_secs(5), || {
            rt.state().player.current.as_ref().map(|r| r.id) == Some(ids[1])
        });
        rt.send(Command::Next);
        wait_until("track 3 shown", Duration::from_secs(5), || {
            rt.state().player.current.as_ref().map(|r| r.id) == Some(ids[2])
        });

        // Immediately after rapid skips, zero `complete_playing` track lookups have fired.
        assert_eq!(yt.calls("track"), 0, "rapid skips must not trigger immediate complete_playing");

        // Once the user settles on track 3 (>1.5s), ONLY track 3 triggers completion.
        wait_until("track 3 settled completion", Duration::from_secs(5), || {
            yt.calls("track") >= 1
                && rt.state().player.current.as_ref().and_then(|r| r.duration) == Some(Duration::from_secs(200))
        });
        std::thread::sleep(Duration::from_millis(100));
        assert_eq!(
            yt.calls("track"),
            1,
            "only the settled track should trigger complete_playing, never skipped intermediates"
        );
        rt.shutdown();
    }
