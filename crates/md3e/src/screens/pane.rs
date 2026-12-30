//! The supporting pane: Текст | Инфо.

use egui::{Rect, Ui};
use nikgob_view::{Command, QueueEntry, Route, TrackId, TrackInfo, TrackRow, ViewState};

use super::{
    PaneTab,
    chrome::{Chrome, PlayerAct, Where},
    common,
    pages::{TrackAct, widgets::Row},
};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, ConnectedGroup, IconButton, Leading, ListItem, LoadingIndicator, Menu, MenuItem, Size, Style, Switch,
        TooltipExt, anim,
        paint::{self, Radii},
    },
    tokens::Elevation,
};

mod queue_motion;

use queue_motion::{Change, PREV_GAP, PREV_LABEL, QueueMotion, Role, Seen, TAIL, current_top};

/// What the user asked of the pane this frame.
#[derive(Default)]
pub struct PaneOutput {
    /// Closed: the ✕ in the header or a click on the tab already open.
    pub closed: bool,
    /// The lyrics tab asked for its settings.
    pub configure_lyrics: bool,
}

pub fn show(
    ui: &mut Ui,
    state: &ViewState,
    tab: &mut PaneTab,
    bass: f32,
    out: &mut Vec<Command>,
) -> PaneOutput {
    // Only the parts turned on in Settings have a tab.
    let parts: Vec<PaneTab> = PaneTab::ALL.into_iter().filter(|t| t.on(&state.prefs)).collect();
    let tabs: Vec<&str> = parts
        .iter()
        .map(|t| match t {
            PaneTab::Lyrics => nikgob_core::i18n::screens().pane_lyrics_tab,
            PaneTab::Info => nikgob_core::i18n::screens().pane_info_tab,
        })
        .collect();
    let idx = parts.iter().position(|t| t == tab).unwrap_or(0);
    ui.add_space(8.0);
    // Tabs on the left, ✕ on the right.
    let close_w = Size::S.height();
    let row = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), close_w));
    let n = tabs.len().max(1) as f32;
    let gaps = 2.0 * (n - 1.0);
    let w = ((row.width() - gaps - close_w - 8.0) / n).floor();
    let mut gui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(row.min, egui::vec2(n * w + gaps, close_w)))
            .id_salt("pane-tabs-row"),
    );
    let mut closed = false;
    // No tabs while it closes after its last part was turned off.
    if !tabs.is_empty()
        && let Some(i) = ConnectedGroup::new("pane-tabs", &tabs)
            .equal_width(w)
            .reselect(true)
            .show(&mut gui, idx)
    {
        if i == idx {
            closed = true;
        } else {
            *tab = parts[i];
        }
    }
    let mut cui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(egui::pos2(row.right() - close_w, row.top()), egui::vec2(close_w, close_w)))
            .id_salt("pane-close-slot"),
    );
    if cui
        .add(IconButton::new(Icon::Close).size(Size::S).tooltip(nikgob_core::i18n::common().close).id_salt("pane-close"))
        .clicked()
    {
        closed = true;
    }
    ui.advance_cursor_after_rect(row);
    ui.add_space(12.0);
    let configure_lyrics = match tab {
        PaneTab::Lyrics => lyrics(ui, state, bass, out),
        PaneTab::Info => {
            info(ui, state, out);
            false
        }
    };
    PaneOutput { closed, configure_lyrics }
}

/// A queue row: cover, title, the artists and the album, each a link to
/// its page as in a track row (the pages they open, by link).
fn queue_item<'a>(t: &'a TrackRow, salt: impl egui::AsId) -> (ListItem<'a>, Vec<Route>) {
    let uri = t.cover.as_ref().map(|c| c.uri());
    let (line, links, routes) = queue_line(t);
    let item = ListItem::new(&t.title)
        .supporting(line)
        .supporting_links(links)
        .leading(Leading::Image(uri, Icon::MusicNote))
        .id_salt(salt);
    (item, routes)
}

/// The second line of a queue row ([`queue_item`]) with its links.
fn queue_line(t: &TrackRow) -> (String, Vec<std::ops::Range<usize>>, Vec<Route>) {
    let mut line = t.artist.clone();
    let (mut links, mut routes) = super::artist_links::library_spans(&t.artists, &t.artist);
    if let Some(a) = &t.album {
        let at = super::artist_links::append_source(&mut line, a);
        if let Some(r) = t.release_id {
            links.push(at);
            routes.push(Route::Release(r));
        }
    }
    (line, links, routes)
}

/// What a queue row's menu does: the queue's own rows, or a track's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QueueAct {
    /// «Слушать»: the queue goes on from this row.
    Play,
    /// «Сыграть следующим»: the row moves right after the track playing.
    Next,
    /// «Убрать из очереди».
    Remove,
    Track(TrackAct),
}

/// The menu of a queue row (its ⋮ and a right click): «Слушать» and
/// «Сыграть следующим» (moved right after the track playing, unless it is
/// there already), then the track's one list as every list has it (less
/// its own «Сыграть следующим» / «В очередь»: it is in the queue, and of
/// the speed: it does not play), and «Убрать из очереди» last. The playing
/// row has the player's menu.
fn queue_menu_rows(ctx: &egui::Context, e: &QueueEntry, state: &ViewState) -> Vec<Row<QueueAct>> {
    use super::pages as p;
    let t = &e.track;
    let mut rows = vec![Row::Item(QueueAct::Play, MenuItem::new(nikgob_core::i18n::common().play).icon(Icon::PlayArrow))];
    let first = state.queue.next.first().map(|n| n.entry) == Some(e.entry);
    if state.queue.current_entry.is_some_and(|c| c != e.entry) && !first {
        rows.push(Row::Item(QueueAct::Next, MenuItem::new(nikgob_core::i18n::menus().play_next).icon(Icon::QueueMusic)));
    }
    rows.push(Row::Divider);
    let wish = p::widgets::WishIndex::of(ctx, &state.downloads.wishlist);
    let track = p::library_track_rows(t, p::LibraryRowsOf::of(state, t, &wish));
    // Nothing that leads back to the page beside the pane.
    let also = state.also_on.get(&t.id).map(|(r, _)| *r);
    let track = p::here(ctx).trim(track, t, also, Some);
    let track = p::placed(track, &state.prefs.track_menu, |a| a.menu_item(t.has_local && !t.temporary));
    rows.extend(track.into_iter().filter(|r| !matches!(r, Row::Item(TrackAct::Next | TrackAct::Queue, _))).map(|r| r.map(&mut QueueAct::Track)));
    // With «Разные песни»: one last group.
    if !matches!(rows.last(), Some(Row::Item(QueueAct::Track(TrackAct::Apart), _))) {
        rows.push(Row::Divider);
    }
    rows.push(Row::Item(QueueAct::Remove, MenuItem::new(nikgob_core::i18n::screens().remove_from_queue).icon(Icon::Close)));
    rows
}

#[allow(clippy::too_many_arguments)]
fn queue_apply(
    ctx: &egui::Context,
    act: QueueAct,
    e: &QueueEntry,
    state: &ViewState,
    chrome: &mut Chrome,
    anchor: Rect,
    out: &mut Vec<Command>,
) {
    match act {
        QueueAct::Play => out.push(Command::PlayQueueEntry(e.entry)),
        QueueAct::Next => {
            if let Some(cur) = state.queue.current_entry {
                out.push(Command::MoveInQueue { entry: e.entry, anchor: cur, after: true });
            }
        }
        QueueAct::Remove => out.push(Command::RemoveFromQueue(e.entry)),
        // «Источник и качество» of a row that is not playing: its own
        // window ([`Chrome::apply_track`]).
        QueueAct::Track(a) => chrome.apply_track(ctx, a, &e.track, state, anchor, Where::Bar, out),
    }
}

