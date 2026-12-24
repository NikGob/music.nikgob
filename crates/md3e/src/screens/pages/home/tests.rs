use super::*;
use egui::{Context, RawInput};
use nikgob_view::{ReleaseId, TrackId, TrackRow, World, WorldCard, WorldGo, WorldIcon, WorldKind, WorldStart};

fn context() -> Context {
    let ctx = Context::default();
    let mut fonts = egui::FontDefinitions::default();
    crate::typography::install_fonts(&mut fonts);
    ctx.set_fonts(fonts);
    crate::icons::install(&ctx);
    ctx
}

/// «Музыки пока нет» as the empty Главная draws it.
fn empty_line() -> &'static str {
    nikgob_core::i18n::pages_in(nikgob_core::i18n::Locale::Ru).empty_line
}

fn song(title: &str) -> TrackRow {
    TrackRow {
        id: TrackId::new(),
        title: title.into(),
        artist: "Kevin Penkin".into(),
        album: Some("Made in Abyss OST".into()),
        release_id: None,
        artists: Default::default(),
        disc_no: 1,
        track_no: 1,
        duration: None,
        quality: None,
        source: None,
        has_local: true, recording_local: false,
        liked: false,
        cover: None,
        clip: false,
        in_library: true,
        temporary: false,
    }
}

fn world(key: &str) -> World {
    let tracks: Vec<TrackId> = (0..3).map(|_| TrackId::new()).collect();
    World {
        key: key.into(),
        title: key.to_uppercase(),
        release: Some(ReleaseId::new()),
        kind: WorldKind::Soundtrack,
        cover: None,
        cover_hd: None,
        kicker: "Слушал вчера".into(),
        facts: "Саундтрек · Kevin Penkin · 4 альбома · 134 трека".into(),
        heard: 36,
        total: 134,
        start: WorldStart::Finish,
        playing: false,
        primary: tracks.clone(),
        primary_tip: "98 треков, 4 ч 35 мин: по порядку альбомов".into(),
        shuffled: tracks.clone(),
        albums: Vec::new(),
        cards: vec![WorldCard { icon: WorldIcon::Play, kicker: "Продолжить".into(), title: "OST 4, трек 20".into(), go: WorldGo::Play(tracks) }],
    }
}

/// A home with a shelf of songs (and `worlds` for the card).
fn state(worlds: Vec<World>, card: bool) -> ViewState {
    let mut state = ViewState::default();
    state.home.listen_again = (0..6).map(|i| song(&format!("Song {i}"))).collect();
    state.home.history = true;
    state.home.worlds = worlds;
    state.prefs.home_card = card;
    state
}

/// The page's picture after a few frames (the entrance played out).
fn picture(state: &ViewState, width: f32) -> (Vec<String>, bool) {
    let ctx = context();
    let mut pages = PageState::default();
    let mut shapes = Vec::new();
    for i in 0..40 {
        let mut out = Vec::new();
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 900.0))),
                time: Some(f64::from(i) * 0.1),
                ..Default::default()
            },
            |root| {
                egui::CentralPanel::default().show(root, |ui| {
                    let _ = show(ui, state, &mut pages, &mut out);
                });
            },
        );
        output.textures_delta.clear();
        shapes = output.shapes.iter().map(|s| format!("{:?}", s.shape)).collect();
    }
    (shapes, worlds::shown(&ctx))
}

#[test]
fn shortcuts_follow_the_width() {
    assert_eq!(shortcuts_shown(3), 6);
    assert_eq!(shortcuts_shown(4), 8);
}

#[test]
fn without_the_card_the_page_is_the_page_without_worlds() {
    for width in [1280.0, 1440.0] {
        let (base, base_card) = picture(&state(Vec::new(), true), width);
        let (off, off_card) = picture(&state(vec![world("mia"), world("omori")], false), width);
        assert!(!base_card && !off_card);
        assert_eq!(base, off, "the setting off must leave the saved base page at {width}");
        // And on, the card is there and the page under it moves down; with
        // the card out of the app, the setting on changes nothing.
        let (on, on_card) = picture(&state(vec![world("mia"), world("omori")], true), width);
        if nikgob_view::HOME_CARD {
            assert!(on_card);
            assert_ne!(base, on);
        } else {
            assert!(!on_card);
            assert_eq!(base, on, "the card is out of the app at {width}");
        }
    }
}

#[test]
fn one_world_is_the_card_without_its_row() {
    if !nikgob_view::HOME_CARD {
        return;
    }
    let (one, shown) = picture(&state(vec![world("mia")], true), 1440.0);
    assert!(shown);
    let (two, _) = picture(&state(vec![world("mia"), world("omori")], true), 1440.0);
    assert!(two.len() > one.len(), "two worlds draw their row of tiles");
}

