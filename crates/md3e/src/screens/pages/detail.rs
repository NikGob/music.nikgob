//! Альбом / Исполнитель / Плейлист.

use std::path::PathBuf;
use std::time::Duration;

use egui::{Context, Id, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n;
use nikgob_view::{
    AlbumDate, ArtistId, Command, Cover, LIKED_PLAYLIST, LikeTarget, MixKey, PlaylistCoverMode, PlaylistDetail, PlaylistId,
    ReleaseCard, ReleaseDay, ReleaseDetail, ReleaseId, ReleaseLine, ReleaseType, Route, TrackId, ViewState,
};

use super::{PageState, widgets};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, ButtonRow, ConnectedGroup, Dialog, DialogAction, Equalizer, FilterChip, FlexibleAppBar, IconButton,
        Leading, ListItem, LoadingIndicator, Member, MenuItem, Radii, Size, SplitButton, Style, TextField, app_bar, paint,
    },
    screens::{artist_links, common},
    tokens::shape,
};
use widgets::{Lead, PlayFrom, TrackListOpts};

fn type_label(t: ReleaseType) -> &'static str {
    let d = i18n::detail();
    match t {
        ReleaseType::Album => d.type_album,
        ReleaseType::Single => d.type_single,
        ReleaseType::Ep => "EP",
        ReleaseType::Compilation => d.type_compilation,
        _ => d.type_release,
    }
}

/// Runs `body` under a large flexible app bar pinned to the top of the page
/// viewport: it collapses to the small 64 bar as the page scrolls, its
/// container turns `surface-container`, and ← goes back.
pub(super) fn with_bar<R>(
    ui: &mut Ui,
    title: &str,
    pages: &mut PageState,
    body: impl FnOnce(&mut Ui, &mut PageState) -> R,
) -> R {
    if crate::glass::liquid(ui.ctx()) && !crate::is_phone(ui.ctx()) {
        let scroll = (ui.clip_rect().top() + pages.top_inset - ui.cursor().top()).max(0.0);
        if !title.is_empty() {
            let s = Theme::get(ui.ctx()).scheme;
            let style = crate::TypeStyle {
                tracking: -0.4,
                ..TypeRole::HeadlineLarge.style().with_weight(700)
            };
            ui.add_space(4.0);
            ui.add(egui::Label::new(style.rich(title, s.on_surface)).truncate());
            ui.add_space(12.0);
            if scroll > 48.0 {
                pages.liquid_bar_title = Some(title.to_owned());
            }
        }
        return body(ui, pages);
    }
    let left = ui.cursor().left();
    let width = ui.available_width();
    let scroll = (ui.clip_rect().top() - ui.cursor().top()).max(0.0);
    ui.add_space(app_bar::LARGE_HEIGHT);
    let r = body(ui, pages);
    // The bar is drawn last so scrolled content passes underneath it.
    let m = app_bar::flexible_metrics(scroll, false, true);
    let rect = Rect::from_min_size(pos2(left, ui.clip_rect().top()), vec2(width, m.height));
    ui.interact(rect, ui.id().with("bar-block"), Sense::click());
    let mut bar_ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("detail-bar-ui"));
    let o = FlexibleAppBar::new(title)
        .leading(Icon::ArrowBack, i18n::common().back_esc)
        .id_salt("detail-bar")
        .show(&mut bar_ui, scroll, |_| {});
    if o.leading_clicked {
        pages.go_back = true;
    }
    r
}

/// Header: big cover (radius 28, or a shape for artists) and the text
/// column to its right.
fn header(
    ui: &mut Ui,
    size: f32,
    cover: Option<&Cover>,
    artist: Option<&nikgob_view::ArtistCard>,
    add_text: impl FnOnce(&mut Ui),
) {
    header_with(
        ui,
        size,
        |ui, rect| match artist {
            // The same picture as in Библиотека: the photo, or the
            // initials in the artist's own role and shape.
            Some(a) => widgets::artist_picture(ui, a, rect),
            None => common::cover(ui, cover, rect, shape::EXTRA_LARGE),
        },
        add_text,
    );
}

/// [`header`] with the picture `paint` draws in its square.
fn header_with(ui: &mut Ui, size: f32, paint: impl FnOnce(&mut Ui, Rect), add_text: impl FnOnce(&mut Ui)) {
    ui.add_space(8.0);
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(size, size), Sense::hover());
        paint(ui, rect);
        ui.add_space(24.0);
        ui.vertical(|ui| {
            ui.set_min_height(size);
            add_text(ui);
        });
    });
}

/// 232 beside wide pages, 160 otherwise.
fn cover_size(ui: &Ui) -> f32 {
    widgets::header_cover(ui.available_width())
}

/// What the header of an album's page shows: the album, how its date is
/// written, how many places it counts and how long it is, its label and
/// formats.
pub struct ReleaseHeader<'a> {
    pub card: &'a ReleaseCard,
    pub released: Option<ReleaseDay>,
    pub album_date: AlbumDate,
    /// The places it counts (its lines, else its tracks).
    pub count: u32,
    /// Of them, the ones with a file.
    pub local: u32,
    /// «13 скачано · 1 нет» is said (not on «Весь альбом» of an album only
    /// some songs of which are the user's: the rest is not theirs to lack).
    pub counts: bool,
    pub total: Duration,
    /// The label and the formats.
    pub facts: Vec<&'a str>,
}

/// What [`release_header`] gives back.
pub struct HeaderOut {
    /// An artist clicked.
    pub nav: Option<Route>,
    /// Where the type and date line is.
    pub date: Rect,
}

/// The header of an album's page: its cover, «АЛЬБОМ · 2019» (as far as
/// `album_date` asks and the date is known), the artists, the count and
/// the length, the label and the formats. Drawn by the page and by the
/// settings' stage without the page open.
pub fn release_header(ui: &mut Ui, h: &ReleaseHeader<'_>) -> HeaderOut {
    let s = Theme::get(ui.ctx()).scheme;
    let c = h.card;
    let n = h.count;
    let lacking = n.saturating_sub(h.local);
    let mut nav = None;
    let mut date = Rect::NOTHING;
    let size = cover_size(ui);
    header(ui, size, c.cover.as_ref(), None, |ui| {
        // «АЛЬБОМ · 2019», «АЛЬБОМ · МАЙ 2019» or «АЛЬБОМ · 17 МАЯ 2019»
        // (Prefs::album_date), as far as the date is known.
        let when = common::fmt_album_date(h.released, c.year, h.album_date).map(|w| w.to_uppercase());
        let line = match when {
            Some(w) => format!("{} · {w}", type_label(c.release_type)),
            None => type_label(c.release_type).to_owned(),
        };
        date = ui.label(TypeRole::LabelLarge.style().rich(line, s.primary)).rect;
        // How much is here, in the same line as its size: «стрим» (no
        // files: it plays from a service), «14 треков · 13 скачано · 1
        // нет» — counted over the lines below.
        let mut line = format!("{} · {}", c.artist, i18n::tracks_count(u64::from(n)));
        if h.counts && h.local > 0 && lacking > 0 {
            line = format!("{line} · {}", i18n::detail::fmt_downloaded_missing(h.local, lacking));
        }
        line = format!("{line} · {}", i18n::fmt_total(h.total));
        if h.counts && h.local == 0 {
            line.push_str(&format!(" · {}", i18n::pages().stream));
        }
        // Each artist of the album is a link to its page.
        let (links, routes) = crate::screens::artist_links::library_spans(&c.artists, &line);
        let format = TypeRole::TitleMedium.style().text_format(s.on_surface_variant);
        if let Some(k) = crate::components::link_paragraph(ui, "rel-artists", &line, &links, format).clicked {
            nav = routes.get(k).cloned();
        }
        // The label and the formats, quietly: nothing to press.
        if !h.facts.is_empty() {
            ui.label(TypeRole::BodyMedium.style().rich(h.facts.join(" · "), s.on_surface_variant));
        }
    });
    HeaderOut { nav, date }
}

/// An album's whole page without it being open: the large bar with its
/// title (never collapsed) over [`release_body`]. For the settings' stage.
pub fn release_on(ui: &mut Ui, r: &ReleaseDetail, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> HeaderOut {
    let left = ui.cursor().left();
    let top = ui.cursor().top();
    let width = ui.available_width();
    ui.add_space(app_bar::LARGE_HEIGHT);
    let drawn = release_body(ui, r, state, pages, out);
    let m = app_bar::flexible_metrics(0.0, false, true);
    let rect = Rect::from_min_size(pos2(left, top), vec2(width, m.height));
    let mut bar_ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("detail-bar-ui"));
    FlexibleAppBar::new(&r.card.title)
        .leading(Icon::ArrowBack, i18n::common().back_esc)
        .id_salt("detail-bar")
        .show(&mut bar_ui, 0.0, |_| {});
    drawn
}

/// Looks up cached card metadata for an album while its full detail loads.
fn preview_release(id: ReleaseId, state: &ViewState) -> Option<&ReleaseCard> {
    state
        .library
        .releases
        .iter()
        .find(|r| r.id == id)
        .or_else(|| state.home.from_library.iter().find_map(|r| (r.card.id == id).then_some(&r.card)))
        .or_else(|| {
            state.home.shortcuts.iter().find_map(|s| match s {
                nikgob_view::Shortcut::Release(r) if r.id == id => Some(r),
                _ => None,
            })
        })
        .or_else(|| {
            state.home.feed.iter().find_map(|s| match &s.kind {
                nikgob_view::HomeShelfKind::Albums(albums) => albums.iter().find(|r| r.id == id),
                _ => None,
            })
        })
        .or_else(|| state.search.releases.iter().find(|r| r.id == id))
        .or_else(|| {
            state.artist.as_ref().and_then(|a| {
                a.albums
                    .iter()
                    .chain(&a.singles_eps)
                    .find(|r| r.id == id)
            })
        })
}

/// Looks up cached card metadata for an artist while their full detail loads.
fn preview_artist(id: ArtistId, state: &ViewState) -> Option<&nikgob_view::ArtistCard> {
    state
        .library
        .artists
        .iter()
        .find(|a| a.id == id)
        .or_else(|| {
            state.home.shortcuts.iter().find_map(|s| match s {
                nikgob_view::Shortcut::Artist(a) if a.id == id => Some(a),
                _ => None,
            })
        })
        .or_else(|| {
            state.home.feed.iter().find_map(|s| match &s.kind {
                nikgob_view::HomeShelfKind::Artists(artists) => artists.iter().find(|a| a.id == id),
                _ => None,
            })
        })
        .or_else(|| state.search.artists.iter().find(|a| a.id == id))
}