/// A movable queue row (a drag handle; ⋮ and ✕ under the pointer, so the
/// narrow pane keeps the titles whole); played ones are dimmed. Returns its
/// rect and whether its handle is dragged / was released.
fn queue_row(ui: &mut Ui, e: &QueueEntry, played: bool, state: &ViewState, chrome: &mut Chrome, out: &mut Vec<Command>) -> (Rect, bool, bool) {
    let entry = e.entry;
    // Hovered last frame, or its ⋮ menu is open (the pointer is on the menu).
    let key = ui.id().with(("q-actions", entry));
    let show_actions = ui.ctx().data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    ui.scope(|ui| {
        if played {
            ui.multiply_opacity(0.6);
        }
        let mut more = None;
        let (item, links) = queue_item(&e.track, ("q", entry));
        let o = item
            .muted(played)
            .drag_handle(true)
            .trailing(|ui| {
                if !show_actions {
                    return;
                }
                if ui
                    .add(
                        IconButton::new(Icon::Close)
                            .size(Size::Xs)
                            .tooltip(nikgob_core::i18n::screens().remove_from_queue)
                            .id_salt(("q-x", entry)),
                    )
                    .clicked()
                {
                    out.push(Command::RemoveFromQueue(entry));
                }
                more = Some(ui.add(IconButton::new(Icon::MoreVert).size(Size::Xs).tooltip(nikgob_core::i18n::common().more).id_salt(("q-more", entry))));
            })
            .show(ui);
        if let Some(r) = o.link_clicked.and_then(|k| links.get(k).cloned()) {
            chrome.nav = Some(r);
        }
        if o.response.double_clicked() {
            out.push(Command::PlayQueueEntry(entry));
        }
        // Why a radio or a mix picked it: its first pick and new music.
        if let Some(why) = &e.why {
            o.response.clone().md3_tooltip(why, None);
        }
        let mut menu_open = false;
        let ctx = ui.ctx().clone();
        if let Some(m) = &more
            && !Menu::attach_idle(m, ("q-menu", entry))
        {
            let (menu, acts) = super::pages::widgets::menu_of(("q-menu", entry), queue_menu_rows(&ctx, e, state));
            if let Some(act) = menu.align_right(true).attach(m).and_then(|i| acts.get(i).copied()) {
                queue_apply(&ctx, act, e, state, chrome, m.rect, out);
            }
            menu_open = ui.ctx().data(|d| d.get_temp::<bool>(m.id.with("md3e-menu-open"))).unwrap_or(false);
        }
        if !Menu::context_idle(&o.response, ("q-ctx", entry)) {
            let (menu, acts) = super::pages::widgets::menu_of(("q-ctx", entry), queue_menu_rows(&ctx, e, state));
            if let Some(act) = menu.context_menu(&o.response).and_then(|i| acts.get(i).copied()) {
                let at = Rect::from_center_size(ctx.pointer_latest_pos().unwrap_or(o.rect.center()), egui::vec2(1.0, 1.0));
                queue_apply(&ctx, act, e, state, chrome, at, out);
            }
        }
        let now = (!crate::suppress_hover(&ctx) && o.response.contains_pointer()) || menu_open;
        if now != show_actions {
            ui.ctx().data_mut(|d| d.insert_temp(key, now));
            ui.ctx().request_repaint();
        }
        let (drag, drop) = o.handle.as_ref().map_or((false, false), |h| (h.dragged(), h.drag_stopped()));
        (o.rect, drag, drop)
    })
    .inner
}

/// How tall a queue row is (two lines beside a cover).
const QUEUE_ROW_H: f32 = crate::components::list::TWO_LINE;

/// The queue's motion for one frame ([`queue_motion`]): the change running
/// and how far in, and what gets painted in sight (for the next one).
struct ListMotion {
    change: Option<Change>,
    t: f32,
    motion: crate::Motion,
    clip: Rect,
    ppp: f32,
    seen: Vec<Seen>,
}

#[derive(Clone, Copy, Debug)]
struct DesktopDrag {
    entry: u64,
    from: usize,
    to: usize,
    grab_offset_y: f32,
}

#[derive(Clone, Copy, Debug)]
enum LiftedKind {
    Prev(usize),
    Current,
    Next(usize),
}

#[derive(Clone, Copy, Debug)]
struct LiftedRow {
    idx: usize,
    slot: Rect,
    kind: LiftedKind,
}

/// The room between the queue's sections, measured each frame: from the
/// last history row's slot to the playing track's, and from it to the
/// first upcoming row's. A row dragged across a boundary displaces its
/// neighbours by these, not by one row, so nothing overlaps the labels
/// («Прослушано», «Сейчас играет», «Далее»).
#[derive(Clone, Copy, Debug, Default)]
struct SectionGaps {
    to_current: f32,
    to_next: f32,
}

/// The way a row at `idx` slides while `held` drags another: up into the
/// slot of the row above it when pushed up, down into the next one's
/// when pushed down. `up_into` is that slot's top (exact, so it carries
/// a section's label and gaps); `down_delta` the distance down, which is
/// one step inside a section and the gap across a boundary.
fn drag_shift_target(held: Option<DesktopDrag>, idx: usize, step: f32, own: f32, up_into: Option<f32>, down_delta: f32) -> f32 {
    match held {
        Some(d) if d.from < d.to && idx > d.from && idx <= d.to => up_into.map_or(-step, |top| top - own),
        Some(d) if d.to < d.from && idx >= d.to && idx < d.from => down_delta,
        _ => 0.0,
    }
}

fn drag_shift_anim(
    ui: &Ui,
    entry: u64,
    held: Option<DesktopDrag>,
    idx: usize,
    step: f32,
    own: f32,
    up_into: Option<f32>,
    down_delta: f32,
) -> f32 {
    let shift_id = ui.id().with(("q-drag-shift", entry));
    let target = drag_shift_target(held, idx, step, own, up_into, down_delta);
    let theme = Theme::get(ui.ctx());
    let has_anim = ui.ctx().data(|d| d.get_temp::<nikgob_motion::Animated<f32>>(shift_id).is_some());
    if held.is_none() && !has_anim {
        return 0.0;
    }
    if !has_anim {
        // The first displaced frame springs out from the row's own slot,
        // not from the one it is being pushed into.
        ui.ctx().data_mut(|d| d.insert_temp(shift_id, nikgob_motion::Animated::new(0.0, theme.motion.default_spatial)));
    }
    anim::f32(ui.ctx(), shift_id, target, theme.motion.default_spatial)
}

impl ListMotion {
    /// Lays out `add` where the cursor is, `h` tall (a guess will do for
    /// what is not a row), moved and faded as its part in a change says:
    /// `rel` is its place from the playing track's block, `rank` how many
    /// rows away it is, `below` whether it comes after it. Returns its
    /// unmoved place and what `add` returned.
    #[allow(clippy::too_many_arguments)]
    fn place<R>(
        &mut self,
        ui: &mut Ui,
        h: f32,
        entry: u64,
        rel: f32,
        rank: usize,
        below: bool,
        played: bool,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> (Rect, R) {
        self.place_shifted(ui, h, entry, rel, rank, below, played, 0.0, add)
    }

    #[allow(clippy::too_many_arguments)]
    fn place_shifted<R>(
        &mut self,
        ui: &mut Ui,
        h: f32,
        entry: u64,
        rel: f32,
        rank: usize,
        below: bool,
        played: bool,
        extra_dy: f32,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> (Rect, R) {
        let slot = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), h));
        let role = match self.change.as_mut() {
            Some(c) => c.role(entry, rel, rank, below, slot.intersects(self.clip)),
            None => Role::Still,
        };
        let (dy, alpha) = role.at(self.t, &self.motion);
        let total_dy = ((dy + extra_dy) * self.ppp).round() / self.ppp;
        let mut child = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(slot.translate(egui::vec2(0.0, total_dy)))
                .id_salt(("q-slot", entry)),
        );
        if alpha < 1.0 {
            child.multiply_opacity(alpha);
        }
        let inner = add(&mut child);
        let painted = child.min_rect();
        let place = painted.translate(egui::vec2(0.0, -total_dy));
        ui.advance_cursor_after_rect(place);
        if alpha >= 0.5 && painted.intersects(self.clip) {
            self.seen.push(Seen { entry, y: painted.top() - self.clip.top(), played });
        }
        (place, inner)
    }
}

/// The rows of `entries`, one under another: those in sight (see
/// [`Shown`](super::pages::widgets::Shown)) and the one dragged (`held`)
/// are laid out by `row` in their slot, the others only take their room.
/// Every row's rect goes into `rows`, for the drag and drop. `anchor` is
/// where the playing track's block starts when the rows come after it;
/// `None`: they are the history above it.
#[allow(clippy::too_many_arguments)]
fn queue_rows(
    ui: &mut Ui,
    key: &str,
    entries: &[QueueEntry],
    held: Option<DesktopDrag>,
    played: bool,
    anchor: Option<f32>,
    lm: &mut ListMotion,
    rows: &mut Vec<(u64, Rect)>,
    lifted: &mut Option<LiftedRow>,
    gaps: SectionGaps,
    current_at: Option<usize>,
    mut row: impl FnMut(&mut Ui, &QueueEntry, Rect, &mut Vec<(u64, Rect)>),
) {
    use super::pages::widgets::{Shown, span_range};
    let step = QUEUE_ROW_H + ui.spacing().item_spacing.y;
    let clip = ui.clip_rect();
    let start = ui.cursor().top();
    let n = entries.len();
    let (anchor, below) = match anchor {
        Some(a) => (a, true),
        None => (start + n as f32 * step + PREV_GAP, false),
    };
    let now = span_range(n, start, step, QUEUE_ROW_H, clip.top(), clip.bottom());
    let shown = Shown::of(ui.ctx(), ui.id().with(("q-rows", key)), now);
    for (i, e) in entries.iter().enumerate() {
        let idx = rows.len();
        if held.is_some_and(|d| d.entry == e.entry) {
            let (_, slot) = ui.allocate_space(egui::vec2(ui.available_width(), QUEUE_ROW_H));
            rows.push((e.entry, slot));
            *lifted = Some(LiftedRow {
                idx,
                slot,
                kind: if played { LiftedKind::Prev(i) } else { LiftedKind::Next(i) },
            });
            continue;
        }
        if shown.contains(i) {
            let slot = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), QUEUE_ROW_H));
            let rank = if below { i + 1 } else { n - i };
            // Up, the row lands in the slot of the one above it, already
            // laid out; down, in the slot of the one below, laid out only
            // later — one step inside a section, the measured room to the
            // playing track's section across that boundary.
            let up_into = idx.checked_sub(1).and_then(|p| rows.get(p)).map(|(_, r)| r.top());
            let down_delta = if current_at.is_some_and(|c| idx + 1 == c) && gaps.to_current > 1.0 { gaps.to_current } else { step };
            let drag_dy = drag_shift_anim(ui, e.entry, held, idx, step, slot.top(), up_into, down_delta);
            lm.place_shifted(ui, QUEUE_ROW_H, e.entry, slot.top() - anchor, rank, below, played, drag_dy, |ui| {
                row(ui, e, slot, rows)
            });
        } else {
            let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), QUEUE_ROW_H));
            rows.push((e.entry, rect));
        }
    }
}