#[test]
fn the_greeting_names_the_user_when_it_knows_the_name() {
    assert_eq!(greeting_line(19, ""), "Добрый вечер");
    assert_eq!(greeting_line(19, "   "), "Добрый вечер", "no name, no comma");
    assert_eq!(greeting_line(19, "  Ник  "), "Добрый вечер, Ник");
    assert_eq!(greeting_line(8, "Ник"), "Доброе утро, Ник");
    assert_eq!(greeting_line(13, "Ник"), "Добрый день, Ник");
    assert_eq!(greeting_line(2, "Ник"), "Доброй ночи, Ник");
    let long = "Николай Константинович Рерих-Младший Третий";
    let line = greeting_line(19, long);
    assert_eq!(line.chars().count(), "Добрый вечер, ".chars().count() + nikgob_view::USER_NAME_MAX);
}

/// The text of every galley the page paints.
fn texts(state: &ViewState, width: f32) -> String {
    picture(state, width).0.join("\n")
}

#[test]
fn the_name_is_asked_once_on_the_first_start() {
    let mut first = state(Vec::new(), false);
    first.prefs.name_prompt = true;
    assert!(texts(&first, 1200.0).contains("Как к тебе обращаться?"));
    // «Пропустить» or a name: asked no more.
    let mut skipped = first.clone();
    nikgob_view::PrefPatch::NamePrompt(false).apply(&mut skipped.prefs);
    assert!(!texts(&skipped, 1200.0).contains("Как к тебе обращаться?"));
    let mut named = first.clone();
    nikgob_view::PrefPatch::UserName("Ник".into()).apply(&mut named.prefs);
    let page = texts(&named, 1200.0);
    assert!(!page.contains("Как к тебе обращаться?"));
    assert!(page.contains(", Ник"), "the greeting names the user");
    // Not asked of a library from before (its prefs file had no question).
    assert!(!texts(&state(Vec::new(), false), 1200.0).contains("Как к тебе обращаться?"));
}

/// A mix of «Миксы для тебя» without covers.
fn lane(title: &str) -> LaneCard {
    LaneCard {
        key: nikgob_view::MixKey::Everything,
        title: title.to_owned(),
        mix_title: None,
        short_titles: Vec::new(),
        artists: vec!["Kevin Penkin".to_owned()],
        new_artists: Vec::new(),
        covers: Vec::new(),
        new_cover: None,
        tracks: Vec::new(),
        new_tracks: Vec::new(),
        blend_base: None,
        queue: None,
        why: None,
    }
}

#[test]
fn the_home_has_no_explanatory_lines() {
    let quiet = [
        "Разбираю звук",
        "Собраны из того",
        "в миксах только треки",
        "Новое скрыто",
        "Показать новое",
        "Имя будет",
        "Примерно каждый",
        "Без нового",
    ];
    let mut st = state(Vec::new(), false);
    st.home.lanes = vec![lane("Всё вперемешку")];
    st.home.history = false;
    st.analysis = nikgob_view::AnalysisProgress { files_done: 1, files_total: 10, streams_done: 0, streams_total: 0 };
    st.prefs.name_prompt = true;
    for local_only in [false, true] {
        st.prefs.mixes_downloaded_only = local_only;
        let page = texts(&st, 1280.0);
        assert!(page.contains("В ротации") && page.contains("Как к тебе обращаться?"), "titles stay ({local_only})");
        for q in quiet {
            assert!(!page.contains(q), "«{q}» on the home with «Только скачанное» {local_only}");
        }
    }
}

#[test]
fn downloaded_only_takes_the_new_music_away_without_a_word() {
    let h = HomeView::default();
    assert!(!sections(&h, false, true).contains(&Section::New), "no section left only to say why it is empty");
    assert!(!sections(&h, false, false).contains(&Section::New));
}

#[test]
fn an_empty_home_is_one_line_and_the_ways_in() {
    let mut st = ViewState::default();
    st.home.library_empty = true;
    for width in [1280.0, 720.0] {
        let page = texts(&st, width);
        assert!(page.contains(empty_line()), "{width}");
        for way in ["Spotify", "YouTube Music", "SoundCloud", "Добавить папку", "Найти музыку"] {
            assert!(page.contains(way), "«{way}» at {width}");
        }
        assert!(!page.contains("Найди песню") && !page.contains("Здесь соберётся"));
    }
}

/// A library with music whose rows came out empty (a few songs, partial
/// albums) never says there is no music: the greeting, and the ways in
/// under it without the line.
#[test]
fn a_library_with_music_but_no_rows_is_not_called_empty() {
    let st = ViewState::default();
    assert!(!st.home.library_empty);
    let page = texts(&st, 1280.0);
    assert!(!page.contains(empty_line()));
    assert!(page.contains("Добр") && page.contains("Добавить папку"));
}

/// «Только скачанное» with nothing downloaded keeps its header (and the
/// chip that turns it off) and shows the ways in under it, without the
/// line, whether or not the library has anything at all.
#[test]
fn downloaded_only_with_nothing_keeps_the_chip_over_the_ways_in() {
    for empty in [false, true] {
        let mut st = ViewState::default();
        st.prefs.mixes_downloaded_only = true;
        st.home.library_empty = empty;
        let page = texts(&st, 1280.0);
        assert!(page.contains("Только скачанное") && page.contains("Добавить папку"), "{empty}");
        assert!(!page.contains(empty_line()), "{empty}");
    }
}

