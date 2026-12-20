//! The player: the mini player over the navigation bar and the full one
//! it grows into (Metrolist's bottom-sheet player over our Now Playing).
//! One spring opens it, 0 the capsule … 1 the screen: a tap or a drag up
//! on the capsule, a drag down anywhere on the player (or ⌄) closes it,
//! and a finger let go hands its speed to the spring. Sideways on the
//! capsule or on the cover changes the song. The capsule's cover ring
//! plays and pauses: ▶ over the dimmed cover while paused, the loading
//! indicator while it waits; its fill is the playing cover's tone fading
//! into the bar's surface container, and its end holds ♥ and next.
//!
//! The full player, top to bottom (Metrolist's): ⌄ in a circle, where the
//! music comes from (a link to it), where it plays in a circle; the cover
//! in its shape (or, with the lyrics on, a small cover in a head over the
//! lyrics); the title and the artists with ♥ and «Поделиться» in a
//! connected pair; the wavy progress with the times and the sound's
//! quality; previous, play and next as one connected row whose pressed
//! button grows (play turns from a pill into a rounded square while it
//! plays); and along the bottom the queue, the lyrics, shuffle, repeat and
//! the sound as toggles 6 dp apart, outlined while off and filled while
//! on, with ⋮ at the end.

use std::time::Duration;

use egui::{Id, Pos2, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{LoadingIndicator, Slider, anim};
use nikgob_md3e::screens::phone;
use nikgob_md3e::{ColorScheme, Icon, Theme, TypeRole, TypeStyle, lerp_color};
use nikgob_view::{Command, LikeTarget, Repeat, Route, Status, TrackId, ViewState};

use crate::gesture::{self, Sprung};
use crate::{MobileEnv, text};

/// The mini player (Metrolist's pill).
pub const MINI_H: f32 = 64.0;
/// Its side margins and the space under it.
pub const MINI_MARGIN: f32 = 12.0;
pub const MINI_GAP: f32 = 7.0;
const MINI_RADIUS: f32 = MINI_H / 2.0;
/// Its trailing circles (♥, next) and the touch each one has.
const MINI_BUTTON: f32 = 40.0;
const MINI_TOUCH: f32 = 48.0;
/// A sideways drag this long changes the song.
const SKIP: f32 = 44.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    Up,
    Side,
    Queue,
}

/// Interactive vertical drag on the full player pulling up the Queue sheet.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum QueueDrag {
    Move(f32),
    End(f32, f32),
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    from: f32,
    origin: Pos2,
    axis: Option<Axis>,
    /// The drag began on the cover (a sideways one changes the song).
    on_cover: bool,
    /// Last total drag delta and timestamp, for smoothed fling velocity.
    last_delta: egui::Vec2,
    last_at: f64,
    vel: egui::Vec2,
}

impl Drag {
    fn start(from: f32, origin: Pos2, on_cover: bool, now: f64) -> Self {
        Self { from, origin, axis: None, on_cover, last_delta: egui::Vec2::ZERO, last_at: now, vel: egui::Vec2::ZERO }
    }

    fn track(&mut self, delta: egui::Vec2, now: f64) {
        let dt = (now - self.last_at) as f32;
        if dt > 1e-4 && delta != self.last_delta {
            let inst = (delta - self.last_delta) / dt;
            self.vel = if dt > 0.08 { inst } else { self.vel * 0.45 + inst * 0.55 };
            self.last_delta = delta;
            self.last_at = now;
        } else if dt > 0.10 {
            self.vel = egui::Vec2::ZERO;
        }
    }

