use super::*;
use nikgob_core::indexer::BoxFuture;
use nikgob_core::model::{ArtistCredit, Codec, Download, DownloadStatus, SeedPolicy, Track};

struct DummySource(SourceKey);

impl Source for DummySource {
    fn key(&self) -> SourceKey {
        self.0
    }
    fn name(&self) -> &str {
        self.0.display_name()
    }
    fn search<'a>(&'a self, _: &'a Want) -> BoxFuture<'a, Result<Vec<Offer>, SourceError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
    fn fetch<'a>(
        &'a self,
        _: &'a Offer,
        _: &'a Want,
        _: &'a Path,
        _: nikgob_core::source::Progress,
    ) -> BoxFuture<'a, Result<Fetched, SourceError>> {
        Box::pin(async { Err(SourceError::NothingToFetch) })
    }
}

fn test_worker(
    lib: nikgob_library::Library,
    prefs: v::Prefs,
) -> (Worker, crossbeam_channel::Receiver<crate::import::Internal>, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let state = Arc::new(parking_lot::RwLock::new(v::ViewState {
        prefs: prefs.clone(),
        ..v::ViewState::default()
    }));
    let (in_tx, in_rx) = crossbeam_channel::unbounded();
    let w = Worker::new(
        crate::RuntimeConfig {
            library: lib,
            library_dir: dir.path().to_path_buf(),
            prefs,
            prefs_path: None,
            settings_path: None,
            import: None,
            streams: Vec::new(),
        },
        Box::new(crate::NullPlayback),
        state,
        Arc::new(|| {}),
        in_tx,
    );
    (w, in_rx, dir)
}

#[test]
fn paused_wishlist_dispatches_only_the_requested_item() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let prefs = v::Prefs {
        net_bg_upgrades: false,
        download_sources: vec![v::SourceSwitch { key: SourceKey::Tidal, on: true }],
        ..v::Prefs::default()
    };
    let (mut worker, rx, dir) = test_worker(lib.clone(), prefs);
    let config = crate::ImportConfig::with_root(dir.path());
    for path in [&config.library_dir, &config.inbox_dir, &config.downloads_dir, &config.trash_dir] {
        std::fs::create_dir_all(path).unwrap();
    }
    let setup = crate::ImportSetup {
        config,
        metadata: None,
        watch_inbox: false,
        torrent_state_dir: dir.path().join("torrent-state"),
        torrent_offline: true,
        models_dir: None,
    };
    worker.import = crate::import::ImportService::start(setup, lib.clone(), worker.internal_tx.clone(), false);
    assert!(worker.import.is_some());
    worker.sources.push(Arc::new(DummySource(SourceKey::Tidal)));
    let mut backlog = WishlistItem::new(WishlistStatus::New, Worker::now() - 1);
    backlog.artist = Some("Artist".into());
    backlog.title = Some("Backlog".into());
    backlog.origin = WishlistOrigin::Like;
    lib.put_wishlist_item(&backlog).unwrap();
    let mut manual = WishlistItem::new(WishlistStatus::Failed, Worker::now());
    manual.artist = Some("Artist".into());
    manual.title = Some("Manual".into());
    lib.put_wishlist_item(&manual).unwrap();
    let status = |id| lib.get_wishlist_item(id).unwrap().unwrap().status;
    worker.wish_tick();
    assert_eq!(status(backlog.id), WishlistStatus::New);
    // A job selected just before a switch-off must not mark a partial
    // search as a miss or discard the restriction to one failed source.
    let keys = vec![SourceKey::Tidal];
    worker.streaming.wish.retry_only.insert(backlog.id, keys.clone());
    assert!(worker.wish_search_item_batch(backlog.clone(), false, false).0);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "waiting for the deferred search");
        if let crate::import::Internal::Stream(Msg::Wish(msg)) = rx.recv_deadline(deadline).unwrap() {
            assert!(matches!(&msg, WishMsg::Deferred { item, .. } if *item == backlog.id));
            worker.wish_msg(msg);
            break;
        }
    }
    assert_eq!(status(backlog.id), WishlistStatus::New);
    assert_eq!(worker.streaming.wish.retry_only.get(&backlog.id), Some(&keys));
    {
        let mut s = worker.state.write();
        s.prefs.net_bg_upgrades = true;
        s.prefs.low_bandwidth = true;
    }
    worker.wish_retry(manual.id);
    assert_eq!(status(backlog.id), WishlistStatus::New);
    assert_eq!(status(manual.id), WishlistStatus::Searching);
    assert!(worker.streaming.wish.requested.is_empty());
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        assert!(Instant::now() < deadline, "waiting for the requested search");
        if let crate::import::Internal::Stream(Msg::Wish(WishMsg::Searched { item, .. })) =
            rx.recv_deadline(deadline).unwrap()
        {
            assert_eq!(item, manual.id);
            break;
        }
    }
    drop(worker);
}

