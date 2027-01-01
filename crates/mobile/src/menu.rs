//! The track's menu as a bottom sheet (Metrolist's song menu): the song at
//! the top with ♥ and «Поделиться» as large round buttons, three connected
//! tiles for what is done most («Следующим», «В очередь», «В плейлист»),
//! then the rest of the desktop's menu for this track as one grouped list.
//! «В плейлист» turns the same sheet into the list of playlists, with a new
//! one at its end.

use egui::{Area, Context, Id, Order, Pos2, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{TextInputDialog, TextInputResult, anim};
use nikgob_md3e::screens::phone::{self, PhonePages, TrackAct};
use nikgob_md3e::tokens::Elevation;
use nikgob_md3e::{Icon, Theme, TypeRole, lerp_color};
use nikgob_core::i18n::{Locale, common_in, downloads_in, karaoke_in, mobile_in, nav_in};
use nikgob_view::{Command, LIKED_PLAYLIST, LikeTarget, Route, ShareTarget, TrackRow, ViewState};

use crate::gesture::Sprung;
use crate::text;

const HANDLE_H: f32 = 28.0;
const HEADER_H: f32 = 84.0;
const TILE_H: f32 = 82.0;
const ITEM_H: f32 = 54.0;
/// Half-height resting stop (shows album cover behind dimmed top) and expanded stop.
const LOW: f32 = 0.54;
const HIGH: f32 = 0.90;
/// The gap between the members of a connected row or a grouped list.
const JOIN: f32 = 2.0;
/// Their ends' corners and their inner ones (connected tiles).
const END: f32 = 28.0;
const INNER: f32 = 6.0;
/// Grouped menu section radii and gap between sections.
const GROUP_END: f32 = 20.0;
const GROUP_INNER: f32 = 4.0;
const GROUP_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug)]
struct SheetDrag {
    origin: egui::Pos2,
    from: f32,
    in_header: bool,
    active: bool,
    last_y: f32,
    last_at: f64,
    vel_y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MenuItemAct {
    Track(TrackAct),
    SaveYoutube,
    Karaoke,
}

#[derive(Clone, Debug, PartialEq)]
struct MenuEntry {
    label: String,
    icon: Option<Icon>,
    act: MenuItemAct,
}

pub struct TrackMenu {
    open: bool,
    height: Sprung,
    drag: Option<SheetDrag>,
    scroll_y: f32,
    track: Option<TrackRow>,
    here: Option<Route>,
    from_player: bool,
    picker: bool,
    /// Only the track ID must survive while the new-playlist dialog is up.
    naming: Option<nikgob_view::TrackId>,
    name: String,
    /// The grouped items, made once each time it opens.
    entries: Option<Vec<Vec<MenuEntry>>>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TrackMenuOut {
    None,
    Nav(Route),
    OpenKaraoke,
}

impl Default for TrackMenu {
    fn default() -> Self {
        Self {
            open: false,
            height: Sprung::at(0.0),
            drag: None,
            scroll_y: 0.0,
            track: None,
            here: None,
            from_player: false,
            picker: false,
            naming: None,
            name: String::new(),
            entries: None,
        }
    }
}

fn menu_stop(at: f32, v: f32, high: f32) -> f32 {
    const FLING: f32 = 0.40;
    const AT_STOP: f32 = 0.04;
    let low = LOW.min(high);
    let stops = [0.0, low, high];
    if v > FLING {
        stops.into_iter().find(|s| *s > at + AT_STOP).unwrap_or(high)
    } else if v < -FLING {
        stops.into_iter().rev().find(|s| *s < at - AT_STOP).unwrap_or(0.0)
    } else if at < low * 0.68 {
        0.0
    } else if (high - low) > 0.08 && at > (low + high) * 0.5 {
        high
    } else {
        low
    }
}

impl TrackMenu {
    /// Opens the menu of `track` shown on `here`.
    pub fn open(&mut self, track: TrackRow, here: Route) {
        self.track = Some(track);
        self.here = Some(here);
        self.from_player = false;
        self.open = true;
        self.drag = None;
        self.scroll_y = 0.0;
        self.picker = false;
        self.entries = None;
    }

    /// Opens the menu from the full player (includes Equalizer & Sound settings).
    pub fn open_from_player(&mut self, track: TrackRow, here: Route) {
        self.open(track, here);
        self.from_player = true;
    }

    pub fn is_open(&self) -> bool {
        self.open || self.naming.is_some()
    }

    pub fn is_visible(&self, now: f64) -> bool {
        self.is_open() || self.height.value(now) > 0.004
    }

    /// The open menu turns into the list of playlists (screenshot runs).
    pub fn open_picker(&mut self) {
        if self.open {
            self.picker = true;
        }
    }

    pub fn close(&mut self) {
        self.open = false;
        self.drag = None;
        self.naming = None;
    }

    /// Cancels any active sheet drag so the track menu settles cleanly.
    pub fn cancel_drag(&mut self, ctx: &Context) {
        if self.drag.take().is_some_and(|d| d.active) {
            let now = anim::now(ctx);
            let spring = Theme::get(ctx).motion.default_spatial;
            let dst = if self.open { LOW } else { 0.0 };
            self.height.go(dst, spring, now);
        }
    }

