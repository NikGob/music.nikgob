use nikgob_core::model::{Codec, ReleaseType, SourceKind, WishlistItem, WishlistStatus, score};
use nikgob_core::streaming::FakeService;

use super::same::Song;

use super::*;
use crate::{
    ArtistSort, ArtistSortKey, ReleaseSort, ReleaseSortKey, TrackFilter, TrackSort, TrackSortKey,
};

fn lib() -> Library {
    Library::open_in_memory().unwrap()
}

/// Track `n` of the fake Spotify catalog (0..=3 "Группа крови", 4..=6 "First
/// Love", 7 "道", 8..=11 "Discovery", 12..=14 "Homogenic").
fn sp(n: usize) -> StreamTrack {
    FakeService::spotify().tracks()[n].clone()
}

fn find(service: &FakeService, id: &str) -> StreamTrack {
    service
        .tracks()
        .into_iter()
        .find(|t| t.id.id == id)
        .unwrap()
}

/// What the library listings show: tracks, releases, artists, search hits.
fn listed(lib: &Library) -> (u32, usize, usize, usize) {
    (
        lib.count_tracks(TrackFilter::All).unwrap(),
        lib.releases(0, 100, ReleaseSort::asc(ReleaseSortKey::Title))
            .unwrap()
            .len(),
        lib.artists(0, 100, ArtistSort::asc(ArtistSortKey::Name))
            .unwrap()
            .len(),
        lib.search("группа", 10).unwrap().tracks.len(),
    )
}

#[test]
fn stream_track_stays_outside_the_library_until_liked() {
    let lib = lib();
    let t = sp(0); // "Группа крови" by Кино
    let id = lib.upsert_stream_track(&t).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(false));
    assert_eq!(listed(&lib), (0, 0, 0, 0), "nothing is listed");
    assert_eq!(lib.count_releases().unwrap(), 0);
    assert_eq!(lib.count_artists().unwrap(), 0);
    assert!(
        lib.tracks(0, 10, TrackSort::asc(TrackSortKey::Title))
            .unwrap()
            .is_empty()
    );

    // Still a real track: point lookups, history and the stream source.
    let row = lib.get_track_row(id).unwrap().unwrap();
    assert_eq!(row.title, "Группа крови");
    assert_eq!(row.album.as_deref(), Some("Группа крови"));
    assert_eq!(row.active_kind, Some(SourceKind::Spotify));
    assert!(!row.has_local);
    let src = lib.active_source(id).unwrap().unwrap();
    assert_eq!(src.locator, t.id.id);
    assert_eq!(src.codec, Codec::Vorbis);
    assert_eq!(src.quality_score, score::STREAM_SPOTIFY);
    assert_eq!(lib.track_by_remote(&t.id).unwrap(), Some(id));

    lib.like(id).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(true));
    assert_eq!(listed(&lib), (1, 1, 1, 1));
    assert_eq!(lib.liked_tracks(0, 10).unwrap().len(), 1);
    let rel = lib
        .releases(0, 10, ReleaseSort::asc(ReleaseSortKey::Title))
        .unwrap();
    assert_eq!((rel[0].local_tracks, rel[0].known_tracks), (0, 1));

    lib.unlike(id).unwrap();
    assert_eq!(listed(&lib), (0, 0, 0, 0), "unliked: out again");
}

#[test]
fn playlists_bring_stream_tracks_in_and_take_them_out() {
    let lib = lib();
    let a = lib.upsert_stream_track(&sp(0)).unwrap();
    let b = lib.upsert_stream_track(&sp(1)).unwrap();
    let p = lib.create_playlist("Вечер").unwrap();
    let ea = lib.playlist_add(p.id, a).unwrap();
    lib.playlist_add(p.id, b).unwrap();
    assert_eq!(listed(&lib).0, 2);
    assert_eq!(lib.playlist_len(p.id).unwrap(), 2);
    lib.playlist_remove(ea.id).unwrap();
    assert_eq!(lib.track_in_library(a).unwrap(), Some(false));
    assert_eq!(lib.track_in_library(b).unwrap(), Some(true));
    lib.delete_playlist(p.id).unwrap();
    assert_eq!(lib.track_in_library(b).unwrap(), Some(false));
    assert_eq!(listed(&lib).0, 0);

    // Saving an album of stream tracks puts them all into the library,
    // without liking them; unsaving takes them out again.
    let rid = lib.get_track(a).unwrap().unwrap().release_id.unwrap();
    lib.like_release(rid, true).unwrap();
    assert_eq!(listed(&lib).0, 2);
    assert_eq!(lib.liked_count().unwrap(), 0);
    lib.like_release(rid, false).unwrap();
    assert_eq!(listed(&lib).0, 0);

    // Liking an album that likes its tracks likes them all into the library.
    lib.set_album_likes_tracks(true);
    lib.like_release(rid, true).unwrap();
    assert_eq!(listed(&lib).0, 2);
    assert_eq!(lib.liked_count().unwrap(), 2);
}

#[test]
fn upsert_is_idempotent_and_refreshes_metadata() {
    let lib = lib();
    let mut t = sp(4);
    let id = lib.upsert_stream_track(&t).unwrap();
    t.title = "Automatic (Remastered)".into();
    t.duration_ms = Some(307_000);
    assert_eq!(lib.upsert_stream_track(&t).unwrap(), id);
    let got = lib.get_track(id).unwrap().unwrap();
    assert_eq!(got.title, "Automatic (Remastered)");
    assert_eq!(got.duration_ms, Some(307_000));
    assert_eq!(got.track_no, 1);
    assert_eq!(lib.sources_of_track(id).unwrap().len(), 1);
    // Album and artist were linked, and are reused by the next track.
    let other = lib.upsert_stream_track(&sp(5)).unwrap();
    let other = lib.get_track(other).unwrap().unwrap();
    assert_eq!(other.release_id, got.release_id);
    assert_eq!(
        other.artist_credit.primary().unwrap().artist_id,
        got.artist_credit.primary().unwrap().artist_id
    );
    let album = t.album.as_ref().unwrap().id.clone().unwrap();
    assert_eq!(lib.release_by_remote(&album).unwrap(), got.release_id);
    let artist = t.artists[0].id.clone().unwrap();
    assert_eq!(
        lib.artist_by_remote(&artist).unwrap(),
        got.artist_credit.primary().unwrap().artist_id
    );
    assert_eq!(got.artist_credit.display(), "宇多田ヒカル");
}

/// YouTube Music's top search result names no album and no length: the
/// track made from it gets them from the song's details, and the top result
/// seen again does not take them away.
#[test]
fn a_stream_without_its_album_keeps_the_album_the_track_has() {
    let lib = lib();
    let full = find(&FakeService::youtube(), "yt-gruppa-1");
    let mut top = full.clone();
    top.album = None;
    top.duration_ms = None;
    top.track_no = None;
    let id = lib.upsert_stream_track(&top).unwrap();
    let got = lib.get_track(id).unwrap().unwrap();
    assert_eq!((got.release_id, got.duration_ms), (None, None));
    assert_eq!(lib.upsert_stream_track(&full).unwrap(), id);
    let completed = lib.get_track(id).unwrap().unwrap();
    assert!(completed.release_id.is_some());
    assert!(completed.duration_ms.is_some());
    assert_eq!(lib.upsert_stream_track(&top).unwrap(), id);
    let again = lib.get_track(id).unwrap().unwrap();
    assert_eq!(again.release_id, completed.release_id);
    assert_eq!(again.track_no, completed.track_no);
    assert_eq!(again.duration_ms, completed.duration_ms);
}

#[test]
fn same_isrc_from_the_other_service_is_a_second_source() {
    let lib = lib();
    let spotify = FakeService::spotify();
    let youtube = FakeService::youtube();
    let s = find(&spotify, "sp-discovery-1");
    let y = find(&youtube, "yt-discovery-1");
    assert_eq!(s.isrc, y.isrc);
    let id = lib.upsert_stream_track(&y).unwrap();
    assert_eq!(lib.upsert_stream_track(&s).unwrap(), id);
    assert_eq!(lib.sources_of_track(id).unwrap().len(), 2);
    assert_eq!(
        lib.active_source(id).unwrap().unwrap().kind,
        SourceKind::Spotify
    );
    assert_eq!(
        lib.external_ids(EntityKind::Track, *id.as_uuid()).unwrap(),
        vec![s.id.clone(), y.id.clone()]
    );
    // Without an ISRC the other service's copy is found by name and length.
    let y2 = find(&youtube, "yt-gruppa-1");
    assert!(y2.isrc.is_none());
    let s2 = find(&spotify, "sp-gruppa-1");
    assert_eq!(
        lib.upsert_stream_track(&y2).unwrap(),
        lib.upsert_stream_track(&s2).unwrap()
    );
}

/// A YouTube copy of a fake track, as another version of the song.
fn yt_variant(id: &str, title: &str, secs: u64) -> StreamTrack {
    let mut t = find(&FakeService::youtube(), "yt-gruppa-1");
    t.id = RemoteId::new(Service::Youtube, id);
    t.title = title.into();
    t.duration_ms = Some(secs * 1000);
    t
}

/// The old upsert: a stream track of its own even when the song is known.
fn separate(lib: &Library, t: &StreamTrack) -> TrackId {
    lib.write(|tx| upsert_stream_track_in(lib, tx, t, Some(TrackId::new())))
        .unwrap()
}

#[test]
fn the_same_song_from_both_services_is_one_track_other_versions_are_not() {
    let lib = lib();
    let spotify = FakeService::spotify();
    let youtube = FakeService::youtube();
    // Liked on both, YouTube first: no ISRC on the YouTube side.
    let y = find(&youtube, "yt-gruppa-1");
    let id = lib.upsert_stream_track(&y).unwrap();
    lib.like(id).unwrap();
    let s = find(&spotify, "sp-gruppa-1");
    assert_eq!(lib.upsert_stream_track(&s).unwrap(), id);
    lib.like(id).unwrap();
    assert_eq!(listed(&lib).0, 1, "one track in the library");
    assert_eq!(
        lib.active_source(id).unwrap().unwrap().kind,
        SourceKind::Spotify
    );
    assert_eq!(
        lib.external_ids(EntityKind::Track, *id.as_uuid())
            .unwrap()
            .len(),
        2
    );
    // A remaster tag is the same song; 2 s longer still is.
    let remaster = yt_variant("yt-x1", "Группа крови (Remastered 2019)", 287);
    let lib = self::lib();
    let id = lib.upsert_stream_track(&s).unwrap();
    assert_eq!(lib.upsert_stream_track(&remaster).unwrap(), id);
    // Other versions and lengths are other tracks.
    let lib = self::lib();
    let id = lib.upsert_stream_track(&s).unwrap();
    for (n, (title, secs)) in [
        ("Группа крови (Remix)", 285),
        ("Группа крови (Live)", 285),
        ("Группа крови (TV Size)", 285),
        ("Группа крови (Instrumental)", 285),
        ("Группа крови", 291),
    ]
    .into_iter()
    .enumerate()
    {
        let other = lib
            .upsert_stream_track(&yt_variant(&format!("yt-v{n}"), title, secs))
            .unwrap();
        assert_ne!(other, id, "{title} ({secs} s)");
    }
    // A clip of the same length is not the song either.
    let mut clip = yt_variant("yt-clip", "Группа крови", 285);
    clip.kind = nikgob_core::streaming::TrackKind::Video;
    assert_ne!(lib.upsert_stream_track(&clip).unwrap(), id);
    // Another album of the artist, 2 s off: another recording (as close
    // as 1.5 s it would be the song whatever the album).
    let mut live_album = yt_variant("yt-live", "Группа крови", 287);
    live_album.album = Some(nikgob_core::streaming::AlbumRef::new(None, "Последний концерт"));
    assert_ne!(lib.upsert_stream_track(&live_album).unwrap(), id);
}

#[test]
fn a_local_file_of_the_song_gets_the_stream_by_name() {
    let lib = lib();
    let kino = lib.upsert_artist(&Artist::new("Кино")).unwrap();
    let credit = ArtistCredit::single("Кино", Some(kino.id));
    let release = lib
        .upsert_release(&Release::new("Группа крови", credit.clone()))
        .unwrap();
    let mut local = Track::new("Группа крови", credit);
    local.release_id = Some(release.id);
    local.duration_ms = Some(284_500);
    let local = lib.upsert_track(&local).unwrap();
    lib.add_source(&Source::new(
        local.id,
        SourceKind::LocalFile,
        "Music/g.flac",
        Codec::Flac,
    ))
    .unwrap();
    let y = find(&FakeService::youtube(), "yt-gruppa-1");
    assert_eq!(lib.upsert_stream_track(&y).unwrap(), local.id);
    assert_eq!(
        lib.active_source(local.id).unwrap().unwrap().kind,
        SourceKind::LocalFile
    );
}

#[test]
fn duplicates_made_before_are_merged_once_with_their_likes_and_wishlist() {
    let lib = lib();
    let y = find(&FakeService::youtube(), "yt-gruppa-1");
    let a = lib.upsert_stream_track(&sp(0)).unwrap();
    let b = separate(&lib, &y);
    assert_ne!(a, b);
    let remix = separate(&lib, &yt_variant("yt-r", "Группа крови (Remix)", 285));
    for t in [a, b, remix] {
        lib.like(t).unwrap();
    }
    let p = lib.create_playlist("P").unwrap();
    lib.playlist_add_many(p.id, &[b]).unwrap();
    lib.put_remote_like(&RemoteLike {
        remote: y.id.clone(),
        track_id: b,
        pulled: true,
        seen_at: 1,
    })
    .unwrap();
    let mut wa = WishlistItem::new(WishlistStatus::Waiting, 10);
    wa.track_id = Some(a);
    let mut wb = WishlistItem::new(WishlistStatus::Waiting, 20);
    wb.track_id = Some(b);
    lib.put_wishlist_item(&wa).unwrap();
    lib.put_wishlist_item(&wb).unwrap();
    assert_eq!(listed(&lib).0, 3);

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 1);
    assert!(lib.get_track(b).unwrap().is_none());
    assert_eq!(listed(&lib).0, 2, "the remix stays");
    assert!(lib.is_liked(a).unwrap());
    assert_eq!(lib.track_by_remote(&y.id).unwrap(), Some(a));
    assert_eq!(lib.remote_likes(Service::Youtube).unwrap()[0].track_id, a);
    assert_eq!(lib.sources_of_track(a).unwrap().len(), 2);
    let entries = lib.playlist_entries(p.id, 0, 10).unwrap();
    assert_eq!(entries.iter().map(|e| e.entry.track_id).collect::<Vec<_>>(), vec![a]);
    let items = lib.list_wishlist().unwrap();
    assert_eq!(items.len(), 1, "one wishlist item per track");
    assert_eq!(items[0].id, wa.id, "the older one");
    assert_eq!(items[0].track_id, Some(a));
    // Once: a duplicate made now stays (the upsert never makes one).
    let c = separate(&lib, &yt_variant("yt-c", "Группа крови", 285));
    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0);
    assert!(lib.get_track(c).unwrap().is_some());
}

#[test]
fn the_v2_repair_folds_dual_titles_and_other_albums_into_the_file() {
    let lib = lib();
    let fmb = lib.upsert_artist(&Artist::new("FUNKY MONKEY BΛBY'S")).unwrap();
    let credit = ArtistCredit::single("FUNKY MONKEY BΛBY'S", Some(fmb.id));
    let release = lib
        .upsert_release(&Release::new("夏子", credit.clone()))
        .unwrap();
    let mut local = Track::new("夏子", credit);
    local.release_id = Some(release.id);
    local.duration_ms = Some(212_800);
    let local = lib.upsert_track(&local).unwrap();
    lib.add_source(&Source::new(local.id, SourceKind::LocalFile, "Music/n.flac", Codec::Flac))
        .unwrap();
    // Made before the rule: the stream copy on its own single, in its own
    // album card; and a live take that stays.
    let mut y = yt_variant("yt-natsuko", "夏子 - Natsuko", 213);
    y.artists[0].name = "Funky Monkey Bλby's".into();
    let album = y.album.as_mut().unwrap();
    album.title = "Natsuko".into();
    album.id = Some(RemoteId::new(Service::Youtube, "yt-alb-natsuko"));
    album.artists = y.artists.clone();
    let stream = separate(&lib, &y);
    let mut live = y.clone();
    live.id = RemoteId::new(Service::Youtube, "yt-natsuko-live");
    live.title = "夏子 - Live".into();
    let live = separate(&lib, &live);
    // A clip of the song goes into its file.
    let mut clip = y.clone();
    clip.id = RemoteId::new(Service::Youtube, "yt-natsuko-mv");
    clip.kind = nikgob_core::streaming::TrackKind::Video;
    let clip = separate(&lib, &clip);
    for t in [stream, live, clip] {
        lib.like(t).unwrap();
    }
    let titles = |lib: &Library| -> Vec<String> {
        let mut t: Vec<String> = lib
            .releases(0, 100, ReleaseSort::asc(ReleaseSortKey::Title))
            .unwrap()
            .into_iter()
            .map(|r| r.release.title)
            .collect();
        t.sort();
        t
    };
    assert_eq!(titles(&lib), ["Natsuko", "夏子"]);
    // A library repaired by v1 is repaired again.
    lib.write(|tx| meta_set(tx, "stream_duplicates_merged.v1", "1")).unwrap();

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 2);
    assert!(lib.get_track(stream).unwrap().is_none());
    assert!(lib.get_track(live).unwrap().is_some(), "a version stays");
    assert!(lib.get_track(clip).unwrap().is_none(), "the clip is the file's");
    assert_eq!(lib.track_by_remote(&y.id).unwrap(), Some(local.id));
    assert!(lib.is_liked(local.id).unwrap());
    assert_eq!(
        lib.active_source(local.id).unwrap().unwrap().kind,
        SourceKind::LocalFile,
        "the file keeps playing"
    );
    assert_eq!(titles(&lib), ["Natsuko", "夏子"], "the live take keeps its card");
    lib.unlike(live).unwrap();
    assert_eq!(titles(&lib), ["夏子"], "the stream album is gone");
    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0, "once");
}

#[test]
fn attaching_a_stream_with_a_track_of_its_own_merges_the_two() {
    let lib = lib();
    let a = lib.upsert_stream_track(&sp(0)).unwrap();
    let y = find(&FakeService::youtube(), "yt-gruppa-1");
    let b = separate(&lib, &y);
    lib.like(b).unwrap();
    let mut w = WishlistItem::new(WishlistStatus::Waiting, 10);
    w.track_id = Some(b);
    lib.put_wishlist_item(&w).unwrap();
    lib.attach_stream_source(a, &y).unwrap();
    assert!(lib.get_track(b).unwrap().is_none());
    assert!(lib.is_liked(a).unwrap());
    assert_eq!(lib.wishlist_for_track(a).unwrap().len(), 1);
    assert_eq!(lib.track_by_remote(&y.id).unwrap(), Some(a));
}

#[test]
fn stream_covers_are_stored_and_a_cover_file_wins() {
    let lib = lib();
    let s = sp(0);
    let id = lib.upsert_stream_track(&s).unwrap();
    let release = lib.get_track(id).unwrap().unwrap().release_id.unwrap();
    let cover = |lib: &Library| lib.get_release(release).unwrap().unwrap().cover_ref;
    assert!(s.cover_url.is_some());
    assert_eq!(cover(&lib), s.cover_url);
    assert!(is_web_ref(cover(&lib).as_deref().unwrap()));
    // The YouTube copy does not replace the Spotify cover...
    let y = find(&FakeService::youtube(), "yt-gruppa-1");
    lib.upsert_stream_track(&y).unwrap();
    assert_eq!(cover(&lib), s.cover_url);
    // ...a new url of the owning service does.
    let mut s2 = s.clone();
    s2.cover_url = Some("https://fake.invalid/sp/gruppa-640.jpg".into());
    lib.upsert_stream_track(&s2).unwrap();
    assert_eq!(cover(&lib), s2.cover_url);
    // A cover file (the download's) stays.
    let mut r = lib.get_release(release).unwrap().unwrap();
    r.cover_ref = Some("Кино/1988 - Группа крови/cover.jpg".into());
    lib.upsert_release(&r).unwrap();
    lib.upsert_stream_track(&s).unwrap();
    assert_eq!(
        cover(&lib).as_deref(),
        Some("Кино/1988 - Группа крови/cover.jpg")
    );
    // An url is no work for the palette.
    let other = lib.upsert_stream_track(&sp(4)).unwrap();
    let other = lib.get_track(other).unwrap().unwrap().release_id.unwrap();
    let queue = lib.releases_needing_palette(10).unwrap();
    assert!(queue.contains(&release));
    assert!(!queue.contains(&other));
}

#[test]
fn a_local_track_with_the_isrc_keeps_its_tags_and_place() {
    let lib = lib();
    let kino = lib.upsert_artist(&Artist::new("Кино")).unwrap();
    let mut local = Track::new(
        "Группа Крови (tag)",
        ArtistCredit::single("Кино", Some(kino.id)),
    );
    local.isrc = Some("ZZFAK8800001".into());
    let local = lib.upsert_track(&local).unwrap();
    lib.add_source(&Source::new(
        local.id,
        SourceKind::LocalFile,
        "Music/a.flac",
        Codec::Flac,
    ))
    .unwrap();
    let before = listed(&lib);

    let id = lib.upsert_stream_track(&sp(0)).unwrap();
    assert_eq!(id, local.id);
    assert_eq!(
        lib.get_track(id).unwrap().unwrap().title,
        "Группа Крови (tag)"
    );
    assert_eq!(
        lib.active_source(id).unwrap().unwrap().kind,
        SourceKind::LocalFile
    );
    assert_eq!(lib.track_in_library(id).unwrap(), Some(true));
    assert_eq!(listed(&lib), before);
    lib.like(id).unwrap();
    lib.unlike(id).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(true), "local stays");

    // Another song of the same artist lands on the library's artist.
    let other = lib.upsert_stream_track(&sp(1)).unwrap();
    let credit = lib.get_track(other).unwrap().unwrap().artist_credit;
    assert_eq!(credit.primary().unwrap().artist_id, Some(kino.id));
}

#[test]
fn a_downloaded_file_makes_a_stream_track_a_library_track() {
    let lib = lib();
    let id = lib.upsert_stream_track(&sp(2)).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(false));
    lib.add_source(&Source::new(
        id,
        SourceKind::LocalFile,
        "Music/war.opus",
        Codec::Opus,
    ))
    .unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(true));
    assert_eq!(
        lib.active_source(id).unwrap().unwrap().kind,
        SourceKind::LocalFile
    );
    assert_eq!(listed(&lib).0, 1);
}

#[test]
fn tracks_without_stream_sources_never_leave() {
    let lib = lib();
    let a = lib.upsert_artist(&Artist::new("A")).unwrap();
    let t = lib
        .upsert_track(&Track::new("Bare", ArtistCredit::single("A", Some(a.id))))
        .unwrap();
    lib.like(t.id).unwrap();
    lib.unlike(t.id).unwrap();
    assert_eq!(lib.track_in_library(t.id).unwrap(), Some(true));
    assert_eq!(lib.recompute_in_library_all().unwrap(), 0);
    assert_eq!(lib.count_tracks(TrackFilter::All).unwrap(), 1);
}