#[test]
fn data_saver_blocks_background_work_without_forcing_offline() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let prefs = v::Prefs { stream_analysis: true, youtube_enabled: true, ..v::Prefs::default() };
    let (mut worker, _rx, _dir) = test_worker(lib, prefs);
    let youtube = Arc::new(nikgob_core::streaming::FakeService::youtube());
    worker.streams.push(youtube.clone());
    assert!(worker.preview_room() > 0);
    worker.state.write().prefs.net_bg_previews = false;
    assert_eq!(worker.preview_room(), 0);
    worker.state.write().prefs.net_bg_previews = true;
    let allowed = |w: &Worker| [
        w.background_recs(), w.background_enrichment(), w.background_upgrades(), w.background_sync(),
    ];
    assert_eq!(allowed(&worker), [true; 4]);
    worker.state.write().prefs.low_bandwidth = true;
    worker.stream_tick();
    worker.recs_tick();
    assert!(worker.streaming.likes.is_empty());
    assert_eq!(youtube.calls("liked"), 0);
    assert!(worker.streaming.wish.upgrade_since.is_none());
    assert_eq!(worker.preview_room(), 0);
    assert!(!worker.effective_offline());
    assert_eq!(allowed(&worker), [false; 4]);
    worker.state.write().prefs.low_bandwidth = false;
    worker.likes_tick();
    assert!(worker.streaming.likes.contains_key(&Service::Youtube));
    worker.state.write().prefs.net_bg_enrichment = false;
    assert_eq!(allowed(&worker), [true, false, true, true]);
    worker.state.write().prefs.offline_mode = true;
    assert!(worker.effective_offline());
    assert_eq!(allowed(&worker), [false; 4]);
    worker.state.write().prefs.offline_mode = false;
    worker.status = v::Status::Buffering;
    assert_eq!(allowed(&worker), [false; 4]);
}

#[test]
fn metered_hidden_and_mobile_gate_background_crawlers_without_offline() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let prefs = v::Prefs { stream_analysis: true, youtube_enabled: true, ..v::Prefs::default() };
    let (mut worker, _rx, _dir) = test_worker(lib, prefs);
    let youtube = Arc::new(nikgob_core::streaming::FakeService::youtube());
    worker.streams.push(youtube.clone());
    let allowed = |w: &Worker| [
        w.background_recs(),
        w.background_enrichment(),
        w.background_upgrades(),
        w.background_sync(),
    ];

    assert_eq!(allowed(&worker), [true; 4]);
    assert!(!worker.streams_idle());
    assert!(worker.preview_room() > 0);

    // OS metered network throttles all background crawlers & previews without forcing offline.
    worker.user_command(v::Command::SetNetworkMetered(true));
    assert!(worker.state.read().network_metered);
    assert!(worker.effective_low_bandwidth());
    assert!(!worker.effective_offline());
    assert_eq!(allowed(&worker), [false; 4]);
    assert_eq!(worker.preview_room(), 0);
    worker.stream_tick();
    worker.recs_tick();
    assert!(worker.streaming.likes.is_empty());
    assert_eq!(youtube.calls("liked"), 0);

    // Returning to unmetered Wi-Fi restores background gates cleanly.
    worker.user_command(v::Command::SetNetworkMetered(false));
    assert!(!worker.state.read().network_metered);
    assert!(!worker.effective_low_bandwidth());
    assert_eq!(allowed(&worker), [true; 4]);
    assert!(worker.preview_room() > 0);

    // Hidden window (screen off / tray) pauses crawlers & enrichment even while Playing.
    worker.status = v::Status::Playing;
    worker.user_command(v::Command::WindowState { visible: false, focused: false });
    assert!(worker.streams_idle(), "hidden window must stay idle even while audio plays");
    assert!(!worker.background_enrichment(), "enrichment must suspend while screen/window is hidden");
    worker.user_command(v::Command::WindowState { visible: true, focused: true });
    assert!(!worker.streams_idle());
    assert!(worker.background_enrichment());

    // Mobile stream-only mode disables library-wide rec crawlers and stream analysis.
    worker.stream_only_downloads = true;
    assert!(!worker.background_recs(), "mobile disables library-wide rec crawlers");
    assert_eq!(worker.preview_room(), 0, "mobile disables background stream analysis");
    assert!(worker.background_sync(), "unmetered mobile keeps lightweight sync allowed");
}