/// A discovery's menu is a service song's one list, in its order, with no
/// like of its own: the row's ♥ is the like.
#[test]
fn a_discovery_has_the_service_song_menu_without_a_like() {
    use crate::screens::pages::{TrackAct as A, TrackMenuOf, track_rows, widgets::row_acts};
    use crate::components::MenuItem;
    let menu = row_acts(&track_rows(TrackMenuOf {
        playable: true,
        has_album: true,
        has_artists: true,
        has_file: false,
        also_on: None,
        info: false,
        fetch: Some(MenuItem::new("Скачать")),
        better: false,
        pick_release: false,
        find_song: None,
        wrong_file: false,
        dislike: MenuItem::new("Не нравится"),
        ban: Some(MenuItem::new("Не рекомендовать исполнителя")),
        library: None,
    }));
    assert_eq!(&menu[..4], [A::Next, A::Queue, A::Radio, A::Playlist]);
    assert_eq!(&menu[menu.len() - 2..], [A::Dislike, A::Ban]);
}

/// «Разделы главной»: its order first, the sections it turns off gone, a
/// section it does not name after the rest; nothing set, nothing changes.
#[test]
fn sections_follow_their_order_and_switches() {
    use Section as S;
    let shown = vec![S::Shortcuts, S::Mixes, S::ListenAgain, S::New];
    assert_eq!(arrange(shown.clone(), &[]), shown);
    let order = [(S::New, true), (S::Shortcuts, true), (S::Mixes, false), (S::Releases, true)];
    assert_eq!(arrange(shown.clone(), &order), vec![S::New, S::Shortcuts, S::ListenAgain]);
    // A section named twice is drawn once.
    assert_eq!(arrange(vec![S::Mixes], &[(S::Mixes, true), (S::Mixes, true)]), vec![S::Mixes]);
    assert_eq!(Section::ALL.len(), 7);
    // A list saved with the row of the day's mixes: they are in «Миксы для
    // тебя» now.
    assert_eq!(section_of(nikgob_view::HomeSection::Daily), S::Mixes);
    assert_eq!(Section::ALL.len(), nikgob_view::HomeSection::ALL.len());
    for (s, key) in Section::ALL.iter().zip(nikgob_view::HomeSection::ALL) {
        assert_eq!(section_of(key), *s);
        assert_eq!(s.title(), key.label());
    }
    assert!(Section::ALL.iter().all(|s| !s.title().is_empty()));
    // Until «Разделы главной» are wired, the page keeps its own order.
    assert!(order_of(&nikgob_view::Prefs::default()).is_empty());
}

/// A mix of the day.
fn day_lane(n: u8, title: &str) -> LaneCard {
    LaneCard { key: nikgob_view::MixKey::Daily(n), ..lane(title) }
}

/// The day's mixes stand in «В ротации» with the others, in one row
/// at any width (what does not fit goes on sideways): there is no row of
/// numbered mixes. Order is «Моя волна» -> «Любимые» (if anything is liked)
/// -> frequently played user playlists -> mixes/recommendations.
#[test]
fn the_mixes_are_one_row() {
    let mut h = HomeView { lanes: vec![lane("Всё вперемешку")], ..HomeView::default() };
    assert_eq!(sections(&h, false, false), [Section::Mixes]);
    h.lanes = vec![day_lane(0, "Микс дня"), LaneCard { key: nikgob_view::MixKey::Genre(7), ..lane("Хип-хоп микс") }, lane("На вечер")];
    assert_eq!(sections(&h, false, false), [Section::Mixes]);
    assert!(sections(&HomeView::default(), false, false).is_empty());
    assert_eq!(sections(&HomeView::default(), true, false), [Section::Mixes]);
    let mut st = state(Vec::new(), false);
    st.home.lanes = h.lanes;
    assert!(liked_playlist(&st).is_none());
    for width in [900.0, 1280.0, 1700.0] {
        let page = texts(&st, width);
        assert!(!page.contains("Миксы дня") && page.contains("В ротации"), "{width}");
        assert!(page.contains("Микс дня") && page.contains("Хип-хоп микс"), "{width}");
        assert!(!page.contains("Любимые"), "{width}");
    }
    // Nothing liked: no tile. Something liked: «Моя волна» first, then «Любимые», then mixes.
    let liked = |n: u32| nikgob_view::PlaylistCard {
        id: nikgob_view::LIKED_PLAYLIST,
        name: "Любимые".into(),
        cover: None,
        covers: Vec::new(),
        track_count: n,
        pinned: false,
        cover_mode: Default::default(),
        service: None,
    };
    st.library.playlists = vec![liked(0)];
    assert!(liked_playlist(&st).is_none());
    assert!(!texts(&st, 1280.0).contains("Любимые"));
    st.library.playlists = vec![liked(5)];
    assert_eq!(liked_playlist(&st).map(|p| p.track_count), Some(5));
    let page = texts(&st, 1280.0);
    assert!(page.contains("Любимые") && page.contains("5 треков") && page.contains("На вечер"));
    // «Моя волна» first, then «Любимые», then the mixes (no second one in the header).
    let (wave_at, liked_at, mix_at) = (page.rfind("Моя волна").unwrap(), page.find("5 треков").unwrap(), page.find("На вечер").unwrap());
    assert!(wave_at < liked_at && liked_at < mix_at, "{page}");
    assert_eq!(page.matches("Моя волна").count(), 1, "only the card");

    // Compact/mobile width without top_playlists: «Моя волна» -> «Любимые» -> first lane.
    let compact_no_pl = texts(&st, 392.0);
    let (w_m, l_m, m_m) = (
        compact_no_pl.rfind("Моя волна").unwrap(),
        compact_no_pl.find("5 треков").unwrap(),
        compact_no_pl.find("Микс дня").unwrap(),
    );
    assert!(w_m < l_m && l_m < m_m, "{compact_no_pl}");

    // Frequently played user playlists sit after «Моя волна» and «Любимые», before lanes.
    st.home.top_playlists = vec![nikgob_view::PlaylistCard {
        id: nikgob_view::PlaylistId::new(),
        name: "Ночной дрифт".into(),
        cover: None,
        covers: Vec::new(),
        track_count: 14,
        pinned: false,
        cover_mode: Default::default(),
        service: None,
    }];
    let page = texts(&st, 1280.0);
    let (wave_at, liked_at, pl_at, mix_at) = (
        page.rfind("Моя волна").unwrap(),
        page.find("5 треков").unwrap(),
        page.find("Ночной дрифт").unwrap(),
        page.find("Микс дня").unwrap(),
    );
    assert!(wave_at < liked_at && liked_at < pl_at && pl_at < mix_at, "{page}");

    // Compact/mobile width with liked + playlist: «Моя волна» -> «Любимые» -> user playlist.
    let compact_all = texts(&st, 392.0);
    let (w_c, l_c, p_c) = (
        compact_all.rfind("Моя волна").unwrap(),
        compact_all.find("5 треков").unwrap(),
        compact_all.find("Ночной дрифт").unwrap(),
    );
    assert!(w_c < l_c && l_c < p_c, "{compact_all}");

    // Compact/mobile width without liked: «Моя волна» -> user playlist -> lane.
    st.library.playlists.clear();
    let compact_no_liked = texts(&st, 392.0);
    let (w_nl, p_nl, m_nl) = (
        compact_no_liked.rfind("Моя волна").unwrap(),
        compact_no_liked.find("Ночной дрифт").unwrap(),
        compact_no_liked.find("Микс дня").unwrap(),
    );
    assert!(w_nl < p_nl && p_nl < m_nl, "{compact_no_liked}");
}

