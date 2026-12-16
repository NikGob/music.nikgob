use super::*;

#[test]
fn russian_counts() {
    assert_eq!(group_in(Locale::Ru, 1240), "1\u{a0}240");
    assert_eq!(group_in(Locale::Ru, 999), "999");
    assert_eq!(group_in(Locale::Ru, 1_000_000), "1\u{a0}000\u{a0}000");
    assert_eq!(plural(1, "a", "b", "c"), "a");
    assert_eq!(plural(3, "a", "b", "c"), "b");
    assert_eq!(plural(11, "a", "b", "c"), "c");
    assert_eq!(plural(22, "a", "b", "c"), "b");
    let c = Counts {
        new_plays: 1240,
        new_likes: 312,
        new_playlists: 9,
        ..Counts::default()
    };
    assert_eq!(
        summary_in(Locale::Ru, &c),
        "Импорт: 1\u{a0}240 прослушиваний, 312 лайков, 9 плейлистов"
    );
    assert_eq!(
        summary_in(Locale::En, &c),
        "Import: 1,240 plays, 312 likes, 9 playlists"
    );
    assert_eq!(
        summary_in(Locale::Ru, &Counts { likes: 3, ..Counts::default() }),
        "Импорт: ничего нового — всё уже было"
    );
    let after_login = Counts {
        plays: 3,
        new_plays: 3,
        likes: 3,
        new_likes: 0,
        playlists: 2,
        new_playlists: 2,
        ..Counts::default()
    };
    assert_eq!(
        summary_in(Locale::Ru, &after_login),
        "Импорт: 3 прослушивания, 2 плейлиста · лайки уже здесь (3)"
    );
    assert_eq!(fmt_import_counts_in(Locale::Ru, 0, 0, 0, 0), "ничего");
    let saved = Counts { plays: 9, new_plays: 9, saved: 21, new_saved: 21, ..Counts::default() };
    assert_eq!(summary_in(Locale::Ru, &saved), "Импорт: 9 прослушиваний, 21 песня медиатеки");
    let skipped = Counts { new_plays: 5, plays: 5, skipped_playlists: 2, ..Counts::default() };
    assert_eq!(
        summary_in(Locale::Ru, &skipped),
        "Импорт: 5 прослушиваний · пропущено 2 плейлиста не с музыкой"
    );
    let one = Counts { plays: 5, skipped_playlists: 1, ..Counts::default() };
    assert_eq!(
        summary_in(Locale::Ru, &one),
        "Импорт: ничего нового — всё уже было · пропущен 1 плейлист не с музыкой"
    );
    let only = Counts { skipped_playlists: 5, ..Counts::default() };
    assert_eq!(
        summary_in(Locale::Ru, &only),
        "Импорт: ничего не нашлось · пропущено 5 плейлистов не с музыкой"
    );
}

/// What a running import says it does is data: the same job says it in
/// the language of the moment it is shown.
#[test]
fn a_progress_line_is_worded_when_it_is_shown() {
    assert_eq!(Step::Preparing.words_in(Locale::Ru), "Подготовка…");
    assert_eq!(Step::Preparing.words_in(Locale::En), "Preparing…");
    assert_eq!(Step::Likes.words_in(Locale::En), "Likes…");
    assert_eq!(Step::YtTitles { count: 1200 }.words_in(Locale::Ru), "Узнаю названия в YouTube Music: 1\u{a0}200");
    assert_eq!(
        Step::PlaylistsOf { done: 2, all: 5 }.words_in(Locale::Ru),
        "Плейлисты: 2 из 5"
    );
    assert_eq!(
        Step::PlaylistSongs { done: 10, all: 1200 }.words_in(Locale::Ru),
        "Ищу песни плейлистов: 10 из 1\u{a0}200"
    );
    assert_eq!(
        Step::History { done: 1200, all: 3400 }.words_in(Locale::En),
        "History: 1,200 of 3,400"
    );
    let counts = Counts { plays: 3, likes: 1, ..Counts::default() };
    assert_eq!(Step::Imported { counts }.words_in(Locale::Ru), "Импорт: 3 прослушивания, 1 лайк");
    assert_eq!(Step::Imported { counts }.words_in(Locale::En), "Import: 3 plays, 1 like");
}