#[test]
fn plan_search_defers_when_all_retry_only_sources_are_paused_without_fanout() {
    let now = Instant::now();
    let now_ms = 1_000_000_000_000i64;
    let mut pauses = backoff::Pauses::default();
    pauses.failed(SourceKey::Qobuz, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(600)) }, now);
    pauses.failed(SourceKey::Junkyard, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(1800)) }, now);

    let all = [
        SourceKey::Torrents,
        SourceKey::Khinsider,
        SourceKey::Bandcamp,
        SourceKey::Soulseek,
        SourceKey::Qobuz,
        SourceKey::Tidal,
        SourceKey::Squidify,
        SourceKey::Archive,
        SourceKey::Soundcloud,
        SourceKey::Junkyard,
    ];
    let only = [SourceKey::Qobuz, SourceKey::Junkyard];
    let asked = HashMap::from([(SourceKey::Torrents, now_ms)]);

    let plan = plan_search(&all, Some(&only), Some(&asked), &pauses, now, now_ms);
    match plan {
        SearchPlan::Defer { paused, wait } => {
            let keys: Vec<SourceKey> = paused.iter().map(|(k, _)| *k).collect();
            assert_eq!(keys, vec![SourceKey::Qobuz, SourceKey::Junkyard]);
            assert_eq!(wait, Duration::from_secs(600), "reschedules to soonest pause expiry");
        }
        other => panic!("expected Defer, got {other:?}"),
    }

    // Even with empty `asked` (e.g. after a restart), must NOT fan out to
    // the other 8 non-paused sources.
    let plan_empty_asked = plan_search(&all, Some(&only), None, &pauses, now, now_ms);
    match plan_empty_asked {
        SearchPlan::Defer { paused, wait } => {
            let keys: Vec<SourceKey> = paused.iter().map(|(k, _)| *k).collect();
            assert_eq!(keys, vec![SourceKey::Qobuz, SourceKey::Junkyard]);
            assert_eq!(wait, Duration::from_secs(600));
        }
        other => panic!("expected Defer without fanout, got {other:?}"),
    }
}

#[test]
fn upgrade_item_with_paused_source_settles_to_no_torrent_and_respects_day_tries() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz", None)))
        .unwrap();
    let mut mp3 = nikgob_core::model::Source::new(track.id, SourceKind::LocalFile, "/music/fg.mp3", Codec::Mp3);
    mp3.quality_score = 500;
    lib.add_source(&mp3).unwrap();
    lib.set_active_source(track.id).unwrap();

    let mut item = WishlistItem::new(WishlistStatus::Searching, Worker::now());
    item.origin = WishlistOrigin::Upgrade;
    item.track_id = Some(track.id);
    item.artist = Some("Gorillaz".into());
    item.title = Some("Feel Good Inc.".into());
    lib.put_wishlist_item(&item).unwrap();

    let prefs = v::Prefs {
        download_sources: vec![
            v::SourceSwitch { key: SourceKey::Tidal, on: true },
            v::SourceSwitch { key: SourceKey::Qobuz, on: true },
        ],
        ..v::Prefs::default()
    };
    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), prefs);
    w.sources = vec![
        Arc::new(DummySource(SourceKey::Tidal)),
        Arc::new(DummySource(SourceKey::Qobuz)),
    ];
    let now = Instant::now();
    let paused_err = SourceError::RateLimited { retry_after: Some(Duration::from_secs(7200)) };
    w.streaming.wish.pauses.failed(SourceKey::Qobuz, &paused_err, now);

    let before = Worker::now();
    w.wish_msg(WishMsg::Searched {
        item: item.id,
        result: Ok(Vec::new()),
        answered: vec![SourceKey::Tidal],
        down: vec![(SourceKey::Qobuz, paused_err)],
        paused: vec![SourceKey::Qobuz],
        clean: false,
    });

    let stored = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(stored.status, WishlistStatus::NoTorrent, "upgrade settles to NoTorrent instead of wish_later");
    assert!(stored.next_try_at.is_some_and(|at| at >= before + 6 * 86_400_000), "waits for upgrade_every");
    assert!(w.streaming.wish.later.get(&item.id).is_none());
    assert!(w.streaming.wish.retry_only.get(&item.id).is_none());
    assert!(w.streaming.wish.asked.get(&item.id).is_some_and(|m| m.contains_key(&SourceKey::Tidal)));

    // Upgrade items also respect DayTries.
    for attempt in 0..backoff::DAY_TRIES {
        w.set_item(item.id, |i| {
            i.status = WishlistStatus::New;
            i.next_try_at = None;
        });
        let fresh = lib.get_wishlist_item(item.id).unwrap().unwrap();
        assert!(w.wish_search_item(fresh), "attempt {attempt} within daily limit");
    }
    w.set_item(item.id, |i| {
        i.status = WishlistStatus::New;
        i.next_try_at = None;
    });
    let fresh = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert!(!w.wish_search_item(fresh), "blocked after DAY_TRIES");
    let capped = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(capped.status, WishlistStatus::New);
    assert!(capped.next_try_at.is_some_and(|at| at > before + 23 * 3_600_000));
}