/// Looks up cached card metadata for a playlist while its full detail loads.
fn preview_playlist(id: PlaylistId, state: &ViewState) -> Option<&nikgob_view::PlaylistCard> {
    state
        .library
        .playlists
        .iter()
        .find(|p| p.id == id)
        .or_else(|| {
            state.home.shortcuts.iter().find_map(|s| match s {
                nikgob_view::Shortcut::Playlist(p, _) if p.id == id => Some(p),
                _ => None,
            })
        })
        .or_else(|| state.search.playlists.iter().find(|p| p.id == id))
}

/// Subtle skeleton action pill + track rows shown on frame 0 while a detail
/// page's SQL query is in flight so navigating never flashes an empty spinner.
fn detail_skeleton(ui: &mut Ui, rows: usize) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let alpha = if theme.reduced_motion {
        0.55
    } else {
        let t = crate::components::anim::now(ui.ctx()) as f32;
        ui.ctx().request_repaint_after(Duration::from_millis(33));
        0.42 + 0.16 * (0.5 + 0.5 * (t * 3.2).sin())
    };
    let fill = s.surface_container_high.gamma_multiply(alpha);
    let soft = s.surface_container_highest.gamma_multiply(alpha * 0.85);
    ui.add_space(16.0);
    let (act, _) = ui.allocate_exact_size(vec2(ui.available_width().min(320.0), 40.0), Sense::hover());
    ui.painter().rect_filled(Rect::from_min_size(act.min, vec2(128.0, 40.0)), 20.0, fill);
    ui.painter().rect_filled(Rect::from_min_size(pos2(act.left() + 140.0, act.top()), vec2(40.0, 40.0)), 20.0, soft);
    ui.painter().rect_filled(Rect::from_min_size(pos2(act.left() + 192.0, act.top()), vec2(40.0, 40.0)), 20.0, soft);
    ui.add_space(widgets::SECTION_GAP);
    let w = ui.available_width();
    for i in 0..rows {
        let (r, _) = ui.allocate_exact_size(vec2(w, 56.0), Sense::hover());
        let p = ui.painter();
        let num = Rect::from_center_size(pos2(r.left() + 20.0, r.center().y), vec2(16.0, 12.0));
        p.rect_filled(num, 6.0, soft);
        let title_w = (w * (0.34 + 0.08 * ((i * 5) % 4) as f32)).min((w - 132.0).max(80.0));
        let title = Rect::from_min_size(pos2(r.left() + 48.0, r.center().y - 14.0), vec2(title_w, 13.0));
        p.rect_filled(title, 6.5, fill);
        let sub_w = (title_w * 0.58).max(64.0);
        let sub = Rect::from_min_size(pos2(r.left() + 48.0, r.center().y + 4.0), vec2(sub_w, 10.0));
        p.rect_filled(sub, 5.0, soft);
        let dur = Rect::from_min_size(pos2(r.right() - 48.0, r.center().y - 6.0), vec2(32.0, 12.0));
        p.rect_filled(dur, 6.0, soft);
    }
}

pub fn release(
    ui: &mut Ui,
    id: ReleaseId,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let Some(r) = state.release.as_ref().filter(|r| r.card.id == id) else {
        if let Some(c) = preview_release(id, state) {
            let s = Theme::get(ui.ctx()).scheme;
            return with_bar(ui, &c.title, pages, |ui, _| {
                let size = cover_size(ui);
                header(ui, size, c.cover.as_ref(), None, |ui| {
                    let line = match c.year {
                        Some(y) => format!("{} · {y}", type_label(c.release_type)),
                        None => type_label(c.release_type).to_owned(),
                    };
                    ui.label(TypeRole::LabelLarge.style().rich(line, s.primary));
                    let count = c.total_tracks.unwrap_or(c.local_tracks);
                    let sub = if count > 0 {
                        format!("{} · {}", c.artist, i18n::tracks_count(u64::from(count)))
                    } else {
                        c.artist.clone()
                    };
                    ui.label(TypeRole::TitleMedium.style().rich(sub, s.on_surface_variant));
                });
                detail_skeleton(ui, c.total_tracks.unwrap_or(6).clamp(3, 8) as usize);
                None
            });
        }
        return with_bar(ui, "", pages, |ui, _| {
            ui.add(LoadingIndicator::new());
            None
        });
    };
    // The album was deleted (or its last track): nothing left to show, go
    // back like ← does.
    // Once: the page may still be drawn while the transition runs.
    let left = Id::new(("release-left-empty", id));
    if r.tracks.is_empty() {
        if !ui.ctx().data(|d| d.get_temp::<bool>(left).unwrap_or(false)) {
            ui.ctx().data_mut(|d| d.insert_temp(left, true));
            pages.go_back = true;
        }
    } else {
        ui.ctx().data_mut(|d| d.remove::<bool>(left));
    }
    with_bar(ui, &r.card.title, pages, |ui, pages| release_body(ui, r, state, pages, out).nav)
}

