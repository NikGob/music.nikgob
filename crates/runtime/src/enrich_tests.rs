use std::sync::atomic::{AtomicUsize, Ordering};

use nikgob_core::model::{Artist, ArtistCredit, Codec, Source, SourceKind, Track};
use nikgob_metadata::{Http, MetadataConfig, RateLimits, RetryPolicy};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

use super::*;

const NO_WAIT: Pace = Pace {
    start: Duration::ZERO,
    between: Duration::ZERO,
};

#[tokio::test]
async fn suspended_library_pass_waits_for_permission_and_stops_on_shutdown() {
    let (ready, rx) = tokio::sync::watch::channel(false);
    let (tx, mut started) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(run_when_ready(rx, async move {
        let _ = tx.send(());
        std::future::pending::<()>().await;
    }));
    tokio::task::yield_now().await;
    assert!(matches!(started.try_recv(), Err(tokio::sync::oneshot::error::TryRecvError::Empty)));
    ready.send(true).unwrap();
    tokio::time::timeout(Duration::from_secs(2), started).await.unwrap().unwrap();
    drop(ready);
    tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
}

fn http() -> Http {
    Http::new(&MetadataConfig::new("tests@example.invalid"))
        .unwrap()
        .with_rate_limits(RateLimits::unlimited())
        .with_retry_policy(RetryPolicy {
            max_attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
        })
}

async fn metadata(server: &MockServer) -> Metadata {
    let mut meta = Metadata::new(&MetadataConfig::new("tests@example.invalid")).unwrap();
    meta.lrclib = Lrclib::with_base_url(http(), &server.uri()).unwrap();
    meta.lyricsplus = nikgob_metadata::LyricsPlus::with_base_url(http(), &server.uri()).unwrap();
    meta.lrcred = nikgob_metadata::LrcRed::with_base_url(http(), &server.uri()).unwrap();
    meta.deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    meta.betterlyrics = nikgob_metadata::BetterLyrics::with_base_urls(http(), &server.uri(), &server.uri()).unwrap();
    Mock::given(path("/search/track")).respond_with(json(r#"{"data":[]}"#)).mount(server).await;
    meta
}

fn json(body: &str) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_raw(body.as_bytes().to_vec(), "application/json")
}

fn library_track(lib: &Library, artist: &str, title: &str) -> (Artist, Track) {
    let a = lib.upsert_artist(&Artist::new(artist)).unwrap();
    let mut t = Track::new(title, ArtistCredit::single(artist, Some(a.id)));
    t.duration_ms = Some(285_000);
    let t = lib.upsert_track(&t).unwrap();
    lib.add_source(
        &Source::new(t.id, SourceKind::LocalFile, format!("/nonexistent/{title}.flac"), Codec::Flac)
            .with_quality(false),
    )
    .unwrap();
    (a, t)
}

const LRC_HIT: &str = r#"{"id": 1, "trackName": "Группа крови", "artistName": "Кино",
    "duration": 285, "instrumental": false, "plainLyrics": "Тёплое место",
    "syncedLyrics": "[00:12.00]Тёплое место"}"#;

#[tokio::test]
async fn lyrics_are_fetched_cached_and_misses_are_remembered() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/get"))
        .and(query_param("track_name", "Группа крови"))
        .respond_with(json(LRC_HIT))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/get"))
        .respond_with(ResponseTemplate::new(404).set_body_raw(r#"{"code":404}"#, "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/search"))
        .respond_with(json("[]"))
        .mount(&server)
        .await;
    let lrclib = Lrclib::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (_, hit) = library_track(&lib, "Кино", "Группа крови");
    let (_, miss) = library_track(&lib, "Кино", "Нет такой песни");

    let row = lib.get_track_row(hit.id).unwrap().unwrap();
    let st = fetch_and_store(&lrclib, &lib, &row).await.unwrap();
    assert_eq!(st.synced.as_deref(), Some("[00:12.00]Тёплое место"));
    assert_eq!(lib.lyrics(hit.id).unwrap().unwrap().plain.as_deref(), Some("Тёплое место"));

    let row = lib.get_track_row(miss.id).unwrap().unwrap();
    let st = fetch_and_store(&lrclib, &lib, &row).await.unwrap();
    assert!(st.is_miss());
    assert!(lib.lyrics(miss.id).unwrap().unwrap().is_miss());

    // Lyrics stored earlier stay when LRCLIB has none now (asked again).
    lib.put_lyrics(miss.id, Some("[00:01.00]Было"), None, false).unwrap();
    assert!(fetch_and_store(&lrclib, &lib, &row).await.unwrap().is_miss());
    assert_eq!(lib.lyrics(miss.id).unwrap().unwrap().synced.as_deref(), Some("[00:01.00]Было"));
}

#[tokio::test]
async fn server_errors_are_not_cached_as_misses_and_stop_the_backfill() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502).set_body_raw("bad gateway", "text/plain"))
        .mount(&server)
        .await;
    let lrclib = Lrclib::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let tracks: Vec<_> = (0..6)
        .map(|i| library_track(&lib, "Кино", &format!("Песня {i}")).1)
        .collect();
    let row = lib.get_track_row(tracks[0].id).unwrap().unwrap();
    assert!(fetch_and_store(&lrclib, &lib, &row).await.is_err());

    backfill_lyrics(metadata(&server).await, lib.clone(), PathBuf::from("/nonexistent"), NO_WAIT, crossbeam_channel::unbounded().0, false).await;
    for t in &tracks {
        assert!(lib.lyrics(t.id).unwrap().is_none(), "outage must not leave misses");
    }
    // Gave up after a few consecutive failures instead of hammering every track.
    let requests = server.received_requests().await.unwrap().len();
    assert!(requests < tracks.len() * 3, "{requests} requests");
}