/// The rows a change took out of sight, where they were, fading out.
/// `anchor`: where the playing track's block is painted.
fn queue_ghosts(ui: &mut Ui, q: &nikgob_view::QueueView, lm: &ListMotion, anchor: Option<f32>) {
    let Some(c) = &lm.change else {
        return;
    };
    let alpha = Change::ghost_alpha(lm.t, &lm.motion);
    if c.ghosts.is_empty() || alpha < 0.01 {
        return;
    }
    let s = Theme::get(ui.ctx()).scheme;
    let span = ui.max_rect();
    for (g, at) in c.ghosts.iter().zip(&c.ghost_at) {
        let y = match (c.anchored, anchor) {
            (true, Some(a)) => a + g.y,
            (true, None) => continue,
            (false, _) => lm.clip.top() + g.y,
        };
        let rect = Rect::from_min_size(egui::pos2(span.left(), y), egui::vec2(span.width(), QUEUE_ROW_H));
        if !rect.intersects(lm.clip) {
            continue;
        }
        let mut gui = ui.new_child(egui::UiBuilder::new().max_rect(rect).id_salt(("q-ghost", g.entry)));
        gui.multiply_opacity(if g.played { alpha * 0.6 } else { alpha });
        match (g.entry, at) {
            (PREV_LABEL, _) => {
                common::label(&mut gui, nikgob_core::i18n::screens().played_section, TypeRole::TitleSmall, s.on_surface_variant);
            }
            (_, Some((prev, i))) => {
                let e = if *prev { &q.prev[*i] } else { &q.next[*i] };
                queue_item(&e.track, ("q-ghost", e.entry)).0.muted(g.played).show(&mut gui);
            }
            _ => {}
        }
    }
}

pub(super) fn queue(ui: &mut Ui, state: &ViewState, chrome: &mut Chrome, out: &mut Vec<Command>) {
    let q = &state.queue;
    // A radio says so above the list, and where it picks from; autoplay
    // can be switched off right there.
    if let Some(r) = &q.radio {
        match &r.wave {
            Some(w) => wave_header(ui, r, w, state, chrome, out),
            None => {
                if radio_header(ui, r, state, chrome, out) {
                    out.push(Command::SetPref(nikgob_view::PrefPatch::Autoplay(false)));
                }
            }
        }
        ui.add_space(8.0);
    }
    let bottom_h = 56.0;
    let list_h = ui.available_height() - bottom_h;
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let motion_id = ui.id().with("q-motion");
    let mut mo = ctx.data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<QueueMotion>(motion_id)));
    let frame = ctx.cumulative_frame_nr();
    let now = anim::now(&ctx);
    let shuffle = state.player.shuffle;
    // Shown last frame too (not just come back to).
    let fresh = mo.known && frame <= mo.frame + 1;
    // The history must not push the current track out of view: it goes
    // to the top whenever it changes (and on first show), or when shuffle
    // turned on or off out of sight; not when a row is removed or moved.
    let jump = !mo.known
        || mo.current != q.current_entry
        || (mo.shuffle != shuffle && !fresh)
        || (mo.next_was_empty && !q.next.is_empty());
    let mut area = egui::ScrollArea::vertical()
        .id_salt("queue-scroll")
        .max_height(list_h)
        .auto_shrink([false, false]);
    if !crate::is_phone(&ctx) {
        use egui::containers::scroll_area::ScrollSource;
        area = area.scroll_source(ScrollSource::MOUSE_WHEEL | ScrollSource::SCROLL_BAR);
    }
    if jump {
        mo.change = None;
    } else if mo.shuffle != shuffle && q.current.is_some() {
        // Shuffle on or off in sight: the list changes around the playing
        // track, which stays where it is.
        let step = QUEUE_ROW_H + ui.spacing().item_spacing.y;
        let top = current_top(q.prev.len(), mo.head, step);
        area = area.vertical_scroll_offset(mo.begin(now, top, QUEUE_ROW_H, &theme.motion, theme.reduced_motion));
    }
    mo.known = true;
    mo.frame = frame;
    mo.current = q.current_entry;
    mo.shuffle = shuffle;
    mo.next_was_empty = q.next.is_empty();
    let t = mo.change.as_ref().map_or(0.0, |c| (now - c.started) as f32);
    let ppp = ctx.pixels_per_point();
    let shift = mo.change.as_ref().map_or(0.0, |c| (c.shift_at(t) * ppp).round() / ppp);
    let mut seen = std::mem::take(&mut mo.seen);
    seen.clear();
    let mut lm = ListMotion { change: mo.change.take(), t, motion: theme.motion, clip: Rect::NOTHING, ppp, seen };
    let mut head = mo.head;
    let mut anchor = None;
    let output = area.show(ui, |ui| {
        lm.clip = ui.clip_rect();
        // Everything moves together while the list glides.
        let room = ui.available_rect_before_wrap();
        let mut list = ui.new_child(
            egui::UiBuilder::new()
                .max_rect(room.translate(egui::vec2(0.0, shift)))
                .id_salt("q-list"),
        );
        anchor = queue_list(&mut list, state, chrome, out, &mut lm, jump, &mut head);
        ui.advance_cursor_after_rect(list.min_rect().translate(egui::vec2(0.0, -shift)));
    });
    let prev_scroll = mo.scroll;
    mo.scroll = output.state.offset.y;
    if !jump && !crate::is_phone(&ctx) {
        crate::report_scroll_delta(&ctx, mo.scroll - prev_scroll);
    }
    mo.view_h = output.inner_rect.height();
    mo.head = head;
    mo.anchor = anchor.map(|a| a - lm.clip.top());
    mo.seen = lm.seen;
    mo.change = lm.change;
    mo.end_first_frame(mo.scroll);
    if mo.change.as_ref().is_some_and(|c| c.done(t)) {
        mo.change = None;
    }
    if mo.change.is_some() {
        ctx.request_repaint();
    }
    ctx.data_mut(|d| d.insert_temp(motion_id, mo));
    ui.add_space(8.0);
    ui.horizontal(|ui| {
        if ui
            .add(Button::new(nikgob_core::i18n::player().clear).style(Style::Tonal).id_salt("q-clear"))
            .clicked()
        {
            out.push(Command::ClearQueue);
        }
        if ui
            .add(
                Button::new(nikgob_core::i18n::player().save_as_playlist)
                    .style(Style::Tonal)
                    .id_salt("q-save"),
            )
            .clicked()
        {
            let name = state.player.origin.save_name();
            chrome.ask_save_queue(name.as_deref().unwrap_or(nikgob_core::i18n::common_in(state.prefs.resolved_locale()).queue));
        }
    });
}