/// An album's page under its bar: the header, the actions and the list.
fn release_body(ui: &mut Ui, r: &ReleaseDetail, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> HeaderOut {
    let id = r.card.id;
    let c = &r.card;
    // An album only some songs of which are the user's: «Мои треки» (its
    // lines are those songs) or «Весь альбом» (every place, the versions of
    // its songs the user did not choose as a group of their own), as it
    // opens or as switched here.
    let whole = r.partial && widgets::visit_whole(ui.ctx(), id).unwrap_or(r.open_whole);
    let mine = r.partial && !whole;
    let (lines, versions_at) = if mine { (r.mine_lines(), None) } else { r.all_lines() };
    let shown: Vec<usize> = lines
        .iter()
        .filter_map(|l| match *l {
            ReleaseLine::Track(i) => Some(i),
            ReleaseLine::Hole { .. } => None,
        })
        .collect();
    // One line per place shown; the counts are theirs. A temporary copy
    // (saved from a stream) is not a download: it counts as lacking.
    let n = lines.len() as u32;
    let local = shown.iter().filter(|&&i| r.tracks[i].is_downloaded() && !r.tracks[i].temporary).count() as u32;
    let lacking = n.saturating_sub(local);
    let length: Duration = if mine { shown.iter().filter_map(|&i| r.tracks[i].duration).sum() } else { r.total_duration };
    let head = ReleaseHeader {
        card: c,
        released: r.released,
        album_date: state.prefs.album_date,
        count: n,
        local,
        counts: !(r.partial && whole),
        total: length,
        facts: r.label.iter().chain(&r.quality).map(String::as_str).collect(),
    };
    let drawn = release_header(ui, &head);
    let mut nav = drawn.nav;
    ui.add_space(16.0);

    // Actions: standard button group, "Слушать" is the only filled button.
    // «Весь альбом» of an album only some songs of which are the user's
    // lacks nothing; such an album can be added to the library whole.
    let missing = lacking > 0 && !(r.partial && whole);
    let add_whole = r.partial;
    let query = format!("{} {}", c.artist, c.title);
    let index = widgets::WishIndex::of(ui.ctx(), &state.downloads.wishlist);
    // The album's «Хочу скачать» item, if it is on its way; of the
    // user's songs of an album only some of which are theirs, the item
    // of one of them without a file.
    let wish = if mine {
        shown
            .iter()
            .filter(|&&i| !r.tracks[i].is_downloaded() || r.tracks[i].temporary)
            .find_map(|&i| index.of_track(Some(r.tracks[i].id), None))
    } else {
        index.of_release(id)
    };
    let (dl_label, counts) = match wish {
        Some(nikgob_view::WishlistStatus::Downloading) => (i18n::detail().dl_downloading, false),
        Some(nikgob_view::WishlistStatus::New | nikgob_view::WishlistStatus::Searching | nikgob_view::WishlistStatus::Confirm)
            if !state.prefs.prowlarr_configured =>
        {
            (i18n::detail().dl_wait_torrents, false)
        }
        Some(nikgob_view::WishlistStatus::New | nikgob_view::WishlistStatus::Searching | nikgob_view::WishlistStatus::Confirm) => {
            (i18n::detail().dl_in_queue, false)
        }
        Some(nikgob_view::WishlistStatus::NoTorrent | nikgob_view::WishlistStatus::Failed) => (i18n::detail().dl_not_found, false),
        // A narrow page keeps the row on one line (the menu says more).
        _ if ui.available_width() < 640.0 => (i18n::menus().download, true),
        _ => (i18n::menus().download_missing, true),
    };
    // «Скачать недостающие · 1»: as many as the list shows without a file.
    let dl_label = if counts { format!("{dl_label} · {lacking}") } else { dl_label.to_owned() };
    let mut members: Vec<Member> = vec![
        Button::new(i18n::common().play).icon(Icon::PlayArrow).size(Size::M).style(Style::Filled).into(),
        widgets::shuffle_member(ui),
    ];
    // By hand, through the indexer: only with a torrent source set up
    // (a search for the whole album: not of the user's songs alone).
    let torrents = state.prefs.prowlarr_configured && !mine;
    let has_unlocal = shown.iter().any(|&i| !r.tracks[i].is_downloaded());
    let can_save_yt = missing && has_unlocal && super::youtube_available(state);
    if add_whole {
        let label = if ui.available_width() < 640.0 { i18n::common().add } else { i18n::menus().add_album };
        members.push(Button::new(label).icon(Icon::LibraryMusic).size(Size::M).style(Style::Tonal).into());
    }
    #[derive(Clone, Copy)]
    enum RelDlAct {
        SaveYoutube,
        PickRelease,
        ReplaceFlac,
    }
    let mut dl_acts = Vec::new();
    if missing && (torrents || can_save_yt) {
        let mut split = SplitButton::new("rel-download", &dl_label)
            .icon(Icon::Download)
            .size(Size::M)
            .style(Style::Tonal);
        if can_save_yt {
            split = split.item(MenuItem::new(i18n::downloads().save_from_youtube).icon(Icon::Download));
            dl_acts.push(RelDlAct::SaveYoutube);
        }
        if torrents {
            split = split
                .item(MenuItem::new(i18n::menus().pick_release).icon(Icon::Search))
                .item(MenuItem::new(i18n::detail().replace_flac).icon(Icon::Search));
            dl_acts.push(RelDlAct::PickRelease);
            dl_acts.push(RelDlAct::ReplaceFlac);
        }
        members.push(split.into());
    } else if missing {
        members.push(Button::new(&dl_label).icon(Icon::Download).size(Size::M).style(Style::Tonal).into());
    }
    members.push(
        IconButton::new(Icon::Favorite).size(Size::M).style(Style::Tonal).selected(r.liked).tooltip(widgets::album_like_label(r.liked)).into(),
    );
    members.push(IconButton::new(Icon::MoreVert).size(Size::M).style(Style::Tonal).tooltip(i18n::common().more).into());
    let row = ButtonRow::new("rel-actions", Size::M).show(ui, members);
    let resp = &row.responses;
    let play = |shuffle: bool| page_play(id, r.partial, whole, shuffle);
    if resp[0].clicked() {
        out.push(play(false));
    }
    if resp[1].clicked() {
        out.push(play(true));
    }
    let at = 2 + usize::from(add_whole);
    if add_whole && resp[2].clicked() {
        out.push(Command::AddWholeAlbum { id, on: true });
    }
    let off = usize::from(add_whole) + usize::from(missing);
    // «Скачать недостающие»: one album item of «Хочу скачать» (it picks
    // the release and the files itself), of the user's songs an item
    // each; once on its way, the button opens it. By hand: the torrent
    // search view.
    if missing && resp[at].clicked() {
        match wish {
            Some(nikgob_view::WishlistStatus::Waiting | nikgob_view::WishlistStatus::Dismissed) | None => {
                out.push(Command::DownloadRelease(id));
            }
            Some(_) => nav = Some(Route::Downloads(nikgob_view::DownloadsTab::Wishlist)),
        }
    }
    if let Some((i, k)) = row.picked
        && i == at
        && let Some(act) = dl_acts.get(k).copied()
    {
        match act {
            RelDlAct::SaveYoutube => out.push(Command::SaveReleaseFromYoutube(id)),
            RelDlAct::PickRelease => out.push(Command::SearchTorrents(query.clone())),
            RelDlAct::ReplaceFlac => out.push(Command::SearchTorrents(format!("{query} FLAC"))),
        }
    }
    if resp[2 + off].clicked() {
        out.push(Command::Like(LikeTarget::Release(id), !r.liked));
    }
    let more = &resp[3 + off];
    if !crate::components::Menu::attach_idle(more, "rel-more") {
        // The same actions as the album's right-click menu
        // ([`widgets::release_rows`]), less the buttons left of it; and
        // what the album opens on, and an album added whole back to the
        // user's songs.
        let mut rows = widgets::release_rows(c, true);
        // «Слушать» of «Весь альбом» already plays it whole.
        if whole {
            rows.retain(|x| !matches!(x, widgets::Row::Item(widgets::ReleaseAct::PlayWhole, _)));
        }
        if r.added_whole {
            let at = rows.iter().position(|x| matches!(x, widgets::Row::Item(widgets::ReleaseAct::Playlist, _))).map_or(rows.len(), |p| p + 1);
            rows.insert(at, widgets::Row::Item(widgets::ReleaseAct::KeepMine, MenuItem::new(i18n::menus().keep_mine).icon(Icon::LibraryMusic)));
        }
        #[derive(Clone, Copy)]
        enum MoreAct {
            Release(widgets::ReleaseAct),
            SaveYoutube,
        }
        let mut more_rows: Vec<widgets::Row<MoreAct>> = rows.into_iter().map(|r| r.map(&mut MoreAct::Release)).collect();
        if can_save_yt {
            let at = more_rows
                .iter()
                .position(|x| matches!(x, widgets::Row::Item(MoreAct::Release(widgets::ReleaseAct::Trash), _)))
                .map(|p| if p > 0 && matches!(more_rows[p - 1], widgets::Row::Divider) { p - 1 } else { p })
                .unwrap_or(more_rows.len());
            let needs_div = at > 0
                && matches!(
                    more_rows[at - 1],
                    widgets::Row::Item(MoreAct::Release(widgets::ReleaseAct::RefreshCover | widgets::ReleaseAct::Share), _)
                );
            if needs_div {
                more_rows.insert(at, widgets::Row::Divider);
                more_rows.insert(
                    at + 1,
                    widgets::Row::Item(MoreAct::SaveYoutube, MenuItem::new(i18n::downloads().save_from_youtube).icon(Icon::Download)),
                );
            } else {
                more_rows.insert(
                    at,
                    widgets::Row::Item(MoreAct::SaveYoutube, MenuItem::new(i18n::downloads().save_from_youtube).icon(Icon::Download)),
                );
            }
        }
        let (menu, acts) = widgets::menu_of("rel-more", more_rows);
        match menu.attach(more).and_then(|i| acts.get(i).copied()) {
            Some(MoreAct::SaveYoutube) => out.push(Command::SaveReleaseFromYoutube(id)),
            Some(MoreAct::Release(widgets::ReleaseAct::Playlist)) => {
                pages.pending_add = Some(shown.iter().map(|&i| r.tracks[i].id).collect());
                pages.pending_add_anchor = Some(more.rect);
            }
            Some(MoreAct::Release(a)) => {
                if let Some(r) = widgets::release_apply(ui.ctx(), a, c, out) {
                    nav = Some(r);
                }
            }
            None => {}
        }
    }
    ui.add_space(16.0);
    // «Мои треки · 2 │ Весь альбом · 9».
    if r.partial {
        let all = r.all_lines().0.len();
        let labels = [i18n::detail::fmt_my_tracks(r.mine_lines().len()), i18n::detail::fmt_whole_album(all)];
        let labels = [labels[0].as_str(), labels[1].as_str()];
        if let Some(i) = ConnectedGroup::new(("rel-view-group", id), &labels).show(ui, usize::from(whole)) {
            widgets::show_whole(ui.ctx(), id, i == 1);
        }
        ui.add_space(16.0);
    }
    // «Не скачано · 1»: only the lines without a file (the album has
    // some files; with none every line is one).
    let only_key = Id::new(("rel-only-missing", id));
    let mut only = ui.ctx().data(|d| d.get_temp::<bool>(only_key).unwrap_or(false));
    if local > 0 && missing {
        let chip = FilterChip::new(i18n::detail::fmt_not_downloaded(lacking), only).id_salt("rel-only-missing");
        if ui.add(chip).clicked() {
            only = !only;
            ui.ctx().data_mut(|d| d.insert_temp(only_key, only));
        }
        ui.add_space(8.0);
    } else {
        only = false;
    }
    let versions_at = versions_at.filter(|_| !only);
    let lines: Vec<ReleaseLine> = if only {
        lines
            .into_iter()
            .filter(|l| match *l {
                ReleaseLine::Track(i) => !r.tracks[i].is_downloaded() || r.tracks[i].temporary,
                ReleaseLine::Hole { .. } => true,
            })
            .collect()
    } else {
        lines
    };
    // The songs it lacks (from a service's tracklist): quieter, «стрим»;
    // a place no track has: «Трек 7 · нет файла». «Весь альбом» of an
    // album only some songs of which are the user's: each song in or
    // out of their songs, a place without a track no download of its
    // own.
    let opts = TrackListOpts {
        mark_missing: true,
        lines: Some(&lines),
        album_marks: (r.partial && whole).then_some(r.marks.as_slice()),
        versions_at,
        versions_on: r.versions_on,
        no_hole_download: r.partial,
        ..Default::default()
    };
    let from = if r.partial { PlayFrom::ReleaseAs(id, whole) } else { PlayFrom::Release(id) };
    let nav = widgets::track_list_ext(ui, "release", &r.tracks, Lead::Number, &from, opts, state, pages, out).or(nav);
    HeaderOut { nav, date: drawn.date }
}

/// What «Слушать» (`shuffle`: «Перемешать») of an album's page plays: what
/// the page shows. Of an album only some songs of which are the user's
/// (`partial`), «Весь альбом» (`whole`) plays all of it, «Мои треки»
/// their songs.
fn page_play(id: nikgob_view::ReleaseId, partial: bool, whole: bool, shuffle: bool) -> Command {
    match (partial, whole) {
        (false, _) => Command::PlayRelease { id, start: None, shuffle },
        (true, true) => Command::PlayReleaseWhole { id, start: None, shuffle },
        (true, false) => Command::PlayReleaseMine { id, start: None, shuffle },
    }
}

pub fn artist(
    ui: &mut Ui,
    id: ArtistId,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = state.prefs.resolved_locale();
    let det = i18n::detail_in(loc);
    let Some(a) = state.artist.as_ref().filter(|a| a.card.id == id) else {
        if let Some(c) = preview_artist(id, state) {
            return with_bar(ui, &c.name, pages, |ui, _| {
                let size = cover_size(ui);
                header(ui, size, c.image.as_ref(), Some(c), |ui| {
                    ui.label(
                        TypeRole::LabelLarge
                            .style()
                            .rich(if c.character { det.character } else { det.artist }, s.primary),
                    );
                    if let Some(latin) = &c.latin {
                        ui.label(TypeRole::TitleMedium.style().rich(latin.as_str(), s.on_surface));
                    }
                    if c.track_count > 0 {
                        ui.label(TypeRole::TitleMedium.style().rich(i18n::tracks_count_in(loc, u64::from(c.track_count)), s.on_surface_variant));
                    }
                });
                detail_skeleton(ui, 5);
                None
            });
        }
        return with_bar(ui, "", pages, |ui, _| {
            ui.add(LoadingIndicator::new());
            None
        });
    };
    with_bar(ui, &a.card.name, pages, |ui, pages| {
        let mut nav = None;
        let size = cover_size(ui);
        header(
            ui,
            size,
            a.card.image.as_ref(),
            Some(&a.card),
            |ui| {
                ui.label(TypeRole::LabelLarge.style().rich(if a.card.character { det.character } else { det.artist }, s.primary));
                // The name in Latin letters, when its own is in a script
                // the user may not read.
                if let Some(latin) = &a.card.latin {
                    ui.label(TypeRole::TitleMedium.style().rich(latin.as_str(), s.on_surface));
                }
                let n = (a.albums.len() + a.singles_eps.len()) as u64;
                if n > 0 || (a.popular_tracks.is_empty() && a.discography.albums.is_empty()) {
                    ui.label(TypeRole::TitleMedium.style().rich(
                        i18n::detail::fmt_releases_in_library_in(loc, n),
                        s.on_surface_variant,
                    ));
                }
            },
        );
        ui.add_space(16.0);
        let has_local_tracks = a.card.track_count > 0 || !a.top_tracks.is_empty();
        let has_popular = !a.popular_tracks.is_empty();
        let has_tracks = has_local_tracks || has_popular;
        let common = i18n::common_in(loc);
        let menus = i18n::menus_in(loc);
        let row = ButtonRow::new("artist-actions", Size::M).show(
            ui,
            vec![
                Button::new(det.artist_mix).icon(Icon::PlayArrow).size(Size::M).style(Style::Filled).enabled(has_tracks).into(),
                IconButton::new(Icon::Shuffle).size(Size::M).style(Style::Tonal).tooltip(common.shuffle).enabled(has_tracks).into(),
                Button::new(det.radio).icon(Icon::Radio).size(Size::M).style(Style::Tonal).into(),
                Button::new(if a.liked { menus.in_subscriptions } else { menus.follow })
                    .icon(Icon::Favorite)
                    .size(Size::M)
                    .style(Style::Outlined)
                    .selected(a.liked)
                    .into(),
                IconButton::new(Icon::MoreVert).size(Size::M).style(Style::Tonal).tooltip(common.more).into(),
            ],
        );
        let r = &row.responses;
        if has_tracks && r[0].clicked() {
            out.push(Command::PlayArtist { id, shuffle: false });
        }
        if has_tracks && r[1].clicked() {
            out.push(Command::PlayArtist { id, shuffle: true });
        }
        // An endless queue: the artist's tracks you like most, then what
        // sounds and is listened to like them.
        if r[2].clone().on_hover_text(det.radio_tip).clicked() {
            out.push(Command::StartRadio { seed: nikgob_view::RadioSeed::Artist(id) });
        }
        if r[3].clicked() {
            out.push(Command::Like(LikeTarget::Artist(id), !a.liked));
        }
        // The same actions as the artist's right-click menu
        // ([`widgets::artist_rows`]), less the buttons left of it.
        let (menu, acts) = widgets::menu_of("artist-more", widgets::artist_rows(&a.card, true, &state.dislikes));
        if let Some(act) = menu.attach(&r[4]).and_then(|i| acts.get(i).copied()) {
            widgets::artist_apply(act, &a.card, &state.dislikes, out);
        }

        ui.add_space(widgets::SECTION_GAP);
        let showing_popular_loading = !has_popular && a.top_tracks.is_empty() && a.discography.loading;
        if has_popular {
            widgets::section_header(ui, det.popular_tracks, false);
            let picks: std::sync::Arc<[nikgob_view::SearchPick]> =
                a.popular_tracks.iter().map(nikgob_view::SearchTrack::pick).collect();
            let mixed = a.popular_tracks.iter().any(|t| matches!(t, nikgob_view::SearchTrack::Library(_)))
                && a.popular_tracks.iter().any(|t| matches!(t, nikgob_view::SearchTrack::Stream(_)));
            let context = nikgob_view::QueueOrigin::Artist(a.card.name.clone());
            for (i, track) in a.popular_tracks.iter().enumerate() {
                let row_id = format!("artist-pop-{i}");
                nav = match track {
                    nikgob_view::SearchTrack::Library(t) if mixed => popular_library_row(
                        ui,
                        &row_id,
                        t,
                        || Command::PlaySearch { tracks: picks.to_vec(), start: i, context: context.clone() },
                        state,
                        pages,
                        out,
                    ),
                    nikgob_view::SearchTrack::Library(t) => {
                        let from = PlayFrom::Search {
                            picks: std::sync::Arc::clone(&picks),
                            at: i,
                            context: context.clone(),
                        };
                        widgets::track_list(ui, &row_id, std::slice::from_ref(t), Lead::Cover, &from, state, pages, out)
                    }
                    nikgob_view::SearchTrack::Stream(t) => {
                        let from = super::streams::StreamFrom::Search {
                            picks: std::sync::Arc::clone(&picks),
                            at: i,
                            context: context.clone(),
                        };
                        super::streams::track_rows_ext(ui, &row_id, std::slice::from_ref(t), false, mixed, &from, state, pages, out)
                    }
                }
                .or(nav.take());
            }
            ui.add_space(widgets::SECTION_GAP);
        } else if !a.top_tracks.is_empty() {
            widgets::section_header(ui, det.popular_tracks, false);
            let ids = a.top_tracks.iter().map(|t| t.id).collect();
            nav = widgets::track_list(
                ui,
                "artist-top",
                &a.top_tracks,
                Lead::Cover,
                &PlayFrom::Tracks(ids, nikgob_view::QueueOrigin::Artist(a.card.name.clone())),
                state,
                pages,
                out,
            )
            .or(nav);
            ui.add_space(widgets::SECTION_GAP);
        } else if showing_popular_loading {
            widgets::section_header(ui, det.popular_tracks, false);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.add(LoadingIndicator::new().size(20.0));
                ui.label(TypeRole::BodyMedium.style().rich(det.discography_loading, s.on_surface_variant));
            });
            ui.add_space(widgets::SECTION_GAP);
        }
        widgets::edition_offers(ui, state, Some(&a.card.name), out);
        for (title, list) in [(i18n::library_in(loc).tab_albums, &a.albums), (det.singles_eps, &a.singles_eps)] {
            if list.is_empty() {
                continue;
            }
            widgets::section_header(ui, title, false);
            widgets::card_row(ui, title, |ui| {
                for r in list.iter() {
                    nav = widgets::release_card(ui, r, widgets::CARD_W, title, out).or(nav.take());
                }
            });
            ui.add_space(widgets::SECTION_GAP);
        }
        nav = discography(ui, id, &a.discography, showing_popular_loading, state, out).or(nav);
        nav
    })
}

