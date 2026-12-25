use super::*;

#[test]
fn files_are_recognised_by_name_and_place() {
    let k = |p| kind_of(p);
    assert_eq!(k("Spotify Extended Streaming History/Streaming_History_Audio_2019-2020_0.json"), Some(Kind::Extended));
    assert_eq!(k("MyData/endsong_3.json"), Some(Kind::Extended));
    assert_eq!(k("Spotify Extended Streaming History/Streaming_History_Video_2020.json"), None);
    assert_eq!(k("MyData/StreamingHistory_music_0.json"), Some(Kind::OldHistory));
    assert_eq!(k("MyData/StreamingHistory0.json"), Some(Kind::OldHistory));
    assert_eq!(k("MyData/StreamingHistory_podcast_0.json"), None);
    assert_eq!(k("MyData/YourLibrary.json"), Some(Kind::Library));
    assert_eq!(k("MyData/Playlist1.json"), Some(Kind::SpotifyPlaylists));
    assert_eq!(k("Takeout/YouTube and YouTube Music/history/watch-history.json"), Some(Kind::YoutubeJson));
    assert_eq!(k("Takeout/YouTube и YouTube Music/история/история просмотра.json"), Some(Kind::YoutubeJson));
    assert_eq!(k("Takeout/YouTube и YouTube Music/плейлисты/Вечер-видео.csv"), Some(Kind::YoutubePlaylist));
    assert_eq!(k("Takeout/YouTube and YouTube Music/playlists/Liked music.csv"), Some(Kind::YoutubePlaylist));
    // Other CSVs and HTML pages are told by what they hold.
    assert_eq!(k("Takeout/YouTube and YouTube Music/subscriptions/subscriptions.csv"), Some(Kind::Csv));
    assert_eq!(k("Takeout/YouTube and YouTube Music/music (library and uploads)/music library songs.csv"), Some(Kind::Csv));
    assert_eq!(k("Temp/Made in Abyss OST 1-videos.csv"), Some(Kind::Csv));
    assert_eq!(k("Temp/watch-history.html"), Some(Kind::YoutubeHtml));
    assert_eq!(k("Temp/watch-history.json"), Some(Kind::YoutubeJson));
    assert_eq!(k("Temp/Clean It_ Restaurant Cleanup"), None);
    assert_eq!(k("notes/readme.txt"), None);
    assert_eq!(k("other/data.json"), None);
}

#[test]
fn csv_and_html_are_told_by_their_start() {
    let s = |kind, head: &str| sniff(kind, head.as_bytes());
    assert_eq!(s(Kind::Csv, "Video ID,Playlist Video Creation Timestamp\nabc,1\n"), Some(Kind::YoutubePlaylist));
    assert_eq!(
        s(Kind::Csv, "\u{feff}Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2\n"),
        Some(Kind::MusicLibrary)
    );
    assert_eq!(
        s(Kind::YoutubePlaylist, "Playlist ID,Add new videos to top,Playlist Title (Original)\n"),
        Some(Kind::PlaylistIndex)
    );
    assert_eq!(s(Kind::Csv, "Playlist Id,Channel Id,Time Created,Title\n"), Some(Kind::YoutubePlaylist));
    // The old layout's header is localised: in a playlist folder it still is one.
    assert_eq!(s(Kind::YoutubePlaylist, "Идентификатор плейлиста,Канал\n"), Some(Kind::YoutubePlaylist));
    assert_eq!(s(Kind::Csv, "Идентификатор плейлиста,Канал\n"), None);
    assert_eq!(s(Kind::Csv, "Title,Playable ID,Timestamp\nClean It,Ugkx,2025\n"), None);
    assert_eq!(s(Kind::Csv, "Channel Id,Channel Url,Channel Title\n"), None);
    assert_eq!(s(Kind::YoutubeHtml, "<html><style>.mdl-grid{}</style>"), Some(Kind::YoutubeHtml));
    assert_eq!(s(Kind::YoutubeHtml, "<html><body>hello</body></html>"), None);
}

/// An entry of a My Activity page.
fn cell(header: &str, body: &str) -> String {
    format!(
        "<div class=\"outer-cell mdl-cell mdl-cell--12-col mdl-shadow--2dp\"><div class=\"mdl-grid\">\
         <div class=\"header-cell mdl-cell mdl-cell--12-col\"><p class=\"mdl-typography--title\">{header}<br></p></div>\
         <div class=\"content-cell mdl-cell mdl-cell--6-col mdl-typography--body-1\">{body}</div>\
         <div class=\"content-cell mdl-cell mdl-cell--6-col mdl-typography--body-1 mdl-typography--text-right\"></div>\
         <div class=\"content-cell mdl-cell mdl-cell--12-col mdl-typography--caption\"><b>Products:</b><br>&emsp;YouTube<br>\
         <a href=\"https://myaccount.google.com/activitycontrols\">here</a>.</div></div></div>"
    )
}

fn page(cells: &[String]) -> String {
    format!(
        "<html><head><style>.outer-cell{{}} .mdl-grid{{}}</style></head><body><div class=\"mdl-grid\">{}</div></body></html>",
        cells.concat()
    )
}

#[test]
fn watch_history_page() {
    let html = page(&[
        cell(
            "YouTube Music",
            "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=fm7INtTR5Pk\">lazy cat - Eve (Live ver)</a><br>\
             <a href=\"https://www.youtube.com/channel/UCxxxxxxxxxxxxxxxxxxxxxx\">Eve - Topic</a><br>\
             Oct 15, 2026, 4:55:46\u{202f}PM IDT<br>",
        ),
        cell(
            "YouTube",
            "Watched\u{a0}<a href=\"https://www.youtube.com/watch?v=plainVideo1\">How to cook</a><br>\
             <a href=\"https://www.youtube.com/channel/UCyyyyyyyyyyyyyyyyyyyyyy\">Blogger</a><br>\
             Oct 15, 2026, 3:00:00\u{202f}PM IDT<br>",
        ),
        // A removed video: its url as the title, no channel.
        cell(
            "YouTube Music",
            "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=removedVid1\">https://music.youtube.com/watch?v=removedVid1</a><br>\
             Jan 6, 2026, 12:46:24\u{202f}AM IDT<br>",
        ),
        cell(
            "YouTube Music",
            "Вы смотрели <a href=\"https://music.youtube.com/watch?v=gruppaKrovi&amp;t=3\">Rock &amp; Roll &#39;n&#39; &quot;Кино&quot;</a><br>\
             <a href=\"https://www.youtube.com/channel/UCzzzzzzzzzzzzzzzzzzzzzz\">Кино</a><br>\
             15 окт. 2026 г., 16:55:46 MSK<br>",
        ),
        cell("YouTube Music", "Searched for <a href=\"https://music.youtube.com/search?q=eve\">eve</a><br>Oct 15, 2026, 4:00:00 PM IDT<br>"),
        cell("Google Play", "Used <a href=\"https://play.google.com/watch?v=notyoutube1\">x</a><br>Oct 15, 2026, 4:00:00 PM IDT<br>"),
    ]);
    let mut out = ExportData::default();
    assert!(html_history(&html, &mut out));
    assert_eq!(out.plays.len(), 4);
    let p = &out.plays[0];
    assert_eq!(p.item.id.as_deref(), Some("fm7INtTR5Pk"));
    assert_eq!(p.item.title, "lazy cat - Eve (Live ver)");
    assert_eq!(p.item.artist, "Eve");
    assert_eq!(p.outcome, Outcome::Unknown);
    assert_eq!(
        p.watched,
        Some(Watched { music_app: true, music_url: true, topic: true, vevo: false, removed: false })
    );
    assert_eq!(p.start_ms, parse_time("2026-10-15T13:55:46Z").unwrap());
    let plain = &out.plays[1];
    assert_eq!((plain.item.id.as_deref(), plain.item.artist.as_str()), (Some("plainVideo1"), "Blogger"));
    assert_eq!(
        plain.watched,
        Some(Watched { music_app: false, music_url: false, topic: false, vevo: false, removed: false })
    );
    assert_eq!(out.plays[2].item.title, "");
    assert_eq!(out.plays[2].item.artist, "");
    assert!(out.plays[2].watched.is_some_and(|w| w.removed));
    assert_eq!(out.plays[2].start_ms, parse_time("2026-01-05T21:46:24Z").unwrap());
    let kino = &out.plays[3];
    assert_eq!(kino.item.id.as_deref(), Some("gruppaKrovi"));
    assert_eq!(kino.item.title, "Rock & Roll 'n' \"Кино\"");
    assert_eq!(kino.start_ms, parse_time("2026-10-15T13:55:46Z").unwrap());
    assert_eq!(out.plain_watched, HashSet::from(["plainVideo1".to_owned()]));

    let mut out = ExportData::default();
    assert!(!html_history("<html><style>.mdl-grid{}</style><body>Search history</body></html>", &mut out));
}

