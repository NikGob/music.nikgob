//! Настройки: one page, eight tabs — Музыка ·
//! Текст · Вид · Сервисы · Загрузки · Mesh-сеть · Хранилище · Система — and one switch, Просто ·
//! Подробно (kept in the prefs). «Подробно» shows the same tabs, groups and
//! rows in the same order, with the rest of the rows between them; a row
//! never moves when the mode changes.
//!
//! The title line and the tabs stay; under them the rows scroll. Beside
//! the rows of «Тексты» and «Вид» stands the live stage (screens/stage.rs
//! draws it where the page asks): on the right of a wide page, as a strip
//! over the rows of a narrow one, none in mini mode. It follows the row
//! under the pointer at once (the option under the pointer shown before it
//! is picked) and restores the frame the pointer leaves the rows.
//!
//! Every change is sent as an edit of the page's copy of the prefs
//! ([`PrefPatch::Edit`]: only the fields it changed reach the prefs; the
//! recommendations' rows and the presets as their own patches), and the
//! page keeps showing it until the runtime has it ([`Pending`]); Ctrl+Z
//! steps back through this visit's changes.

mod dev;
mod devices;
mod downloads;
mod look;
mod lyrics;
mod music;
mod net;
mod preset;
mod rows;
pub(crate) mod search;
mod services;
mod storage;
mod system;

use egui::{Key, Modifiers, Rangef, Rect, Sense, Ui, UiBuilder, Vec2, emath::GuiRounding as _, pos2, vec2};
use nikgob_core::i18n;
use nikgob_view::{Command, CoverShape, PrefPatch, Prefs, ViewState};

pub(crate) use net::{NetState, lan_ip};
pub(super) use rows::fmt_speed;
pub(crate) use services::{
    SoloistDialog, cookies_fields, login_error, login_prompt, open_url, paused_line, spotify_steps, step, token_fields,
};

use super::settings_help::{self, DrawnRow, Level, SettingId as Id, TABS};
use super::{PageState, brand, connected};
use crate::screens::stage::{self, Scene, Script, StageRequest};
use crate::{
    Theme, TypeRole,
    components::{Size, anim},
};

/// How far the page's rows are scrolled, for the history's scroll restore.
pub(super) struct Scrolled {
    pub offset: f32,
    /// The furthest they can be scrolled.
    pub max: f32,
}

/// What Settings keeps between frames of one visit.
#[derive(Default)]
pub(crate) struct Memory {
    /// The screen each stage tab showed last (Тексты, Вид).
    scenes: [Option<Scene>; 2],
    /// What the stage shows for a row: kept across a gap between rows, so
    /// moving to the next one does not flash the saved settings, and dropped
    /// the frame the pointer leaves the rows.
    shown: Option<Shown>,
    /// The row a drag started on.
    changed: Option<(Id, f64)>,
    /// The prefs before each change of this visit, for Ctrl+Z.
    undo: Vec<Prefs>,
    /// The press going on already made its step (a slider's drag is one).
    held: bool,
    /// The mode just picked, until the prefs bring it back.
    deep_sent: Option<bool>,
    /// Suppress repeated cleanup requests until the runtime publishes a new snapshot.
    storage_pending: Option<(f64, u64)>,
    /// The page's changes the runtime has not shown yet.
    pending: Option<Pending>,
}

/// What the page changed and sent, laid over the runtime's prefs until
/// they have it: the runtime applies commands on its own thread and is
/// often some frames behind (a slider's drag sends a change a frame), and
/// without this a slider let go of sprang back to the old value and came
/// back to the new one only later, and the next change was made on the old
/// prefs.
struct Pending {
    /// The runtime's prefs the page drew on when it made the change.
    before: Prefs,
    /// The page's prefs after it.
    after: Prefs,
    /// When it was last added to.
    at: f64,
}

/// Seconds a change waits for the runtime to show it at most: one it
/// stores otherwise (a value it corrects) is the runtime's after that.
const PENDING_S: f64 = 3.0;

/// The prefs the page shows: the runtime's `now` with the page's own
/// changes on their way laid over them; those the runtime has (or that
/// waited [`PENDING_S`]) are let go of.
fn with_pending(mem: &mut Memory, now: &Prefs, t: f64) -> Prefs {
    let Some(pending) = &mem.pending else { return now.clone() };
    let mut shown = now.clone();
    shown.merge_edit(&pending.before, &pending.after);
    if shown == *now || t - pending.at > PENDING_S {
        mem.pending = None;
        return now.clone();
    }
    shown
}

/// What the stage was last asked to show for a row.
#[derive(Clone, Debug)]
struct Shown {
    id: Id,
    /// The option under the pointer (worked out again from the page's
    /// settings, so a click shows what it picked).
    opt: Option<usize>,
    /// A preset's settings.
    offer: Option<Prefs>,
}

/// Ctrl+Z goes back this many changes at most.
const UNDO: usize = 20;

/// The page's parts under the tabs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Arranged {
    /// The rows' scroll area.
    pub rows: Rect,
    /// How wide the rows are inside it (a lone column stops at 840).
    pub content_w: f32,
    pub stage: Option<Rect>,
    pub buttons: Option<Rect>,
}

/// Between the rows and the stage, and around the stage.
const STAGE_GAP: f32 = 24.0;
/// A stage beside the rows starts on the line of their first group's title
/// (the space a group leaves above its title).
const STAGE_TOP: f32 = 16.0;
/// From this page width the stage stands beside the rows. The concept
/// says 1000; a 1280 window with the rail open leaves the page 976, and
/// there the stage still fits on the right.
const WIDE: f32 = 960.0;

/// Where the rows and the stage go in `room` (the page under the tabs) of
/// a window `window` big: a wide page puts the rows on the left (42 %,
/// 460–600) and the stage on the right in the window's proportions; a
/// narrow one (600 up to [`WIDE`]) a strip over the rows (36 % high,
/// 180–300); mini mode and the tabs without a stage, the rows alone.
pub(crate) fn arrange(room: Rect, window: Vec2, stage: bool) -> Arranged {
    let buttons_h = Size::S.height();
    if !stage || room.width() < 600.0 {
        return Arranged { rows: room, content_w: room.width().min(840.0), stage: None, buttons: None };
    }
    if room.width() >= WIDE {
        let rows_w = (room.width() * 0.42).clamp(460.0, 600.0);
        let rows = Rect::from_min_size(room.min, vec2(rows_w, room.height()));
        let left = rows.right() + STAGE_GAP;
        let w = (room.right() - left).max(0.0);
        let aspect = (window.y / window.x.max(1.0)).clamp(0.4, 1.0);
        let h = (w * aspect).min(room.height() - STAGE_TOP - 12.0 - buttons_h - STAGE_GAP).max(0.0);
        let stage = Rect::from_min_size(pos2(left, room.top() + STAGE_TOP), vec2(w, h));
        let buttons = Rect::from_min_size(pos2(left, stage.bottom() + 12.0), vec2(w, buttons_h));
        return Arranged { rows, content_w: rows_w, stage: Some(stage), buttons: Some(buttons) };
    }
    let h = (room.height() * 0.36).clamp(180.0, 300.0);
    let stage = Rect::from_min_size(room.min + vec2(0.0, 8.0), vec2(room.width(), h));
    let buttons = Rect::from_min_size(pos2(room.left(), stage.bottom() + 12.0), vec2(room.width(), buttons_h));
    let rows = Rect::from_min_max(pos2(room.left(), (buttons.bottom() + 8.0).min(room.bottom())), room.max);
    Arranged { rows, content_w: rows.width().min(840.0), stage: Some(stage), buttons: Some(buttons) }
}