/// The queue's list inside its scroll area. `jump`: bring the playing
/// track to the top. `head` is kept up to date with the room between the
/// playing track's block and its row. Returns where that block is painted.
fn queue_list(
    ui: &mut Ui,
    state: &ViewState,
    chrome: &mut Chrome,
    out: &mut Vec<Command>,
    lm: &mut ListMotion,
    jump: bool,
    head: &mut f32,
) -> Option<f32> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let q = &state.queue;
    let step = QUEUE_ROW_H + ui.spacing().item_spacing.y;
    // The queue is a temporary playlist: every row (including the currently
    // playing track) can be dragged anywhere across prev/current/next without
    // interrupting playback. Rows in queue order: (entry, unshifted slot rect).
    let mut rows: Vec<(u64, Rect)> = Vec::new();
    // Index into `rows` of the row whose handle is dragged / was released.
    let mut dragging = None;
    let mut dropped = None;
    let mut current_pick = None;
    let mut current_link = None;
    let mut anchor = None;
    let mut lifted: Option<LiftedRow> = None;
    let drag_key = ui.id().with("q-dragged");
    let held = ui.ctx().data(|d| d.get_temp::<DesktopDrag>(drag_key));
    if held.is_some() {
        crate::set_control_drag(ui.ctx());
    }
    // The distances a row crosses between the sections, as measured on the
    // last frame (they do not change while a drag is on): this frame's
    // reading is stored before the next frame drags anything.
    let gap_key = ui.id().with("q-section-gaps");
    let gaps = ui.ctx().data(|d| d.get_temp::<SectionGaps>(gap_key)).unwrap_or_default();
    let mut cur_top: Option<f32> = None;
    let mut row = |ui: &mut Ui, e: &QueueEntry, played: bool, slot: Rect, rows: &mut Vec<(u64, Rect)>| {
        let (rect, drag, drop) = queue_row(ui, e, played, state, chrome, out);
        debug_assert_eq!(rect.height(), QUEUE_ROW_H, "queue rows are of one height");
        if drag {
            dragging = Some(rows.len());
        }
        if drop {
            dropped = Some(rows.len());
        }
        rows.push((e.entry, slot));
    };
    // What already played, dimmed, above the current track; a
    // double click goes back to it.
    if !q.prev.is_empty() {
        let n = q.prev.len();
        let rel = -(PREV_GAP + n as f32 * step + *head);
        lm.place(ui, 20.0, PREV_LABEL, rel, n + 1, false, false, |ui| {
            common::label(ui, nikgob_core::i18n::screens().played_section, TypeRole::TitleSmall, s.on_surface_variant)
        });
        ui.add_space(4.0);
        queue_rows(ui, "prev", &q.prev, held, true, None, lm, &mut rows, &mut lifted, gaps, q.current.is_some().then_some(q.prev.len()), |ui, e, slot, rows| {
            row(ui, e, true, slot, rows)
        });
        ui.add_space(PREV_GAP);
    }
    let mut cur_dragging = None;
    let mut cur_dropped = None;
    let can_drag_current = q.current_entry.is_some() && (!q.prev.is_empty() || !q.next.is_empty());
    if let Some(t) = &q.current {
        let top = ui.cursor().min.y;
        anchor = Some(top);
        common::label(ui, nikgob_core::i18n::player().now_playing, TypeRole::TitleSmall, s.on_surface_variant);
        ui.add_space(4.0);
        let cur_idx = rows.len();
        let is_held_current = q.current_entry.is_some_and(|e| held.is_some_and(|d| d.entry == e));
        if is_held_current
            && let Some(entry) = q.current_entry
        {
            let (_, slot) = ui.allocate_space(egui::vec2(ui.available_width(), QUEUE_ROW_H));
            *head = slot.top() - top;
            cur_top = Some(slot.top());
            rows.push((entry, slot));
            lifted = Some(LiftedRow { idx: cur_idx, slot, kind: LiftedKind::Current });
        } else {
            let slot = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), QUEUE_ROW_H));
            cur_top = Some(slot.top());
            let up_into = cur_idx.checked_sub(1).and_then(|p| rows.get(p)).map(|(_, r)| r.top());
            let to_next = if gaps.to_next > 1.0 { gaps.to_next } else { step };
            let drag_dy = q
                .current_entry
                .map_or(0.0, |entry| drag_shift_anim(ui, entry, held, cur_idx, step, slot.top(), up_into, to_next));
            let mut cui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(slot.translate(egui::vec2(0.0, drag_dy)))
                    .id_salt("q-current-slot"),
            );
            let (item, links) = queue_item(t, "q-current");
            let o = item.selected(true).drag_handle(can_drag_current).show(&mut cui);
            let unshifted = o.rect.translate(egui::vec2(0.0, -drag_dy));
            ui.advance_cursor_after_rect(unshifted);
            *head = unshifted.top() - top;
            current_link = o.link_clicked.and_then(|k| links.get(k).cloned());
            if let Some(why) = &q.current_why {
                o.response.clone().md3_tooltip(why, None);
            }
            // The player's menu (the same as the bar's ⋮). Done after
            // the rows: they hold `chrome` and `out` meanwhile.
            if !Menu::context_idle(&o.response, "q-ctx-current") {
                let top = (state.karaoke.available && state.player.current.is_some())
                    .then_some(super::chrome::Act::Karaoke);
                let rows = Chrome::player_rows(ui.ctx(), t, state, top.as_slice(), true, false);
                let (menu, acts) = super::pages::widgets::menu_of("q-ctx-current", rows);
                current_pick = menu.context_menu(&o.response).and_then(|i| acts.get(i).copied()).map(|a: PlayerAct| (a, t));
            }
            if let Some(entry) = q.current_entry {
                if let Some(h) = o.handle.as_ref() {
                    if h.dragged() {
                        cur_dragging = Some(cur_idx);
                    }
                    if h.drag_stopped() {
                        cur_dropped = Some(cur_idx);
                    }
                }
                rows.push((entry, unshifted));
            }
            if jump {
                let r = Rect::from_min_max(egui::pos2(unshifted.left(), top), unshifted.max);
                ui.scroll_to_rect(r, Some(egui::Align::TOP));
            }
        }
        ui.add_space(12.0);
    }
    // The room to the playing track's section, for the next frame's drags
    // across it (this frame the history's rows read the last one).
    if let Some(top) = cur_top
        && let Some((_, last_prev)) = rows.iter().rev().find(|(_, r)| r.top() < top)
    {
        ui.ctx().data_mut(|d| d.insert_temp(gap_key, SectionGaps { to_current: top - last_prev.top(), ..gaps }));
    }
    let after = anchor.unwrap_or_else(|| ui.cursor().top());
    let extending = q.radio.as_ref().is_some_and(|r| r.extending);
    if q.next.is_empty() && !extending {
        common::label(ui, nikgob_core::i18n::screens().nothing_next, TypeRole::BodyMedium, s.on_surface_variant);
    } else if !q.next.is_empty() {
        common::label(ui, nikgob_core::i18n::screens().next_section, TypeRole::TitleSmall, s.on_surface_variant);
        ui.add_space(4.0);
        // And the room from the playing track's row to the first upcoming
        // one, past the «Далее» label.
        if let Some(top) = cur_top {
            let first_next = ui.cursor().top();
            let mut measured = ui.ctx().data(|d| d.get_temp::<SectionGaps>(gap_key)).unwrap_or_default();
            measured.to_next = first_next - top;
            ui.ctx().data_mut(|d| d.insert_temp(gap_key, measured));
        }
        queue_rows(ui, "next", &q.next, held, false, Some(after), lm, &mut rows, &mut lifted, gaps, None, |ui, e, slot, rows| {
            row(ui, e, false, slot, rows)
        });
    }
    drop(row);
    dragging = dragging.or(cur_dragging);
    dropped = dropped.or(cur_dropped);
    // The radio is looking for the next tracks (said where they will
    // appear), or the queue ends and autoplay follows: one part, moved
    // with the rows.
    let show_autoplay = q.radio.is_none() && state.player.repeat == nikgob_view::Repeat::Off;
    if extending || show_autoplay {
        let rel = ui.cursor().top() - after;
        lm.place(ui, 48.0, TAIL, rel, q.next.len() + 1, true, false, |ui| {
            if extending {
                extending_row(ui);
            }
            if show_autoplay {
                autoplay_block(ui, state, chrome, out);
            }
        });
    }
    // On a change's first frame, what was in sight and is no more is
    // known now: it fades out where it was.
    if let Some(c) = lm.change.as_mut().filter(|c| c.first) {
        c.end_first();
        let find = |entry: u64| {
            q.prev
                .iter()
                .position(|e| e.entry == entry)
                .map(|i| (true, i))
                .or_else(|| q.next.iter().position(|e| e.entry == entry).map(|i| (false, i)))
        };
        c.ghost_at = c.ghosts.iter().map(|g| find(g.entry)).collect();
    }
    queue_ghosts(ui, q, lm, anchor);
    if rows.is_empty() {
        ui.ctx().data_mut(|d| d.remove::<DesktopDrag>(drag_key));
        if let Some(r) = current_link {
            chrome.nav = Some(r);
        }
        if let Some((act, t)) = current_pick {
            let at = Rect::from_center_size(ui.ctx().pointer_latest_pos().unwrap_or_default(), egui::vec2(1.0, 1.0));
            chrome.pick(&ui.ctx().clone(), act, t, state, at, Where::Bar, out);
        }
        return anchor;
    }

    // The row under the pointer is where the dragged one lands:
    // after it when dragged down, before it when dragged up.
    let last = rows.len() - 1;
    let target_at = |y: f32| rows.iter().position(|(_, r)| y < r.bottom()).unwrap_or(last);
    let pointer = ui.ctx().pointer_latest_pos();

    // Paint the lifted dragged row last so it floats cleanly above all
    // displaced sibling rows with MD3E Level3 elevation and soft drop highlight.
    if let (Some(lift), Some(drag)) = (lifted, held) {
        let center_y = pointer.map_or(lift.slot.center().y, |p| p.y - drag.grab_offset_y);
        let to = target_at(center_y);
        let slot_rect = rows[to].1.shrink2(egui::vec2(6.0, 2.0));
        paint::container(
            ui.painter(),
            slot_rect,
            Radii::all(12.0),
            s.primary.gamma_multiply(if to != lift.idx { 0.10 } else { 0.05 }),
            egui::Stroke::new(1.25, s.primary.gamma_multiply(if to != lift.idx { 0.40 } else { 0.16 })),
        );

        let min_y = lm.clip.top().min(lift.slot.top());
        let max_y = (lm.clip.bottom() - QUEUE_ROW_H).max(min_y);
        let float_top = (center_y - QUEUE_ROW_H * 0.5).clamp(min_y, max_y);
        let float_rect = Rect::from_min_size(egui::pos2(lift.slot.left(), float_top), egui::vec2(lift.slot.width(), QUEUE_ROW_H));
        let plate = float_rect.shrink2(egui::vec2(4.0, 0.0));
        let radii = Radii::all(14.0);
        paint::shadow(ui.painter(), plate, radii, Elevation::Level3);
        paint::container(
            ui.painter(),
            plate,
            radii,
            s.surface_container_high,
            egui::Stroke::new(1.0, s.primary.gamma_multiply(0.32)),
        );
        match lift.kind {
            LiftedKind::Prev(i) => {
                if let Some(e) = q.prev.get(i) {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(float_rect).id_salt(("q-slot", e.entry)));
                    let (_, drag_on, drop_on) = queue_row(&mut child, e, true, state, chrome, out);
                    if drag_on {
                        dragging = Some(lift.idx);
                    }
                    if drop_on {
                        dropped = Some(lift.idx);
                    }
                }
            }
            LiftedKind::Next(i) => {
                if let Some(e) = q.next.get(i) {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(float_rect).id_salt(("q-slot", e.entry)));
                    let (_, drag_on, drop_on) = queue_row(&mut child, e, false, state, chrome, out);
                    if drag_on {
                        dragging = Some(lift.idx);
                    }
                    if drop_on {
                        dropped = Some(lift.idx);
                    }
                }
            }
            LiftedKind::Current => {
                if let Some(t) = &q.current {
                    let mut cui = ui.new_child(egui::UiBuilder::new().max_rect(float_rect).id_salt("q-current-slot"));
                    let (item, links) = queue_item(t, "q-current");
                    let o = item.selected(true).drag_handle(true).show(&mut cui);
                    current_link = o.link_clicked.and_then(|k| links.get(k).cloned());
                    if let Some(h) = o.handle.as_ref() {
                        if h.dragged() {
                            dragging = Some(lift.idx);
                        }
                        if h.drag_stopped() {
                            dropped = Some(lift.idx);
                        }
                    }
                }
            }
        }
        if dropped.is_none() && !ui.ctx().input(|i| i.pointer.primary_down()) {
            dropped = Some(lift.idx);
            dragging = None;
        }
    }

    if let Some(r) = current_link {
        chrome.nav = Some(r);
    }
    if let Some((act, t)) = current_pick {
        let at = Rect::from_center_size(ui.ctx().pointer_latest_pos().unwrap_or_default(), egui::vec2(1.0, 1.0));
        chrome.pick(&ui.ctx().clone(), act, t, state, at, Where::Bar, out);
    }

    let grab_offset_y = match (held, dragging, pointer) {
        (Some(d), Some(from), _) if d.entry == rows[from].0 => d.grab_offset_y,
        (_, Some(from), Some(p)) => (p.y - rows[from].1.center().y).clamp(-QUEUE_ROW_H * 0.45, QUEUE_ROW_H * 0.45),
        (Some(d), _, _) => d.grab_offset_y,
        _ => 0.0,
    };

    match dragging {
        Some(from) => {
            crate::set_control_drag(ui.ctx());
            let to = pointer.map_or(from, |p| target_at(p.y - grab_offset_y));
            if let Some(p) = pointer {
                let dt = ui.ctx().input(|i| i.stable_dt).clamp(1.0 / 240.0, 0.05);
                let step = 520.0 * dt;
                if p.y < lm.clip.top() + 48.0 {
                    ui.scroll_with_delta(egui::vec2(0.0, step));
                } else if p.y > lm.clip.bottom() - 48.0 {
                    ui.scroll_with_delta(egui::vec2(0.0, -step));
                }
            }
            ui.ctx().data_mut(|d| {
                d.insert_temp(drag_key, DesktopDrag { entry: rows[from].0, from, to, grab_offset_y });
            });
            ui.ctx().request_repaint();
        }
        None => {
            ui.ctx().data_mut(|d| d.remove::<DesktopDrag>(drag_key));
        }
    }
    if let (Some(from), Some(p)) = (dropped, pointer) {
        let to = target_at(p.y - grab_offset_y);
        if to != from {
            out.push(Command::MoveInQueue { entry: rows[from].0, anchor: rows[to].0, after: to > from });
            // The displaced rows keep their shift springs: the runtime
            // answers a frame later, and clearing them here would snap
            // the list one row back before it lands. With the new order,
            // the same springs glide every row into place.
        }
    }
    anchor
}