    /// Draws the sheet and reports navigation or a karaoke request.
    pub fn show(&mut self, ctx: &Context, shell: &mut PhonePages, state: &ViewState, min_top: f32, out: &mut Vec<Command>) -> TrackMenuOut {
        let mut nav = TrackMenuOut::None;
        let loc = state.prefs.resolved_locale();
        if let Some(track_id) = self.naming {
            let mut open = true;
            let m = mobile_in(loc);
            let c = common_in(loc);
            let r = TextInputDialog::new("phone-new-playlist", m.new_playlist, m.name_placeholder)
                .icon(Icon::PlaylistAdd)
                .buttons(m.create, c.cancel)
                .validate(|t| t.trim().is_empty().then(|| m.enter_name.to_owned()))
                .show(ctx, &mut open, &mut self.name);
            if matches!(r, Some(TextInputResult::Confirmed)) {
                out.push(Command::SaveTracksAsPlaylist { name: self.name.trim().to_owned(), tracks: vec![track_id] });
            }
            if r.is_some() || !open {
                self.naming = None;
            }
        }
        let now = anim::now(ctx);
        if !self.open && self.height.settled(now) && self.height.value(now) <= 0.004 {
            self.track = None;
            self.here = None;
            self.entries = None;
            return TrackMenuOut::None;
        }
        let theme = Theme::get(ctx);
        let s = theme.scheme;
        let spring = theme.motion.default_spatial;
        let mut track = match self.track.clone() {
            Some(t) => t,
            None => return TrackMenuOut::None,
        };
        track.liked = live_liked(state, track.id, track.liked);
        let here = self.here.clone().unwrap_or(Route::Home);
        let from_player = self.from_player;
        let groups: Vec<Vec<MenuEntry>> = match &self.entries {
            Some(g) => g.clone(),
            None => {
                let mut g: Vec<Vec<MenuEntry>> = shell
                    .track_menu_grouped(ctx, &track, &here, state)
                    .into_iter()
                    .map(|group| {
                        group
                            .into_iter()
                            .filter(|e| !matches!(e.act, TrackAct::Next | TrackAct::Queue | TrackAct::Playlist | TrackAct::Share))
                            .map(|e| MenuEntry {
                                label: e.label,
                                icon: e.icon,
                                act: MenuItemAct::Track(e.act),
                            })
                            .collect::<Vec<_>>()
                    })
                    .filter(|group| !group.is_empty())
                    .collect();
                inject_youtube_save(&mut g, &track, state);
                if from_player && !g.iter().flatten().any(|x| x.act == MenuItemAct::Track(TrackAct::Equalizer)) {
                    let label = match state.prefs.resolved_locale() {
                        nikgob_view::Locale::Ru => "Эквалайзер и звук",
                        nikgob_view::Locale::En => "Equalizer & sound",
                    };
                    let eq = MenuEntry {
                        label: label.to_owned(),
                        icon: Some(Icon::Tune),
                        act: MenuItemAct::Track(TrackAct::Equalizer),
                    };
                    if let Some(first) = g.first_mut() {
                        first.insert(0, eq);
                    } else {
                        g.push(vec![eq]);
                    }
                }
                if from_player && state.karaoke.available {
                    let base = karaoke_in(state.prefs.resolved_locale()).title;
                    let label = if state.karaoke.active {
                        format!("{base} · {}", crate::karaoke::mini_badge_text(state))
                    } else {
                        base.to_owned()
                    };
                    let entry = MenuEntry {
                        label,
                        icon: None,
                        act: MenuItemAct::Karaoke,
                    };
                    if let Some(first) = g.first_mut() {
                        first.insert(0, entry);
                    } else {
                        g.push(vec![entry]);
                    }
                }
                self.entries = Some(g.clone());
                g
            }
        };
        let eligible = || state.library.playlists.iter().filter(|p| !p.pinned && p.id != LIKED_PLAYLIST);
        let playlists: Vec<_> = if self.picker {
            eligible().map(|p| (p.id, p.name.as_str())).collect()
        } else {
            Vec::new()
        };
        let screen = ctx.content_rect();
        let (rows, group_gaps) = if self.picker {
            (playlists.len() + 2, 0.0)
        } else {
            let total_rows: usize = groups.iter().map(Vec::len).sum();
            let gaps = groups.len().saturating_sub(1) as f32 * GROUP_GAP;
            (total_rows, gaps)
        };
        let bottom_inset = nikgob_md3e::components::sheet::bottom_inset(ctx);
        let want = HANDLE_H + HEADER_H + if self.picker { 12.0 } else { TILE_H + 24.0 } + rows as f32 * (ITEM_H + JOIN) + group_gaps + 28.0 + bottom_inset;
        let max_k = (want / screen.height().max(1.0)).clamp(LOW, HIGH);
        let target_open = if self.picker { max_k } else { LOW.min(max_k) };
        if self.open && self.drag.is_none() && self.height.target() <= 0.001 {
            self.height.go(target_open, spring, now);
        } else if !self.open && self.drag.is_none() && self.height.target() > 0.001 {
            self.height.go(0.0, spring, now);
        }
        let k = self.height.value(now).max(0.0);
        if !self.height.settled(now) || self.drag.is_some() {
            ctx.request_repaint();
        }
        let h = screen.height() * k;
        let rect = Rect::from_min_max(pos2(screen.left(), (screen.bottom() - h).max(min_top)), pos2(screen.right(), screen.bottom() + 40.0));
        let shown = (k / LOW).clamp(0.0, 1.0);
        let mut close = false;
        let mut act: Option<Act> = None;
        let scrim_id = Id::new("phone-track-menu-scrim");
        let sheet_id = Id::new("phone-track-menu");
        let scrim_layer = egui::LayerId::new(Order::Foreground, scrim_id);
        let sheet_layer = egui::LayerId::new(Order::Foreground, sheet_id);
        let interactive = self.open && self.naming.is_none();
        let covered_by_other = |p: Pos2| {
            ctx.layer_id_at(p)
                .is_some_and(|top| top != sheet_layer && top != scrim_layer && top.order >= Order::Foreground)
        };
        let press_covered = ctx
            .input(|i| i.pointer.press_origin())
            .is_some_and(covered_by_other);
        let drag_covered = self.drag.is_some_and(|d| covered_by_other(d.origin));
        if interactive {
            ctx.move_to_top(scrim_layer);
            ctx.move_to_top(sheet_layer);
        }
        Area::new(scrim_id)
            .order(Order::Foreground)
            .fixed_pos(screen.min)
            .constrain(false)
            .fade_in(false)
            .interactable(interactive)
            .show(ctx, |ui| {
                ui.allocate_exact_size(screen.size(), Sense::hover());
                ui.painter().rect_filled(screen, 0.0, egui::Color32::from_black_alpha((0.36 * 255.0 * shown) as u8));
                if interactive
                    && ui.interact(screen, Id::new("phone-track-menu-scrim-tap"), Sense::click_and_drag()).clicked()
                {
                    close = true;
                }
            });
        Area::new(sheet_id)
            .order(Order::Foreground)
            .fixed_pos(rect.min)
            .fade_in(false)
            .constrain(false)
            .interactable(interactive)
            .show(ctx, |ui| {
            ui.allocate_exact_size(rect.size(), Sense::hover());
            let radii = Radii::top(28.0);
            paint::shadow(ui.painter(), rect, radii, Elevation::Level1);
            paint::container(ui.painter(), rect, radii, s.surface_container_low, Stroke::NONE);
            ui.interact(rect, Id::new("phone-track-menu-bg"), Sense::click());
            let strip = Rect::from_min_size(rect.min, vec2(rect.width(), HANDLE_H));

            // Allow dragging the sheet from handle/header (up or down),
            // expanding from anywhere on the body while below max_k,
            // or pulling down on the list body when scrolled to the top.
            let visible_k = (screen.bottom() - rect.top()) / screen.height().max(1.0);
            let can_expand = (max_k - LOW) > 0.03 && k < max_k - 0.02 && rect.top() > min_top + 1.0;
            let (pressed, down, press_origin, pos, latest, pvy) = ctx.input(|i| {
                (
                    i.pointer.primary_pressed(),
                    i.pointer.primary_down(),
                    i.pointer.press_origin(),
                    i.pointer.interact_pos(),
                    i.pointer.latest_pos(),
                    i.pointer.velocity().y,
                )
            });
            if !interactive || drag_covered {
                if self.drag.take().is_some_and(|d| d.active) {
                    let dst = if self.open { LOW.min(max_k) } else { 0.0 };
                    self.height.go(dst, spring, now);
                }
            } else if pressed
                && let Some(origin) = press_origin
                && rect.contains(origin)
                && !press_covered
            {
                let in_header = origin.y < strip.bottom() + HEADER_H;
                if in_header || can_expand || self.scroll_y <= 1.0 {
                    self.drag = Some(SheetDrag {
                        origin,
                        from: visible_k,
                        in_header,
                        active: false,
                        last_y: 0.0,
                        last_at: now,
                        vel_y: 0.0,
                    });
                }
            }
            let mut ended_sheet_drag = false;
            if let Some(mut d) = self.drag {
                let delta = pos.or(latest).map_or(vec2(0.0, d.last_y), |p| p - d.origin);
                let mut cancelled = false;
                if !d.active {
                    if d.in_header && delta.y.abs() > 6.0 && delta.y.abs() >= delta.x.abs() * 0.85 {
                        d.active = true;
                    } else if !d.in_header && can_expand && delta.y < -10.0 && delta.y.abs() > delta.x.abs() * 1.15 {
                        d.active = true;
                    } else if !d.in_header && self.scroll_y <= 1.0 && delta.y > 10.0 && delta.y > delta.x.abs() * 1.15 {
                        d.active = true;
                    } else if !d.in_header && self.scroll_y > 1.0 && delta.y > 8.0 && delta.y > delta.x.abs() * 1.1 {
                        // The list body is scrolled: a downward swipe
                        // scrolls it back up, not the sheet down.
                        cancelled = true;
                    } else if !d.in_header && (delta.y < -10.0 || delta.x.abs() > 10.0) {
                        cancelled = true;
                    }
                }
                if d.active && !cancelled {
                    let dt = (now - d.last_at) as f32;
                    if dt > 1e-4 && (delta.y - d.last_y).abs() > 1e-4 {
                        let v = (delta.y - d.last_y) / dt;
                        d.vel_y = if dt > 0.08 { v } else { d.vel_y * 0.45 + v * 0.55 };
                        d.last_y = delta.y;
                        d.last_at = now;
                    }
                    self.height.hold((d.from - delta.y / screen.height().max(1.0)).clamp(0.0, max_k + 0.04), now);
                    ctx.request_repaint();
                }
                if down && !cancelled {
                    self.drag = Some(d);
                } else {
                    self.drag = None;
                    if d.active && !cancelled {
                        ended_sheet_drag = true;
                        let vy = if now - d.last_at <= 0.12 && d.vel_y.abs() > pvy.abs() { d.vel_y } else { pvy };
                        let v = -vy / screen.height().max(1.0);
                        let at = self.height.value(now);
                        let dst = if delta.y.abs() < 18.0 && v.abs() < 0.35 {
                            d.from.clamp(LOW.min(max_k), max_k)
                        } else {
                            menu_stop(at, v, max_k)
                        };
                        self.height.release(at, v, dst, spring, now);
                        if dst <= 0.001 {
                            self.open = false;
                        }
                    }
                }
            }
            let dragging_sheet = self.drag.is_some_and(|d| d.active);
            let suppress_clicks = dragging_sheet || ended_sheet_drag;
            paint::container(
                ui.painter(),
                Rect::from_center_size(pos2(strip.center().x, strip.top() + 14.0), vec2(36.0, 4.0)),
                Radii::all(2.0),
                s.on_surface_variant.gamma_multiply(if dragging_sheet { 0.9 } else { 0.4 }),
                Stroke::NONE,
            );
            let content_bottom = (screen.bottom() - bottom_inset).max(strip.bottom() + 1.0);
            let content = Rect::from_min_max(pos2(rect.left() + 16.0, strip.bottom()), pos2(rect.right() - 16.0, content_bottom));
            let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(content).id_salt("phone-track-menu-content"));
            cui.set_clip_rect(content.intersect(screen));
            let allow_list_drag = !dragging_sheet && !(can_expand && self.drag.is_some());
            let (chosen, sy) = body(
                &mut cui,
                &track,
                &groups,
                &playlists,
                self.picker,
                from_player,
                allow_list_drag,
                state.karaoke.active,
                loc,
            );
            // While a press on the body waits for the axis it commits to,
            // the list is pinned where it was pressed: a few undecided
            // pixels must not read as scroll, or the body stops being
            // able to pull the sheet down.
            let pin_watching = self.drag.is_some_and(|d| !d.active)
                && nikgob_md3e::drag_axis(ui.ctx()) == nikgob_md3e::DragAxis::Undecided;
            if !pin_watching {
                self.scroll_y = sy;
            }
            if !suppress_clicks {
                act = chosen;
            }
        });
        if close {
            self.open = false;
            self.height.go(0.0, spring, now);
        }
        match act {
            Some(Act::Like) => {
                out.push(Command::Like(LikeTarget::Track(track.id), !track.liked));
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::Next) => {
                out.push(Command::PlayNext(vec![track.id]));
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::Queue) => {
                out.push(Command::Enqueue(vec![track.id]));
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::Picker) => {
                self.picker = true;
                // The picker's list is its own height: fit its rows now,
                // or the sheet keeps the shorter menu height and clips
                // the playlists until some later frame.
                let rows = eligible().count() + 2;
                let want = HANDLE_H + HEADER_H + 12.0 + rows as f32 * (ITEM_H + JOIN) + 28.0 + bottom_inset;
                let picker_k = (want / screen.height().max(1.0)).clamp(LOW, HIGH);
                self.height.go(picker_k, spring, now);
            }
            Some(Act::Share) => {
                out.push(Command::Share(ShareTarget::Track(track.id)));
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::SaveYoutube) => {
                out.push(Command::SaveTrackFromYoutube(track.id));
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::Into(id)) => {
                out.push(Command::AddToPlaylist(id, vec![track.id]));
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::NewPlaylist) => {
                self.name.clear();
                self.naming = Some(track.id);
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::Item(a)) => {
                nav = shell.apply(ctx, a, &track, &here, state, out).map_or(TrackMenuOut::None, TrackMenuOut::Nav);
                self.open = false;
                self.height.go(0.0, spring, now);
            }
            Some(Act::Karaoke) => {
                self.open = false;
                self.height.go(0.0, spring, now);
                nav = TrackMenuOut::OpenKaraoke;
            }
            None => {}
        }
        nav
    }
}

/// Reads the freshest `liked` state for `id` across live `ViewState` slices
/// so the track menu heart never shows a stale snapshot from when it opened.
fn live_liked(state: &ViewState, id: nikgob_view::TrackId, fallback: bool) -> bool {
    if let Some(cur) = state.player.current.as_ref().filter(|t| t.id == id) {
        return cur.liked;
    }
    if let Some(t) = state.library.tracks.iter().find(|t| t.id == id) {
        return t.liked;
    }
    if let Some(t) = state.playlist.as_ref().and_then(|p| p.tracks.iter().find(|t| t.id == id)) {
        return t.liked;
    }
    if let Some(t) = state.release.as_ref().and_then(|r| r.tracks.iter().find(|t| t.id == id)) {
        return t.liked;
    }
    if let Some(e) = state.queue.next.iter().chain(&state.queue.prev).find(|e| e.track.id == id) {
        return e.track.liked;
    }
    fallback
}

fn inject_youtube_save(groups: &mut Vec<Vec<MenuEntry>>, track: &TrackRow, state: &ViewState) {
    if track.is_downloaded() || !phone::youtube_available(state) {
        return;
    }
    let yt = MenuEntry {
        label: downloads_in(state.prefs.resolved_locale()).save_from_youtube.to_owned(),
        icon: Some(Icon::Download),
        act: MenuItemAct::SaveYoutube,
    };
    if let Some((gi, pos)) = groups.iter().enumerate().find_map(|(gi, group)| {
        group
            .iter()
            .position(|e| e.act == MenuItemAct::Track(TrackAct::Fetch))
            .map(|pos| (gi, pos + 1))
    }) {
        groups[gi].insert(pos, yt);
    } else if let Some((gi, pos)) = groups.iter().enumerate().find_map(|(gi, group)| {
        group
            .iter()
            .position(|e| e.act == MenuItemAct::Track(TrackAct::AlbumDownload))
            .map(|pos| (gi, pos))
    }) {
        groups[gi].insert(pos, yt);
    } else if let Some(first) = groups.first_mut() {
        first.push(yt);
    } else {
        groups.push(vec![yt]);
    }
}

enum Act {
    Like,
    Next,
    Queue,
    Picker,
    Share,
    SaveYoutube,
    Into(nikgob_view::PlaylistId),
    NewPlaylist,
    Item(TrackAct),
    Karaoke,
}

#[allow(clippy::too_many_arguments)]
fn body(
    ui: &mut Ui,
    track: &TrackRow,
    groups: &[Vec<MenuEntry>],
    playlists: &[(nikgob_view::PlaylistId, &str)],
    picker: bool,
    from_player: bool,
    scroll_drag: bool,
    karaoke_active: bool,
    loc: Locale,
) -> (Option<Act>, f32) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let full = ui.max_rect();
    let mut act = None;
    // The song; ♥ and «Поделиться» only when opened outside the full player
    // (the player already puts ♥ and Share right beside the title).
    let head = Rect::from_min_size(full.min, vec2(full.width(), HEADER_H));
    let cover = Rect::from_min_size(pos2(head.left(), head.center().y - 32.0), vec2(64.0, 64.0));
    let uri = track.cover.as_ref().map(|c| c.uri());
    phone::paint_cover(ui, cover, uri.as_deref(), 8.0);
    let tx = cover.right() + 16.0;
    let tw = if from_player {
        (head.right() - tx).max(24.0)
    } else {
        let share = Rect::from_min_size(pos2(head.right() - 56.0, head.center().y - 28.0), vec2(56.0, 56.0));
        let like = share.translate(vec2(-60.0, 0.0));
        let (like_id, share_id) = (ui.id().with("like"), ui.id().with("share"));
        if big_button(ui, like, like_id, Icon::Favorite, track.liked, true) {
            act = Some(Act::Like);
        }
        if big_button(ui, share, share_id, Icon::Share, false, false) {
            act = Some(Act::Share);
        }
        (like.left() - 8.0 - tx).max(24.0)
    };
    let title = TypeRole::TitleMedium.style();
    let sub = TypeRole::BodyMedium.style();
    let ty = head.center().y - (title.line_height + sub.line_height) * 0.5;
    text::paint_line(ui, pos2(tx, ty), track.title.clone(), title, s.on_surface, tw);
    text::paint_line(ui, pos2(tx, ty + title.line_height), track.artist.clone(), sub, s.on_surface_variant, tw);
    let mut y = head.bottom();
    let m = mobile_in(loc);
    if picker {
        let items = std::iter::once((Icon::Favorite, nav_in(loc).liked, Act::Into(LIKED_PLAYLIST)))
            .chain(playlists.iter().map(|&(id, name)| (Icon::QueueMusic, name, Act::Into(id))))
            .chain(std::iter::once((Icon::Add, m.new_playlist, Act::NewPlaylist)));
        let list = Rect::from_min_max(pos2(full.left(), y), full.max);
        let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(list));
        lui.set_clip_rect(list.intersect(ui.clip_rect()));
        let n = playlists.len() + 2;
        let so = crate::scroll_drag(&lui, "phone-menu-picker", false, scroll_drag).show(&mut lui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for (i, (icon, label, a)) in items.enumerate() {
                if item(ui, ("picker", i), i, n, icon, label) {
                    act = Some(a);
                }
            }
            ui.add_space(16.0);
        });
        crate::parts::scroll_divider(ui, list, so.state.offset.y);
        return (act, so.state.offset.y);
    }
    // The three connected tiles.
    let tiles = [(m.tile_play_next, Icon::QueueMusic, Act::Next), (m.tile_to_queue, Icon::Add, Act::Queue), (m.tile_to_playlist, Icon::PlaylistAdd, Act::Picker)];
    let tw = (full.width() - JOIN * 2.0) / 3.0;
    for (i, (label, icon, a)) in tiles.into_iter().enumerate() {
        let r = Rect::from_min_size(pos2(full.left() + i as f32 * (tw + JOIN), y + 12.0), vec2(tw, TILE_H));
        let id = ui.id().with(("tile", i));
        let resp = ui.interact(r, id, Sense::click());
        let radii = Radii::sides(if i == 0 { END } else { INNER }, if i == 2 { END } else { INNER });
        paint::container(ui.painter(), r, radii, s.secondary_container, Stroke::NONE);
        let layer = anim::fraction(ui.ctx(), id.with("l"), if press_highlight(ui, &resp) { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), r, radii, s.on_secondary_container, layer);
        let style = TypeRole::TitleSmall.style();
        let block = 28.0 + 8.0 + style.line_height;
        let top = r.center().y - block * 0.5;
        icon.widget(false, s.on_secondary_container, 28.0).paint_at(ui, Rect::from_center_size(pos2(r.center().x, top + 14.0), vec2(28.0, 28.0)));
        let g = text::line(ui, label, style, s.on_secondary_container, r.width() - 16.0);
        let gw = g.size().x;
        ui.painter().galley(pos2(r.center().x - gw * 0.5, top + 36.0), g, s.on_secondary_container);
        if resp.clicked() {
            act = Some(a);
        }
    }
    y += 12.0 + TILE_H + 12.0;
    let list = Rect::from_min_max(pos2(full.left(), y), full.max);
    let mut lui = ui.new_child(egui::UiBuilder::new().max_rect(list));
    lui.set_clip_rect(list.intersect(ui.clip_rect()));
    let so = crate::scroll_drag(&lui, "phone-menu-items", false, scroll_drag).show(&mut lui, |ui| {
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut first_group = true;
        for (gi, group) in groups.iter().enumerate() {
            if group.is_empty() {
                continue;
            }
            if !first_group {
                ui.add_space(GROUP_GAP - JOIN);
            }
            first_group = false;
            let gn = group.len();
            for (local_i, e) in group.iter().enumerate() {
                let clicked = if e.act == MenuItemAct::Karaoke {
                    karaoke_item(ui, ("item", gi, local_i), local_i, gn, &e.label, karaoke_active)
                } else {
                    item(ui, ("item", gi, local_i), local_i, gn, e.icon.unwrap_or(Icon::MoreHoriz), &e.label)
                };
                if clicked {
                    act = Some(match e.act {
                        MenuItemAct::SaveYoutube => Act::SaveYoutube,
                        MenuItemAct::Karaoke => Act::Karaoke,
                        MenuItemAct::Track(a) => Act::Item(a),
                    });
                }
            }
        }
        ui.add_space(16.0);
    });
    crate::parts::scroll_divider(ui, list, so.state.offset.y);
    (act, so.state.offset.y)
}