#[test]
fn external_ids_crud() {
    let lib = lib();
    let remote = RemoteId::new(Service::Youtube, "UC123");
    let local = Uuid::now_v7();
    assert_eq!(
        lib.external_id_local(EntityKind::Artist, &remote).unwrap(),
        None
    );
    lib.set_external_id(EntityKind::Artist, &remote, local)
        .unwrap();
    assert_eq!(
        lib.external_id_local(EntityKind::Artist, &remote).unwrap(),
        Some(local)
    );
    assert_eq!(
        lib.external_id_local(EntityKind::Track, &remote).unwrap(),
        None
    );
    assert_eq!(
        lib.external_ids(EntityKind::Artist, local).unwrap(),
        vec![remote.clone()]
    );
    // No such artist row: nothing to hand out.
    assert_eq!(lib.artist_by_remote(&remote).unwrap(), None);
    let other = Uuid::now_v7();
    lib.set_external_id(EntityKind::Artist, &remote, other)
        .unwrap();
    assert_eq!(
        lib.external_id_local(EntityKind::Artist, &remote).unwrap(),
        Some(other)
    );
    assert!(lib.remove_external_id(EntityKind::Artist, &remote).unwrap());
    assert!(!lib.remove_external_id(EntityKind::Artist, &remote).unwrap());
}

#[test]
fn playlist_remote_crud() {
    let lib = lib();
    let p = lib.create_playlist("Fake Mix").unwrap();
    let q = lib.create_playlist("Copy").unwrap();
    let remote = RemoteId::new(Service::Spotify, "sp-pl-mix");
    let mut r = PlaylistRemote {
        playlist_id: p.id,
        remote: remote.clone(),
        sync_mode: PlaylistSyncMode::Follow,
        remote_version: Some("1".into()),
        synced_at: None,
        base_json: None,
    };
    lib.put_playlist_remote(&r).unwrap();
    assert_eq!(lib.playlist_remote(p.id).unwrap().as_ref(), Some(&r));
    assert_eq!(lib.playlist_by_remote(&remote).unwrap().as_ref(), Some(&r));
    assert!(
        lib.mark_playlist_synced(p.id, Some("2"), 99, Some("[]"))
            .unwrap()
    );
    let got = lib.playlist_remote(p.id).unwrap().unwrap();
    assert_eq!(
        (got.remote_version.as_deref(), got.synced_at),
        (Some("2"), Some(99))
    );
    r.sync_mode = PlaylistSyncMode::TwoWay;
    lib.put_playlist_remote(&r).unwrap();
    assert_eq!(lib.playlist_remotes().unwrap().len(), 1);
    // Linking the same remote to another playlist moves the link.
    r.playlist_id = q.id;
    lib.put_playlist_remote(&r).unwrap();
    assert_eq!(lib.playlist_remote(p.id).unwrap(), None);
    assert_eq!(
        lib.playlist_by_remote(&remote)
            .unwrap()
            .unwrap()
            .playlist_id,
        q.id
    );
    assert!(lib.delete_playlist_remote(q.id).unwrap());
    assert!(lib.playlist_remotes().unwrap().is_empty());
}

#[test]
fn stream_tracks_survive_a_userdata_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let a = lib();
    let liked = a.upsert_stream_track(&sp(0)).unwrap();
    let in_list = a.upsert_stream_track(&sp(6)).unwrap();
    let heard_only = a.upsert_stream_track(&sp(1)).unwrap();
    let both = a
        .upsert_stream_track(&find(&FakeService::youtube(), "yt-discovery-2"))
        .unwrap();
    assert_eq!(a.upsert_stream_track(&sp(9)).unwrap(), both, "same ISRC");
    a.like(liked).unwrap();
    a.like(both).unwrap();
    let p = a.create_playlist("Вечер").unwrap();
    a.playlist_add(p.id, in_list).unwrap();
    let rep = a.export_userdata(dir.path()).unwrap();
    assert_eq!(rep.stream_tracks, 3, "the one only heard stays out");
    assert!(dir.path().join(crate::STREAMS_FILE).exists());

    let b = lib();
    let rep = b.import_userdata(dir.path()).unwrap();
    assert_eq!(rep.stream_tracks, 3);
    for id in [liked, in_list, both] {
        assert_eq!(b.track_in_library(id).unwrap(), Some(true), "{id}");
        assert_eq!(
            b.get_track_row(id).unwrap().unwrap().title,
            a.get_track_row(id).unwrap().unwrap().title
        );
    }
    assert_eq!(b.get_track(heard_only).unwrap(), None);
    assert_eq!(b.sources_of_track(both).unwrap().len(), 2);
    assert_eq!(b.track_by_remote(&sp(0).id).unwrap(), Some(liked));
    assert_eq!(b.liked_tracks(0, 10).unwrap().len(), 2);
    assert_eq!(
        b.playlist_entries(p.id, 0, 10).unwrap()[0].track.id,
        in_list
    );
    let (ta, tb) = (
        a.get_track(liked).unwrap().unwrap(),
        b.get_track(liked).unwrap().unwrap(),
    );
    assert_eq!(
        (tb.isrc, tb.track_no, tb.duration_ms),
        (ta.isrc, ta.track_no, ta.duration_ms)
    );
    assert_eq!(
        b.get_release(tb.release_id.unwrap())
            .unwrap()
            .unwrap()
            .title,
        "Группа крови"
    );
    // Importing again changes nothing.
    b.import_userdata(dir.path()).unwrap();
    assert_eq!(b.count_tracks(TrackFilter::All).unwrap(), 3);
    // And the export of the import is the same file.
    let dir2 = tempfile::tempdir().unwrap();
    b.export_userdata(dir2.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join(crate::STREAMS_FILE)).unwrap(),
        std::fs::read_to_string(dir2.path().join(crate::STREAMS_FILE)).unwrap()
    );
}

/// The «медиатека» marks go out with the user data, with the stream tracks
/// they mark (outside the library), and come back as marks, not likes.
#[test]
fn saved_marks_survive_a_userdata_round_trip() {
    let dir = tempfile::tempdir().unwrap();
    let a = lib();
    let outside = a.ensure_stream_tracks(&[sp(1)]).unwrap()[0];
    let liked = a.upsert_stream_track(&sp(0)).unwrap();
    a.like(liked).unwrap();
    a.mark_saved(Service::Spotify, &[(sp(1).id.id.clone(), outside), (sp(0).id.id.clone(), liked)]).unwrap();
    let rep = a.export_userdata(dir.path()).unwrap();
    assert_eq!((rep.saved, rep.stream_tracks), (2, 2));
    assert!(dir.path().join(crate::SAVED_FILE).exists());

    let b = lib();
    let rep = b.import_userdata(dir.path()).unwrap();
    assert_eq!(rep.saved, 2);
    let mut saved = b.saved_tracks().unwrap();
    saved.sort();
    let mut want = vec![outside, liked];
    want.sort();
    assert_eq!(saved, want);
    assert_eq!(b.track_in_library(outside).unwrap(), Some(false), "a mark brings nothing into the library");
    assert_eq!(b.like_state(outside).unwrap(), None);
    assert_eq!(b.track_by_remote(&sp(1).id).unwrap(), Some(outside));
    // Again: nothing twice, and the export of the import is the same file.
    b.import_userdata(dir.path()).unwrap();
    assert_eq!(b.saved_tracks().unwrap().len(), 2);
    let dir2 = tempfile::tempdir().unwrap();
    b.export_userdata(dir2.path()).unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join(crate::SAVED_FILE)).unwrap(),
        std::fs::read_to_string(dir2.path().join(crate::SAVED_FILE)).unwrap()
    );
}

/// An export that the database no longer matches (a backup of the
/// database put back after it) is stale; written again, it is not.
#[test]
fn an_export_of_another_state_is_stale() {
    let dir = tempfile::tempdir().unwrap();
    let a = lib();
    assert!(!a.userdata_export_stale(dir.path()).unwrap(), "nothing exported here yet");
    let backup = lib();
    let t = a.upsert_stream_track(&sp(0)).unwrap();
    a.like(t).unwrap();
    a.export_userdata(dir.path()).unwrap();
    assert!(!a.userdata_export_stale(dir.path()).unwrap());
    // The database of before the like, put back.
    assert!(backup.userdata_export_stale(dir.path()).unwrap());
    backup.export_userdata(dir.path()).unwrap();
    assert!(!backup.userdata_export_stale(dir.path()).unwrap());
    assert!(std::fs::read_to_string(dir.path().join(crate::LIKES_FILE)).unwrap().contains("\"likes\": []"));
    // A mark changes what the export holds.
    let s = backup.ensure_stream_tracks(&[sp(1)]).unwrap()[0];
    backup.mark_saved(Service::Spotify, &[(sp(1).id.id.clone(), s)]).unwrap();
    assert!(backup.userdata_export_stale(dir.path()).unwrap());
    // An export of an older build (no fingerprint) is stale.
    backup.export_userdata(dir.path()).unwrap();
    std::fs::remove_file(dir.path().join(crate::FINGERPRINT_FILE)).unwrap();
    assert!(backup.userdata_export_stale(dir.path()).unwrap());
}

#[test]
fn a_stream_found_by_name_attaches_to_the_same_track() {
    let lib = lib();
    let spotify = FakeService::spotify();
    let youtube = FakeService::youtube();
    // "Группа крови": the YouTube copy has no ISRC.
    let id = lib.upsert_stream_track(&find(&spotify, "sp-gruppa-1")).unwrap();
    let mut yt = find(&youtube, "yt-gruppa-1");
    assert!(yt.isrc.is_none());
    lib.attach_stream_source(id, &yt).unwrap();
    assert_eq!(lib.track_by_remote(&yt.id).unwrap(), Some(id));
    let kinds: Vec<SourceKind> = lib.sources_of_track(id).unwrap().iter().map(|s| s.kind).collect();
    assert_eq!(kinds.len(), 2);
    assert!(kinds.contains(&SourceKind::Youtube));
    // The track keeps its title; upserting the YouTube copy finds it now.
    yt.title = "Gruppa krovi (official audio)".into();
    assert_eq!(lib.upsert_stream_track(&yt).unwrap(), id);
    assert_eq!(lib.get_track(id).unwrap().unwrap().title, "Группа крови");
    assert!(matches!(
        lib.attach_stream_source(TrackId::new(), &yt),
        Err(LibraryError::NotFound { .. })
    ));
}

#[test]
fn stream_only_tracks_are_those_without_a_file() {
    let lib = lib();
    let a = lib.upsert_stream_track(&sp(0)).unwrap();
    let b = lib.upsert_stream_track(&sp(1)).unwrap();
    let artist = lib.upsert_artist(&Artist::new("A")).unwrap();
    let bare = lib
        .upsert_track(&Track::new("Bare", ArtistCredit::single("A", Some(artist.id))))
        .unwrap();
    let ids = |lib: &Library| -> Vec<TrackId> {
        lib.stream_only_tracks().unwrap().iter().map(|t| t.id).collect()
    };
    assert_eq!(ids(&lib), vec![a, b], "a track without any source is not a stream track");
    lib.add_source(&Source::new(b, SourceKind::LocalFile, "Music/b.opus", Codec::Opus))
        .unwrap();
    assert_eq!(ids(&lib), vec![a]);
    let _ = bare;
}

#[test]
fn remote_likes_crud() {
    let lib = lib();
    let id = lib.upsert_stream_track(&sp(0)).unwrap();
    assert!(lib.remote_likes(Service::Spotify).unwrap().is_empty());
    assert!(!lib.likes_pulled(Service::Spotify).unwrap());
    let like = RemoteLike {
        remote: sp(0).id,
        track_id: id,
        pulled: true,
        seen_at: 5,
    };
    lib.put_remote_like(&like).unwrap();
    assert_eq!(lib.remote_likes(Service::Spotify).unwrap(), vec![like.clone()]);
    assert!(lib.remote_likes(Service::Youtube).unwrap().is_empty());
    assert_eq!(lib.remote_likes_of(id).unwrap(), vec![like.clone()]);
    lib.put_remote_like(&RemoteLike { pulled: false, ..like.clone() }).unwrap();
    assert!(!lib.remote_likes(Service::Spotify).unwrap()[0].pulled);
    assert!(lib.delete_remote_like(&like.remote).unwrap());
    assert!(!lib.delete_remote_like(&like.remote).unwrap());
    lib.set_likes_pulled(Service::Spotify, 9).unwrap();
    assert!(lib.likes_pulled(Service::Spotify).unwrap());
    assert!(!lib.likes_pulled(Service::Youtube).unwrap());
}

#[test]
fn schema_has_the_streaming_tables() {
    let lib = lib();
    assert!(lib.schema_version().unwrap() >= 9);
}

/// The fake YouTube clip of «Группа крови» (no album, kind video) and its song.
fn yt_clip_and_song() -> (StreamTrack, StreamTrack) {
    let yt = FakeService::youtube();
    (find(&yt, "yt-video-kino"), find(&yt, "yt-gruppa-1"))
}

#[test]
fn a_liked_clip_becomes_its_song_and_keeps_the_like_identity() {
    let lib = lib();
    let (clip, song) = yt_clip_and_song();
    let (new, _) = lib.take_remote_likes(std::slice::from_ref(&clip), &[], 1).unwrap();
    let track = new[0];
    let row = lib.get_track_row(track).unwrap().unwrap();
    assert!(row.is_clip(), "a clip ranks and shows as one");
    assert_eq!(row.youtube_id.as_deref(), Some("yt-video-kino"));
    assert_eq!(row.album, None);
    let clips = lib.liked_youtube_clips().unwrap();
    assert_eq!(clips.len(), 1);
    assert_eq!(clips[0].track, track);
    assert_eq!(clips[0].video.title, "Группа крови (клип)");
    assert_eq!(clips[0].video.artists[0].name, "Кино");

    let now = lib.clip_to_song(track, &clip.id, &song).unwrap();
    assert_eq!(now, track, "the same track, now the song");
    let row = lib.get_track_row(track).unwrap().unwrap();
    assert_eq!(row.title, "Группа крови");
    assert_eq!(row.album.as_deref(), Some("Группа крови"));
    assert!(row.cover_ref.as_deref().is_some_and(|c| c.starts_with("https://")));
    assert_eq!(row.duration_ms, Some(285_000));
    assert!(!row.is_clip());
    assert_eq!(row.youtube_id.as_deref(), Some("yt-gruppa-1"));
    assert!(row.liked);
    let sources = lib.sources_of_track(track).unwrap();
    assert_eq!(sources.len(), 1, "the clip is no source any more");
    assert_eq!(sources[0].locator, "yt-gruppa-1");
    // The like is still the clip's, both ways.
    let likes = lib.remote_likes_of(track).unwrap();
    assert_eq!(likes.len(), 1);
    assert_eq!(likes[0].remote, clip.id);
    assert_eq!(lib.track_by_remote(&clip.id).unwrap(), Some(track));
    assert!(lib.liked_youtube_clips().unwrap().is_empty(), "done");
    // The clip seen again (a search, a pull) stays the song, no second source.
    assert_eq!(lib.upsert_stream_track(&clip).unwrap(), track);
    assert_eq!(lib.get_track_row(track).unwrap().unwrap().title, "Группа крови");
    assert_eq!(lib.sources_of_track(track).unwrap().len(), 1);
    // And the song itself is the same track.
    assert_eq!(lib.upsert_stream_track(&song).unwrap(), track);
}

#[test]
fn a_clip_whose_song_is_in_the_library_is_merged_into_it() {
    let lib = lib();
    let (clip, song) = yt_clip_and_song();
    // The same song liked on Spotify first.
    let spotify = sp(0);
    let (new, _) = lib.take_remote_likes(std::slice::from_ref(&spotify), &[], 1).unwrap();
    let song_track = new[0];
    let (new, _) = lib.take_remote_likes(std::slice::from_ref(&clip), &[], 2).unwrap();
    let clip_track = new[0];
    assert_ne!(clip_track, song_track, "a clip is never matched by its name");
    let into = lib.clip_to_song(clip_track, &clip.id, &song).unwrap();
    assert_eq!(into, song_track, "one song, one track");
    assert!(lib.get_track_row(clip_track).unwrap().is_none());
    assert_eq!(lib.liked_tracks(0, 10).unwrap().len(), 1);
    let kinds: Vec<SourceKind> = lib.sources_of_track(song_track).unwrap().iter().map(|s| s.kind).collect();
    assert_eq!(kinds.len(), 2);
    assert!(kinds.contains(&SourceKind::Spotify) && kinds.contains(&SourceKind::Youtube));
    assert!(lib.remote_likes_of(song_track).unwrap().iter().any(|l| l.remote == clip.id));
}

#[test]
fn a_clip_without_a_song_is_marked_and_plays_after_a_song() {
    let lib = lib();
    let (mut clip, song) = yt_clip_and_song();
    // Imported before clips were told apart: the full YouTube score.
    clip.kind = TrackKind::Song;
    let (new, _) = lib.take_remote_likes(std::slice::from_ref(&clip), &[], 1).unwrap();
    let track = new[0];
    assert!(!lib.get_track_row(track).unwrap().unwrap().is_clip());
    assert_eq!(lib.liked_youtube_clips().unwrap().len(), 1, "no album: a candidate");
    assert!(lib.mark_clip(&clip.id).unwrap());
    assert!(!lib.mark_clip(&clip.id).unwrap(), "once");
    assert!(lib.get_track_row(track).unwrap().unwrap().is_clip());
    assert_eq!(lib.liked_youtube_clips().unwrap().len(), 1, "still a clip: asked again later");
    // A song source of the same service plays first.
    lib.attach_stream_source(track, &song).unwrap();
    let src = lib.active_source(track).unwrap().unwrap();
    assert_eq!(src.locator, "yt-gruppa-1");
    assert_eq!(src.quality_score, score::STREAM_YOUTUBE);
}

/// Everything a track is made of: its row, sources, ids and remote likes.
type Whole = (Option<crate::TrackRow>, Vec<(String, i32, bool)>, Vec<RemoteId>, Vec<RemoteLike>);

/// Everything a track is made of, to compare before and after.
fn whole(lib: &Library, track: TrackId) -> Whole {
    let mut sources: Vec<(String, i32, bool)> = lib
        .sources_of_track(track)
        .unwrap()
        .into_iter()
        .map(|s| (s.locator, s.quality_score, s.is_active))
        .collect();
    sources.sort();
    (
        lib.get_track_row(track).unwrap(),
        sources,
        lib.external_ids(EntityKind::Track, *track.as_uuid()).unwrap(),
        lib.remote_likes_of(track).unwrap(),
    )
}

#[test]
fn a_clip_replaced_by_hand_is_the_song_keeps_its_like_and_comes_back_whole() {
    let lib = lib();
    let (clip, _) = yt_clip_and_song();
    let (new, _) = lib.take_remote_likes(std::slice::from_ref(&clip), &[], 1).unwrap();
    let track = new[0];
    lib.mark_clip(&clip.id).unwrap();
    lib.put_lyrics_text(track, "lyricsplus", Some("[]")).unwrap();
    let before = whole(&lib, track);
    // A preview played the song first: a «seen» track holds its source.
    let yt = FakeService::youtube();
    let pick = find(&yt, "yt-gruppa-2");
    let seen = lib.upsert_stream_track(&pick).unwrap();
    assert_ne!(seen, track);
    let seen_before = whole(&lib, seen);

    let snap = lib.replace_with_song(track, std::slice::from_ref(&pick)).unwrap();
    let row = lib.get_track_row(track).unwrap().unwrap();
    assert_eq!(row.title, pick.title);
    assert_eq!(row.album.as_deref(), Some("Группа крови"));
    assert!(!row.is_clip());
    assert!(row.liked);
    assert_eq!(row.youtube_id.as_deref(), Some("yt-gruppa-2"));
    let sources = lib.sources_of_track(track).unwrap();
    assert_eq!(sources.len(), 1, "the clip is no source any more");
    assert_eq!(lib.remote_likes_of(track).unwrap()[0].remote, clip.id, "the like is still the clip's");
    assert_eq!(lib.track_by_remote(&clip.id).unwrap(), Some(track));
    assert_eq!(lib.track_by_remote(&pick.id).unwrap(), Some(track));
    assert!(lib.lyrics_text(track, "lyricsplus").unwrap().is_none(), "the clip's lyrics went");
    assert!(lib.liked_youtube_clips().unwrap().is_empty());

    lib.restore_track(&snap).unwrap();
    assert_eq!(whole(&lib, track), before);
    assert_eq!(whole(&lib, seen), seen_before, "the preview's track has its source back");
    assert!(lib.lyrics_text(track, "lyricsplus").unwrap().is_some());
    assert_eq!(lib.liked_tracks(0, 10).unwrap().len(), 1);
}

#[test]
fn a_track_with_a_file_is_not_replaced() {
    let lib = lib();
    let (clip, song) = yt_clip_and_song();
    let (new, _) = lib.take_remote_likes(std::slice::from_ref(&clip), &[], 1).unwrap();
    let mut file = Source::new(new[0], SourceKind::LocalFile, "Кино/1.opus", Codec::Opus);
    file.quality_score = 500;
    lib.add_source(&file).unwrap();
    assert!(lib.replace_with_song(new[0], std::slice::from_ref(&song)).is_err());
}

#[test]
fn cached_answers_are_forgotten_by_prefix_and_value() {
    let lib = lib();
    lib.cache_put("yt_clip.a", 1, "clip").unwrap();
    lib.cache_put("yt_clip.b", 1, "song").unwrap();
    lib.cache_put("ytXclip.c", 1, "clip").unwrap();
    assert_eq!(lib.cache_forget("yt_clip.", "clip").unwrap(), 1);
    assert!(lib.cache_get("yt_clip.a").unwrap().is_none());
    assert!(lib.cache_get("yt_clip.b").unwrap().is_some());
    assert!(lib.cache_get("ytXclip.c").unwrap().is_some(), "«_» is no wildcard");
}

#[test]
fn a_cached_answer_is_not_put_over_a_decision_taken_meanwhile() {
    let lib = lib();
    assert!(lib.cache_put_unless("cover_hd.v3.a", 10, "https://x/a.jpg", "cover_refreshed.a", 5).unwrap());
    lib.cache_put("cover_refreshed.a", 20, "A/cover.jpg").unwrap();
    // Looked up from 15 on: the decision at 20 came meanwhile.
    assert!(!lib.cache_put_unless("cover_hd.v3.a", 30, "https://x/old.jpg", "cover_refreshed.a", 15).unwrap());
    assert_eq!(lib.cache_get("cover_hd.v3.a").unwrap(), Some((10, "https://x/a.jpg".to_owned())));
    // Looked up after it: put.
    assert!(lib.cache_put_unless("cover_hd.v3.a", 40, "https://x/new.jpg", "cover_refreshed.a", 25).unwrap());
}