/// «Слушать снова» and «Новое для тебя» stand in columns of two songs,
/// which go on sideways like the cards.
#[test]
fn the_songs_stand_in_columns() {
    assert_eq!(song_columns(0), (0, 0));
    assert_eq!(song_columns(1), (1, 1));
    assert_eq!(song_columns(2), (1, 2));
    assert_eq!(song_columns(12), (6, 2));
    assert_eq!(song_columns(13), (7, 2));
    let cell = Rect::from_min_size(pos2(10.0, 100.0), vec2(300.0, 2.0 * ROW_H));
    assert_eq!(song_cell(cell, 1), Rect::from_min_size(pos2(10.0, 100.0 + ROW_H), vec2(300.0, ROW_H)));
    // Twelve songs at a width of three columns: the first six are on the
    // page, the rest wait at the right.
    let mut st = state(Vec::new(), false);
    st.home.listen_again = (0..12).map(|i| song(&format!("Song {i}"))).collect();
    let page = texts(&st, 1280.0);
    assert!(page.contains("Song 0") && page.contains("Song 5"));
    assert!(!page.contains("Song 11"), "the last column is out of the row's view");
}

/// Tiles of the day that fit share the row; more keep the row's count and
/// go on sideways.
#[test]
fn the_tiles_of_the_day_fill_their_row() {
    assert_eq!(of_day_per(4, 3), 3);
    assert_eq!(of_day_per(4, 4), 4);
    assert_eq!(of_day_per(4, 5), 4);
    assert_eq!(of_day_per(2, 5), 2);
    assert_eq!(of_day_per(2, 1), 1);
    assert_eq!(of_day_per(4, 0), 1);
}

/// The page of a window `w` wide with the collapsed rail (96) and the
/// window's margins (2 × 24) off.
fn page_of(window: f32) -> Grid {
    Grid::new(0.0, window - 96.0 - 48.0)
}