/// A watched entry `at_s` seconds into the history.
fn entry(id: &str, at_s: i64, music_app: bool, topic: bool, title: &str, artist: &str) -> Play {
    Play {
        item: Item::new(Service::Youtube, Some(id.to_owned()), title, artist, None),
        start_ms: 1_000_000_000_000 + at_s * 1000,
        ms_played: None,
        outcome: Outcome::Unknown,
        watched: Some(Watched {
            music_app,
            music_url: false,
            topic,
            vevo: false,
            removed: false,
        }),
        precision: PlayPrecision::Exact,
    }
}

/// A watch history's plays end as the gap to the next entry says: an
/// early skip under 30 s, a late one under 90 s, heard out under half
/// an hour, unknown after that and at the end; a known length decides
/// between a complete and a skip; a service's own outcome stays.
#[test]
fn outcome_by_gap() {
    let mut plays = vec![
        entry("a0000000001", 0, true, true, "A", "X"),
        entry("a0000000002", 20, true, true, "B", "X"),
        entry("a0000000003", 80, false, false, "C", "Y"),
        entry("a0000000004", 300, true, true, "D", "X"),
        entry("a0000000005", 300 + 3_600, true, true, "E", "X"),
        entry("a0000000006", 300 + 3_600 + 100, true, true, "F", "X"),
        entry("a0000000007", 300 + 3_600 + 200, true, true, "G", "X"),
    ];
    let mut spotify = entry("s1", 10, false, false, "S", "Z");
    (spotify.watched, spotify.ms_played, spotify.outcome) = (None, Some(5_000), Outcome::Skip);
    plays.push(spotify);
    // E is 200 s long: 100 s of it is a skip; F 100 s long, heard out.
    let length = |i: &Item| match i.title.as_str() {
        "E" => Some(200_000),
        "F" => Some(100_000),
        _ => None,
    };
    infer_outcomes(&mut plays, length);
    let got: Vec<(Outcome, Option<u64>)> = plays.iter().map(|p| (p.outcome, p.ms_played)).collect();
    assert_eq!(got, vec![
        (Outcome::Skip, Some(20_000)),
        (Outcome::Skip, Some(60_000)),
        (Outcome::Complete, Some(220_000)),
        (Outcome::Unknown, None),
        (Outcome::Skip, Some(100_000)),
        (Outcome::Complete, Some(100_000)),
        (Outcome::Unknown, None),
        (Outcome::Skip, Some(5_000)),
    ]);
}

/// A «- Topic» channel's video is music under plain «YouTube» too, as
/// A «- Topic» or VEVO channel's video is music under plain «YouTube» too,
/// as is a video the music side knows or a known artist's explicit music video;
/// ordinary plain-YouTube uploads from a known artist (like "Studio tour") are not.
#[test]
fn topic_under_youtube_is_music() {
    let known = HashSet::from(["likedSong01".to_owned()]);
    let artists = HashSet::from([artist_key("Kevin Penkin")]);
    let is = |p: &Play| is_music_play(p, &known, &artists);
    assert!(is(&entry("v0000000001", 0, false, true, "Hanezeve Caradhina", "Kevin Penkin")));
    assert!(is(&entry("likedSong01", 0, false, false, "anything", "a channel")));
    assert!(!is(&entry("v0000000002", 0, false, false, "Studio tour", "kevin penkin")));
    assert!(!is(&entry("v0000000006", 0, false, false, "Tears of Suzume", "kevin penkin")));
    assert!(is(&entry("v0000000007", 0, false, false, "Tears of Suzume (Official Audio)", "kevin penkin")));
    assert!(is(&entry("v0000000003", 0, false, false, "Kevin Penkin - Live", "Kevin PenkinVEVO")));
    assert!(!is(&entry("v0000000004", 0, false, false, "How to cook rice", "Blogger")));
    assert!(!is(&entry("v0000000005", 0, false, false, "Some song (Official Video)", "Someone")), "plain YouTube needs more than a title");
    let mut spotify = entry("s1", 0, false, false, "Song", "Anyone");
    spotify.watched = None;
    assert!(is(&spotify), "a service's own history is music");
}

/// Under «YouTube Music» a video is music only when its channel, its
/// id or its title says so: a podcast or a vlog it played is no play.
#[test]
fn non_music_under_ytm_skipped() {
    let (known, artists) = (HashSet::new(), HashSet::new());
    let is = |p: &Play| is_music_play(p, &known, &artists);
    assert!(is(&entry("v0000000001", 0, true, true, "Song", "Eve")));
    assert!(is(&entry("v0000000002", 0, true, false, "Eve - Kaikai Kitan (Official Video)", "Eve")));
    assert!(is(&entry("v0000000003", 0, true, false, "Made in Abyss OST - Hanezeve", "Uploader")));
    assert!(is(&entry("v0000000004", 0, true, false, "Song feat. Someone", "Uploader")));
    assert!(is(&entry("v0000000005", 0, true, false, "Группа — Песня (клип)", "Uploader")));
    assert!(!is(&entry("v0000000006", 0, true, false, "Podcast #42: how we work", "Talk show")));
    assert!(!is(&entry("v0000000007", 0, true, false, "Software engineering vlog", "Someone")));
    assert!(!is(&entry("v0000000008", 0, true, false, "Mvideo unboxing", "Shop")), "a word, not a part of one");
}