/// Where a link to `id` lands, and whether this visit opens in «Подробно»
/// to show it: a link to a whole group, or in a handout build to a
/// developer row, goes to the nearest row users see; a row «Просто» does
/// not show opens the page in «Подробно» for this visit (the saved mode
/// stays).
pub(crate) fn link_target(id: Id, group: bool, deep: bool, own_build: bool) -> (Id, bool) {
    let id = if group || !own_build { id.user_neighbour() } else { id };
    (id, !deep && id.level() != Level::Simple)
}

/// The page: the title with «Просто · Подробно», the tabs, then the rows
/// (and the stage beside them). `restore` scrolls the rows back where the
/// history left them.
pub(super) fn page(
    ui: &mut Ui,
    state: &ViewState,
    bottom_inset: f32,
    restore: Option<f32>,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) -> Scrolled {
    let ctx = ui.ctx().clone();
    let own = brand::own_build();
    // A new visit when the page was not drawn a moment ago: a link's
    // «Подробно», the open chevrons and Ctrl+Z were for the last one.
    let pass = ctx.cumulative_pass_nr();
    if pass > pages.settings_seen + 2 {
        pages.settings_visit_deep = false;
        if pages.focus_setting != Some(Id::Storage) {
            pages.storage_target = None;
        }
        let deep_sent = pages.settings_memory.deep_sent;
        pages.settings_memory = Memory { deep_sent, ..Memory::default() };
        preset::close_all(&ctx);
        // A «Текст песни» dialog whose gear (or any link) led here closes:
        // it would stand over the page it opened.
        crate::screens::lyrics_ui::close_dialog(&ctx);
    }
    pages.settings_seen = pass;
    // The saved mode is the prefs'; the one just picked counts until they
    // bring it back.
    let mem = &mut pages.settings_memory;
    if mem.deep_sent == Some(state.prefs.settings_deep) {
        mem.deep_sent = None;
    }
    let saved = pages.settings_deep.or(mem.deep_sent).unwrap_or(state.prefs.settings_deep);
    let mut deep = saved || pages.settings_visit_deep;
    if let Some(id) = pages.focus_setting.take() {
        let group = std::mem::take(&mut pages.focus_group);
        let (id, open_deep) = link_target(id, group, deep, own);
        if open_deep {
            pages.settings_visit_deep = true;
            deep = true;
        }
        pages.settings_tab = id.tab();
        settings_help::begin_focus(&ctx, id, group);
    }

    let full = ui.max_rect();
    // Measure the tab strip in the same locale as the rows, including pending edits.
    let shown = with_pending(&mut pages.settings_memory, &state.prefs, anim::now(&ctx));
    rows::set_locale(&ctx, shown.resolved_locale());
    let mut p: Prefs = shown.clone();
    ui.add_space(8.0);
    let picked_mode = header(ui, deep);
    if let Some(d) = picked_mode {
        pages.settings_visit_deep = false;
        deep = d;
        match pages.settings_deep.as_mut() {
            Some(held) => *held = d,
            None => pages.settings_memory.deep_sent = Some(d),
        }
    }
    ui.add_space(12.0);
    let tab = pages.settings_tab.min(TABS.len() - 1);
    if let Some(n) = tabs(ui, tab) {
        pages.settings_tab = n;
        pages.storage_target = None;
    }
    let tab = pages.settings_tab.min(TABS.len() - 1);
    ui.add_space(4.0);

    let room = Rect::from_min_max(pos2(full.left(), ui.cursor().top()), full.max);
    let window = ctx.content_rect().size();
    let mut at = arrange(room, window, settings_help::stage_tab(tab));
    // The card's edges on whole pixels: its fill here, the screen drawn in
    // it and its border all take this one rect.
    at.stage = at.stage.map(|r| r.round_to_pixels(ctx.pixels_per_point()));
    if let Some(stage) = at.stage {
        // Under the stage, and what shows while it fades between screens.
        let theme = Theme::get(&ctx);
        if let Some(ct) = crate::glass::surface::card(&theme, 0, false) {
            crate::components::paint::container(
                ui.painter(),
                stage,
                crate::components::Radii::all(stage::CORNER),
                ct.fill,
                ct.stroke,
            );
        } else {
            ui.painter().rect_filled(stage, stage::CORNER, theme.scheme.surface_container_low);
        }
    }

    rows::set_mode(&ctx, rows::Mode { deep, dev: own, opacity: ui.opacity(), stage: at.stage.is_some() });
    let mut rui = ui.new_child(UiBuilder::new().max_rect(at.rows).id_salt(("settings-rows-ui", tab)));
    // On a phone the rows take the shell's touch scroll: its first-frame
    // axis lock keeps a horizontal swipe from nudging them, and drags
    // claimed elsewhere leave them still.
    let mut area = if crate::is_phone(&ctx) {
        crate::vertical_scroll(&rui, ("settings-rows", tab), false, !crate::is_horizontal_drag(&ctx) && !crate::is_control_drag(&ctx))
    } else {
        use egui::containers::scroll_area::ScrollSource;
        egui::ScrollArea::vertical()
            .id_salt(("settings-rows", tab))
            .auto_shrink([false, false])
            .scroll_source(ScrollSource::SCROLL_BAR | ScrollSource::MOUSE_WHEEL)
    };
    if let Some(y) = restore {
        area = area.vertical_scroll_offset(y);
    }
    let beside = at.stage.is_some_and(|s| s.left() >= at.rows.right());
    rows::set_column_right(&ctx, if beside { at.rows.left() + at.content_w } else { f32::INFINITY });
    let before = p.clone();
    let o = area.show(&mut rui, |ui| {
        ui.spacing_mut().item_spacing.y = 8.0;
        ui.set_max_width(at.content_w);
        match tab {
            settings_help::TAB_MUSIC => music::show(ui, state, &mut p, pages),
            settings_help::TAB_LYRICS => lyrics::show(ui, state, &mut p, pages, out),
            settings_help::TAB_LOOK => look::show(ui, &mut p, out),
            settings_help::TAB_SERVICES => services::show(ui, state, &mut p, pages, out),
            settings_help::TAB_DOWNLOADS => downloads::show(ui, state, &mut p, pages, out),
            settings_help::TAB_NET => net::show(ui, state, pages, out),
            settings_help::TAB_STORAGE => storage::show(ui, state, &mut p, pages, out),
            _ => system::show(ui, state, &mut p, pages, out),
        }
        // Beside the stage the ⓘ cards have no sample of their own.
        settings_help::finish(ui, &mut p, at.stage.is_none());
        ui.add_space(16.0);
        // The divider and the foot span the page, not only the rows' column;
        // beside the stage, the rows' column (the stage and its buttons
        // stand still over the rest: the foot scrolled up under them).
        let page = if crate::is_phone(&ctx) {
            Rangef::new(at.rows.left() + 16.0, (at.rows.right() - 16.0).max(at.rows.left() + 16.0))
        } else if beside {
            Rangef::new(ui.max_rect().left(), ui.max_rect().left() + at.content_w)
        } else {
            Rangef::new(ui.max_rect().left(), (ui.clip_rect().right() - 16.0).max(ui.max_rect().right()))
        };
        let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
        let theme = Theme::get(ui.ctx());
        let div = crate::glass::surface::divider(&theme, false)
            .unwrap_or_else(|| egui::Stroke::new(1.0, theme.scheme.outline_variant));
        ui.painter().hline(page, line.center().y, div);
        ui.add_space(16.0);
        brand::made_by(ui, page);
        ui.add_space(8.0);
        ui.add_space(bottom_inset);
    });
    rows::set_mode(&ctx, rows::Mode { deep, dev: own, opacity: ui.opacity(), stage: at.stage.is_some() });
    let offer = preset::take_offer(&ctx);
    let sent = rows::take_sent(&ctx);

    // The recommendations' rows change one preference each.
    let patches = recs_patches(&before, &p);
    let mut patched = before.clone();
    for patch in &patches {
        patch.apply(&mut patched);
    }
    let changed = !patches.is_empty() || p != patched || !sent.is_empty();
    out.extend(patches.into_iter().map(Command::SetPref));
    if p != patched {
        out.push(Command::SetPref(PrefPatch::Edit { before: Box::new(patched.clone()), after: Box::new(p.clone()) }));
    }
    if p != before {
        // Shown as sent until the runtime has it.
        pages.settings_memory.pending = Some(Pending { before: state.prefs.clone(), after: p.clone(), at: anim::now(&ctx) });
    }
    // After the page's edit, so it does not undo them.
    out.extend(sent.into_iter().map(Command::SetPref));
    if let Some(d) = picked_mode {
        out.push(Command::SetPref(PrefPatch::SettingsDeep(d)));
    }
    undo(&ctx, &shown, &mut pages.settings_memory, changed, out);

    if let (Some(rect), Some(buttons)) = (at.stage, at.buttons) {
        let drawn = settings_help::drawn_rows(&ctx);
        let rows = if drawn.0 == pass { drawn.1 } else { Vec::new() };
        let mut req = follow(&ctx, &mut pages.settings_memory, tab, rect, &p, &rows, offer, p != before);
        req.opacity = ui.opacity();
        // Трек · Текст · Главная · Альбом: which screen is on the stage,
        // and a way to look at any.
        let loc = rows::current_locale(&ctx);
        let labels = Scene::ALL.map(|s| s.label_in(loc));
        let at_scene = Scene::ALL.iter().position(|s| *s == req.scene).unwrap_or(0);
        let mut bui = ui.new_child(UiBuilder::new().max_rect(buttons).id_salt(("settings-stage-scenes", tab)));
        if let Some(n) = connected(&mut bui, egui::Id::new("settings-stage-scene"), &labels, at_scene, &[]).0 {
            req.scene = Scene::ALL[n];
            req.parts.clear();
            req.script = Script::None;
            req.fit_home = false;
            req.beat = false;
            pages.settings_memory.scenes[stage_index(tab)] = Some(req.scene);
        }
        stage::request(&ctx, req);
    }
    Scrolled { offset: o.state.offset.y, max: (o.content_size.y - o.inner_rect.height()).max(0.0) }
}