/// A narrow page keeps three cards a row as before; from the expanded
/// class on a card is at most `CARD_MAX` wide and a wider window shows
/// more of them.
#[test]
fn cards_keep_their_size_on_a_wide_window() {
    for width in [360.0, 572.0, 695.0] {
        let g = Grid::new(0.0, width);
        assert_eq!(g.cards_per_line(), 3, "{width}");
        assert_eq!(g.rows_per_line(), 2, "{width}");
        assert_eq!(g.of_day_per_line(), 2, "{width}");
        assert_eq!(g.of_day_least(), 1, "{width}");
    }
    // (window, mix and album cards in a row, their width)
    for (window, n, w) in [(1280.0, 6, 176.0), (1920.0, 9, 183.11), (2560.0, 12, 186.67), (3840.0, 12, 198.67)] {
        let g = page_of(window);
        assert_eq!(g.cards_per_line(), n, "{window}");
        let tile = g.tile(n);
        assert!((tile - w).abs() < 0.01, "{window}: {tile}");
        assert!(tile <= CARD_MAX + 0.01, "{window}");
        // The row fills the page: the last card ends on its right edge.
        let last = g.cell(n - 1, n, 0.0, 10.0, 0.0);
        assert!((last.right() - (g.left + g.width)).abs() < 0.01, "{window}");
        assert!((g.cell(1, n, 0.0, 10.0, 0.0).left() - (g.left + tile + GUTTER)).abs() < 0.01);
    }
    // Every page from the expanded class up: no card past the most.
    let mut width = CARDS_CAPPED_FROM;
    while width < 3000.0 {
        let g = Grid::new(0.0, width);
        assert!(g.tile(g.cards_per_line()) <= CARD_MAX + 0.01, "{width}");
        width += 7.0;
    }
    // A wider window never has fewer cards.
    let counts: Vec<usize> = (700..2600).step_by(10).map(|w| Grid::new(0.0, w as f32).cards_per_line()).collect();
    assert!(counts.windows(2).all(|c| c[0] <= c[1]), "{counts:?}");
}

/// Song columns, shortcuts and the tiles of the day: as before up to four
/// to a row, then more columns of songs and tiles; the shortcuts stay at
/// four (the eight the runtime makes, in two rows).
#[test]
fn list_rows_add_columns_on_a_wide_window() {
    // (window, song columns, shortcuts, tiles of the day, fewest tiles)
    for (window, songs, shortcuts, tiles, least) in [
        (1000.0, 2, 2, 2, 1),
        (1280.0, 3, 3, 4, 2),
        (1920.0, 4, 4, 4, 4),
        (2560.0, 6, 4, 6, 5),
    ] {
        let g = page_of(window);
        assert_eq!(g.rows_per_line(), songs, "{window}");
        assert_eq!(g.shortcuts_per_line(), shortcuts, "{window}");
        assert_eq!(g.of_day_per_line(), tiles, "{window}");
        assert_eq!(g.of_day_least(), least, "{window}");
        assert!(g.of_day_least() <= g.of_day_per_line(), "{window}");
        if g.width >= FOUR_FROM {
            assert!(g.tile(g.rows_per_line()) <= ROW_MAX + 0.01, "{window}");
            assert!(g.tile(g.of_day_per_line()) <= OF_DAY_MAX + 0.01, "{window}");
        }
    }
    assert_eq!(shortcuts_shown(page_of(2560.0).shortcuts_per_line()), 8);
    // Two tiles of the day on a wide page keep a sensible width.
    let g = page_of(2560.0);
    let per = of_day_per(g.of_day_per_line(), 2).max(g.of_day_least());
    assert!(g.tile(per) <= OF_DAY_STRETCH + 0.01);
    // A narrow page: one tile alone fills the row, as before.
    let g = page_of(900.0);
    assert_eq!(of_day_per(g.of_day_per_line(), 1).max(g.of_day_least()), 1);
}

/// The page runs as wide as the window's content on any usual screen and
/// is centred past [`MAX_W`].
#[test]
fn the_page_is_centred_past_its_widest() {
    let g = Grid::new(100.0, 1792.0);
    assert_eq!((g.left, g.width), (100.0, 1792.0));
    let g = Grid::new(100.0, MAX_W + 400.0);
    assert_eq!((g.left, g.width), (300.0, MAX_W));
}

/// A shortcut built again with what its cover carries besides the picture
/// (a colour seed found since, its ambient picture) is the same card: it
/// does not come in anew; another picture is another card.
#[test]
fn a_shortcut_is_new_only_when_its_picture_or_name_is() {
    use nikgob_view::{ArtistCard, ArtistId, Cover, Shortcut};
    let cover = |path: &str, seed: Option<u32>, ambient: Option<&str>| Cover { path: path.into(), seed, ambient: ambient.map(Into::into) };
    let id = ArtistId::new();
    let artist = |name: &str, image: Option<Cover>, latin: Option<&str>| {
        Shortcut::Artist(ArtistCard {
            id,
            name: name.into(),
            image,
            liked: false,
            track_count: 3,
            latin: latin.map(Into::into),
            character: false,
        })
    };
    let before = shortcut_key(&artist("Lida", Some(cover("C:/a/lida.jpg", None, None)), None));
    let again = shortcut_key(&artist("Lida", Some(cover("C:/a/lida.jpg", Some(0xff10_2030), Some("C:/a/ambient.png"))), Some("Lida")));
    assert_eq!(before, again);
    assert_ne!(before, shortcut_key(&artist("Lida", Some(cover("C:/a/other.jpg", None, None)), None)));
    assert_ne!(before, shortcut_key(&artist("Лида", Some(cover("C:/a/lida.jpg", None, None)), None)));
    assert_eq!(shortcut_pictures(&artist("Lida", Some(cover("C:/a/lida.jpg", None, None)), None)).len(), 1);
    assert!(shortcut_pictures(&artist("Lida", None, None)).is_empty());
}