#[tokio::test]
async fn network_failure_is_not_cached() {
    let lib = Library::open_in_memory().unwrap();
    let (_, t) = library_track(&lib, "Кино", "Группа крови");
    // Nothing listens on this port.
    let lrclib = Lrclib::with_base_url(http(), "http://127.0.0.1:9/").unwrap();
    let row = lib.get_track_row(t.id).unwrap().unwrap();
    assert!(fetch_and_store(&lrclib, &lib, &row).await.is_err());
    assert!(lib.lyrics(t.id).unwrap().is_none());
}

#[tokio::test]
async fn backfill_covers_every_track_once_and_stops() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/get"))
        .and(query_param("track_name", "Группа крови"))
        .respond_with(json(LRC_HIT))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/get"))
        .respond_with(ResponseTemplate::new(404).set_body_raw(r#"{"code":404}"#, "application/json"))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/search"))
        .respond_with(json("[]"))
        .mount(&server)
        .await;
    let lib = Library::open_in_memory().unwrap();
    let (_, a) = library_track(&lib, "Кино", "Группа крови");
    let (_, b) = library_track(&lib, "Кино", "Нет такой песни");

    backfill_lyrics(metadata(&server).await, lib.clone(), PathBuf::from("/nonexistent"), NO_WAIT, crossbeam_channel::unbounded().0, false).await;
    assert!(!lib.lyrics(a.id).unwrap().unwrap().is_miss());
    assert!(lib.lyrics(b.id).unwrap().unwrap().is_miss());
    assert!(lib.tracks_needing_lyrics(now_ms() - LYRICS_RETRY_MS, 10).unwrap().is_empty());
}

#[tokio::test]
async fn photos_are_downloaded_once_and_misses_recorded() {
    let server = MockServer::start().await;
    let body = |name: &str, pic: &str| {
        format!(
            r#"{{"data": [{{"id": 1, "name": "{name}", "nb_fan": 10, "picture_xl": "{}/img/{pic}.jpg"}}]}}"#,
            server.uri()
        )
    };
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .and(query_param("q", "Кино"))
        .respond_with(json(&body("Кино", "kino")))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/track"))
        .respond_with(json(r#"{"data": []}"#))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .respond_with(json(r#"{"data": []}"#))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/artist/1/albums"))
        .respond_with(json(r#"{"data": [{"id": 5, "title": "Группа крови"}]}"#))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/artist/1/top"))
        .respond_with(json(r#"{"data": []}"#))
        .mount(&server)
        .await;
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3];
    Mock::given(method("GET"))
        .and(path("/img/kino.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.clone(), "image/jpeg"))
        .expect(1)
        .mount(&server)
        .await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (kino, _) = library_track(&lib, "Кино", "Группа крови");
    let (nobody, _) = library_track(&lib, "Никто Неизвестный", "x");
    let dir = tempfile::tempdir().unwrap();

    let saved = Arc::new(AtomicUsize::new(0));
    let counter = saved.clone();
    run_photos(
        deezer.clone(),
        After::default(),
        lib.clone(),
        dir.path().to_owned(),
        now_ms(),
        Arc::default(),
        NO_WAIT,
        move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        },
    )
    .await;

    assert_eq!(saved.load(Ordering::SeqCst), 1);
    let stored = lib.artist_photo(kino.id).unwrap().expect("photo path");
    assert_eq!(std::fs::read(&stored).unwrap(), jpeg);
    assert!(stored.starts_with(&dir.path().display().to_string()));
    assert_eq!(lib.artist_photo(nobody.id).unwrap(), None);
    assert!(lib.artist_photo_lookup(nobody.id).unwrap().is_some(), "miss is recorded");

    // A second pass has nothing to do (the mock expects a single download).
    run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms() + 1, Arc::default(), NO_WAIT, |_| {
        panic!("no new photos expected")
    })
    .await;

    // A photo whose file is gone is looked up again.
    std::fs::remove_file(&stored).unwrap();
    assert_eq!(forget_gone_photos(&lib), 1);
    assert_eq!(lib.artist_photo(kino.id).unwrap(), None);
    assert!(lib.artist_photo_due(kino.id, now_ms() - PHOTO_RETRY_MS, 0).unwrap());
}

#[tokio::test]
async fn placeholder_images_and_html_are_not_saved() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .respond_with(json(&format!(
            r#"{{"data": [{{"id": 1, "name": "Кино", "picture_xl": "{}/img/x.jpg"}}]}}"#,
            server.uri()
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/x.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_raw("<html>oops</html>", "text/html"))
        .mount(&server)
        .await;
    for tail in ["albums", "top"] {
        Mock::given(method("GET"))
            .and(path(format!("/artist/1/{tail}")))
            .respond_with(json(r#"{"data": [{"id": 5, "title": "Группа крови"}]}"#))
            .mount(&server)
            .await;
    }
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (kino, _) = library_track(&lib, "Кино", "Группа крови");
    let dir = tempfile::tempdir().unwrap();
    let out = fetch_artist_photo(&deezer, &lib, kino.id, "Кино", dir.path()).await;
    assert_eq!(out, PhotoOutcome::NotFound);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
}

/// Two artists share a name; the photo must come from the one who recorded
/// the local track, or from nobody.
#[tokio::test]
async fn namesakes_get_the_photo_of_the_track_anchored_artist_or_none() {
    let server = MockServer::start().await;
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 9];
    Mock::given(method("GET"))
        .and(path("/search/track"))
        .respond_with(json(
            r#"{"data": [{"id": 1, "title": "Hollow Knight", "duration": 285,
                "artist": {"id": 77, "name": "Christopher Larkin"}}]}"#,
        ))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/artist/77"))
        .respond_with(json(&format!(
            r#"{{"id": 77, "name": "Christopher Larkin", "picture_xl": "{}/img/composer.jpg"}}"#,
            server.uri()
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/img/composer.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.clone(), "image/jpeg"))
        .mount(&server)
        .await;
    // The name search would find a namesake with unrelated records.
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .respond_with(json(&format!(
            r#"{{"data": [{{"id": 5, "name": "Christopher Larkin", "nb_fan": 99,
                "picture_xl": "{}/img/actor.jpg"}}]}}"#,
            server.uri()
        )))
        .mount(&server)
        .await;
    for tail in ["albums", "top"] {
        Mock::given(method("GET"))
            .and(path(format!("/artist/5/{tail}")))
            .respond_with(json(r#"{"data": [{"id": 1, "title": "Unrelated"}]}"#))
            .mount(&server)
            .await;
    }
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (larkin, _) = library_track(&lib, "Christopher Larkin", "Hollow Knight");
    let dir = tempfile::tempdir().unwrap();
    let out = fetch_artist_photo(&deezer, &lib, larkin.id, "Christopher Larkin", dir.path()).await;
    let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
    assert_eq!(std::fs::read(saved).unwrap(), jpeg);

    // Without an anchor (track unknown to Deezer) the namesake is rejected.
    server.reset().await;
    Mock::given(method("GET"))
        .and(path("/search/track"))
        .respond_with(json(r#"{"data": []}"#))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .respond_with(json(&format!(
            r#"{{"data": [{{"id": 5, "name": "Christopher Larkin",
                "picture_xl": "{}/img/actor.jpg"}}]}}"#,
            server.uri()
        )))
        .mount(&server)
        .await;
    for tail in ["albums", "top"] {
        Mock::given(method("GET"))
            .and(path(format!("/artist/5/{tail}")))
            .respond_with(json(r#"{"data": [{"id": 1, "title": "Unrelated"}]}"#))
            .mount(&server)
            .await;
    }
    let dir2 = tempfile::tempdir().unwrap();
    let (fresh, _) = library_track(&lib, "Another Larkin", "Some Local Rip 2");
    let out = fetch_artist_photo(&deezer, &lib, fresh.id, "Christopher Larkin", dir2.path()).await;
    // Not «Deezer has no photo»: asked again by the next session.
    assert_eq!(out, PhotoOutcome::Unverified);
    assert_eq!(lib.artist_photo(fresh.id).unwrap(), None);
    let retry = now_ms() - PHOTO_RETRY_MS;
    assert!(!lib.artist_photo_due(fresh.id, retry, now_ms() - 60_000).unwrap(), "not again this session");
    assert!(lib.artist_photo_due(fresh.id, retry, now_ms() + 1).unwrap(), "again the next one");
}

/// Deezer has no photo of a seiyuu: her MusicBrainz artist (the id her
/// files carry) links a Wikidata item whose Commons picture is hers,
/// and her English alias becomes the name shown beside her own.
#[tokio::test]
async fn a_photo_deezer_lacks_comes_from_wikimedia_through_musicbrainz() {
    const MBID: &str = "0b2f0b5a-0000-4000-8000-000000000001";
    let server = MockServer::start().await;
    for p in ["/search", "/search/track", "/search/artist"] {
        Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
    }
    Mock::given(method("GET"))
        .and(path(format!("/artist/{MBID}")))
        .respond_with(json(&format!(
            r#"{{"id": "{MBID}", "name": "佐宗綾子", "sort-name": "Saso, Ayako", "type": "Person",
                "aliases": [{{"name": "Ayako Saso", "locale": "en", "type": "Artist name", "primary": true}}],
                "relations": [{{"type": "wikidata", "url": {{"resource": "https://www.wikidata.org/wiki/Q11"}}}}]}}"#
        )))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/w/api.php"))
        .respond_with(json(&format!(
            r#"{{"entities": {{"Q11": {{"labels": {{"en": {{"value": "Ayako Saso"}}}},
                "claims": {{"P18": [{{"mainsnak": {{"datavalue": {{"value": "Saso.jpg"}}}}}}],
                            "P434": [{{"mainsnak": {{"datavalue": {{"value": "{MBID}"}}}}}}]}}}}}}}}"#
        )))
        .mount(&server)
        .await;
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 7];
    Mock::given(method("GET"))
        .and(path("/wiki/Special:FilePath/Saso.jpg"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.clone(), "image/jpeg"))
        .mount(&server)
        .await;
    let mut meta = Metadata::new(&MetadataConfig::new("tests@example.invalid")).unwrap();
    meta.deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    meta.musicbrainz = nikgob_metadata::MusicBrainz::with_base_url(http(), &server.uri()).unwrap();
    meta.wikidata =
        nikgob_metadata::Wikidata::with_base_urls(http(), &format!("{}/w/", server.uri()), &format!("{}/wiki/", server.uri()))
            .unwrap();
    let lib = Library::open_in_memory().unwrap();
    let mut saso = Artist::new("佐宗綾子");
    saso.mbid = Some(MBID.into());
    let saso = lib.upsert_artist(&saso).unwrap();
    let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single("佐宗綾子", Some(saso.id)))).unwrap();
    lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "/nonexistent/song.flac", Codec::Flac).with_quality(false)).unwrap();
    let dir = tempfile::tempdir().unwrap();

    // Deezer alone has nothing.
    let alone = fetch_photo(&meta.deezer, &After::default(), &lib, saso.id, "佐宗綾子", dir.path(), &|_| {}).await;
    assert_eq!(alone, PhotoOutcome::NotFound);
    let found = Mutex::new(Vec::new());
    let after = After { meta: Some(meta.clone()), ..After::default() };
    let out = fetch_photo(&meta.deezer, &after, &lib, saso.id, "佐宗綾子", dir.path(), &|f| found.lock().unwrap().push(f)).await;
    let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
    assert_eq!(std::fs::read(saved).unwrap(), jpeg);
    assert_eq!(found.lock().unwrap().as_slice(), [Found::Name(saso.id)]);
    let row = lib.artist_latin(saso.id).unwrap().unwrap();
    assert_eq!((row.name.as_deref(), row.wikidata.as_deref()), (Some("Ayako Saso"), Some("Q11")));
}