/// A release's files and its cover file are its places; a cover url and a
/// file in the Trash are not.
#[test]
fn the_places_of_a_releases_files_are_its_tracks_and_its_cover() {
    let lib = lib();
    let t = file_track(&lib, "Song", &["Band"], "LP", 200_000);
    let release = lib.get_track_row(t).unwrap().unwrap().release_id.unwrap();
    let mut r = lib.get_release(release).unwrap().unwrap();
    r.cover_ref = Some("Band/LP/cover.jpg".into());
    lib.upsert_release(&r).unwrap();
    let mut web = Release::new("Stream", ArtistCredit::default());
    web.cover_ref = Some("https://x/a.jpg".into());
    lib.upsert_release(&web).unwrap();
    let places = lib.release_file_places().unwrap();
    assert_eq!(places.len(), 2, "{places:?}");
    assert!(places.iter().all(|(id, _)| *id == release));
    assert!(places.iter().any(|(_, p)| p == "Band/LP/cover.jpg"));
    let source = lib.active_source(t).unwrap().unwrap();
    lib.trash_source(source.id, None).unwrap();
    assert_eq!(lib.release_file_places().unwrap().len(), 1);
}

/// A refresh's cover ref, palette and cached answers go in at once.
#[test]
fn a_cover_refresh_settles_ref_palette_and_answers_together() {
    let lib = lib();
    let t = file_track(&lib, "Song", &["Band"], "LP", 200_000);
    let id = lib.get_track_row(t).unwrap().unwrap().release_id.unwrap();
    lib.cache_put("cover_hd.v3.x", 1, "https://x/single.jpg").unwrap();
    let mut palette = nikgob_core::model::Palette::new(id, 0xFF11_2233);
    palette.ambient_blur = Some(vec![1, 2, 3]);
    let puts = vec![("cover_refreshed.x".to_owned(), "Band/LP/cover.jpg".to_owned())];
    lib.settle_cover(id, Some("Band/LP/cover.jpg"), Some(&palette), 50, &puts, &["cover_hd.v3.x".to_owned()]).unwrap();
    assert_eq!(lib.get_release(id).unwrap().unwrap().cover_ref.as_deref(), Some("Band/LP/cover.jpg"));
    assert_eq!(lib.get_palette(id).unwrap().map(|p| (p.seed_argb, p.ambient_blur)), Some((0xFF11_2233, Some(vec![1, 2, 3]))));
    assert_eq!(lib.cache_get("cover_refreshed.x").unwrap(), Some((50, "Band/LP/cover.jpg".to_owned())));
    assert_eq!(lib.cache_get("cover_hd.v3.x").unwrap(), None);
    // A lookup begun before it puts nothing after it.
    assert!(!lib.cache_put_unless("cover_hd.v3.x", 60, "https://x/old.jpg", "cover_refreshed.x", 40).unwrap());
}

#[test]
fn a_cached_answer_is_dropped_by_its_key_alone() {
    let lib = lib();
    lib.cache_put("cover_better.v2.a", 1, "x").unwrap();
    lib.cache_put("cover_better.v2.ab", 1, "y").unwrap();
    lib.cache_drop("cover_better.v2.a").unwrap();
    assert!(lib.cache_get("cover_better.v2.a").unwrap().is_none());
    assert!(lib.cache_get("cover_better.v2.ab").unwrap().is_some(), "another key");
    lib.cache_drop("cover_better.v2.a").unwrap();
}

/// A track with a file: `names` credited (joined by « & »), on its album.
fn file_track(lib: &Library, title: &str, names: &[&str], album: &str, ms: u32) -> TrackId {
    let mut credit = ArtistCredit::default();
    for (i, n) in names.iter().enumerate() {
        let a = lib.upsert_artist(&Artist::new(*n)).unwrap();
        credit.0.push(nikgob_core::model::ArtistCreditPart {
            artist_id: Some(a.id),
            name: (*n).to_owned(),
            join_phrase: if i + 1 < names.len() { " & ".into() } else { String::new() },
        });
    }
    let release = lib.upsert_release(&Release::new(album, credit.clone())).unwrap();
    let mut t = Track::new(title, credit);
    t.release_id = Some(release.id);
    t.duration_ms = Some(ms);
    let t = lib.upsert_track(&t).unwrap();
    lib.add_source(&Source::new(t.id, SourceKind::LocalFile, format!("Music/{}.opus", t.id), Codec::Opus))
        .unwrap();
    t.id
}

/// Once: a stream that is a file of its album under a title in another
/// script goes into the file, its title an alias the search finds; a
/// stream of another album, another artist, another length or a crowded
/// length stays, and so does one whose file has the service already.
#[test]
fn a_stream_titled_in_another_script_goes_into_its_file_once() {
    let lib = lib();
    let ost = "MADE IN ABYSS ORIGINAL SOUNDTRACK 3";
    let belaf = file_track(&lib, "Belaf's Lullaby", &["Kevin Penkin"], ost, 199_950);
    let gravity = file_track(&lib, "Gravity", &["Kevin Penkin"], ost, 240_000);
    file_track(&lib, "Hanezeve", &["Kevin Penkin"], ost, 241_200);
    let faith = file_track(&lib, "Faith", &["Kevin Penkin"], "MADE IN ABYSS ORIGINAL SOUNDTRACK 2", 150_000);
    let song = |id: &str, title: &str, artist: &str, album: &str, secs: u64| {
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
        t.artists = vec![ArtistRef::new(None, artist)];
        t.album = Some(AlbumRef::new(None, album));
        t.duration_ms = Some(secs * 1000);
        let id = lib.ensure_stream_tracks(&[t]).unwrap()[0];
        let p = lib.create_playlist(&format!("p {id}")).unwrap();
        lib.playlist_add(p.id, id).unwrap();
        id
    };
    let jp = song("ytbelaf0001", "ベラフの子守歌", "Kevin Penkin", ost, 200);
    let other_album = song("ytfaith0001", "信仰", "Kevin Penkin", "MADE IN ABYSS ORIGINAL SOUNDTRACK", 150);
    let other_artist = song("ytstrange01", "知らない歌", "Someone Else", ost, 200);
    let crowded = song("ytcrowd0001", "重力", "Kevin Penkin", ost, 241);
    let latin = song("ytlatin0001", "Belafs Lullaby Remake", "Kevin Penkin", ost, 200);
    let tracks = lib.count_tracks(TrackFilter::All).unwrap();

    assert_eq!(lib.merge_other_script_titles().unwrap(), 1);
    assert!(lib.get_track(jp).unwrap().is_none());
    assert_eq!(lib.track_by_remote(&RemoteId::new(Service::Youtube, "ytbelaf0001")).unwrap(), Some(belaf));
    assert_eq!(lib.get_track(belaf).unwrap().unwrap().title, "Belaf's Lullaby", "the file's title stays");
    assert_eq!(lib.track_aliases(belaf).unwrap(), ["ベラフの子守歌"]);
    assert_eq!(lib.search("ベラフの子守歌", 5).unwrap().tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [belaf]);
    assert_eq!(lib.count_tracks(TrackFilter::All).unwrap(), tracks - 1);
    for t in [other_album, other_artist, crowded, latin] {
        assert!(lib.get_track(t).unwrap().is_some(), "{t} stays");
    }
    assert!(lib.track_aliases(gravity).unwrap().is_empty() && lib.track_aliases(faith).unwrap().is_empty());
    lib.rebuild_search_index().unwrap();
    assert_eq!(lib.search("ベラフの子守歌", 5).unwrap().tracks.iter().map(|t| t.id).collect::<Vec<_>>(), [belaf], "the rebuilt index knows the alias");
    // Once: a twin made now stays.
    let again = song("ytbelaf0002", "ベラフの子守歌", "Kevin Penkin", ost, 200);
    assert_eq!(lib.merge_other_script_titles().unwrap(), 0);
    assert!(lib.get_track(again).unwrap().is_some());
    // The alias goes with its track into another one.
    lib.merge_track_into(belaf, gravity).unwrap();
    assert_eq!(lib.track_aliases(gravity).unwrap(), ["ベラフの子守歌"]);
}

/// A playlist in an album's order: the streams between two files of a disc,
/// as many as the places between, are those files — by their lengths, or,
/// of unknown length, by a title in another script. A run that does not
/// fill its gap, a stream of another length, a title of unknown length in
/// the same script, or a file the playlist has already stays as it is.
#[test]
fn streams_between_two_files_of_an_album_in_a_playlist_are_its_files() {
    let lib = lib();
    let ost = "MADE IN ABYSS ORIGINAL SOUNDTRACK 3";
    let artist = lib.upsert_artist(&Artist::new("Kevin Penkin")).unwrap();
    let credit = ArtistCredit::single("Kevin Penkin", Some(artist.id));
    let release = lib.upsert_release(&Release::new(ost, credit.clone())).unwrap();
    let file = |no: u32, title: &str, ms: u32| {
        let mut t = Track::new(title, credit.clone());
        t.release_id = Some(release.id);
        t.disc_no = 2;
        t.track_no = no;
        t.duration_ms = Some(ms);
        let t = lib.upsert_track(&t).unwrap();
        lib.add_source(&Source::new(t.id, SourceKind::LocalFile, format!("Music/{no}.opus"), Codec::Opus)).unwrap();
        t.id
    };
    let f: Vec<TrackId> = [
        (1, "Capital of the Unreturned", 156_957),
        (2, "Belaf's Lullaby", 199_950),
        (3, "Doll x Dragon", 162_911),
        (4, "Counterpoint of Abyss", 259_197),
        (5, "VOH", 459_782),
        (6, "Ouni", 202_299),
        (7, "I. AM. BURNING. MAN", 149_385),
        (8, "Bird x Sound", 202_017),
        (9, "Vueko", 216_310),
    ]
    .into_iter()
    .map(|(n, t, ms)| file(n, t, ms))
    .collect();
    let stream = |id: &str, title: &str, artist: &str, secs: Option<u64>| {
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
        t.artists = vec![ArtistRef::new(None, artist)];
        t.duration_ms = secs.map(|s| s * 1000);
        lib.ensure_stream_tracks(&[t]).unwrap()[0]
    };
    let belaf = stream("ytbelaf0001", "ベラフの子守歌", "Release", None);
    let doll = stream("ytdoll00001", "Ningyō x 龍", "Kevin Penkin", Some(163));
    let bird = stream("ytbird00001", "Tori x Onkyō", "Kevin Penkin", Some(203));
    let p = lib.create_playlist("Made in Abyss OST 3").unwrap();
    lib.playlist_add_many(p.id, &[f[0], belaf, doll, f[3], f[5], bird, f[8]]).unwrap();
    assert_eq!(lib.fold_playlist_gaps(p.id).unwrap(), 2);
    let ids: Vec<TrackId> = lib.playlist_entries(p.id, 0, 10).unwrap().iter().map(|e| e.track.id).collect();
    assert_eq!(ids, [f[0], f[1], f[2], f[3], f[5], bird, f[8]], "a gap of two places with one stream stays");
    assert_eq!(lib.track_aliases(f[1]).unwrap(), ["ベラフの子守歌"]);
    assert_eq!(lib.track_aliases(f[2]).unwrap(), ["Ningyō x 龍"]);
    assert_eq!(lib.track_by_remote(&RemoteId::new(Service::Youtube, "ytdoll00001")).unwrap(), Some(f[2]));
    assert_eq!(lib.get_track(f[1]).unwrap().unwrap().title, "Belaf's Lullaby");

    // What stays.
    let long = stream("ytlong00001", "ベラフの子守歌 (Extended)", "Kevin Penkin", Some(300));
    let latin = stream("ytlatin0001", "Lullaby", "Someone", None);
    let again = stream("ytagain0001", "ベラフの子守歌", "Release", None);
    for (name, list, why) in [
        ("Long", vec![f[0], long, f[2]], "another length"),
        ("Latin", vec![f[2], latin, f[4]], "a title to compare"),
        ("Back", vec![f[3], again, f[1]], "the other way round"),
        ("Has it", vec![f[0], again, f[2], f[1]], "the file is in the playlist already"),
    ] {
        let q = lib.create_playlist(name).unwrap();
        lib.playlist_add_many(q.id, &list).unwrap();
        assert_eq!(lib.fold_playlist_gaps(q.id).unwrap(), 0, "{why}");
    }
    for t in [long, latin, again] {
        assert!(lib.get_track(t).unwrap().is_some());
    }
}

/// A file that has the stream's service already is no file of another
/// stream of it under another title.
#[test]
fn a_file_with_the_service_already_takes_no_stream_in_another_script() {
    let lib = lib();
    let ost = "MADE IN ABYSS ORIGINAL SOUNDTRACK 3";
    let belaf = file_track(&lib, "Belaf's Lullaby", &["Kevin Penkin"], ost, 199_950);
    let mut own = StreamTrack::new(RemoteId::new(Service::Youtube, "ytownbelaf1"), "Belaf's Lullaby");
    own.artists = vec![ArtistRef::new(None, "Kevin Penkin")];
    own.duration_ms = Some(200_000);
    lib.attach_stream_source(belaf, &own).unwrap();
    let mut jp = StreamTrack::new(RemoteId::new(Service::Youtube, "ytbelaf0001"), "ベラフの子守歌");
    jp.artists = vec![ArtistRef::new(None, "Kevin Penkin")];
    jp.album = Some(AlbumRef::new(None, ost));
    jp.duration_ms = Some(200_000);
    let jp = lib.ensure_stream_tracks(&[jp]).unwrap()[0];
    lib.like(jp).unwrap();
    assert_eq!(lib.merge_other_script_titles().unwrap(), 0);
    assert!(lib.get_track(jp).unwrap().is_some());
}

/// A YouTube track by `uploader`, a music video when `clip`, without an album.
fn yt(id: &str, title: &str, uploader: &str, ms: u64, clip: bool) -> StreamTrack {
    let mut t = yt_variant(id, title, 0);
    t.duration_ms = Some(ms);
    t.artists[0].name = uploader.into();
    t.artists[0].id = None;
    t.album = None;
    if clip {
        t.kind = nikgob_core::streaming::TrackKind::Video;
    }
    t
}

#[test]
fn the_v3_repair_folds_shared_artists_and_clips_into_their_files() {
    let lib = lib();
    let river = file_track(
        &lib,
        "Underground River (opening version ft. Raj Ramayya)",
        &["Kevin Penkin", "Raj Ramayya"],
        "MADE IN ABYSS ORIGINAL SOUNDTRACK",
        121_573,
    );
    let reason = file_track(&lib, "There is a reason (RUS COVER)", &["j.am"], "There is a reason (RUS COVER)", 292_033);
    let solo_title = "Solo Leveling Season 2 -Arise from the Shadow- Opening | \"ReawakeR\" by LiSA feat Felix of Stray Kids";
    let solo = file_track(&lib, solo_title, &["Crunchyroll"], solo_title, 100_152);
    let aiyou = file_track(&lib, "AIYOU", &["Eve"], "AIYOU", 159_896);
    let this_game = file_track(&lib, "This game", &["鈴木このみ"], "This game", 284_307);

    let mut river_yt = yt(
        "yt-river",
        "Underground River (opening version ft. Raj Ramayya) (feat. Raj Ramayya)",
        "Raj Ramayya",
        122_000,
        false,
    );
    // On the Japanese edition of the album: another album title.
    let mut album = yt_variant("yt-x", "x", 0).album.unwrap();
    album.title = "TVアニメ「メイドインアビス」オリジナルサウンドトラック".into();
    album.id = Some(RemoteId::new(Service::Youtube, "yt-alb-abyss"));
    album.artists = river_yt.artists.clone();
    river_yt.album = Some(album);
    let pairs = [
        (separate(&lib, &river_yt), river),
        (
            separate(
                &lib,
                &yt("yt-reason", "【j.am】 There is a reason 【NO GAME NO LIFE // RUS Cover】(Fobia)", "higanbanban", 293_000, true),
            ),
            reason,
        ),
        (separate(&lib, &yt("yt-solo", solo_title, "Crunchyroll", 101_000, true)), solo),
        (separate(&lib, &yt("yt-aiyou", "AIYOU - Eve Music Video", "Eve", 165_000, true)), aiyou),
    ];
    let cover = separate(
        &lib,
        &yt("yt-game", "[No Game No Life на русском] This Game [Onsa Media]", "Onsa Media Underground", 304_000, true),
    );
    let p = lib.create_playlist("P").unwrap();
    for (stream, _) in &pairs {
        lib.like(*stream).unwrap();
        lib.playlist_add_many(p.id, &[*stream]).unwrap();
    }
    lib.like(cover).unwrap();

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 4);
    for (stream, file) in pairs {
        assert!(lib.get_track(stream).unwrap().is_none(), "{stream} merged");
        assert!(lib.is_liked(file).unwrap(), "the like moved");
        assert_eq!(lib.active_source(file).unwrap().unwrap().kind, SourceKind::LocalFile, "the file plays");
    }
    let entries = lib.playlist_entries(p.id, 0, 10).unwrap();
    assert_eq!(
        entries.iter().map(|e| e.entry.track_id).collect::<Vec<_>>(),
        vec![river, reason, solo, aiyou],
        "playlist entries moved"
    );
    assert!(lib.get_track(cover).unwrap().is_some(), "a cover by another artist stays");
    assert!(!lib.is_liked(this_game).unwrap());
}

#[test]
fn a_new_liked_clip_lands_on_the_file_of_its_song() {
    let lib = lib();
    let aiyou = file_track(&lib, "AIYOU", &["Eve"], "AIYOU", 159_896);
    let this_game = file_track(&lib, "This game", &["鈴木このみ"], "This game", 284_307);
    let clip = yt("yt-aiyou", "AIYOU - Eve Music Video", "Eve", 165_000, true);
    assert_eq!(lib.upsert_stream_track(&clip).unwrap(), aiyou);
    assert_eq!(lib.active_source(aiyou).unwrap().unwrap().kind, SourceKind::LocalFile);
    let far = yt("yt-aiyou-long", "AIYOU - Eve Music Video", "Eve", 200_000, true);
    assert_ne!(lib.upsert_stream_track(&far).unwrap(), aiyou, "40 s longer is another cut");
    let cover = yt("yt-game", "[No Game No Life на русском] This Game [Onsa Media]", "Onsa Media Underground", 304_000, true);
    assert_ne!(lib.upsert_stream_track(&cover).unwrap(), this_game);
    let river = file_track(
        &lib,
        "Underground River (opening version ft. Raj Ramayya)",
        &["Kevin Penkin", "Raj Ramayya"],
        "MADE IN ABYSS ORIGINAL SOUNDTRACK",
        121_573,
    );
    let song = yt(
        "yt-river",
        "Underground River (opening version ft. Raj Ramayya) (feat. Raj Ramayya)",
        "Raj Ramayya",
        122_000,
        false,
    );
    assert_eq!(lib.upsert_stream_track(&song).unwrap(), river, "a shared artist is enough");
}

#[test]
fn a_transliterated_file_and_its_cyrillic_stream_are_one_track_shown_in_cyrillic() {
    let lib = lib();
    let file = file_track(&lib, "ChETYRE UKRAINKI", &["MORGENSHTERN"], "LEGENDARNAJa PYL'", 122_760);
    // Liked on YouTube Music before the rule: a track of its own.
    let mut stream = yt("yt-4", "ЧЕТЫРЕ УКРАИНКИ", "MORGENSHTERN", 123_000, false);
    let mut album = yt_variant("yt-x", "x", 0).album.unwrap();
    album.title = "ЛЕГЕНДАРНАЯ ПЫЛЬ".into();
    album.id = Some(RemoteId::new(Service::Youtube, "yt-alb-pyl"));
    album.artists = stream.artists.clone();
    stream.album = Some(album);
    let twin = separate(&lib, &stream);
    lib.like(twin).unwrap();
    let other = separate(&lib, &yt("yt-5", "ТРИ УКРАИНКИ", "MORGENSHTERN", 123_000, false));
    // A library repaired by v3 is repaired again.
    lib.write(|tx| meta_set(tx, "stream_duplicates_merged.v3", "1")).unwrap();

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 1);
    assert!(lib.get_track(twin).unwrap().is_none());
    assert!(lib.get_track(other).unwrap().is_some(), "another song stays");
    assert!(lib.is_liked(file).unwrap());
    let row = lib.get_track_row(file).unwrap().unwrap();
    assert_eq!(row.title, "ЧЕТЫРЕ УКРАИНКИ", "the Cyrillic spelling is shown");
    assert_eq!(row.album.as_deref(), Some("ЛЕГЕНДАРНАЯ ПЫЛЬ"));
    assert_eq!(lib.active_source(file).unwrap().unwrap().kind, SourceKind::LocalFile);
}

#[test]
fn a_new_cyrillic_stream_lands_on_its_transliterated_file() {
    let lib = lib();
    let file = file_track(&lib, "ChETYRE UKRAINKI", &["MORGENSHTERN"], "LEGENDARNAJa PYL'", 122_760);
    let stream = yt("yt-4", "ЧЕТЫРЕ УКРАИНКИ", "Моргенштерн", 123_000, false);
    assert_eq!(lib.upsert_stream_track(&stream).unwrap(), file);
    assert_eq!(lib.get_track_row(file).unwrap().unwrap().title, "ЧЕТЫРЕ УКРАИНКИ");
    // No Cyrillic album came: the album keeps its spelling.
    assert_eq!(lib.get_track_row(file).unwrap().unwrap().album.as_deref(), Some("LEGENDARNAJa PYL'"));
}

#[test]
fn an_album_with_one_file_learns_its_whole_tracklist_from_a_service() {
    let lib = lib();
    let file = file_track(&lib, "ChETYRE UKRAINKI", &["MORGENSHTERN"], "LEGENDARNAJa PYL'", 122_760);
    let release = lib.get_track(file).unwrap().unwrap().release_id.unwrap();
    let mut album = nikgob_core::streaming::StreamAlbum {
        id: RemoteId::new(Service::Deezer, "dz-pyl"),
        title: "ЛЕГЕНДАРНАЯ ПЫЛЬ".into(),
        artists: vec![nikgob_core::streaming::ArtistRef::new(None, "MORGENSHTERN")],
        year: Some(2020),
        release_date: None,
        release_type: Default::default(),
        cover_url: None,
        total_tracks: Some(3),
        tracks: Vec::new(),
    };
    for (no, title, ms) in [(1, "ПРОЛОГ", 90_000), (2, "ЧЕТЫРЕ УКРАИНКИ", 123_000), (3, "ЭПИЛОГ", 100_000)] {
        let mut t = StreamTrack::new(RemoteId::new(Service::Deezer, format!("dz-{no}")), title);
        t.artists = album.artists.clone();
        t.track_no = Some(no);
        t.duration_ms = Some(ms);
        album.tracks.push(t);
    }
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 2);
    let rows = lib.tracks_of_release_all(release).unwrap();
    assert_eq!(
        rows.iter().map(|r| (r.track_no, r.title.as_str(), r.has_local)).collect::<Vec<_>>(),
        [(1, "ПРОЛОГ", false), (2, "ЧЕТЫРЕ УКРАИНКИ", true), (3, "ЭПИЛОГ", false)]
    );
    assert_eq!(rows[1].id, file, "the file is the album's second song");
    let r = lib.get_release(release).unwrap().unwrap();
    assert_eq!((r.title.as_str(), r.total_tracks), ("ЛЕГЕНДАРНАЯ ПЫЛЬ", Some(3)));
    assert_eq!(lib.release_by_remote(&album.id).unwrap(), Some(release));
    assert_eq!(lib.count_tracks(TrackFilter::All).unwrap(), 1, "the missing songs stay outside the library");
    let p = lib.release_progress(release).unwrap().unwrap();
    assert_eq!((p.local, p.total), (1, 3), "«1 из 3»");
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 0, "nothing twice");
}

