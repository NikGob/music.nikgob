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