/// In a mixed list the library badge belongs to the song even without a file.
fn popular_library_row(
    ui: &mut Ui,
    id: &str,
    t: &nikgob_view::TrackRow,
    play: impl FnOnce() -> Command,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    use nikgob_view::SourceKind;

    let s = Theme::get(ui.ctx()).scheme;
    let loc = state.prefs.resolved_locale();
    let labels = i18n::pages_in(loc);
    let menus = i18n::menus_in(loc);
    let mut supporting = t.artist.clone();
    let (mut links, mut routes) = artist_links::library_spans(&t.artists, &supporting);
    if let Some(album) = &t.album {
        let span = artist_links::append_source(&mut supporting, album);
        if let Some(release) = t.release_id {
            links.push(span);
            routes.push(Route::Release(release));
        }
    }
    let badge = i18n::detail_in(loc).badge_in_library;
    for extra in [t.clip.then_some(labels.clip), Some(badge)].into_iter().flatten() {
        if !supporting.is_empty() {
            supporting.push_str(" · ");
        }
        supporting.push_str(extra);
    }
    let current = state.player.current.as_ref().is_some_and(|c| c.id == t.id);
    let downloaded = t.is_downloaded();
    let missing = !downloaded && !matches!(t.source, Some(SourceKind::Spotify | SourceKind::Youtube));
    let mut more = None;
    let row = ListItem::new(&t.title)
        .leading(Leading::Image(t.cover.as_ref().map(Cover::uri), Icon::MusicNote))
        .supporting(supporting)
        .supporting_links(links)
        .selected(current)
        .muted(missing)
        .hover_play(!current)
        .trailing(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            more = Some(ui.add(
                IconButton::new(Icon::MoreVert).size(Size::Xs).tooltip(i18n::common_in(loc).more).id_salt(("track-more", id)),
            ));
            if !downloaded || t.temporary {
                let wish = widgets::WishIndex::of(ui.ctx(), &state.downloads.wishlist);
                if let Some(st) = wish.of_track(Some(t.id), t.release_id) {
                    if widgets::wish_mark(ui, st, state.prefs.prowlarr_configured, ("track-wish", id)).clicked() {
                        ui.ctx().data_mut(|d| d.insert_temp(Id::new(widgets::OPEN_WISHLIST), true));
                    }
                } else {
                    let dl = IconButton::new(Icon::Download).size(Size::Xs).tooltip(labels.dl_tip).id_salt(("track-dl", id));
                    if ui.add(dl).clicked() {
                        out.push(Command::DownloadTracks(vec![t.id]));
                    }
                }
            }
            let like = IconButton::new(Icon::Favorite)
                .size(Size::Xs)
                .selected(t.liked)
                .tooltip(if t.liked { menus.unlike } else { menus.like })
                .id_salt(("track-like", id));
            if ui.add(like).clicked() {
                out.push(Command::Like(LikeTarget::Track(t.id), !t.liked));
            }
            let dur = t.duration.map(common::fmt_time).unwrap_or_default();
            ui.label(TypeRole::BodyMedium.style().rich(dur, s.on_surface_variant));
            if missing {
                ui.label(TypeRole::LabelSmall.style().rich(labels.no_file, s.on_surface_variant));
            } else if t.temporary {
                ui.label(TypeRole::LabelSmall.style().rich(labels.temp_short, s.on_surface_variant))
                    .on_hover_text(labels.temporary_tip);
            }
        })
        .id_salt(("track", id, t.id))
        .show(ui);
    if current {
        let center = pos2(row.rect.left() + 16.0 + 28.0, row.rect.center().y);
        paint::container(
            ui.painter(),
            Rect::from_center_size(center, vec2(56.0, 56.0)),
            Radii::all(shape::SMALL),
            s.secondary_container.gamma_multiply(0.85),
            egui::Stroke::NONE,
        );
        Equalizer::new(("eq", id), s.on_secondary_container)
            .playing(state.player.status == nikgob_view::Status::Playing)
            .paint_at(ui, Rect::from_center_size(center, vec2(24.0, 24.0)));
    }
    if row.response.double_clicked() || row.play_clicked {
        out.push(if current { Command::TogglePlay } else { play() });
    }
    let nav = more.as_ref().and_then(|m| pages.track_menu_attach(m, t, state, out));
    let nav = pages.track_context_menu(&row.response, t, state, out).or(nav);
    row.link_clicked.and_then(|k| routes.get(k).cloned()).or(nav)
}