/// «MADE IN ABYSS ORIGINAL SOUNDTRACK 4» (20 songs) as the library had it:
/// two of its files, and the same two songs as YouTube Music names them,
/// added as stream tracks of the release at the same places:
/// `(release, [file 4, file 8], [stream 4, stream 8])`.
fn abyss(lib: &Library) -> (ReleaseId, [TrackId; 2], [TrackId; 2]) {
    let kevin = lib.upsert_artist(&Artist::new("Kevin Penkin")).unwrap();
    let immi = lib.upsert_artist(&Artist::new("immi")).unwrap();
    let mut release = Release::new(
        "MADE IN ABYSS ORIGINAL SOUNDTRACK 4",
        ArtistCredit::single("Kevin Penkin", Some(kevin.id)),
    );
    release.total_tracks = Some(20);
    let release = lib.upsert_release(&release).unwrap();
    let mut pair = ArtistCredit::single("Kevin Penkin", Some(kevin.id));
    pair.push(" & ", "immi", Some(immi.id));
    let files = [
        abyss_file(lib, release.id, "KATSURAKUTEI", ArtistCredit::single("Kevin Penkin", Some(kevin.id)), 4, 124_853),
        abyss_file(lib, release.id, "RIKO NIKUNABE", pair, 8, 141_669),
    ];
    let stream = |id: &str, title: &str, artist: &str, no: u32, ms: u64| {
        let t = separate(lib, &yt(id, title, artist, ms, false));
        // The credit as YouTube gave it: one name for the pair.
        let credit = format!(r#"[{{"artist_id":null,"name":"{artist}","join_phrase":""}}]"#);
        lib.write(|tx| {
            tx.execute(
                "UPDATE track SET release_id = ?2, disc_no = 1, track_no = ?3, artist_credit = ?4 WHERE id = ?1",
                params![t.to_string(), release.id.to_string(), no, credit],
            )?;
            Ok(())
        })
        .unwrap();
        t
    };
    let streams = [
        stream("feFFauF1GWk", "滑落亭", "Kevin Penkin", 4, 125_000),
        stream("aZY3gguR2uM", "Riko肉鍋", "Kevin Penkin、immi", 8, 142_000),
    ];
    (release.id, files, streams)
}

fn abyss_file(lib: &Library, release: ReleaseId, title: &str, credit: ArtistCredit, no: u32, ms: u32) -> TrackId {
    let mut t = Track::new(title, credit);
    t.release_id = Some(release);
    t.disc_no = 1;
    t.track_no = no;
    t.duration_ms = Some(ms);
    let t = lib.upsert_track(&t).unwrap();
    lib.add_source(&Source::new(t.id, SourceKind::LocalFile, format!("Music/{release}/{no:02} {title}.opus"), Codec::Opus))
        .unwrap();
    t.id
}

#[test]
fn one_place_of_one_release_is_one_song_whatever_the_titles() {
    let place = Some(("abyss-4".to_owned(), 1, 4));
    let file = Song::new("KATSURAKUTEI", "Kevin Penkin", None, Some(124_853), None).at(place.clone());
    let service = Song::new("滑落亭", "Kevin Penkin", None, Some(125_000), None).at(place.clone());
    assert!(file.same(&service));
    assert!(!file.same(&Song { place: None, ..service.clone() }), "no place, no rule");
    let elsewhere = Song { place: Some(("abyss-4".into(), 1, 5)), ..service.clone() };
    assert!(!file.same(&elsewhere), "another number");
    let other_album = Song { place: Some(("abyss-3".into(), 1, 4)), ..service.clone() };
    assert!(!file.same(&other_album), "another release");
    let far = Song { duration_ms: Some(127_000), ..service.clone() };
    assert!(!file.same(&far), "2.1 s apart");
    let stranger = Song::new("滑落亭", "Someone Else", None, Some(125_000), None).at(place.clone());
    assert!(!file.same(&stranger), "no shared artist");
    let isrc = Song { isrc: Some("ZZFAK9900009".into()), ..service.clone() };
    let both = Song { isrc: Some("ZZFAK9900001".into()), ..file.clone() };
    assert!(!both.same(&isrc), "two different ISRCs");
    // The credits overlap name by name.
    let place8 = Some(("abyss-4".to_owned(), 1, 8));
    let file = Song::new("RIKO NIKUNABE", "Kevin Penkin", None, Some(141_669), None)
        .with_names(&["Kevin Penkin", "immi"])
        .at(place8.clone());
    let service = Song::new("Riko肉鍋", "Kevin Penkin、immi", None, Some(142_000), None)
        .with_names(&["Kevin Penkin、immi"])
        .at(place8.clone());
    assert!(file.same(&service) && service.same(&file));
    let guest = Song::new("Riko肉鍋", "immi", None, Some(142_000), None).at(place8);
    assert!(file.same(&guest), "a guest of the file is an artist of it");
    assert_eq!(same::credit_keys("Kevin Penkin、immi"), ["kevin penkin", "immi"]);
    assert_eq!(same::credit_keys("A × B feat. C"), ["a", "b", "c"]);
    assert_eq!(same::main_artist_key("Kevin Penkin、immi"), "kevin penkin");
}

#[test]
fn the_v5_repair_folds_the_service_titles_into_the_files_at_their_places() {
    let lib = lib();
    let (release, files, streams) = abyss(&lib);
    // Two files at one place stay two: a wrong tag is no duplicate.
    let kevin = ArtistCredit::single("Kevin Penkin", None);
    let lullaby = abyss_file(&lib, release, "Gaburoon Memory Lullaby", kevin.clone(), 9, 83_963);
    let twin = abyss_file(&lib, release, "Gaburoon Memory Lullaby (Inst.)", kevin, 9, 83_500);
    lib.like(streams[0]).unwrap();
    let p = lib.create_playlist("Бездна").unwrap();
    lib.playlist_add(p.id, streams[1]).unwrap();
    let count = |lib: &Library| -> i64 {
        lib.read(|c| {
            Ok(c.query_row(
                "SELECT count(*) FROM track WHERE release_id = ?1 AND deleted_at IS NULL",
                [release.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    assert_eq!(count(&lib), 6, "22 of 20 in small");
    // A library repaired by v4 is repaired again.
    lib.write(|tx| meta_set(tx, "stream_duplicates_merged.v4", "1")).unwrap();

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 2);
    assert_eq!(count(&lib), 4);
    for (file, stream, video) in [(files[0], streams[0], "feFFauF1GWk"), (files[1], streams[1], "aZY3gguR2uM")] {
        assert!(lib.get_track(stream).unwrap().is_none(), "{video}: merged");
        let sources = lib.sources_of_track(file).unwrap();
        assert!(sources.iter().any(|s| s.kind == SourceKind::Youtube && s.locator == video), "{video}: its source moved");
        assert_eq!(lib.active_source(file).unwrap().unwrap().kind, SourceKind::LocalFile, "the file plays");
    }
    assert!(lib.is_liked(files[0]).unwrap(), "the like moved");
    let entries = lib.playlist_entries(p.id, 0, 10).unwrap();
    assert_eq!(entries.iter().map(|e| e.track.id).collect::<Vec<_>>(), [files[1]], "the playlist entry moved");
    assert_eq!(lib.get_track_row(files[0]).unwrap().unwrap().title, "KATSURAKUTEI", "the file keeps its title");
    assert!(lib.get_track(lullaby).unwrap().is_some() && lib.get_track(twin).unwrap().is_some(), "two files stay two");
    let rows = lib.tracks_of_release_all(release).unwrap();
    assert_eq!(
        rows.iter().map(|r| (r.track_no, r.title.as_str())).collect::<Vec<_>>(),
        [(4, "KATSURAKUTEI"), (8, "RIKO NIKUNABE"), (9, "Gaburoon Memory Lullaby"), (9, "Gaburoon Memory Lullaby (Inst.)")]
    );
    let progress = lib.release_progress(release).unwrap().unwrap();
    assert_eq!((progress.local, progress.total), (4, 20));
    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0, "once");
}

/// «MADE IN ABYSS ORIGINAL SOUNDTRACK 3» on two discs: YouTube Music
/// numbers them as one, so its 4 and 5 are the files 2-1 and 2-2, and its
/// «ベラフの子守歌» credits the character who sings it, not the composer.
#[test]
fn a_service_numbering_the_discs_as_one_finds_the_files_of_the_second() {
    let lib = lib();
    let kevin = lib.upsert_artist(&Artist::new("Kevin Penkin")).unwrap();
    let credit = || ArtistCredit::single("Kevin Penkin", Some(kevin.id));
    let release = lib
        .upsert_release(&Release::new("MADE IN ABYSS ORIGINAL SOUNDTRACK 3", credit()))
        .unwrap()
        .id;
    abyss_file(&lib, release, "Tomorrowland", credit(), 1, 120_000);
    // As long as the songs give or take three seconds: no length alone
    // tells them apart.
    abyss_file(&lib, release, "Eyes of Irumyuui", credit(), 2, 199_561);
    abyss_file(&lib, release, "Mallets of Abyss", credit(), 3, 165_984);
    let belaf = abyss_file(&lib, release, "Belaf's Lullaby", credit(), 1, 199_950);
    let doll = abyss_file(&lib, release, "Doll x Dragon", credit(), 2, 162_911);
    lib.write(|tx| {
        tx.execute("UPDATE track SET disc_no = 2 WHERE id IN (?1, ?2)", params![belaf.to_string(), doll.to_string()])?;
        Ok(())
    })
    .unwrap();
    let stream = |id: &str, title: &str, credit: &str, no: u32, ms: u64| {
        let t = separate(&lib, &yt(id, title, "Kevin Penkin", ms, false));
        lib.write(|tx| {
            tx.execute(
                "UPDATE track SET release_id = ?2, disc_no = 1, track_no = ?3, artist_credit = ?4 WHERE id = ?1",
                params![t.to_string(), release.to_string(), no, credit],
            )?;
            Ok(())
        })
        .unwrap();
        t
    };
    let jp = stream(
        "BCBcTjDEnmM",
        "ベラフの子守歌",
        r#"[{"artist_id":null,"name":"ベラフ","join_phrase":"（CV："},{"artist_id":null,"name":"斎賀みつき","join_phrase":"）"}]"#,
        4,
        200_000,
    );
    let kevin_credit = r#"[{"artist_id":null,"name":"Kevin Penkin","join_phrase":""}]"#;
    let mixed = stream("Kxfcg5COTRg", "Ningyō x 龍", kevin_credit, 5, 163_000);
    // Past both discs: no file there.
    let past = stream("pastdiscs01", "VOH", kevin_credit, 6, 162_000);

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 2);
    for (stream, file, video) in [(jp, belaf, "BCBcTjDEnmM"), (mixed, doll, "Kxfcg5COTRg")] {
        assert!(lib.get_track(stream).unwrap().is_none(), "{video}: merged");
        let sources = lib.sources_of_track(file).unwrap();
        assert!(sources.iter().any(|s| s.locator == video), "{video}: its source moved to the file");
    }
    assert!(lib.get_track(past).unwrap().is_some(), "a number past the discs stays");
}

#[test]
fn an_album_page_lists_each_place_once() {
    let lib = lib();
    let (release, files, streams) = abyss(&lib);
    // Before any repair: the service's titles at the places of the files
    // are not listed (and not counted) twice.
    let rows = lib.tracks_of_release_all(release).unwrap();
    assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), files);
    // A liked one is listed: it is in the library.
    lib.like(streams[1]).unwrap();
    assert_eq!(lib.tracks_of_release_all(release).unwrap().len(), 3);
}

#[test]
fn a_tracklist_from_a_service_lands_on_the_files_at_their_places() {
    let lib = lib();
    let (release, files, streams) = abyss(&lib);
    // As before the whole tracklist was added: only the files.
    for t in streams {
        lib.write(|tx| {
            tx.execute("DELETE FROM source WHERE track_id = ?1", [t.to_string()])?;
            tx.execute("DELETE FROM external_id WHERE local_id = ?1", [t.to_string()])?;
            tx.execute("DELETE FROM track WHERE id = ?1", [t.to_string()])?;
            Ok(())
        })
        .unwrap();
    }
    let artists = vec![nikgob_core::streaming::ArtistRef::new(None, "Kevin Penkin")];
    let mut album = StreamAlbum {
        id: RemoteId::new(Service::Youtube, "MPREb_abyss4"),
        title: "MADE IN ABYSS ORIGINAL SOUNDTRACK 4".into(),
        artists: artists.clone(),
        year: Some(2026),
        release_date: None,
        release_type: Default::default(),
        cover_url: None,
        total_tracks: Some(20),
        tracks: Vec::new(),
    };
    for (no, id, title, artist, ms) in [
        (3, "yt-3", "Cravagli", "Kevin Penkin", 126_000),
        (4, "feFFauF1GWk", "滑落亭", "Kevin Penkin", 125_000),
        (8, "aZY3gguR2uM", "Riko肉鍋", "Kevin Penkin、immi", 142_000),
    ] {
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
        t.artists = vec![nikgob_core::streaming::ArtistRef::new(None, artist)];
        t.track_no = Some(no);
        t.duration_ms = Some(ms);
        album.tracks.push(t);
    }
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 1, "only «Cravagli» is new");
    let rows = lib.tracks_of_release_all(release).unwrap();
    assert_eq!(
        rows.iter().map(|r| (r.track_no, r.title.as_str(), r.has_local)).collect::<Vec<_>>(),
        [(3, "Cravagli", false), (4, "KATSURAKUTEI", true), (8, "RIKO NIKUNABE", true)]
    );
    for (file, video) in [(files[0], "feFFauF1GWk"), (files[1], "aZY3gguR2uM")] {
        assert!(lib.sources_of_track(file).unwrap().iter().any(|s| s.locator == video), "{video} is a source of the file");
    }
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 0, "nothing twice");
}

/// A stream track of YouTube at a place of `release` (as an adopted
/// tracklist leaves it), credited as one name.
fn stream_at(lib: &Library, release: ReleaseId, id: &str, title: &str, artist: &str, no: u32, ms: u64) -> TrackId {
    let t = separate(lib, &yt(id, title, artist, ms, false));
    let credit = format!(r#"[{{"artist_id":null,"name":"{artist}","join_phrase":""}}]"#);
    lib.write(|tx| {
        tx.execute(
            "UPDATE track SET release_id = ?2, disc_no = 1, track_no = ?3, artist_credit = ?4 WHERE id = ?1",
            params![t.to_string(), release.to_string(), no, credit],
        )?;
        Ok(())
    })
    .unwrap();
    t
}

fn release_of(lib: &Library, title: &str, artist: &str) -> ReleaseId {
    let a = lib.upsert_artist(&Artist::new(artist)).unwrap();
    lib.upsert_release(&Release::new(title, ArtistCredit::single(artist, Some(a.id)))).unwrap().id
}

const FOREVER: &str = "FOREVER (The Full Version)";
const DISPIRITO: &str = "AJ Dispirito";

fn forever_file(lib: &Library) -> (ReleaseId, TrackId) {
    let release = release_of(lib, FOREVER, DISPIRITO);
    let file = abyss_file(lib, release, FOREVER, ArtistCredit::single(DISPIRITO, None), 1, 310_000);
    (release, file)
}

fn forever_stream(video: &str) -> StreamTrack {
    let mut t = yt(video, FOREVER, DISPIRITO, 311_000, false);
    t.album = Some(AlbumRef::new(Some(RemoteId::new(Service::Youtube, "forever-album")), FOREVER));
    t.disc_no = Some(1);
    t.track_no = Some(1);
    t
}

fn assert_forever_downloaded(lib: &Library, release: ReleaseId, file: TrackId) {
    let tracks = lib.tracks_of_release_all(release).unwrap();
    assert_eq!(tracks.len(), 1);
    assert_eq!((tracks[0].id, tracks[0].track_no, tracks[0].duration_ms), (file, 1, Some(310_000)));
    assert_eq!(lib.active_source(file).unwrap().unwrap().kind, SourceKind::LocalFile);
    let progress = lib.release_progress(release).unwrap().unwrap();
    assert_eq!((progress.local, progress.total), (1, 1));
}

#[test]
fn forever_repairs_linked_likes_playlists_history_and_sources_once() {
    use nikgob_core::model::{EventContext, EventType};
    for versioned in [false, true] {
        let lib = lib();
        let (release, file) = forever_file(&lib);
        let song = forever_stream("forever-stream");
        let stream = separate(&lib, &song);
        lib.like_at(stream, 100).unwrap();
        lib.like_at(file, 200).unwrap();
        lib.link_recording(file, stream, "audio").unwrap();
        assert!(lib.is_liked(stream).unwrap() && lib.is_liked(file).unwrap());
        assert_eq!(lib.tracks_of_release_all(release).unwrap().len(), 2);
        assert_eq!(lib.liked_tracks(0, 10).unwrap().len(), 1);
        let list = lib.create_playlist("Stream").unwrap();
        let entry = lib.playlist_add(list.id, stream).unwrap();
        let both = lib.create_playlist("Both").unwrap();
        lib.playlist_add_many(both.id, &[stream, file]).unwrap();
        let play = lib.record_event(stream, EventType::Start, Some(SourceKind::Youtube), None, EventContext::Album).unwrap();
        lib.put_remote_like(&RemoteLike { remote: song.id.clone(), track_id: stream, pulled: true, seen_at: 1 }).unwrap();
        lib.add_track_alias(stream, "Forever alternate title", "merged").unwrap();
        let mut wish = WishlistItem::new(WishlistStatus::Waiting, 100);
        wish.track_id = Some(stream);
        lib.put_wishlist_item(&wish).unwrap();

        if versioned {
            lib.write(|tx| meta_set(tx, "stream_duplicates_merged.v7", "1")).unwrap();
            assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 1);
            assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0);
        } else {
            assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 1);
        }
        assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
        assert_forever_downloaded(&lib, release, file);
        assert!(lib.get_track(stream).unwrap().is_none());
        assert!(lib.is_liked(file).unwrap());
        let likes = lib.liked_tracks(0, 10).unwrap();
        assert_eq!(likes.len(), 1);
        assert_eq!(likes[0].id, file);
        let at: i64 = lib.read_one(|c| Ok(c.query_row(
            "SELECT updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0",
            [file.to_string()], |r| r.get(0),
        )?)).unwrap();
        assert_eq!(at, 100);
        assert_eq!(lib.track_by_remote(&song.id).unwrap(), Some(file));
        assert_eq!(lib.remote_likes_of(file).unwrap()[0].remote, song.id);
        assert!(lib.sources_of_track(file).unwrap().iter().any(|s| s.locator == song.id.id));
        let moved = lib.playlist_entries(list.id, 0, 10).unwrap();
        assert_eq!((moved[0].entry.id, moved[0].track.id), (entry.id, file));
        let entries = lib.playlist_entries(both.id, 0, 10).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].track.id, file);
        assert_eq!(lib.events_of_track(file, 10).unwrap()[0].id, play.id);
        assert_eq!(lib.track_aliases(file).unwrap(), ["Forever alternate title"]);
        assert!(lib.track_aliases(stream).unwrap().is_empty());
        assert_eq!(lib.list_wishlist().unwrap()[0].track_id, Some(file));
    }
}

#[test]
fn forever_upsert_reuses_the_file_even_with_another_video_and_repairs_a_linked_row() {
    let lib = lib();
    let (release, file) = forever_file(&lib);
    lib.add_source(&Source::new(file, SourceKind::Youtube, "earlier-video", Codec::Opus)).unwrap();
    let mut t = forever_stream("album-video");
    assert_eq!(lib.track_for_stream(&t).unwrap(), Some(file));
    assert_eq!(lib.upsert_stream_track(&t).unwrap(), file);
    t.id = RemoteId::new(Service::Youtube, "unnumbered");
    t.title = "FOREVER".into();
    t.track_no = None;
    t.duration_ms = Some(315_000);
    assert_eq!(lib.upsert_stream_track(&t).unwrap(), file);
    let linked = forever_stream("single-video");
    let duplicate = separate(&lib, &linked);
    lib.like(duplicate).unwrap();
    assert_eq!(lib.upsert_stream_track(&linked).unwrap(), file);
    assert!(lib.get_track(duplicate).unwrap().is_none());
    assert!(lib.is_liked(file).unwrap());
    assert_forever_downloaded(&lib, release, file);
}

#[test]
fn forever_album_adopts_an_already_linked_single_without_a_second_row() {
    let lib = lib();
    let (release, file) = forever_file(&lib);
    let single = release_of(&lib, "FOREVER", DISPIRITO);
    let stream = stream_at(&lib, single, "forever-video", FOREVER, DISPIRITO, 1, 311_000);
    lib.link_recording(file, stream, "audio").unwrap();
    lib.like(stream).unwrap();
    let album = yt_album("forever-album", FOREVER, DISPIRITO, &[(1, "forever-video", FOREVER, 311_000)]);
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 0);
    assert_eq!(lib.track_by_remote(&album.tracks[0].id).unwrap(), Some(file));
    assert!(lib.get_track(stream).unwrap().is_none());
    assert!(lib.is_liked(file).unwrap());
    assert_forever_downloaded(&lib, release, file);
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 0);
}

#[test]
fn forever_release_merge_immediately_reconciles_the_new_neighbors() {
    for edition in [false, true] {
        let lib = lib();
        let (release, file) = forever_file(&lib);
        let other = release_of(&lib, "FOREVER", DISPIRITO);
        let stream = stream_at(&lib, other, "single-video", FOREVER, DISPIRITO, 1, 314_000);
        if edition {
            lib.absorb_edition(other, release).unwrap();
        } else {
            lib.merge_releases(other, release).unwrap();
        }
        assert!(lib.get_track(stream).unwrap().is_none());
        assert_forever_downloaded(&lib, release, file);
    }
}

#[test]
fn forever_versions_never_match_by_place_and_artist_alone() {
    let lib = lib();
    let (release, file) = forever_file(&lib);
    for version in ["Live", "Remix", "Instrumental", "Acoustic", "TV Size", "Radio Edit", "Karaoke", "Demo"] {
        let mut t = forever_stream(version);
        t.title = format!("FOREVER ({version})");
        t.duration_ms = Some(310_000);
        assert_ne!(lib.upsert_stream_track(&t).unwrap(), file, "{version}");
    }
    let mut short = forever_stream("short");
    short.title = "FOREVER (TV Size)".into();
    short.duration_ms = Some(90_000);
    assert_ne!(lib.upsert_stream_track(&short).unwrap(), file);
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0);
    assert_eq!(places(&lib, release).len(), 10);
}