#[test]
fn activity_dates() {
    let t = |s: &str| parse_activity_time(s);
    let at = |s: &str| parse_time(s).unwrap();
    assert_eq!(t("Oct 15, 2026, 4:55:46\u{202f}PM IDT"), Some(at("2026-10-15T13:55:46Z")));
    assert_eq!(t("Oct 15, 2026, 4:55:46 PM IDT"), Some(at("2026-10-15T13:55:46Z")));
    assert_eq!(t("Jan 1, 2026, 12:05:00 AM EST"), Some(at("2026-01-01T05:05:00Z")));
    assert_eq!(t("Jan 1, 2026, 12:05:00 PM PST"), Some(at("2026-01-01T20:05:00Z")));
    assert_eq!(t("15 окт. 2026 г., 16:55:46 MSK"), Some(at("2026-10-15T13:55:46Z")));
    assert_eq!(t("3 мая 2025 г., 09:00:00 CEST"), Some(at("2025-05-03T07:00:00Z")));
    assert_eq!(t("3 мар. 2025 г., 09:00:00 CET"), Some(at("2025-03-03T08:00:00Z")));
    assert_eq!(t("15.10.2026, 16:55:46 GMT+03:00"), Some(at("2026-10-15T13:55:46Z")));
    assert_eq!(t("Oct 15, 2026, 4:55:46 PM GMT-04:30"), Some(at("2026-10-15T21:25:46Z")));
    assert_eq!(t("Oct 15, 2026, 4:55:46 PM UTC"), Some(at("2026-10-15T16:55:46Z")));
    // Complete timezone tokens resolve before month prefixes: NOVT is UTC+7, NOT November.
    assert_eq!(t("Oct 15, 2026, 4:55:46 PM NOVT"), Some(at("2026-10-15T09:55:46Z")));
    assert_eq!(t("Nov 15, 2026, 4:55:46 PM NOVT"), Some(at("2026-11-15T09:55:46Z")));
    // Unrecognized explicit timezone tokens are rejected instead of silently assuming UTC.
    assert_eq!(t("Oct 15, 2026, 4:55:46 PM XYZT"), None);
    assert_eq!(t("Oct 15, 2026, 4:55:46 PM MAYT"), None);
    assert_eq!(t("2026-10-15T16:55:46Z"), Some(at("2026-10-15T16:55:46Z")));
    assert_eq!(t("вчера"), None);
    assert_eq!(t("Oct 2026"), None);
}

#[test]
fn library_songs_are_likes_with_their_artists() {
    let csv = "Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2,Artist Name 3\n\
               abcdefghijk,Song,Album,Main,Guest,\n \
               -Jn0EGU5S-g,\"Title, with comma\",,Solo,Solo,\n\
               not an id,X,Y,Z,,\n";
    let songs = library_songs(csv);
    assert_eq!(songs.len(), 2);
    assert_eq!(songs[0].id.as_deref(), Some("abcdefghijk"));
    assert_eq!((songs[0].title.as_str(), songs[0].artist.as_str()), ("Song", "Main"));
    assert_eq!(songs[0].featured, ["Guest"]);
    assert_eq!(songs[0].album.as_deref(), Some("Album"));
    assert_eq!(songs[1].id.as_deref(), Some("-Jn0EGU5S-g"));
    assert_eq!(songs[1].title, "Title, with comma");
    assert!(songs[1].featured.is_empty());
    assert_eq!(songs[1].album, None);
}

#[test]
fn loose_takeout_files() {
    let dir = tempfile::tempdir().unwrap();
    let put = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    put(
        "playlists.csv",
        "Playlist ID,Add new videos to top,Playlist Description (Original),Playlist Title (Original),Playlist Title (Original) Language,Playlist Visibility\n\
         PLaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa,False,,Made in Abyss OST 1,,Unlisted\n\
         PLbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb,False,,Re: Zero / Best,,Private\n\
         PLcccccccccccccccccccccccccccccccc,False,,Watch later,,Private\n",
    );
    // Downloaded twice: the browser's « (1)».
    put("Made in Abyss OST 1-videos (1).csv", "Video ID,Playlist Video Creation Timestamp\nsongAAAAAA1,2025-05-11T00:34:07+00:00\nsongBBBBBB2,2025-05-11T00:34:07+00:00\n");
    put("Re_ Zero _ Best-videos.csv", "Video ID,Playlist Video Creation Timestamp\nsongAAAAAA1,2025-05-11T00:34:07+00:00\n");
    put("Watch later-videos.csv", "Video ID,Playlist Video Creation Timestamp\nlaterVideo1,2026-04-03T03:58:22+00:00\n");
    // Takeout's older naming: `<title>.csv`, no index entry.
    put("Old one.csv", "Video ID,Playlist Video Creation Timestamp\nsongBBBBBB2,2020-01-01T00:00:00+00:00\n");
    put(
        "music library songs.csv",
        "Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2\n songAAAAAA1,Hanezeve Caradhina,Made in Abyss OST,Kevin Penkin,\n",
    );
    put(
        "watch-history.html",
        &page(&[cell(
            "YouTube Music",
            "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=songBBBBBB2\">Underground River</a><br>\
             <a href=\"https://www.youtube.com/channel/UCxxxxxxxxxxxxxxxxxxxxxx\">Kevin Penkin - Topic</a><br>\
             Oct 15, 2026, 4:55:46\u{202f}PM IDT<br>",
        )]),
    );
    // Not export files: a game's save, a search history, notes.
    put("saves data.csv", "Title,Playable ID,Timestamp\nClean It: Restaurant Cleanup,Ugkxg96n,2025-11-09T00:16:16+00:00\n");
    put("Clean It_ Restaurant Cleanup", "{\"wallet\":{\"coins\":0}}");
    put("search-history.html", &page(&[cell("YouTube", "Searched for <a href=\"https://www.youtube.com/results?search_query=x\">x</a><br>Oct 15, 2026, 4:00:00 PM IDT<br>")]));
    put("notes.html", "<html><body>hi</body></html>");

    let data = read_export(dir.path(), true, Locale::Ru).unwrap();
    assert!(data.problems.is_empty(), "{:?}", data.problems);
    assert_eq!(data.plays.len(), 1);
    assert!(data.likes.is_empty(), "a song of the music library is no like");
    assert_eq!(data.saved.len(), 1);
    assert_eq!(data.saved[0].title, "Hanezeve Caradhina");
    assert_eq!(data.saved[0].album.as_deref(), Some("Made in Abyss OST"));
    let names: Vec<(&str, Option<&str>)> =
        data.playlists.iter().map(|p| (p.name.as_str(), p.remote.as_deref())).collect();
    assert_eq!(
        names,
        [
            ("Made in Abyss OST 1", Some("PLaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")),
            ("Old one", None),
            ("Re: Zero / Best", Some("PLbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")),
        ]
    );
    // Titles from the library (it wins) and from the history.
    let abyss = &data.playlists[0].items;
    assert_eq!((abyss[0].title.as_str(), abyss[0].artist.as_str()), ("Hanezeve Caradhina", "Kevin Penkin"));
    assert_eq!((abyss[1].title.as_str(), abyss[1].artist.as_str()), ("Underground River", "Kevin Penkin"));
    let mut files = data.files.clone();
    files.sort();
    assert_eq!(files.len(), 7, "{files:?}");
    assert!(files.iter().all(|f| !f.contains("saves") && !f.contains("search") && !f.contains("notes")));

    // Without the music library: its file is not read at all.
    let data = read_export(dir.path(), false, Locale::Ru).unwrap();
    assert!(data.saved.is_empty() && data.likes.is_empty());
    assert_eq!(data.files.len(), 6);
    let abyss = &data.playlists[0].items;
    assert_eq!(abyss[0].title, "", "no title from the file left out");
    assert_eq!(abyss[1].title, "Underground River");
}

#[test]
fn times_titles_and_channels() {
    assert_eq!(parse_time("1970-01-01T00:00:01Z"), Some(1000));
    assert_eq!(parse_time("1970-01-01T00:00:01.5Z"), Some(1500));
    assert_eq!(parse_time("1970-01-01 00:01"), Some(60_000));
    assert_eq!(parse_time("вчера"), None);
    assert_eq!(watched_title("Watched One More Time"), "One More Time");
    assert_eq!(watched_title("Просмотрено: Группа крови"), "Группа крови");
    assert_eq!(watched_title("https://music.youtube.com/watch?v=abcdefghijk"), "");
    assert_eq!(channel_artist("Daft Punk - Topic"), "Daft Punk");
    assert_eq!(channel_artist("DaftPunkVEVO"), "DaftPunk");
    assert_eq!(channel_artist("Кино"), "Кино");
    assert_eq!(video_id("https://music.youtube.com/watch?v=yt-gruppa-1"), Some("yt-gruppa-1".into()));
    assert_eq!(video_id("https://www.youtube.com/watch?feature=x&v=abcdefghijk#t"), Some("abcdefghijk".into()));
    assert_eq!(video_id("https://music.youtube.com/watch?v=short"), None);
}