/// «Нет в библиотеке»: the artist's albums in the services the library has
/// no file of, as plain album cards. They play from the stream; ⬇ on hover
/// (or «Скачать» in the menu) likes the album, which puts it on the
/// wishlist. Hidden while there is nothing to show.
fn discography(
    ui: &mut Ui,
    id: ArtistId,
    d: &nikgob_view::DiscographyView,
    already_loading_above: bool,
    state: &ViewState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let loc = state.prefs.resolved_locale();
    let det = i18n::detail_in(loc);
    if d.albums.is_empty() {
        if d.loading && !already_loading_above {
            widgets::section_header(ui, det.not_in_library, false);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 10.0;
                ui.add(LoadingIndicator::new().size(24.0));
                ui.label(TypeRole::BodyMedium.style().rich(det.discography_loading, s.on_surface_variant));
            });
        } else if let Some(err) = &d.error {
            widgets::section_header(ui, det.not_in_library, false);
            ui.label(TypeRole::BodyMedium.style().rich(det.discography_error, s.on_surface));
            let trimmed = err.trim();
            if !trimmed.is_empty() && trimmed != det.discography_error {
                ui.add_space(4.0);
                ui.label(TypeRole::BodySmall.style().rich(trimmed, s.on_surface_variant));
            }
            ui.add_space(8.0);
            if ui
                .add(
                    Button::new(det.discography_retry)
                        .icon(Icon::Refresh)
                        .size(Size::S)
                        .style(Style::Tonal)
                        .id_salt("artist-discog-retry"),
                )
                .clicked()
            {
                out.push(Command::LoadDiscography(id));
            }
        }
        return None;
    }
    widgets::section_header(ui, det.not_in_library, false);
    ui.add_space(8.0);
    // Albums, then singles and EPs, then compilations (newest first each).
    let kinds: [(&str, fn(ReleaseType) -> bool); 3] = [
        (i18n::library_in(loc).tab_albums, |t| t == ReleaseType::Album),
        (det.singles_eps, |t| matches!(t, ReleaseType::Single | ReleaseType::Ep)),
        (det.compilations_other, |t| !matches!(t, ReleaseType::Album | ReleaseType::Single | ReleaseType::Ep)),
    ];
    let groups: Vec<(&str, Vec<&nikgob_view::StreamAlbumCard>)> = kinds
        .iter()
        .map(|(title, is)| (*title, d.albums.iter().filter(|a| is(a.release_type)).collect::<Vec<_>>()))
        .filter(|(_, list)| !list.is_empty())
        .collect();
    let mut nav = None;
    let titled = groups.len() > 1;
    for (title, list) in groups {
        if titled {
            ui.label(TypeRole::TitleSmall.style().rich(title, s.on_surface_variant));
            ui.add_space(4.0);
        }
        nav = widgets::grid(ui, &list, widgets::CARD_W, |_, w| crate::components::MediaCard::height(w), |ui, a, w| {
            super::streams::album_card(ui, a, w, super::streams::DISCOGRAPHY, &state.downloads.wishlist, out)
        })
        .or(nav);
        ui.add_space(8.0);
    }
    nav
}

/// State of the playlist edit dialog.
#[derive(Clone, Default)]
struct EditState {
    open: bool,
    shown: bool,
    name: String,
    cover: Option<PathBuf>,
    /// Cover mode picked in the dialog (`None` = as it was).
    mode: Option<PlaylistCoverMode>,
}

/// Debounce delay before sending [`Command::SearchPlaylistTracks`] while typing.
const ADD_SEARCH_DEBOUNCE_S: f64 = 0.220;

/// State of the "Добавить треки" dialog.
#[derive(Clone, Default)]
struct AddState {
    open: bool,
    shown: bool,
    query: String,
    /// Trimmed query awaiting the debounce interval before dispatch.
    pending_query: Option<String>,
    /// `ctx.input(|i| i.time)` when `query` last changed.
    changed_at: Option<f64>,
    /// Last trimmed query dispatched through [`Command::SearchPlaylistTracks`].
    sent_query: String,
    added: Vec<TrackId>,
}

fn get<T: Clone + Default + Send + Sync + 'static>(ctx: &Context, key: Id) -> T {
    ctx.data(|d| d.get_temp::<T>(key)).unwrap_or_default()
}

fn put<T: Clone + Send + Sync + 'static>(ctx: &Context, key: Id, v: T) {
    ctx.data_mut(|d| d.insert_temp(key, v));
}

/// Name and cover of a playlist.
fn edit_dialog(ctx: &Context, p: &PlaylistDetail, out: &mut Vec<Command>) {
    let key = Id::new(("pl-edit", p.card.id));
    let st: EditState = get(ctx, key);
    let s = Theme::get(ctx).scheme;
    let (mut open, mut shown, mut name, mut cover, mut mode) = (st.open, st.shown, st.name, st.cover, st.mode);
    let valid = !name.trim().is_empty();
    let mut submitted = false;
    let current = p.card.cover.clone();
    let cover_pick_key = key.with("cover-pick");
    if open {
        if let Some(path) = super::dialogs::take_picked_file(ctx, cover_pick_key) {
            cover = Some(path);
            mode = Some(PlaylistCoverMode::Custom);
        }
    } else {
        let _ = super::dialogs::take_picked_file(ctx, cover_pick_key);
    }
    let res = Dialog::new(("pl-edit-dialog", p.card.id), i18n::detail().edit_dialog)
        .action(i18n::common().cancel)
        .action_with(DialogAction::new(i18n::common().save).enabled(valid))
        .show_with(ctx, &mut open, |ui| {
            ui.add_space(24.0);
            ui.horizontal(|ui| {
                let (r, _) = ui.allocate_exact_size(vec2(96.0, 96.0), Sense::hover());
                let shown_cover = match &cover {
                    Some(path) => Some(Cover { path: path.clone(), seed: None, ambient: None }),
                    None => current.clone(),
                };
                common::cover(ui, shown_cover.as_ref(), r, shape::MEDIUM);
                ui.add_space(16.0);
                ui.vertical(|ui| {
                    // Smart: a collage with 4+ albums, else the most common
                    // album cover, else a gradient.
                    let cur = mode.unwrap_or(p.card.cover_mode);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        for (m, label, tip) in [
                            (PlaylistCoverMode::Smart, i18n::detail().cover_auto, i18n::detail().cover_auto_tip),
                            (PlaylistCoverMode::Collage, i18n::detail().cover_collage, i18n::detail().cover_collage_tip),
                        ] {
                            if ui
                                .add(FilterChip::new(label, cur == m && cover.is_none()).id_salt(("pl-cover-mode", label)))
                                .on_hover_text(tip)
                                .clicked()
                            {
                                mode = Some(m);
                                cover = None;
                            }
                        }
                    });
                    ui.add_space(8.0);
                    if ui
                        .add(
                            Button::new(i18n::detail().own_image)
                                .icon(Icon::Edit)
                                .style(Style::Tonal)
                                .selected(cover.is_some() || (mode.is_none() && cur == PlaylistCoverMode::Custom))
                                .id_salt("pick-cover"),
                        )
                        .clicked()
                    {
                        super::dialogs::pick_file_into(ctx, cover_pick_key, |dialog| {
                            dialog
                                .set_title(i18n::detail().cover_dialog_title)
                                .add_filter(
                                    i18n::detail().images_filter,
                                    &["jpg", "jpeg", "png", "webp"],
                                )
                        });
                    }
                    if let Some(f) = cover.as_ref().and_then(|c| c.file_name()) {
                        ui.add_space(4.0);
                        ui.label(TypeRole::BodySmall.style().rich(f.to_string_lossy(), s.on_surface_variant));
                    }
                });
            });
            ui.add_space(24.0);
            let mut field = TextField::new(&mut name, i18n::detail().name_label)
                .outlined()
                .request_focus(!shown)
                .id_salt("pl-name");
            if !crate::glass::on(ui.ctx()) {
                field = field.background(s.surface_container_high);
            }
            submitted = field.show(ui).submitted;
            shown = true;
        });
    let save = res.action == Some(1) || (submitted && valid && open);
    if save {
        if name.trim() != p.card.name {
            out.push(Command::RenamePlaylist(p.card.id, name.trim().to_owned()));
        }
        if let Some(path) = cover.take() {
            out.push(Command::SetPlaylistCover(p.card.id, path));
            out.push(Command::LoadPlaylist(p.card.id));
        } else if let Some(m) = mode.take()
            && m != PlaylistCoverMode::Custom
            && m != p.card.cover_mode
        {
            out.push(Command::SetPlaylistCoverMode(p.card.id, m));
        }
        open = false;
    }
    if !open {
        shown = false;
        mode = None;
    }
    put(ctx, key, EditState { open, shown, name, cover, mode });
}

/// Search the library and add tracks to the playlist.
fn add_dialog(ctx: &Context, p: &PlaylistDetail, state: &ViewState, out: &mut Vec<Command>) {
    let key = Id::new(("pl-add", p.card.id));
    let st: AddState = get(ctx, key);
    let s = Theme::get(ctx).scheme;
    let now = ctx.input(|i| i.time);
    let (
        mut open,
        mut shown,
        mut query,
        mut pending_query,
        mut changed_at,
        mut sent_query,
        mut added,
    ) = (
        st.open,
        st.shown,
        st.query,
        st.pending_query,
        st.changed_at,
        st.sent_query,
        st.added,
    );
    let mut dispatch_now: Option<String> = None;
    Dialog::new(("pl-add-dialog", p.card.id), i18n::detail().add_tracks)
        .action(i18n::common().done)
        .show_with(ctx, &mut open, |ui| {
            ui.add_space(24.0);
            let mut field = TextField::new(&mut query, i18n::detail().add_search)
                .outlined()
                .leading_icon(Icon::Search)
                .request_focus(!shown)
                .id_salt("pl-add-q");
            if !crate::glass::on(ui.ctx()) {
                field = field.background(s.surface_container_high);
            }
            let o = field.show(ui);
            shown = true;
            if o.response.changed() {
                let trimmed = query.trim().to_owned();
                if trimmed.is_empty() {
                    pending_query = None;
                    changed_at = None;
                    if !sent_query.is_empty() {
                        dispatch_now = Some(String::new());
                    }
                } else {
                    pending_query = Some(trimmed);
                    changed_at = Some(now);
                    ctx.request_repaint_after(Duration::from_millis(220));
                }
            }
            if o.submitted {
                let trimmed = query.trim().to_owned();
                pending_query = None;
                changed_at = None;
                if trimmed != sent_query {
                    dispatch_now = Some(trimmed);
                }
            }
            ui.add_space(8.0);
            let q = query.trim();
            if q.is_empty() {
                ui.label(TypeRole::BodyMedium.style().rich(i18n::detail().add_hint, s.on_surface_variant));
            } else if pending_query.is_some()
                || state.playlist_search.searching
                || state.playlist_search.query.trim() != q
            {
                ui.add(LoadingIndicator::new());
            } else if state.playlist_search.tracks.is_empty() {
                ui.label(TypeRole::BodyMedium.style().rich(i18n::detail().add_empty, s.on_surface_variant));
            } else {
                egui::ScrollArea::vertical().max_height(320.0).auto_shrink([false, true]).show(ui, |ui| {
                    for t in state.playlist_search.tracks.iter().take(50) {
                        let have = added.contains(&t.id) || p.tracks.iter().any(|x| x.id == t.id);
                        let mut add = false;
                        ListItem::new(&t.title)
                            .supporting(match &t.album {
                                Some(a) => format!("{} · {a}", t.artist),
                                None => t.artist.clone(),
                            })
                            .leading(crate::components::Leading::Image(t.cover.as_ref().map(|c| c.uri()), Icon::MusicNote))
                            .trailing(|ui| {
                                add = ui
                                    .add(
                                        IconButton::new(if have { Icon::Check } else { Icon::Add })
                                            .size(Size::S)
                                            .style(Style::Tonal)
                                            .enabled(!have)
                                            .tooltip(if have { i18n::detail().already_in } else { i18n::common().add })
                                            .id_salt(("pl-add-btn", t.id)),
                                    )
                                    .clicked();
                            })
                            .id_salt(("pl-add-row", t.id))
                            .show(ui);
                        if add {
                            out.push(Command::AddToPlaylist(p.card.id, vec![t.id]));
                            out.push(Command::LoadPlaylist(p.card.id));
                            added.push(t.id);
                        }
                    }
                });
            }
        });
    if open {
        if dispatch_now.is_none()
            && let (Some(pending), Some(at)) = (pending_query.as_ref(), changed_at)
        {
            let elapsed = (now - at).max(0.0);
            if elapsed + 1e-6 >= ADD_SEARCH_DEBOUNCE_S {
                if *pending != sent_query {
                    dispatch_now = Some(pending.clone());
                }
                pending_query = None;
                changed_at = None;
            } else {
                ctx.request_repaint_after(Duration::from_secs_f64((ADD_SEARCH_DEBOUNCE_S - elapsed).max(0.016)));
            }
        }
        if let Some(q) = dispatch_now {
            sent_query = q.clone();
            out.push(Command::SearchPlaylistTracks(q));
        }
    } else {
        if !sent_query.is_empty() {
            out.push(Command::SearchPlaylistTracks(String::new()));
            sent_query.clear();
        }
        pending_query = None;
        changed_at = None;
        shown = false;
    }
    put(
        ctx,
        key,
        AddState {
            open,
            shown,
            query,
            pending_query,
            changed_at,
            sent_query,
            added,
        },
    );
}