#[test]
fn same_release_repair_requires_a_place_for_unknown_lengths_and_respects_isrcs() {
    let lib = lib();
    let (release, file) = forever_file(&lib);
    let mut local = lib.get_track(file).unwrap().unwrap();
    local.isrc = Some("ZZFAK9900001".into());
    lib.upsert_track(&local).unwrap();
    let mut t = forever_stream("different-isrc");
    t.isrc = Some("ZZ-FAK-99-00002".into());
    let different = separate(&lib, &t);
    let mut unknown = forever_stream("unknown");
    unknown.duration_ms = None;
    unknown.track_no = None;
    let unplaced = separate(&lib, &unknown);
    unknown.id = RemoteId::new(Service::Youtube, "placed");
    unknown.track_no = Some(1);
    let placed = separate(&lib, &unknown);
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 1);
    assert!(lib.get_track(placed).unwrap().is_none());
    assert!(lib.get_track(unplaced).unwrap().is_some());
    assert!(lib.get_track(different).unwrap().is_some());
    assert_eq!(places(&lib, release).len(), 3);
}

#[test]
fn a_twin_of_one_service_at_the_place_of_a_file_is_merged() {
    let lib = lib();
    let release = release_of(&lib, "HMU", "Tobias Dray");
    let file = abyss_file(&lib, release, "HMU", ArtistCredit::single("Tobias Dray", None), 1, 172_400);
    // The file already plays from YouTube under the album's video.
    lib.add_source(&Source::new(file, SourceKind::Youtube, "AFujPyUFepc", Codec::Opus)).unwrap();
    // The single's video, at the same place.
    let twin = stream_at(&lib, release, "1jfYg31Q8jw", "HMU", "Tobias Dray", 1, 173_000);
    // Another title at the place with the same service stays.
    let file2 = abyss_file(&lib, release, "Intro", ArtistCredit::single("Tobias Dray", None), 2, 60_000);
    lib.add_source(&Source::new(file2, SourceKind::Youtube, "yt-intro", Codec::Opus)).unwrap();
    let other = stream_at(&lib, release, "yt-other", "Outro", "Tobias Dray", 2, 60_500);

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 1);
    assert!(lib.get_track(twin).unwrap().is_none());
    let sources = lib.sources_of_track(file).unwrap();
    assert!(sources.iter().any(|s| s.locator == "1jfYg31Q8jw") && sources.iter().any(|s| s.locator == "AFujPyUFepc"));
    assert_eq!(lib.active_source(file).unwrap().unwrap().kind, SourceKind::LocalFile);
    assert!(lib.get_track(other).unwrap().is_some(), "another title");
}

#[test]
fn one_title_at_one_place_needs_no_shared_artist() {
    let lib = lib();
    let release = release_of(&lib, "Clover", "大原ゆい子");
    let file = abyss_file(&lib, release, "Clover", ArtistCredit::single("Ohara Yuiko", None), 1, 260_049);
    let stream = stream_at(&lib, release, "DisOzS-ZjPQ", "Clover", "大原ゆい子", 1, 260_000);
    // Not the song: too far apart, another place, another title.
    let far = abyss_file(&lib, release, "Kimi no Kioku", ArtistCredit::single("Ohara Yuiko", None), 2, 240_000);
    let far_stream = stream_at(&lib, release, "yt-kioku", "Kimi no Kioku", "大原ゆい子", 2, 245_001);
    let moved = stream_at(&lib, release, "yt-moved", "Clover", "大原ゆい子", 3, 260_000);
    let other = stream_at(&lib, release, "yt-other", "Hanabi", "大原ゆい子", 1, 260_000);

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 1);
    assert!(lib.get_track(stream).unwrap().is_none());
    assert!(lib.sources_of_track(file).unwrap().iter().any(|s| s.locator == "DisOzS-ZjPQ"));
    for t in [far_stream, moved, other] {
        assert!(lib.get_track(t).unwrap().is_some(), "{t} stays");
    }
    assert!(lib.get_track(far).unwrap().is_some());

    let place = Some(("clover".to_owned(), 1, 1));
    let a = Song::new("Clover", "Ohara Yuiko", None, Some(260_049), None).at(place.clone());
    let b = Song::new("Clover", "大原ゆい子", None, Some(260_000), None).at(place.clone());
    assert!(a.same(&b) && a.twin(&b));
    assert!(a.same(&Song { duration_ms: Some(265_049), ..b.clone() }), "5 s apart");
    assert!(!a.same(&Song { duration_ms: Some(265_050), ..b.clone() }), "over 5 s apart");
    assert!(!a.same(&Song { place: Some(("clover".into(), 1, 2)), ..b.clone() }), "another place");
    let inst = Song::new("Clover (Instrumental)", "大原ゆい子", None, Some(260_000), None).at(place);
    assert!(!a.same(&inst), "a version");
}

#[test]
fn one_song_filed_twice_under_a_sound_mark_typo_is_one_track() {
    let lib = lib();
    let release = release_of(&lib, "Mushoku Tensei OST 1 Special Edition", "Fujisawa Yoshiaki");
    let by = ArtistCredit::single("Fujisawa Yoshiaki", None);
    let paulo = abyss_file(&lib, release, "パウロ VS ルディ", by.clone(), 19, 135_602);
    let ghislaine = abyss_file(&lib, release, "ギレーヌと二人きり", by.clone(), 19, 120_000);
    let baulo = abyss_file(&lib, release, "バウロ VS ルディ", by.clone(), 23, 135_602);
    // Two songs at one place, a version, a length too far: they stay.
    let piano = abyss_file(&lib, release, "パウロ VS ルディ (Piano)", by.clone(), 30, 135_602);
    let late = abyss_file(&lib, release, "ハウロ VS ルディ", by, 31, 135_700);

    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 1);
    assert!(lib.get_track(paulo).unwrap().is_none(), "the one sharing its place went");
    let sources = lib.sources_of_track(baulo).unwrap();
    assert_eq!(sources.iter().filter(|s| s.kind == SourceKind::LocalFile).count(), 2, "the second file is a spare copy");
    for t in [ghislaine, piano, late] {
        assert!(lib.get_track(t).unwrap().is_some());
    }
}

#[test]
fn a_stream_of_a_library_album_does_not_go_into_a_file_of_another_album() {
    let lib = lib();
    // A stream at its place on an album with files, the file of the song
    // on another album.
    let album = release_of(&lib, "El Camino", "The Black Keys");
    abyss_file(&lib, album, "Lonely Boy", ArtistCredit::single("The Black Keys", None), 1, 193_000);
    let stream = stream_at(&lib, album, "yt-dead", "Dead and Gone", "The Black Keys", 2, 221_000);
    let other = release_of(&lib, "Dead and Gone", "The Black Keys");
    let file = abyss_file(&lib, other, "Dead and Gone", ArtistCredit::single("The Black Keys", None), 1, 221_400);
    lib.merge_duplicate_stream_tracks().unwrap();
    assert!(lib.get_track(stream).unwrap().is_some(), "its place stays");
    assert!(!lib.sources_of_track(file).unwrap().iter().any(|s| s.locator == "yt-dead"));
}

/// A YouTube album of `tracks` (`(no, video, title, ms)`) by `artist`.
fn yt_album(id: &str, title: &str, artist: &str, tracks: &[(u32, &str, &str, u64)]) -> StreamAlbum {
    let artists = vec![nikgob_core::streaming::ArtistRef::new(None, artist)];
    StreamAlbum {
        id: RemoteId::new(Service::Youtube, id),
        title: title.into(),
        artists: artists.clone(),
        year: Some(2020),
        release_date: None,
        release_type: Default::default(),
        cover_url: None,
        total_tracks: Some(tracks.len() as u32),
        tracks: tracks
            .iter()
            .map(|(no, video, title, ms)| {
                let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, *video), *title);
                t.artists = artists.clone();
                t.track_no = Some(*no);
                t.duration_ms = Some(*ms);
                t
            })
            .collect(),
    }
}

/// `(number, title)` of every live row of `release`.
fn places(lib: &Library, release: ReleaseId) -> Vec<(u32, String)> {
    lib.read(|c| {
        let mut stmt = c.prepare(
            "SELECT track_no, title FROM track WHERE release_id = ?1 AND deleted_at IS NULL ORDER BY disc_no, track_no, seq",
        )?;
        let rows = stmt.query_map([release.to_string()], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    })
    .unwrap()
}

#[test]
fn an_adopted_tracklist_keeps_a_row_for_every_place() {
    let lib = lib();
    let by = ArtistCredit::single("Oliver Tree", None);
    let standard = release_of(&lib, "Ugly Is Beautiful", "Oliver Tree");
    let deluxe = release_of(&lib, "Ugly Is Beautiful: Shorter, Thicker & Uglier (Deluxe)", "Oliver Tree");
    let s1 = abyss_file(&lib, standard, "Me, Myself & I", by.clone(), 1, 177_000);
    let s3 = abyss_file(&lib, standard, "Cash Machine", by.clone(), 3, 159_000);
    let d1 = abyss_file(&lib, deluxe, "Me, Myself & I", by.clone(), 1, 177_000);
    let d2 = abyss_file(&lib, deluxe, "Alien Boy", by.clone(), 2, 160_000);
    let d3 = abyss_file(&lib, deluxe, "Cash Machine", by, 3, 159_000);
    // The deluxe's #2 already has the standard's video.
    lib.add_source(&Source::new(d2, SourceKind::Youtube, "yt-alien", Codec::Opus)).unwrap();
    lib.set_external_id(EntityKind::Track, &RemoteId::new(Service::Youtube, "yt-alien"), d2.0).unwrap();
    let album = yt_album(
        "MPREb_ugly",
        "Ugly Is Beautiful",
        "Oliver Tree",
        &[(1, "yt-me", "Me, Myself & I", 177_000), (2, "yt-alien", "Alien Boy", 160_000), (3, "yt-cash", "Cash Machine", 159_000)],
    );

    assert_eq!(lib.adopt_stream_album(standard, &album).unwrap(), 1, "#2 is new");
    assert_eq!(places(&lib, standard), [(1, "Me, Myself & I".into()), (2, "Alien Boy".into()), (3, "Cash Machine".into())]);
    assert_eq!(places(&lib, deluxe).len(), 3);
    let alien = lib.track_by_remote(&RemoteId::new(Service::Youtube, "yt-alien")).unwrap().unwrap();
    assert_eq!(lib.get_track(alien).unwrap().unwrap().release_id, Some(standard), "the stream came here");
    assert_eq!(lib.active_source(d2).unwrap().unwrap().kind, SourceKind::LocalFile, "the deluxe keeps its file");
    for (file, video) in [(s1, "yt-me"), (s3, "yt-cash")] {
        assert!(lib.sources_of_track(file).unwrap().iter().any(|s| s.locator == video), "{video} on the standard's file");
    }
    for t in [d1, d3] {
        assert!(!lib.sources_of_track(t).unwrap().iter().any(|s| s.kind == SourceKind::Youtube), "the deluxe gains nothing");
    }
    assert_eq!(lib.adopt_stream_album(standard, &album).unwrap(), 0, "nothing twice");
}

#[test]
fn an_album_id_of_an_empty_release_is_taken_over() {
    let lib = lib();
    let band = "FUNKY MONKEY BΛBY\u{2019}S";
    let empty = release_of(&lib, "Natsuko", band);
    lib.set_external_id(EntityKind::Album, &RemoteId::new(Service::Youtube, "MPREb_natsuko"), empty.0).unwrap();
    let release = release_of(&lib, "夏子", band);
    abyss_file(&lib, release, "夏子", ArtistCredit::single(band, None), 1, 212_800);
    let album = yt_album(
        "MPREb_natsuko",
        "Natsuko",
        band,
        &[(1, "yt-natsuko", "夏子 - Natsuko", 213_000), (2, "yt-inst", "夏子 (Instrumental)", 213_000)],
    );
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 1, "the instrumental");
    assert_eq!(lib.release_by_remote(&album.id).unwrap(), Some(release));
    assert!(lib.get_release(empty).unwrap().is_none(), "the empty one went");
}

#[test]
fn a_song_on_two_albums_is_found_on_the_stream_album_first() {
    let lib = lib();
    let by = ArtistCredit::single("藤澤慶昌", None);
    let ost = release_of(&lib, "Mushoku Tensei II Season 2 OST", "藤澤慶昌");
    let special = release_of(&lib, "Mushoku Tensei II OST 1 Special Edition", "藤澤慶昌");
    let a = abyss_file(&lib, ost, "Tabi no Hidarite", by.clone(), 1, 120_000);
    // (Another number: one file name per number.)
    let b = abyss_file(&lib, special, "Tabi no Hidarite", by, 2, 120_000);
    lib.set_external_id(EntityKind::Album, &RemoteId::new(Service::Youtube, "MPREb_special"), special.0).unwrap();
    let mut t = yt("yt-tabi", "Tabi no Hidarite", "藤澤慶昌", 120_000, false);
    t.album = Some(nikgob_core::streaming::AlbumRef {
        id: Some(RemoteId::new(Service::Youtube, "MPREb_special")),
        title: "Mushoku Tensei II OST 1 Special Edition".into(),
        artists: Vec::new(),
        year: None,
        release_type: None,
    });
    assert_eq!(lib.track_for_stream(&t).unwrap(), Some(b));
    t.album = None;
    assert_eq!(lib.track_for_stream(&t).unwrap(), Some(a), "without an album: the older file");
}

#[test]
fn versions_clips_and_other_artists_never_merge() {
    let lib = lib();
    let album = release_of(&lib, "Album", "Artist");
    let by = ArtistCredit::single("Artist", None);
    let song = abyss_file(&lib, album, "7 weeks & 3 days", by.clone(), 1, 200_000);
    let mut kept = Vec::new();
    for (id, title, ms) in [
        ("yt-inst", "7 weeks & 3 days (Instrumental)", 200_000),
        ("yt-live", "7 weeks & 3 days (Live)", 201_000),
        ("yt-piano", "7 weeks & 3 days (Piano Version)", 200_500),
    ] {
        let t = separate(&lib, &yt(id, title, "Artist", ms, false));
        lib.like(t).unwrap();
        kept.push(t);
    }
    // A clip much longer than its song, «Лёд» by another artist.
    let her = abyss_file(&lib, album, "her", by.clone(), 3, 200_000);
    let clip = separate(&lib, &yt("yt-her", "her (Official Video)", "Artist", 276_000, true));
    lib.like(clip).unwrap();
    kept.push(clip);
    let ice = abyss_file(&lib, album, "Лёд", by, 2, 180_000);
    let other = separate(&lib, &yt("yt-ice", "Лёд", "Другой", 180_000, false));
    lib.like(other).unwrap();
    kept.push(other);
    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0);
    for t in kept.into_iter().chain([song, ice, her]) {
        assert!(lib.get_track(t).unwrap().is_some(), "{t} stays");
    }
}

/// «Скачать» on a stream track, then the import cancelled: its file came
/// and was taken back. The track leaves the library again, no row of it
/// is left there without a file.
#[test]
fn a_file_taken_back_takes_its_stream_track_out_of_the_library() {
    let lib = lib();
    let id = lib.upsert_stream_track(&sp(0)).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(false));
    let file = lib.add_source(&Source::new(id, SourceKind::LocalFile, "Music/Кино/01 Группа крови.flac", Codec::Flac)).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(true), "a file brings it in");
    lib.forget_source(file.id).unwrap();
    assert_eq!(lib.track_in_library(id).unwrap(), Some(false), "out again with its file");
    assert_eq!(listed(&lib), (0, 0, 0, 0));
    assert_eq!(lib.active_source(id).unwrap().unwrap().kind, SourceKind::Spotify);
}

#[test]
fn the_active_source_follows_the_kind_priority() {
    // The active source (the track's «стрим · …» label) is ranked the way
    // playback ranks sources: YouTube > SoundCloud > Deezer.
    let lib = lib();
    let id = lib
        .upsert_stream_track(&find(&FakeService::youtube(), "yt-gruppa-1"))
        .unwrap();
    let youtube = lib.active_source(id).unwrap().unwrap();
    assert_eq!(youtube.kind, SourceKind::Youtube);
    for (kind, locator) in [(SourceKind::Deezer, "dz-1"), (SourceKind::Soundcloud, "sc-1")] {
        let mut s = nikgob_core::model::Source::new(id, kind, locator, Codec::Flac);
        s.quality_score = 1_000;
        lib.add_source(&s).unwrap();
    }
    lib.set_active_source(id).unwrap();
    assert_eq!(lib.active_source(id).unwrap().unwrap().kind, SourceKind::Youtube);
    lib.set_source_available(youtube.id, false).unwrap();
    lib.set_active_source(id).unwrap();
    assert_eq!(lib.active_source(id).unwrap().unwrap().kind, SourceKind::Soundcloud);
}

#[test]
fn an_adopted_tracklist_brings_the_albums_year() {
    use nikgob_core::model::{ArtistCredit, Release, Track};
    let lib = lib();
    let album = FakeService::youtube()
        .albums()
        .into_iter()
        .find(|a| a.id.id == "yt-alb-gruppa")
        .unwrap();
    let release = |title: &str, year: Option<i32>| {
        let mut r = Release::new(title, ArtistCredit::single("Кино", None));
        r.year = year;
        let r = lib.upsert_release(&r).unwrap();
        let mut t = Track::new("Группа крови", ArtistCredit::single("Кино", None));
        t.release_id = Some(r.id);
        t.track_no = 1;
        lib.upsert_track(&t).unwrap();
        r.id
    };
    let bare = release("Группа крови", None);
    lib.adopt_stream_album(bare, &album).unwrap();
    assert_eq!(lib.get_release(bare).unwrap().unwrap().year, Some(1988));
    // A year the album has stays.
    let dated = release("Группа крови (1990)", Some(1990));
    lib.adopt_stream_album(dated, &album).unwrap();
    assert_eq!(lib.get_release(dated).unwrap().unwrap().year, Some(1990));
    assert!(!lib.fill_release_year(dated, Some(1988)).unwrap());
    let other = release("Другой", None);
    assert!(lib.fill_release_year(other, Some(2001)).unwrap());
    assert_eq!(lib.get_release(other).unwrap().unwrap().year, Some(2001));
    assert!(!lib.fill_release_year(other, None).unwrap());
}

#[test]
fn found_tracklists_of_albums_without_a_year_are_asked_again_once() {
    use nikgob_core::model::{ArtistCredit, Release};
    let lib = lib();
    let bare = lib.upsert_release(&Release::new("A", ArtistCredit::single("X", None))).unwrap();
    let mut r = Release::new("B", ArtistCredit::single("X", None));
    r.year = Some(2020);
    let dated = lib.upsert_release(&r).unwrap();
    let missed = lib.upsert_release(&Release::new("C", ArtistCredit::single("X", None))).unwrap();
    let now = crate::now_ms();
    lib.cache_put(&format!("tracklist.{}", bare.id), now, "found").unwrap();
    lib.cache_put(&format!("tracklist.{}", dated.id), now, "found").unwrap();
    lib.cache_put(&format!("tracklist.{}", missed.id), now, "miss").unwrap();
    assert_eq!(lib.ask_album_years_again().unwrap(), 1);
    assert!(lib.cache_get(&format!("tracklist.{}", bare.id)).unwrap().is_none());
    assert!(lib.cache_get(&format!("tracklist.{}", dated.id)).unwrap().is_some());
    assert!(lib.cache_get(&format!("tracklist.{}", missed.id)).unwrap().is_some());
    // Once.
    lib.cache_put(&format!("tracklist.{}", bare.id), now, "found").unwrap();
    assert_eq!(lib.ask_album_years_again().unwrap(), 0);
}

/// «夏子» as the library had it: the file of its first song (the album
/// counts three), and a release «Natsuko» a radio made of the same album's
/// «SMILE» under YouTube Music's id.
struct RadioRelease {
    lib: Library,
    release: ReleaseId,
    file: TrackId,
    smile: TrackId,
    radios: ReleaseId,
    album: nikgob_core::streaming::StreamAlbum,
}

fn radio_release() -> RadioRelease {
    let lib = lib();
    let file = file_track(&lib, "夏子", &["FUNKY MONKEY BΛBY'S"], "夏子", 212_800);
    let release = lib.get_track(file).unwrap().unwrap().release_id.unwrap();
    let artists = vec![nikgob_core::streaming::ArtistRef::new(None, "Funky Monkey Bλby's")];
    let album_ref = nikgob_core::streaming::AlbumRef::new(Some(RemoteId::new(Service::Youtube, "yt-natsuko")), "Natsuko");
    let song = |id: &str, title: &str, no: u32, ms: u64| {
        let mut t = StreamTrack::new(RemoteId::new(Service::Youtube, id), title);
        t.artists = artists.clone();
        t.album = Some(album_ref.clone());
        t.track_no = Some(no);
        t.duration_ms = Some(ms);
        t
    };
    let tracks = [
        song("yt-natsuko-1", "夏子 - Natsuko", 1, 213_000),
        song("yt-smile", "SMILE", 2, 158_000),
        song("yt-natsuko-3", "夏子 - Natsuko (Instrumental)", 3, 213_000),
    ];
    // The radio's «SMILE»: a release of its own, linked to the album id.
    let smile = lib.upsert_stream_track(&tracks[1]).unwrap();
    let radios = lib.get_track(smile).unwrap().unwrap().release_id.unwrap();
    assert_ne!(radios, release);
    assert_eq!(lib.release_by_remote(&RemoteId::new(Service::Youtube, "yt-natsuko")).unwrap(), Some(radios));
    let album = nikgob_core::streaming::StreamAlbum {
        id: RemoteId::new(Service::Youtube, "yt-natsuko"),
        title: "Natsuko".into(),
        artists: artists.clone(),
        year: Some(2026),
        release_date: None,
        release_type: Default::default(),
        cover_url: None,
        total_tracks: Some(3),
        tracks: tracks.to_vec(),
    };
    RadioRelease { lib, release, file, smile, radios, album }
}

/// The album found under the radio release's id takes it over: «SMILE»
/// moves to «夏子», «Natsuko» goes.
#[test]
fn an_album_found_under_the_id_of_a_radios_release_takes_it_over() {
    let RadioRelease { lib, release, file, smile, radios, album } = radio_release();
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 2, "«SMILE» and the instrumental");
    let rows = lib.tracks_of_release_all(release).unwrap();
    assert_eq!(rows.iter().map(|r| (r.track_no, r.has_local)).collect::<Vec<_>>(), [(1, true), (2, false), (3, false)]);
    assert_eq!(rows[0].id, file);
    assert_eq!(rows[1].id, smile, "the radio's track moved, not copied");
    assert!(lib.get_release(radios).unwrap().is_none(), "the radio's release went");
    assert_eq!(lib.release_by_remote(&album.id).unwrap(), Some(release));
    assert_eq!(lib.release_listing(release).unwrap().unwrap().holes(), 0, "no «Трек 2», «Трек 3»");
    assert_eq!(lib.track_in_library(smile).unwrap(), Some(false), "still nobody's song");
    assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 0, "nothing twice");
}