/// The stage tab's slot in [`Memory::scenes`].
fn stage_index(tab: usize) -> usize {
    usize::from(tab == settings_help::TAB_LOOK)
}

/// The screen a stage tab shows when nothing asks for another.
fn tab_scene(tab: usize) -> Scene {
    if tab == settings_help::TAB_LYRICS { Scene::Lyrics } else { Scene::Track }
}

/// The settings option `i` of `id`'s row gives (shown on the stage before
/// it is picked), where it is a value of the prefs.
fn option_prefs(id: Id, p: &Prefs, i: usize) -> Option<Prefs> {
    match id {
        // A shape of the grid, the random pool's too: the cover in that
        // shape, big on the stage.
        Id::ShapePick | Id::ShapeRange => CoverShape::shapes().get(i).map(|c| Prefs { cover_shape: *c, ..p.clone() }),
        // The presets offer their own (the chevron's «Свои» too); the
        // sections of Главная are places, not values.
        Id::Preset(_) | Id::HomeSections => None,
        _ if i < id.choices_in(p.resolved_locale()).len() => {
            let mut q = p.clone();
            id.choose(&mut q, i);
            Some(q)
        }
        _ => None,
    }
}

/// What the stage shows this frame, by priority: the row being dragged, the
/// option or preset under the pointer (shown, not picked, the same frame it
/// is entered), the row under the pointer, else the tab's last screen.
/// Leaving the rows restores at once. A gap between neighbouring options or
/// rows keeps the last preview, so nothing flashes the saved values on the way.
#[allow(clippy::too_many_arguments)]
fn follow(
    ctx: &egui::Context,
    mem: &mut Memory,
    tab: usize,
    rect: Rect,
    p: &Prefs,
    rows: &[DrawnRow],
    offer: Option<preset::Offer>,
    changed: bool,
) -> StageRequest {
    let now = anim::now(ctx);
    let pointer = (!crate::is_scroll_hover_suppressed(ctx))
        .then(|| ctx.pointer_hover_pos())
        .flatten();
    let down = ctx.input(|i| i.pointer.any_down());
    // The row and option under the pointer: an open menu's item first (it
    // lies over other rows), then the row's own buttons.
    let in_menu = pointer.and_then(|at| rows.iter().find_map(|r| r.menu.iter().position(|m| m.contains(at)).map(|i| (r.id, Some(i)))));
    let on_row = |mem: &Memory| {
        let r = rows.iter().find(|r| r.hovered && pointer.is_some_and(|at| r.clip.contains(at)))?;
        let hit = pointer.and_then(|at| r.choices.iter().position(|c| c.contains(at)));
        // Between two options of this row, the one just shown stays.
        let opt = hit.or_else(|| {
            let line = r.choices.iter().copied().reduce(|a, b| a.union(b))?;
            let held = mem.shown.as_ref().filter(|s| s.id == r.id && s.offer.is_none()).and_then(|s| s.opt);
            pointer.is_some_and(|at| line.expand2(vec2(4.0, 6.0)).contains(at)).then_some(held).flatten()
        });
        Some((r.id, opt))
    };
    // Keyboard focus counts as the pointer while the pointer is on no row.
    let focused = || rows.iter().find(|r| r.focused).map(|r| (r.id, None));
    let under = in_menu.or_else(|| on_row(mem)).or_else(focused);
    // A drag is over once the button is up and nothing changes: the next
    // press (on any row) is not held to the row changed before it.
    if !down && !changed {
        mem.changed = None;
    }
    if changed {
        let dragging = down && mem.changed.is_some();
        match (dragging, under) {
            (true, _) => {
                if let Some(c) = mem.changed.as_mut() {
                    c.1 = now;
                }
            }
            (false, Some((id, _))) => mem.changed = Some((id, now)),
            (false, None) => {}
        }
    }
    let slot = stage_index(tab);
    let mut req = StageRequest::new(rect, mem.scenes[slot].unwrap_or_else(|| tab_scene(tab)), p.clone());
    // The stage just plays what the row or preset changes: no part outlined,
    // nothing zoomed in (the owner found both useless).
    let show = |req: &mut StageRequest, mem: &mut Memory, id: Id, prefs: Prefs| {
        if let Some(scene) = id.scene() {
            req.scene = scene;
            mem.scenes[slot] = Some(scene);
        }
        // In the look that has what the row tunes (the wave for a jump).
        let prefs = id.staged(&prefs);
        req.script = id.script(&prefs);
        req.prefs = prefs.clone();
        req.zoom = false;
        req.beat = id.needs_beat(&prefs);
        req.fit_home = id == Id::HomeSections;
    };
    // A drag stays on the row it started on. The pointer up, the row under
    // it shows at once.
    if let Some((id, _)) = mem.changed
        && down
        && id.part().is_some()
    {
        show(&mut req, &mut *mem, id, p.clone());
        mem.shown = None;
        ctx.request_repaint();
        return req;
    }
    let in_rows = pointer.is_some_and(|at| rows.iter().any(|r| r.clip.contains(at)));
    if let Some(o) = offer {
        mem.shown = Some(Shown { id: o.id, opt: None, offer: Some(o.prefs) });
    } else if let Some((id, opt)) = under {
        mem.shown = id.part().is_some().then(|| Shown { id, opt, offer: None });
    } else if !in_rows {
        mem.shown = None;
    }
    if let Some(s) = mem.shown.clone() {
        let prefs = s.offer.or_else(|| s.opt.and_then(|i| option_prefs(s.id, p, i))).unwrap_or_else(|| p.clone());
        show(&mut req, &mut *mem, s.id, prefs);
    }
    req
}