pub fn playlist(
    ui: &mut Ui,
    id: PlaylistId,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    let Some(p) = state.playlist.as_ref().filter(|p| p.card.id == id) else {
        if let Some(c) = preview_playlist(id, state) {
            return with_bar(ui, c.display_name(), pages, |ui, _| {
                let size = cover_size(ui);
                header(ui, size, c.cover.as_ref(), None, |ui| {
                    ui.label(TypeRole::LabelLarge.style().rich(i18n::detail().playlist_kicker, s.primary));
                    if c.track_count > 0 {
                        ui.label(
                            TypeRole::TitleMedium
                                .style()
                                .rich(i18n::tracks_count(u64::from(c.track_count)), s.on_surface_variant),
                        );
                    }
                });
                detail_skeleton(ui, c.track_count.clamp(3, 8) as usize);
                None
            });
        }
        return with_bar(ui, "", pages, |ui, _| {
            ui.add(LoadingIndicator::new());
            None
        });
    };
    let liked = id == LIKED_PLAYLIST;
    let ctx = ui.ctx().clone();
    let (edit_key, add_key) = (Id::new(("pl-edit", id)), Id::new(("pl-add", id)));
    let nav = with_bar(ui, p.card.display_name(), pages, |ui, pages| {
        let size = cover_size(ui);
        header(ui, size, p.card.cover.as_ref(), None, |ui| {
            ui.label(TypeRole::LabelLarge.style().rich(i18n::detail().playlist_kicker, s.primary));
            let n = p.tracks.len() as u64;
            ui.label(TypeRole::TitleMedium.style().rich(
                format!("{} · {}", i18n::tracks_count(n), i18n::fmt_total(p.total_duration)),
                s.on_surface_variant,
            ));
            if let Some(l) = &p.sync {
                ui.add_space(8.0);
                let mode = widgets::sync_state_label(l.mode);
                // Which service it follows and how, in words (the modes are
                // in ⋮), then a small status: running, failed, or when.
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    let when = if l.syncing {
                        i18n::pages().syncing.to_owned()
                    } else {
                        l.synced.as_ref().map_or_else(String::new, |t| i18n::pages::fmt_synced(t))
                    };
                    let mut line = format!("{} · {mode}", l.remote.service.display_name());
                    if !when.is_empty() && l.error.is_none() {
                        line = format!("{line} · {when}");
                    }
                    ui.label(TypeRole::BodyMedium.style().rich(line, s.on_surface_variant))
                        .on_hover_text(i18n::pages().sync_link_tip);
                    if l.syncing {
                        ui.add(LoadingIndicator::new().size(20.0));
                    }
                });
                if let Some(e) = &l.error {
                    ui.label(TypeRole::BodySmall.style().rich(e, s.on_surface_variant));
                }
            }
        });
        ui.add_space(16.0);
        // «Слушать», «Перемешать», «Добавить треки», ⋮ — on one line:
        // short of room «Добавить треки», then «Слушать», become icons.
        let (compact_add, compact_play) = action_room(ui, !liked);
        let mut members: Vec<Member> = vec![
            if compact_play {
                IconButton::new(Icon::PlayArrow).size(Size::M).style(Style::Filled).tooltip(i18n::common().play).into()
            } else {
                Button::new(i18n::common().play).icon(Icon::PlayArrow).size(Size::M).style(Style::Filled).into()
            },
            widgets::shuffle_member(ui),
        ];
        if !liked {
            members.push(if compact_add {
                IconButton::new(Icon::Add).size(Size::M).style(Style::Outlined).tooltip(i18n::detail().add_tracks).into()
            } else {
                Button::new(i18n::detail().add_tracks).icon(Icon::Add).size(Size::M).style(Style::Outlined).into()
            });
        }
        members.push(IconButton::new(Icon::MoreVert).size(Size::M).style(Style::Tonal).tooltip(i18n::common().more).into());
        let row = ButtonRow::new(("pl-actions", id), Size::M).show(ui, members);
        let r = &row.responses;
        if r[0].clicked() {
            out.push(Command::PlayPlaylist { id, start: None, shuffle: false });
        }
        if r[1].clicked() {
            out.push(Command::PlayPlaylist { id, start: None, shuffle: true });
        }
        if !liked && r[2].clicked() {
            put(ui.ctx(), add_key, AddState { open: true, ..get(ui.ctx(), add_key) });
        }
        // The same actions as the playlist's right-click menu
        // ([`widgets::playlist_rows`]), less «Слушать» and «Перемешать»
        // (the buttons left of it).
        {
            let more = &r[r.len() - 1];
            let has_missing = p.tracks.iter().any(|t| !t.has_local || t.temporary);
            let of = widgets::PlaylistMenuOf {
                on_page: true,
                editable: !liked,
                sync: p.sync.as_ref().map(|l| (l.remote.service.display_name(), l.mode)),
                can_link: !liked && p.sync.is_none(),
            };
            let (menu, acts) = widgets::menu_of("pl-more", widgets::playlist_rows_download(of, has_missing));
            match menu.attach(more).and_then(|i| acts.get(i).copied()) {
                Some(widgets::PlaylistAct::Edit) => put(
                    ui.ctx(),
                    edit_key,
                    EditState { open: true, shown: false, name: p.card.name.clone(), cover: None, mode: None },
                ),
                Some(widgets::PlaylistAct::Delete) => pages.confirm_delete = Some(id),
                // Made in a service at once: asked first.
                Some(widgets::PlaylistAct::Link) => pages.confirm_link = Some(id),
                Some(a) => out.extend(widgets::playlist_command(a, id)),
                None => {}
            }
        }
        ui.add_space(16.0);
        if state.prefs.library_only_downloaded
            && !state.network_offline
            && p.tracks.iter().any(|t| !t.has_local || t.temporary)
        {
            if ui
                .add(
                    crate::components::FilterChip::new(i18n::home_recs().only_downloaded, true)
                        .id_salt(("pl-dl-only", id)),
                )
                .clicked()
            {
                out.push(Command::SetPref(nikgob_view::PrefPatch::LibraryOnlyDownloaded(false)));
            }
            ui.add_space(12.0);
        }
        if p.tracks.is_empty() {
            widgets::empty_state(
                ui,
                Icon::QueueMusic,
                i18n::detail().playlist_empty,
                "",
                None,
            );
            return None;
        }
        let opts = TrackListOpts { playlist: Some(id), reorder: !liked, ..Default::default() };
        widgets::track_list_ext(ui, "playlist", &p.tracks, Lead::Cover, &PlayFrom::Playlist(id), opts, state, pages, out)
    });
    if !liked {
        edit_dialog(&ctx, p, out);
        add_dialog(&ctx, p, state, out);
    }
    nav
}

/// Whether a playlist's actions fit on one line only with «Добавить
/// треки» (`add`: the playlist has it), then «Слушать» too, as icons:
/// (`add` as an icon, «Слушать» as an icon).
fn action_room(ui: &Ui, add: bool) -> (bool, bool) {
    let avail = ui.available_width();
    let gap = Size::M.group_gap();
    let icon = IconButton::new(Icon::MoreVert).size(Size::M).natural_width();
    // «Перемешать» is an icon below 640 already ([`widgets::shuffle_member`]).
    let shuffle = if avail < 640.0 { icon } else { Button::new(i18n::common().shuffle).icon(Icon::Shuffle).size(Size::M).natural_width(ui) };
    let play = Button::new(i18n::common().play).icon(Icon::PlayArrow).size(Size::M).natural_width(ui);
    let add_w = Button::new(i18n::detail().add_tracks).icon(Icon::Add).size(Size::M).natural_width(ui);
    let n = if add { 4.0 } else { 3.0 };
    // «Слушать», «Перемешать» and ⋮ (and «Добавить треки»).
    let need = |play: f32, add_w: f32| play + shuffle + icon + if add { add_w } else { 0.0 } + gap * (n - 1.0);
    if need(play, add_w) <= avail {
        (false, false)
    } else if need(play, icon) <= avail {
        (true, false)
    } else {
        (true, true)
    }
}