/// The artist a photo is looked up for, with its MusicBrainz id, and
/// clients pointed at `server`.
fn tagged(server: &MockServer, name: &str) -> (Metadata, Library, ArtistId) {
    let mut meta = Metadata::new(&MetadataConfig::new("tests@example.invalid")).unwrap();
    meta.deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    meta.musicbrainz = nikgob_metadata::MusicBrainz::with_base_url(http(), &server.uri()).unwrap();
    meta.wikidata =
        nikgob_metadata::Wikidata::with_base_urls(http(), &format!("{}/w/", server.uri()), &format!("{}/wiki/", server.uri()))
            .unwrap();
    let lib = Library::open_in_memory().unwrap();
    let mut a = Artist::new(name);
    a.mbid = Some(TAGGED.into());
    let a = lib.upsert_artist(&a).unwrap();
    let t = lib.upsert_track(&Track::new("Song", ArtistCredit::single(name, Some(a.id)))).unwrap();
    lib.add_source(&Source::new(t.id, SourceKind::LocalFile, "/nonexistent/song.flac", Codec::Flac).with_quality(false)).unwrap();
    (meta, lib, a.id)
}

const TAGGED: &str = "0b2f0b5a-0000-4000-8000-000000000003";

/// A role is known before any photo lookup: MusicBrainz says Character,
/// so Deezer and the rest are never asked and nothing is saved.
#[tokio::test]
async fn a_role_is_settled_before_any_photo_lookup() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(format!("/artist/{TAGGED}")))
        .respond_with(json(&format!(r#"{{"id": "{TAGGED}", "name": "ナナチ", "type": "Character"}}"#)))
        .mount(&server)
        .await;
    let (meta, lib, id) = tagged(&server, "ナナチ");
    let dir = tempfile::tempdir().unwrap();
    let after = After { meta: Some(meta.clone()), ..After::default() };
    let out = fetch_photo(&meta.deezer, &after, &lib, id, "ナナチ", dir.path(), &|_| {}).await;
    assert_eq!(out, PhotoOutcome::NotFound);
    let asked: Vec<String> = server.received_requests().await.unwrap().iter().map(|r| r.url.path().to_owned()).collect();
    assert_eq!(asked, vec![format!("/artist/{TAGGED}")], "only who it is");
    assert!(lib.artist_latin(id).unwrap().unwrap().character);
    assert!(std::fs::read_dir(dir.path()).unwrap().next().is_none());
    assert!(!lib.artist_photo_due(id, 0, now_ms() + 1).unwrap(), "never queued again");
}

/// MusicBrainz busy: who it is cannot be settled, so no photo lookup and
/// nothing recorded.
#[tokio::test]
async fn a_busy_identity_lookup_records_nothing() {
    let server = MockServer::start().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(503)).mount(&server).await;
    let (meta, lib, id) = tagged(&server, "佐宗綾子");
    let dir = tempfile::tempdir().unwrap();
    let after = After { meta: Some(meta.clone()), ..After::default() };
    let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
    assert_eq!(out, PhotoOutcome::Failed);
    assert_eq!(lib.artist_photo_lookup(id).unwrap(), None, "no miss");
    assert_eq!(lib.artist_latin(id).unwrap(), None);
}

/// A recent identity: its Wikidata item is read again for the picture
/// and checked against the MusicBrainz id. Wikidata busy: asked again by
/// the next session, not a miss of days. An item that names another
/// MusicBrainz artist: no photo.
#[tokio::test]
async fn a_cached_wikidata_item_is_checked_and_a_busy_one_is_no_miss() {
    let server = MockServer::start().await;
    for p in ["/search/track", "/search/artist"] {
        Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
    }
    Mock::given(method("GET")).and(path("/w/api.php")).respond_with(ResponseTemplate::new(503)).mount(&server).await;
    let (meta, lib, id) = tagged(&server, "佐宗綾子");
    let known = nikgob_library::LatinFound {
        mbid: Some(TAGGED.into()),
        wikidata: Some("Q11".into()),
        complete: true,
        ..nikgob_library::LatinFound::default()
    };
    lib.set_artist_latin(id, &known).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let after = After { meta: Some(meta.clone()), ..After::default() };
    let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
    assert_eq!(out, PhotoOutcome::Unverified);
    assert!(!lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, now_ms() - 60_000).unwrap(), "not again this session");
    assert!(lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, now_ms() + 1).unwrap(), "again the next one");

    server.reset().await;
    for p in ["/search/track", "/search/artist"] {
        Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
    }
    Mock::given(method("GET"))
        .and(path("/w/api.php"))
        .respond_with(json(
            r#"{"entities": {"Q11": {"claims": {
                "P18": [{"mainsnak": {"datavalue": {"value": "Someone.jpg"}}}],
                "P434": [{"mainsnak": {"datavalue": {"value": "0b2f0b5a-0000-4000-8000-000000000009"}}}]}}}}"#,
        ))
        .mount(&server)
        .await;
    let after = After { meta: Some(meta.clone()), ..After::default() };
    let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
    assert_eq!(out, PhotoOutcome::NotFound);
    let asked = server.received_requests().await.unwrap();
    assert!(asked.iter().all(|r| !r.url.path().contains("FilePath")), "another artist's picture is not fetched");
}