#[test]
fn playlists_of_plain_videos_are_not_music() {
    let item = |id: &str| Item {
        service: Service::Youtube,
        id: Some(id.to_owned()),
        title: String::new(),
        artist: String::new(),
        featured: Vec::new(),
        album: None,
    };
    let set = |ids: &[&str]| ids.iter().map(|s| (*s).to_owned()).collect::<HashSet<String>>();
    let music = set(&["m1", "m2"]);
    let plain = set(&["p1", "p2", "p3", "p4", "p5", "p6", "p7", "m2"]);
    let mut full = HashMap::new();
    for (id, kind) in [("s1", TrackKind::Song), ("v1", TrackKind::Video), ("e1", TrackKind::Upload), ("p1", TrackKind::Song)] {
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), id);
        t.kind = kind;
        full.insert(id.to_owned(), t);
    }
    let is = |id: &str| is_music(id, &music, &plain, &full);
    assert_eq!(is("m1"), Some(true));
    assert_eq!(is("m2"), Some(true), "played in YouTube Music beats a plain watch");
    assert_eq!(is("p1"), Some(false), "watched on plain YouTube beats the look-up");
    assert_eq!(is("s1"), Some(true));
    assert_eq!(is("v1"), Some(true), "a clip");
    assert_eq!(is("e1"), Some(false));
    assert_eq!(is("x1"), None);

    let list = |ids: &[&str]| ids.iter().map(|id| item(id)).collect::<Vec<_>>();
    let keep = |ids: &[&str], optimistic| music_playlist(&list(ids), is, optimistic);
    // 3 of 10 known are music: 30% is enough; 2 of 8 is not.
    assert!(keep(&["m1", "s1", "v1", "p1", "p2", "p3", "p4", "p5", "p6", "p7"], false));
    assert!(!keep(&["m1", "s1", "p1", "p2", "p3", "p4", "p5", "e1"], false));
    // Unknown videos do not count, unless optimistic (then as music).
    assert!(!keep(&["p1", "p2", "p3", "x1", "x2"], false));
    assert!(keep(&["p1", "p2", "p3", "x1", "x2"], true));
    assert!(!keep(&["p1", "p2", "p3", "x1"], true));
    // Nothing known: kept.
    assert!(keep(&["x1", "x2"], false));
}

struct StubYt {
    tracks_map: HashMap<String, Result<Option<StreamTrack>, StreamError>>,
    my_playlists_resp: std::sync::Mutex<Vec<Result<Vec<StreamPlaylist>, StreamError>>>,
    playlists_map: HashMap<String, Result<StreamPlaylist, StreamError>>,
    playlist_calls: std::sync::Mutex<Vec<String>>,
}

impl StubYt {
    fn new() -> Self {
        Self {
            tracks_map: HashMap::new(),
            my_playlists_resp: std::sync::Mutex::new(Vec::new()),
            playlists_map: HashMap::new(),
            playlist_calls: std::sync::Mutex::new(Vec::new()),
        }
    }
}