/// A mix's page ([`Route::Mix`]), laid out like a playlist's: the mosaic
/// of the card, «МИКС», its artists, how many songs and how long, then
/// «Слушать», «Перемешать» and the card's ⋮, and its songs, a click on one
/// playing the mix from it. A mix no longer offered (the day's lineup
/// changed, it was left out) says so.
pub fn mix(
    ui: &mut Ui,
    key: MixKey,
    world: Option<&str>,
    state: &ViewState,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Option<Route> {
    let s = Theme::get(ui.ctx()).scheme;
    // A world's mix is of the world on its page: one left since (through
    // the history) is loaded again.
    let asked = Id::new(("mix-world-asked", world));
    let lanes = match world {
        None => Some(state.home.lanes.as_slice()),
        Some(w) => state.world.as_ref().filter(|v| v.world.key == w).map(|v| v.mixes.as_slice()),
    };
    let Some(lanes) = lanes else {
        const WORLD_LOAD_GRACE_S: f64 = 3.0;
        let now = ui.ctx().input(|i| i.time);
        let asked_at: Option<f64> = ui.ctx().data(|d| d.get_temp(asked));
        let since = match asked_at {
            Some(t) => t,
            None => {
                if let Some(w) = world {
                    ui.ctx().data_mut(|d| d.insert_temp(asked, now));
                    out.push(Command::LoadWorld(w.to_owned()));
                }
                now
            }
        };
        if world.is_some() && now - since < WORLD_LOAD_GRACE_S {
            return with_bar(ui, "", pages, |ui, _| {
                ui.add(LoadingIndicator::new());
                None
            });
        }
        return mix_gone(ui, key, world, state, pages);
    };
    ui.ctx().data_mut(|d| d.remove::<f64>(asked));
    let Some(l) = lanes.iter().find(|l| l.key == key) else {
        return mix_gone(ui, key, world, state, pages);
    };
    let local_only = state.prefs.mixes_downloaded_only;
    let with_new = world.is_none() && state.prefs.mixes_with_new && !local_only;
    let can_blend = world.is_none() && l.blend_base.is_some_and(|b| state.home.blend_profiles.iter().any(|p| p.key != b));
    let mix_title = l.title.as_str();
    let nav = with_bar(ui, mix_title, pages, |ui, pages| {
        let mut nav = None;
        let size = cover_size(ui);
        // The card's mosaic, «С новым» with a new song's cover fourth.
        let mut covers: Vec<String> = l.covers.iter().map(Cover::uri).collect();
        if with_new && let Some(c) = &l.new_cover {
            covers.truncate(3);
            if covers.len() == 3 {
                covers.push(c.uri());
            }
        }
        // «С новым»: the new songs it plays are its rows too.
        let new_rows: &[nikgob_view::StreamTrackRow] = if with_new { &l.new_tracks } else { &[] };
        let n = (l.tracks.len() + new_rows.len()) as u64;
        let total: std::time::Duration = l.tracks.iter().filter_map(|t| t.duration).chain(new_rows.iter().filter_map(|t| t.duration)).sum();
        header_with(
            ui,
            size,
            |ui, rect| super::cards::mosaic(ui, rect, &covers, shape::EXTRA_LARGE, 2.0, 1.0),
            |ui| {
                ui.label(TypeRole::LabelLarge.style().rich(i18n::detail().mix_kicker, s.primary));
                // A name too long for the bar's one line is said whole here.
                let bar = TypeRole::DisplaySmall.style().job(mix_title, s.on_surface);
                let bar_w = crate::typography::layout(ui.painter(), bar).size().x;
                if bar_w > ui.ctx().content_rect().width() - size - 160.0 {
                    ui.label(TypeRole::HeadlineSmall.style().rich(mix_title, s.on_surface));
                }
                let tail = format!("{} · {}", i18n::tracks_count(n), i18n::fmt_total(total));
                let width = ui.available_width();
                let role = TypeRole::TitleMedium.style();
                let fits = |t: &str| {
                    let mut job = egui::text::LayoutJob::single_section(format!("{t} · {tail}"), role.text_format(s.on_surface));
                    job.wrap.max_width = width;
                    crate::typography::layout(ui.painter(), job).rows.len() <= 2
                };
                let new: &[String] = if with_new { &l.new_artists } else { &[] };
                let artists = super::cards::names_line(&fits, &l.artists, new);
                let line = if artists.is_empty() { tail } else { format!("{artists} · {tail}") };
                ui.label(role.rich(line, s.on_surface_variant));
            },
        );
        ui.add_space(16.0);
        let members: Vec<Member> = vec![
            Button::new(i18n::common().play).icon(Icon::PlayArrow).size(Size::M).style(Style::Filled).into(),
            widgets::shuffle_member(ui),
            IconButton::new(Icon::MoreVert).size(Size::M).style(Style::Tonal).tooltip(i18n::common().more).into(),
        ];
        let row = ButtonRow::new("mix-actions", Size::M).show(ui, members);
        let r = &row.responses;
        if r[0].clicked() {
            out.push(Command::PlayMix { id: l.id() });
        }
        if r[1].clicked() {
            super::cards::mix_do(ui.ctx(), l, super::cards::MixItem::Shuffle, world, out);
        }
        let items = super::cards::mix_items(l, can_blend, false, true);
        if let Some(k) = super::cards::mix_menu(Id::new("mix-more"), l, &items).attach(&r[2]) {
            nav = super::cards::mix_do(ui.ctx(), l, items[k], world, out);
            // Left out: back to where it was offered.
            if items[k] == super::cards::MixItem::Hide {
                pages.go_back = true;
            }
        }
        ui.add_space(16.0);
        if l.tracks.is_empty() && new_rows.is_empty() {
            let body = if local_only {
                i18n::detail().mix_empty_downloaded
            } else {
                i18n::detail().mix_empty_none
            };
            widgets::empty_state(ui, Icon::QueueMusic, i18n::detail().mix_empty, body, None);
            return nav;
        }
        let ids = l.tracks.iter().map(|t| t.id).collect();
        let origin = l.origin();
        let from = PlayFrom::Tracks(ids, origin.clone());
        let nav = widgets::track_list_ext(ui, "mix", &l.tracks, Lead::Cover, &from, TrackListOpts::default(), state, pages, out).or(nav);
        if new_rows.is_empty() {
            return nav;
        }
        // The new songs under its own, in the order they play.
        let from = super::streams::StreamFrom::Rows(origin);
        super::streams::track_rows(ui, "mix-new", new_rows, false, &from, state, pages, out).or(nav)
    });
    if world.is_none() {
        super::home::blend_sheet(ui.ctx(), state, out);
    }
    nav
}

/// The page of a mix no longer offered: why, and the way to the mixes.
fn mix_gone(ui: &mut Ui, key: MixKey, world: Option<&str>, state: &ViewState, pages: &mut PageState) -> Option<Route> {
    let hidden = state.prefs.home_hidden_mixes.iter().find(|h| h.key == key);
    let title = hidden.map_or("", |h| h.title.as_str());
    with_bar(ui, title, pages, |ui, _| {
        let (body, action, to) = match (world, hidden) {
            (Some(w), _) => (i18n::detail().gone_world, i18n::detail().gone_world_action, Route::World(w.to_owned())),
            (None, Some(_)) => (
                i18n::detail().gone_hidden,
                i18n::detail().gone_home_action,
                Route::Home,
            ),
            (None, None) => (i18n::detail().gone_updated, i18n::detail().gone_home_action, Route::Home),
        };
        widgets::empty_state(ui, Icon::QueueMusic, i18n::detail().gone_title, body, Some(action)).then_some(to)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The actions of a playlist's page shorten «Добавить треки», then
    /// «Слушать», to icons as the page narrows; «Любимые» (no «Добавить
    /// треки») keeps «Слушать» longer.
    #[test]
    fn the_actions_shorten_as_the_page_narrows() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::Theme::default().install(&ctx);
        let at = |width: f32, add: bool| {
            let mut got = (false, false);
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 700.0))), ..Default::default() };
            let mut out = ctx.run_ui(input, |ui| {
                ui.allocate_ui(vec2(width, 100.0), |ui| got = action_room(ui, add));
            });
            out.textures_delta.clear();
            got
        };
        assert_eq!(at(900.0, true), (false, false));
        assert_eq!(at(340.0, true), (true, false));
        assert_eq!(at(270.0, true), (true, true));
        assert_eq!(at(280.0, false), (false, false));
        assert_eq!(at(200.0, false), (true, true));
    }

    /// «Слушать» and «Перемешать» of an album's page play the chip it
    /// shows: «Весь альбом» all of it, «Мои треки» the user's songs.
    #[test]
    fn the_page_plays_what_its_chip_shows() {
        let id = nikgob_view::ReleaseId::new();
        for shuffle in [false, true] {
            assert_eq!(page_play(id, true, true, shuffle), Command::PlayReleaseWhole { id, start: None, shuffle });
            assert_eq!(page_play(id, true, false, shuffle), Command::PlayReleaseMine { id, start: None, shuffle });
            assert_eq!(page_play(id, false, false, shuffle), Command::PlayRelease { id, start: None, shuffle });
        }
    }
}

#[cfg(test)]
mod artist_tests {
    use super::*;
    use nikgob_view::{
        ArtistCard, ArtistDetail, Credit, QueueOrigin, RemoteId, SearchTrack, Service, StreamAlbumCard, StreamPage,
        StreamPageView, StreamTrackRow, TrackKind, TrackRow, WishlistId, WishlistOrigin, WishlistRow, WishlistScope,
        WishlistStatus,
    };

    fn remote(id: &str) -> RemoteId {
        RemoteId::new(Service::Spotify, id)
    }

    fn stream(album: &str) -> StreamTrackRow {
        StreamTrackRow {
            remote: remote(album),
            title: "Song".into(),
            artist: "Band".into(),
            artists: Credit::single("Band", Some(remote("artist"))),
            album: Some(album.into()),
            album_id: Some(remote("album")),
            duration: None,
            disc_no: 1,
            track_no: 1,
            cover_url: None,
            kind: TrackKind::Song,
            playable: true,
            track: None,
            liked: false,
            in_library: false,
            has_local: false,
            temporary: false,
            elsewhere: None,
            also_on: Vec::new(),
        }
    }