#[test]
fn csv_handles_quotes_and_newlines() {
    let rows = csv_rows("a,\"b, c\",\"say \"\"hi\"\"\"\r\n\"multi\nline\",x\nlast");
    assert_eq!(rows[0], vec!["a", "b, c", "say \"hi\""]);
    assert_eq!(rows[1], vec!["multi\nline", "x"]);
    assert_eq!(rows[2], vec!["last"]);
}

#[test]
fn extended_play_outcomes() {
    let play = |ms: u64, reason: &str, skipped: bool| {
        extended_play(&serde_json::json!({
            "ts": "2020-01-01T00:10:00Z", "ms_played": ms,
            "master_metadata_track_name": "T", "master_metadata_album_artist_name": "A",
            "master_metadata_album_album_name": "B", "spotify_track_uri": "spotify:track:X",
            "reason_end": reason, "skipped": skipped
        }))
        .unwrap()
    };
    let p = play(200_000, "trackdone", false);
    assert_eq!(p.outcome, Outcome::Complete);
    assert_eq!(p.item.id.as_deref(), Some("X"));
    assert_eq!(p.start_ms, parse_time("2020-01-01T00:10:00Z").unwrap() - 200_000);
    assert_eq!(play(10_000, "fwdbtn", false).outcome, Outcome::Skip);
    assert_eq!(play(90_000, "fwdbtn", true).outcome, Outcome::Skip);
    assert_eq!(play(90_000, "endplay", false).outcome, Outcome::Complete);
    assert_eq!(play(5_000, "trackdone", false).outcome, Outcome::Complete);
    // Podcast episodes have no track name.
    assert!(extended_play(&serde_json::json!({"ts": "2020-01-01T00:00:00Z", "episode_name": "E"})).is_none());
}

#[test]
fn youtube_playlist_layouts() {
    let old = "Playlist Id,Channel Id,Time Created,Time Updated,Title,Description,Visibility\n\
               PLabcdefghijklmnop,UCxxxxxxxxxxxxxxxxxxxxxx,2020-01-01,2020-01-02,Вечер,,Private\n\
               \n\
               Video Id,Time Added\n\
               yt-gruppa-1,2020-01-01 10:00:00 UTC\n\
               yt-michi-1 ,2020-01-01 10:00:00 UTC\n";
    let p = youtube_playlist("x/playlists/whatever.csv", old).unwrap();
    assert_eq!(p.name, "Вечер");
    assert_eq!(p.remote.as_deref(), Some("PLabcdefghijklmnop"));
    assert_eq!(p.items.len(), 2);
    let new = "Video ID,Playlist Video Creation Timestamp\nyt-gruppa-2,2023-01-01T00:00:00+00:00\n";
    let p = youtube_playlist("x/playlists/Liked music-videos.csv", new).unwrap();
    assert_eq!(p.name, "Liked music");
    assert_eq!(p.remote, None);
    assert_eq!(p.items[0].id.as_deref(), Some("yt-gruppa-2"));
    let index = "Playlist ID,Add new videos to top,Playlist Title (Original)\nPLabcdefghijklmnop,False,Вечер\n";
    assert!(youtube_playlist("x/playlists/playlists.csv", index).unwrap().items.is_empty());
    // Case-insensitive suffix stripping and duplicate video id removal.
    let dup = "Video ID,Playlist Video Creation Timestamp\n\
               yt-gruppa-2,2023-01-01T00:00:00+00:00\n\
               yt-gruppa-2,2023-01-02T00:00:00+00:00\n\
               yt-gruppa-3,2023-01-03T00:00:00+00:00\n";
    let p = youtube_playlist("x/playlists/Japan Songs-Videos.CSV", dup).unwrap();
    assert_eq!(p.name, "Japan Songs");
    assert_eq!(p.items.len(), 2);
}