/// The end of a queue that is no radio: «Автовоспроизведение» with its
/// switch, and while it is on, where its tracks will come from.
fn autoplay_block(ui: &mut Ui, state: &ViewState, chrome: &mut Chrome, out: &mut Vec<Command>) {
    let p = &state.prefs;
    ui.add_space(12.0);
    let head = Header {
        title: nikgob_core::i18n::screens().autoplay,
        hover: if p.autoplay { nikgob_core::i18n::screens().autoplay_on_hover } else { nikgob_core::i18n::screens().autoplay_off_hover },
        switch: Some(p.autoplay),
        source: p.autoplay.then_some(nikgob_view::RadioKind::Autoplay),
        salt: "q-autoplay",
        edge: false,
    };
    if let Some(on) = header(ui, head, state, chrome, out)
        && on != p.autoplay
    {
        out.push(Command::SetPref(nikgob_view::PrefPatch::Autoplay(on)));
    }
    ui.add_space(8.0);
}

/// A radio's (or autoplay's) header line, laid out like a row of the
/// queue so it reads as part of the list.
struct Header<'a> {
    title: &'a str,
    /// What the line means, on hover of the title.
    hover: &'a str,
    /// Autoplay's switch, and whether it is on.
    switch: Option<bool>,
    /// Where the tracks come from, as a menu under the title.
    source: Option<nikgob_view::RadioKind>,
    salt: &'a str,
    /// The icon at the content's edge and the title next to it (a header
    /// with chips under it, starting there), not in the rows' columns.
    edge: bool,
}

/// How tall a header is with a source line under its title, and without.
const HEADER_H: f32 = 48.0;
const HEADER_ONE_LINE_H: f32 = 40.0;

/// Draws `h`: the radio icon in the covers' column, the title in the
/// titles' column, under it where the tracks come from («Похожее из твоей
/// библиотеки ⌄», a menu of the choices bound to the same prefs as
/// Settings, and the way to autoplay's settings), the switch at the end.
/// Returns the switch's state after this frame.
fn header(ui: &mut Ui, h: Header<'_>, state: &ViewState, chrome: &mut Chrome, out: &mut Vec<Command>) -> Option<bool> {
    use super::pages::{SettingId, settings_help};
    let s = Theme::get(ui.ctx()).scheme;
    let height = if h.source.is_some() { HEADER_H } else { HEADER_ONE_LINE_H };
    let row = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), height));
    let cover_x = if h.edge { row.left() + 16.0 + 12.0 } else { row.left() + 16.0 + 28.0 };
    let icon = Rect::from_center_size(egui::pos2(cover_x, row.center().y), egui::vec2(24.0, 24.0));
    Icon::Radio.widget(false, s.on_surface_variant, 24.0).paint_at(ui, icon);
    // The rows' title column: side 16, cover 56, gap 12 (ListItem); at the
    // edge, 16 past the icon.
    let text_x = if h.edge { icon.right() + 16.0 } else { row.left() + 16.0 + 56.0 + 12.0 };
    let mut right = row.right() - 16.0;
    let mut switched = h.switch;
    if let Some(on) = &mut switched {
        let slot = Rect::from_min_max(egui::pos2(right - 52.0, row.top()), egui::pos2(right, row.bottom()));
        ui.put(slot, Switch::new(on).id_salt((h.salt, "switch")))
            .md3_tooltip(nikgob_core::i18n::screens().autoplay, None);
        right = slot.left() - 12.0;
    }
    let w = (right - text_x).max(1.0);
    let title = {
        let mut job = egui::text::LayoutJob::single_section(h.title.to_owned(), TypeRole::TitleSmall.style().text_format(s.on_surface));
        job.wrap = egui::text::TextWrapping::truncate_at_width(w);
        crate::typography::layout(ui.painter(), job)
    };
    let p = &state.prefs;
    let chevron = 16.0;
    let sub = h.source.map(|kind| {
        let mut job = egui::text::LayoutJob::single_section(
            settings_help::radio_source_line_of(p, kind).to_owned(),
            TypeRole::BodySmall.style().text_format(s.on_surface_variant),
        );
        job.wrap = egui::text::TextWrapping::truncate_at_width((w - chevron).max(1.0));
        (kind, crate::typography::layout(ui.painter(), job))
    });
    let sub_h = sub.as_ref().map_or(0.0, |(_, g)| g.size().y);
    let top = row.center().y - (title.size().y + sub_h) * 0.5;
    let title_rect = Rect::from_min_size(egui::pos2(text_x, top), title.size());
    ui.painter().galley(title_rect.min, title, s.on_surface);
    ui.interact(title_rect, ui.id().with((h.salt, "title")), egui::Sense::hover())
        .md3_tooltip(h.hover, None);
    if let Some((kind, galley)) = sub {
        let at = egui::pos2(text_x, title_rect.bottom());
        let hit = Rect::from_min_size(at, egui::vec2(galley.size().x + chevron, galley.size().y)).expand2(egui::vec2(4.0, 2.0));
        let resp = ui
            .interact(hit, ui.id().with((h.salt, "source")), egui::Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let color = if resp.hovered() { s.on_surface } else { s.on_surface_variant };
        let chevron_rect = Rect::from_min_size(
            egui::pos2(at.x + galley.size().x + 2.0, at.y + galley.size().y * 0.5 - 7.0),
            egui::vec2(14.0, 14.0),
        );
        ui.painter().galley(at, galley, color);
        Icon::ExpandMore.widget(false, color, 14.0).paint_at(ui, chevron_rect);
        let chosen = settings_help::radio_source_of(p, kind);
        if let Some(pick) = source_menu(h.salt, chosen).attach(&resp) {
            match source_pick(pick, chosen) {
                SourcePick::Choice(i) => {
                    out.extend(settings_help::radio_source_patches(p, kind, i).into_iter().map(Command::SetPref));
                }
                SourcePick::Settings => chrome.setting = Some(SettingId::Autoplay),
                SourcePick::Same => {}
            }
        }
    }
    ui.advance_cursor_after_rect(row);
    switched
}