    fn library(album: &str, has_local: bool) -> TrackRow {
        TrackRow {
            id: TrackId::new(),
            title: "Song".into(),
            artist: "Band".into(),
            artists: Credit::single("Band", Some(ArtistId::new())),
            album: Some(album.into()),
            release_id: Some(ReleaseId::new()),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: Some(nikgob_view::SourceKind::Spotify),
            has_local,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    fn artist_state(popular_tracks: Vec<SearchTrack>) -> ViewState {
        ViewState {
            artist: Some(ArtistDetail {
                card: ArtistCard {
                    id: ArtistId::new(),
                    name: "Band".into(),
                    image: None,
                    liked: false,
                    track_count: 0,
                    latin: None,
                    character: false,
                },
                top_tracks: vec![],
                popular_tracks,
                albums: vec![],
                singles_eps: vec![],
                liked: false,
                discography: Default::default(),
            }),
            ..Default::default()
        }
    }

    struct ArtistUi {
        ctx: Context,
        pages: PageState,
        shapes: Vec<egui::epaint::ClippedShape>,
        out: Vec<Command>,
    }

    impl ArtistUi {
        fn new() -> Self {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            crate::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            crate::icons::install(&ctx);
            Theme::default().install(&ctx);
            Self { ctx, pages: PageState::default(), shapes: vec![], out: vec![] }
        }

        fn frame(&mut self, state: &ViewState, events: Vec<egui::Event>) {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 1300.0))),
                events,
                ..Default::default()
            };
            let mut frame = self.ctx.run_ui(input, |ui| {
                let nav = if let Some(v) = &state.stream_page {
                    super::super::streams::page(ui, &v.page, state, &mut self.pages, &mut self.out)
                } else {
                    let id = state.artist.as_ref().unwrap().card.id;
                    artist(ui, id, state, &mut self.pages, &mut self.out)
                };
                assert!(nav.is_none(), "unexpected navigation to {nav:?}");
            });
            frame.textures_delta.clear();
            self.shapes = frame.shapes;
        }

        fn has_text(&self, label: &str) -> bool {
            self.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == label && !t.galley.elided))
        }

        fn icon(&self, icon: Icon) -> Option<egui::Pos2> {
            let manager = self.ctx.tex_manager();
            let textures = manager.read();
            self.shapes.iter().find_map(|s| {
                let name = &textures.meta(s.shape.texture_id())?.name;
                (name == icon.uri(false) || name == icon.uri(true)).then(|| s.shape.visual_bounding_rect().center())
            })
        }

        fn click(&mut self, state: &ViewState, icon: Icon) -> Vec<Command> {
            self.frame(state, vec![]);
            let pos = self.icon(icon).unwrap_or_else(|| panic!("missing {icon:?}"));
            self.frame(state, vec![egui::Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.frame(state, vec![egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                }]);
            }
            std::mem::take(&mut self.out)
        }
    }

    #[test]
    fn artist_play_and_shuffle_use_the_artist_queue_even_with_only_popular_tracks() {
        let mut ui = ArtistUi::new();
        let mut state = artist_state(vec![]);
        let id = state.artist.as_ref().unwrap().card.id;
        for (count, top, popular) in [(0, false, false), (0, false, true), (1, false, false), (0, true, false), (1, true, true)] {
            let a = state.artist.as_mut().unwrap();
            a.card.track_count = count;
            a.top_tracks = if top { vec![library("Saved", true)] } else { vec![] };
            a.popular_tracks = if popular { vec![SearchTrack::Stream(stream("LP"))] } else { vec![] };
            for (icon, shuffle) in [(Icon::PlayArrow, false), (Icon::Shuffle, true)] {
                let commands = ui.click(&state, icon);
                if count > 0 || top || popular {
                    assert_eq!(commands, [Command::PlayArtist { id, shuffle }]);
                } else {
                    assert!(commands.is_empty());
                }
            }
        }
    }

    #[test]
    fn mixed_popular_rows_show_one_localized_source_after_the_album() {
        use SearchTrack::{Library, Stream};
        let mut ui = ArtistUi::new();
        let mut state = artist_state(vec![
            Library(library("Saved", true)),
            Library(library("Playlist", false)),
            Stream(stream("Online")),
            Stream(StreamTrackRow { in_library: true, ..stream("Liked") }),
            Stream(StreamTrackRow { has_local: true, ..stream("File") }),
            Stream(StreamTrackRow { has_local: true, temporary: true, ..stream("Temp") }),
            Stream(StreamTrackRow { has_local: true, elsewhere: Some("Other".into()), ..stream("Edition") }),
        ]);
        for language in [i18n::LangPref::Ru, i18n::LangPref::En] {
            state.prefs.language = language;
            let loc = state.prefs.resolved_locale();
            let det = i18n::detail_in(loc);
            ui.frame(&state, vec![]);
            ui.frame(&state, vec![]);
            assert!(ui.has_text(det.popular_tracks));
            for album in ["Saved", "Playlist", "Liked", "File"] {
                assert!(ui.has_text(&format!("Band · {album} · {}", det.badge_in_library)), "{album}");
            }
            for album in ["Online", "Temp"] {
                assert!(ui.has_text(&format!("Band · {album} · {}", det.badge_stream)), "{album}");
            }
            let elsewhere = i18n::streams_ui::fmt_yours_in(loc, "Other");
            assert!(ui.has_text(&format!("Band · Edition · {elsewhere} · {}", det.badge_in_library)));
        }
        let a = state.artist.as_ref().unwrap();
        let tracks = a.popular_tracks.iter().map(SearchTrack::pick).collect();
        assert_eq!(
            ui.click(&state, Icon::MusicNote),
            [Command::PlaySearch { tracks, start: 0, context: QueueOrigin::Artist(a.card.name.clone()) }]
        );
    }

    #[test]
    fn stream_download_button_only_appears_for_missing_or_temporary_files_without_a_wish() {
        let mut ui = ArtistUi::new();
        let id = TrackId::new();
        let mut t = StreamTrackRow { track: Some(id), ..stream("LP") };
        for (has_local, temporary) in [(false, false), (true, true)] {
            t.has_local = has_local;
            t.temporary = temporary;
            let state = artist_state(vec![SearchTrack::Stream(t.clone())]);
            assert_eq!(ui.click(&state, Icon::Download), [Command::DownloadStream { tracks: vec![t.remote.clone()] }]);
        }
        t.temporary = false;
        let mut state = artist_state(vec![SearchTrack::Stream(t.clone())]);
        ui.frame(&state, vec![]);
        assert!(ui.icon(Icon::Download).is_none());
        let si = i18n::streams_ui_in(state.prefs.resolved_locale());
        assert!(ui.has_text(&format!("Band · LP · {}", si.yours)));

        t.has_local = false;
        state.artist.as_mut().unwrap().popular_tracks = vec![SearchTrack::Stream(t)];
        state.downloads.wishlist.items.push(WishlistRow {
            id: WishlistId::new(),
            title: "Song".into(),
            artist: "Band".into(),
            album: None,
            track: Some(id),
            release: None,
            artist_id: None,
            status: WishlistStatus::Downloading,
            scope: WishlistScope::Track,
            origin: WishlistOrigin::Manual,
            note: None,
            next_try: None,
            attempts: 0,
            can_save_from_youtube: false,
            cover: None,
            transfer: None,
            confirm_files: false,
            missing: 0,
            has_copy: false,
            source: None,
            upgrade: None,
        });
        ui.frame(&state, vec![]);
        assert!(ui.icon(Icon::Download).is_none());
        assert!(ui.click(&state, Icon::CloudDownload).is_empty());
        assert_eq!(ui.ctx.data(|d| d.get_temp::<bool>(Id::new(widgets::OPEN_WISHLIST))), Some(true));
    }

    #[test]
    fn service_artist_plays_popular_tracks_before_falling_back_to_the_newest_album() {
        let mut ui = ArtistUi::new();
        let mut v = StreamPageView::loading(StreamPage::Artist(remote("artist")));
        v.loading = false;
        v.title = "Band".into();
        v.tracks = vec![stream("A"), stream("B")];
        let mut state = ViewState { stream_page: Some(v), ..Default::default() };
        let play = Command::PlayStreamTracks {
            tracks: vec![remote("A"), remote("B")],
            start: 0,
            context: QueueOrigin::Artist("Band".into()),
        };
        assert_eq!(ui.click(&state, Icon::PlayArrow), [play.clone()]);
        for title in ["Newest", "Older"] {
            state.stream_page.as_mut().unwrap().albums.push(StreamAlbumCard {
                remote: remote(title),
                title: title.into(),
                artist: "Band".into(),
                artists: Default::default(),
                year: None,
                release_type: ReleaseType::Album,
                cover_url: None,
                total_tracks: None,
                release: None,
                have: Default::default(),
            });
        }
        assert_eq!(ui.click(&state, Icon::PlayArrow), [play]);
        state.stream_page.as_mut().unwrap().tracks.clear();
        assert_eq!(
            ui.click(&state, Icon::PlayArrow),
            [Command::PlayStreamAlbum { id: remote("Newest"), start: None, shuffle: false }]
        );
    }

    #[test]
    fn playlist_add_dialog_debounces_and_uses_isolated_playlist_search_slot() {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);

        let pl_id = PlaylistId::new();
        let detail = PlaylistDetail {
            card: nikgob_view::PlaylistCard {
                id: pl_id,
                name: "Mix".into(),
                pinned: false,
                track_count: 0,
                cover: None,
                covers: Vec::new(),
                cover_mode: PlaylistCoverMode::Smart,
                service: None,
            },
            tracks: Vec::new(),
            total_duration: Duration::ZERO,
            sync: None,
        };
        let key = Id::new(("pl-add", pl_id));
        put(&ctx, key, AddState { open: true, ..Default::default() });

        let mut state = ViewState::default();
        state.search.query = "kin".into();
        state.search.tracks.push(nikgob_view::TrackRow {
            id: TrackId::new(),
            title: "Main Search Song".into(),
            artist: "Other".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        });

        let step = |t: f64, events: Vec<egui::Event>, st: &ViewState| {
            let mut out = Vec::new();
            let mut rendered = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0))),
                    time: Some(t),
                    events,
                    ..Default::default()
                },
                |ui| add_dialog(ui.ctx(), &detail, st, &mut out),
            );
            rendered.textures_delta.clear();
            (rendered.shapes, out)
        };

        // Open and focus the text field.
        for t in [1.0, 1.05, 1.10] {
            let (_, out) = step(t, vec![], &state);
            assert!(out.is_empty());
        }

        // Rapid typing within < 220 ms must not send Command::Search or premature SearchPlaylistTracks.
        let (_, out1) = step(1.20, vec![egui::Event::Text("ki".into())], &state);
        assert!(out1.is_empty(), "must debounce initial input: {out1:?}");
        let (_, out2) = step(1.30, vec![egui::Event::Text("n".into())], &state);
        assert!(out2.is_empty(), "must debounce rapid input: {out2:?}");
        let (_, out3) = step(1.45, vec![], &state);
        assert!(out3.is_empty(), "must wait full 220 ms after last keystroke: {out3:?}");

        // Once 220 ms elapses after 1.30, exactly one isolated SearchPlaylistTracks fires.
        let (_, out4) = step(1.55, vec![], &state);
        assert_eq!(out4, [Command::SearchPlaylistTracks("kin".into())]);
        assert!(!out4.iter().any(|c| matches!(c, Command::Search(_))));

        // Populate isolated playlist_search slot and confirm UI displays it instead of state.search.
        state.playlist_search.query = "kin".into();
        state.playlist_search.tracks.push(nikgob_view::TrackRow {
            id: TrackId::new(),
            title: "Isolated Playlist Hit".into(),
            artist: "Kino".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true,
            recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        });
        let (shapes, out5) = step(1.60, vec![], &state);
        assert!(out5.is_empty());
        let has_text = |needle: &str| {
            shapes.iter().any(|s| {
                matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == needle)
            })
        };
        assert!(has_text("Isolated Playlist Hit"), "must display playlist_search tracks");
        assert!(!has_text("Main Search Song"), "must not read main state.search tracks");
    }
}