#[test]
fn non_upgrade_settles_on_pre_paused_long_pause_but_retries_fresh_rate_limit() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track1 = lib
        .upsert_track(&Track::new("Song One", ArtistCredit::single("Artist", None)))
        .unwrap();
    let track2 = lib
        .upsert_track(&Track::new("Song Two", ArtistCredit::single("Artist", None)))
        .unwrap();
    let mut item1 = WishlistItem::new(WishlistStatus::Searching, Worker::now());
    item1.origin = WishlistOrigin::Like;
    item1.track_id = Some(track1.id);
    item1.artist = Some("Artist".into());
    item1.title = Some("Song One".into());
    lib.put_wishlist_item(&item1).unwrap();

    let mut item2 = WishlistItem::new(WishlistStatus::Searching, Worker::now());
    item2.origin = WishlistOrigin::Like;
    item2.track_id = Some(track2.id);
    item2.artist = Some("Artist".into());
    item2.title = Some("Song Two".into());
    lib.put_wishlist_item(&item2).unwrap();

    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    let now = Instant::now();
    let long_err = SourceError::RateLimited { retry_after: Some(Duration::from_secs(3 * 3600)) };
    w.streaming.wish.pauses.failed(SourceKey::Qobuz, &long_err, now);

    // Pre-paused long pause + another source answered -> settles to NoTorrent.
    w.wish_msg(WishMsg::Searched {
        item: item1.id,
        result: Ok(Vec::new()),
        answered: vec![SourceKey::Tidal],
        down: vec![(SourceKey::Qobuz, long_err)],
        paused: vec![SourceKey::Qobuz],
        clean: false,
    });
    let s1 = lib.get_wishlist_item(item1.id).unwrap().unwrap();
    assert_eq!(s1.status, WishlistStatus::NoTorrent);
    assert!(w.streaming.wish.later.get(&item1.id).is_none());

    // Fresh rate limit on this attempt -> keeps wish_later.
    let fresh_err = SourceError::RateLimited { retry_after: Some(Duration::from_secs(120)) };
    w.wish_msg(WishMsg::Searched {
        item: item2.id,
        result: Ok(Vec::new()),
        answered: vec![SourceKey::Tidal],
        down: vec![(SourceKey::Bandcamp, fresh_err)],
        paused: Vec::new(),
        clean: false,
    });
    let s2 = lib.get_wishlist_item(item2.id).unwrap().unwrap();
    assert_eq!(s2.status, WishlistStatus::New);
    assert_eq!(w.streaming.wish.later.get(&item2.id), Some(&1));
    assert_eq!(w.streaming.wish.retry_only.get(&item2.id), Some(&vec![SourceKey::Bandcamp]));
}

#[test]
fn repeated_nothing_to_fetch_pauses_source_across_searched_messages() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("Track", ArtistCredit::single("Artist", None)))
        .unwrap();
    let mut item = WishlistItem::new(WishlistStatus::Searching, Worker::now());
    item.track_id = Some(track.id);
    item.artist = Some("Artist".into());
    item.title = Some("Track".into());
    lib.put_wishlist_item(&item).unwrap();

    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    for strike in 1..=nikgob_sources::http::STRIKES {
        w.set_item(item.id, |i| i.status = WishlistStatus::Searching);
        w.wish_msg(WishMsg::Searched {
            item: item.id,
            result: Ok(Vec::new()),
            answered: vec![SourceKey::Tidal],
            down: vec![(SourceKey::Tidal, SourceError::NothingToFetch)],
            paused: Vec::new(),
            clean: true,
        });
        let paused = w.streaming.wish.pauses.until(SourceKey::Tidal, Instant::now()).is_some();
        assert_eq!(paused, strike >= nikgob_sources::http::STRIKES, "strike {strike}");
    }
    assert_eq!(
        w.streaming.wish.pauses.error(SourceKey::Tidal, Instant::now()),
        Some(SourceError::NothingToFetch),
    );
}