impl StreamService for StubYt {
    fn service(&self) -> Service {
        Service::Youtube
    }
    fn account(&self) -> nikgob_core::streaming::Account {
        nikgob_core::streaming::Account::LoggedIn {
            name: "Test".into(),
            premium: None,
            audio: true,
        }
    }
    fn login(&self, _input: nikgob_core::streaming::LoginInput) -> nikgob_core::streaming::BoxFuture<'_, Result<(), StreamError>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn logout(&self) {}
    fn search(&self, _query: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<nikgob_core::streaming::StreamSearch, StreamError>> {
        Box::pin(std::future::ready(Ok(nikgob_core::streaming::StreamSearch::default())))
    }
    fn track(&self, _id: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<StreamTrack, StreamError>> {
        // Simulate `music_details` failing on UGC uploads.
        Box::pin(std::future::ready(Err(StreamError::Parse("no music details".into()))))
    }
    fn tracks(&self, ids: &[String]) -> nikgob_core::streaming::BoxFuture<'_, Result<Vec<Option<StreamTrack>>, StreamError>> {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            match self.tracks_map.get(id) {
                Some(Ok(t)) => out.push(t.clone()),
                Some(Err(e)) => return Box::pin(std::future::ready(Err(e.clone()))),
                None => out.push(None),
            }
        }
        Box::pin(std::future::ready(Ok(out)))
    }
    fn album(&self, _id: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<nikgob_core::streaming::StreamAlbum, StreamError>> {
        Box::pin(std::future::ready(Err(StreamError::Unavailable)))
    }
    fn artist(&self, _id: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<nikgob_core::streaming::StreamArtist, StreamError>> {
        Box::pin(std::future::ready(Err(StreamError::Unavailable)))
    }
    fn playlist(&self, id: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<StreamPlaylist, StreamError>> {
        self.playlist_calls.lock().unwrap().push(id.to_owned());
        let r = self
            .playlists_map
            .get(id)
            .cloned()
            .unwrap_or(Err(StreamError::Unavailable));
        Box::pin(std::future::ready(r))
    }
    fn find_isrc(&self, _isrc: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<Option<StreamTrack>, StreamError>> {
        Box::pin(std::future::ready(Ok(None)))
    }
    fn liked(&self) -> nikgob_core::streaming::BoxFuture<'_, Result<Vec<StreamTrack>, StreamError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }
    fn set_liked(&self, _id: &str, _liked: bool) -> nikgob_core::streaming::BoxFuture<'_, Result<(), StreamError>> {
        Box::pin(std::future::ready(Ok(())))
    }
    fn my_playlists(&self) -> nikgob_core::streaming::BoxFuture<'_, Result<Vec<StreamPlaylist>, StreamError>> {
        let mut q = self.my_playlists_resp.lock().unwrap();
        let r = if q.is_empty() { Ok(Vec::new()) } else { q.remove(0) };
        Box::pin(std::future::ready(r))
    }
    fn create_playlist(&self, _name: &str) -> nikgob_core::streaming::BoxFuture<'_, Result<String, StreamError>> {
        Box::pin(std::future::ready(Err(StreamError::Unsupported)))
    }
    fn playlist_edit(
        &self,
        _id: &str,
        _add: &[String],
        _remove: &[String],
    ) -> nikgob_core::streaming::BoxFuture<'_, Result<Option<String>, StreamError>> {
        Box::pin(std::future::ready(Err(StreamError::Unsupported)))
    }
    fn recent(&self) -> nikgob_core::streaming::BoxFuture<'_, Result<Vec<Played>, StreamError>> {
        Box::pin(std::future::ready(Ok(Vec::new())))
    }
    fn open_audio(&self, _id: &str) -> Result<Box<dyn nikgob_core::streaming::AudioStream>, StreamError> {
        Err(StreamError::Unsupported)
    }
    fn save_audio(&self, _id: &str, _dir: &std::path::Path) -> nikgob_core::streaming::BoxFuture<'_, Result<PathBuf, StreamError>> {
        Box::pin(std::future::ready(Err(StreamError::Unsupported)))
    }
    fn web_url(&self, _kind: EntityKind, id: &str) -> String {
        format!("https://music.youtube.com/watch?v={id}")
    }
}

#[test]
fn youtube_lookups_uses_tracks_fallback_and_survives_many_missing_videos() {
    let mut stub = StubYt::new();
    let mut upload_a = StreamTrack::new(RemoteId::new(Service::Youtube, "hk-upload-01"), "Hollow Knight OST - Crossroads");
    upload_a.kind = TrackKind::Video;
    let mut upload_b = StreamTrack::new(RemoteId::new(Service::Youtube, "hk-upload-15"), "Hollow Knight OST - Greenpath");
    upload_b.kind = TrackKind::Video;
    stub.tracks_map.insert("hk-upload-01".into(), Ok(Some(upload_a)));
    stub.tracks_map.insert("hk-upload-15".into(), Ok(Some(upload_b)));
    stub.tracks_map.insert("rate-hit-16".into(), Err(StreamError::RateLimited { retry_after: None }));
    let mut upload_after = StreamTrack::new(RemoteId::new(Service::Youtube, "hk-upload-17"), "After Rate Limit");
    upload_after.kind = TrackKind::Video;
    stub.tracks_map.insert("hk-upload-17".into(), Ok(Some(upload_after)));

    // 12 missing/gone entries (> YT_LOOKUP_FAILS = 10) between upload_a and upload_b
    // must not abort lookup of upload_b; rate-limit must stop before upload_after.
    let mut ids = vec!["hk-upload-01".to_owned()];
    for n in 2..=13 {
        ids.push(format!("missing-vid-{n:02}"));
    }
    ids.push("hk-upload-15".to_owned());
    ids.push("rate-hit-16".to_owned());
    ids.push("hk-upload-17".to_owned());

    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    let found = rt.block_on(youtube_lookups_spaced(Arc::new(stub), ids, Duration::ZERO));
    assert_eq!(found.get("hk-upload-01").map(|t| t.title.as_str()), Some("Hollow Knight OST - Crossroads"));
    assert_eq!(found.get("hk-upload-15").map(|t| t.title.as_str()), Some("Hollow Knight OST - Greenpath"));
    assert!(!found.contains_key("hk-upload-17"), "stops at rate limit");
}