#[test]
fn takeout_zip_skips_videos_and_parses_real_layout() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("takeout-20261017T090750Z-1-001.zip");
    {
        let f = std::fs::File::create(&zip_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        // Non-metadata video entry must be skipped strictly by name.
        z.start_file("Takeout/YouTube and YouTube Music/videos/stream_recording.mp4", opts).unwrap();
        z.write_all(b"not-a-valid-text-file\x00\xff\xfe").unwrap();

        // Search history HTML must be ignored.
        z.start_file("Takeout/YouTube and YouTube Music/history/search-history.html", opts).unwrap();
        z.write_all(
            page(&[cell(
                "YouTube",
                "Searched for <a href=\"https://www.youtube.com/results?search_query=ost\">ost</a><br>Oct 17, 2026, 11:00:00\u{202f}AM IDT<br>",
            )])
            .as_bytes(),
        )
        .unwrap();

        // Watch history HTML with mixed YouTube Music, plain YouTube, VEVO, Russian/English/Ukrainian dates.
        let html = page(&[
            cell(
                "YouTube Music",
                "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=U-lG0HpkcYk\">Made in Abyss</a><br>\
                 <a href=\"https://www.youtube.com/channel/UCxxxxxxxxxxxxxxxxxxxxxx\">Kevin Penkin - Topic</a><br>\
                 Oct 17, 2026, 11:34:41\u{202f}AM IDT<br>",
            ),
            cell(
                "YouTube Music",
                "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=Lsv4wg9YU8Y\">SawanoHiroyuki[nZk]:Rei『INERTIA』 Music Video</a><br>\
                 <a href=\"https://www.youtube.com/channel/UCyyyyyyyyyyyyyyyyyyyyyy\">SawanoHiroyuki</a><br>\
                 17 окт. 2026 г., 11:30:00 MSK<br>",
            ),
            cell(
                "YouTube Music",
                "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=0I647GU3Jsc\">Imagine Dragons - Natural</a><br>\
                 <a href=\"https://www.youtube.com/channel/UCzzzzzzzzzzzzzzzzzzzzzz\">ImagineDragonsVEVO</a><br>\
                 17 жов. 2026 р., 11:25:00 EEST<br>",
            ),
            cell(
                "YouTube Music",
                "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=Tvusi5PSzo0\">TVアニメ第2期オープニング映像｜ヨルシカ</a><br>\
                 <a href=\"https://www.youtube.com/channel/UCwwwwwwwwwwwwwwwwwwwwww\">tv asahi animation</a><br>\
                 Oct 17, 2026, 11:20:00\u{202f}AM IDT<br>",
            ),
            cell(
                "YouTube Music",
                "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=podCastVid1\">Худший аниме подкаст #1</a><br>\
                 <a href=\"https://www.youtube.com/channel/UCpppppppppppppppppppppp\">Talker</a><br>\
                 Oct 17, 2026, 11:15:00\u{202f}AM IDT<br>",
            ),
            cell(
                "YouTube",
                "Watched\u{a0}<a href=\"https://www.youtube.com/watch?v=plainVlog01\">Как настроить VR</a><br>\
                 <a href=\"https://www.youtube.com/channel/UCvvvvvvvvvvvvvvvvvvvvvv\">Tech</a><br>\
                 Oct 17, 2026, 11:10:00\u{202f}AM IDT<br>",
            ),
        ]);
        z.start_file("Takeout/YouTube and YouTube Music/history/watch-history.html", opts).unwrap();
        z.write_all(html.as_bytes()).unwrap();

        // 17-column real Takeout playlists.csv header + trailing blank lines.
        let playlists_csv = "Playlist ID,Add new videos to top,Playlist Description (Original),\
            Playlist Image 1 Create Timestamp,Playlist Image 1 URL,Playlist Image 1 Height,Playlist Image 1 Width,\
            Playlist Image 2 Create Timestamp,Playlist Image 2 URL,Playlist Image 2 Height,Playlist Image 2 Width,\
            Playlist Title (Original),Playlist Title (Original) Language,Playlist Create Timestamp,\
            Playlist Update Timestamp,Playlist Video Order,Playlist Visibility\n\
            PLom84iB981xC918I3JFNWZIE1qku1EEj6,False,OST,,,,,,,,,Made in Abyss OST 1,,2025,2025,Manual,Unlisted\n\
            VLPLom84iB981xAOYY3Wpp0JDepKSL68OVAj,False,,,,,,,,,,Hollow Knight OST,,2025,2025,Manual,Public\n\
            PLom84iB981xDsi82JSLMLi4SrXyGElNIr,False,,,,,,,,,,Watch later,,2025,2025,Manual,Private\n\n\n";
        z.start_file("Takeout/YouTube and YouTube Music/playlists/playlists.csv", opts).unwrap();
        z.write_all(playlists_csv.as_bytes()).unwrap();

        z.start_file("Takeout/YouTube and YouTube Music/playlists/Made in Abyss OST 1-videos.csv", opts).unwrap();
        z.write_all(b"Video ID,Playlist Video Creation Timestamp\nU-lG0HpkcYk,2025-05-11T00:34:07+00:00\n").unwrap();

        z.start_file("Takeout/YouTube and YouTube Music/playlists/Hollow Knight OST-videos.csv", opts).unwrap();
        z.write_all(b"Video ID,Playlist Video Creation Timestamp\n243Uguc-6mQ,2025-08-31T01:19:47+00:00\nNSlkW1fFkyo,2025-08-31T01:19:47+00:00\n").unwrap();

        z.start_file("Takeout/YouTube and YouTube Music/playlists/Watch later-videos.csv", opts).unwrap();
        z.write_all(b"Video ID,Playlist Video Creation Timestamp\nplainVlog01,2026-04-03T03:58:22+00:00\n").unwrap();

        // Leading space before hyphen-prefixed video ID (real Takeout quirk).
        z.start_file("Takeout/YouTube and YouTube Music/music (library and uploads)/music library songs.csv", opts).unwrap();
        z.write_all("Video ID,Song Title,Album Title,Artist Name 1,Artist Name 2\n -Jn0EGU5S-g,Kekka Orai,Kekka Orai EP,Kocchi no Kento,GRP\n".as_bytes()).unwrap();

        z.finish().unwrap();
    }

    let data = read_export(&zip_path, true, Locale::Ru).unwrap();
    assert!(data.problems.is_empty(), "{:?}", data.problems);
    assert!(data.files.iter().all(|f| !f.ends_with(".mp4") && !f.contains("search-history")));
    assert_eq!(data.saved.len(), 1);
    assert_eq!(data.saved[0].id.as_deref(), Some("-Jn0EGU5S-g"));
    assert_eq!(data.plays.len(), 6);
    assert_eq!(data.plain_watched, HashSet::from(["plainVlog01".to_owned()]));

    // Music separation on the real-style plays.
    let (known, artists) = (HashSet::new(), HashSet::new());
    let music_ids: Vec<&str> = data
        .plays
        .iter()
        .filter(|p| is_music_play(p, &known, &artists))
        .filter_map(|p| p.item.id.as_deref())
        .collect();
    assert_eq!(music_ids, ["U-lG0HpkcYk", "Lsv4wg9YU8Y", "0I647GU3Jsc", "Tvusi5PSzo0"]);

    // Playlists resolved against playlists.csv (VL prefix normalized, Watch later dropped).
    let pl: Vec<(&str, Option<&str>, usize)> = data
        .playlists
        .iter()
        .map(|p| (p.name.as_str(), p.remote.as_deref(), p.items.len()))
        .collect();
    assert_eq!(
        pl,
        [
            ("Hollow Knight OST", Some("PLom84iB981xAOYY3Wpp0JDepKSL68OVAj"), 2),
            ("Made in Abyss OST 1", Some("PLom84iB981xC918I3JFNWZIE1qku1EEj6"), 1),
        ]
    );
    // Title filled from watch-history for Made in Abyss OST 1.
    assert_eq!(data.playlists[1].items[0].title, "Made in Abyss");
    assert_eq!(data.playlists[1].items[0].artist, "Kevin Penkin");
}

#[test]
fn ytm_music_separation_keeps_real_songs_and_vetoes_streams() {
    let known = HashSet::new();
    let artists = HashSet::from([artist_key("nowkie")]);
    let is = |p: &Play| is_music_play(p, &known, &artists);
    assert!(is(&entry("a0000000001", 0, true, false, "Комсомольск - Мозги & деньги //speed up//", "Gg2")));
    assert!(is(&entry("a0000000002", 0, true, false, "There is a reason 【RUS Cover】", "higanbanban")));
    assert!(is(&entry("a0000000003", 0, true, false, "5opka, OTURRO - OTSO CITY (ПРЕМЬЕРА КЛИПА)", "Пятёрка")));
    assert!(is(&entry("a0000000004", 0, true, false, "Волчица и пряности опенинг (на русском)", "Uploader")));
    assert!(is(&entry("a0000000005", 0, true, false, "SugaRiddle(Audio)", "Official")));
    assert!(is(&entry("a0000000006", 0, true, false, "Ado - うっせぇわ / THE FIRST TAKE", "THE FIRST TAKE")));
    assert!(is(&entry("a0000000007", 0, true, false, "TVアニメ Dr.STONE 第2クールOP ノンクレジット映像", "TOHO")));
    // Non-music trailers, podcasts, and plain-YT streams by a known artist are vetoed.
    assert!(!is(&entry("b0000000001", 0, true, false, "OMORI Trailer", "OMOCAT")));
    assert!(!is(&entry("b0000000002", 0, true, false, "Худший аниме подкаст #1", "Джо Шизо")));
    assert!(!is(&entry("b0000000003", 0, false, false, "Я спрятался НА СТРИМАХ у СТРИМЕРОВ", "nowkie")));
    // VEVO channel is music even without keywords in the title.
    let mut vevo = entry("v0000000001", 0, true, false, "Imagine Dragons - Natural", "ImagineDragons");
    vevo.watched.as_mut().unwrap().vevo = true;
    assert!(is(&vevo));
}