/// A 56 dp button of the head: a circle while it toggles (on: filled red heart
/// icon), a rounded square otherwise. True when tapped.
fn big_button(ui: &mut Ui, rect: Rect, id: egui::Id, icon: Icon, on: bool, toggle: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect, id, Sense::click());
    let radii = Radii::all(if toggle { rect.width() * 0.5 } else { 16.0 });
    let (fill, ink) = if toggle && icon == Icon::Favorite && on {
        (lerp_color(s.surface_container_high, crate::detail::LIKE_RED, 0.22), crate::detail::LIKE_RED)
    } else if toggle {
        (s.surface_container_high, if on { s.primary } else { s.on_surface_variant })
    } else {
        (s.secondary_container, s.on_secondary_container)
    };
    paint::container(ui.painter(), rect, radii, fill, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), rect, radii, ink, layer);
    icon.widget(on, ink, 28.0).paint_at(ui, Rect::from_center_size(rect.center(), vec2(28.0, 28.0)));
    resp.clicked()
}

/// The corners of row `i` of a grouped list of `n` (Metrolist's menu).
fn item_radii(i: usize, n: usize) -> Radii {
    let top = if i == 0 { GROUP_END } else { GROUP_INNER };
    let bottom = if i + 1 >= n { GROUP_END } else { GROUP_INNER };
    Radii([top, top, bottom, bottom])
}