/// A release the user left any trace on is never taken: a play, a like
/// (even one taken back), a playlist, a speed of its own, a wish.
#[test]
fn a_radios_release_the_user_touched_is_never_taken() {
    let traces: [(&str, fn(&Library, TrackId, ReleaseId)); 6] = [
        ("a play", |lib: &Library, t: TrackId, _: ReleaseId| {
            let e = nikgob_core::model::Event::new(t, nikgob_core::model::EventType::Start, crate::now_ms(), lib.device_id());
            lib.record_event_raw(&e).unwrap();
        }),
        ("a like taken back", |lib: &Library, t: TrackId, _: ReleaseId| {
            lib.like(t).unwrap();
            lib.unlike(t).unwrap();
        }),
        ("a playlist, deleted since", |lib: &Library, t: TrackId, _: ReleaseId| {
            let p = lib.create_playlist("Mine").unwrap();
            lib.playlist_add(p.id, t).unwrap();
            lib.delete_playlist(p.id).unwrap();
        }),
        ("a speed", |lib: &Library, t: TrackId, _: ReleaseId| lib.set_track_fx(t, Some("slowed")).unwrap()),
        ("a dislike", |lib: &Library, t: TrackId, _: ReleaseId| {
            lib.set_rec_feedback("track", &t.to_string(), true).unwrap();
        }),
        ("the album liked once", |lib: &Library, _: TrackId, r: ReleaseId| {
            lib.like(r).unwrap();
            lib.unlike(r).unwrap();
        }),
    ];
    for (what, leave) in traces {
        let RadioRelease { lib, release, smile, radios, album, .. } = radio_release();
        leave(&lib, smile, radios);
        assert_eq!(lib.adopt_stream_album(release, &album).unwrap(), 0, "{what}");
        assert!(lib.get_release(radios).unwrap().is_some(), "{what}: the radio's release stays");
        assert_eq!(lib.get_track(smile).unwrap().unwrap().release_id, Some(radios), "{what}");
        assert_eq!(lib.release_by_remote(&album.id).unwrap(), Some(radios), "{what}: its id stays");
    }
}

/// A stream track of the Spotify album `title` of kind `kind` — as a search
/// hit names the album it plays from — under the id `id` in the service.
fn stream_album_track(id: &str, title: &str, kind: ReleaseType) -> StreamTrack {
    let mut t = sp(0);
    t.id = RemoteId::new(Service::Spotify, id);
    t.title = title.into();
    // Two hits are two songs: the fixture track's ISRC would make the second
    // one a version of the first (the same recording on another album), so
    // its album would never be looked up.
    t.isrc = None;
    let mut album = t.album.clone().unwrap();
    album.id = Some(RemoteId::new(Service::Spotify, format!("{id}-album")));
    album.title = title.into();
    album.release_type = Some(kind);
    t.album = Some(album);
    t
}

/// The release an upserted stream track lands on.
fn release_of_stream(lib: &Library, t: &StreamTrack) -> Release {
    let id = lib.upsert_stream_track(t).unwrap();
    let release = lib.get_track(id).unwrap().unwrap().release_id.unwrap();
    lib.get_release(release).unwrap().unwrap()
}

/// A single played from search makes a single, not an album; a release the
/// library already has keeps the kind it has.
#[test]
fn a_stream_album_keeps_the_kind_the_service_says() {
    let lib = lib();
    let release = release_of_stream(&lib, &stream_album_track("sp-single", "Отдельный сингл", ReleaseType::Single));
    assert_eq!(release.release_type, ReleaseType::Single);

    // The library knows a release of the title already: it is not rewritten.
    let kept = lib
        .upsert_release(&Release::new("Уже есть", ArtistCredit::single("Кино", None)))
        .unwrap();
    let release = release_of_stream(&lib, &stream_album_track("sp-kept", "Уже есть", ReleaseType::Single));
    assert_eq!(release.id, kept.id);
    assert_eq!(release.release_type, ReleaseType::Album);
}

/// The tracklist misses of the older matching go once: found marks and
/// other answers stay, and a miss kept after the repair is never touched
/// by it again.
#[test]
fn old_tracklist_misses_go_once() {
    let lib = lib();
    let now = crate::now_ms();
    lib.cache_put("tracklist.a", now, "miss").unwrap();
    lib.cache_put("tracklist.b", now, "miss").unwrap();
    lib.cache_put("tracklist.c", now, "found").unwrap();
    lib.cache_put("tracklist.d", now, "error").unwrap();
    lib.cache_put("sp_miss.x", now, "miss").unwrap();
    assert_eq!(lib.ask_missed_tracklists_again().unwrap(), Some(2));
    assert!(lib.cache_get("tracklist.a").unwrap().is_none());
    assert!(lib.cache_get("tracklist.b").unwrap().is_none());
    assert!(lib.cache_get("tracklist.c").unwrap().is_some());
    assert!(lib.cache_get("tracklist.d").unwrap().is_some());
    assert!(lib.cache_get("sp_miss.x").unwrap().is_some(), "only tracklists");
    lib.cache_put("tracklist.e", now, "miss").unwrap();
    assert_eq!(lib.ask_missed_tracklists_again().unwrap(), None);
    assert!(lib.cache_get("tracklist.e").unwrap().is_some(), "a new miss stays");
}

/// First-time sign-in to YouTube Music with historical likes must never bump
/// already-liked old songs or newly-imported old YouTube likes above tracks
/// the user recently liked locally.
#[test]
fn historical_remote_likes_stay_below_existing_local_likes() {
    let lib = lib();
    let mut yt_old_existing = sp(0);
    yt_old_existing.id = RemoteId::new(Service::Youtube, "yt-old-existing");
    yt_old_existing.title = "Old Song".into();
    yt_old_existing.isrc = None;
    let mut yt_imported_new = sp(1);
    yt_imported_new.id = RemoteId::new(Service::Youtube, "yt-imported-1");
    yt_imported_new.title = "YT Newer".into();
    yt_imported_new.isrc = None;
    let mut yt_imported_old = sp(2);
    yt_imported_old.id = RemoteId::new(Service::Youtube, "yt-imported-2");
    yt_imported_old.title = "YT Older".into();
    yt_imported_old.isrc = None;

    let old_local = lib.upsert_stream_track(&yt_old_existing).unwrap();
    let recent_local = lib
        .upsert_track(&Track::new("Liked Yesterday", ArtistCredit::single("Local Artist", None)))
        .unwrap()
        .id;
    let yt1 = lib.upsert_stream_track(&yt_imported_new).unwrap();
    let yt2 = lib.upsert_stream_track(&yt_imported_old).unwrap();

    // User liked old_local long ago, recent_local yesterday.
    lib.like(old_local).unwrap();
    lib.like(recent_local).unwrap();

    // Historical initial pull from YouTube Music returns [yt1 (newer), yt2 (older), old_local].
    let empty_songs = std::collections::HashMap::new();
    lib.take_remote_likes_ordered(
        &[yt_imported_new, yt_imported_old, yt_old_existing],
        &empty_songs,
        &[],
        crate::now_ms(),
        true,
    )
    .unwrap();

    let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(order, vec![recent_local, old_local, yt1, yt2]);
}

#[test]
fn distinct_editions_languages_and_numbers_never_merge_on_same_release() {
    let lib = lib();
    let artist = "Edition Artist";
    let release = release_of(&lib, "Editions Album", artist);
    let credit = ArtistCredit::single(artist, None);
    let pairs = [
        (1, "Song (Explicit)", "Song (Clean)"),
        (2, "Song (Mono)", "Song (Stereo)"),
        (3, "Song", "Song (Bonus Track)"),
        (4, "Interlude (1)", "Interlude (2)"),
        (5, "Theme (1st Version)", "Theme (2nd Version)"),
        (6, "Opening (Japanese Version)", "Opening (English Version)"),
        (7, "Ending (Original Version)", "Ending (Alternate Version)"),
    ];
    let mut locals = Vec::new();
    let mut streams = Vec::new();
    for (no, local_title, stream_title) in pairs {
        let local = abyss_file(&lib, release, local_title, credit.clone(), no, 200_000);
        locals.push((local_title, local));
        let mut st = yt(&format!("yt-ed-{no}"), stream_title, artist, 200_400, false);
        st.album = Some(AlbumRef::new(None, "Editions Album"));
        st.disc_no = Some(1);
        st.track_no = Some(no);
        let up = lib.upsert_stream_track(&st).unwrap();
        assert_ne!(up, local, "{stream_title} must not upsert into {local_title}");
        streams.push((stream_title, up));
    }
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert_eq!(lib.merge_duplicate_stream_tracks().unwrap(), 0);
    for (title, id) in locals.into_iter().chain(streams) {
        assert!(lib.get_track(id).unwrap().is_some(), "{title} must stay separate");
    }
}

#[test]
fn compilations_ambiguous_multidisc_clips_and_node_files_are_guarded() {
    // 1. VA compilation: same title + same track_no + close duration by two
    // different artists must NEVER merge.
    let lib = lib();
    let va_artist = lib.upsert_artist(&Artist::new("Various Artists")).unwrap();
    let mut comp = Release::new("Summer Hits", ArtistCredit::single("Various Artists", Some(va_artist.id)));
    comp.release_type = ReleaseType::Compilation;
    let comp_id = lib.upsert_release(&comp).unwrap().id;
    let local_a = abyss_file(&lib, comp_id, "Intro", ArtistCredit::single("Artist A", None), 1, 180_000);
    let stream_b = stream_at(&lib, comp_id, "yt-va-b", "Intro", "Artist B", 1, 180_500);
    let mut st_b = yt("yt-va-b-up", "Intro", "Artist B", 180_500, false);
    st_b.album = Some(AlbumRef::new(None, "Summer Hits"));
    st_b.disc_no = Some(1);
    st_b.track_no = Some(1);
    assert_ne!(lib.upsert_stream_track(&st_b).unwrap(), local_a);
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert!(lib.get_track(stream_b).unwrap().is_some());

    // 2. Ambiguous unnumbered stream against two local tracks of the same title.
    let amb_rel = release_of(&lib, "Double Interlude", "Solo Act");
    let solo = ArtistCredit::single("Solo Act", None);
    let i1 = abyss_file(&lib, amb_rel, "Interlude", solo.clone(), 1, 90_000);
    let i2 = abyss_file(&lib, amb_rel, "Interlude", solo.clone(), 5, 90_000);
    let amb_stream = stream_at(&lib, amb_rel, "yt-amb-int", "Interlude", "Solo Act", 0, 90_500);
    let mut st_amb = yt("yt-amb-up", "Interlude", "Solo Act", 90_500, false);
    st_amb.album = Some(AlbumRef::new(None, "Double Interlude"));
    st_amb.track_no = None;
    let up_amb = lib.upsert_stream_track(&st_amb).unwrap();
    assert!(up_amb != i1 && up_amb != i2, "ambiguous unnumbered stream must not guess");
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert!(lib.get_track(amb_stream).unwrap().is_some());

    // 3. Multi-disc release with unknown duration: defaulted disc_no (None / 1)
    // must NOT merge into Disc 1, whereas explicit disc_no = 2 merges into Disc 2.
    let md_rel = release_of(&lib, "Symphony Set", "Orchestra");
    let orch = ArtistCredit::single("Orchestra", None);
    let d1 = abyss_file(&lib, md_rel, "Overture", orch.clone(), 1, 200_000);
    let mut d2_track = Track::new("Overture", orch.clone());
    d2_track.release_id = Some(md_rel);
    d2_track.disc_no = 2;
    d2_track.track_no = 1;
    d2_track.duration_ms = Some(200_000);
    let d2 = lib.upsert_track(&d2_track).unwrap().id;
    lib.add_source(&Source::new(d2, SourceKind::LocalFile, "Music/Symphony/CD2/01 Overture.opus", Codec::Opus)).unwrap();
    let mut defaulted = yt("yt-md-def", "Overture", "Orchestra", 200_000, false);
    defaulted.album = Some(AlbumRef::new(None, "Symphony Set"));
    defaulted.disc_no = None;
    defaulted.track_no = Some(1);
    defaulted.duration_ms = None;
    let def_id = lib.upsert_stream_track(&defaulted).unwrap();
    assert!(def_id != d1 && def_id != d2, "defaulted disc_no with unknown duration must not merge");
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    let mut explicit_d2 = yt("yt-md-d2", "Overture", "Orchestra", 200_000, false);
    explicit_d2.album = Some(AlbumRef::new(None, "Symphony Set"));
    explicit_d2.disc_no = Some(2);
    explicit_d2.track_no = Some(1);
    explicit_d2.duration_ms = None;
    assert_eq!(lib.upsert_stream_track(&explicit_d2).unwrap(), d2, "explicit disc 2 matches disc 2");

    // 4. "FOREVER (The Full Version)" vs untitled "FOREVER" with unknown duration
    // must NOT merge without duration evidence.
    let (forever_rel, forever_local) = forever_file(&lib);
    let short_unknown = stream_at(&lib, forever_rel, "yt-forever-unk", "FOREVER", DISPIRITO, 1, 310_000);
    lib.write(|tx| {
        tx.execute("UPDATE track SET duration_ms = NULL WHERE id = ?1", [short_unknown.to_string()])?;
        Ok(())
    }).unwrap();
    let mut up_short = yt("yt-forever-unk-up", "FOREVER", DISPIRITO, 310_000, false);
    up_short.album = Some(AlbumRef::new(None, FOREVER));
    up_short.disc_no = Some(1);
    up_short.track_no = Some(1);
    up_short.duration_ms = None;
    assert_ne!(lib.upsert_stream_track(&up_short).unwrap(), forever_local);
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert!(lib.get_track(short_unknown).unwrap().is_some());

    // 5. STREAM_YOUTUBE_CLIP numbered at track 1 within 5s must stay excluded.
    let clip_rel = release_of(&lib, "Clip Test", "Clip Artist");
    let _clip_local = abyss_file(&lib, clip_rel, "Track One", ArtistCredit::single("Clip Artist", None), 1, 210_000);
    let clip_track = separate(&lib, &yt("yt-clip-num", "Track One", "Clip Artist", 210_500, true));
    lib.write(|tx| {
        tx.execute(
            "UPDATE track SET release_id = ?2, disc_no = 1, track_no = 1 WHERE id = ?1",
            params![clip_track.to_string(), clip_rel.to_string()],
        )?;
        Ok(())
    }).unwrap();
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert!(lib.get_track(clip_track).unwrap().is_some());

    // 6. Stream track with a synced `node_file` on another peer is protected
    // from deletion by same-release reconciliation.
    let nf_rel = release_of(&lib, "Peer Owned", "Mesh Artist");
    let _nf_local = abyss_file(&lib, nf_rel, "Synced Song", ArtistCredit::single("Mesh Artist", None), 1, 195_000);
    let nf_stream = stream_at(&lib, nf_rel, "yt-peer-owned", "Synced Song", "Mesh Artist", 1, 195_500);
    lib.write(|tx| {
        tx.execute(
            "INSERT INTO node_file(node_id, source_id, track_id, file_hash, codec, size_bytes, quality_score)
             VALUES ('peer-1', 'src-peer-1', ?1, 'hash-1', 'opus', 1024, 500)",
            [nf_stream.to_string()],
        )?;
        Ok(())
    }).unwrap();
    assert_eq!(lib.reconcile_same_release_duplicates().unwrap(), 0);
    assert!(lib.get_track(nf_stream).unwrap().is_some());
}