    fn release_vel(&self, pointer_vel: egui::Vec2, now: f64) -> egui::Vec2 {
        if now - self.last_at <= 0.12 && self.vel.length() > pointer_vel.length() {
            self.vel
        } else {
            pointer_vel
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoverFx {
    SeekBack,
    SeekFwd,
    Like(bool),
}

/// What the player asked for this frame.
#[derive(Default)]
pub struct PlayerOut {
    pub queue: bool,
    pub queue_drag: Option<QueueDrag>,
    pub sleep: bool,
    pub lyrics_menu: bool,
    pub output: bool,
    pub menu: bool,
    pub nav: Option<Route>,
}

pub struct Player {
    expand: Sprung,
    drag: Option<Drag>,
    /// The lyrics in place of the large cover.
    pub lyrics: bool,
    /// Fullscreen lyrics mode: transport and bottom bar collapse away.
    pub lyrics_fullscreen: bool,
    /// The cover moving out after a swipe (-1 left, +1 right), until the
    /// next song comes in from the other side.
    swiped: f32,
    swiped_at: f64,
    track: Option<TrackId>,
    /// Last clean tap on the full cover art, for double-tap seek/like.
    last_cover_tap: Option<(f64, Pos2)>,
    /// Active visual feedback overlay from a cover double-tap.
    cover_fx: Option<(CoverFx, f64)>,
    /// A play or pause pressed here (what it asked, when), shown until the
    /// player catches up.
    pending_play: Option<(bool, f64)>,
}

impl Default for Player {
    fn default() -> Self {
        Self {
            expand: Sprung::at(0.0),
            drag: None,
            lyrics: false,
            lyrics_fullscreen: false,
            swiped: 0.0,
            swiped_at: 0.0,
            track: None,
            last_cover_tap: None,
            cover_fx: None,
            pending_play: None,
        }
    }
}

/// The spring the player opens on.
fn spring(state: &ViewState) -> nikgob_motion::Spring {
    phone::player_spring(state.prefs.np_motion)
}

/// The seek handle. The slider allocates 44 and draws the bar that tall;
/// a press only narrows it (4 → 2), so this is as low as it reaches, at
/// either end of the track.
const SEEK_HANDLE: f32 = 44.0;
/// Air under that bar before the times, and under the times before the transport.
const SEEK_AIR: f32 = 4.0;
const SEEK_GAP: f32 = 16.0;

/// The times' line (LabelMedium), under the handle.
fn seek_time() -> f32 {
    TypeRole::LabelMedium.style().line_height
}

/// The seek block: the handle, the air, the times.
fn seek_block_h() -> f32 {
    SEEK_HANDLE + SEEK_AIR + seek_time()
}

/// The full player's column, top to bottom, from one stack: the title sits
/// on the seek block, the transport under it, the cover in what is left.
struct Column {
    col: Rect,
    header: Rect,
    stage: Rect,
    meta: Rect,
    progress: Rect,
    transport: Rect,
    bottom: Rect,
}

const META_H: f32 = 2.0 * 48.0;

fn player_column(screen: Rect, inset_top: f32, inset_bottom: f32) -> Column {
    let pad = 24.0;
    let col = Rect::from_min_max(
        pos2(screen.left() + pad, screen.top() + inset_top + 6.0),
        pos2(screen.right() - pad, screen.bottom() - inset_bottom - 16.0),
    );
    let header = Rect::from_min_size(col.min, vec2(col.width(), 48.0));
    // Measure how much extra height a tall (20:9) screen has beyond a full-width
    // square cover and distribute a modest portion across the lower gaps so there
    // is never an awkward empty void under the cover.
    let base_non_stage = header.height() + 12.0 + 18.0 + META_H + 12.0 + seek_block_h() + SEEK_GAP + TRANSPORT_H + 22.0 + 40.0;
    let extra = (col.height() - base_non_stage - col.width()).max(0.0);
    let transport_gap = 22.0 + (extra * 0.14).min(12.0);
    let seek_gap = SEEK_GAP + (extra * 0.10).min(10.0);
    let meta_gap = 12.0 + (extra * 0.08).min(8.0);
    let bottom = Rect::from_min_max(pos2(col.left(), col.bottom() - 40.0), col.max);
    let transport = Rect::from_min_max(
        pos2(col.left(), bottom.top() - transport_gap - TRANSPORT_H),
        pos2(col.right(), bottom.top() - transport_gap),
    );
    let progress = Rect::from_min_max(
        pos2(col.left(), transport.top() - seek_gap - seek_block_h()),
        pos2(col.right(), transport.top() - seek_gap),
    );
    let meta = Rect::from_min_max(
        pos2(col.left(), progress.top() - meta_gap - META_H),
        pos2(col.right(), progress.top() - meta_gap),
    );
    let stage = Rect::from_min_max(pos2(col.left(), header.bottom() + 12.0), pos2(col.right(), meta.top() - 18.0));
    Column { col, header, stage, meta, progress, transport, bottom }
}

/// Full-player layout geometry computed for an arbitrary sheet rect (either the
/// resting screen for drag hit-testing, or the vertically translated sheet).
struct FullLayout {
    header: Rect,
    meta: Rect,
    progress: Rect,
    transport: Rect,
    bottom: Rect,
    big: Rect,
    stride: f32,
    lyr_cover: Rect,
    lyr_text_area: Rect,
    lyrics_area: Rect,
    seek_exclude: Rect,
}

fn full_layout(area: Rect, inset_top: f32, inset_bottom: f32, lyr: f32, fs: f32) -> FullLayout {
    let Column { col, header, stage, meta, progress: base_progress, transport: base_transport, bottom: base_bottom } =
        player_column(area, inset_top, inset_bottom);
    let base_t_gap = base_bottom.top() - base_transport.bottom();
    let base_s_gap = base_transport.top() - base_progress.bottom();
    let transport_full_h = TRANSPORT_H + (56.0 - TRANSPORT_H) * lyr;
    let transport_gap = base_t_gap + (14.0 - base_t_gap) * lyr;
    let seek_gap_open = base_s_gap + (12.0 - base_s_gap) * lyr;
    let transport_rest = Rect::from_min_max(
        pos2(col.left(), base_bottom.top() - transport_gap - transport_full_h),
        pos2(col.right(), base_bottom.top() - transport_gap),
    );
    let progress_bot_open = transport_rest.top() - seek_gap_open;
    let progress_bot_fs = col.bottom() - 8.0;
    let progress_bot = progress_bot_open + (progress_bot_fs - progress_bot_open) * fs;
    let progress = Rect::from_min_max(
        pos2(col.left(), progress_bot - seek_block_h()),
        pos2(col.right(), progress_bot),
    );
    // Keep transport and bottom bar at their full resting heights; in fullscreen
    // lyrics mode slide them smoothly down together below the seek bar.
    let slide = fs * (col.bottom() - base_bottom.top() + transport_gap + transport_full_h + 24.0);
    let transport = transport_rest.translate(vec2(0.0, slide));
    let bottom = base_bottom.translate(vec2(0.0, slide));
    let side = stage.width().min(stage.height()).max(48.0);
    let stride = side + 28.0;
    let big = Rect::from_center_size(stage.center(), vec2(side, side));
    let lyr_meta_h = META_H;
    let lyr_meta = Rect::from_min_max(
        pos2(col.left(), progress.top() - 18.0 - lyr_meta_h),
        pos2(col.right(), progress.top() - 18.0),
    );
    let lyr_cover = Rect::from_min_size(pos2(lyr_meta.left(), lyr_meta.center().y - 24.0), vec2(48.0, 48.0));
    let lyr_text_area = Rect::from_min_max(pos2(lyr_cover.right() + 12.0, lyr_meta.top()), lyr_meta.max);
    let lyrics_area = Rect::from_min_max(
        pos2(area.left() + 14.0, area.top() + inset_top + 8.0),
        pos2(area.right() - 14.0, (lyr_meta.top() - 12.0).max(area.top() + inset_top + 60.0)),
    );
    let seek_exclude = Rect::from_min_size(progress.min, vec2(progress.width(), SEEK_HANDLE)).expand2(vec2(10.0, 8.0));
    FullLayout { header, meta, progress, transport, bottom, big, stride, lyr_cover, lyr_text_area, lyrics_area, seek_exclude }
}


impl Player {
    pub fn expand(&self, now: f64) -> f32 {
        self.expand.value(now)
    }

    pub fn is_open(&self) -> bool {
        self.expand.target() > 0.5
    }

    /// True while a touch drag originating on the full-screen player is active.
    pub fn full_drag_active(&self) -> bool {
        self.drag.is_some_and(|d| d.from > 0.5)
    }

    /// True while a touch drag originating on the mini player is active: the
    /// frame keeps tracking it even once it has pulled the sheet all the way
    /// open, so releasing at the top edge settles open instead of the drag
    /// being dropped and the player snapping back closed.
    pub fn mini_drag_active(&self) -> bool {
        self.drag.is_some_and(|d| d.from <= 0.5)
    }

    /// Asks for frames while the spring moves.
    pub fn animating(&self, now: f64) -> bool {
        !self.expand.settled(now) || self.drag.is_some()
    }

    pub fn open(&mut self, now: f64, state: &ViewState) {
        self.expand.go(1.0, spring(state), now);
    }

    pub fn close(&mut self, now: f64, state: &ViewState) {
        self.drag = None;
        self.lyrics_fullscreen = false;
        self.expand.go(0.0, spring(state), now);
    }

    /// Cancels any active touch drag (for example when Android intercepts a
    /// swipe-up gesture for Home/Recents or sends the activity to background),
    /// settling the sheet cleanly back to its resting end.
    pub fn cancel_drag(&mut self, now: f64, state: &ViewState) {
        if let Some(d) = self.drag.take() {
            // A drag that began on the full player settles back open; one
            // from the capsule settles by where the finger actually got it,
            // so a drag pulled all the way to the top edge stays open.
            let open = if d.from > 0.5 { true } else { gesture::settles_open(self.expand.value(now).clamp(0.0, 1.0), 0.0, 1.0) };
            self.expand.go(if open { 1.0 } else { 0.0 }, spring(state), now);
        }
    }

    /// Guarantees that whenever no touch is currently held down, the player
    /// sheet never remains stranded at an intermediate expansion value.
    pub fn settle_if_idle(&mut self, ctx: &egui::Context, now: f64, state: &ViewState) {
        if ctx.input(|i| i.pointer.any_down()) {
            return;
        }
        if self.drag.is_some() {
            self.cancel_drag(now, state);
        } else if self.expand.target() > 0.001 && self.expand.target() < 0.999 {
            let dst = if self.expand.value(now) > 0.5 { 1.0 } else { 0.0 };
            self.expand.go(dst, spring(state), now);
        }
    }

    /// A finger let go at `k` (having started at `from`) moving at `v`
    /// (dp/s, toward open positive) over a way `span` long.
    fn let_go(&mut self, from: f32, k: f32, v: f32, span: f32, now: f64, state: &ViewState) {
        let open = gesture::settles_open_from(from, k, v);
        self.expand.release(k, v / span.max(1.0), if open { 1.0 } else { 0.0 }, spring(state), now);
    }

    /// The capsule over the navigation bar, at `rect`; `span`: how far it
    /// travels to the top of the screen; `gesture_floor`: y-coordinate below
    /// which drags belong to the OS home/recents gesture and are ignored.
    /// The status to draw at `now`: a play or pause pressed here shows as
    /// done until the player says so or the press goes stale.
    fn shown_status(&mut self, now: f64, status: Status) -> Status {
        let truth = matches!(status, Status::Playing | Status::Buffering);
        let shown = nikgob_md3e::screens::settle_pending_play(&mut self.pending_play, truth, now);
        match self.pending_play {
            Some(_) if shown => Status::Playing,
            Some(_) => Status::Paused,
            None => status,
        }
    }

    /// Plays or pauses: the button turns at once and the player is told.
    fn press_play(&mut self, now: f64, state: &ViewState, out: &mut Vec<Command>) {
        if state.target.is_some() {
            let shown = self.shown_status(now, state.player.status);
            let playing = matches!(shown, Status::Playing | Status::Buffering);
            self.pending_play = Some((!playing, now));
        }
        out.push(Command::TogglePlay);
    }

    pub fn mini(&mut self, ui: &mut Ui, rect: Rect, span: f32, gesture_floor: f32, state: &ViewState, out: &mut Vec<Command>) {
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let Some(t) = state.player.current.as_ref() else { return };
        let k = self.expand.value(now).clamp(0.0, 1.0);
        let fade_t = (1.0 - (k / 0.38).clamp(0.0, 1.0)).clamp(0.0, 1.0);
        let fade = fade_t * fade_t * (3.0 - 2.0 * fade_t);
        if fade <= 0.005 && !self.mini_drag_active() {
            return;
        }
        let id = Id::new("phone-mini");
        let body = ui.interact(rect, id, Sense::click_and_drag());
        // The drag: up opens, sideways changes the song. Ignore touches that
        // began inside the OS bottom gesture bar so slow Home/Recents swipes
        // never partially yank the player sheet open.
        let mut side = None;
        let mini_owns_drag = self.drag.is_some_and(|d| d.from <= 0.5);
        if body.drag_started() && self.drag.is_none() && k < 0.5 {
            let origin = ctx.input(|i| i.pointer.press_origin()).unwrap_or(rect.center());
            if origin.y < gesture_floor {
                self.drag = Some(Drag::start(k, origin, false, now));
            }
        }
        if let Some(mut d) = self.drag.filter(|d| d.from <= 0.5 && body.dragged())
            && let Some(delta) = body.total_drag_delta()
        {
            d.track(delta, now);
            if d.axis.is_none() && delta.length() > 7.0 {
                d.axis = Some(if delta.y.abs() > delta.x.abs() { Axis::Up } else { Axis::Side });
            }
            match d.axis {
                Some(Axis::Up) => self.expand.hold((d.from - delta.y / span.max(1.0)).clamp(0.0, 1.0), now),
                Some(Axis::Side) => {
                    nikgob_md3e::set_drag_axis(&ctx, nikgob_md3e::DragAxis::Horizontal);
                    side = Some(delta.x);
                }
                Some(Axis::Queue) | None => {}
            }
            self.drag = Some(d);
        }
        if self.drag.is_some_and(|d| d.from <= 0.5) || body.is_pointer_button_down_on() {
            nikgob_md3e::set_control_drag(&ctx);
        }
        let mut mini_drag_ended = false;
        if body.drag_stopped()
            && mini_owns_drag
            && let Some(d) = self.drag.take()
        {
            mini_drag_ended = d.axis.is_some();
            let vel = d.release_vel(ctx.input(|i| i.pointer.velocity()), now);
            match d.axis {
                Some(Axis::Up) => self.let_go(d.from, self.expand.value(now), -vel.y, span, now, state),
                Some(Axis::Side) => {
                    let dx = ctx.input(|i| i.pointer.total_drag_delta()).map_or(d.last_delta.x, |p| p.x);
                    if dx < -SKIP || vel.x < -gesture::FLING {
                        out.push(Command::Next);
                    } else if dx > SKIP || vel.x > gesture::FLING {
                        out.push(Command::Previous);
                    }
                }
                Some(Axis::Queue) | None => {}
            }
        } else if mini_owns_drag && !body.dragged() && !ctx.input(|i| i.pointer.any_down()) {
            // Touch was cancelled by the OS (e.g. Android intercepted a slow
            // swipe-up into Recents): settle back smoothly instead of freezing.
            // Never cancel drags that started from the full-screen player (`d.from > 0.5`),
            // because `mini()` runs before `full()` on the release frame.
            self.cancel_drag(now, state);
        }
        let tapped = body.clicked() && !mini_drag_ended && self.drag.is_none();
        if fade <= 0.01 {
            return;
        }
        let dx = gesture::follow(&ctx, id.with("x"), side.map(|x| gesture::rubber(x.abs(), SKIP) * x.signum()), theme.motion.fast_spatial);
        let mut ui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("phone-mini-ui"));
        ui.multiply_opacity(fade);
        let radii = Radii::all(MINI_RADIUS);
        paint::shadow(ui.painter(), rect, radii, nikgob_md3e::Elevation::Level2);
        // The fill: the playing cover's tone at the left fading into the
        // surface container at the right, with a 1 dp outline around it.
        let points = paint::rounded_rect_points(rect, radii);
        ui.painter().add(egui::Shape::mesh(gradient(&points, rect, mini_fill(&s))));
        paint::container(ui.painter(), rect, radii, egui::Color32::TRANSPARENT, Stroke::new(1.0, s.outline.gamma_multiply(0.25)));
        let content = rect.shrink2(vec2(8.0, 8.0));
        let [like, next] = mini_buttons(content);
        let p = &state.player;
        let status = self.shown_status(now, p.status);
        let rest_ring = Rect::from_min_size(pos2(content.left(), content.center().y - 24.0), vec2(48.0, 48.0));
        // Smoothly fade and gently scale the circular cover as it nears the
        // rounded pill edges so it never suffers harsh vertical slicing.
        let cover_alpha = (1.0 - (dx.abs() / (SKIP * 1.15))).clamp(0.0, 1.0);
        let cover_scale = 0.78 + 0.22 * cover_alpha;
        let cover_dx = if dx < 0.0 { dx * 0.28 } else { dx * 0.70 };
        let ring = Rect::from_center_size(rest_ring.center() + vec2(cover_dx, 0.0), rest_ring.size() * cover_scale);
        let cover_tapped = if cover_alpha > 0.01 {
            let mut cui = ui.new_child(UiBuilder::new().max_rect(rect).id_salt("phone-mini-cover-ui"));
            cui.set_clip_rect(rect.shrink2(vec2(2.0, 2.0)).intersect(ui.clip_rect()));
            cui.multiply_opacity(cover_alpha);
            mini_cover(&mut cui, ring, t.cover.as_ref().map(|c| c.uri()).as_deref(), p.fraction_now(), status)
        } else {
            false
        };
        // Pill-safe text strip with fixed horizontal soft-fade bounds so title
        // and artist glide cleanly during swipes without rectangular cuts.
        let strip = Rect::from_min_max(pos2(rect.left() + 12.0, content.top()), pos2(like.left() - 8.0, content.bottom()));
        let mut inner = ui.new_child(UiBuilder::new().max_rect(strip).id_salt("phone-mini-strip"));
        inner.set_clip_rect(strip.intersect(ui.clip_rect()));
        let swipe_fade = (1.0 - (dx.abs() / (SKIP * 2.4)).min(0.32)).clamp(0.68, 1.0);
        inner.multiply_opacity(swipe_fade);
        let rest_tx = rest_ring.right() + 16.0;
        let tw = (strip.right() - rest_tx).max(16.0);
        let tx = rest_tx + dx;
        let swiping = dx.abs() > 0.5;
        let text_clip_x = if swiping { (strip.left(), strip.right()) } else { (rest_tx, strip.right()) };
        let title = TypeRole::TitleSmall.emphasized();
        let sub = TypeRole::BodySmall.style();
        let ty = strip.center().y - (title.line_height + sub.line_height) * 0.5;
        nikgob_md3e::components::marquee::paint_clipped_moving(
            &inner,
            pos2(tx, ty),
            id.with("title"),
            t.title.clone(),
            title,
            s.on_surface,
            tw,
            Some(text_clip_x),
            status == Status::Playing && !swiping,
        );
        let muted = s.on_surface_variant;
        let mut sx = tx;
        let mut sub_rem = tw;
        if let Some(target) = &state.target {
            // Playing on another device: its icon and name first.
            let icon_alpha = if swiping {
                let al = ((sx - strip.left()) / 16.0).clamp(0.0, 1.0);
                let ar = ((strip.right() - (sx + 12.0)) / 16.0).clamp(0.0, 1.0);
                al.min(ar)
            } else {
                1.0
            };
            if icon_alpha > 0.01 {
                phone::device_icon(target.kind)
                    .widget(true, s.primary.gamma_multiply(icon_alpha), 12.0)
                    .paint_at(&inner, Rect::from_min_size(pos2(sx, ty + title.line_height + 2.0), vec2(12.0, 12.0)));
            }
            sx += 16.0;
            sub_rem = (sub_rem - 16.0).max(8.0);
            let pg = text::line(&inner, format!("{} • ", target.name), sub, s.primary, sub_rem);
            let pw = pg.size().x;
            let ppos = pos2(sx, ty + title.line_height);
            let pclip = Rect::from_min_max(pos2(strip.left(), ppos.y - 2.0), pos2(strip.right(), ppos.y + sub.line_height + 4.0)).intersect(inner.clip_rect());
            let left_over = (strip.left() - ppos.x).max(0.0);
            let right_over = (ppos.x + pw - strip.right()).max(0.0);
            if left_over > 0.5 || right_over > 0.5 {
                let lf = if left_over > 0.5 { 18.0_f32.min(left_over * 2.5) } else { 0.0 };
                let rf = if right_over > 0.5 { 18.0_f32.min(right_over * 2.5) } else { 0.0 };
                let faded = nikgob_md3e::components::marquee::fade_galley_x(&pg, ppos, s.primary, strip.left(), strip.right(), lf, rf);
                inner.painter().with_clip_rect(pclip).galley(ppos, faded, s.primary);
            } else {
                inner.painter().with_clip_rect(pclip).galley(ppos, pg, s.primary);
            }
            sx += pw;
            sub_rem = (sub_rem - pw).max(8.0);
        }
        let artist_g = text::line(&inner, t.artist.clone(), sub, muted, sub_rem);
        let artist_pos = pos2(sx, ty + title.line_height);
        let artist_clip = Rect::from_min_max(pos2(strip.left(), artist_pos.y - 2.0), pos2(strip.right(), artist_pos.y + sub.line_height + 4.0)).intersect(inner.clip_rect());
        let left_over = (strip.left() - artist_pos.x).max(0.0);
        let right_over = (artist_pos.x + artist_g.size().x - strip.right()).max(0.0);
        if left_over > 0.5 || right_over > 0.5 {
            let lf = if left_over > 0.5 { 18.0_f32.min(left_over * 2.5) } else { 0.0 };
            let rf = if right_over > 0.5 { 18.0_f32.min(right_over * 2.5) } else { 0.0 };
            let faded = nikgob_md3e::components::marquee::fade_galley_x(&artist_g, artist_pos, muted, strip.left(), strip.right(), lf, rf);
            inner.painter().with_clip_rect(artist_clip).galley(artist_pos, faded, muted);
        } else {
            inner.painter().with_clip_rect(artist_clip).galley(artist_pos, artist_g, muted);
        }
        // ♥ and next in thin outlined circles at the end.
        if outlined_icon(&mut ui, like, Id::new("phone-mini-like"), Icon::Favorite, t.liked) && !mini_drag_ended {
            out.push(Command::Like(LikeTarget::Track(t.id), !t.liked));
        }
        if outlined_icon(&mut ui, next, Id::new("phone-mini-next"), Icon::SkipNext, false) && !mini_drag_ended {
            out.push(Command::Next);
        }
        // The ring plays or pauses; a tap anywhere else opens the player.
        if cover_tapped && !mini_drag_ended && dx.abs() < 2.0 {
            self.press_play(now, state, out);
        } else if tapped {
            self.open(now, state);
        }
        if status == Status::Playing {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
    }

    /// The full player over `screen` as far as it is open, grown from the
    /// capsule at `from`. When `overlay_open` is true (a sheet/dialog sits over
    /// the player), pointer gestures on the player are ignored.
    #[allow(clippy::too_many_arguments)]
    pub fn full(
        &mut self,
        ui: &mut Ui,
        screen: Rect,
        from: Rect,
        env: &MobileEnv,
        overlay_open: bool,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> PlayerOut {
        let mut o = PlayerOut::default();
        let ctx = ui.ctx().clone();
        let now = anim::now(&ctx);
        let k_start = self.expand.value(now);
        let full_drag_active = self.drag.is_some_and(|d| d.from > 0.5);
        if (k_start <= 0.001 || (!self.is_open() && k_start <= 0.015)) && !full_drag_active {
            return o;
        }
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let id = Id::new("phone-np");

        // Compute resting layout geometry BEFORE the sheet crossfade early
        // return so hit-testing uses resting screen coordinates and swipe-down
        // tracking never drops out when dragged below the crossfade window.
        let ins = env.insets;
        if !self.lyrics {
            self.lyrics_fullscreen = false;
        }
        let lyr = anim::fraction(&ctx, id.with("lyrics"), if self.lyrics { 1.0 } else { 0.0 }, theme.motion.default_spatial);
        let fs = anim::fraction(
            &ctx,
            id.with("lyrics-fs"),
            if self.lyrics && self.lyrics_fullscreen { 1.0 } else { 0.0 },
            theme.motion.default_spatial,
        );
        let controls_vis = (1.0 - fs).clamp(0.0, 1.0);
        let rest = full_layout(screen, ins.top, ins.bottom, lyr, fs);
        // Travel distance for sliding the full player sheet down to the mini
        // player so dragging tracks the finger 1:1.
        let span = (from.top() - screen.top()).max(screen.height() * 0.65);
        let gesture_floor = screen.bottom() - ins.bottom.max(16.0);

        // Unified pointer drag & double-tap handler for the full player.
        // Tracks directly from press origin so dragging down collapses smoothly
        // and dragging up interactively raises the Queue sheet.
        let mut side_dx = None;
        let (pressed, down, press_origin, pos, latest, ptr_vel) = ctx.input(|i| {
            (
                i.pointer.primary_pressed(),
                i.pointer.primary_down(),
                i.pointer.press_origin(),
                i.pointer.interact_pos(),
                i.pointer.latest_pos(),
                i.pointer.velocity(),
            )
        });
        if !overlay_open && pressed && self.drag.is_none() && k_start > 0.45
            && let Some(origin) = press_origin
            && screen.contains(origin)
            && origin.y < gesture_floor
            && !rest.seek_exclude.contains(origin)
            && !(lyr > 0.5 && rest.lyrics_area.contains(origin))
        {
            let on_cover = rest.big.contains(origin) && lyr < 0.5;
            self.drag = Some(Drag::start(k_start.clamp(0.0, 1.0), origin, on_cover, now));
        }
        let mut ended_full_drag = false;
        if let Some(mut d) = self.drag.filter(|d| d.from > 0.5) {
            if overlay_open && d.axis != Some(Axis::Queue) {
                self.cancel_drag(now, state);
            } else {
                // Process delta even on the release frame so fast single-frame
                // flicks (and Android touch-ups where PointerGone clears
                // interact_pos while latest_pos still holds the lift point)
                // always resolve their axis and collapse or open cleanly.
                let delta = pos.or(latest).map_or(d.last_delta, |p| p - d.origin);
                d.track(delta, now);
                if d.axis.is_none() && delta.length() > 7.0 {
                    if delta.y > 0.0 && delta.y.abs() >= delta.x.abs() * 0.85 {
                        d.axis = Some(Axis::Up);
                    } else if delta.y < 0.0 && delta.y.abs() >= delta.x.abs() * 0.85 {
                        d.axis = Some(Axis::Queue);
                    } else if d.on_cover && delta.x.abs() > delta.y.abs() * 1.15 {
                        d.axis = Some(Axis::Side);
                    }
                }
                match d.axis {
                    Some(Axis::Up) => {
                        nikgob_md3e::set_drag_axis(&ctx, nikgob_md3e::DragAxis::Vertical);
                        self.expand.hold((d.from - delta.y / span).clamp(0.0, 1.0), now);
                        ctx.request_repaint();
                    }
                    Some(Axis::Queue) => {
                        nikgob_md3e::set_drag_axis(&ctx, nikgob_md3e::DragAxis::Vertical);
                        nikgob_md3e::set_control_drag(&ctx);
                        o.queue_drag = Some(QueueDrag::Move(delta.y));
                        ctx.request_repaint();
                    }
                    Some(Axis::Side) if d.on_cover => {
                        nikgob_md3e::set_drag_axis(&ctx, nikgob_md3e::DragAxis::Horizontal);
                        side_dx = Some(delta.x);
                        ctx.request_repaint();
                    }
                    _ => {}
                }
                if down {
                    self.drag = Some(d);
                } else {
                    self.drag = None;
                    ended_full_drag = d.axis.is_some();
                    let vel = d.release_vel(ptr_vel, now);
                    match d.axis {
                        Some(Axis::Up) => {
                            self.let_go(d.from, self.expand.value(now), -vel.y, span, now, state);
                        }
                        Some(Axis::Queue) => {
                            o.queue_drag = Some(QueueDrag::End(delta.y, vel.y));
                        }
                        Some(Axis::Side) if d.on_cover => {
                            let dx = delta.x;
                            // The cover slides out only when a track really
                            // changes: «next» needs a next (or repeat all),
                            // «previous» a previous one within the restart
                            // threshold (the runtime restarts past 3 s).
                            let has_next = !state.queue.next.is_empty() || state.player.repeat == Repeat::All;
                            let has_prev = state.player.position <= Duration::from_secs(3)
                                && (!state.queue.prev.is_empty() || state.player.repeat == Repeat::All);
                            if dx < -SKIP || vel.x < -gesture::FLING {
                                out.push(Command::Next);
                                if has_next {
                                    self.swiped = -1.0;
                                    self.swiped_at = now;
                                }
                            } else if dx > SKIP || vel.x > gesture::FLING {
                                out.push(Command::Previous);
                                if has_prev {
                                    self.swiped = 1.0;
                                    self.swiped_at = now;
                                }
                            }
                        }
                        None if d.on_cover && !self.lyrics && k_start > 0.95 && d.last_delta.length() <= 10.0 => {
                            if let Some((prev_t, prev_p)) = self.last_cover_tap
                                && now - prev_t <= 0.32
                                && (d.origin - prev_p).length() <= 44.0
                            {
                                self.last_cover_tap = None;
                                if state.prefs.mobile_cover_gestures {
                                    let rx = (d.origin.x - rest.big.left()) / rest.big.width().max(1.0);
                                    if rx < 0.30 {
                                        out.push(Command::SeekBy(-10_000));
                                        self.cover_fx = Some((CoverFx::SeekBack, now));
                                    } else if rx > 0.70 {
                                        out.push(Command::SeekBy(10_000));
                                        self.cover_fx = Some((CoverFx::SeekFwd, now));
                                    } else if let Some(cur) = state.player.current.as_ref() {
                                        let liked = !cur.liked;
                                        out.push(Command::Like(LikeTarget::Track(cur.id), liked));
                                        self.cover_fx = Some((CoverFx::Like(liked), now));
                                    }
                                    ctx.request_repaint();
                                } else {
                                    let allow_shape = state.prefs.dbl_click_shape == 2
                                        || (state.prefs.dbl_click_shape == 1
                                            && state.prefs.cover_shape == nikgob_view::CoverShape::Random);
                                    if allow_shape {
                                        phone::change_cover_shape(&ctx, &state.prefs, out);
                                        ctx.request_repaint();
                                    }
                                }
                            } else {
                                self.last_cover_tap = Some((now, d.origin));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        let dragging_axis = self.drag.is_some_and(|d| d.axis.is_some()) || ended_full_drag;

        let k = self.expand.value(now);
        let kc = k.clamp(0.0, 1.0);
        // Full-screen cover-tinted veil fades smoothly across the entire screen
        // (zero hard horizontal curtain edge), while the player's content floats
        // gently downward and dissolves into the mini-player underneath.
        let backdrop_alpha = kc.powf(0.72).clamp(0.0, 1.0);
        let content_t = ((kc - 0.08) / 0.36).clamp(0.0, 1.0);
        let content_alpha = content_t * content_t * (3.0 - 2.0 * content_t);
        if backdrop_alpha <= 0.005 {
            return o;
        }
        let Some(t) = state.player.current.as_ref() else {
            self.close(now, state);
            return o;
        };
        let slide_y = (1.0 - kc) * (from.top() - screen.top()).max(screen.height() * 0.62);
        let sheet = screen.translate(vec2(0.0, slide_y));
        let clip = screen;
        let FullLayout {
            header,
            meta,
            progress,
            transport,
            bottom,
            big,
            stride,
            lyr_cover,
            lyr_text_area,
            lyrics_area,
            seek_exclude: _,
        } = full_layout(sheet, ins.top, ins.bottom, lyr, fs);
        let lerp = |a: Rect, b: Rect, t: f32| Rect::from_min_max(a.min + (b.min - a.min) * t, a.max + (b.max - a.max) * t);
        {
            let mut bui = ui.new_child(UiBuilder::new().max_rect(screen).id_salt("phone-np-backdrop"));
            bui.set_clip_rect(screen);
            bui.multiply_opacity(backdrop_alpha);
            bui.painter().rect_filled(screen, 0.0, s.surface);
            // The ambient painter schedules continuous frames during playback.
            if !theme.reduced_motion {
                phone::ambient(&bui, screen, state, env.bass);
            }
            if kc > 0.15 {
                bui.interact(screen, id.with("bg"), Sense::click());
            }
        }
        if content_alpha <= 0.005 {
            return o;
        }
        let mut ui = ui.new_child(UiBuilder::new().max_rect(sheet).id_salt("phone-np-ui"));
        ui.set_clip_rect(screen);
        ui.multiply_opacity(content_alpha);

        // Top header (⌄, context line, output picker): visible in cover mode,
        // fades completely away in lyrics mode so the lyrics canvas stays clean.
        let p = &state.player;
        let status = self.shown_status(now, p.status);
        let hdr_alpha = (1.0 - lyr * 1.8).clamp(0.0, 1.0);
        if hdr_alpha > 0.01 {
            let mut hui = ui.new_child(UiBuilder::new().max_rect(header).id_salt("phone-np-hdr-fade"));
            hui.multiply_opacity(hdr_alpha);
            let close = Rect::from_center_size(pos2(header.left() + 24.0, header.center().y), vec2(36.0, 36.0));
            if circle_button(&mut hui, close, id.with("close"), Icon::ExpandMore, false) && !dragging_axis {
                self.close(now, state);
            }
            let where_rect = Rect::from_center_size(pos2(header.right() - 24.0, header.center().y), vec2(36.0, 36.0));
            let where_icon = state.target.as_ref().map_or(Icon::SpeakerGroup, |t| phone::device_icon(t.kind));
            if circle_button(&mut hui, where_rect, id.with("where"), where_icon, state.target.is_some()) && !dragging_axis {
                o.output = true;
            }
            let line = p.cached_context().0;
            let lw = header.width() - 2.0 * 48.0;
            let g = text::line(&hui, line, TypeRole::LabelLarge.style(), s.on_surface_variant, lw);
            let gr = Rect::from_center_size(header.center(), g.size());
            let hit = Rect::from_center_size(header.center(), vec2((gr.width() + 16.0).clamp(48.0, lw.max(48.0)), 48.0));
            let link = hui.interact(hit, id.with("context"), Sense::click());
            hui.painter().galley(gr.min, g, s.on_surface_variant);
            if !dragging_axis && link.clicked()
                && let Some(r) = p.context_page.clone()
            {
                o.nav = Some(r);
                self.close(now, state);
            }
        }

        // The lyrics canvas (clean centered lyrics over tinted gradient).
        if lyr > 0.01 {
            let mut lui = ui.new_child(UiBuilder::new().max_rect(lyrics_area).id_salt("phone-np-lyrics"));
            lui.set_clip_rect(lyrics_area.intersect(clip));
            lui.multiply_opacity(lyr);
            // Only the two resting scales ever reach the font atlas; the
            // fullscreen transition itself comes from the animated layout
            // bounds and the fading controls, not from ~80 fractional sizes.
            let extra_scale = if self.lyrics_fullscreen { phone::PHONE_FULLSCREEN_SCALE } else { 1.0 };
            phone::lyrics_phone(&mut lui, state, env.bass, extra_scale, out);
        }

        // The cover: carousel swipe in cover mode, smoothly gliding down into
        // the 48 dp thumbnail on the left of the compact lyrics track row.
        if self.track != Some(t.id) {
            if self.track.is_some() && self.swiped != 0.0 {
                // Keep the incoming track's cover at the exact carousel position
                // it already slid to so there is zero visual jump on switch.
                let prev_x = anim::peek_f32(&ctx, id.with("cover-x")).unwrap_or(self.swiped * stride);
                let handoff = (prev_x - self.swiped * stride).clamp(-stride, stride);
                anim::snap_f32(&ctx, id.with("cover-x"), handoff);
            }
            self.track = Some(t.id);
            self.swiped = 0.0;
        }
        // No next song came (the end of the queue): the cover comes back.
        if self.swiped != 0.0 && now - self.swiped_at > 1.2 {
            self.swiped = 0.0;
        }
        // A held finger snaps the cover to the finger before it is read, so
        // the carousel has no one-frame lag.
        if let Some(x) = side_dx {
            anim::snap_f32(&ctx, id.with("cover-x"), x);
        }
        let cover_target = match side_dx {
            Some(x) => x,
            None if self.swiped != 0.0 => self.swiped * stride,
            None => 0.0,
        };
        let cover_x = anim::f32(&ctx, id.with("cover-x"), cover_target, theme.motion.default_spatial);
        let cover = lerp(big, lyr_cover, lyr).translate(vec2(cover_x * (1.0 - lyr), 0.0));
        // Adjacent carousel cover sliding in seamlessly from left/right during swipe.
        if lyr < 0.25 && cover_x.abs() > 1.0 {
            let adj_alpha = (1.0 - lyr * 4.0).clamp(0.0, 1.0);
            let (adj_track, adj_offset) = if cover_x < 0.0 {
                (state.queue.next.first().map(|e| &e.track), stride)
            } else {
                (state.queue.prev.last().map(|e| &e.track), -stride)
            };
            if let Some(adj) = adj_track {
                let progress = (cover_x.abs() / stride).clamp(0.0, 1.0);
                let adj_scale = 0.94 + 0.06 * progress;
                let adj_center = big.translate(vec2(cover_x + adj_offset, 0.0)).center();
                let adj_rect = Rect::from_center_size(adj_center, big.size() * adj_scale);
                if adj_rect.intersects(clip) {
                    let adj_uri = adj.cover.as_ref().map(|c| c.uri());
                    let mut aui = ui.new_child(UiBuilder::new().max_rect(clip).id_salt("phone-np-adj-cover"));
                    aui.set_clip_rect(clip);
                    aui.multiply_opacity(adj_alpha);
                    phone::paint_cover(&aui, adj_rect, adj_uri.as_deref(), 28.0);
                }
            }
        }
        let spinning = self.paint_cover(&ui, cover, lyr, state, status, env.bass);
        if lyr > 0.5 {
            let cover_tap = ui.interact(cover.expand(4.0), id.with("lyr-cover-tap"), Sense::click());
            if !dragging_axis && cover_tap.clicked() {
                self.lyrics = false;
                self.lyrics_fullscreen = false;
            }
        }
        if lyr < 0.25 {
            self.paint_cover_fx(&ui, cover, now);
        }

        // Title and artist row:
        // - Cover mode: large title + artist with ♥ | Share pair on right.
        // - Lyrics mode (normal & fullscreen): compact track row below lyrics
        //   with paired [ ] (fullscreen) + ••• (lyrics menu) capsule on right.
        let playing = status == Status::Playing;
        let meta_rect = lerp(meta, lyr_text_area, lyr);
        let in_lyrics = lyr > 0.5;
        let right_w = if in_lyrics { LYR_PAIR_W } else { PAIR_W };
        let title_style = if in_lyrics { TypeRole::TitleMedium.emphasized() } else { np_title() };
        let sub_style = if in_lyrics { TypeRole::BodyMedium.style() } else { TypeRole::TitleMedium.style() };
        let tw = (meta_rect.width() - right_w - 10.0).max(24.0);
        let gap = if in_lyrics { 2.0 } else { 4.0 };
        let total_h = title_style.line_height + gap + sub_style.line_height;
        let ty = meta_rect.center().y - total_h * 0.5;
        let ay = ty + title_style.line_height + gap;
        let mid_y = ty + title_style.line_height + gap * 0.5;
        let tr = Rect::from_min_max(pos2(meta_rect.left(), (ty - 8.0).min(meta_rect.top())), pos2(meta_rect.left() + tw, mid_y));
        let ar = Rect::from_min_max(pos2(meta_rect.left(), mid_y), pos2(meta_rect.left() + tw, (ay + sub_style.line_height + 8.0).max(meta_rect.bottom())));
        nikgob_md3e::components::marquee::paint_moving(
            &ui,
            pos2(meta_rect.left(), ty),
            id.with(("title", in_lyrics)),
            t.title.clone(),
            title_style,
            s.on_surface,
            tw,
            playing,
        );
        let album_link = ui.interact(tr, id.with("album"), Sense::click());
        if !dragging_axis && album_link.clicked()
            && let Some(r) = t.release_id
        {
            o.nav = Some(Route::Release(r));
            self.close(now, state);
        }
        let quiet = s.on_surface.gamma_multiply(0.72);
        nikgob_md3e::components::marquee::paint_moving(
            &ui,
            pos2(meta_rect.left(), ay),
            id.with(("artist", in_lyrics)),
            t.artist.clone(),
            sub_style,
            quiet,
            tw,
            playing,
        );
        let artist_link = ui.interact(ar, id.with("artist"), Sense::click());
        if !dragging_axis && artist_link.clicked()
            && let Some(a) = t.artist_id()
        {
            o.nav = Some(Route::Artist(a));
            self.close(now, state);
        }
        if in_lyrics {
            let pair = Rect::from_min_size(
                pos2(meta_rect.right() - LYR_PAIR_W, meta_rect.center().y - LYR_PAIR_H * 0.5),
                vec2(LYR_PAIR_W, LYR_PAIR_H),
            );
            let items = [
                Toggle { icon: Icon::Fullscreen, on: self.lyrics_fullscreen, enabled: true },
                Toggle { icon: Icon::MoreHoriz, on: false, enabled: true },
            ];
            if let Some(idx) = toggles(&mut ui, pair, id.with("lyr-pair"), &items, ToggleRow::LyricsPair)
                && !dragging_axis
            {
                match idx {
                    0 => self.lyrics_fullscreen = !self.lyrics_fullscreen,
                    _ => o.lyrics_menu = true,
                }
            }
        } else {
            let pair = Rect::from_min_size(pos2(meta_rect.right() - PAIR_W, meta_rect.center().y - PAIR_H * 0.5), vec2(PAIR_W, PAIR_H));
            let pair_items = [Toggle { icon: Icon::Favorite, on: t.liked, enabled: true }, Toggle { icon: Icon::Share, on: false, enabled: true }];
            if let Some(idx) = toggles(&mut ui, pair, id.with("pair"), &pair_items, ToggleRow::Pair)
                && !dragging_axis
            {
                match idx {
                    0 => out.push(Command::Like(LikeTarget::Track(t.id), !t.liked)),
                    _ => out.push(Command::Share(nikgob_view::ShareTarget::Track(t.id))),
                }
            }
        }

        // The progress, its times and the sound quality.
        let f = p.fraction_now();
        let seek = Rect::from_min_size(progress.min, vec2(progress.width(), SEEK_HANDLE));
        let mut sui = ui.new_child(UiBuilder::new().max_rect(seek).id_salt("phone-np-seek"));
        let wave = playing && !theme.reduced_motion && state.prefs.progress_wave;
        let so = Slider::new("phone-np-seek", f).width(progress.width()).wavy(wave).show(&mut sui);
        let dur = p.duration.unwrap_or_default();
        if let Some(v) = so.committed
            && !dur.is_zero()
        {
            out.push(Command::Seek(dur.mul_f32(v.clamp(0.0, 1.0))));
        }
        let shown = so.dragging.map_or_else(|| p.position_now(), |v| dur.mul_f32(v.clamp(0.0, 1.0)));
        let times_y = progress.top() + SEEK_HANDLE + SEEK_AIR;
        let ts = TypeRole::LabelMedium.style();
        ui.painter().text(pos2(progress.left(), times_y), egui::Align2::LEFT_TOP, text::duration(shown), ts.font_id(), s.on_surface_variant);
        if p.duration.is_some() {
            ui.painter().text(pos2(progress.right(), times_y), egui::Align2::RIGHT_TOP, text::duration(dur), ts.font_id(), s.on_surface_variant);
        }
        if lyr < 0.5
            && let Some(q) = nikgob_view::player_quality_label(state)
        {
            let g = text::line(&ui, q, ts, s.on_surface_variant, progress.width() * 0.5);
            ui.painter().galley(pos2(progress.center().x - g.size().x * 0.5, times_y), g, s.on_surface_variant);
        }

        // Transport row + bottom 5-button connected bar + ⋮: keep full resting
        // heights and slide smoothly downward below the seek bar in fullscreen
        // lyrics mode without squashing.
        let controls_clip = Rect::from_min_max(pos2(sheet.left(), progress.bottom()), sheet.max).intersect(clip);
        if controls_vis > 0.04 && controls_clip.is_positive() {
            let mut cui = ui.new_child(UiBuilder::new().max_rect(sheet).id_salt("phone-np-controls"));
            cui.set_clip_rect(controls_clip);
            cui.multiply_opacity(controls_vis.powf(1.5));
            let allow_clicks = !dragging_axis && controls_vis >= 0.7;
            if let Some(act) = transport_row(&mut cui, transport, id.with("transport"), status)
                && allow_clicks
            {
                match act {
                    Transport::Previous => out.push(Command::Previous),
                    Transport::Play => self.press_play(now, state, out),
                    Transport::Next => out.push(Command::Next),
                }
            }

            // Bottom row: compact connected 5-button group
            // [Queue, Sleep Timer, Shuffle, Lyrics, Repeat] + circular ⋮ on right.
            let repeat_icon = if p.repeat == Repeat::One { Icon::RepeatOne } else { Icon::Repeat };
            let row_items = [
                Toggle { icon: Icon::QueueMusic, on: false, enabled: true },
                Toggle { icon: Icon::Bedtime, on: p.sleep.is_some(), enabled: true },
                Toggle { icon: Icon::Shuffle, on: p.shuffle, enabled: true },
                Toggle { icon: Icon::Lyrics, on: self.lyrics, enabled: true },
                Toggle { icon: repeat_icon, on: p.repeat != Repeat::Off, enabled: true },
            ];
            let row_h = 38.0;
            let more_d = 40.0;
            let row_w = (bottom.width() - more_d - 12.0).max(180.0);
            let row_y = bottom.center().y;
            let row = Rect::from_min_size(pos2(bottom.left(), row_y - row_h * 0.5), vec2(row_w, row_h));
            if allow_clicks {
                match toggles(&mut cui, row, id.with("row"), &row_items, ToggleRow::Row) {
                    Some(0) => o.queue = true,
                    Some(1) => o.sleep = true,
                    Some(2) => out.push(Command::ToggleShuffle),
                    Some(3) => {
                        self.lyrics = !self.lyrics;
                        if !self.lyrics {
                            self.lyrics_fullscreen = false;
                        }
                    }
                    Some(4) => out.push(Command::CycleRepeat),
                    _ => {}
                }
            } else {
                let _ = toggles(&mut cui, row, id.with("row"), &row_items, ToggleRow::Row);
            }
            let more = Rect::from_center_size(pos2(bottom.right() - more_d * 0.5, row_y), vec2(more_d, more_d));
            if bottom_circle_button(&mut cui, more, id.with("more"), Icon::MoreVert) && allow_clicks {
                o.menu = true;
            }
        }
        if playing {
            // Marquees schedule their own frames, including the stationary holds.
            let ambient = !theme.reduced_motion && state.prefs.ambient != nikgob_view::Ambient::Off;
            let ms = if ambient || spinning || wave { 33 } else { 250 };
            ctx.request_repaint_after(std::time::Duration::from_millis(ms));
        }
        o
    }

    /// Brief animated overlay for double-tap seek (-10s / +10s) or like pop on cover art.
    fn paint_cover_fx(&mut self, ui: &Ui, cover: Rect, now: f64) {
        let Some((fx, at)) = self.cover_fx else { return };
        let age = (now - at) as f32;
        const DUR: f32 = 0.55;
        if age >= DUR {
            self.cover_fx = None;
            return;
        }
        ui.ctx().request_repaint();
        let t = (age / DUR).clamp(0.0, 1.0);
        let alpha = if t < 0.2 { t / 0.2 } else { 1.0 - ((t - 0.2) / 0.8) };
        let scale = 0.85 + 0.25 * (1.0 - (1.0 - t).powi(3));
        let p = ui.painter();
        match fx {
            CoverFx::SeekBack | CoverFx::SeekFwd => {
                let back = fx == CoverFx::SeekBack;
                let cx = if back { cover.left() + cover.width() * 0.24 } else { cover.right() - cover.width() * 0.24 };
                let center = pos2(cx, cover.center().y);
                let r = 34.0 * scale;
                p.circle_filled(center, r, egui::Color32::from_black_alpha((150.0 * alpha) as u8));
                let fg = egui::Color32::WHITE.gamma_multiply(alpha);
                let label = if back { "−10" } else { "+10" };
                let icon = if back { Icon::SkipPrevious } else { Icon::SkipNext };
                icon.widget(true, fg, 22.0).paint_at(ui, Rect::from_center_size(pos2(center.x, center.y - 10.0), vec2(22.0, 22.0)));
                let st = TypeRole::LabelLarge.emphasized();
                p.text(pos2(center.x, center.y + 11.0), egui::Align2::CENTER_CENTER, label, st.font_id(), fg);
            }
            CoverFx::Like(liked) => {
                let center = cover.center();
                let r = 38.0 * scale;
                p.circle_filled(center, r, egui::Color32::from_black_alpha((145.0 * alpha) as u8));
                let color = if liked {
                    crate::detail::LIKE_RED.gamma_multiply(alpha)
                } else {
                    egui::Color32::WHITE.gamma_multiply(alpha)
                };
                let sz = 36.0 * scale;
                Icon::Favorite.widget(liked, color, sz).paint_at(ui, Rect::from_center_size(center, vec2(sz, sz)));
            }
        }
    }

    /// The playing cover in its outline; turning and swelling with the bass
    /// as the settings ask. Only the outline turns while the artwork stays
    /// upright, and a pause smoothly aligns the rounded square upright.
    /// Returns whether a visible outline is rotating.
    fn paint_cover(&self, ui: &Ui, rect: Rect, lyr: f32, state: &ViewState, status: Status, bass: f32) -> bool {
        let ctx = ui.ctx();
        let theme = Theme::get(ctx);
        let prefs = &state.prefs;
        let p = &state.player;
        let playing = status == Status::Playing;
        let current = p.current.as_ref();
        let uri = current.and_then(|t| t.cover.as_ref()).map(|c| c.uri());
        if lyr > 0.5 {
            phone::paint_cover(ui, rect, uri.as_deref(), 10.0);
            return false;
        }
        let shape = phone::cover_shape(ctx, prefs.cover_shape, &prefs.random_shapes, current);
        // Keep Buffering on the active shape so track switches never dip morph
        // toward square and abort an in-flight shape swap while spinning.
        let toward = playing || status == Status::Buffering || !prefs.cover_pause_morph;
        let morph = anim::fraction(ctx, Id::new("phone-np-morph"), if toward { 1.0 } else { 0.0 }, theme.motion.default_spatial);
        let swap = phone::cover_shape_swap(ctx, shape, toward && morph >= 0.85, theme.reduced_motion);
        // Livelier spin on phone (~1.8x faster than the slow desktop default).
        let period = if prefs.cover_spin && !theme.reduced_motion { (prefs.cover_spin_s * 0.55).max(1.0) } else { 0.0 };
        let spin = phone::cover_turn(ui, Id::new("phone-np-spin"), playing, bass, period, prefs.cover_ccw);
        let angle = phone::cover_angle(ui, Id::new("phone-np-lobes"), shape, spin, morph, toward);
        let swell = if prefs.cover_pulse && playing && !theme.reduced_motion { 1.0 + prefs.cover_pulse_strength * 0.25 * bass } else { 1.0 };
        let shaped = Rect::from_center_size(rect.center(), rect.size() * swell);
        if shape.is_none() {
            phone::paint_cover(ui, shaped, uri.as_deref(), 28.0);
            return false;
        }
        let outline = match swap {
            Some((from, to, t)) => phone::Outline::swap(from, to, t, shaped, angle),
            None => phone::Outline::new(shape, morph, shaped, angle),
        };
        outline.paint(ui, uri.as_deref());
        playing && period > 0.0
    }
}

/// The mini player's trailing buttons at the end of `content` (the pill 8
/// dp in): ♥ and next, 40 dp circles whose 48 dp touches meet, the last
/// one ending 8 dp before the pill's end.
fn mini_buttons(content: Rect) -> [Rect; 2] {
    let next = Rect::from_min_size(pos2(content.right() - MINI_BUTTON, content.center().y - MINI_BUTTON * 0.5), vec2(MINI_BUTTON, MINI_BUTTON));
    let like = next.translate(vec2(-MINI_TOUCH, 0.0));
    [like, next]
}

/// The mini player's fill (left to right): the cover's tone fading into
/// the surface container. The scheme the player draws with already comes
/// from the playing cover, so its primary container carries the tone,
/// mixed into the surface.
fn mini_fill(s: &ColorScheme) -> [egui::Color32; 2] {
    [lerp_color(s.primary_container, s.surface, 0.5), s.surface_container]
}

/// A horizontal gradient over a rounded rect's `points` (as
/// [`paint::rounded_rect_points`]), left edge to right, `fill`'s two
/// colours.
fn gradient(points: &[Pos2], rect: Rect, fill: [egui::Color32; 2]) -> egui::Mesh {
    let mut mesh = egui::Mesh::default();
    let at = |p: Pos2| lerp_color(fill[0], fill[1], ((p.x - rect.left()) / rect.width().max(1e-6)).clamp(0.0, 1.0));
    for p in points {
        mesh.colored_vertex(*p, at(*p));
    }
    let n = points.len() as u32;
    for i in 1..n.saturating_sub(1) {
        mesh.add_triangle(0, i, i + 1);
    }
    mesh
}

/// The mini player's cover: a 40 dp circle in a 48 dp ring of the
/// progress. It is the play button: paused, the cover is dimmed with a
/// white ▶ over it; waiting, the loading indicator. Tapped: true.
fn mini_cover(ui: &mut Ui, ring: Rect, uri: Option<&str>, fraction: f32, status: Status) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let id = Id::new("phone-mini-cover");
    let resp = ui.interact(ring, id, Sense::click());
    let c = ring.center();
    let stroke = (ring.width() * (3.0 / 48.0)).clamp(1.5, 3.0);
    let r = (ring.width() - stroke) * 0.5;
    ui.painter().circle_stroke(c, r, Stroke::new(stroke, s.on_surface.gamma_multiply(0.12)));
    let f = fraction.clamp(0.0, 1.0);
    if f > 0.0 {
        ui.painter().add(egui::Shape::line(arc(c, r, f), Stroke::new(stroke, s.primary)));
    }
    let press = anim::fraction(ui.ctx(), id.with("press"), if resp.is_pointer_button_down_on() { 1.0 } else { 0.0 }, theme.motion.fast_spatial);
    let art_d = (ring.width() * (40.0 / 48.0)).max(8.0);
    let art = Rect::from_center_size(c, vec2(art_d, art_d)).shrink(2.0 * press);
    phone::paint_cover(ui, art, uri, art.width() * 0.5);
    let icon_d = (ring.width() * 0.5).max(8.0);
    match status {
        Status::Buffering => {
            crate::parts::put(ui, Rect::from_center_size(c, vec2(icon_d, icon_d)), LoadingIndicator::new().color(s.primary).size(icon_d));
        }
        Status::Playing => {}
        _ => {
            ui.painter().circle_filled(c, art.width() * 0.5, egui::Color32::from_black_alpha(90));
            Icon::PlayArrow.widget(true, egui::Color32::WHITE, icon_d).paint_at(ui, Rect::from_center_size(c, vec2(icon_d, icon_d)));
        }
    }
    resp.clicked()
}

/// The points of a ring's arc from the top, clockwise, `f` of the way.
fn arc(c: egui::Pos2, r: f32, f: f32) -> Vec<egui::Pos2> {
    let n = ((64.0 * f).ceil() as usize).max(2);
    (0..=n)
        .map(|i| {
            let a = -std::f32::consts::FRAC_PI_2 + std::f32::consts::TAU * f * i as f32 / n as f32;
            egui::Pos2::new(c.x + r * a.cos(), c.y + r * a.sin())
        })
        .collect()
}

/// An icon in a thin circle (the mini player's trailing buttons), drawn
/// `MINI_BUTTON` wide and touched `MINI_TOUCH` wide; `on` fills a heart in
/// red (or other icons in the primary colour). Tapped: true.
fn outlined_icon(ui: &mut Ui, circle: Rect, id: Id, icon: Icon, on: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(circle.expand((MINI_TOUCH - MINI_BUTTON) * 0.5), id, Sense::click());
    let radii = Radii::all(circle.width() * 0.5);
    let heart_on = icon == Icon::Favorite && on;
    let border = if heart_on { crate::detail::LIKE_RED.gamma_multiply(0.55) } else { s.on_surface.gamma_multiply(0.25) };
    let fill = if heart_on { crate::detail::LIKE_RED.gamma_multiply(0.14) } else { egui::Color32::TRANSPARENT };
    paint::container(ui.painter(), circle, radii, fill, Stroke::new(1.0, border));
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), circle, radii, s.on_surface, layer);
    let color = if heart_on {
        crate::detail::LIKE_RED
    } else if on {
        s.primary
    } else {
        s.on_surface.gamma_multiply(0.75)
    };
    icon.widget(on, color, 20.0).paint_at(ui, Rect::from_center_size(circle.center(), vec2(20.0, 20.0)));
    resp.clicked()
}

/// The transport row's height, a toggle's width (the bottom row's height
/// is 38), the ♥ | share pair's drawn size, the lyrics `[ ] | •••` paired
/// capsule's size, and the touch each square had before it shrank to [`TOGGLE`].
const TRANSPORT_H: f32 = 68.0;
const TOGGLE: f32 = 42.0;
const PAIR_W: f32 = 2.0 * TOGGLE + 2.0;
const PAIR_H: f32 = TOGGLE;
const PAIR_TOUCH: f32 = 48.0;
const LYR_PAIR_W: f32 = 2.0 * 44.0 + 3.0;
const LYR_PAIR_H: f32 = 40.0;

/// The track's title in the player: 20 sp emphasized (Metrolist's bold
/// title), on TitleLarge's line with the artist under it.
fn np_title() -> TypeStyle {
    TypeStyle { size: 20.0, ..TypeRole::TitleLarge.emphasized() }
}

/// Lifted tonal surface and crisp subtle outline shared by the bottom 5-button
/// bar (off state) and the circular `⋮` button so they pop over dark cover
/// ambient backgrounds.
fn bottom_control_surface(theme: &Theme) -> (egui::Color32, Stroke) {
    let s = theme.scheme;
    let base = lerp_color(s.surface_container_highest, s.on_surface, 0.06);
    let fill = base.gamma_multiply(if theme.dark { 0.68 } else { 0.85 });
    let stroke = Stroke::new(1.0, s.on_surface.gamma_multiply(0.16));
    (fill, stroke)
}

/// Circular `⋮` button paired with the bottom segmented control bar.
fn bottom_circle_button(ui: &mut Ui, rect: Rect, id: Id, icon: Icon) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(rect.expand(4.0), id, Sense::click());
    let radii = Radii::all(rect.width() * 0.5);
    let (fill, stroke) = bottom_control_surface(&theme);
    paint::container(ui.painter(), rect, radii, fill, stroke);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), rect, radii, s.on_surface, layer);
    icon.widget(false, s.on_surface, 22.0).paint_at(ui, Rect::from_center_size(rect.center(), vec2(22.0, 22.0)));
    resp.clicked()
}

/// A 36 or 40 dp filled circle with an icon (the player's ⌄, «Где играть»
/// and ⋮); `on` in the primary colour. Tapped: true.
fn circle_button(ui: &mut Ui, rect: Rect, id: Id, icon: Icon, on: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let resp = ui.interact(Rect::from_center_size(rect.center(), vec2(48.0, 48.0)), id, Sense::click());
    let radii = Radii::all(rect.width() * 0.5);
    let (fill, ink) = if on { (s.primary, s.on_primary) } else { (s.surface_container_highest, s.on_surface) };
    paint::container(ui.painter(), rect, radii, fill, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), rect, radii, ink, layer);
    icon.widget(on, ink, 24.0).paint_at(ui, Rect::from_center_size(rect.center(), vec2(24.0, 24.0)));
    resp.clicked()
}

/// One toggle of a connected row.
#[derive(Clone, Copy)]
struct Toggle {
    icon: Icon,
    on: bool,
    enabled: bool,
}

/// The corners of member `i` of `n` in a connected row: round at the ends
/// (and all round while on), small inside.
fn connected_radii(i: usize, n: usize, on: bool, h: f32) -> Radii {
    let full = h * 0.5;
    let inner = 4.0;
    let l = if i == 0 || on { full } else { inner };
    let r = if i + 1 == n || on { full } else { inner };
    Radii::sides(l, r)
}

/// Corner radii for the compact 5-button bottom row and the lyrics paired
/// capsule: pill outer ends and clean 6 dp inner corners (slightly rounder
/// 8 dp when an inner button is active, matching the reference).
fn segmented_radii(i: usize, n: usize, on: bool, h: f32) -> Radii {
    let full = h * 0.5;
    let inner = if on { 8.0 } else { 6.0 };
    let l = if i == 0 { full } else { inner };
    let r = if i + 1 == n { full } else { inner };
    Radii::sides(l, r)
}

/// Which group of toggles is drawn: the ♥ | share joined pair beside
/// the title, the lyrics `[ ] | •••` paired capsule, or the compact 5-button
/// connected row along the bottom.
#[derive(Clone, Copy, PartialEq)]
enum ToggleRow {
    /// Joined pair, tonal while off.
    Pair,
    /// Paired capsule on the compact lyrics track row (`[ ]` + `•••`).
    LyricsPair,
    /// Connected segmented row along the bottom: pill outer ends, 6 dp inner
    /// corners, crisp 1 dp outline while off, bright filled primary while on.
    Row,
}

impl ToggleRow {
    /// The gap between the toggles.
    fn gap(self) -> f32 {
        match self {
            Self::Pair => 2.0,
            Self::LyricsPair => 3.0,
            Self::Row => 4.0,
        }
    }

    /// Outlined when off (the bottom segmented row).
    fn outlined(self) -> bool {
        self == Self::Row
    }
}

/// The width of `n` toggles [`TOGGLE`] wide with `gap` between them.
#[cfg(test)]
fn toggles_w(n: usize, gap: f32) -> f32 {
    n as f32 * TOGGLE + gap * n.saturating_sub(1) as f32
}

/// The touch of one square of the ♥ | share pair: [`PAIR_TOUCH`] wide and
/// at least that tall around `square`. The two meet at the middle of
/// `gap`, so a point is one button's. The last stops on `row_right`,
/// where the old 48 dp targets stopped — one that was also [`PAIR_TOUCH`]
/// wide and met at that middle would pass the edge.
fn pair_touch(square: Rect, gap: f32, row_right: f32, last: bool) -> Rect {
    let h = square.height().max(PAIR_TOUCH);
    let top = square.center().y - h * 0.5;
    let half = gap * 0.5;
    let (left, right) = if last {
        let left = square.left() - half;
        (left, row_right.min(left + PAIR_TOUCH))
    } else {
        let right = square.right() + half;
        (right - PAIR_TOUCH, right)
    };
    Rect::from_min_max(pos2(left, top), pos2(right, top + h))
}

/// Connected toggles filling `rect`, from its left, as `look` asks:
/// tonal or outlined (1 dp) while off, primary (or vivid red for ♥) while on.
/// The ♥ | share pair is drawn on its squares and touched on [`pair_touch`].
fn toggles(ui: &mut Ui, rect: Rect, id: Id, items: &[Toggle], look: ToggleRow) -> Option<usize> {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let n = items.len();
    let gap = look.gap();
    let w = (rect.width() - gap * (n as f32 - 1.0)) / n as f32;
    let rest = if theme.dark { s.secondary_container.gamma_multiply(0.55) } else { s.secondary_container };
    let lyr_rest = s.primary_container;
    let (outline_bg, row_stroke) = bottom_control_surface(&theme);
    let mut tapped = None;
    for (i, t) in items.iter().enumerate() {
        let r = Rect::from_min_size(pos2(rect.left() + i as f32 * (w + gap), rect.top()), vec2(w, rect.height()));
        let hit = if matches!(look, ToggleRow::Pair | ToggleRow::LyricsPair) {
            pair_touch(r, gap, rect.right(), i + 1 == n)
        } else {
            r.expand2(vec2(1.0, 5.0))
        };
        let resp = ui.interact(hit, id.with(i), if t.enabled { Sense::click() } else { Sense::hover() });
        let k = anim::fraction(ui.ctx(), id.with(("on", i)), if t.on { 1.0 } else { 0.0 }, theme.motion.fast_effects);
        let radii = match look {
            ToggleRow::Pair => connected_radii(i, n, false, r.height()).lerp(connected_radii(i, n, true, r.height()), k),
            ToggleRow::LyricsPair | ToggleRow::Row => {
                segmented_radii(i, n, false, r.height()).lerp(segmented_radii(i, n, true, r.height()), k)
            }
        };
        let alpha = if t.enabled { 1.0 } else { 0.38 };
        let (off_fill, off_ink) = match look {
            ToggleRow::Row => (outline_bg, s.on_surface),
            ToggleRow::LyricsPair => (lyr_rest, s.on_primary_container),
            ToggleRow::Pair => (rest, s.on_secondary_container),
        };
        let (on_fill, on_ink) = if t.icon == Icon::Favorite {
            (lerp_color(off_fill, crate::detail::LIKE_RED, 0.24), crate::detail::LIKE_RED)
        } else {
            (s.primary, s.on_primary)
        };
        let fill = lerp_color(off_fill, on_fill, k);
        let ink = lerp_color(off_ink, on_ink, k);
        let stroke = if look.outlined() && k < 0.99 {
            Stroke::new(row_stroke.width, row_stroke.color.gamma_multiply((1.0 - k) * alpha))
        } else if t.icon == Icon::Favorite && k > 0.01 {
            Stroke::new(1.0, crate::detail::LIKE_RED.gamma_multiply(0.45 * k * alpha))
        } else {
            Stroke::NONE
        };
        paint::container(ui.painter(), r, radii, fill.gamma_multiply(alpha), stroke);
        let layer = anim::fraction(ui.ctx(), id.with(("l", i)), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), r, radii, ink, layer);
        let icon_sz = if look == ToggleRow::Row { 21.0 } else { 22.0 };
        t.icon.widget(t.on, ink.gamma_multiply(alpha), icon_sz).paint_at(ui, Rect::from_center_size(r.center(), vec2(icon_sz, icon_sz)));
        if t.enabled && resp.clicked() {
            tapped = Some(i);
        }
    }
    tapped
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transport {
    Previous,
    Play,
    Next,
}

/// How wide previous, play and next are (their weights), as one of them
/// is held: the pressed one grows and the others give way (Metrolist's).
pub(crate) fn transport_weights(pressed: Option<usize>) -> [f32; 3] {
    match pressed {
        Some(0) => [0.9, 1.3, 0.5],
        Some(1) => [0.4, 2.2, 0.4],
        Some(2) => [0.5, 1.3, 0.9],
        _ => [0.6, 1.9, 0.6],
    }
}

/// How wide previous, play and next are of a room `room` wide, as
/// [`transport_weights`] has them: previous and next keep Metrolist's
/// 62 dp at rest and play takes the rest; the held button grows on them
/// and the others give way.
pub(crate) fn transport_widths(room: f32, weights: [f32; 3]) -> [f32; 3] {
    let rest = transport_weights(None);
    // At rest the sides keep 62 dp wherever the room has them.
    let side = 62.0_f32.min(room / 3.0);
    let base = [side, (room - 2.0 * side).max(side), side];
    let mut w: [f32; 3] = std::array::from_fn(|i| (base[i] * weights[i] / rest[i]).max(8.0));
    let sum: f32 = w.iter().sum();
    for x in w.iter_mut() {
        *x *= room / sum.max(1.0);
    }
    w
}

/// Previous, play and next as one connected row `rect` tall: the sides are
/// tonal pills, play is primary and turns from a pill into a rounded
/// square while it plays; the button held grows on a spring.
fn transport_row(ui: &mut Ui, rect: Rect, id: Id, status: Status) -> Option<Transport> {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let gap = 8.0;
    let pressed: Option<usize> = ctx.data(|d| d.get_temp(id.with("pressed")));
    let target = transport_weights(pressed);
    let weights: [f32; 3] = std::array::from_fn(|i| anim::f32(&ctx, id.with(("w", i)), target[i], theme.motion.fast_spatial).max(0.1));
    let room = rect.width() - 2.0 * gap;
    let widths = transport_widths(room, weights);
    let playing = status == Status::Playing;
    let mut x = rect.left();
    let mut now_pressed = None;
    let mut tapped = None;
    for (i, width) in widths.iter().enumerate() {
        let r = Rect::from_min_size(pos2(x, rect.top()), vec2(*width, rect.height()));
        x += *width + gap;
        let resp = ui.interact(r, id.with(("b", i)), Sense::click());
        if resp.is_pointer_button_down_on() {
            now_pressed = Some(i);
        }
        let h = rect.height();
        let (fill, ink, radius) = if i == 1 {
            let target = if playing { 20.0 } else { h * 0.5 };
            (s.primary, s.on_primary, anim::f32(&ctx, id.with("play-r"), target, theme.motion.fast_spatial).clamp(4.0, h * 0.5))
        } else {
            (s.primary_container.gamma_multiply(0.8), s.on_primary_container, h * 0.5)
        };
        let radii = Radii::all(radius);
        paint::container(ui.painter(), r, radii, fill, Stroke::NONE);
        let layer = anim::fraction(&ctx, id.with(("l", i)), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(ui.painter(), r, radii, ink, layer);
        let size = if i == 1 { 32.0 } else { 24.0 };
        let c = Rect::from_center_size(r.center(), vec2(size, size));
        match i {
            0 => Icon::SkipPrevious.widget(true, ink, size).paint_at(ui, c),
            2 => Icon::SkipNext.widget(true, ink, size).paint_at(ui, c),
            _ if status == Status::Buffering => {
                crate::parts::put(ui, c, LoadingIndicator::new().color(ink).size(size));
            }
            _ => (if playing { Icon::Pause } else { Icon::PlayArrow }).widget(true, ink, size).paint_at(ui, c),
        }
        if resp.clicked() {
            tapped = Some([Transport::Previous, Transport::Play, Transport::Next][i]);
        }
    }
    ctx.data_mut(|d| match now_pressed {
        Some(p) => {
            d.insert_temp(id.with("pressed"), p);
        }
        None => {
            d.remove::<usize>(id.with("pressed"));
        }
    });
    tapped
}

/// The play button that is a circle while paused and turns into a rounded
/// square while playing; a loading indicator while it waits. `square` and
/// `round`: its radii. (The mini player plays on its cover ring now; the
/// worlds' cards keep this one.)
pub fn play_button(ui: &mut Ui, rect: Rect, id: Id, playing: bool, buffering: bool, square: f32, round: f32) -> bool {
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let resp = ui.interact(rect, id, Sense::click());
    let pressed = resp.is_pointer_button_down_on();
    let target = if pressed { square * 0.7 } else if playing { square } else { round };
    let r = anim::f32(&ctx, id.with("r"), target, theme.motion.fast_spatial).max(0.0);
    let radii = Radii::all(r.min(rect.height() * 0.5));
    paint::container(ui.painter(), rect, radii, s.primary, Stroke::NONE);
    let layer = anim::fraction(&ctx, id.with("l"), if pressed { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), rect, radii, s.on_primary, layer);
    let icon = (rect.height() * 0.45).round();
    if buffering {
        crate::parts::put(ui, Rect::from_center_size(rect.center(), vec2(icon, icon)), LoadingIndicator::new().color(s.on_primary).size(icon));
    } else {
        let glyph = if playing { Icon::Pause } else { Icon::PlayArrow };
        glyph.widget(true, s.on_primary, icon).paint_at(ui, Rect::from_center_size(rect.center(), vec2(icon, icon)));
    }
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pressed_transport_button_grows_and_the_others_give_way() {
        let rest = transport_weights(None);
        assert!(rest[1] > rest[0] && rest[0] == rest[2]);
        for i in 0..3 {
            let w = transport_weights(Some(i));
            assert!(w[i] > rest[i], "{i} grows");
            for j in (0..3).filter(|j| *j != i) {
                assert!(w[j] < rest[j], "{j} gives way to {i}");
            }
        }
    }

    #[test]
    fn a_connected_row_is_round_at_its_ends_and_all_round_while_on() {
        assert_eq!(connected_radii(0, 3, false, 40.0).0, [20.0, 4.0, 4.0, 20.0]);
        assert_eq!(connected_radii(1, 3, true, 40.0).0, [20.0; 4]);
    }

    #[test]
    fn the_mini_buttons_end_at_the_capsule_edge_and_never_overlap() {
        // Metrolist's pill on the owner's phone (384 dp screen): 12 dp side
        // margins, its content 8 dp in.
        let pill = Rect::from_min_size(pos2(12.0, 686.0), vec2(360.0, MINI_H));
        let content = pill.shrink2(vec2(8.0, 8.0));
        let [like, next] = mini_buttons(content);
        assert_eq!(next.right(), pill.right() - 8.0, "the last ends 8 dp before the pill's end");
        assert_eq!(next.left() - like.right(), MINI_TOUCH - MINI_BUTTON, "their touches meet");
        assert_eq!(next.center().y, content.center().y);
        // Their touches stay within the pill.
        assert!(next.expand((MINI_TOUCH - MINI_BUTTON) * 0.5).right() <= pill.right());
        // The title, 16 dp after the ring, keeps more than 100 dp at 360.
        let tx = content.left() + 48.0 + 16.0;
        assert!(like.left() - 8.0 - tx > 100.0);
    }

    #[test]
    fn the_transport_sides_keep_62_dp_at_rest_and_play_takes_the_rest() {
        let near = |a: [f32; 3], b: [f32; 3]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 0.01);
        // The room a 392 dp screen leaves: a 328 dp column with 8 dp gaps.
        assert!(near(transport_widths(312.0, transport_weights(None)), [62.0, 188.0, 62.0]));
        // A 360 dp one has the play pill 156 dp wide.
        assert!(near(transport_widths(280.0, transport_weights(None)), [62.0, 156.0, 62.0]));
        // One held grows and the others give way, the room kept.
        let w = transport_widths(312.0, transport_weights(Some(1)));
        assert!(w[1] > 188.0 && w[0] < 62.0 && w[2] < 62.0);
        assert!((w.iter().sum::<f32>() - 312.0).abs() < 0.5);
        let w = transport_widths(312.0, transport_weights(Some(0)));
        assert!(w[0] > 62.0 && w[1] < 188.0 && w[2] < 62.0);
        // A column too narrow for 62 dp sides still fits the three.
        let w = transport_widths(100.0, transport_weights(None));
        assert!((w.iter().sum::<f32>() - 100.0).abs() < 0.5);
        assert!(w.iter().all(|x| *x >= 8.0));
    }

    #[test]
    fn the_pair_is_two_joined_squares_and_the_bottom_row_five_toggles_apart() {
        assert_eq!(toggles_w(2, ToggleRow::Pair.gap()), PAIR_W);
        assert_eq!((PAIR_W, PAIR_H), (86.0, 42.0));
        assert_eq!(toggles_w(5, ToggleRow::Row.gap()), 226.0);
        assert!(ToggleRow::Row.outlined());
        assert!(!ToggleRow::Pair.outlined());
        assert!(!ToggleRow::LyricsPair.outlined());
        assert_eq!(segmented_radii(0, 5, false, 38.0).0, [19.0, 6.0, 6.0, 19.0]);
        assert_eq!(segmented_radii(3, 5, true, 38.0).0, [8.0, 8.0, 8.0, 8.0]);
        assert_eq!(segmented_radii(4, 5, false, 38.0).0, [6.0, 19.0, 19.0, 6.0]);
    }

    #[test]
    fn the_pair_touch_meets_in_the_gap_and_stops_on_the_row_edge() {
        // A 392 dp phone: the column ends 32 dp in, the pair flush with it.
        let row_right = 360.0;
        let pair = Rect::from_min_size(pos2(row_right - PAIR_W, 500.0), vec2(PAIR_W, PAIR_H));
        let gap = ToggleRow::Pair.gap();
        let heart = Rect::from_min_size(pair.min, vec2(TOGGLE, PAIR_H));
        let share = Rect::from_min_size(pos2(heart.right() + gap, pair.top()), vec2(TOGGLE, PAIR_H));
        assert_eq!((heart.width(), heart.height(), share.right()), (42.0, 42.0, row_right));
        let ht = pair_touch(heart, gap, row_right, false);
        let st = pair_touch(share, gap, row_right, true);
        let mid = (heart.right() + share.left()) * 0.5;
        assert_eq!(ht.right(), mid);
        assert_eq!(st.left(), mid, "they meet, so no point is both");
        assert_eq!((ht.width(), ht.height()), (PAIR_TOUCH, PAIR_TOUCH));
        assert_eq!(st.height(), PAIR_TOUCH);
        assert_eq!(ht.center().y, heart.center().y);
        assert!(ht.left() <= heart.left() && ht.bottom() >= heart.bottom() && ht.top() <= heart.top());
        assert!(st.left() <= share.left() && st.right() >= share.right() && st.top() <= share.top() && st.bottom() >= share.bottom());
        // The old targets ended on the row's edge. A 48 dp share touch
        // that also met at the gap's middle would pass it by 5, so this
        // one keeps the edge and is the square plus half the gap.
        assert_eq!(st.right(), row_right);
        assert_eq!(st.width(), TOGGLE + gap * 0.5);
        let old_left = row_right - (2.0 * PAIR_TOUCH + gap);
        assert!(ht.left() >= old_left, "the heart touch reaches no further left than the old one");
    }

    #[test]
    fn the_pill_fades_from_the_cover_tone_into_the_surface_container() {
        for dark in [true, false] {
            let s = ColorScheme::baseline(dark);
            assert_eq!(mini_fill(&s), [lerp_color(s.primary_container, s.surface, 0.5), s.surface_container]);
        }
    }

    #[test]
    fn the_pill_fill_runs_from_its_left_edge_to_its_right() {
        let rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(360.0, MINI_H));
        let points = paint::rounded_rect_points(rect, Radii::all(MINI_RADIUS));
        assert!(points.len() > 2);
        let fill = [egui::Color32::from_rgb(10, 20, 30), egui::Color32::from_rgb(200, 100, 50)];
        let mesh = gradient(&points, rect, fill);
        assert_eq!(mesh.vertices.len(), points.len());
        assert_eq!(mesh.indices.len(), (points.len() - 2) * 3);
        assert!(mesh.vertices.iter().filter(|v| (v.pos.x - rect.left()).abs() < 1e-3).all(|v| v.color == fill[0]));
        assert!(mesh.vertices.iter().filter(|v| (v.pos.x - rect.right()).abs() < 1e-3).all(|v| v.color == fill[1]));
    }

    #[test]
    fn the_players_title_is_20_sp_emphasized_on_the_title_large_line() {
        let t = np_title();
        assert_eq!((t.size, t.weight), (20.0, 500));
        assert_eq!(t.line_height, TypeRole::TitleLarge.style().line_height);
    }

    #[test]
    fn the_progress_arc_starts_at_the_top() {
        let a = arc(egui::Pos2::ZERO, 10.0, 0.5);
        assert!((a[0].y + 10.0).abs() < 1e-4 && a[0].x.abs() < 1e-4);
        let last = a[a.len() - 1];
        assert!((last.y - 10.0).abs() < 1e-3, "half way is the bottom");
    }

    #[test]
    fn the_times_clear_the_seek_thumb_and_the_transport_on_a_short_phone() {
        // Was a 52 dp block (a 36 dp slot the 44 dp thumb overflowed, times
        // at +36) and 8 dp above the transport: the thumb ran 8 into «0:02».
        assert_eq!(seek_time(), 16.0);
        assert_eq!((SEEK_HANDLE, SEEK_AIR, SEEK_GAP), (44.0, 4.0, 16.0));
        assert_eq!(seek_block_h(), 64.0);
        // 360×800 with the status bar and the gesture inset, and without;
        // 392×852 as the shot. The cover stays on screen, width-limited.
        let cases = [(360.0, 800.0, 28.0, 24.0), (360.0, 800.0, 0.0, 0.0), (392.0, 852.0, 0.0, 0.0)];
        for (w, h, top, bot) in cases {
            let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(w, h));
            let c = player_column(screen, top, bot);
            let times_y = c.progress.top() + SEEK_HANDLE + SEEK_AIR;
            let times_bottom = times_y + seek_time();
            assert_eq!(c.header.height(), 48.0);
            assert_eq!(c.meta.height(), 96.0);
            assert_eq!(c.progress.height(), seek_block_h());
            assert_eq!(c.progress.width(), c.col.width(), "both ends of the track share the clearance");
            assert_eq!(times_y - c.progress.top(), SEEK_HANDLE + SEEK_AIR);
            assert!(times_y >= c.progress.top() + SEEK_HANDLE + 4.0);
            assert!(c.transport.top() - times_bottom >= SEEK_GAP);
            assert!(c.stage.height() >= c.stage.width(), "the cover is limited by the width, not pushed");
            assert!(c.header.top() >= screen.top() && c.bottom.bottom() <= screen.bottom());
            assert!(c.stage.top() >= c.header.bottom() && c.meta.top() >= c.stage.bottom());
            assert!(c.progress.top() >= c.meta.bottom() && c.transport.top() >= c.progress.bottom());
            assert!(c.bottom.top() >= c.transport.bottom());
        }
    }

    #[test]
    fn cancelling_a_partial_drag_settles_back_to_rest() {
        let state = ViewState::default();
        let mut p = Player::default();
        p.drag = Some(Drag { axis: Some(Axis::Up), ..Drag::start(0.0, pos2(180.0, 600.0), false, 1.0) });
        p.expand.hold(0.24, 1.0);
        assert!((p.expand(1.0) - 0.24).abs() < 1e-4);
        p.cancel_drag(1.0, &state);
        assert!(p.drag.is_none());
        assert_eq!(p.expand.target(), 0.0);
        assert!(p.expand(4.0).abs() < 1e-3);
    }

    #[test]
    fn dragging_full_player_down_past_fade_collapses_to_mini() {
        let state = ViewState::default();
        let mut p = Player::default();
        p.expand.hold(1.0, 0.0);
        // Simulate dragging down past 14% (where content_alpha reaches 0).
        p.expand.hold(0.05, 1.0);
        p.let_go(1.0, 0.05, -50.0, 700.0, 1.0, &state);
        assert_eq!(p.expand.target(), 0.0);
    }

    #[test]
    fn swipe_down_on_full_player_collapses_when_mini_runs_before_full() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut state = ViewState::default();
        state.player.current = Some(nikgob_view::TrackRow {
            id: TrackId::new(),
            title: "Long Track Title For Swipe Test".into(),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: nikgob_view::ArtistLinks::default(),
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
        });

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let mini_rect = Rect::from_min_size(pos2(12.0, 700.0), vec2(368.0, MINI_H));
        let env = MobileEnv::default();
        let mut player = Player::default();
        player.expand.hold(1.0, 0.0);
        let mut t = 0.0;
        let step = |player: &mut Player, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.016;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(*t), events, ..Default::default() },
                |ui| {
                    let k = player.expand(*t).clamp(0.0, 1.0);
                    if k < 0.999 {
                        player.mini(ui, mini_rect, mini_rect.top(), screen.bottom() - 16.0, &state, &mut out);
                    }
                    player.full(ui, screen, mini_rect, &env, false, &state, &mut out);
                    player.settle_if_idle(ui.ctx(), *t, &state);
                },
            );
            done.textures_delta.clear();
        };

        let press = |pos: Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ]
        };
        let release = |pos: Pos2| {
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]
        };

        // Initial frame fully open.
        step(&mut player, &mut t, Vec::new());
        assert!(player.is_open());

        // Drag down from cover center by 240 dp and release.
        step(&mut player, &mut t, press(pos2(196.0, 260.0)));
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 275.0))]);
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 380.0))]);
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 500.0))]);
        assert!(player.expand(t) < 0.80, "player should follow drag down");
        step(&mut player, &mut t, release(pos2(196.0, 500.0)));
        assert_eq!(player.expand.target(), 0.0, "releasing downward drag must collapse player, not snap open");

        // Re-open and test a quick single-frame downward flick with PointerGone
        // (matching Android touch-up event ordering).
        player.expand.hold(1.0, t);
        step(&mut player, &mut t, Vec::new());
        assert!(player.is_open());
        step(&mut player, &mut t, press(pos2(196.0, 240.0)));
        step(
            &mut player,
            &mut t,
            vec![
                egui::Event::PointerMoved(pos2(196.0, 340.0)),
                egui::Event::PointerButton {
                    pos: pos2(196.0, 340.0),
                    button: egui::PointerButton::Primary,
                    pressed: false,
                    modifiers: egui::Modifiers::NONE,
                },
                egui::Event::PointerGone,
            ],
        );
        assert_eq!(player.expand.target(), 0.0, "fast single-frame downward flick must collapse player");
    }

    #[test]
    fn dragging_the_mini_player_to_the_top_edge_settles_open() {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let mut state = ViewState::default();
        state.player.current = Some(nikgob_view::TrackRow {
            id: TrackId::new(),
            title: "Long Track Title For Drag Test".into(),
            artist: "Artist".into(),
            album: None,
            release_id: None,
            artists: nikgob_view::ArtistLinks::default(),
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
        });

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(392.0, 852.0));
        let mini_rect = Rect::from_min_size(pos2(12.0, 700.0), vec2(368.0, MINI_H));
        let env = MobileEnv::default();
        let mut player = Player::default();
        let mut t = 0.0;
        // The frame drives the mini player while the sheet is under 0.999 open
        // OR a mini-originated drag is still active (the fixed condition).
        let step = |player: &mut Player, t: &mut f64, events: Vec<egui::Event>| {
            *t += 0.016;
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), time: Some(*t), events, ..Default::default() },
                |ui| {
                    let k = player.expand(*t).clamp(0.0, 1.0);
                    if k < 0.999 || player.mini_drag_active() {
                        player.mini(ui, mini_rect, mini_rect.top(), screen.bottom() - 16.0, &state, &mut out);
                    }
                    player.full(ui, screen, mini_rect, &env, false, &state, &mut out);
                    player.settle_if_idle(ui.ctx(), *t, &state);
                },
            );
            done.textures_delta.clear();
        };
        let press = |pos: Pos2| {
            vec![
                egui::Event::PointerMoved(pos),
                egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: true, modifiers: egui::Modifiers::NONE },
            ]
        };
        let release = |pos: Pos2| {
            vec![egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed: false, modifiers: egui::Modifiers::NONE }]
        };

        // Initial frame so the capsule is laid out and hittable on press.
        step(&mut player, &mut t, Vec::new());

        // Press on the capsule and drag it all the way to the top edge.
        step(&mut player, &mut t, press(pos2(196.0, 732.0)));
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 500.0))]);
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 200.0))]);
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 32.0))]);
        assert!(player.mini_drag_active(), "the drag is still tracked at the top edge");
        assert!(player.expand(t) >= 0.999, "dragging to the top edge must hold k at 1.0, got {}", player.expand(t));

        // Dragging back down before releasing keeps following the finger.
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 232.0))]);
        assert!(player.expand(t) < 0.999, "dragging back down must move k down, got {}", player.expand(t));

        // Back up to the very top and let go there: settles OPEN.
        step(&mut player, &mut t, vec![egui::Event::PointerMoved(pos2(196.0, 32.0))]);
        assert!(player.expand(t) >= 0.999);
        step(&mut player, &mut t, release(pos2(196.0, 32.0)));
        assert_eq!(player.expand.target(), 1.0, "releasing at the top edge must settle OPEN, not snap closed");
        assert!(player.is_open());
        assert!(!player.mini_drag_active());
    }
}