/// Returns true when a row/tile should display its pressed state layer:
/// suppressed as soon as the pointer starts dragging or scrolling so gentle
/// touch scrolls inside the menu never flicker rows underneath the finger.
fn press_highlight(ui: &Ui, resp: &egui::Response) -> bool {
    if !resp.is_pointer_button_down_on() {
        return false;
    }
    let ctx = ui.ctx();
    if nikgob_md3e::drag_axis(ctx) != nikgob_md3e::DragAxis::Undecided
        || nikgob_md3e::scroll_speed_dp_s(ctx) > 15.0
    {
        return false;
    }
    ctx.input(|i| {
        let moved = i
            .pointer
            .press_origin()
            .zip(i.pointer.interact_pos())
            .is_some_and(|(o, p)| (p - o).length() > 4.0);
        let held_long_enough = i
            .pointer
            .press_start_time()
            .is_none_or(|t0| i.time - t0 >= 0.045);
        !moved && held_long_enough
    })
}

/// One row of the sheet's grouped list: its icon and its words on the
/// surface container. True when tapped.
fn item(ui: &mut Ui, salt: impl std::hash::Hash + std::fmt::Debug, i: usize, n: usize, icon: Icon, label: &str) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), ITEM_H + JOIN), Sense::hover());
    let r = Rect::from_min_size(slot.min, vec2(slot.width(), ITEM_H));
    let id = ui.id().with(salt);
    let resp = ui.interact(r, id, Sense::click());
    let radii = item_radii(i, n);
    paint::container(ui.painter(), r, radii, s.surface_container_high, Stroke::NONE);
    let pressed = press_highlight(ui, &resp);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), r, radii, s.on_surface, layer);
    icon.widget(false, s.on_surface, 24.0).paint_at(ui, Rect::from_center_size(pos2(r.left() + 20.0 + 12.0, r.center().y), vec2(24.0, 24.0)));
    let style = TypeRole::TitleMedium.style();
    text::paint_line(ui, pos2(r.left() + 60.0, r.center().y - style.line_height * 0.5), label, style, s.on_surface, r.width() - 80.0);
    resp.clicked()
}