#[test]
fn paused_retry_only_sources_do_not_spawn_empty_search_or_burn_attempts() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz", None)))
        .unwrap();
    let mut item = WishlistItem::new(WishlistStatus::New, Worker::now());
    item.track_id = Some(track.id);
    item.artist = Some("Gorillaz".into());
    item.title = Some("Feel Good Inc.".into());
    lib.put_wishlist_item(&item).unwrap();

    let prefs = v::Prefs {
        download_sources: vec![
            v::SourceSwitch { key: SourceKey::Qobuz, on: true },
            v::SourceSwitch { key: SourceKey::Junkyard, on: true },
        ],
        ..v::Prefs::default()
    };
    let (mut w, in_rx, _dir) = test_worker(lib.clone(), prefs);
    w.sources = vec![
        Arc::new(DummySource(SourceKey::Qobuz)),
        Arc::new(DummySource(SourceKey::Junkyard)),
    ];
    let now = Instant::now();
    w.streaming
        .wish
        .pauses
        .failed(SourceKey::Qobuz, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(900)) }, now);
    w.streaming
        .wish
        .pauses
        .failed(SourceKey::Junkyard, &SourceError::RateLimited { retry_after: Some(Duration::from_secs(3600)) }, now);
    w.streaming
        .wish
        .retry_only
        .insert(item.id, vec![SourceKey::Qobuz, SourceKey::Junkyard]);
    w.streaming.wish.later.insert(item.id, 2);

    let before = Worker::now();
    let started = w.wish_search_item(item.clone());
    assert!(!started, "must not spawn an empty search task");
    assert!(in_rx.try_recv().is_err(), "no background search message produced");

    let stored = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(stored.status, WishlistStatus::New, "must not transition to Searching");
    assert_eq!(stored.attempts, 0, "must not burn attempts");
    assert_eq!(w.streaming.wish.later.get(&item.id), Some(&2), "must not burn LATER_TRIES");
    assert_eq!(
        w.streaming.wish.retry_only.get(&item.id),
        Some(&vec![SourceKey::Qobuz, SourceKey::Junkyard]),
        "retry_only must be preserved"
    );
    let next = stored.next_try_at.expect("rescheduled to soonest pause expiry");
    assert!(next >= before + 890_000 && next <= before + 920_000, "next_try_at delta = {}", next - before);
    assert!(stored.note.is_some(), "note updated cleanly");
}

#[test]
fn nothing_to_fetch_does_not_prevent_clean_miss() {
    assert!(search_is_clean(&[(SourceKey::Tidal, SourceError::NothingToFetch)], 2, 2));
    assert!(search_is_clean(&[(SourceKey::Tidal, SourceError::NothingToFetch)], 1, 1));
    assert!(search_is_clean(&[], 3, 3));
    assert!(
        !search_is_clean(
            &[
                (SourceKey::Tidal, SourceError::NothingToFetch),
                (SourceKey::Qobuz, SourceError::RateLimited { retry_after: None }),
            ],
            1,
            2
        ),
        "other down source still makes search unclean"
    );
    assert!(
        !search_is_clean(&[(SourceKey::Tidal, SourceError::NothingToFetch)], 1, 2),
        "unconfigured / unanswered source makes search unclean"
    );
    assert!(!search_is_clean(&[], 0, 0), "empty search is never a clean miss");
}