#[test]
fn merge_track_into_preserves_flac_master_revives_tombstoned_like_and_migrates_per_track_tables() {
    let lib = lib();
    let rel = release_of(&lib, "Integrity Album", "Integrity Artist");
    let credit = ArtistCredit::single("Integrity Artist", None);
    let into = abyss_file(&lib, rel, "Song A", credit.clone(), 1, 200_000);
    let from = stream_at(&lib, rel, "yt-song-a", "Song A", "Integrity Artist", 1, 200_500);
    let third = abyss_file(&lib, rel, "Song B", credit.clone(), 2, 180_000);

    // Tombstone a like on `into` at updated_at = 2000; live-like `from` at 1000.
    lib.like_at(into, 1_500).unwrap();
    lib.write(|tx| {
        tx.execute(
            "UPDATE likes SET deleted = 1, updated_at = 2000 WHERE target_kind = 'track' AND target_id = ?1",
            [into.to_string()],
        )?;
        Ok(())
    }).unwrap();
    lib.like_at(from, 1_000).unwrap();

    // Populate FLAC master + all remaining per-track tables on `from`, and a
    // tombstoned `track_put` on `into` that must be revived.
    lib.write(|tx| {
        let f = from.to_string();
        let t = into.to_string();
        let o = third.to_string();
        tx.execute(
            "INSERT INTO master(track_id, codec, file_hash, size_bytes, origin_kind)
             VALUES (?1, 'flac', 'blake3-from-flac', 40000000, 'inbox')",
            [&f],
        )?;
        tx.execute("INSERT INTO track_fx(track_id, variant, updated_at) VALUES (?1, 'slowed', 500)", [&f])?;
        tx.execute(
            "INSERT INTO track_put(track_id, updated_at, updated_by, deleted) VALUES (?1, 3000, 'dev', 1)",
            [&t],
        )?;
        tx.execute(
            "INSERT INTO track_put(track_id, updated_at, updated_by, deleted) VALUES (?1, 1000, 'dev', 0)",
            [&f],
        )?;
        tx.execute("INSERT INTO lyrics_show(track_id, sync) VALUES (?1, 'word')", [&f])?;
        tx.execute(
            "INSERT INTO lyrics_align(track_id, source, text_hash, fit, timing, offset_ms, covered, made_by, made_at, saved)
             VALUES (?1, 'lrclib', 'h1', 0.95, 'fits', 0, 0.98, 'align-v1', 100, 1)",
            [&f],
        )?;
        tx.execute(
            "INSERT INTO lyrics_align_done(track_id, state, made_by, at) VALUES (?1, 'done', 'align-v1', 100)",
            [&f],
        )?;
        tx.execute(
            "INSERT INTO rec_feedback(target_kind, target_id, dislike, updated_at) VALUES ('track', ?1, 1, 700)",
            [&f],
        )?;
        tx.execute(
            "INSERT INTO node_file(node_id, source_id, track_id, file_hash, codec, size_bytes, quality_score)
             VALUES ('peer-x', 'src-x', ?1, 'hx', 'opus', 2048, 500)",
            [&f],
        )?;
        tx.execute(
            "INSERT INTO audio_print(source_id, track_id, duration_ms, at) VALUES ('src-ap', ?1, 200000, 100)",
            [&f],
        )?;
        // One self-pair (from <-> into) to drop, one cross-track pair (from <-> third) to preserve.
        tx.execute(
            "INSERT INTO same_audio(source_id, other_source, track_id, other_track, similarity, kept, at)
             VALUES ('sa1', 'sa2', ?1, ?2, 0.99, 0, 100)",
            params![&f, &t],
        )?;
        tx.execute(
            "INSERT INTO same_audio(source_id, other_source, track_id, other_track, similarity, kept, at)
             VALUES ('sa3', 'sa4', ?1, ?2, 0.97, 0, 100)",
            params![&f, &o],
        )?;
        tx.execute(
            "INSERT INTO unwanted(release_id, title_key, title, artist, disc_no, track_no, track_id, at)
             VALUES (?1, 'song a', 'Song A', 'Integrity Artist', 1, 1, ?2, 100)",
            params![rel.to_string(), &f],
        )?;
        tx.execute(
            "INSERT INTO wrong_audio(track_id, key, sounds_like, at) VALUES (?1, 'k1', ?2, 100)",
            params![&o, &f],
        )?;
        Ok(())
    }).unwrap();

    assert!(lib.merge_track_into(from, into).unwrap());
    assert!(lib.get_track(from).unwrap().is_none());

    // FLAC master migrated intact onto `into`.
    let master_hash: String = lib.read_one(|c| {
        Ok(c.query_row("SELECT file_hash FROM master WHERE track_id = ?1", [into.to_string()], |r| r.get(0))?)
    }).unwrap();
    assert_eq!(master_hash, "blake3-from-flac");

    // Tombstoned like on `into` revived with strictly newer LWW timestamp (> 2000).
    let (like_deleted, like_at): (i64, i64) = lib.read_one(|c| {
        Ok(c.query_row(
            "SELECT deleted, updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1",
            [into.to_string()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?)
    }).unwrap();
    assert_eq!(like_deleted, 0);
    assert!(like_at > 2_000, "revived like timestamp {like_at} must exceed prior tombstone 2000");

    // Verify per-track tables moved onto `into` and none remain on `from`.
    lib.read(|c| {
        let f = from.to_string();
        let t = into.to_string();
        let variant: String = c.query_row("SELECT variant FROM track_fx WHERE track_id = ?1", [&t], |r| r.get(0))?;
        assert_eq!(variant, "slowed");
        let (put_del, put_at): (i64, i64) = c.query_row(
            "SELECT deleted, updated_at FROM track_put WHERE track_id = ?1",
            [&t],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        assert_eq!(put_del, 0);
        assert!(put_at > 3_000);
        let sync: String = c.query_row("SELECT sync FROM lyrics_show WHERE track_id = ?1", [&t], |r| r.get(0))?;
        assert_eq!(sync, "word");
        let align_cnt: i64 = c.query_row("SELECT count(*) FROM lyrics_align WHERE track_id = ?1", [&t], |r| r.get(0))?;
        assert_eq!(align_cnt, 1);
        let done_cnt: i64 = c.query_row("SELECT count(*) FROM lyrics_align_done WHERE track_id = ?1", [&t], |r| r.get(0))?;
        assert_eq!(done_cnt, 1);
        let fb: i64 = c.query_row(
            "SELECT dislike FROM rec_feedback WHERE target_kind = 'track' AND target_id = ?1",
            [&t],
            |r| r.get(0),
        )?;
        assert_eq!(fb, 1);
        let nf: String = c.query_row("SELECT track_id FROM node_file WHERE source_id = 'src-x'", [], |r| r.get(0))?;
        assert_eq!(nf, t);
        let ap: String = c.query_row("SELECT track_id FROM audio_print WHERE source_id = 'src-ap'", [], |r| r.get(0))?;
        assert_eq!(ap, t);
        let sa_self: i64 = c.query_row("SELECT count(*) FROM same_audio WHERE source_id = 'sa1'", [], |r| r.get(0))?;
        assert_eq!(sa_self, 0, "self-pair dropped");
        let sa_other: String = c.query_row("SELECT track_id FROM same_audio WHERE source_id = 'sa3'", [], |r| r.get(0))?;
        assert_eq!(sa_other, t);
        let unw_tid: Option<String> = c.query_row(
            "SELECT track_id FROM unwanted WHERE release_id = ?1 AND title_key = 'song a'",
            [rel.to_string()],
            |r| r.get(0),
        )?;
        assert_eq!(unw_tid, None, "unwanted.track_id unlinked");
        let sounds_like: String = c.query_row("SELECT sounds_like FROM wrong_audio WHERE key = 'k1'", [], |r| r.get(0))?;
        assert_eq!(sounds_like, t);
        for table in [
            "master",
            "track_fx",
            "lyrics_show",
            "lyrics_align",
            "lyrics_align_done",
            "node_file",
            "audio_print",
        ] {
            let left: i64 = c.query_row(&format!("SELECT count(*) FROM {table} WHERE track_id = ?1"), [&f], |r| r.get(0))?;
            assert_eq!(left, 0, "{table} still references deleted track");
        }
        Ok(())
    }).unwrap();

    // When both tracks already have a FLAC master, `into` keeps its own master.
    let into2 = abyss_file(&lib, rel, "Song C", credit.clone(), 3, 210_000);
    let from2 = stream_at(&lib, rel, "yt-song-c", "Song C", "Integrity Artist", 3, 210_200);
    lib.write(|tx| {
        tx.execute(
            "INSERT INTO master(track_id, codec, file_hash, size_bytes) VALUES (?1, 'flac', 'keep-into', 10)",
            [into2.to_string()],
        )?;
        tx.execute(
            "INSERT INTO master(track_id, codec, file_hash, size_bytes) VALUES (?1, 'flac', 'drop-from', 20)",
            [from2.to_string()],
        )?;
        Ok(())
    }).unwrap();
    let merged = lib.reconcile_same_release_duplicates_merged().unwrap();
    assert_eq!(merged, vec![(from2, into2)]);
    let kept_hash: String = lib.read_one(|c| {
        Ok(c.query_row("SELECT file_hash FROM master WHERE track_id = ?1", [into2.to_string()], |r| r.get(0))?)
    }).unwrap();
    assert_eq!(kept_hash, "keep-into");
}

#[test]
fn release_youtube_covers_and_web_cover_cache_stay_clean() {
    let lib = lib();
    let rel_clip = release_of(&lib, "Clip Only", "Artist");
    let clip_id = separate(&lib, &yt("clip-video-id", "Song (Official Video)", "Artist", 210_000, true));
    lib.write(|tx| {
        tx.execute("UPDATE track SET release_id = ?2 WHERE id = ?1", params![clip_id.to_string(), rel_clip.to_string()])?;
        Ok(())
    }).unwrap();
    assert!(
        !lib.release_youtube_covers().unwrap().contains_key(&rel_clip),
        "STREAM_YOUTUBE_CLIP must never become release fallback cover"
    );
    assert_eq!(
        lib.track_youtube_locator(clip_id).unwrap(),
        None,
        "STREAM_YOUTUBE_CLIP must never become track fallback cover"
    );

    // Web cover cache carries on release merge and drops stale key on orphan cleanup.
    let rel_a = release_of(&lib, "Cover A", "Cover Artist");
    let rel_b = release_of(&lib, "Cover B", "Cover Artist");
    let _t = abyss_file(&lib, rel_b, "Track", ArtistCredit::single("Cover Artist", None), 1, 180_000);
    assert!(lib.remember_release_web_cover(rel_a, "https://cdn.example/a.jpg").unwrap());
    lib.merge_releases(rel_a, rel_b).unwrap();
    assert_eq!(lib.cache_get(&format!("release_web_cover.{rel_a}")).unwrap(), None);
    assert_eq!(
        lib.cache_get(&format!("release_web_cover.{rel_b}")).unwrap().map(|(_, u)| u).as_deref(),
        Some("https://cdn.example/a.jpg")
    );

    let ghost = ReleaseId::new();
    lib.cache_put(&format!("release_web_cover.{ghost}"), crate::now_ms(), "https://cdn.example/stale.jpg").unwrap();
    assert!(lib.drop_orphans().unwrap() >= 1);
    assert_eq!(lib.cache_get(&format!("release_web_cover.{ghost}")).unwrap(), None);
}

#[test]
fn youtube_sync_below_anchor_and_backfill_never_jump_above_newer_likes() {
    let lib = lib();
    let recent_local = lib
        .upsert_track(&Track::new("Recent Local", ArtistCredit::single("Local Act", None)))
        .unwrap()
        .id;
    lib.like_at(recent_local, 10_000_000).unwrap();

    let mk = |id: &str, title: &str| {
        let mut s = yt(id, title, "YT Artist", 200_000, false);
        s.album = Some(AlbumRef::new(None, format!("Album {title}")));
        s
    };
    let yt_new = mk("yt-1", "YT Newest");
    let yt_mid = mk("yt-2", "YT Middle");
    let yt_old = mk("yt-3", "YT Oldest");

    // 1. Initial historical pull (newest-first): must land strictly below
    // `recent_local` while preserving newest-first order.
    let empty_songs = std::collections::HashMap::new();
    let initial = vec![
        RemoteLikeItem::Add(yt_new.clone()),
        RemoteLikeItem::Add(yt_mid.clone()),
        RemoteLikeItem::Add(yt_old.clone()),
    ];
    lib.take_remote_likes_sync(&initial, &empty_songs, &[], 10_000_500, true)
        .unwrap();

    let t_new = lib.track_by_remote(&yt_new.id).unwrap().unwrap();
    let t_mid = lib.track_by_remote(&yt_mid.id).unwrap().unwrap();
    let t_old = lib.track_by_remote(&yt_old.id).unwrap().unwrap();
    let order = |lib: &Library| -> Vec<TrackId> {
        lib.liked_tracks(0, 20).unwrap().into_iter().map(|t| t.id).collect()
    };
    assert_eq!(order(&lib), vec![recent_local, t_new, t_mid, t_old]);

    // 2. Subsequent pull:
    // - `yt_brand_new` at index 0 (genuinely liked on YouTube Music) -> must land at #1
    // - `yt_reappeared` between known `yt_new` and `yt_mid` -> must land between them
    // - `yt_page2_a`, `yt_page2_b` backfilled below known `yt_old` -> must stay below `yt_old`
    let yt_brand_new = mk("yt-0", "YT Brand New");
    let yt_reappeared = mk("yt-1b", "YT Reappeared");
    let yt_page2_a = mk("yt-4", "YT Page2 A");
    let yt_page2_b = mk("yt-5", "YT Page2 B");
    let next_pull = vec![
        RemoteLikeItem::Add(yt_brand_new.clone()),
        RemoteLikeItem::Known(Some(t_new)),
        RemoteLikeItem::Add(yt_reappeared.clone()),
        RemoteLikeItem::Known(Some(t_mid)),
        RemoteLikeItem::Known(Some(t_old)),
        RemoteLikeItem::Add(yt_page2_a.clone()),
        RemoteLikeItem::Add(yt_page2_b.clone()),
    ];
    lib.take_remote_likes_sync(&next_pull, &empty_songs, &[], 10_001_000, false)
        .unwrap();

    let t_brand_new = lib.track_by_remote(&yt_brand_new.id).unwrap().unwrap();
    let t_reappeared = lib.track_by_remote(&yt_reappeared.id).unwrap().unwrap();
    let t_page2_a = lib.track_by_remote(&yt_page2_a.id).unwrap().unwrap();
    let t_page2_b = lib.track_by_remote(&yt_page2_b.id).unwrap().unwrap();
    assert_eq!(
        order(&lib),
        vec![t_brand_new, recent_local, t_new, t_reappeared, t_mid, t_old, t_page2_a, t_page2_b]
    );
}

#[test]
fn youtube_video_id_relink_transient_gone_and_local_unlike_preserve_order() {
    let lib = lib();
    let recent_local = lib
        .upsert_track(&Track::new("Liked Today", ArtistCredit::single("Today Band", None)))
        .unwrap()
        .id;
    lib.like_at(recent_local, 20_000_000).unwrap();

    let mk = |id: &str, title: &str, album: &str| {
        let mut s = yt(id, title, "Relink Artist", 210_000, false);
        s.album = Some(AlbumRef::new(None, album));
        s
    };
    let yt_a = mk("yt-a", "Song A", "Album A");
    let yt_b_v1 = mk("yt-b-v1", "Song B", "Album B");
    let yt_c = mk("yt-c", "Song C", "Album C");
    let empty_songs = std::collections::HashMap::new();

    lib.take_remote_likes_sync(
        &[
            RemoteLikeItem::Add(yt_a.clone()),
            RemoteLikeItem::Add(yt_b_v1.clone()),
            RemoteLikeItem::Add(yt_c.clone()),
        ],
        &empty_songs,
        &[],
        20_000_100,
        true,
    )
    .unwrap();
    let t_a = lib.track_by_remote(&yt_a.id).unwrap().unwrap();
    let t_b = lib.track_by_remote(&yt_b_v1.id).unwrap().unwrap();
    let t_c = lib.track_by_remote(&yt_c.id).unwrap().unwrap();
    let like_ts = |id: TrackId| -> i64 {
        lib.read_one(|c| {
            Ok(c.query_row(
                "SELECT updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0",
                [id.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap()
    };
    let orig_b_ts = like_ts(t_b);

    // 1. YouTube relinks Song B from `yt-b-v1` to `yt-b-v2` (matched by ISRC
    // onto the exact same library track) while `yt-b-v1` disappears in `gone`.
    lib.write(|tx| {
        tx.execute("UPDATE track SET isrc = 'USREL2600001' WHERE id = ?1", [t_b.to_string()])?;
        Ok(())
    })
    .unwrap();
    let mut yt_b_v2 = mk("yt-b-v2", "Song B", "Album B");
    yt_b_v2.isrc = Some("USREL2600001".into());
    let gone_v1 = RemoteLike {
        remote: yt_b_v1.id.clone(),
        track_id: t_b,
        pulled: true,
        seen_at: 20_000_100,
    };
    let (_, unliked) = lib
        .take_remote_likes_sync(
            &[
                RemoteLikeItem::Known(Some(t_a)),
                RemoteLikeItem::Add(yt_b_v2.clone()),
                RemoteLikeItem::Known(Some(t_c)),
            ],
            &empty_songs,
            &[gone_v1],
            20_000_200,
            false,
        )
        .unwrap();
    assert!(unliked.is_empty(), "relinked track must not be unliked");
    assert!(lib.is_liked(t_b).unwrap());
    assert_eq!(like_ts(t_b), orig_b_ts, "relinked track keeps its original timestamp");
    let b_remotes = lib.remote_likes_of(t_b).unwrap();
    assert_eq!(b_remotes.len(), 1);
    assert_eq!(b_remotes[0].remote, yt_b_v2.id);
    assert!(b_remotes[0].pulled, "pulled flag transfers onto replacement id");

    // 2. Transient omission removes `yt-b-v2`, then next pull restores it
    // between `yt_a` and `yt_c`: it must return to its original slot, NOT #1,
    // AND survive LWW JSON userdata import/export without the transient
    // tombstone overwriting the restored live like.
    let gone_v2 = b_remotes[0].clone();
    let (_, unliked) = lib
        .take_remote_likes_sync(
            &[RemoteLikeItem::Known(Some(t_a)), RemoteLikeItem::Known(Some(t_c))],
            &empty_songs,
            &[gone_v2],
            20_000_300,
            false,
        )
        .unwrap();
    assert_eq!(unliked, vec![t_b]);
    assert!(!lib.is_liked(t_b).unwrap());

    let gone_export = tempfile::tempdir().unwrap();
    lib.export_userdata(gone_export.path()).unwrap();

    let (restored, _) = lib
        .take_remote_likes_sync(
            &[
                RemoteLikeItem::Known(Some(t_a)),
                RemoteLikeItem::Add(yt_b_v2.clone()),
                RemoteLikeItem::Known(Some(t_c)),
            ],
            &empty_songs,
            &[],
            20_000_400,
            false,
        )
        .unwrap();
    assert_eq!(restored, vec![t_b]);
    let restored_b_ts = like_ts(t_b);
    assert!(
        restored_b_ts > orig_b_ts && restored_b_ts < like_ts(t_a) && restored_b_ts > like_ts(t_c),
        "restored timestamp {restored_b_ts} must strictly beat tombstone while staying between t_a and t_c"
    );
    let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(order, vec![recent_local, t_a, t_b, t_c]);

    // Importing the stale userdata export captured during the transient omission
    // must NOT let the older tombstone overwrite the restored live like.
    lib.import_userdata(gone_export.path()).unwrap();
    assert!(lib.is_liked(t_b).unwrap(), "stale userdata tombstone must not beat restored like");
    let order_after_import: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(order_after_import, vec![recent_local, t_a, t_b, t_c]);

    // 3. Explicit local unlike is NOT resurrected by a below-anchor entry.
    lib.unlike(t_c).unwrap();
    lib.delete_remote_like(&yt_c.id).unwrap();
    let (resurrected, _) = lib
        .take_remote_likes_sync(
            &[
                RemoteLikeItem::Known(Some(t_a)),
                RemoteLikeItem::Known(Some(t_b)),
                RemoteLikeItem::Add(yt_c.clone()),
            ],
            &empty_songs,
            &[],
            20_000_500,
            false,
        )
        .unwrap();
    assert!(resurrected.is_empty());
    assert!(!lib.is_liked(t_c).unwrap(), "explicit local unlike must stay unliked");
}

#[test]
fn youtube_like_matching_local_recording_twin_inherits_old_timestamp_without_jumping() {
    let lib = lib();
    let album_rel = release_of(&lib, "Studio Album", "Twin Artist");
    let mut local_track = Track::new("Twin Song", ArtistCredit::single("Twin Artist", None));
    local_track.release_id = Some(album_rel);
    local_track.disc_no = 1;
    local_track.track_no = 1;
    local_track.duration_ms = Some(200_000);
    let local_id = lib.upsert_track(&local_track).unwrap().id;
    lib.add_source(
        &Source::new(local_id, SourceKind::LocalFile, "Music/Twin/01 Twin Song.flac", Codec::Flac)
            .with_quality(false),
    )
    .unwrap();
    let recent_local = lib
        .upsert_track(&Track::new("Liked Just Now", ArtistCredit::single("Other Artist", None)))
        .unwrap()
        .id;
    lib.like_at(local_id, 1_000).unwrap();
    lib.like_at(recent_local, 10_000).unwrap();

    // Even when YouTube Music surfaces the single edition at index 0 (Top run),
    // it links to the already-liked local album recording and inherits `1_000`
    // instead of duplicating or jumping above `recent_local`.
    let mut yt_single = yt("yt-twin-single", "Twin Song", "Twin Artist", 200_500, false);
    yt_single.album = Some(AlbumRef::new(None, "Twin Song - Single"));
    let empty_songs = std::collections::HashMap::new();
    let (new, _) = lib
        .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_single)], &empty_songs, &[], 20_000, false)
        .unwrap();
    assert!(new.is_empty(), "already liked via local recording twin");
    let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(order, vec![recent_local, local_id]);
}

#[test]
fn merge_track_into_reviving_tombstoned_like_stays_below_recent_likes() {
    let lib = lib();
    let rel = release_of(&lib, "Merge Order Album", "Merge Artist");
    let credit = ArtistCredit::single("Merge Artist", None);
    let into = abyss_file(&lib, rel, "Old Song", credit.clone(), 1, 200_000);
    let from = stream_at(&lib, rel, "yt-old-clip", "Old Song", "Merge Artist", 1, 200_400);
    let recent = lib
        .upsert_track(&Track::new("Recent Track", ArtistCredit::single("Recent Artist", None)))
        .unwrap()
        .id;

    lib.like_at(into, 1_500).unwrap();
    lib.write(|tx| {
        tx.execute(
            "UPDATE likes SET deleted = 1, updated_at = 2_000 WHERE target_kind = 'track' AND target_id = ?1",
            [into.to_string()],
        )?;
        Ok(())
    })
    .unwrap();
    lib.like_at(from, 1_000).unwrap();
    lib.like_at(recent, 10_000).unwrap();

    assert!(lib.merge_track_into(from, into).unwrap());
    let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(order, vec![recent, into], "revived historical merge must not jump above recent likes");
    let revived_at: i64 = lib
        .read_one(|c| {
            Ok(c.query_row(
                "SELECT updated_at FROM likes WHERE target_kind = 'track' AND target_id = ?1 AND deleted = 0",
                [into.to_string()],
                |r| r.get(0),
            )?)
        })
        .unwrap();
    assert_eq!(revived_at, 2_001);
}

#[test]
fn multi_service_remote_unlike_transfers_pulled_flag_and_keeps_local_likes() {
    let empty_songs = std::collections::HashMap::new();
    let make_pair = |tag: &str| {
        let mut yt_s = yt(&format!("yt-{tag}"), &format!("Shared {tag}"), "Dual Band", 200_000, false);
        yt_s.album = Some(AlbumRef::new(None, format!("Dual Album {tag}")));
        yt_s.isrc = Some(format!("USDUA260000{tag}"));
        let mut sp_s = StreamTrack::new(RemoteId::new(Service::Spotify, format!("sp-{tag}")), format!("Shared {tag}"));
        sp_s.artists = yt_s.artists.clone();
        sp_s.album = Some(AlbumRef::new(None, format!("Dual Album {tag}")));
        sp_s.duration_ms = Some(200_000);
        sp_s.isrc = yt_s.isrc.clone();
        (yt_s, sp_s)
    };

    // Order A: YouTube created the local like (`pulled = true`), Spotify linked
    // later (`pulled = false`). Remove YouTube first, then Spotify -> track is unliked.
    {
        let lib = lib();
        let (yt_s, sp_s) = make_pair("1");
        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_s.clone())], &empty_songs, &[], 1_000, false)
            .unwrap();
        let tid = new[0];
        let (new2, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(sp_s.clone())], &empty_songs, &[], 2_000, false)
            .unwrap();
        assert!(new2.is_empty());

        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        assert!(yt_row.pulled);
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[yt_row], 3_000, false)
            .unwrap();
        assert!(unliked.is_empty(), "still liked on Spotify");
        assert!(lib.is_liked(tid).unwrap());

        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        assert!(sp_row.pulled, "pulled flag must transfer to remaining service");
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[sp_row], 4_000, false)
            .unwrap();
        assert_eq!(unliked, vec![tid]);
        assert!(!lib.is_liked(tid).unwrap());
    }

    // Order B: Same setup, remove Spotify first, then YouTube -> track is unliked.
    {
        let lib = lib();
        let (yt_s, sp_s) = make_pair("2");
        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_s)], &empty_songs, &[], 1_000, false)
            .unwrap();
        let tid = new[0];
        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(sp_s)], &empty_songs, &[], 2_000, false)
            .unwrap();

        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        assert!(!sp_row.pulled);
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[sp_row], 3_000, false)
            .unwrap();
        assert!(unliked.is_empty());
        assert!(lib.is_liked(tid).unwrap());

        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        assert!(yt_row.pulled);
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[yt_row], 4_000, false)
            .unwrap();
        assert_eq!(unliked, vec![tid]);
        assert!(!lib.is_liked(tid).unwrap());
    }

    // Order C: Genuinely local like (`pulled = false` on both services) stays liked
    // even after both services unlike it.
    {
        let lib = lib();
        let (yt_s, sp_s) = make_pair("3");
        let tid = lib.upsert_stream_track(&yt_s).unwrap();
        lib.like(tid).unwrap();
        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(yt_s)], &empty_songs, &[], 1_000, false)
            .unwrap();
        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(sp_s)], &empty_songs, &[], 2_000, false)
            .unwrap();

        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        assert!(!yt_row.pulled && !sp_row.pulled);
        let (_, u1) = lib.take_remote_likes_sync(&[], &empty_songs, &[yt_row], 3_000, false).unwrap();
        let (_, u2) = lib.take_remote_likes_sync(&[], &empty_songs, &[sp_row], 4_000, false).unwrap();
        assert!(u1.is_empty() && u2.is_empty());
        assert!(lib.is_liked(tid).unwrap(), "local-origin like must survive remote unlikes");
    }
}

#[test]
fn single_youtube_like_transient_disappearance_and_return_stays_below_newer_local_like() {
    let lib = lib();
    let empty_songs = std::collections::HashMap::new();
    let mut yt_only = yt("yt-single-1", "Lone YT Track", "Solo YT", 200_000, false);
    yt_only.album = Some(AlbumRef::new(None, "Solo Album"));

    // User had 1 YouTube like originally, then later liked a local track.
    let (new, _) = lib
        .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_only.clone())], &empty_songs, &[], 10_000, true)
        .unwrap();
    let yt_id = new[0];
    lib.like_at(yt_id, 10_000).unwrap();

    let newer_local = lib
        .upsert_track(&Track::new("Newer Local", ArtistCredit::single("Local Act", None)))
        .unwrap()
        .id;
    lib.like_at(newer_local, 50_000).unwrap();

    // Transient empty shelf removes the sole YouTube like (`known.len() < 5`).
    let gone = lib.remote_likes(Service::Youtube).unwrap();
    let (_, unliked) = lib
        .take_remote_likes_sync(&[], &empty_songs, &gone, 60_000, false)
        .unwrap();
    assert_eq!(unliked, vec![yt_id]);
    assert!(!lib.is_liked(yt_id).unwrap());

    // Next pull returns `[yt_only]` with 0 known anchors (`is_top_run = true`):
    // `remote_gone` restores it right after its old slot, strictly below `newer_local`.
    let (restored, _) = lib
        .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_only)], &empty_songs, &[], 70_000, false)
        .unwrap();
    assert_eq!(restored, vec![yt_id]);
    let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
    assert_eq!(
        order,
        vec![newer_local, yt_id],
        "returning top-run track after transient remote_gone must stay below newer local likes"
    );
}

#[test]
fn anchored_timestamps_handles_tight_gaps_and_low_upper_bounds() {
    // Adjacent 1 ms gap (`upper = 100, lower = 99`): stays `< upper` and `>= lower`.
    assert_eq!(anchored_timestamps(2, Some(100), Some(99), || 9_999), vec![99, 99]);

    // Tight interior gap (`upper = 102, lower = 100`): stays strictly inside `(100, 102)`.
    let tight2 = anchored_timestamps(2, Some(102), Some(100), || 9_999);
    assert_eq!(tight2, vec![101, 101]);
    assert!(tight2.iter().all(|&t| t > 100 && t < 102));

    // Tight multi-slot gap (`upper = 103, lower = 100`, 3 items): monotonically
    // non-increasing and strictly inside `(100, 103)`.
    let tight3 = anchored_timestamps(3, Some(103), Some(100), || 9_999);
    assert_eq!(tight3, vec![102, 102, 101]);
    assert!(tight3.iter().all(|&t| t > 100 && t < 103));
    assert!(tight3.windows(2).all(|w| w[0] >= w[1]));

    // Low upper bounds (`upper = 1`, `upper = 2`): never collide with `upper` or go negative.
    let low1 = anchored_timestamps(2, Some(1), None, || 9_999);
    assert_eq!(low1, vec![0, 0]);
    assert!(low1.iter().all(|&t| t < 1 && t >= 0));

    let low2 = anchored_timestamps(2, Some(2), None, || 9_999);
    assert_eq!(low2, vec![1, 0]);
    assert!(low2.iter().all(|&t| t < 2 && t >= 0));
}