/// A tile of the day plays while the queue started from it plays (the
/// queue names it); a mix card plays while its wave or its list does,
/// whatever its click does.
#[test]
fn a_playing_tile_and_mix_are_told() {
    use nikgob_view::{MixTitle, QueueOrigin};
    let mut st = ViewState::default();
    let tile = MixCard { id: MixId::Daylist, title: "Утро".into(), mix_title: None, kicker: String::new(), subtitle: String::new(), covers: Vec::new() };
    let l = lane("Всё вперемешку");
    assert!(!tile_playing(&st, &tile));
    for status in [Status::Playing, Status::Buffering] {
        st.player.status = status;
        st.player.origin = QueueOrigin::Mix(MixTitle::Custom("Утро".into()));
        assert!(tile_playing(&st, &tile));
        let size = vec2(360.0, OF_DAY_H);
        let result = click_card(false, size, pos2(OF_DAY_H / 2.0, OF_DAY_H / 2.0), |ui, out| {
            cards::of_day(ui, Rect::from_min_size(egui::Pos2::ZERO, size), &tile, None, 0, tile_playing(&st, &tile), out);
            None
        });
        assert_eq!(result, (None, vec![Command::Pause]));
        st.player.origin = QueueOrigin::Mix(MixTitle::Custom("Утро 2".into()));
        assert!(!tile_playing(&st, &tile));
        st.player.origin = l.origin();
        assert!(lane_playing(&st, &l), "started from its page, it plays though its click starts a wave");
    }
    st.player.origin = QueueOrigin::Mix(MixTitle::Custom("Утро".into()));
    st.player.status = Status::Paused;
    assert!(!tile_playing(&st, &tile), "paused: at rest");
}

/// The daylist stands first among the tiles of the day, and alone it is
/// still a section of its own.
#[test]
fn the_daylist_leads_the_tiles_of_the_day() {
    let card = |id, title: &str| MixCard { id, title: title.into(), mix_title: None, kicker: String::new(), subtitle: String::new(), covers: Vec::new() };
    let mut h = HomeView::default();
    assert!(day_tiles(&h).is_empty());
    assert!(!sections(&h, false, false).contains(&Section::OfDay));
    h.daylist = Some(card(MixId::Daylist, "Тягучий вечер четверга"));
    assert_eq!(day_tiles(&h).len(), 1);
    assert!(sections(&h, false, false).contains(&Section::OfDay), "the daylist alone shows the section");
    h.tiles = vec![card(MixId::Tile(TileKind::OnRepeat), "На повторе")];
    let ids: Vec<MixId> = day_tiles(&h).iter().map(|m| m.id).collect();
    assert_eq!(ids, [MixId::Daylist, MixId::Tile(TileKind::OnRepeat)]);
}

/// A song of «Слушать снова» says its album after its artists, and the
/// album is a link to its page when the library has it.
#[test]
fn a_song_row_of_home_links_its_album() {
    let mut t = song("Hanezeve Caradhina");
    let (line, links, routes) = again_line(&t);
    assert_eq!(line, "Kevin Penkin · Made in Abyss OST");
    assert!(routes.iter().all(|r| !matches!(r, Route::Release(_))), "no album page to open");
    let r = ReleaseId::new();
    t.release_id = Some(r);
    let (line, links2, routes) = again_line(&t);
    assert_eq!(links2.len(), links.len() + 1);
    assert_eq!(&line[links2.last().unwrap().clone()], "Made in Abyss OST");
    assert_eq!(routes.last(), Some(&Route::Release(r)));
}

#[test]
fn compact_shortcuts_fill_the_column_in_two() {
    let grid = Grid::new(16.0, 328.0);
    let a = compact_cell(grid, 0, 2, 100.0);
    let b = compact_cell(grid, 1, 2, 100.0);
    let c = compact_cell(grid, 2, 2, 100.0);
    assert_eq!(a.left(), 16.0);
    assert!((b.right() - (16.0 + 328.0)).abs() < 0.01);
    assert!((b.left() - a.right() - COMPACT_GAP).abs() < 0.01);
    assert_eq!(c.top(), 100.0 + SHORTCUT_COMPACT_H + COMPACT_GAP);
    assert_eq!(a.height(), SHORTCUT_COMPACT_H);
}

#[test]
fn the_downloaded_chip_folds_only_where_the_greeting_would_be_cut() {
    // «Добрый день» beside «Только скачанное»: a phone of 360 dp less its
    // margins folds it, a window does not.
    assert!(chip_folds(328.0, 150.0, 120.0));
    assert!(!chip_folds(900.0, 150.0, 120.0));
}

#[test]
fn the_name_buttons_go_under_a_cramped_field() {
    assert!(name_buttons_below(288.0, 204.0));
    assert!(!name_buttons_below(520.0, 204.0));
}