#[test]
fn fetch_service_filters_system_lists_dedups_and_reports_listing_errors() {
    let pl = |id: &str, name: &str| StreamPlaylist {
        id: RemoteId::new(Service::Youtube, id),
        name: name.into(),
        owner: None,
        cover_url: None,
        version: None,
        editable: true,
        total_tracks: None,
        tracks: Vec::new(),
    };
    let mut stub = StubYt::new();
    stub.my_playlists_resp.get_mut().unwrap().push(Ok(vec![
        pl("LM", "Liked Music"),
        pl("SE", "Episodes for Later"),
        pl("WL", "Watch Later"),
        pl("PLost1", "Made in Abyss OST 1"),
        pl("PLost1", "Made in Abyss OST 1"),
        pl("PLost2", "Hollow Knight OST"),
    ]));
    stub.playlists_map.insert("PLost1".into(), Ok(pl("PLost1", "Made in Abyss OST 1")));
    // Empty title from `playlist()` must fall back to the listing's name.
    stub.playlists_map.insert("PLost2".into(), Ok(pl("PLost2", "")));
    let svc = Arc::new(stub);
    let (tx, _rx) = crossbeam_channel::unbounded();
    let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
    let fetched = rt.block_on(fetch_service(1, svc.clone(), tx));
    assert!(fetched.playlists_err.is_none());
    assert_eq!(fetched.missed, 0);
    let names: Vec<(&str, &str)> = fetched.playlists.iter().map(|p| (p.id.id.as_str(), p.name.as_str())).collect();
    assert_eq!(names, [("PLost1", "Made in Abyss OST 1"), ("PLost2", "Hollow Knight OST")]);
    assert_eq!(svc.playlist_calls.lock().unwrap().as_slice(), ["PLost1", "PLost2"]);

    // Error in `my_playlists()` is surfaced rather than silently dropped.
    let mut err_stub = StubYt::new();
    err_stub
        .my_playlists_resp
        .get_mut()
        .unwrap()
        .push(Err(StreamError::Network("timeout".into())));
    let (tx, _rx) = crossbeam_channel::unbounded();
    let failed = rt.block_on(fetch_service(2, Arc::new(err_stub), tx));
    assert!(matches!(failed.playlists_err, Some(StreamError::Network(_))));
    assert!(failed.playlists.is_empty());
}

#[test]
fn store_history_handles_spotify_extended_and_account_data_dedup() {
    let lib = Library::open_in_memory().unwrap();
    let shelf = Shelf::new(lib.match_rows().unwrap());
    let plays = vec![
        Play {
            item: Item {
                service: Service::Spotify,
                id: Some("spTrack001".into()),
                title: "Track One".into(),
                artist: "Artist One".into(),
                featured: Vec::new(),
                album: Some("Album One".into()),
            },
            start_ms: 1_700_000_000_000,
            ms_played: Some(180_000),
            outcome: Outcome::Complete,
            watched: None,
        },
        Play {
            item: Item {
                service: Service::Spotify,
                id: None,
                title: "Account Song".into(),
                artist: "Account Band".into(),
                featured: Vec::new(),
                album: None,
            },
            start_ms: 1_700_000_200_000,
            ms_played: Some(10_000),
            outcome: Outcome::Skip,
            watched: None,
        },
    ];
    let full = HashMap::new();
    let added = store_history(&lib, &plays, &full, &shelf, &|_| {}).unwrap();
    assert_eq!(added, 2);
    assert_eq!(lib.count_events().unwrap(), 4);
    // Re-importing the exact same plays is idempotent.
    let again = store_history(&lib, &plays, &full, &shelf, &|_| {}).unwrap();
    assert_eq!(again, 0);
    assert_eq!(lib.count_events().unwrap(), 4);
}