/// The searches and pages of a Deezer artist `id` called `name`, with
/// a picture and `titles` as its albums and top tracks.
async fn deezer_artist(server: &MockServer, id: u64, name: &str, titles: &str) {
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .and(query_param("q", name))
        .respond_with(json(&format!(
            r#"{{"data": [{{"id": {id}, "name": "{name}", "nb_fan": 9, "picture_xl": "{}/img/{id}.jpg"}}]}}"#,
            server.uri()
        )))
        .mount(server)
        .await;
    for tail in ["albums", "top"] {
        Mock::given(method("GET"))
            .and(path(format!("/artist/{id}/{tail}")))
            .respond_with(json(&format!(r#"{{"data": [{{"id": 5, "title": "{titles}"}}]}}"#)))
            .mount(server)
            .await;
    }
}

async fn picture(server: &MockServer, id: u64, jpeg: &[u8]) {
    Mock::given(method("GET"))
        .and(path(format!("/img/{id}.jpg")))
        .respond_with(ResponseTemplate::new(200).set_body_raw(jpeg.to_vec(), "image/jpeg"))
        .mount(server)
        .await;
}

async fn empty_searches(server: &MockServer) {
    for p in ["/search/track", "/search/artist"] {
        Mock::given(method("GET")).and(path(p)).respond_with(json(r#"{"data": []}"#)).mount(server).await;
    }
}

/// A picture the CDN answers 404 for is not «Deezer has no photo»: it
/// is asked again after a day, not for two weeks, and not by the next
/// session either.
#[tokio::test]
async fn a_404_picture_is_asked_again_later_not_every_session() {
    let server = MockServer::start().await;
    deezer_artist(&server, 1, "Кино", "Группа крови").await;
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (kino, _) = library_track(&lib, "Кино", "Группа крови");
    let dir = tempfile::tempdir().unwrap();
    let out = fetch_artist_photo(&deezer, &lib, kino.id, "Кино", dir.path()).await;
    assert_eq!(out, PhotoOutcome::Later);
    let retry = now_ms() - PHOTO_RETRY_MS;
    assert!(!lib.artist_photo_due(kino.id, retry, now_ms() + 1).unwrap(), "not by the next session");
    // The next session's run asks Deezer nothing.
    server.reset().await;
    run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms() + 1, Arc::default(), NO_WAIT, |_| {
        panic!("no photo expected")
    })
    .await;
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// The track anchors meet a 404 and the name search finds nobody:
/// not proved absent, so no miss of days.
#[tokio::test]
async fn an_anchor_404_with_nothing_found_is_no_miss() {
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/search/artist")).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (a, _) = library_track(&lib, "Кино", "Группа крови");
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, "Кино", dir.path()).await, PhotoOutcome::Later);
}

/// Deezer knows the artist only by the Latin name the app found for
/// it: that name is asked, and the photo is still proved by a title.
#[tokio::test]
async fn the_latin_name_is_asked_when_the_own_one_finds_nothing() {
    let server = MockServer::start().await;
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 4];
    deezer_artist(&server, 3, "Yoshiaki Fujisawa", "ギレーヌと二人きり").await;
    picture(&server, 3, &jpeg).await;
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (a, _) = library_track(&lib, "藤澤慶昌", "ギレーヌと二人きり");
    let latin = nikgob_library::LatinFound {
        name: Some("Yoshiaki Fujisawa".into()),
        source: "musicbrainz".into(),
        complete: true,
        ..nikgob_library::LatinFound::default()
    };
    lib.set_artist_latin(a.id, &latin).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let out = fetch_artist_photo(&deezer, &lib, a.id, "藤澤慶昌", dir.path()).await;
    let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
    assert_eq!(std::fs::read(saved).unwrap(), jpeg);
}

/// A romaji reading is a guess, not the artist: Deezer is never asked
/// by it.
#[tokio::test]
async fn a_romaji_guess_is_never_asked() {
    let server = MockServer::start().await;
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (a, _) = library_track(&lib, "ふじさわ", "ギレーヌと二人きり");
    let guess = nikgob_library::LatinFound {
        name: Some("Fujisawa".into()),
        source: ROMAJI.into(),
        complete: true,
        ..nikgob_library::LatinFound::default()
    };
    lib.set_artist_latin(a.id, &guess).unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, "ふじさわ", dir.path()).await, PhotoOutcome::NotFound);
    let asked = server.received_requests().await.unwrap();
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|r| !r.url.query().unwrap_or("").contains("Fujisawa")), "asked by the guess");
}