#[test]
fn spotify_extended_account_zips_and_standalone_json() {
    use std::io::Write;

    // 1. Copy-numbered Spotify files are recognised.
    assert_eq!(kind_of("MyData/YourLibrary (1).json"), Some(Kind::Library));
    assert_eq!(kind_of("MyData/Playlist1 (1).json"), Some(Kind::SpotifyPlaylists));
    assert_eq!(kind_of("MyData/StreamingHistory_audiobook_0.json"), None);
    assert_eq!(kind_of("Streaming_History_Audio_2023_0 (1).json"), Some(Kind::Extended));

    // 2. Extended history edge cases: null `skipped` with `fwdbtn`, podcasts, audiobooks.
    let legacy_skip = extended_play(&serde_json::json!({
        "ts": "2020-01-01T00:10:00Z", "ms_played": 45_000,
        "master_metadata_track_name": "Song", "master_metadata_album_artist_name": "Band",
        "spotify_track_uri": "spotify:track:abc123",
        "reason_end": "fwdbtn", "skipped": null
    }))
    .unwrap();
    assert_eq!(legacy_skip.outcome, Outcome::Skip);
    assert_eq!(legacy_skip.item.id.as_deref(), Some("abc123"));

    // Podcast / audiobook entries skipped even if track fields appear.
    assert!(extended_play(&serde_json::json!({
        "ts": "2020-01-01T00:10:00Z", "ms_played": 120_000,
        "master_metadata_track_name": "Ep 1", "episode_name": "Ep 1",
        "spotify_episode_uri": "spotify:episode:ep1"
    }))
    .is_none());
    assert!(extended_play(&serde_json::json!({
        "ts": "2020-01-01T00:10:00Z", "ms_played": 120_000,
        "master_metadata_track_name": "Ch 1", "audiobook_title": "Book"
    }))
    .is_none());

    // 3. Duplicate Spotify zips (`my_spotify_data.zip` + `my_spotify_data (1).zip`)
    // deduplicate plays, likes, and playlists, and drop podcast-only playlists.
    let dir = tempfile::tempdir().unwrap();
    let ext_json = serde_json::json!([
        {
            "ts": "2023-05-01T10:00:00Z", "ms_played": 200_000,
            "master_metadata_track_name": "Track A", "master_metadata_album_artist_name": "Artist A",
            "master_metadata_album_album_name": "Album A", "spotify_track_uri": "spotify:track:spA",
            "reason_end": "trackdone", "skipped": false
        },
        {
            "ts": "2023-05-01T10:05:00Z", "ms_played": 60_000,
            "episode_name": "Podcast Ep", "spotify_episode_uri": "spotify:episode:epX"
        }
    ])
    .to_string();
    let lib_json = serde_json::json!({
        "tracks": [
            {"artist": "Artist A", "album": "Album A", "track": "Track A", "uri": "spotify:track:spA"},
            {"artist": "Local", "album": "Disk", "track": "Demo", "uri": "spotify:local:Local:Disk:Demo:180"}
        ]
    })
    .to_string();
    let pl_json = serde_json::json!({
        "playlists": [
            {
                "name": "Roadtrip",
                "items": [
                    {"track": {"trackName": "Track A", "artistName": "Artist A", "albumName": "Album A", "trackUri": "spotify:track:spA"}},
                    {"episode": {"episodeName": "Skip Me"}}
                ]
            },
            {
                "name": "Podcasts Only",
                "items": [{"episode": {"episodeName": "Only Ep"}}]
            }
        ]
    })
    .to_string();
    let old_json = serde_json::json!([
        {"endTime": "2023-05-01 10:00", "artistName": "Artist A", "trackName": "Track A", "msPlayed": 200_000}
    ])
    .to_string();

    for zname in ["my_spotify_data.zip", "my_spotify_data (1).zip"] {
        let f = std::fs::File::create(dir.path().join(zname)).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("Spotify Extended Streaming History/Streaming_History_Audio_2023_0.json", opts).unwrap();
        z.write_all(ext_json.as_bytes()).unwrap();
        z.start_file("MyData/StreamingHistory_music_0.json", opts).unwrap();
        z.write_all(old_json.as_bytes()).unwrap();
        z.start_file("MyData/YourLibrary.json", opts).unwrap();
        z.write_all(lib_json.as_bytes()).unwrap();
        z.start_file("MyData/Playlist1.json", opts).unwrap();
        z.write_all(pl_json.as_bytes()).unwrap();
        z.finish().unwrap();
    }
    let data = read_export(dir.path(), true, Locale::En).unwrap();
    assert_eq!(data.plays.len(), 1, "extended supersedes old history and duplicate zips deduplicate");
    assert_eq!(data.plays[0].precision, PlayPrecision::Exact);
    assert_eq!(data.likes.len(), 2, "liked tracks deduplicated across duplicate zips");
    assert_eq!(data.playlists.len(), 1, "podcast-only playlist dropped and duplicate zip merged");
    assert_eq!(data.playlists[0].name, "Roadtrip");
    assert_eq!(data.playlists[0].items.len(), 1);

    // 4. Standalone `.json` file import works directly.
    let standalone = dir.path().join("StreamingHistory_music_0.json");
    std::fs::write(&standalone, &old_json).unwrap();
    let single = read_export(&standalone, true, Locale::En).unwrap();
    assert_eq!(single.plays.len(), 1);
    assert_eq!(single.plays[0].item.title, "Track A");
    assert_eq!(single.plays[0].outcome, Outcome::Complete);
    assert_eq!(single.plays[0].precision, PlayPrecision::Minute);
}

#[test]
fn zone_offset_rejects_non_ascii_without_panicking() {
    assert_eq!(zone_offset("GMT+0530"), Some(330));
    assert_eq!(zone_offset("UTC-04:00"), Some(-240));
    assert_eq!(zone_offset("NOVT"), Some(420));
    assert_eq!(zone_offset("GMT+москва"), None);
    assert_eq!(zone_offset("UTC-😀"), None);
    assert_eq!(zone_offset("GMT+99:00"), None);
    assert_eq!(parse_activity_time("15 окт. 2026 г., 16:55:46 GMT+москва"), None);
}

#[test]
fn walk_skips_broken_zip_and_dot_dirs_without_aborting_export() {
    let dir = tempfile::tempdir().unwrap();
    // A broken zip next to a valid JSON should record a problem, not fail the whole import.
    std::fs::write(dir.path().join("broken.zip"), b"not a zip archive").unwrap();
    // Dot-folder containing matching filenames must be skipped.
    let hidden = dir.path().join(".git");
    std::fs::create_dir_all(&hidden).unwrap();
    std::fs::write(
        hidden.join("StreamingHistory_music_0.json"),
        r#"[{"endTime":"2023-05-01 10:00","artistName":"Hidden","trackName":"Nope","msPlayed":200000}]"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("StreamingHistory_music_0.json"),
        r#"[{"endTime":"2023-05-01 10:00","artistName":"Visible","trackName":"Song","msPlayed":200000}]"#,
    )
    .unwrap();

    let data = read_export(dir.path(), true, Locale::En).unwrap();
    assert_eq!(data.plays.len(), 1);
    assert_eq!(data.plays[0].item.artist, "Visible");
    assert!(!data.problems.is_empty(), "broken zip should be reported as a non-fatal problem");
}

#[test]
fn parses_m3u8_playlists_with_extinf_and_service_urls() {
    let dir = tempfile::tempdir().unwrap();
    let m3u = dir.path().join("Night Drive.m3u8");
    std::fs::write(
        &m3u,
        "\u{feff}#EXTM3U\n\
         #PLAYLIST:Late Night Drive\n\
         #EXTINF:210,Kavinsky - Nightcall\n\
         https://open.spotify.com/track/0U0ldCRmgCqhVvD6ksG63j?si=abc\n\
         #EXTINF:195,Кино — Группа крови\n\
         https://youtu.be/dQw4w9WgXcQ\n\
         #EXTINF:180,Daft Punk - Voyager\n\
         C:\\Music\\Daft Punk - Voyager.flac\n",
    )
    .unwrap();

    let data = read_export(&m3u, true, Locale::Ru).unwrap();
    assert_eq!(data.playlists.len(), 1);
    let p = &data.playlists[0];
    assert_eq!(p.name, "Late Night Drive");
    assert!(p.explicit_music);
    assert_eq!(p.items.len(), 3);
    assert_eq!(p.items[0].service, Service::Spotify);
    assert_eq!(p.items[0].id.as_deref(), Some("0U0ldCRmgCqhVvD6ksG63j"));
    assert_eq!(p.items[0].artist, "Kavinsky");
    assert_eq!(p.items[0].title, "Nightcall");
    assert_eq!(p.items[1].service, Service::Youtube);
    assert_eq!(p.items[1].id.as_deref(), Some("dQw4w9WgXcQ"));
    assert_eq!(p.items[1].artist, "Кино");
    assert_eq!(p.items[1].title, "Группа крови");
    assert_eq!(p.items[2].id, None);
    assert_eq!(p.items[2].artist, "Daft Punk");
    assert_eq!(p.items[2].title, "Voyager");
}