#[test]
fn orphaned_downloading_item_with_done_torrent_and_no_local_file_is_reconciled() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz, De La Soul", None)))
        .unwrap();
    let mut item = WishlistItem::new(WishlistStatus::Downloading, Worker::now() - 60_000);
    item.track_id = Some(track.id);
    item.artist = Some("Gorillaz, De La Soul".into());
    item.title = Some("Feel Good Inc.".into());
    lib.put_wishlist_item(&item).unwrap();

    let dl = Download {
        info_hash: "c20eff9d00000000000000000000000000000000".into(),
        magnet: None,
        torrent_file: None,
        selected_files: vec!["0".into()],
        status: DownloadStatus::Done,
        seed_policy: SeedPolicy::Standard,
        bytes_up: 0,
        bytes_down: 24_508_889,
        wishlist_id: Some(item.id),
        created_at: Worker::now() - 120_000,
        updated_at: Worker::now() - 60_000,
    };
    lib.put_download(&dl).unwrap();

    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    assert!(w.reconcile_orphaned_downloading(), "orphaned Downloading item must be reconciled");

    let reconciled = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(reconciled.status, WishlistStatus::New, "freed from stuck Downloading state");
    assert_eq!(reconciled.next_try_at, None);

    let detached = lib.get_download(&dl.info_hash).unwrap().unwrap();
    assert_eq!(detached.status, DownloadStatus::Done, "download history row preserved");
    assert_eq!(detached.wishlist_id, None, "stale wishlist link detached");

    let miss_key = format!("{MISS_KEY}:t{}:{}", track.id, dl.info_hash);
    assert!(lib.cache_get(&miss_key).unwrap().is_some(), "dead torrent hash cached as miss");

    // Second pass is a no-op.
    assert!(!w.reconcile_orphaned_downloading());
}

#[test]
fn orphaned_downloading_item_with_real_local_file_is_marked_done() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("Clint Eastwood", ArtistCredit::single("Gorillaz", None)))
        .unwrap();
    let mut local = nikgob_core::model::Source::new(track.id, SourceKind::LocalFile, "/music/clint.flac", Codec::Flac);
    local.quality_score = score::CD_LOSSLESS;
    lib.add_source(&local).unwrap();
    lib.set_active_source(track.id).unwrap();

    let mut item = WishlistItem::new(WishlistStatus::Downloading, Worker::now() - 60_000);
    item.track_id = Some(track.id);
    item.artist = Some("Gorillaz".into());
    item.title = Some("Clint Eastwood".into());
    lib.put_wishlist_item(&item).unwrap();

    let dl = Download {
        info_hash: "deadbeef00000000000000000000000000000000".into(),
        magnet: None,
        torrent_file: None,
        selected_files: vec!["0".into()],
        status: DownloadStatus::Done,
        seed_policy: SeedPolicy::Standard,
        bytes_up: 0,
        bytes_down: 10_000_000,
        wishlist_id: Some(item.id),
        created_at: Worker::now() - 120_000,
        updated_at: Worker::now() - 60_000,
    };
    lib.put_download(&dl).unwrap();

    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    assert!(w.reconcile_orphaned_downloading());

    let reconciled = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(reconciled.status, WishlistStatus::Done);
}

#[test]
fn orphan_detector_protects_active_work_and_grace_window() {
    let active_dl = Download {
        info_hash: "aa".into(),
        magnet: None,
        torrent_file: None,
        selected_files: Vec::new(),
        status: DownloadStatus::Downloading,
        seed_policy: SeedPolicy::Standard,
        bytes_up: 0,
        bytes_down: 0,
        wishlist_id: None,
        created_at: 0,
        updated_at: 0,
    };
    let done_dl = Download { status: DownloadStatus::Done, ..active_dl.clone() };
    let live = HashSet::from(["aa".to_owned()]);

    assert!(!is_orphaned_downloading(&DownloadingActivity { has_run: true, downloads: &[done_dl.clone()], ..Default::default() }));
    assert!(!is_orphaned_downloading(&DownloadingActivity { importer_busy: true, downloads: &[done_dl.clone()], ..Default::default() }));
    assert!(!is_orphaned_downloading(&DownloadingActivity { has_import_job: true, downloads: &[done_dl.clone()], ..Default::default() }));
    assert!(
        !is_orphaned_downloading(&DownloadingActivity {
            live_torrent_hashes: Some(&live),
            downloads: &[active_dl.clone()],
            ..Default::default()
        }),
        "live torrent in client is not orphaned"
    );
    assert!(
        is_orphaned_downloading(&DownloadingActivity {
            live_torrent_hashes: Some(&HashSet::new()),
            downloads: &[active_dl],
            ..Default::default()
        }),
        "download row absent from running torrent client is orphaned"
    );
    assert!(
        !is_orphaned_downloading(&DownloadingActivity { age_ms: ORPHAN_NO_DOWNLOAD_GRACE_MS - 1, ..Default::default() }),
        "fresh Downloading row with no download row yet stays within grace window"
    );
    assert!(
        is_orphaned_downloading(&DownloadingActivity { age_ms: ORPHAN_NO_DOWNLOAD_GRACE_MS, ..Default::default() }),
        "stale Downloading row with no download row and no active work is orphaned"
    );
}