/// The source menu of a header: «Скачанное · Библиотека · С новым» (the
/// one in use checked), then autoplay's settings.
fn source_menu(salt: &str, chosen: usize) -> Menu {
    let mut menu = Menu::new((salt, "source-menu"));
    for (i, c) in super::pages::SettingId::RadioSource.choices().iter().enumerate() {
        menu = menu.item(MenuItem::new(c.label).selected(i == chosen));
    }
    menu.divider().item(MenuItem::new(nikgob_core::i18n::screens().configure_autoplay).icon(Icon::Settings))
}

#[derive(Debug, PartialEq, Eq)]
enum SourcePick {
    Choice(usize),
    Same,
    Settings,
}

/// What item `pick` of [`source_menu`] asks for.
fn source_pick(pick: usize, chosen: usize) -> SourcePick {
    let n = super::pages::SettingId::RadioSource.choices().len();
    match pick {
        i if i == chosen => SourcePick::Same,
        i if i < n => SourcePick::Choice(i),
        _ => SourcePick::Settings,
    }
}

/// The radio line above the queue: its title (autoplay names what it
/// continues), where it picks from, and autoplay's switch; returns whether
/// it was switched off.
fn radio_header(
    ui: &mut Ui,
    r: &nikgob_view::RadioView,
    state: &ViewState,
    chrome: &mut Chrome,
    out: &mut Vec<Command>,
) -> bool {
    let (title, hover) = if r.autoplay {
        (r.title_text.as_str(), nikgob_core::i18n::screens().autoplay_running)
    } else {
        (r.header_text.as_str(), nikgob_core::i18n::screens().radio_running)
    };
    let head = Header {
        title,
        hover,
        switch: r.autoplay.then_some(true),
        source: Some(r.kind),
        salt: "q-radio",
        edge: false,
    };
    header(ui, head, state, chrome, out) == Some(false)
}

/// «Моя волна» above the queue: its title, and under it its filters as
/// drop-down chips (novelty, character, the user's scene); a chip changed
/// rebuilds the tail, the track playing goes on.
fn wave_header(ui: &mut Ui, r: &nikgob_view::RadioView, w: &nikgob_view::WaveView, state: &ViewState, chrome: &mut Chrome, out: &mut Vec<Command>) {
    use nikgob_view::{WaveCharacter, WaveFilter, WaveNovelty, WaveScene};
    let head = Header { title: r.title_text.as_str(), hover: nikgob_core::i18n::screens().wave_hover, switch: None, source: None, salt: "q-wave", edge: true };
    header(ui, head, state, chrome, out);
    let f = w.filter;
    let mut picked: Option<WaveFilter> = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        ui.add_space(16.0);
        // Each chip always holds a value (the default is one too): all are
        // drawn the same, as a selected drop-down chip showing it.
        let chip = |ui: &mut Ui, salt: &str, label: &str, options: Vec<(&str, bool)>| -> Option<usize> {
            let resp = ui.add(crate::components::FilterChip::new(label, true).one_of().trailing_icon(Icon::ExpandMore).id_salt(salt));
            let mut menu = Menu::new((salt, "menu"));
            for (label, selected) in options {
                menu = menu.item(MenuItem::new(label).selected(selected));
            }
            menu.attach(&resp)
        };
        let novelty: Vec<(&str, bool)> = WaveNovelty::ALL.iter().map(|n| (n.title(), *n == f.novelty)).collect();
        if let Some(i) = chip(ui, "q-wave-novelty", f.novelty.title(), novelty) {
            picked = Some(WaveFilter { novelty: WaveNovelty::ALL[i], ..f });
        }
        let character: Vec<(&str, bool)> = WaveCharacter::ALL.iter().map(|c| (c.title(), *c == f.character)).collect();
        if let Some(i) = chip(ui, "q-wave-character", f.character.title(), character) {
            picked = Some(WaveFilter { character: WaveCharacter::ALL[i], ..f });
        }
        let scene_title = w.scenes.iter().find(|c| c.scene == f.scene).map_or(nikgob_core::i18n::common().all, |c| c.title.as_str());
        let mut scenes: Vec<(&str, bool)> = vec![(nikgob_core::i18n::common().all, f.scene == WaveScene::All)];
        scenes.extend(w.scenes.iter().map(|c| (c.title.as_str(), c.scene == f.scene)));
        if let Some(i) = chip(ui, "q-wave-scene", scene_title, scenes) {
            let scene = if i == 0 { WaveScene::All } else { w.scenes.get(i - 1).map_or(WaveScene::All, |c| c.scene) };
            picked = Some(WaveFilter { scene, ..f });
        }
    });
    if let Some(p) = picked.filter(|p| *p != f) {
        out.push(Command::SetWave(p));
    }
}

/// «Подбираю ещё…» at the end of a radio queue while it extends, lined up
/// with the covers of the rows.
fn extending_row(ui: &mut Ui) {
    let s = Theme::get(ui.ctx()).scheme;
    ui.add_space(4.0);
    let row = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), 56.0));
    let slot = Rect::from_center_size(egui::pos2(row.left() + 16.0 + 28.0, row.center().y), egui::vec2(32.0, 32.0));
    ui.put(slot, LoadingIndicator::new().size(32.0));
    ui.painter().text(
        egui::pos2(row.left() + 16.0 + 56.0 + 12.0, row.center().y),
        egui::Align2::LEFT_CENTER,
        nikgob_core::i18n::screens().picking_more,
        TypeRole::BodyMedium.font_id(),
        s.on_surface_variant,
    );
    ui.advance_cursor_after_rect(row);
}

pub(super) fn lyrics(ui: &mut Ui, state: &ViewState, bass: f32, out: &mut Vec<Command>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let l = &state.lyrics;
    let configure = super::lyrics_ui::control(ui, state, None, out);
    ui.add_space(4.0);
    if l.loading {
        ui.vertical_centered(|ui| {
            ui.add_space(32.0);
            ui.add(LoadingIndicator::new());
            ui.add_space(8.0);
            common::label(ui, nikgob_core::i18n::lyrics().searching, TypeRole::BodyMedium, s.on_surface_variant);
        });
        return configure;
    }
    if l.lines.is_empty() {
        let text = l.plain.as_deref().unwrap_or(nikgob_core::i18n::lyrics().no_text);
        egui::ScrollArea::vertical().id_salt("lyrics-plain").show(ui, |ui| {
            crate::typography::paint_bidi_paragraph(
                ui,
                text,
                TypeRole::BodyLarge.style(),
                s.on_surface_variant,
                state.prefs.lyrics_align_center,
            );
        });
        return configure;
    }
    super::lyrics::show(ui, state, bass, false, out) || configure
}