#[test]
fn reads_spotify_saved_albums_and_followed_artists_from_export() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("YourLibrary.json"),
        r#"{
            "tracks": [{"artist": "Daft Punk", "album": "Discovery", "track": "One More Time", "uri": "spotify:track:0DiWol3AO6WpXZgp0goxAV"}],
            "albums": [{"artist": "Daft Punk", "album": "Discovery", "uri": "spotify:album:2noRn2Aes5aoNVsU6iWThc"}],
            "artists": [{"name": "Daft Punk", "uri": "spotify:artist:4tZwfgrHOc3mvqYlEYSvVi"}]
        }"#,
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Follow.json"),
        r#"{"userIsFollowing": ["Daft Punk", "Justice"]}"#,
    )
    .unwrap();

    let data = read_export(dir.path(), true, Locale::En).unwrap();
    assert_eq!(data.likes.len(), 1);
    assert_eq!(data.albums.len(), 1);
    assert_eq!(data.albums[0].title, "Discovery");
    assert_eq!(data.artists.len(), 2);
}

#[test]
fn takeout_json_zip_en_and_ru_strict_music_filter_skips_ads_shorts_and_deleted() {
    use std::io::Write;

    assert_eq!(
        kind_of("Takeout/YouTube и YouTube Music/история/история-просмотров.json"),
        Some(Kind::YoutubeJson)
    );
    assert_eq!(
        kind_of("Takeout/YouTube и YouTube Music/история/история поиска.json"),
        None
    );

    let dir = tempfile::tempdir().unwrap();
    let zip_path = dir.path().join("takeout-yt-music.zip");
    {
        let f = std::fs::File::create(&zip_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);

        let ru_json = serde_json::json!([
            {
                "header": "YouTube Music",
                "title": "Просмотрено видео «Группа крови»",
                "titleUrl": "https://music.youtube.com/watch?v=ytGruppaK01",
                "subtitles": [{"name": "Кино — Тема", "url": "https://www.youtube.com/channel/UC1"}],
                "time": "2025-11-04T19:42:15.123Z"
            },
            {
                "header": "YouTube",
                "title": "Вы посмотрели видео Спокойная ночь",
                "titleUrl": "https://www.youtube.com/watch?v=ytSpokoyn01",
                "subtitles": [{"name": "Кино - тема", "url": "https://www.youtube.com/channel/UC1"}],
                "time": "2025-11-04T19:46:15.000Z"
            },
            {
                "header": "YouTube",
                "title": "Просмотрено видео «Обзор смартфона 2025»",
                "titleUrl": "https://www.youtube.com/watch?v=techVlog001",
                "subtitles": [{"name": "Tech Channel"}],
                "time": "2025-11-04T19:50:00.000Z"
            },
            {
                "header": "YouTube",
                "title": "Вы посмотрели видео Короткий клип",
                "titleUrl": "https://www.youtube.com/shorts/shortClip01",
                "subtitles": [{"name": "Кино - Topic"}],
                "time": "2025-11-04T19:51:00.000Z"
            },
            {
                "header": "YouTube Music",
                "title": "Просмотрено видео «Реклама»",
                "titleUrl": "https://www.youtube.com/watch?v=adEntry0001",
                "details": [{"name": "Google Реклама"}],
                "time": "2025-11-04T19:52:00.000Z"
            },
            {
                "header": "YouTube Music",
                "title": "Watched a video that has been removed",
                "time": "2025-11-04T19:53:00.000Z"
            }
        ]);
        z.start_file("Takeout/YouTube и YouTube Music/история/история-просмотров.json", opts)
            .unwrap();
        z.write_all(ru_json.to_string().as_bytes()).unwrap();

        let en_json = serde_json::json!([
            {
                "header": "YouTube Music",
                "title": "Watched Bohemian Rhapsody",
                "titleUrl": "https://music.youtube.com/watch?v=fJ9rUzIMcZQ",
                "subtitles": [{"name": "Queen Official"}],
                "time": "2025-11-04T20:00:00.500Z"
            },
            {
                "header": "YouTube",
                "title": "Watched Ad Promo",
                "titleUrl": "https://www.youtube.com/watch?v=adEntry0002",
                "details": [{"name": "From Google Ads"}],
                "time": "2025-11-04T20:01:00.000Z"
            }
        ]);
        z.start_file("Takeout/YouTube and YouTube Music/history/watch-history.json", opts)
            .unwrap();
        z.write_all(en_json.to_string().as_bytes()).unwrap();

        // Search history JSON inside the Takeout zip must be ignored completely.
        z.start_file("Takeout/YouTube and YouTube Music/history/search-history.json", opts)
            .unwrap();
        z.write_all(b"[{\"header\":\"YouTube\",\"title\":\"Searched for kino\"}]")
            .unwrap();

        z.finish().unwrap();
    }

    let data = read_export(&zip_path, true, Locale::Ru).unwrap();
    assert!(data.problems.is_empty(), "{:?}", data.problems);
    assert_eq!(data.files.len(), 2);
    assert_eq!(data.takeout_stats.filtered_ads, 2);
    assert_eq!(data.takeout_stats.filtered_shorts, 1);
    assert_eq!(data.takeout_stats.filtered_removed(), 1);
    assert_eq!(data.plain_watched, HashSet::from(["techVlog001".to_owned()]));

    let (known, artists) = (HashSet::new(), HashSet::new());
    let kept: Vec<(&str, &str, &str)> = data
        .plays
        .iter()
        .filter(|p| is_music_play(p, &known, &artists))
        .map(|p| (p.item.id.as_deref().unwrap_or(""), p.item.title.as_str(), p.item.artist.as_str()))
        .collect();
    assert_eq!(
        kept,
        [
            ("fJ9rUzIMcZQ", "Bohemian Rhapsody", "Queen Official"),
            ("ytGruppaK01", "Группа крови", "Кино"),
            ("ytSpokoyn01", "Спокойная ночь", "Кино"),
        ]
    );
}

#[test]
fn html_history_filters_google_ads_and_shorts() {
    let ad_cell = "<div class=\"outer-cell mdl-cell mdl-cell--12-col mdl-shadow--2dp\"><div class=\"mdl-grid\">\
        <div class=\"header-cell mdl-cell mdl-cell--12-col\"><p class=\"mdl-typography--title\">YouTube Music<br></p></div>\
        <div class=\"content-cell mdl-cell mdl-cell--6-col mdl-typography--body-1\">\
        Watched\u{a0}<a href=\"https://www.youtube.com/watch?v=adHtmlVid01\">Sponsored Ad</a><br>\
        Oct 15, 2026, 4:50:00\u{202f}PM IDT<br></div>\
        <div class=\"content-cell mdl-cell mdl-cell--12-col mdl-typography--caption\"><b>Details:</b><br>&emsp;From Google Ads<br></div>\
        </div></div>".to_owned();
    let shorts_cell = cell(
        "YouTube",
        "Watched\u{a0}<a href=\"https://www.youtube.com/shorts/shortHtml01\">Funny Short</a><br>\
         <a href=\"https://www.youtube.com/channel/UC1\">Daft Punk - Topic</a><br>\
         Oct 15, 2026, 4:52:00\u{202f}PM IDT<br>",
    );
    let music_cell = cell(
        "YouTube Music",
        "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=realSong001\">One More Time</a><br>\
         <a href=\"https://www.youtube.com/channel/UC1\">Daft Punk - Topic</a><br>\
         Oct 15, 2026, 4:55:00\u{202f}PM IDT<br>",
    );
    let html = page(&[ad_cell, shorts_cell, music_cell]);
    let mut out = ExportData::default();
    assert!(html_history(&html, &mut out));
    assert_eq!(out.takeout_stats.filtered_ads, 1);
    assert_eq!(out.takeout_stats.filtered_shorts, 1);
    assert_eq!(out.plays.len(), 1);
    assert_eq!(out.plays[0].item.id.as_deref(), Some("realSong001"));
    assert_eq!(out.plays[0].item.artist, "Daft Punk");
}