fn karaoke_item(
    ui: &mut Ui,
    salt: impl std::hash::Hash + std::fmt::Debug,
    i: usize,
    n: usize,
    label: &str,
    active: bool,
) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (slot, _) = ui.allocate_exact_size(vec2(ui.available_width(), ITEM_H + JOIN), Sense::hover());
    let r = Rect::from_min_size(slot.min, vec2(slot.width(), ITEM_H));
    let id = ui.id().with(salt);
    let resp = ui.interact(r, id, Sense::click());
    let radii = item_radii(i, n);
    let fill = if active { s.secondary_container } else { s.surface_container_high };
    let ink = if active { s.on_secondary_container } else { s.on_surface };
    paint::container(ui.painter(), r, radii, fill, Stroke::NONE);
    let pressed = press_highlight(ui, &resp);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), r, radii, ink, layer);
    let icon_r = Rect::from_center_size(pos2(r.left() + 20.0 + 12.0, r.center().y), vec2(22.0, 22.0));
    nikgob_md3e::screens::karaoke_ui::paint_mic_glyph(ui.painter(), icon_r, ink, active);
    let style = if active { TypeRole::TitleMedium.emphasized() } else { TypeRole::TitleMedium.style() };
    text::paint_line(ui, pos2(r.left() + 60.0, r.center().y - style.line_height * 0.5), label, style, ink, r.width() - 80.0);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_round_at_its_ends() {
        assert_eq!(item_radii(0, 4).0, [GROUP_END, GROUP_END, GROUP_INNER, GROUP_INNER]);
        assert_eq!(item_radii(3, 4).0, [GROUP_INNER, GROUP_INNER, GROUP_END, GROUP_END]);
        assert_eq!(item_radii(0, 1).0, [GROUP_END; 4]);
    }

    fn sample_track() -> TrackRow {
        TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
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

    #[test]
    fn settled_closed_menu_releases_its_contents() {
        let mut menu = TrackMenu::default();
        menu.open(sample_track(), Route::Home);
        menu.entries = Some(vec![vec![]]);
        menu.close();
        let mut out = Vec::new();
        assert!(matches!(menu.show(&Context::default(), &mut PhonePages::new(), &ViewState::default(), 0.0, &mut out), TrackMenuOut::None));
        assert!(menu.track.is_none() && menu.entries.is_none());
        assert!(out.is_empty());
    }

    #[test]
    fn the_picker_fits_its_playlists() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let track = sample_track();
        let mut state = ViewState::default();
        for i in 0..24 {
            state.library.playlists.push(nikgob_view::PlaylistCard {
                id: nikgob_view::PlaylistId::new(),
                name: format!("Playlist {i}"),
                cover: None,
                covers: Vec::new(),
                track_count: 3,
                pinned: false,
                cover_mode: Default::default(),
                service: None,
            });
        }
        let mut shell = PhonePages::new();
        let mut menu = TrackMenu::default();
        menu.open(track, Route::Home);
        menu.entries = Some(vec![vec![
            MenuEntry { label: "Action 0".into(), icon: Some(Icon::Tune), act: MenuItemAct::Track(TrackAct::Equalizer) },
            MenuEntry { label: "Action 1".into(), icon: Some(Icon::Share), act: MenuItemAct::Track(TrackAct::Share) },
        ]]);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 852.0));
        let mut t = 0.0;
        let mut step = |menu: &mut TrackMenu, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.016;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(*t), events, ..Default::default() },
                |ui| {
                    let _ = menu.show(ui.ctx(), &mut shell, &state, 0.0, &mut out);
                },
            );
            done.textures_delta.clear();
        };

        step(&mut menu, &mut t, Vec::new());
        menu.height.hold(LOW, t);
        step(&mut menu, &mut t, Vec::new());
        let before = menu.height.target();

        // The third connected tile turns the sheet into the playlists.
        let content_top = screen.bottom() - screen.height() * LOW + HANDLE_H;
        let tw = (screen.width() - 32.0 - JOIN * 2.0) / 3.0;
        let tile = pos2(16.0 + 2.0 * (tw + JOIN) + tw * 0.5, content_top + HEADER_H + 12.0 + TILE_H * 0.5);
        step(
            &mut menu,
            &mut t,
            vec![
                egui::Event::PointerMoved(tile),
                egui::Event::PointerButton { pos: tile, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        step(
            &mut menu,
            &mut t,
            vec![egui::Event::PointerButton { pos: tile, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }],
        );
        assert!(menu.picker, "tapping the playlist tile should open the picker");
        assert!(
            menu.height.target() > before + 0.1,
            "the sheet must grow to fit the playlists: {before} -> {}",
            menu.height.target()
        );
    }

    #[test]
    fn swipe_up_on_menu_list_expands_sheet_before_scrolling() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let track = TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
            release_id: Some(nikgob_view::ReleaseId::new()),
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: Some(std::time::Duration::from_secs(180)),
            quality: None,
            source: None,
            has_local: true, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        };
        let state = ViewState::default();
        let mut shell = PhonePages::new();
        let mut menu = TrackMenu::default();
        menu.open(track, Route::Home);
        menu.entries = Some(vec![
            (0..6)
                .map(|i| MenuEntry { label: format!("Action {i}"), icon: Some(Icon::Tune), act: MenuItemAct::Track(TrackAct::Equalizer) })
                .collect(),
            (6..12)
                .map(|i| MenuEntry { label: format!("Action {i}"), icon: Some(Icon::Tune), act: MenuItemAct::Track(TrackAct::Equalizer) })
                .collect(),
        ]);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 852.0));
        let mut t = 0.0;
        let mut step = |menu: &mut TrackMenu, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.016;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(*t), events, ..Default::default() },
                |ui| {
                    let _ = menu.show(ui.ctx(), &mut shell, &state, 0.0, &mut out);
                },
            );
            done.textures_delta.clear();
        };

        step(&mut menu, &mut t, Vec::new());
        menu.height.hold(LOW, t);
        step(&mut menu, &mut t, Vec::new());
        let before = menu.height.value(t);
        let start = pos2(196.0, 740.0);
        step(
            &mut menu,
            &mut t,
            vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        step(&mut menu, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 710.0))]);
        step(&mut menu, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 620.0))]);
        assert!(menu.height.value(t) > before + 0.08, "sheet must expand when swiped up from list body");
        assert!(menu.scroll_y <= 1.0, "list must not scroll while expanding sheet: {}", menu.scroll_y);
        step(
            &mut menu,
            &mut t,
            vec![
                egui::Event::PointerButton { pos: pos2(196.0, 620.0), button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE },
                egui::Event::PointerGone,
            ],
        );
        assert!(menu.height.target() > LOW + 0.1, "releasing upward drag should settle expanded, got {}", menu.height.target());
    }

    #[test]
    fn youtube_save_entry_shown_only_for_unlocal_tracks_when_youtube_usable() {
        let mut track = TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: Some("Album".into()),
            release_id: Some(nikgob_view::ReleaseId::new()),
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: Some(std::time::Duration::from_secs(180)),
            quality: None,
            source: None,
            has_local: false, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        };
        let mut state = ViewState::default();
        let base = || {
            vec![vec![MenuEntry {
                label: "Download".into(),
                icon: Some(Icon::Download),
                act: MenuItemAct::Track(TrackAct::Fetch),
            }]]
        };

        // Without usable YouTube account: omitted.
        let mut g = base();
        inject_youtube_save(&mut g, &track, &state);
        assert!(!g.iter().flatten().any(|e| e.act == MenuItemAct::SaveYoutube));

        // With usable YouTube account: placed right after Download.
        state.accounts.push(nikgob_view::AccountView {
            service: nikgob_view::Service::Youtube,
            registered: true,
            enabled: true,
            account: nikgob_view::Account::LoggedOut,
            usable: true,
            busy: false,
            error: None,
            audio: true,
            audio_refused_until_hm: None,
            paused_until: None,
            paused_until_hm: None,
            suggestions: None,
            suggestions_note: None,
            soloist: None,
        });
        let mut g = base();
        inject_youtube_save(&mut g, &track, &state);
        assert_eq!(
            g[0].iter().map(|e| e.act).collect::<Vec<_>>(),
            vec![MenuItemAct::Track(TrackAct::Fetch), MenuItemAct::SaveYoutube]
        );

        // Local track: omitted even with YouTube available.
        track.has_local = true;
        let mut g = base();
        inject_youtube_save(&mut g, &track, &state);
        assert!(!g.iter().flatten().any(|e| e.act == MenuItemAct::SaveYoutube));
    }

    #[test]
    fn closing_track_menu_is_not_interactable_and_ignores_drags() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let track = TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Song".into(),
            artist: "Artist".into(),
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
        };
        let state = ViewState::default();
        let mut shell = PhonePages::new();
        let mut menu = TrackMenu::default();
        menu.open(track, Route::Home);
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(392.0, 852.0));
        let mut t = 0.0;
        let mut step = |menu: &mut TrackMenu, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.016;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(*t), events, ..Default::default() },
                |ui| {
                    let _ = menu.show(ui.ctx(), &mut shell, &state, 0.0, &mut out);
                },
            );
            done.textures_delta.clear();
        };

        step(&mut menu, &mut t, Vec::new());
        menu.height.hold(LOW, t);
        step(&mut menu, &mut t, Vec::new());
        // Close while still mid-screen: must stop intercepting taps and drags immediately.
        menu.close();
        step(&mut menu, &mut t, Vec::new());
        let scrim_layer = egui::LayerId::new(Order::Foreground, Id::new("phone-track-menu-scrim"));
        let sheet_layer = egui::LayerId::new(Order::Foreground, Id::new("phone-track-menu"));
        assert_ne!(ctx.layer_id_at(pos2(196.0, 200.0)), Some(scrim_layer));
        assert_ne!(ctx.layer_id_at(pos2(196.0, 740.0)), Some(sheet_layer));

        let start = pos2(196.0, 740.0);
        step(
            &mut menu,
            &mut t,
            vec![
                egui::Event::PointerMoved(start),
                egui::Event::PointerButton { pos: start, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ],
        );
        assert!(menu.drag.is_none(), "closing track menu must not capture raw drags");
    }
}