/// The track's info as Now Playing shows it: its headline with a close
/// button, then [`info_body`] under it (two columns on a wide panel). True
/// when the button was pressed.
pub(super) fn info_sheet(ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) -> bool {
    let s = Theme::get(ui.ctx()).scheme;
    let close_w = Size::S.height();
    let row = Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), close_w));
    let mut tui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_max(row.min, egui::pos2(row.right() - close_w - 8.0, row.bottom())))
            .layout(egui::Layout::left_to_right(egui::Align::Center))
            .id_salt("info-sheet-title"),
    );
    common::label(&mut tui, nikgob_core::i18n::screens().info_title, TypeRole::TitleMedium, s.on_surface);
    let mut cui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(Rect::from_min_size(egui::pos2(row.right() - close_w, row.top()), egui::vec2(close_w, close_w)))
            .id_salt("info-sheet-close-slot"),
    );
    let closed = cui
        .add(IconButton::new(Icon::Close).size(Size::S).tooltip(nikgob_core::i18n::screens().close_esc).id_salt("info-sheet-close"))
        .clicked();
    ui.advance_cursor_after_rect(row);
    ui.add_space(12.0);
    info_scroll(ui, "info-sheet", state.info.track, |ui| {
        info_body(ui, &state.info, state.player.current.as_ref(), out);
    });
    closed
}

/// The playing track's info in the side pane: [`info_body`].
pub(super) fn info(ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
    if state.player.current.is_none() {
        let s = Theme::get(ui.ctx()).scheme;
        common::label(ui, nikgob_core::i18n::player().nothing_playing, TypeRole::BodyMedium, s.on_surface_variant);
        return;
    }
    info_scroll(ui, "info", state.info.track, |ui| {
        info_body(ui, &state.info, state.player.current.as_ref(), out);
    });
}

/// From this width on the info stands in two columns: the file and its
/// tags | the quality and its check.
pub(super) const INFO_TWO_COLUMNS: f32 = 520.0;
/// Between the two columns.
const INFO_COLUMN_GAP: f32 = 32.0;
/// Above the quality when it stands under the rest.
const INFO_QUALITY_GAP: f32 = 20.0;

/// A scroll area for the info that is at its top whenever it shows another
/// track or comes up again; it scrolls only what does not fit. Returns how
/// tall its content is.
pub(super) fn info_scroll(ui: &mut Ui, salt: &str, track: Option<TrackId>, add: impl FnOnce(&mut Ui)) -> f32 {
    let key = ui.id().with((salt, "info-shown"));
    let pass = ui.ctx().cumulative_pass_nr();
    let seen = ui.ctx().data(|d| d.get_temp::<(u64, Option<TrackId>)>(key));
    let fresh = seen.is_none_or(|(at, shown)| at + 1 < pass || shown != track);
    ui.ctx().data_mut(|d| d.insert_temp(key, (pass, track)));
    let mut area = egui::ScrollArea::vertical().id_salt(salt).auto_shrink([false, true]);
    if fresh {
        area = area.vertical_scroll_offset(0.0);
    }
    area.show(ui, add).content_size.y
}

/// A track's info `i`, in the pane, Now Playing's sheet and the window of
/// any track alike: where it comes from, its file, its tags and what can be
/// done with them ([`about`]), then the quality and its check. `track`:
/// its row, when there is one (a service's song has none).
pub(super) fn info_body(ui: &mut Ui, i: &TrackInfo, track: Option<&TrackRow>, out: &mut Vec<Command>) {
    let width = ui.available_width();
    let Some(d) = i.sound.as_ref() else {
        about(ui, i, track, out);
        return;
    };
    if width < INFO_TWO_COLUMNS {
        about(ui, i, track, out);
        ui.add_space(INFO_QUALITY_GAP);
        super::sound_quality::section(ui, d, i.track, out);
        ui.add_space(8.0);
        return;
    }
    // Side by side, both from the same top.
    let col = ((width - INFO_COLUMN_GAP) * 0.5).floor();
    let top = ui.cursor().min;
    let column = |ui: &mut Ui, left: f32, salt: &str| {
        ui.new_child(
            egui::UiBuilder::new()
                .max_rect(Rect::from_min_size(egui::pos2(left, top.y), egui::vec2(col, f32::INFINITY)))
                .layout(egui::Layout::top_down(egui::Align::Min))
                .id_salt(("info-column", salt)),
        )
    };
    let mut a = column(ui, top.x, "about");
    about(&mut a, i, track, out);
    let mut q = column(ui, top.x + col + INFO_COLUMN_GAP, "quality");
    super::sound_quality::section(&mut q, d, i.track, out);
    let bottom = a.min_rect().bottom().max(q.min_rect().bottom());
    ui.advance_cursor_after_rect(Rect::from_min_max(top, egui::pos2(top.x + width, bottom)));
    ui.add_space(8.0);
}

/// Where a track comes from, its file (with the way to it), its tags, and
/// what can be done: a file's tags edited, a stream downloaded, a clip's
/// song found.
fn about(ui: &mut Ui, i: &TrackInfo, track: Option<&TrackRow>, out: &mut Vec<Command>) {
    let s = Theme::get(ui.ctx()).scheme;
    let row = |ui: &mut Ui, k: &str, v: &str| {
        ui.label(TypeRole::LabelMedium.style().rich(k, s.on_surface_variant));
        ui.label(TypeRole::BodyMedium.style().rich(v, s.on_surface));
        ui.add_space(6.0);
    };
    if let Some(src) = &i.source {
        row(ui, nikgob_core::i18n::screens().source_row, src);
    }
    // A line like the others: there is nothing to press.
    if let Some(q) = &i.quality {
        row(ui, nikgob_core::i18n::screens().quality, q);
    }
    if let Some(p) = &i.path {
        ui.label(TypeRole::LabelMedium.style().rich(nikgob_core::i18n::screens().file_row, s.on_surface_variant));
        ui.add(egui::Label::new(TypeRole::BodyMedium.style().rich(p.display().to_string(), s.on_surface)).selectable(true));
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            if ui
                .add(Button::new(nikgob_core::i18n::screens().show_in_folder).icon(Icon::Folder).style(Style::Tonal).size(Size::Xs).id_salt("info-reveal"))
                .clicked()
            {
                reveal(p);
            }
            if ui
                .add(Button::new(nikgob_core::i18n::screens().copy_path).style(Style::Text).size(Size::Xs).id_salt("info-copy-path"))
                .clicked()
            {
                ui.ctx().copy_text(p.display().to_string());
            }
        });
        ui.add_space(10.0);
    }
    for (k, v) in &i.tags {
        row(ui, k, v);
    }
    let Some(id) = track.map(|t| t.id).or(i.track) else { return };
    // A file has tags to edit; a stream can be downloaded. A temporary
    // copy gets the download too: it is not the file to be content with.
    let file = track.map_or(i.path.is_some(), |t| t.has_local && !t.temporary);
    // A clip: its song by hand; a stream from YouTube: another version.
    let find = track.and_then(super::find_song::label);
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = egui::vec2(8.0, 8.0);
        let (label, icon) = if file { (nikgob_core::i18n::screens().edit_tags, Icon::Edit) } else { (nikgob_core::i18n::screens().download, Icon::Download) };
        if ui
            .add(Button::new(label).icon(icon).style(Style::Outlined).size(Size::S).id_salt("info-tags"))
            .clicked()
        {
            out.push(if file { Command::OpenTagEditor(id) } else { Command::DownloadTracks(vec![id]) });
        }
        if let Some(find) = find
            && ui
                .add(Button::new(find).icon(Icon::MusicNote).style(Style::Outlined).size(Size::S).id_salt("info-find-song"))
                .clicked()
        {
            out.push(Command::FindSong { track: id, query: None });
        }
    });
}

/// Opens the file's folder with the file selected.
fn reveal(path: &std::path::Path) {
    // A test must never launch a program on the user's desktop.
    if cfg!(test) {
        panic!("a test tried to launch an external program");
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        // `explorer /select,"C:\a b\c.opus"`: the quotes must reach it as is.
        let _ = std::process::Command::new("explorer")
            .raw_arg(format!("/select,\"{}\"", path.display()))
            .spawn();
    }
    // The file manager's own "show this file" (FileManager1, which Nautilus,
    // Dolphin, Nemo and others serve); without one, the folder opens.
    #[cfg(unix)]
    {
        let (path, uri) = (path.to_owned(), file_uri(path));
        let _ = std::thread::Builder::new().name("reveal".into()).spawn(move || {
            let shown = std::process::Command::new("dbus-send")
                .args([
                    "--session",
                    "--print-reply",
                    "--dest=org.freedesktop.FileManager1",
                    "--type=method_call",
                    "/org/freedesktop/FileManager1",
                    "org.freedesktop.FileManager1.ShowItems",
                ])
                .arg(format!("array:string:{uri}"))
                .arg("string:")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success());
            if !shown && let Some(dir) = path.parent() {
                // This thread is the background: wait, so no zombie is left.
                let _ = std::process::Command::new("xdg-open").arg(dir).status();
            }
        });
    }
}