#[test]
fn combined_html_and_json_export_canonicalizes_before_gap_inference() {
    let dir = tempfile::tempdir().unwrap();
    let html = page(&[
        cell(
            "YouTube Music",
            "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=songCombo01\">One More Time</a><br>\
             <a href=\"https://www.youtube.com/channel/UC1\">Daft Punk - Topic</a><br>\
             Oct 15, 2026, 4:55:46\u{202f}PM UTC<br>",
        ),
        cell(
            "YouTube Music",
            "Watched\u{a0}<a href=\"https://music.youtube.com/watch?v=songCombo02\">Aerodynamic</a><br>\
             <a href=\"https://www.youtube.com/channel/UC1\">Daft Punk - Topic</a><br>\
             Oct 15, 2026, 4:59:46\u{202f}PM UTC<br>",
        ),
    ]);
    let json = serde_json::json!([
        {
            "header": "YouTube Music",
            "title": "Watched One More Time",
            "titleUrl": "https://music.youtube.com/watch?v=songCombo01",
            "subtitles": [{"name": "Daft Punk - Topic"}],
            "time": "2026-10-15T16:55:46.789Z"
        },
        {
            "header": "YouTube Music",
            "title": "Watched Aerodynamic",
            "titleUrl": "https://music.youtube.com/watch?v=songCombo02",
            "subtitles": [{"name": "Daft Punk - Topic"}],
            "time": "2026-10-15T16:59:46.234Z"
        }
    ]);
    std::fs::write(dir.path().join("watch-history.html"), html).unwrap();
    std::fs::write(dir.path().join("watch-history.json"), json.to_string()).unwrap();

    let mut data = read_export(dir.path(), true, Locale::En).unwrap();
    assert_eq!(data.plays.len(), 2, "HTML second-precision duplicates must collapse into JSON plays");
    assert_eq!(data.plays[0].start_ms, parse_time("2026-10-15T16:55:46.789Z").unwrap());
    assert_eq!(data.plays[1].start_ms, parse_time("2026-10-15T16:59:46.234Z").unwrap());
    assert_eq!(data.plays[0].precision, PlayPrecision::Exact);

    infer_outcomes(&mut data.plays, |_| None);
    assert_eq!(data.plays[0].outcome, Outcome::Complete, "no artificial 789 ms skip");
    assert_eq!(data.plays[0].ms_played, Some(239_445));
    assert_eq!(data.plays[1].outcome, Outcome::Unknown);
}

#[test]
fn regular_youtube_ll_likes_stay_separate_from_lm_liked_music() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("playlists.csv"),
        "Playlist ID,Add new videos to top,Playlist Title (Original),Playlist Visibility\n\
         LL,False,Liked videos,Private\n\
         LM,False,Liked music,Private\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Liked videos-videos.csv"),
        "Video ID,Playlist Video Creation Timestamp\ntechLike001,2026-01-01T00:00:00+00:00\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Liked music-videos.csv"),
        "Video ID,Playlist Video Creation Timestamp\nmusicLike01,2026-01-01T00:00:00+00:00\n",
    )
    .unwrap();

    let data = read_export(dir.path(), true, Locale::En).unwrap();
    let like_ids: Vec<&str> = data.likes.iter().filter_map(|i| i.id.as_deref()).collect();
    let cand_ids: Vec<&str> = data
        .liked_video_candidates
        .iter()
        .filter_map(|i| i.id.as_deref())
        .collect();
    assert_eq!(like_ids, ["musicLike01"]);
    assert_eq!(cand_ids, ["techLike001"]);
    assert!(data.playlists.is_empty());
}

#[test]
fn zip_budget_charges_rejected_probes_errors_and_shares_across_archives() {
    use std::io::Write;

    // 1. Partial reads that end in an error and oversized reads still charge budget.
    struct FailAfter {
        data: Vec<u8>,
        pos: usize,
    }
    impl Read for FailAfter {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.pos < self.data.len() {
                let n = (self.data.len() - self.pos).min(buf.len());
                buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
                self.pos += n;
                Ok(n)
            } else {
                Err(std::io::Error::other("corrupt deflate"))
            }
        }
    }
    let mut b = ImportBudget::new(200, 350);
    let mut partial = FailAfter { data: vec![b'x'; 120], pos: 0 };
    let mut sink = Vec::new();
    let err = BudgetedReader::new(&mut partial, &mut b).read_to_end(&mut sink);
    assert!(err.is_err());
    assert_eq!(b.total_read, 120, "bytes read before error must be charged");

    let oversized_data = vec![b'y'; 250];
    let mut cursor = std::io::Cursor::new(&oversized_data);
    let mut sink2 = Vec::new();
    let mut br = BudgetedReader::new(&mut cursor, &mut b);
    let err2 = br.read_to_end(&mut sink2);
    assert!(err2.is_err());
    assert!(br.entry_exceeded);
    drop(br);
    assert_eq!(b.total_read, 321, "oversized entry read (201 bytes) must be charged");

    // 2. Folder with two archives sharing one budget: archive 1 has rejected HTML
    // header probes that consume most of the shared budget so archive 2 hits the cap.
    let dir = tempfile::tempdir().unwrap();
    let write_zip = |name: &str, entries: &[(&str, Vec<u8>)]| {
        let f = std::fs::File::create(dir.path().join(name)).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (en, bytes) in entries {
            z.start_file(*en, opts).unwrap();
            z.write_all(bytes).unwrap();
        }
        z.finish().unwrap();
    };

    let junk_html = format!("<html><body>{}</body></html>", "a".repeat(900));
    let valid_json = serde_json::json!([
        {
            "header": "YouTube Music",
            "title": "Watched One More Time",
            "titleUrl": "https://music.youtube.com/watch?v=budgetSong1",
            "subtitles": [{"name": "Daft Punk - Topic"}],
            "time": "2026-10-15T16:55:46.789Z"
        }
    ])
    .to_string()
    .into_bytes();

    write_zip(
        "part1.zip",
        &[
            ("junk1.html", junk_html.as_bytes().to_vec()),
            ("junk2.html", junk_html.as_bytes().to_vec()),
        ],
    );
    write_zip(
        "part2.zip",
        &[("Takeout/YouTube and YouTube Music/history/watch-history.json", valid_json.clone())],
    );

    // Budget allows 2000 total bytes: two ~925-byte rejected HTML probes consume ~1850 bytes,
    // leaving ~150 bytes (not enough for ~220-byte JSON in part2.zip).
    let mut shared_budget = ImportBudget::new(2_000, 2_000);
    let data = read_export_with_budget(dir.path(), true, Locale::En, &mut shared_budget).unwrap();
    assert!(shared_budget.total_read > 2_000);
    assert!(shared_budget.exceeded_total);
    assert!(data.plays.is_empty(), "oversized/budget-exhausted second archive must be blocked");
    assert!(!data.problems.is_empty());

    // With sufficient total budget, streaming JSON from part2.zip succeeds.
    let mut roomy_budget = ImportBudget::new(4_096, 8_192);
    let ok = read_export_with_budget(dir.path(), true, Locale::En, &mut roomy_budget).unwrap();
    assert_eq!(ok.plays.len(), 1);
    assert_eq!(ok.plays[0].item.id.as_deref(), Some("budgetSong1"));
    assert!(roomy_budget.total_read >= (junk_html.len() * 2 + valid_json.len()) as u64);
}