#[test]
fn a_phone_mix_row_shows_about_two_cards_and_a_peek() {
    assert!((compact_mix_w(COMPACT_MIX_PAGE) - COMPACT_MIX_W).abs() < 0.01);
    for page in [360.0, 392.0, 412.0] {
        let w = compact_mix_w(page);
        let shown = compact_mix_shown(page, w, 16.0);
        assert!(shown > 2.1 && shown < 2.4, "{page}: a {w} card shows {shown}");
    }
    let w = compact_mix_w(392.0);
    assert_eq!(compact_mix_left(16.0, 0, w, 0.0), 16.0);
    assert!((compact_mix_left(16.0, 1, w, 0.0) - (16.0 + w + COMPACT_MIX_GAP)).abs() < 0.01);
    // The third card starts on the page and runs off it: the row reads as scrollable.
    let third = compact_mix_left(16.0, 2, w, 0.0);
    assert!(third < 392.0 && third + w > 392.0, "peek at {third}");
    // Let go one card on: the next card sits at the margin.
    assert!((compact_mix_left(16.0, 1, w, w + COMPACT_MIX_GAP) - 16.0).abs() < 0.01);
}

fn again_playlist(name: &str, count: u32) -> PlaylistCard {
    PlaylistCard {
        id: nikgob_view::PlaylistId::new(),
        name: name.into(),
        cover: None,
        covers: Vec::new(),
        track_count: count,
        pinned: false,
        cover_mode: Default::default(),
        service: None,
    }
}

#[test]
fn listen_again_interleaves_and_renders_user_playlists() {
    use AgainSlot as S;
    assert_eq!(
        interleave_listen_again(4, 2, SONG_LINES),
        vec![S::Playlist(0), S::Track(0), S::Playlist(1), S::Track(1), S::Track(2), S::Track(3)]
    );
    assert_eq!(
        interleave_listen_again(4, 2, COMPACT_SONG_LINES),
        vec![S::Playlist(0), S::Track(0), S::Track(1), S::Playlist(1), S::Track(2), S::Track(3)]
    );
    assert_eq!(interleave_listen_again(0, 2, SONG_LINES), vec![S::Playlist(0), S::Playlist(1)]);
    assert_eq!(interleave_listen_again(1, 3, COMPACT_SONG_LINES), [S::Playlist(0), S::Track(0), S::Playlist(1), S::Playlist(2)]);

    // Section appears even when only playlists are present (and omits «Слушать всё»).
    let mut only_pl = ViewState::default();
    only_pl.home.history = true;
    only_pl.home.listen_again_playlists = vec![again_playlist("Ночная трасса", 17)];
    assert_eq!(sections(&only_pl.home, false, false), [Section::ListenAgain]);
    let page = texts(&only_pl, 1280.0);
    assert!(page.contains("Слушать снова"), "{page}");
    assert!(page.contains("Ночная трасса") && page.contains("Плейлист · 17 треков"), "{page}");
    assert!(!page.contains("Слушать всё"), "no Play all without tracks: {page}");

    // With both tracks and playlists: both render visibly on desktop and mobile widths, with «Слушать всё».
    let mut both = state(Vec::new(), false);
    both.home.listen_again_playlists = vec![again_playlist("Ночная трасса", 17), again_playlist("Бег утром", 9)];
    let desktop = texts(&both, 1280.0);
    assert!(desktop.contains("Слушать всё"), "{desktop}");
    assert!(desktop.contains("Ночная трасса") && desktop.contains("Плейлист · 17 треков"), "{desktop}");
    assert!(desktop.contains("Бег утром") && desktop.contains("Плейлист · 9 треков"), "{desktop}");
    assert!(desktop.contains("Song 0") && desktop.contains("Song 1"), "{desktop}");

    for width in [360.0, 392.0] {
        let mobile = texts(&both, width);
        assert!(mobile.contains("Ночная трасса") && mobile.contains("Song 0") && mobile.contains("Song 1"), "{mobile}");
        assert!(!mobile.contains("Бег утром"), "the next column should be off screen");
    }
}

#[test]
fn again_uses_the_playlist_id_and_the_requested_cover_mode() {
    use nikgob_view::{Cover, PlaylistCoverMode, QueueOrigin};
    let mut p = again_playlist("Morning", 4);
    let mut st = ViewState::default();
    st.player.status = Status::Playing;
    st.player.origin = QueueOrigin::Playlist(p.name.clone());
    assert_eq!(user_playlist_status(&st, &p), Status::Playing);
    st.player.context_page = Some(Route::Playlist(nikgob_view::PlaylistId::new()));
    assert_eq!(user_playlist_status(&st, &p), Status::Stopped);
    st.player.context_page = Some(Route::Playlist(p.id));
    assert_eq!(user_playlist_status(&st, &p), Status::Playing);

    p.covers = (0..2).map(|i| Cover::web(format!("https://example.com/{i}"))).collect();
    assert!(again_mosaic(&p).is_none());
    p.cover_mode = PlaylistCoverMode::Collage;
    let tiles = |p: &PlaylistCard, order: [usize; 4]| order.map(|i| p.covers[i].uri());
    assert_eq!(again_mosaic(&p), Some(tiles(&p, [0, 1, 1, 0])));
    p.covers.push(Cover::web("https://example.com/2"));
    assert_eq!(again_mosaic(&p), Some(tiles(&p, [0, 1, 2, 0])));
    p.covers.push(Cover::web("https://example.com/3"));
    p.cover_mode = PlaylistCoverMode::Smart;
    assert_eq!(again_mosaic(&p), Some(tiles(&p, [0, 1, 2, 3])));
    p.cover_mode = PlaylistCoverMode::Custom;
    p.cover = Some(Cover::web("https://example.com/custom"));
    assert!(again_mosaic(&p).is_none());
}