/// The Latin name's lookup runs out of time: nothing is proved absent,
/// so neither the own name's «no such artist» nor its «unverified
/// namesake» is recorded; the artist is asked again later.
#[tokio::test]
async fn a_slow_latin_lookup_is_no_answer() {
    let server = MockServer::start().await;
    deezer_artist(&server, 4, "藤澤慶昌", "『無職転生』 オリジナル･サウンドトラック").await;
    for latin in ["Yoshiaki Fujisawa", "Takahiro Eguchi"] {
        Mock::given(method("GET"))
            .and(path("/search/artist"))
            .and(query_param("q", latin))
            .respond_with(json(r#"{"data": []}"#).set_delay(NAME_BUDGET * 3))
            .mount(&server)
            .await;
    }
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    for (own, latin) in [("藤澤慶昌", "Yoshiaki Fujisawa"), ("江口孝宏", "Takahiro Eguchi")] {
        let (a, _) = library_track(&lib, own, "ギレーヌと二人きり");
        let found = nikgob_library::LatinFound {
            name: Some(latin.into()),
            source: "musicbrainz".into(),
            complete: true,
            ..nikgob_library::LatinFound::default()
        };
        lib.set_artist_latin(a.id, &found).unwrap();
        assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, own, dir.path()).await, PhotoOutcome::Later, "{own}");
    }
}