#[test]
fn preview_and_selective_options_filter_sections_accurately() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("YourLibrary.json"),
        r#"{"tracks":[{"artist":"A","album":"Al","track":"T1","uri":"spotify:track:sp1"}]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Playlist1.json"),
        r#"{"playlists":[
            {"name":"First","items":[{"track":{"trackName":"S1","artistName":"A","trackUri":"spotify:track:sp1"}}]},
            {"name":"Second","items":[{"track":{"trackName":"S2","artistName":"B","trackUri":"spotify:track:sp2"}}]}
        ]}"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("StreamingHistory_music_0.json"),
        r#"[{"endTime":"2024-01-01 12:00","artistName":"A","trackName":"T1","msPlayed":180000}]"#,
    )
    .unwrap();

    let lib = Library::open_in_memory().unwrap();
    let preview = build_export_preview(dir.path().to_path_buf(), &lib, Locale::Ru);
    assert!(preview.error.is_none());
    assert_eq!(preview.services, vec![Service::Spotify]);
    assert_eq!(preview.music_plays, 1);
    assert_eq!(preview.likes, 1);
    assert_eq!(preview.playlists.len(), 2);
    assert_eq!(preview.playlists[0].name, "First");
    assert_eq!(preview.playlists[1].name, "Second");

    let mut data = export::read_export(dir.path(), true, Locale::Ru).unwrap();
    let _ = classify_export(&lib, &mut data);
    apply_import_options(
        &mut data,
        &v::ExportImportOptions {
            import_history: false,
            import_likes: true,
            import_saved: false,
            selected_playlists: Some(vec![1]),
            queue_wishlist: false,
        },
    );
    assert!(data.plays.is_empty());
    assert_eq!(data.likes.len(), 1);
    assert_eq!(data.playlists.len(), 1);
    assert_eq!(data.playlists[0].name, "Second");
}

/// A look at a real export: `NIKGOB_TAKEOUT=<folder or .zip>` (read-only;
/// optionally pass `NIKGOB_TAKEOUT_DB=<path to backup library.db>` to test
/// classification against a library snapshot without mutating the live DB).
#[test]
#[ignore = "needs NIKGOB_TAKEOUT"]
fn real_takeout() {
    let Some(src) = std::env::var_os("NIKGOB_TAKEOUT") else { return };
    let src_path = PathBuf::from(&src);
    let dir = tempfile::tempdir().unwrap();
    let input = if src_path.is_file() {
        src_path.clone()
    } else {
        for e in std::fs::read_dir(&src_path).unwrap().filter_map(Result::ok) {
            let name = e.file_name().to_string_lossy().into_owned();
            let ext = name.rsplit_once('.').map(|(_, x)| x.to_lowercase()).unwrap_or_default();
            if e.path().is_file() && (ext == "csv" || ext == "html" || !name.contains('.')) {
                std::fs::copy(e.path(), dir.path().join(&name)).unwrap();
            }
        }
        dir.path().to_path_buf()
    };
    let lib = match std::env::var_os("NIKGOB_TAKEOUT_DB") {
        Some(db) => {
            let copy = dir.path().join("snapshot.db");
            std::fs::copy(&db, &copy).unwrap();
            Library::open(&copy).unwrap()
        }
        None => Library::open_in_memory().unwrap(),
    };
    let t = Instant::now();
    let preview = build_export_preview(input.clone(), &lib, nikgob_core::i18n::Locale::Ru);
    let preview_took = t.elapsed();
    println!(
        "preview in {preview_took:?}: err={:?}, services={:?}, files={}, total_plays={}, music_plays={}, likes={}, saved={}, playlists={}, skipped_playlists={}, problems={:?}",
        preview.error,
        preview.services,
        preview.files,
        preview.total_plays,
        preview.music_plays,
        preview.likes,
        preview.saved,
        preview.playlists.len(),
        preview.skipped_playlists,
        preview.problems,
    );
    for p in &preview.playlists {
        println!("  kept playlist [{}]: «{}» ({:?}, {} tracks)", p.index, p.name, p.service, p.tracks);
    }

    let t2 = Instant::now();
    let data = export::read_export(&input, true, nikgob_core::i18n::Locale::Ru).unwrap();
    let took = t2.elapsed();
    let (first, last) = data.plays.iter().fold((i64::MAX, i64::MIN), |(a, b), p| {
        (a.min(p.start_ms), b.max(p.start_ms))
    });
    let day = |ms: i64| jiff::Timestamp::from_millisecond(ms).unwrap().to_string();
    println!("read_export in {took:?}; files ({}): {:?}", data.files.len(), data.files);
    if !data.plays.is_empty() {
        println!(
            "plays {} ({} .. {}), with no title {}, with no channel {}",
            data.plays.len(),
            day(first),
            day(last),
            data.plays.iter().filter(|p| p.item.title.is_empty()).count(),
            data.plays.iter().filter(|p| p.item.artist.is_empty()).count()
        );
    }
    println!("plain YouTube videos {}, likes {}, saved {}", data.plain_watched.len(), data.likes.len(), data.saved.len());
}