#[test]
fn single_batch_multi_id_gone_unlikes_in_both_orders() {
    let empty_songs = std::collections::HashMap::new();
    let setup = |tag: &str, local_origin: bool| {
        let lib = lib();
        let mut yt_a = yt(&format!("yt-{tag}-a"), &format!("Multi {tag}"), "Batch Band", 200_000, false);
        yt_a.album = Some(AlbumRef::new(None, format!("Batch Album {tag}")));
        yt_a.isrc = Some(format!("USBAT260000{tag}"));
        let mut yt_b = yt(&format!("yt-{tag}-b"), &format!("Multi {tag}"), "Batch Band", 200_000, false);
        yt_b.album = yt_a.album.clone();
        yt_b.isrc = yt_a.isrc.clone();

        let tid = if local_origin {
            let id = lib.upsert_stream_track(&yt_a).unwrap();
            lib.like(id).unwrap();
            lib.take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a)], &empty_songs, &[], 1_000, false)
                .unwrap();
            id
        } else {
            lib.take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a)], &empty_songs, &[], 1_000, false)
                .unwrap()
                .0[0]
        };
        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(yt_b)], &empty_songs, &[], 2_000, false)
            .unwrap();
        let mut rows = lib.remote_likes(Service::Youtube).unwrap();
        rows.sort_by(|a, b| a.remote.id.cmp(&b.remote.id));
        assert_eq!(rows.len(), 2);
        (lib, tid, rows[0].clone(), rows[1].clone())
    };

    // Order 1: `[pulled=true, pulled=false]` in ONE `gone` batch -> MUST unlike.
    {
        let (lib, tid, a, b) = setup("1", false);
        assert!(a.pulled && !b.pulled);
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[a, b], 3_000, false)
            .unwrap();
        assert_eq!(unliked, vec![tid]);
        assert!(!lib.is_liked(tid).unwrap());
    }

    // Order 2: `[pulled=false, pulled=true]` in ONE `gone` batch -> MUST unlike.
    {
        let (lib, tid, a, b) = setup("2", false);
        assert!(a.pulled && !b.pulled);
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[b, a], 3_000, false)
            .unwrap();
        assert_eq!(unliked, vec![tid]);
        assert!(!lib.is_liked(tid).unwrap());
    }

    // Order 3: Local-origin `[pulled=false, pulled=false]` -> MUST remain liked.
    {
        let (lib, tid, a, b) = setup("3", true);
        assert!(!a.pulled && !b.pulled);
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[a, b], 3_000, false)
            .unwrap();
        assert!(unliked.is_empty());
        assert!(lib.is_liked(tid).unwrap());
    }
}

#[test]
fn recording_twin_multi_service_remote_unlike_respects_group_and_transfers_pulled() {
    let empty_songs = std::collections::HashMap::new();
    let setup = |tag: &str, local_origin: bool| {
        let lib = lib();
        // Two distinct tracks on different releases (no shared ISRC) linked
        // explicitly as a recording pair: T1 on YouTube, T2 on Spotify.
        let mut yt_s = yt(&format!("yt-twin-{tag}"), &format!("Twin {tag} Alpha"), "Group Band", 200_000, false);
        yt_s.album = Some(AlbumRef::new(None, format!("Original OST {tag}")));
        let mut sp_s = StreamTrack::new(
            RemoteId::new(Service::Spotify, format!("sp-twin-{tag}")),
            format!("Twin {tag} Beta"),
        );
        sp_s.artists = vec![nikgob_core::streaming::ArtistRef::new(None, "Group Band Alt")];
        sp_s.album = Some(AlbumRef::new(None, format!("Special Edition {tag}")));
        sp_s.duration_ms = Some(200_000);

        let t1 = lib.upsert_stream_track(&yt_s).unwrap();
        let t2 = lib.upsert_stream_track(&sp_s).unwrap();
        assert_ne!(t1, t2);
        assert!(lib.link_recording(t1, t2, "manual").unwrap());

        if local_origin {
            lib.like(t1).unwrap();
            assert!(lib.is_liked(t2).unwrap());
        }
        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(yt_s)], &empty_songs, &[], 1_000, false)
            .unwrap();
        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(sp_s)], &empty_songs, &[], 2_000, false)
            .unwrap();
        assert!(lib.is_liked(t1).unwrap() && lib.is_liked(t2).unwrap());
        (lib, t1, t2)
    };

    // Order A: Remove YouTube (T1, pulled=true) first -> T2's Spotify remote_like
    // keeps both twins liked and receives `pulled = true`; removing Spotify later
    // unlikes both twins.
    {
        let (lib, t1, t2) = setup("a", false);
        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        assert!(yt_row.pulled);
        let (_, u1) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[yt_row], 3_000, false)
            .unwrap();
        assert!(u1.is_empty(), "linked twin T2 is still liked on Spotify");
        assert!(lib.is_liked(t1).unwrap() && lib.is_liked(t2).unwrap());

        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        assert!(sp_row.pulled, "pulled flag must transfer to twin T2's remote_like");
        let (_, u2) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[sp_row], 4_000, false)
            .unwrap();
        assert_eq!(u2, vec![t2]);
        assert!(!lib.is_liked(t1).unwrap() && !lib.is_liked(t2).unwrap());
    }

    // Order B: Remove Spotify (T2, pulled=false) first -> both stay liked;
    // then remove YouTube (T1, pulled=true) -> both unliked.
    {
        let (lib, t1, t2) = setup("b", false);
        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        assert!(!sp_row.pulled);
        let (_, u1) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[sp_row], 3_000, false)
            .unwrap();
        assert!(u1.is_empty());
        assert!(lib.is_liked(t1).unwrap() && lib.is_liked(t2).unwrap());

        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        assert!(yt_row.pulled);
        let (_, u2) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[yt_row], 4_000, false)
            .unwrap();
        assert_eq!(u2, vec![t1]);
        assert!(!lib.is_liked(t1).unwrap() && !lib.is_liked(t2).unwrap());
    }

    // Order C: Single-batch `[T1(pulled=true), T2(pulled=false)]` -> both unliked.
    {
        let (lib, t1, t2) = setup("c", false);
        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &[yt_row, sp_row], 3_000, false)
            .unwrap();
        assert_eq!(unliked, vec![t2]);
        assert!(!lib.is_liked(t1).unwrap() && !lib.is_liked(t2).unwrap());
    }

    // Order D: Local-origin twin (`pulled=false` on both services) stays liked
    // after both services remove it.
    {
        let (lib, t1, t2) = setup("d", true);
        let yt_row = lib.remote_likes(Service::Youtube).unwrap().pop().unwrap();
        let sp_row = lib.remote_likes(Service::Spotify).unwrap().pop().unwrap();
        assert!(!yt_row.pulled && !sp_row.pulled);
        let (_, u1) = lib.take_remote_likes_sync(&[], &empty_songs, &[yt_row], 3_000, false).unwrap();
        let (_, u2) = lib.take_remote_likes_sync(&[], &empty_songs, &[sp_row], 4_000, false).unwrap();
        assert!(u1.is_empty() && u2.is_empty());
        assert!(lib.is_liked(t1).unwrap() && lib.is_liked(t2).unwrap());
    }
}

#[test]
fn top_run_does_not_resurrect_after_transient_gone_overwritten_by_explicit_unlike() {
    let empty_songs = std::collections::HashMap::new();

    // 1. Transient `gone` -> explicit local unlike (even immediately in the same ms)
    // -> top-run reappearance MUST stay unliked.
    {
        let lib = lib();
        let mut yt_only = yt("yt-ov-local", "Local Override", "Override Band", 200_000, false);
        yt_only.album = Some(AlbumRef::new(None, "Override Album 1"));
        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_only.clone())], &empty_songs, &[], 1_000, false)
            .unwrap();
        let tid = new[0];

        let gone = lib.remote_likes(Service::Youtube).unwrap();
        let (_, unliked) = lib
            .take_remote_likes_sync(&[], &empty_songs, &gone, 2_000, false)
            .unwrap();
        assert_eq!(unliked, vec![tid]);

        // Explicit local unlike overwrites the transient tombstone.
        lib.unlike(tid).unwrap();

        let (resurrected, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_only)], &empty_songs, &[], 3_000, false)
            .unwrap();
        assert!(resurrected.is_empty(), "must not resurrect after explicit local unlike");
        assert!(!lib.is_liked(tid).unwrap());
        let rows = lib.remote_likes(Service::Youtube).unwrap();
        assert_eq!(rows.len(), 1);
        assert!(!rows[0].pulled);
    }

    // 2. Transient `gone` -> Mesh/peer unlike overwriting `likes` -> top-run
    // reappearance MUST stay unliked.
    {
        let lib = lib();
        let mut yt_only = yt("yt-ov-mesh", "Mesh Override", "Override Band", 200_000, false);
        yt_only.album = Some(AlbumRef::new(None, "Override Album 2"));
        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_only.clone())], &empty_songs, &[], 1_000, true)
            .unwrap();
        let tid = new[0];
        lib.like_at(tid, 10_000).unwrap();

        let gone = lib.remote_likes(Service::Youtube).unwrap();
        lib.take_remote_likes_sync(&[], &empty_songs, &gone, 2_000, false).unwrap();

        // Peer Mesh unlike arrives with a newer timestamp / peer device id.
        lib.write(|tx| {
            tx.execute(
                "UPDATE likes SET deleted = 1, updated_at = 50_000, updated_by = 'phone-peer'
                  WHERE target_kind = 'track' AND target_id = ?1",
                [tid.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

        let (resurrected, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_only)], &empty_songs, &[], 3_000, false)
            .unwrap();
        assert!(resurrected.is_empty(), "must not resurrect after Mesh unlike");
        assert!(!lib.is_liked(tid).unwrap());
    }

    // 3. Normal re-like at top-run (explicit local unlike with NO `remote_gone`)
    // MUST still like the track at the top.
    {
        let lib = lib();
        let mut yt_relike = yt("yt-relike", "Normal Relike", "Override Band", 200_000, false);
        yt_relike.album = Some(AlbumRef::new(None, "Override Album 3"));
        let tid = lib.upsert_stream_track(&yt_relike).unwrap();
        lib.like(tid).unwrap();
        lib.unlike(tid).unwrap();
        let (added, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_relike)], &empty_songs, &[], 4_000, false)
            .unwrap();
        assert_eq!(added, vec![tid]);
        assert!(lib.is_liked(tid).unwrap());
    }

    // 4. Cross-service transient `gone` return: track transiently vanishes from
    // YouTube, then returns via Spotify at top-run -> restores in its original
    // historical slot below a newer local like.
    {
        let lib = lib();
        let mut yt_s = yt("yt-xsvc", "Cross Service", "Cross Band", 200_000, false);
        yt_s.album = Some(AlbumRef::new(None, "Cross Album"));
        yt_s.isrc = Some("USXSV2600001".into());
        let mut sp_s = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-xsvc"), "Cross Service");
        sp_s.artists = yt_s.artists.clone();
        sp_s.album = yt_s.album.clone();
        sp_s.duration_ms = Some(200_000);
        sp_s.isrc = yt_s.isrc.clone();

        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_s)], &empty_songs, &[], 1_000, true)
            .unwrap();
        let tid = new[0];
        lib.like_at(tid, 10_000).unwrap();

        let newer_local = lib
            .upsert_track(&Track::new("Newer Local", ArtistCredit::single("Local Act", None)))
            .unwrap()
            .id;
        lib.like_at(newer_local, 50_000).unwrap();

        let gone = lib.remote_likes(Service::Youtube).unwrap();
        lib.take_remote_likes_sync(&[], &empty_songs, &gone, 2_000, false).unwrap();
        assert!(!lib.is_liked(tid).unwrap());

        let (restored, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(sp_s)], &empty_songs, &[], 3_000, false)
            .unwrap();
        assert_eq!(restored, vec![tid]);
        let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(order, vec![newer_local, tid]);
    }

    // 5. Two returning remote IDs mapping to the SAME `TrackId` in a single
    // top-run after transient `gone` -> explicit local unlike MUST NOT resurrect
    // on the second entry.
    {
        let lib = lib();
        let mut yt_a = yt("yt-ov-dup-a", "Dup Override", "Dup Band", 200_000, false);
        yt_a.album = Some(AlbumRef::new(None, "Dup Album"));
        yt_a.isrc = Some("USOVD2600001".into());
        let mut yt_b = yt("yt-ov-dup-b", "Dup Override", "Dup Band", 200_000, false);
        yt_b.album = yt_a.album.clone();
        yt_b.isrc = yt_a.isrc.clone();

        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a.clone())], &empty_songs, &[], 1_000, false)
            .unwrap();
        let tid = new[0];
        let gone = lib.remote_likes(Service::Youtube).unwrap();
        lib.take_remote_likes_sync(&[], &empty_songs, &gone, 2_000, false).unwrap();
        lib.unlike(tid).unwrap();

        let (resurrected, _) = lib
            .take_remote_likes_sync(
                &[RemoteLikeItem::Add(yt_a), RemoteLikeItem::Add(yt_b)],
                &empty_songs,
                &[],
                3_000,
                false,
            )
            .unwrap();
        assert!(resurrected.is_empty(), "second remote ID for same track must not resurrect");
        assert!(!lib.is_liked(tid).unwrap());
        let rows = lib.remote_likes(Service::Youtube).unwrap();
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| !r.pulled));
    }

    // 6. Two linked recording twins returning together in a single top-run
    // after transient `gone` -> explicit local/Mesh unlike MUST NOT resurrect
    // via the second twin.
    {
        let lib = lib();
        let mut yt_t1 = yt("yt-ov-twin-1", "Twin Ov Alpha", "Twin Ov Band A", 200_000, false);
        yt_t1.album = Some(AlbumRef::new(None, "Twin Ov OST"));
        let mut yt_t2 = yt("yt-ov-twin-2", "Twin Ov Beta", "Twin Ov Band B", 200_000, false);
        yt_t2.album = Some(AlbumRef::new(None, "Twin Ov Deluxe"));

        let t1 = lib.upsert_stream_track(&yt_t1).unwrap();
        let t2 = lib.upsert_stream_track(&yt_t2).unwrap();
        assert_ne!(t1, t2);
        assert!(lib.link_recording(t1, t2, "manual").unwrap());

        lib.take_remote_likes_sync(&[RemoteLikeItem::Add(yt_t1.clone())], &empty_songs, &[], 1_000, false)
            .unwrap();
        let gone = lib.remote_likes(Service::Youtube).unwrap();
        lib.take_remote_likes_sync(&[], &empty_songs, &gone, 2_000, false).unwrap();
        assert!(!lib.is_liked(t1).unwrap() && !lib.is_liked(t2).unwrap());

        // Peer Mesh unlike overwrites T1's tombstone.
        lib.write(|tx| {
            tx.execute(
                "UPDATE likes SET deleted = 1, updated_at = 50_000, updated_by = 'phone-peer'
                  WHERE target_kind = 'track' AND target_id = ?1",
                [t1.to_string()],
            )?;
            Ok(())
        })
        .unwrap();

        let (resurrected, _) = lib
            .take_remote_likes_sync(
                &[RemoteLikeItem::Add(yt_t1), RemoteLikeItem::Add(yt_t2)],
                &empty_songs,
                &[],
                3_000,
                false,
            )
            .unwrap();
        assert!(resurrected.is_empty(), "linked twin in same top-run must not resurrect");
        assert!(!lib.is_liked(t1).unwrap() && !lib.is_liked(t2).unwrap());
    }

    // 7. Cross-pull variant: Pull 1 returns ID A (`Overridden` -> stays unliked),
    // Pull 2 returns ID B for the same track ahead of A in top-run -> MUST STILL
    // stay unliked; then a manual local re-like clears `remote_gone` so a later
    // explicit unlike + genuine top-run re-like works normally.
    {
        let lib = lib();
        let mut yt_a = yt("yt-xpull-a", "Cross Pull", "Cross Pull Band", 200_000, false);
        yt_a.album = Some(AlbumRef::new(None, "Cross Pull Album"));
        yt_a.isrc = Some("USXPL2600001".into());
        let mut yt_b = yt("yt-xpull-b", "Cross Pull", "Cross Pull Band", 200_000, false);
        yt_b.album = yt_a.album.clone();
        yt_b.isrc = yt_a.isrc.clone();
        let mut yt_c = yt("yt-xpull-c", "Cross Pull", "Cross Pull Band", 200_000, false);
        yt_c.album = yt_a.album.clone();
        yt_c.isrc = yt_a.isrc.clone();

        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a.clone())], &empty_songs, &[], 1_000, false)
            .unwrap();
        let tid = new[0];
        let gone = lib.remote_likes(Service::Youtube).unwrap();
        lib.take_remote_likes_sync(&[], &empty_songs, &gone, 2_000, false).unwrap();
        lib.unlike(tid).unwrap();

        // Pull 1: A returns -> Overridden, stays unliked, marker kept.
        let (r1, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a)], &empty_songs, &[], 3_000, false)
            .unwrap();
        assert!(r1.is_empty());
        assert!(!lib.is_liked(tid).unwrap());

        // Pull 2: B returns ahead of Known(A) in top-run -> STILL stays unliked.
        let (r2, _) = lib
            .take_remote_likes_sync(
                &[RemoteLikeItem::Add(yt_b), RemoteLikeItem::Known(Some(tid))],
                &empty_songs,
                &[],
                4_000,
                false,
            )
            .unwrap();
        assert!(r2.is_empty(), "cross-pull second remote ID in top-run must not resurrect");
        assert!(!lib.is_liked(tid).unwrap());

        // Manual local re-like clears `remote_gone`; a subsequent local unlike +
        // genuine top-run re-like (ID C) works normally.
        lib.like(tid).unwrap();
        assert!(lib.is_liked(tid).unwrap());
        lib.unlike(tid).unwrap();
        assert!(!lib.is_liked(tid).unwrap());
        let (r3, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_c)], &empty_songs, &[], 5_000, false)
            .unwrap();
        assert_eq!(r3, vec![tid]);
        assert!(lib.is_liked(tid).unwrap());
    }

    // 8. Confirmed remote absence clears `Overridden` without any local `lib.like()`:
    // transient `gone` -> explicit unlike -> A returns (`Overridden`, stays unliked)
    // -> full pull confirms A absent (`gone`) -> A genuinely re-liked on service ->
    // MUST restore as liked.
    {
        let lib = lib();
        let mut yt_a = yt("yt-abs-a", "Confirmed Absent", "Absent Band", 200_000, false);
        yt_a.album = Some(AlbumRef::new(None, "Absent Album"));

        let (new, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a.clone())], &empty_songs, &[], 1_000, false)
            .unwrap();
        let tid = new[0];

        // Transient `gone` followed by explicit local unlike.
        let gone1 = lib.remote_likes(Service::Youtube).unwrap();
        lib.take_remote_likes_sync(&[], &empty_songs, &gone1, 2_000, false).unwrap();
        lib.unlike(tid).unwrap();

        // A returns -> `Overridden`, stays unliked, recorded with `pulled = false`.
        let (r1, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a.clone())], &empty_songs, &[], 3_000, false)
            .unwrap();
        assert!(r1.is_empty());
        assert!(!lib.is_liked(tid).unwrap());

        // Full pull confirms A is now absent on the service (no local `lib.like()`!).
        let gone2 = lib.remote_likes(Service::Youtube).unwrap();
        assert_eq!(gone2.len(), 1);
        assert!(!gone2[0].pulled);
        let (_, u2) = lib
            .take_remote_likes_sync(&[], &empty_songs, &gone2, 4_000, false)
            .unwrap();
        assert!(u2.is_empty());
        assert!(!lib.is_liked(tid).unwrap());

        // User genuinely re-likes A on the service -> restores as liked!
        let (r2, _) = lib
            .take_remote_likes_sync(&[RemoteLikeItem::Add(yt_a)], &empty_songs, &[], 5_000, false)
            .unwrap();
        assert_eq!(r2, vec![tid]);
        assert!(lib.is_liked(tid).unwrap());
    }
}

#[test]
fn anchored_tight_gap_preserves_newest_first_order_in_liked_tracks() {
    let empty_songs = std::collections::HashMap::new();
    let mk = |id: &str, title: &str| {
        let mut s = yt(id, title, "Tight Band", 200_000, false);
        s.album = Some(AlbumRef::new(None, format!("Tight Album {id}")));
        s
    };

    // 1. Tight interior gap (`upper = 102, lower = 100`, 2 new tracks both get
    // tied timestamp `101`): oldest-first upsert gives `yt_newer` a higher
    // `track.seq` so `ORDER BY updated_at DESC, t.seq DESC` keeps newest-first.
    {
        let lib = lib();
        let t_upper = lib
            .upsert_track(&Track::new("Upper", ArtistCredit::single("Anchor", None)))
            .unwrap()
            .id;
        let t_lower = lib
            .upsert_track(&Track::new("Lower", ArtistCredit::single("Anchor", None)))
            .unwrap()
            .id;
        lib.like_at(t_upper, 102).unwrap();
        lib.like_at(t_lower, 100).unwrap();

        let yt_newer = mk("yt-gap-newer", "Gap Newer");
        let yt_older = mk("yt-gap-older", "Gap Older");
        lib.take_remote_likes_sync(
            &[
                RemoteLikeItem::Known(Some(t_upper)),
                RemoteLikeItem::Add(yt_newer.clone()),
                RemoteLikeItem::Add(yt_older.clone()),
                RemoteLikeItem::Known(Some(t_lower)),
            ],
            &empty_songs,
            &[],
            500,
            false,
        )
        .unwrap();

        let id_newer = lib.track_by_remote(&yt_newer.id).unwrap().unwrap();
        let id_older = lib.track_by_remote(&yt_older.id).unwrap().unwrap();
        let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(order, vec![t_upper, id_newer, id_older, t_lower]);
    }

    // 2. Adjacent 1 ms gap (`upper = 100, lower = 99`, 2 new tracks both get
    // `99`): still preserves `[t_upper, id_newer, id_older, t_lower]`.
    {
        let lib = lib();
        let t_upper = lib
            .upsert_track(&Track::new("Adj Upper", ArtistCredit::single("Anchor", None)))
            .unwrap()
            .id;
        let t_lower = lib
            .upsert_track(&Track::new("Adj Lower", ArtistCredit::single("Anchor", None)))
            .unwrap()
            .id;
        lib.like_at(t_upper, 100).unwrap();
        lib.like_at(t_lower, 99).unwrap();

        let yt_newer = mk("yt-adj-newer", "Adj Newer");
        let yt_older = mk("yt-adj-older", "Adj Older");
        lib.take_remote_likes_sync(
            &[
                RemoteLikeItem::Known(Some(t_upper)),
                RemoteLikeItem::Add(yt_newer.clone()),
                RemoteLikeItem::Add(yt_older.clone()),
                RemoteLikeItem::Known(Some(t_lower)),
            ],
            &empty_songs,
            &[],
            500,
            false,
        )
        .unwrap();

        let id_newer = lib.track_by_remote(&yt_newer.id).unwrap().unwrap();
        let id_older = lib.track_by_remote(&yt_older.id).unwrap().unwrap();
        let order: Vec<TrackId> = lib.liked_tracks(0, 10).unwrap().into_iter().map(|t| t.id).collect();
        assert_eq!(order, vec![t_upper, id_newer, id_older, t_lower]);
    }
}