/// Ctrl+Z: one step back through this visit's changes (a slider's drag is
/// one step), from the prefs the page shows (`now`). The runtime's own
/// fields stay as they are now.
fn undo(ctx: &egui::Context, now: &Prefs, mem: &mut Memory, changed: bool, out: &mut Vec<Command>) {
    let down = ctx.input(|i| i.pointer.any_down());
    // A slider lets go of its value on the frame the button comes up.
    let pressed = down || ctx.input(|i| i.pointer.any_released());
    if changed {
        if !(pressed && mem.held) {
            mem.undo.push(now.clone());
            if mem.undo.len() > UNDO {
                mem.undo.remove(0);
            }
        }
        mem.held = down;
    } else if !down {
        mem.held = false;
    }
    // A text field being typed in keeps its own Ctrl+Z.
    if ctx.egui_wants_keyboard_input() || !ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::Z)) {
        return;
    }
    if let Some(before) = mem.undo.pop() {
        let back = restored(&before, now);
        out.push(Command::SetPref(PrefPatch::Edit { before: Box::new(now.clone()), after: Box::new(back.clone()) }));
        mem.pending = Some(Pending { before: now.clone(), after: back, at: anim::now(ctx) });
    }
}

/// `before` with what the runtime itself keeps in the prefs (accounts,
/// devices, the mode, hidden mixes) as it is `now`.
fn restored(before: &Prefs, now: &Prefs) -> Prefs {
    let mut p = before.clone();
    p.masters_dir = now.masters_dir.clone();
    p.fallback_seed = now.fallback_seed;
    p.prowlarr_url = now.prowlarr_url.clone();
    p.prowlarr_configured = now.prowlarr_configured;
    p.output_devices = now.output_devices.clone();
    p.metadata_contact = now.metadata_contact.clone();
    p.acoustid_configured = now.acoustid_configured;
    p.lastfm_configured = now.lastfm_configured;
    p.lastfm_secret_configured = now.lastfm_secret_configured;
    p.lastfm_session_configured = now.lastfm_session_configured;
    p.lastfm_auth_pending = now.lastfm_auth_pending;
    p.listenbrainz_configured = now.listenbrainz_configured;
    p.home_card = now.home_card;
    p.home_hidden_mixes = now.home_hidden_mixes.clone();
    p.lyrics_settings_seen = now.lyrics_settings_seen;
    p.settings_deep = now.settings_deep;
    p.settings_rev = now.settings_rev;
    p
}

/// «Настройки» on the left and «Просто · Подробно» on the right, with
/// the switch on its own line when the two don't fit side by side.
fn header(ui: &mut Ui, deep: bool) -> Option<bool> {
    let loc = rows::current_locale(ui.ctx());
    let s = Theme::get(ui.ctx()).scheme;
    let levels = i18n::settings_in(loc);
    let modes = [levels.level_simple, levels.level_deep];
    let w = ui.available_width();
    let toggle_w = super::connected_width(ui, &modes).min(w);
    let h = Size::S.height();
    let (line, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
    let title = i18n::nav_in(loc).settings;
    let title_g = crate::typography::layout(ui.painter(), TypeRole::HeadlineMedium.style().job(title, s.on_surface));
    let title_w = title_g.size().x;
    ui.painter().galley(pos2(line.left(), line.center().y - title_g.size().y * 0.5), title_g, s.on_surface);

    let mode_line = if w < title_w + 16.0 + toggle_w {
        ui.add_space(8.0);
        ui.allocate_exact_size(vec2(w, h), Sense::hover()).0
    } else {
        line
    };
    let at = Rect::from_min_size(pos2(mode_line.right() - toggle_w, mode_line.center().y - h * 0.5), vec2(toggle_w, h));
    let mut cui = ui.new_child(UiBuilder::new().max_rect(at).id_salt("settings-mode"));
    let (pick, _) = connected(&mut cui, egui::Id::new("set-mode"), &modes, usize::from(deep), &[]);
    pick.map(|n| n == 1)
}

/// The eight tabs: horizontal touch chips on phone, a connected group on wide
/// windows, or a menu chip on narrow desktop windows.
fn tabs(ui: &mut Ui, tab: usize) -> Option<usize> {
    let labels = i18n::settings::tabs_in(rows::current_locale(ui.ctx()));
    if crate::is_phone(ui.ctx()) {
        let mut picked = None;
        crate::horizontal_scroll(ui, "set-tabs-phone")
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 8.0;
                    for (i, label) in labels.iter().enumerate() {
                        if ui.add(crate::components::FilterChip::new(*label, i == tab).id_salt(("set-tab-chip", i))).clicked() {
                            picked = Some(i);
                        }
                    }
                    ui.add_space(8.0);
                });
            });
        return picked;
    }
    if ui.available_width() < super::connected_width(ui, &labels) {
        let options: Vec<(String, bool)> = labels.iter().enumerate().map(|(i, t)| ((*t).to_owned(), i == tab)).collect();
        return rows::dropdown(ui, "set-tab-menu", labels[tab], &options);
    }
    connected(ui, egui::Id::new("set-tab"), &labels, tab, &[]).0
}

/// The recommendations' preferences `p` changed from `before`, as
/// [`PrefPatch`]es.
fn recs_patches(before: &Prefs, p: &Prefs) -> Vec<PrefPatch> {
    let mut out = Vec::new();
    if p.autoplay != before.autoplay {
        out.push(PrefPatch::Autoplay(p.autoplay));
    }
    if p.autoplay_continue_world != before.autoplay_continue_world {
        out.push(PrefPatch::AutoplayContinueWorld(p.autoplay_continue_world));
    }
    if p.mixes_downloaded_only != before.mixes_downloaded_only {
        out.push(PrefPatch::MixesDownloadedOnly(p.mixes_downloaded_only));
    }
    if p.mixes_with_new != before.mixes_with_new {
        out.push(PrefPatch::MixesWithNew(p.mixes_with_new));
    }
    let cleared = p.radio_new_share_by.is_empty() && !before.radio_new_share_by.is_empty();
    if p.radio_new_share != before.radio_new_share || cleared {
        out.push(PrefPatch::RadioNewShare(p.radio_new_share));
    }
    for (kind, share) in &p.radio_new_share_by {
        if before.radio_new_share_by.get(kind) != Some(share) {
            out.push(PrefPatch::RadioNewShareBy(*kind, *share));
        }
    }
    let flags = [
        (p.dislike_button, before.dislike_button, PrefPatch::DislikeButton as fn(bool) -> PrefPatch),
        (p.dislike_skips, before.dislike_skips, PrefPatch::DislikeSkips),
        (p.dislike_skip_everywhere, before.dislike_skip_everywhere, PrefPatch::DislikeSkipEverywhere),
        (p.dislike_in_recs, before.dislike_in_recs, PrefPatch::DislikeInRecs),
        (p.background_counts_less, before.background_counts_less, PrefPatch::BackgroundCountsLess),
        (p.profiles_split, before.profiles_split, PrefPatch::ProfilesSplit),
        (p.mixes_profiles, before.mixes_profiles, PrefPatch::MixesProfiles),
        (p.mixes_everything, before.mixes_everything, PrefPatch::MixesEverything),
        (p.mixes_moods, before.mixes_moods, PrefPatch::MixesMoods),
        (p.mixes_on_repeat, before.mixes_on_repeat, PrefPatch::MixesOnRepeat),
        (p.graph_use, before.graph_use, PrefPatch::GraphUse),
        (p.graph_services, before.graph_services, PrefPatch::GraphServices),
        (p.graph_open_data, before.graph_open_data, PrefPatch::GraphOpenData),
        (p.graph_personal, before.graph_personal, PrefPatch::GraphPersonal),
        (p.library_as_taste, before.library_as_taste, PrefPatch::LibraryAsTaste),
    ];
    for (now, was, patch) in flags {
        if now != was {
            out.push(patch(now));
        }
    }
    if p.profile_names != before.profile_names {
        out.push(PrefPatch::ProfileNames(p.profile_names));
    }
    if p.background_cards != before.background_cards {
        out.push(PrefPatch::BackgroundCards(p.background_cards));
    }
    if p.radio_no_repeat_hours != before.radio_no_repeat_hours {
        out.push(PrefPatch::RadioNoRepeat(p.radio_no_repeat_hours));
    }
    if p.radio_explore != before.radio_explore {
        out.push(PrefPatch::RadioExplore(p.radio_explore));
    }
    if p.radio_unheard != before.radio_unheard {
        out.push(PrefPatch::RadioUnheard(p.radio_unheard));
    }
    if p.sound_neural != before.sound_neural
        && let Some(m) = p.sound_neural
    {
        out.push(PrefPatch::SoundNeural(m));
    }
    if p.sound_device != before.sound_device {
        out.push(PrefPatch::SoundDevice(p.sound_device));
    }
    if p.karaoke_model != before.karaoke_model {
        out.push(PrefPatch::KaraokeModel(p.karaoke_model));
    }
    if p.karaoke_cache_mb != before.karaoke_cache_mb {
        out.push(PrefPatch::KaraokeCacheMb(p.karaoke_cache_mb));
    }
    if p.karaoke_show_button != before.karaoke_show_button {
        out.push(PrefPatch::KaraokeShowButton(p.karaoke_show_button));
    }
    out
}