#[test]
fn rejecting_non_upgrade_confirm_skips_same_offers_and_accepts_new_ones() {
    use nikgob_core::source::{Format, OfferScope};

    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("Feel Good Inc.", ArtistCredit::single("Gorillaz", None)))
        .unwrap();
    let make_offer = |id: &str, title: &str| Offer {
        source: SourceKey::Soulseek,
        provider: "peer1".into(),
        id: id.into(),
        title: title.into(),
        artist: Some("Gorillaz".into()),
        track_title: Some("Feel Good Inc.".into()),
        album: None,
        duration_ms: None,
        isrc: None,
        scope: OfferScope::Track,
        format: Some(Format { codec: Codec::Mp3, bitrate_kbps: Some(192), bit_depth: None, sample_rate: None }),
        size_bytes: Some(5_000_000),
        seeders: Some(1),
        info_url: None,
        handle: String::new(),
    };
    let offer_a = make_offer("peer1\\a.mp3", "Gorillaz - Feel Good Inc. [MP3 192]");
    let offer_b = make_offer("peer2\\b.mp3", "Gorillaz - Feel Good Inc. [MP3 192 alt]");

    let mut item = WishlistItem::new(WishlistStatus::Confirm, Worker::now());
    item.origin = WishlistOrigin::Like;
    item.track_id = Some(track.id);
    item.artist = Some("Gorillaz".into());
    item.title = Some("Feel Good Inc.".into());
    item.candidates_json = serde_json::to_string(&vec![offer_a.clone()]).ok();
    lib.put_wishlist_item(&item).unwrap();

    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    w.publish_wishlist();
    let confirm_id = w.streaming.wish.confirm_ids[&item.id];

    // User clicks «Поискать позже» -> rejects offer_a.
    w.wish_confirm(confirm_id, None);
    let after_reject = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(after_reject.status, WishlistStatus::NoTorrent);
    assert_eq!(after_reject.candidates_json, None);

    // Next search returning only offer_a must NOT re-enter Confirm.
    w.set_item(item.id, |i| i.status = WishlistStatus::Searching);
    w.wish_msg(WishMsg::Searched {
        item: item.id,
        result: Ok(vec![offer_a.clone()]),
        answered: vec![SourceKey::Soulseek],
        down: Vec::new(),
        paused: Vec::new(),
        clean: true,
    });
    assert_eq!(
        lib.get_wishlist_item(item.id).unwrap().unwrap().status,
        WishlistStatus::NoTorrent,
        "rejected offer must not loop back into Confirm"
    );

    // Next search returning offer_a + a genuinely new offer_b offers only offer_b.
    w.set_item(item.id, |i| i.status = WishlistStatus::Searching);
    w.wish_msg(WishMsg::Searched {
        item: item.id,
        result: Ok(vec![offer_a, offer_b.clone()]),
        answered: vec![SourceKey::Soulseek],
        down: Vec::new(),
        paused: Vec::new(),
        clean: true,
    });
    let stored = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(stored.status, WishlistStatus::Confirm);
    let shown = offers_of_json(stored.candidates_json.as_deref().unwrap());
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].id, offer_b.id);
}