/// A `file://` URI for an absolute path, every byte outside the unreserved
/// set and `/` percent-encoded (a comma would split dbus-send's array).
#[cfg(unix)]
fn file_uri(path: &std::path::Path) -> String {
    use std::os::unix::ffi::OsStrExt as _;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(char::from(b));
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    uri
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A queue row says the album after the artists, a link to its page
    /// when the library has it; a guest's ✦ before them moves no link off
    /// its name.
    #[test]
    fn a_queue_row_links_its_album() {
        let r = nikgob_view::ReleaseId::new();
        let t = TrackRow {
            id: nikgob_view::TrackId::new(),
            title: "Звезда".into(),
            artist: "Кино".into(),
            album: Some("Группа крови".into()),
            release_id: Some(r),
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
        };
        let (line, links, routes) = queue_line(&t);
        assert_eq!(&line[links.last().unwrap().clone()], "Группа крови", "{line}");
        assert_eq!(routes.last(), Some(&Route::Release(r)));
    }

    #[cfg(unix)]
    #[test]
    fn revealed_files_are_uris() {
        assert_eq!(file_uri(std::path::Path::new("/home/u/Music/a b,c.opus")), "file:///home/u/Music/a%20b%2Cc.opus");
        assert_eq!(file_uri(std::path::Path::new("/м/1.flac")), "file:///%D0%BC/1.flac");
    }

    /// A queue row's menu is a track's one list with the queue's own rows:
    /// «Слушать», «Сыграть следующим» (moving it right after the track
    /// playing, unless it is there), «Убрать из очереди» last; no second
    /// «В очередь».
    #[test]
    fn radio_queue_is_named_and_its_menu_is_the_track_menu() {
        use nikgob_core::i18n::MoodKind;
        use nikgob_view::{Locale, MixTitle, RadioTitle};
        assert_eq!(RadioTitle::Seed("Кино".into()).queue_header_in(Locale::Ru), "Радио · Кино");
        assert_eq!(RadioTitle::Seed("Кино".into()).queue_header_in(Locale::En), "Radio · Кино");
        assert_eq!(RadioTitle::Mix(MixTitle::Mood(MoodKind::Calm)).queue_header_in(Locale::Ru), "Микс · Спокойное");
        assert_eq!(RadioTitle::Mix(MixTitle::Mood(MoodKind::Calm)).queue_header_in(Locale::En), "Mix · Calm");
        let song = |title: &str| TrackRow {
            id: nikgob_view::TrackId::new(),
            title: title.into(),
            artist: "Кино".into(),
            album: None,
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
        };
        let mut state = ViewState::default();
        state.queue.current_entry = Some(1);
        let first = QueueEntry { entry: 2, track: song("Звезда"), why: None };
        let later = QueueEntry { entry: 3, track: song("Группа крови"), why: None };
        state.queue.next = vec![first.clone(), later.clone()];
        let ctx = egui::Context::default();
        let acts = crate::screens::pages::widgets::row_acts(&queue_menu_rows(&ctx, &later, &state));
        assert_eq!(&acts[..3], [QueueAct::Play, QueueAct::Next, QueueAct::Track(TrackAct::Radio)]);
        assert_eq!(acts.last(), Some(&QueueAct::Remove));
        assert!(!acts.iter().any(|a| matches!(a, QueueAct::Track(TrackAct::Next | TrackAct::Queue))));
        assert!(acts.contains(&QueueAct::Track(TrackAct::Playlist)) && acts.contains(&QueueAct::Track(TrackAct::Share)));
        // Already next: nothing to move.
        let acts = crate::screens::pages::widgets::row_acts(&queue_menu_rows(&ctx, &first, &state));
        assert!(!acts.contains(&QueueAct::Next));
        // A row that does not play: no speed of its own, but its info.
        state.speeds.enabled = true;
        let acts = crate::screens::pages::widgets::row_acts(&queue_menu_rows(&ctx, &later, &state));
        assert!(!acts.contains(&QueueAct::Track(TrackAct::Speed)));
        assert!(acts.contains(&QueueAct::Track(TrackAct::Info)));

        let mut chrome = Chrome::default();
        let mut out = Vec::new();
        for act in [QueueAct::Play, QueueAct::Next, QueueAct::Remove, QueueAct::Track(TrackAct::Radio)] {
            queue_apply(&ctx, act, &later, &state, &mut chrome, Rect::NOTHING, &mut out);
        }
        assert_eq!(
            out,
            vec![
                Command::PlayQueueEntry(3),
                Command::MoveInQueue { entry: 3, anchor: 1, after: true },
                Command::RemoveFromQueue(3),
                Command::StartRadio { seed: nikgob_view::RadioSeed::Track(later.track.id) },
            ]
        );
    }

    #[test]
    fn the_source_menu_picks_a_choice_or_opens_the_settings() {
        assert_eq!(crate::screens::pages::SettingId::RadioSource.choices().len(), 3);
        assert_eq!(source_pick(0, 1), SourcePick::Choice(0));
        assert_eq!(source_pick(1, 1), SourcePick::Same);
        assert_eq!(source_pick(2, 1), SourcePick::Choice(2));
        // The divider is no item: the settings come right after the choices.
        assert_eq!(source_pick(3, 1), SourcePick::Settings);
    }

    #[test]
    fn duplicate_tracks_in_desktop_queue_highlight_only_the_active_entry() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        let scheme = Theme::get(&ctx).scheme;

        let make_track = |title: &str| TrackRow {
            id: TrackId::new(),
            title: title.into(),
            artist: "Kevin Penkin".into(),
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
        let track_a = make_track("KATSURAKUTEI");
        let track_b = make_track("Other Track");

        // Queue: [track_a (entry 10), track_b (entry 20), track_a (entry 30)].
        let mut state_at_0 = ViewState::default();
        state_at_0.player.status = nikgob_view::Status::Playing;
        state_at_0.player.current = Some(track_a.clone());
        state_at_0.queue.current = Some(track_a.clone());
        state_at_0.queue.current_entry = Some(10);
        state_at_0.queue.next = vec![
            QueueEntry { entry: 20, track: track_b.clone(), why: None },
            QueueEntry { entry: 30, track: track_a.clone(), why: None },
        ];

        let mut state_at_2 = ViewState::default();
        state_at_2.player.status = nikgob_view::Status::Playing;
        state_at_2.player.current = Some(track_a.clone());
        state_at_2.queue.prev = vec![
            QueueEntry { entry: 10, track: track_a.clone(), why: None },
            QueueEntry { entry: 20, track: track_b.clone(), why: None },
        ];
        state_at_2.queue.current = Some(track_a.clone());
        state_at_2.queue.current_entry = Some(30);

        let screen = Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(380.0, 600.0));
        let mut chrome = Chrome::default();
        let mut render = |state: &ViewState, time: f64| -> egui::FullOutput {
            let mut out = Vec::new();
            let mut frame = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(time), ..Default::default() },
                |ui| queue(ui, state, &mut chrome, &mut out),
            );
            frame.textures_delta.clear();
            frame
        };

        let inspect = |frame: &egui::FullOutput| -> (Vec<Rect>, Vec<f32>) {
            let mut selected_rows = Vec::new();
            let mut dup_title_ys = Vec::new();
            for clipped in &frame.shapes {
                match &clipped.shape {
                    egui::Shape::Rect(r) => {
                        if r.fill == scheme.secondary_container
                            && r.rect.width() > 150.0
                            && (r.rect.height() - QUEUE_ROW_H).abs() < 1.5
                        {
                            selected_rows.push(r.rect);
                        }
                    }
                    egui::Shape::Text(t) if t.galley.text() == "KATSURAKUTEI" => {
                        dup_title_ys.push(t.pos.y);
                    }
                    _ => {}
                }
            }
            dup_title_ys.sort_by(f32::total_cmp);
            (selected_rows, dup_title_ys)
        };

        // Case 1: index 0 (entry 10) active -> only the upper KATSURAKUTEI row is selected.
        let _ = render(&state_at_0, 0.0);
        let frame0 = render(&state_at_0, 0.1);
        let (sel0, ys0) = inspect(&frame0);
        assert_eq!(sel0.len(), 1, "exactly one queue row must be highlighted, got {sel0:?}");
        assert_eq!(ys0.len(), 2, "both occurrences of KATSURAKUTEI must be visible, got {ys0:?}");
        assert!(sel0[0].top() <= ys0[0] && ys0[0] <= sel0[0].bottom(), "active entry 10 must be inside selected rect");
        assert!(!(sel0[0].top() <= ys0[1] && ys0[1] <= sel0[0].bottom()), "duplicate entry 30 must not be highlighted");

        // Case 2: index 2 (entry 30) active -> only the lower KATSURAKUTEI row is selected.
        let _ = render(&state_at_2, 1.0);
        let frame2 = render(&state_at_2, 2.0);
        let (sel2, ys2) = inspect(&frame2);
        assert_eq!(sel2.len(), 1, "exactly one queue row must be highlighted, got {sel2:?}");
        assert_eq!(ys2.len(), 2, "both occurrences of KATSURAKUTEI must be visible, got {ys2:?}");
        assert!(!(sel2[0].top() <= ys2[0] && ys2[0] <= sel2[0].bottom()), "played duplicate entry 10 must not be highlighted");
        assert!(sel2[0].top() <= ys2[1] && ys2[1] <= sel2[0].bottom(), "active entry 30 must be inside selected rect");
    }
}