/// A Deezer artist the library linked by itself (a discography's only
/// hit of the name) proves nothing: its photo needs the titles like any
/// other candidate.
#[tokio::test]
async fn a_linked_deezer_artist_needs_the_same_proof() {
    let server = MockServer::start().await;
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 6];
    for (id, titles) in [(4u64, "Someone Else's Album"), (5, "Song")] {
        Mock::given(method("GET"))
            .and(path(format!("/artist/{id}")))
            .respond_with(json(&format!(
                r#"{{"id": {id}, "name": "Namesake", "picture_xl": "{}/img/{id}.jpg"}}"#,
                server.uri()
            )))
            .mount(&server)
            .await;
        for tail in ["albums", "top"] {
            Mock::given(method("GET"))
                .and(path(format!("/artist/{id}/{tail}")))
                .respond_with(json(&format!(r#"{{"data": [{{"id": 1, "title": "{titles}"}}]}}"#)))
                .mount(&server)
                .await;
        }
        picture(&server, id, &jpeg).await;
    }
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (wrong, _) = library_track(&lib, "Namesake", "Song");
    let (right, _) = library_track(&lib, "Namesake Two", "Song");
    for (a, n) in [(&wrong, "4"), (&right, "5")] {
        let link = nikgob_core::streaming::RemoteId::new(Service::Deezer, n);
        lib.set_external_id(EntityKind::Artist, &link, *a.id.as_uuid()).unwrap();
    }
    let out = fetch_artist_photo(&deezer, &lib, wrong.id, "Namesake", dir.path()).await;
    assert_eq!(out, PhotoOutcome::Unverified);
    assert_eq!(lib.artist_photo(wrong.id).unwrap(), None);
    let out = fetch_artist_photo(&deezer, &lib, right.id, "Namesake Two", dir.path()).await;
    let PhotoOutcome::Saved(saved) = out else { panic!("{out:?}") };
    assert_eq!(std::fs::read(saved).unwrap(), jpeg);
}

/// Deezer's picture answers 404 and Wikimedia is busy: the busy fallback
/// does not turn Deezer's «no answer» into «unverified», so the next
/// session does not ask Deezer again; the backoff decides.
#[tokio::test]
async fn a_deezer_404_with_a_busy_fallback_keeps_its_backoff() {
    let server = MockServer::start().await;
    deezer_artist(&server, 1, "佐宗綾子", "Song").await;
    empty_searches(&server).await;
    Mock::given(method("GET")).and(path("/w/api.php")).respond_with(ResponseTemplate::new(503)).mount(&server).await;
    let (meta, lib, id) = tagged(&server, "佐宗綾子");
    let known = nikgob_library::LatinFound {
        mbid: Some(TAGGED.into()),
        wikidata: Some("Q11".into()),
        complete: true,
        ..nikgob_library::LatinFound::default()
    };
    lib.set_artist_latin(id, &known).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let after = After { meta: Some(meta.clone()), ..After::default() };
    let out = fetch_photo(&meta.deezer, &after, &lib, id, "佐宗綾子", dir.path(), &|_| {}).await;
    assert_eq!(out, PhotoOutcome::Later);
    assert!(!lib.artist_photo_due(id, now_ms() - PHOTO_RETRY_MS, now_ms() + 1).unwrap(), "not by the next session");
    // The next session's run asks nobody.
    server.reset().await;
    let next = now_ms() + 1;
    run_photos(meta.deezer.clone(), after, lib.clone(), dir.path().to_owned(), next, Arc::default(), NO_WAIT, |_| {
        panic!("no photo expected")
    })
    .await;
    assert!(server.received_requests().await.unwrap().is_empty());
}

/// An artist whose page was opened as the run started is in the queue
/// too: it is asked once, and its backoff counts one try.
#[tokio::test]
async fn an_artist_is_asked_once_per_run_from_the_page_and_the_queue() {
    let server = MockServer::start().await;
    deezer_artist(&server, 1, "Кино", "Группа крови").await;
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (kino, _) = library_track(&lib, "Кино", "Группа крови");
    let dir = tempfile::tempdir().unwrap();
    let priority = Arc::new(Mutex::new(vec![(kino.id, "Кино".to_owned())]));
    run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms(), priority, NO_WAIT, |_| {}).await;
    let asked = server.received_requests().await.unwrap();
    assert_eq!(asked.iter().filter(|r| r.url.path() == "/img/1.jpg").count(), 1, "the picture once");
    // Recorded as no answer for now, not asked again this session.
    assert!(!lib.artist_photo_due(kino.id, now_ms() - PHOTO_RETRY_MS, now_ms() + 1).unwrap());
}

/// The track search fails (500) and the name search finds nobody: the
/// anchor could have proved the artist, so it is no miss but a failure,
/// asked again by the next run. A stale linked id (404) beside a failed
/// search is a failure too, not a wait of days.
#[tokio::test]
async fn a_failed_anchor_is_no_miss_and_a_failure_wins_over_a_404() {
    let server = MockServer::start().await;
    Mock::given(method("GET")).and(path("/search/track")).respond_with(ResponseTemplate::new(500)).mount(&server).await;
    Mock::given(method("GET")).and(path("/search/artist")).respond_with(json(r#"{"data": []}"#)).mount(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (a, _) = library_track(&lib, "Кино", "Группа крови");
    assert_eq!(fetch_artist_photo(&deezer, &lib, a.id, "Кино", dir.path()).await, PhotoOutcome::Failed);
    assert_eq!(lib.artist_photo_lookup(a.id).unwrap(), None, "nothing recorded");

    let (b, _) = library_track(&lib, "Аквариум", "Город");
    let stale = nikgob_core::streaming::RemoteId::new(Service::Deezer, "9");
    lib.set_external_id(EntityKind::Artist, &stale, *b.id.as_uuid()).unwrap();
    assert_eq!(fetch_artist_photo(&deezer, &lib, b.id, "Аквариум", dir.path()).await, PhotoOutcome::Failed);
    assert_eq!(lib.artist_photo_lookup(b.id).unwrap(), None);
}

/// An artist whose lookup fails is asked once per run; the queue goes
/// on to the next one instead of asking it again until the run gives up.
#[tokio::test]
async fn a_failing_artist_is_asked_once_and_the_queue_goes_on() {
    let server = MockServer::start().await;
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE0, 8];
    Mock::given(method("GET"))
        .and(path("/search/artist"))
        .and(query_param("q", "Alpha"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    deezer_artist(&server, 2, "Beta", "Beta Song").await;
    picture(&server, 2, &jpeg).await;
    empty_searches(&server).await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (alpha, _) = library_track(&lib, "Alpha", "Alpha Song");
    let (beta, _) = library_track(&lib, "Beta", "Beta Song");
    let dir = tempfile::tempdir().unwrap();
    run_photos(deezer, After::default(), lib.clone(), dir.path().to_owned(), now_ms(), Arc::default(), NO_WAIT, |_| {})
        .await;
    assert!(lib.artist_photo(beta.id).unwrap().is_some());
    assert_eq!(lib.artist_photo_lookup(alpha.id).unwrap(), None, "a failure is not recorded");
    let asked = server.received_requests().await.unwrap();
    let alpha_searches = asked
        .iter()
        .filter(|r| r.url.path() == "/search/artist" && r.url.query().unwrap_or("").contains("Alpha"))
        .count();
    assert_eq!(alpha_searches, 1);
}

#[tokio::test]
async fn locked_photo_is_not_refetched() {
    let server = MockServer::start().await;
    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let (a, _) = library_track(&lib, "Кино", "Группа крови");
    let dir = tempfile::tempdir().unwrap();
    let mine = lib.set_custom_artist_photo(a.id, dir.path(), &[0xFF, 0xD8, 0xFF, 1]).unwrap();
    let out = fetch_artist_photo(&deezer, &lib, a.id, "Кино", dir.path()).await;
    assert_eq!(out, PhotoOutcome::NotFound);
    assert!(server.received_requests().await.unwrap().is_empty());
    assert_eq!(lib.artist_photo(a.id).unwrap(), Some(mine.display().to_string()));
}

/// Japanese artists with known Latin aliases (`佐宗綾子` / `Ayako Saso`,
/// `江口孝宏` / `Takahiro Eguchi`) resolve photos via `artist_alias`,
/// flipped `sort_name`, swapped Latin order, and track aliases, and retry
/// previously cached primary-name misses once an alias exists.
#[tokio::test]
async fn japanese_artist_photo_uses_aliases_sort_name_and_retries_cached_miss() {
    let server = MockServer::start().await;
    let jpeg_saso = vec![0xFF, 0xD8, 0xFF, 0xE0, 11];
    let jpeg_eguchi = vec![0xFF, 0xD8, 0xFF, 0xE0, 12];
    // Deezer lists Ayako Saso in swapped order ("Saso Ayako") with an
    // English track title that matches a local track alias.
    deezer_artist(&server, 41, "Saso Ayako", "Midnight Drive").await;
    picture(&server, 41, &jpeg_saso).await;
    // Deezer lists Takahiro Eguchi by his Latin alias from artist_alias.
    deezer_artist(&server, 42, "Takahiro Eguchi", "Ridge Racer").await;
    picture(&server, 42, &jpeg_eguchi).await;
    empty_searches(&server).await;

    let deezer = Deezer::with_base_url(http(), &server.uri()).unwrap();
    let lib = Library::open_in_memory().unwrap();
    let dir = tempfile::tempdir().unwrap();

    // 1. 佐宗綾子 with sort_name "Saso, Ayako" and a Japanese primary title
    //    plus English track alias; previously cached as a legacy miss.
    let mut saso = Artist::new("佐宗綾子");
    saso.sort_name = "Saso, Ayako".into();
    let saso = lib.upsert_artist(&saso).unwrap();
    let t1 = lib
        .upsert_track(&Track::new("真夜中のドライブ", ArtistCredit::single("佐宗綾子", Some(saso.id))))
        .unwrap();
    lib.add_source(
        &Source::new(t1.id, SourceKind::LocalFile, "/nonexistent/saso.flac", Codec::Flac)
            .with_quality(false),
    )
    .unwrap();
    lib.add_track_alias(t1.id, "Midnight Drive", "service").unwrap();
    lib.set_artist_photo(saso.id, None).unwrap();
    let retry = now_ms() - PHOTO_RETRY_MS;
    assert!(
        lib.artist_photo_due(saso.id, retry, now_ms() - 1000).unwrap(),
        "legacy miss with distinct sort_name is due for retry"
    );
    let names = photo_names(&lib, saso.id, "佐宗綾子");
    assert!(names.contains(&"Ayako Saso".to_owned()), "{names:?}");
    assert!(names.contains(&"Saso Ayako".to_owned()), "{names:?}");

    let out = fetch_artist_photo(&deezer, &lib, saso.id, "佐宗綾子", dir.path()).await;
    let PhotoOutcome::Saved(saved) = out else { panic!("expected saved photo for 佐宗綾子, got {out:?}") };
    assert_eq!(std::fs::read(saved).unwrap(), jpeg_saso);

    // 2. 江口孝宏 with Latin name stored in artist_alias.
    let (eguchi, _) = library_track(&lib, "江口孝宏", "Ridge Racer");
    lib.add_artist_alias(eguchi.id, "Takahiro Eguchi", "merged").unwrap();
    let out = fetch_artist_photo(&deezer, &lib, eguchi.id, "江口孝宏", dir.path()).await;
    let PhotoOutcome::Saved(saved) = out else { panic!("expected saved photo for 江口孝宏, got {out:?}") };
    assert_eq!(std::fs::read(saved).unwrap(), jpeg_eguchi);
}

/// A Latin name written with diacritics is asked in plain ASCII too: its
/// own spelling first, then the plain one, both kept as candidates
/// though the library's keys call them one name.
#[test]
fn a_diacritic_name_is_asked_plain_as_well() {
    let lib = Library::open_in_memory().unwrap();
    let a = lib.upsert_artist(&Artist::new("Yōko Hikasa")).unwrap();
    let names = photo_names(&lib, a.id, "Yōko Hikasa");
    assert_eq!(&names[..2], ["Yōko Hikasa", "Yoko Hikasa"], "{names:?}");
    assert!(names.contains(&"Hikasa Yoko".to_owned()), "{names:?}");
    // A name without diacritics is asked once (and its two words the
    // other way round), not twice.
    let plain = photo_names(&lib, a.id, "Christopher Larkin");
    assert_eq!(plain.iter().filter(|n| n.as_str() == "Christopher Larkin").count(), 1, "{plain:?}");
    assert_eq!(strip_latin_diacritics("Håkan Hellström"), "Hakan Hellstrom");
    assert_eq!(strip_latin_diacritics("Sigur Rós"), "Sigur Ros");
    // A ligature a one-letter fold cannot spell keeps its own name.
    assert_eq!(strip_latin_diacritics("Kælan Mikla"), "Kælan Mikla");
}