#[test]
fn dismissed_track_upgrade_not_pulled_into_album_and_album_dismiss_clears_tracks() {
    use nikgob_core::model::Release;

    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let rel = lib
        .upsert_release(&Release::new("Вот мой альбом", ArtistCredit::single("Серега Пират", None)))
        .unwrap();
    let mut t1 = Track::new("Трек 1", ArtistCredit::single("Серега Пират", None));
    t1.release_id = Some(rel.id);
    let t1 = lib.upsert_track(&t1).unwrap();
    let mut t2 = Track::new("Трек 2", ArtistCredit::single("Серега Пират", None));
    t2.release_id = Some(rel.id);
    let t2 = lib.upsert_track(&t2).unwrap();
    for t in [&t1, &t2] {
        let mut src = nikgob_core::model::Source::new(t.id, SourceKind::LocalFile, format!("/m/{}.flac", t.id), Codec::Flac);
        src.quality_score = score::FAKE_LOSSLESS;
        lib.add_source(&src).unwrap();
        lib.set_active_source(t.id).unwrap();
    }

    // User already dismissed upgrading track 1 («Оставить как есть»).
    let mut dismissed_t1 = WishlistItem::new(WishlistStatus::Dismissed, Worker::now());
    dismissed_t1.scope = WishlistScope::Track;
    dismissed_t1.origin = WishlistOrigin::Upgrade;
    dismissed_t1.track_id = Some(t1.id);
    dismissed_t1.release_id = Some(rel.id);
    lib.put_wishlist_item(&dismissed_t1).unwrap();

    // Only track 2 remains eligible -> must create a Track upgrade for track 2,
    // NOT an Album upgrade pulling dismissed track 1 back in.
    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    let created = w.upgrade_new(v::UpgradeBar::Lossless).expect("track 2 candidate");
    assert_eq!(created.scope, WishlistScope::Track);
    assert_eq!(created.track_id, Some(t2.id));

    // Now suppose an album upgrade is dismissed while track 2 has a waiting track upgrade:
    // dismissing the album upgrade must also dismiss the child track upgrade.
    let mut album_item = WishlistItem::new(WishlistStatus::Confirm, Worker::now());
    album_item.scope = WishlistScope::Album;
    album_item.origin = WishlistOrigin::Upgrade;
    album_item.release_id = Some(rel.id);
    album_item.title = Some(rel.title.clone());
    lib.put_wishlist_item(&album_item).unwrap();

    w.set_item(created.id, |i| i.status = WishlistStatus::NoTorrent);
    assert!(w.upgrade_kept(album_item.id));
    assert_eq!(lib.get_wishlist_item(album_item.id).unwrap().unwrap().status, WishlistStatus::Dismissed);
    assert_eq!(
        lib.get_wishlist_item(created.id).unwrap().unwrap().status,
        WishlistStatus::Dismissed,
        "dismissing album upgrade must also dismiss waiting child track upgrades"
    );
}

#[test]
fn repeated_non_improving_downloads_over_lossless_retire_background_upgrade() {
    let lib = nikgob_library::Library::open_in_memory().unwrap();
    let track = lib
        .upsert_track(&Track::new("прости я не знаю", ArtistCredit::single("Серега Пират", None)))
        .unwrap();
    let mut src = nikgob_core::model::Source::new(track.id, SourceKind::LocalFile, "/m/06.flac", Codec::Flac);
    src.quality_score = score::FAKE_LOSSLESS;
    lib.add_source(&src).unwrap();
    lib.set_active_source(track.id).unwrap();

    let mut item = WishlistItem::new(WishlistStatus::Downloading, Worker::now());
    item.origin = WishlistOrigin::Upgrade;
    item.track_id = Some(track.id);
    item.artist = Some("Серега Пират".into());
    item.title = Some("прости я не знаю".into());
    item.attempts = 3;
    lib.put_wishlist_item(&item).unwrap();

    let (mut w, _in_rx, _dir) = test_worker(lib.clone(), v::Prefs::default());
    let dup_q = QualityWords::Label { codec: Codec::Flac, bitrate_kbps: None, check: None };

    // 1st non-improving download: permanently records offer key and backs off exponentially.
    let before = Worker::now();
    w.streaming.wish.offer_keys.insert(item.id, "soulseek:peer1\\06.flac".into());
    w.streaming.wish.upgrade_dups.insert(item.id, dup_q.clone());
    w.upgrade_settle(&item);
    let after_first = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(after_first.status, WishlistStatus::NoTorrent);
    assert!(
        after_first.next_try_at.is_some_and(|at| at >= before + 27 * 86_400_000),
        "attempts=3 backs off to 28 days"
    );
    let rejected_key = format!("{REJECTED_OFFER_KEY}:t{}:soulseek:peer1\\06.flac", track.id);
    assert!(lib.cache_get(&rejected_key).unwrap().is_some(), "non-improving offer remembered permanently");

    // 2nd non-improving download over existing lossless file: retires background upgrade.
    w.set_item(item.id, |i| i.status = WishlistStatus::Downloading);
    let item2 = lib.get_wishlist_item(item.id).unwrap().unwrap();
    w.streaming.wish.offer_keys.insert(item.id, "soulseek:peer2\\06.flac".into());
    w.streaming.wish.upgrade_dups.insert(item.id, dup_q);
    w.upgrade_settle(&item2);
    let retired = lib.get_wishlist_item(item.id).unwrap().unwrap();
    assert_eq!(retired.status, WishlistStatus::Dismissed);
    assert_eq!(retired.next_try_at, None);
}