/// Commands from list items' trailing closures (they cannot borrow `out`).
fn out_push(ui: &Ui, c: Command) {
    let id = egui::Id::new("set-align-pushed");
    ui.ctx().data_mut(|d| d.get_temp_mut_or_default::<Vec<Command>>(id).push(c));
}

fn take_pushed(ui: &Ui) -> Vec<Command> {
    let id = egui::Id::new("set-align-pushed");
    ui.ctx().data_mut(|d| std::mem::take(d.get_temp_mut_or_default::<Vec<Command>>(id)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::pages::settings_help::DrawnRow;

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().install(&ctx);
        ctx
    }

    /// The rows the page draws on `tab` in a `width` wide page.
    fn drawn(ctx: &egui::Context, state: &ViewState, tab: usize, deep: bool, width: f32) -> Vec<DrawnRow> {
        let mut pages = PageState::default();
        pages.settings_tab = tab;
        pages.settings_deep = Some(deep);
        let mut rows = Vec::new();
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 900.0))),
                time: Some(f64::from(frame) * 0.1),
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut done = ctx.run_ui(input, |ui| {
                page(ui, state, 96.0, None, &mut pages, &mut out);
            });
            done.textures_delta.clear();
            rows = settings_help::drawn_rows(ctx).1;
        }
        rows
    }

    #[test]
    fn localized_tabs_fit_and_switch_to_storage_and_system() {
        use egui::{Event, PointerButton, Pos2, RawInput};
        use settings_help::{TAB_MUSIC, TAB_STORAGE, TAB_SYSTEM};

        for loc in [i18n::Locale::Ru, i18n::Locale::En] {
            let labels = i18n::settings::tabs_in(loc);
            assert_eq!(labels.len(), 8);
            for width in [480.0, 660.0, 760.0, 900.0, 1280.0] {
                let ctx = context();
                let mut time = 0.0;
                let mut frame = |tab: usize, events: Vec<Event>| {
                    time += 0.2;
                    let mut menu = None;
                    let mut picked = None;
                    let mut wide = false;
                    let input = RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width + 80.0, 720.0))),
                        time: Some(time),
                        events,
                        ..Default::default()
                    };
                    let mut output = ctx.run_ui(input, |ui| {
                        ui.set_width(width);
                        ui.add_space(12.0);
                        rows::set_locale(ui.ctx(), loc);
                        wide = width >= super::super::connected_width(ui, &labels);
                        if let Some(i) = tabs(ui, tab) {
                            picked = Some(i);
                        }
                        menu = crate::components::Menu::item_rects(ui.ctx(), ("set-tab-menu", "menu"));
                    });
                    output.textures_delta.clear();
                    let mut strip = Vec::new();
                    for shape in &output.shapes {
                        if let egui::Shape::Text(t) = &shape.shape
                            && let Some(i) = labels.iter().position(|&label| label == t.galley.text())
                        {
                            let rect = t.galley.rect.translate(t.pos.to_vec2());
                            assert!(rect.is_finite() && rect.left() >= -1.0 && rect.right() <= width + 1.0);
                            assert!(shape.clip_rect.expand(1.0).contains_rect(rect));
                            if rect.center().y < 52.0 {
                                strip.push((i, rect));
                            }
                        }
                    }
                    (wide, strip, menu, picked)
                };
                let click = |pos, pressed| vec![
                    Event::PointerMoved(pos),
                    Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE },
                ];
                let mut current = TAB_MUSIC;
                for target in [TAB_STORAGE, TAB_SYSTEM] {
                    // Settle the dropdown's exit before measuring the next selection.
                    for _ in 0..5 {
                        frame(current, vec![]);
                    }
                    let (wide, strip, menu, _) = frame(current, vec![]);
                    assert!(menu.is_none());
                    assert_eq!(strip.len(), if wide { labels.len() } else { 1 }, "{loc:?} {width}");
                    assert!(strip.windows(2).all(|pair| pair[0].1.right() < pair[1].1.left()));
                    for r in ctx.interactive_rects_last_pass() {
                        assert!(r.is_finite() && r.left() >= -1.0 && r.right() <= width + 1.0);
                    }
                    let at = if wide {
                        assert_eq!(strip[target].0, target);
                        strip[target].1.center()
                    } else {
                        assert_eq!(strip[0].0, current);
                        let anchor = strip[0].1.center();
                        frame(current, click(anchor, true));
                        frame(current, click(anchor, false));
                        for _ in 0..5 {
                            frame(current, vec![]);
                        }
                        let items = frame(current, vec![]).2.expect("open tab menu");
                        assert_eq!(items.len(), labels.len());
                        assert!(items.iter().all(|r| r.is_positive() && r.right() <= width + 1.0));
                        items[target].center()
                    };
                    frame(current, vec![Event::PointerMoved(at)]);
                    frame(current, click(at, true));
                    let picked = frame(current, click(at, false)).3;
                    assert_eq!(picked, Some(target), "{loc:?} {width}");
                    current = target;
                }
            }
        }
    }

    /// «Подробно» draws the rows of «Просто» in the same order with the
    /// others between them, «Просто» draws only its own, and a developer
    /// row shows only in «Подробно» of an own build.
    #[test]
    fn simple_rows_are_a_subsequence_of_deep_rows_on_every_tab() {
        let ctx = context();
        let state = crate::screens::sweep::survey_state();
        for tab in 0..TABS.len() {
            let simple: Vec<Id> = drawn(&ctx, &state, tab, false, 1280.0).into_iter().map(|r| r.id).collect();
            let deep: Vec<Id> = drawn(&ctx, &state, tab, true, 1280.0).into_iter().map(|r| r.id).collect();
            assert!(!simple.is_empty(), "tab {tab}");
            if tab == settings_help::TAB_STORAGE {
                assert!(deep.len() >= simple.len());
            } else {
                assert!(deep.len() > simple.len(), "tab {tab}: {} / {}", simple.len(), deep.len());
            }
            for id in &simple {
                assert_eq!(id.level(), Level::Simple, "{id:?} in «Просто»");
                assert_eq!(id.tab(), tab, "{id:?}");
            }
            let mut it = deep.iter();
            for id in &simple {
                assert!(it.any(|d| d == id), "tab {tab}: {id:?} out of order in «Подробно»");
            }
            for id in &deep {
                assert_eq!(id.tab(), tab, "{id:?}");
                assert!(id.level() != Level::Dev || brand::own_build(), "{id:?}");
            }
        }
    }

    /// «Меню трека» is a row of «Вид» → «Окно» in «Подробно», with a
    /// name for each item and each of its three places.
    #[test]
    fn the_track_menu_has_its_row() {
        let ctx = context();
        let mut state = crate::screens::sweep::survey_state();
        state.prefs.language = i18n::LangPref::Ru;
        let deep = drawn(&ctx, &state, settings_help::TAB_LOOK, true, 1280.0);
        let row = deep.iter().find(|r| r.id == Id::TrackMenu).expect("the row");
        assert_eq!((row.label.as_str(), row.group.as_str()), ("Меню трека", "Окно"));
        assert!(!drawn(&ctx, &state, settings_help::TAB_LOOK, false, 1280.0).iter().any(|r| r.id == Id::TrackMenu));
        for loc in [i18n::Locale::Ru, i18n::Locale::En] {
            assert_eq!(look::track_menu_places(loc).len(), nikgob_view::TrackMenuPlace::ALL.len());
            let names: std::collections::BTreeSet<&str> = nikgob_view::TrackMenuItem::ALL.iter().map(|i| i.label_in(loc)).collect();
            assert_eq!(names.len(), nikgob_view::TrackMenuItem::ALL.len());
        }
    }

    /// A link to a row «Просто» does not show opens this visit in
    /// «Подробно»; a developer row in a handout build, and any whole
    /// group, lands on a row users see.
    #[test]
    fn links_show_their_row() {
        assert_eq!(link_target(Id::SeedRatio, false, false, false), (Id::SeedRatio, true));
        assert_eq!(link_target(Id::SeedRatio, false, true, false), (Id::SeedRatio, false));
        assert_eq!(link_target(Id::Autoplay, false, false, false), (Id::Autoplay, false));
        assert_eq!(link_target(Id::LyricsUi, false, false, true), (Id::LyricsUi, true));
        assert_eq!(link_target(Id::LyricsUi, false, false, false), (Id::LyricsStyle, false));
        assert_eq!(link_target(Id::LyricsUi, true, true, true), (Id::LyricsStyle, false));
        assert_eq!(link_target(Id::LyricsGpu, false, false, false), (Id::LyricsModels, false));

        // The page itself: «Просто», a link to a deep row draws it.
        let ctx = context();
        let state = ViewState::default();
        let mut pages = PageState::default();
        pages.settings_deep = Some(false);
        pages.open_setting(Id::SeedRatio);
        let mut seen = false;
        for frame in 0..3 {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0))),
                time: Some(f64::from(frame) * 0.1),
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut done = ctx.run_ui(input, |ui| {
                page(ui, &state, 96.0, None, &mut pages, &mut out);
            });
            done.textures_delta.clear();
            seen |= settings_help::drawn_rows(&ctx).1.iter().any(|r| r.id == Id::SeedRatio);
        }
        assert!(seen, "the linked deep row is drawn");
        assert_eq!(pages.settings_tab, settings_help::TAB_DOWNLOADS);
        assert_eq!(pages.settings_deep, Some(false), "the saved mode stays");
    }

    /// One frame of the page alone at `time`, the pointer at `at`, with
    /// `events`; what it sent.
    fn run(ctx: &egui::Context, state: &ViewState, pages: &mut PageState, time: f64, at: Option<egui::Pos2>, events: Vec<egui::Event>) -> Vec<Command> {
        let mut all: Vec<egui::Event> = at.map(egui::Event::PointerMoved).into_iter().collect();
        all.extend(events);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0))),
            time: Some(time),
            events: all,
            ..Default::default()
        };
        let mut out = Vec::new();
        let mut done = ctx.run_ui(input, |ui| {
            page(ui, state, 96.0, None, pages, &mut out);
        });
        done.textures_delta.clear();
        out
    }

    /// The saved mode is the prefs' (the owner's build is given «Подробно»
    /// once, a new user starts in «Просто»).
    #[test]
    fn the_mode_comes_from_the_prefs() {
        let ctx = context();
        for deep in [false, true] {
            let mut state = crate::screens::sweep::survey_state();
            state.prefs.settings_deep = deep;
            let mut pages = PageState::default();
            pages.settings_tab = settings_help::TAB_LOOK;
            for f in 0..3 {
                run(&ctx, &state, &mut pages, f64::from(f) * 0.1, None, Vec::new());
            }
            let rows = settings_help::drawn_rows(&ctx).1;
            assert_eq!(rows.iter().any(|r| r.id == Id::CoverDir), deep, "deep {deep}");
            assert!(rows.iter().any(|r| r.id == Id::Preset(nikgob_view::presets::Area::Track)), "the preset shows in both");
        }
        assert!(!Prefs::first_start().settings_deep);
    }

    /// The preset under the pointer is drawn on the stage (all of it, every
    /// part outlined) and nothing is sent until it is clicked.
    #[test]
    fn a_preset_under_the_pointer_is_shown_not_kept() {
        use nikgob_view::presets::Area;
        let ctx = context();
        let state = crate::screens::sweep::survey_state();
        let mut pages = PageState::default();
        pages.settings_tab = settings_help::TAB_LOOK;
        pages.settings_deep = Some(true);
        for f in 0..3 {
            run(&ctx, &state, &mut pages, f64::from(f) * 0.1, None, Vec::new());
        }
        let rows = settings_help::drawn_rows(&ctx).1;
        let tiles = rows.iter().find(|r| r.id == Id::Preset(Area::Track)).map(|r| r.choices.clone()).unwrap_or_default();
        assert_eq!(tiles.len(), 3, "Строго · Живо · Максимум");
        let at = tiles[0].center();
        let mut sent = Vec::new();
        for t in [1.0, 1.1, 1.3, 1.5] {
            sent.extend(run(&ctx, &state, &mut pages, t, Some(at), Vec::new()));
        }
        assert!(!sent.iter().any(|c| matches!(c, Command::SetPrefs(_) | Command::SetPref(_))), "{sent:?}");
        let req = stage::requested(&ctx).expect("a stage beside the rows");
        assert_eq!(req.prefs, Area::Track.with(&state.prefs, 0));
        assert_eq!(req.scene, Scene::Track);
        assert!(req.parts.is_empty() && !req.zoom, "the stage just plays the preset");
    }

    /// Every option of every choice row beside the stage, in «Просто» and
    /// in «Подробно»: with the pointer on it the stage is asked for the
    /// settings that option gives (the animation picked is the one shown),
    /// and nothing is sent.
    #[test]
    fn every_option_under_the_pointer_is_what_the_stage_shows() {
        let ctx = context();
        let mut state = crate::screens::sweep::survey_state();
        state.prefs.lyrics_style = 0;
        // One context for every pass: its clock only goes forward.
        let mut t = 0.0;
        for tab in [settings_help::TAB_LYRICS, settings_help::TAB_LOOK] {
            for deep in [false, true] {
                let mut pages = PageState::default();
                pages.settings_tab = tab;
                pages.settings_deep = Some(deep);
                for _ in 0..3 {
                    t += 0.1;
                    run(&ctx, &state, &mut pages, t, None, Vec::new());
                }
                let rows = settings_help::drawn_rows(&ctx).1;
                let mut checked = Vec::new();
                for r in &rows {
                    let n = r.id.choices().len();
                    if n == 0 || r.choices.len() != n || r.id.part().is_none() || matches!(r.id, Id::Preset(_)) {
                        continue;
                    }
                    for (i, rect) in r.choices.iter().enumerate() {
                        // Only what is on screen can be pointed at.
                        if !r.clip.contains_rect(*rect) {
                            continue;
                        }
                        let mut sent = Vec::new();
                        for _ in 0..2 {
                            t += 0.1;
                            sent.extend(run(&ctx, &state, &mut pages, t, Some(rect.center()), Vec::new()));
                        }
                        assert!(!sent.iter().any(|c| matches!(c, Command::SetPrefs(_) | Command::SetPref(_))), "{:?} option {i} (deep {deep}): {sent:?}", r.id);
                        let req = stage::requested(&ctx).expect("a stage beside the rows");
                        let option = option_prefs(r.id, &state.prefs, i).expect("an option of the prefs");
                        assert_eq!(req.prefs, r.id.staged(&option), "{:?} option {i} (deep {deep})", r.id);
                        if r.id == Id::LyricsStyle {
                            assert_eq!(usize::from(req.prefs.lyrics_style), i, "deep {deep}");
                            assert_eq!(req.scene, Scene::Lyrics);
                        }
                        checked.push((r.id, i));
                    }
                }
                let first = if tab == settings_help::TAB_LYRICS { Id::LyricsStyle } else { Id::Theme };
                for i in 0..first.choices().len() {
                    assert!(checked.contains(&(first, i)), "{first:?} option {i} (deep {deep}): {checked:?}");
                }
                if tab == settings_help::TAB_LYRICS {
                    assert!(checked.contains(&(Id::LyricsUnit, 0)), "«Шаг подсветки» in both modes (deep {deep})");
                }
            }
        }
    }

    /// A press is held to the row being dragged only while that drag lasts:
    /// after a change, pressing an option of another row still shows that
    /// option.
    #[test]
    fn a_press_after_a_change_is_not_held_to_the_changed_row() {
        let ctx = context();
        let p = Prefs::default();
        let stage_rect = Rect::from_min_size(pos2(700.0, 100.0), vec2(500.0, 320.0));
        let at = pos2(60.0, 60.0);
        let style = DrawnRow {
            id: Id::LyricsStyle,
            label: String::new(),
            group: String::new(),
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 120.0)),
            button: Rect::NOTHING,
            control: None,
            choices: vec![Rect::from_min_size(pos2(200.0, 0.0), vec2(10.0, 10.0)), Rect::from_center_size(at, vec2(40.0, 40.0))],
            menu: Vec::new(),
            clip: Rect::EVERYTHING,
            opacity: 1.0,
            enabled: true,
            hovered: true,
            focused: false,
        };
        let rows = [style];
        let mut mem = Memory { changed: Some((Id::LyricsDim, 0.0)), ..Memory::default() };
        let press = egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() };
        let mut last = None;
        for (i, events) in [vec![egui::Event::PointerMoved(at)], vec![egui::Event::PointerMoved(at), press]].into_iter().enumerate() {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0))),
                time: Some(0.1 * (i + 1) as f64),
                events,
                ..Default::default()
            };
            let mut done = ctx.run_ui(input, |ui| {
                let c = ui.ctx().clone();
                last = Some(follow(&c, &mut mem, settings_help::TAB_LYRICS, stage_rect, &p, &rows, None, false));
            });
            done.textures_delta.clear();
        }
        assert!(mem.changed.is_none());
        assert_eq!(last.expect("a request").prefs.lyrics_style, 1, "«Фокус» under the pressed pointer");
    }

    /// What the stage shows by the row under the pointer, once it rests
    /// there: the row's screen and part (a small part brought up), the
    /// option under the pointer shown before it is picked with its scene
    /// acted out, and a row not on the stage changes nothing.
    #[test]
    fn the_stage_follows_the_row_under_the_pointer() {
        let ctx = context();
        let p = Prefs::default();
        let stage_rect = Rect::from_min_size(pos2(700.0, 100.0), vec2(500.0, 320.0));
        let at = pos2(60.0, 60.0);
        let here = Rect::from_center_size(at, vec2(40.0, 40.0));
        let row = |id: Id, choices: Vec<Rect>| DrawnRow {
            id,
            label: String::new(),
            group: String::new(),
            rect: Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 120.0)),
            button: Rect::NOTHING,
            control: None,
            choices,
            menu: Vec::new(),
            clip: Rect::EVERYTHING,
            opacity: 1.0,
            enabled: true,
            hovered: true,
            focused: false,
        };
        let mut mem = Memory::default();
        let mut t = 0.0;
        let mut step = |rows: &[DrawnRow], mem: &mut Memory| -> StageRequest {
            t += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0))),
                time: Some(t),
                events: vec![egui::Event::PointerMoved(at)],
                ..Default::default()
            };
            let mut req = None;
            let mut done = ctx.run_ui(input, |ui| {
                let c = ui.ctx().clone();
                req = Some(follow(&c, mem, settings_help::TAB_LOOK, stage_rect, &p, rows, None, false));
            });
            done.textures_delta.clear();
            req.expect("a request")
        };
        let progress = [row(Id::ProgressWave, Vec::new())];
        let first = step(&progress, &mut mem);
        assert_eq!((first.scene, first.parts.clone(), first.zoom), (Scene::Track, Vec::new(), false), "the row shows the frame it is entered");
        assert!(!first.beat, "a wave is not a beat");

        let volume = [row(Id::NpVolume, vec![Rect::from_min_size(pos2(200.0, 0.0), vec2(10.0, 10.0)), here])];
        for _ in 0..3 {
            let _ = step(&volume, &mut mem);
        }
        let pill = step(&volume, &mut mem);
        assert!(!pill.prefs.np_volume && pill.prefs.np_volume_pop, "the option under the pointer is shown");
        assert_eq!((pill.script, pill.parts.clone()), (Script::Volume, Vec::new()));

        let date = [row(Id::AlbumDate, Vec::new())];
        for _ in 0..3 {
            let _ = step(&date, &mut mem);
        }
        assert_eq!(step(&date, &mut mem).scene, Scene::Album);
        let window = [row(Id::RailCompact, Vec::new())];
        for _ in 0..3 {
            let _ = step(&window, &mut mem);
        }
        let still = step(&window, &mut mem);
        assert_eq!(still.scene, Scene::Album, "the last screen stays");
        assert!(still.parts.is_empty());
    }

    /// Ctrl+Z takes back this visit's changes one by one (a drag is one),
    /// at most 20, and leaves what the runtime keeps in the prefs alone.
    #[test]
    fn ctrl_z_takes_a_change_back() {
        let ctx = context();
        let mut state = ViewState::default();
        let mut mem = Memory::default();
        let mut t = 0.0;
        let mut frame = |state: &ViewState, mem: &mut Memory, changed: bool, events: Vec<egui::Event>| -> Vec<Command> {
            t += 0.1;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 900.0))),
                time: Some(t),
                events,
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut done = ctx.run_ui(input, |ui| {
                let c = ui.ctx().clone();
                undo(&c, &state.prefs, mem, changed, &mut out);
            });
            done.textures_delta.clear();
            out
        };
        let was = state.prefs.ring;
        assert!(frame(&state, &mut mem, true, Vec::new()).is_empty());
        state.prefs.ring = !was;
        state.prefs.output_devices = vec!["Наушники".into()];
        let ctrl = egui::Modifiers { ctrl: true, command: true, ..Default::default() };
        let z = egui::Event::Key { key: Key::Z, physical_key: None, pressed: true, repeat: false, modifiers: ctrl };
        let out = frame(&state, &mut mem, false, vec![z.clone()]);
        let [Command::SetPref(PrefPatch::Edit { after: back, .. })] = out.as_slice() else { panic!("{out:?}") };
        assert_eq!(back.ring, was);
        assert_eq!(back.output_devices, state.prefs.output_devices, "the runtime's own stay");
        assert!(frame(&state, &mut mem, false, vec![z]).is_empty(), "nothing more to take back");

        // A drag: one step for the whole press.
        let at = pos2(10.0, 10.0);
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        frame(&state, &mut mem, true, vec![egui::Event::PointerMoved(at), press(true)]);
        frame(&state, &mut mem, true, Vec::new());
        frame(&state, &mut mem, false, vec![press(false)]);
        assert_eq!(mem.undo.len(), 1);
        for _ in 0..30 {
            frame(&state, &mut mem, true, Vec::new());
        }
        assert_eq!(mem.undo.len(), UNDO);
    }

    /// The runtime a few frames behind the page (the size the user set a
    /// moment before still on its way): a row changed meanwhile reaches the
    /// prefs without taking that size back — the page used to send its
    /// whole copy, which had the old size — and the page keeps showing its
    /// change until the runtime has it, sending nothing twice.
    #[test]
    fn a_change_made_while_the_runtime_is_behind_keeps_the_size() {
        let ctx = context();
        let state = crate::screens::sweep::survey_state();
        let mut pages = PageState::default();
        pages.settings_tab = settings_help::TAB_LYRICS;
        pages.settings_deep = Some(true);
        let mut t = 0.0;
        for _ in 0..3 {
            t += 0.1;
            run(&ctx, &state, &mut pages, t, None, Vec::new());
        }
        let rows = settings_help::drawn_rows(&ctx).1;
        let unit = rows.iter().find(|r| r.id == Id::LyricsUnit).expect("«Шаг подсветки»");
        let i = (Id::LyricsUnit.chosen(&state.prefs) + 1) % Id::LyricsUnit.choices().len();
        let at = unit.choices[i].center();
        let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        let mut sent = Vec::new();
        for pressed in [true, false] {
            t += 0.1;
            sent.extend(run(&ctx, &state, &mut pages, t, Some(at), vec![press(pressed)]));
        }
        let mut runtime = Prefs { lyrics_scale: 0.9, ..state.prefs.clone() };
        for c in &sent {
            match c {
                Command::SetPrefs(p) => runtime = (**p).clone(),
                Command::SetPref(patch) => patch.apply(&mut runtime),
                _ => {}
            }
        }
        assert_eq!(Id::LyricsUnit.chosen(&runtime), i, "the click is made: {sent:?}");
        assert_eq!(runtime.lyrics_scale, 0.9, "the size set before stays");
        // Drawn again on the runtime's old prefs: its change shows, and is
        // not sent again.
        t += 0.1;
        let again = run(&ctx, &state, &mut pages, t, Some(at), Vec::new());
        assert!(again.is_empty(), "{again:?}");
        let req = stage::requested(&ctx).expect("a stage beside the rows");
        assert_eq!(Id::LyricsUnit.chosen(&req.prefs), i);
        // The runtime has it: the page shows the runtime's prefs again.
        let caught_up = ViewState { prefs: runtime.clone(), ..state.clone() };
        t += 0.1;
        assert!(run(&ctx, &caught_up, &mut pages, t, None, Vec::new()).is_empty());
        assert!(pages.settings_memory.pending.is_none());
    }

    /// Every field a preset owns has its row on the preset's tab, and every
    /// row of «Экран трека» and «Вид текста» has a screen and a part on the
    /// stage.
    #[test]
    fn preset_fields_have_rows_and_stage_rows_have_parts() {
        use nikgob_view::presets::Area;
        let ctx = context();
        let state = crate::screens::sweep::survey_state();
        for area in Area::ALL.into_iter().filter(|a| !a.names().is_empty()) {
            let tab = Id::Preset(area).tab();
            let rows: Vec<Id> = drawn(&ctx, &state, tab, true, 1280.0).into_iter().map(|r| r.id).collect();
            assert!(rows.contains(&Id::Preset(area)), "{area:?}");
            for &f in area.fields() {
                let ids = settings_help::preset_rows(f);
                assert!(!ids.is_empty(), "{f:?}");
                for id in ids {
                    assert_eq!(id.tab(), tab, "{f:?} → {id:?}");
                    assert!(rows.contains(&id), "{f:?} → {id:?} is not drawn");
                }
            }
            let simple: Vec<Id> = drawn(&ctx, &state, tab, false, 1280.0).into_iter().map(|r| r.id).collect();
            assert!(simple.contains(&Id::Preset(area)), "{area:?} in «Просто»");
        }
        let st = i18n::settings_tabs_in(state.prefs.resolved_locale());
        for (tab, group) in [(settings_help::TAB_LOOK, st.g_track_screen), (settings_help::TAB_LYRICS, st.g_lyrics_look)] {
            let rows = drawn(&ctx, &state, tab, true, 1280.0);
            let staged: Vec<&DrawnRow> = rows.iter().filter(|r| r.group == group).collect();
            assert!(staged.len() > 10, "tab {tab}");
            for r in staged {
                assert!(r.id.scene().is_some() && r.id.part().is_some(), "{:?}", r.id);
            }
        }
    }

    /// Wide: the stage on the right, the rows ≤ 600; narrow: a strip over
    /// the rows; mini mode and tabs without a stage: none.
    #[test]
    fn the_stage_has_its_place_by_width() {
        let window = vec2(1280.0, 800.0);
        // A 1280 window with the rail open.
        let wide = arrange(Rect::from_min_size(pos2(280.0, 200.0), vec2(976.0, 600.0)), window, true);
        let stage = wide.stage.expect("a stage when wide");
        assert!(wide.rows.width() <= 600.0 && wide.rows.width() >= 460.0);
        assert!(stage.left() > wide.rows.right() && stage.right() <= 1256.0 + 0.1 && stage.width() > 400.0);
        assert!(wide.buttons.is_some_and(|b| b.top() > stage.bottom()));
        assert_eq!(stage.top(), wide.rows.top() + STAGE_TOP, "on the line of the first group's title");
        let narrow = arrange(Rect::from_min_size(pos2(100.0, 200.0), vec2(700.0, 600.0)), vec2(800.0, 800.0), true);
        let strip = narrow.stage.expect("a strip when narrow");
        assert_eq!(strip.width(), 700.0);
        assert!((180.0..=300.0).contains(&strip.height()));
        assert!(narrow.rows.top() > strip.bottom());
        let mini = arrange(Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 600.0)), vec2(500.0, 800.0), true);
        assert!(mini.stage.is_none());
        let plain = arrange(Rect::from_min_size(pos2(0.0, 0.0), vec2(1400.0, 600.0)), window, false);
        assert!(plain.stage.is_none() && plain.content_w == 840.0);
    }

    #[test]
    fn language_row_renders_at_top_of_look_using_prefs_locale() {
        let ctx = context();
        let mut state = crate::screens::sweep::survey_state();
        state.prefs.language = nikgob_view::LangPref::En;
        let simple = drawn(&ctx, &state, settings_help::TAB_LOOK, false, 1280.0);
        let first = simple.first().expect("first row of TAB_LOOK");
        assert_eq!(first.id, Id::Language);
        assert_eq!(first.group, "Theme");
        assert_eq!(first.label, "Language");

        state.prefs.language = nikgob_view::LangPref::Ru;
        let deep = drawn(&ctx, &state, settings_help::TAB_LOOK, true, 1280.0);
        let first_deep = deep.first().expect("first row of TAB_LOOK in deep mode");
        assert_eq!(first_deep.id, Id::Language);
        assert_eq!(first_deep.group, "Тема");
        assert_eq!(first_deep.label, "Язык");
    }
}