/// Press without hovering first. An active card must already show its pause button.
fn click_card(
    phone: bool,
    size: egui::Vec2,
    pos: egui::Pos2,
    mut draw: impl FnMut(&mut Ui, &mut Vec<Command>) -> Option<Route>,
) -> (Option<Route>, Vec<Command>) {
    let ctx = context();
    crate::set_phone(&ctx, phone);
    let mut out = Vec::new();
    let mut nav = None;
    for step in 0..4 {
        let mut events = Vec::new();
        if step >= 2 {
            events.push(egui::Event::PointerMoved(pos));
            events.push(egui::Event::PointerButton {
                pos, button: egui::PointerButton::Primary, pressed: step == 2, modifiers: egui::Modifiers::NONE,
            });
        }
        let input = RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, size)),
            time: Some(f64::from(step) * 0.1),
            events,
            ..Default::default()
        };
        let _ = ctx.run_ui(input, |ui| {
            nav = draw(ui, &mut out).or(nav.take());
        });
    }
    out.retain(|cmd| !matches!(cmd, Command::HomeMore(_)));
    (nav, out)
}

#[test]
fn buffering_keeps_the_pause_button_on_home_cards() {
    use nikgob_view::{LIKED_PLAYLIST, QueueOrigin, RadioView};
    let check = |st: &ViewState, index: usize, card: &str| {
        let lanes: Vec<_> = st.home.lanes.iter().collect();
        for width in [1280.0, COMPACT_MIX_PAGE] {
            let grid = Grid::new(0.0, width);
            let compact = width < COMPACT_BELOW;
            let (w, gap) = if compact { (compact_mix_w(width), COMPACT_MIX_GAP) } else { (grid.tile(grid.cards_per_line()), GUTTER) };
            let center = w - 8.0 - Size::M.height() / 2.0;
            let pos = pos2(index as f32 * (w + gap) + center, HEADER_H + HEADER_GAP + center);
            let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(width, HEADER_H + HEADER_GAP + w + cards::MIX_TEXT_H));
            let mut pages = PageState::default();
            let result = click_card(compact, rect.size(), pos, |ui, out| {
                mix_row(ui, grid, rect, "mixes", liked_playlist(st), &st.home.top_playlists, &lanes, true, st, &mut pages, out)
            });
            assert_eq!(result, (None, vec![Command::Pause]), "{card} at {width}");
            assert!(!pages.wants_bass, "no bass analysis while buffering");
        }
    };

    let mut st = ViewState::default();
    st.player.status = Status::Buffering;
    st.queue.radio = Some(RadioView { wave: Some(Default::default()), ..Default::default() });
    assert_eq!(wave_playing(&st, None), (true, true));
    assert_eq!(wave_playing(&st, Some(nikgob_view::MixKey::Everything)), (false, false));
    check(&st, 0, "wave");

    // Keep each of the following cards next to the wave so it fits on a phone.
    st.queue.radio = None;
    st.player.origin = QueueOrigin::Liked;
    st.library.playlists = vec![PlaylistCard { id: LIKED_PLAYLIST, ..again_playlist("Любимые", 3) }];
    assert!(liked_playing(&st, &st.library.playlists[0]));
    check(&st, 1, "liked");

    st.library.playlists.clear();
    st.home.lanes = vec![lane("Всё вперемешку")];
    st.player.origin = st.home.lanes[0].origin();
    cards::MixClick::List.choose(&mut st.prefs); // Only the button pauses in this mode.
    check(&st, 1, "mix");

    st.home.lanes.clear();
    let p = again_playlist("Morning", 12);
    st.player.origin = QueueOrigin::Playlist(p.name.clone());
    st.player.context_page = Some(Route::Playlist(p.id));
    assert!(status_active(user_playlist_status(&st, &p)));
    assert!(!status_active(user_playlist_status(&st, &again_playlist("Morning", 12))));
    st.home.top_playlists = vec![p];
    check(&st, 1, "playlist");
}

#[test]
fn again_cover_controls_playback_and_text_opens_without_playing() {
    let p = again_playlist("Morning", 12);
    for phone in [false, true] {
        let click = |x, y, status| {
            click_card(phone, vec2(360.0, 120.0), pos2(x, y), |ui, out| {
                let cell = Rect::from_min_size(pos2(16.0, 16.0), vec2(328.0, ROW_H));
                playlist_again_row(ui, cell, &p, status, true, out)
            })
        };
        assert_eq!(click(44.0, 52.0, Status::Stopped), (None, vec![Command::PlayPlaylist { id: p.id, start: None, shuffle: false }]));
        assert_eq!(click(44.0, 52.0, Status::Playing), (None, vec![Command::Pause]));
        assert_eq!(click(44.0, 52.0, Status::Buffering), (None, vec![Command::Pause]));
        assert_eq!(click(44.0, 52.0, Status::Paused), (None, vec![Command::Play]));
        for y in [40.0, 64.0] {
            assert_eq!(click(110.0, y, Status::Stopped), (Some(Route::Playlist(p.id)), Vec::new()));
        }
    }
}
