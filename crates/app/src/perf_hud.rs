//! Built-in zero-overhead live performance HUD (`PerfHud`).
//!
//! OFF by default in both dev and release builds. Toggled via `Ctrl+Shift+F12`,
//! `NIKGOB_PERF_HUD=1`, or `--perf-hud` (never steals plain `F12`, which
//! toggles the fullscreen visualizer).
//!
//! Zero-overhead contract when hidden:
//! - The 240-frame ring buffer is lazily allocated (`Option<Box<HudState>>`),
//!   so opening never allocates before first activation.
//! - Zero per-frame syscalls, zero `Instant::now()` calls, zero `prof` scope
//!   recording, zero `eframe::frame_timings` counting, zero egui `Area` calls.
//! - Even while open, the per-frame recording path performs zero heap
//!   allocations and never forces repaints on its own unless the user toggles
//!   the explicit `1 Гц` idle-poll chip.

use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, CornerRadius, FontId, Id, Order, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use crate::memory::{self, ProcessSnapshot};

/// Rolling history capacity (2 seconds at 120 Hz, 4 seconds at 60 Hz).
pub const RING_LEN: usize = 240;

/// Hitch thresholds in milliseconds (120 Hz and 60 Hz frame budgets).
pub const HITCH_120HZ_MS: f32 = 1000.0 / 120.0;
pub const HITCH_60HZ_MS: f32 = 1000.0 / 60.0;

/// Gaps longer than this mean the window rested (idle), not a missed vblank.
const IDLE_GAP_MS: f32 = 250.0;
/// Process CPU%/RSS polling cadence (never per-frame).
const SYS_SAMPLE_INTERVAL: Duration = Duration::from_secs(1);
/// How long the «Скопировано» button confirmation stays visible.
const COPY_FEEDBACK: Duration = Duration::from_millis(1500);

/// One recorded frame in the fixed-size ring buffer (POD, zero heap ownership).
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameSample {
    pub at_s: f64,
    pub dt_ms: f32,
    pub cpu_total_ms: f32,
    pub logic_ms: f32,
    pub ui_ms: f32,
    pub lock_wait_us: u32,
    pub lock_wait_max_us: u32,
    pub tessellate_ms: f32,
    pub gl_paint_ms: f32,
    pub gl_swap_ms: f32,
    pub pacer_sleep_ms: f32,
    pub allocs: u32,
    pub shapes: u32,
    pub vertices: u32,
    pub triangles: u32,
    pub textures_set: u16,
    pub cover_uploads: u16,
    pub texture_bytes: u32,
    pub cause_file: &'static str,
    pub cause_line: u32,
    pub continuous: bool,
}

/// 1 Hz system process metrics.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemSample {
    pub rss_mb: f32,
    pub private_mb: f32,
    pub rust_live_mb: f32,
    /// Normalized 0..100% across all logical cores (matches Task Manager).
    pub cpu_pct_total: f32,
    /// Single-core equivalent (100% = 1 full core saturated).
    pub cpu_pct_1core: f32,
    pub cores: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HudCorner {
    #[default]
    TopRight,
    TopLeft,
    BottomRight,
}

impl HudCorner {
    fn next(self) -> Self {
        match self {
            Self::TopRight => Self::TopLeft,
            Self::TopLeft => Self::BottomRight,
            Self::BottomRight => Self::TopRight,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::TopRight => "↗",
            Self::TopLeft => "↖",
            Self::BottomRight => "↘",
        }
    }
}

/// Rolling statistics computed over the active ring window into stack buffers.
#[derive(Clone, Copy, Debug, Default)]
pub struct WindowSummary {
    pub count: usize,
    pub fps: f32,
    pub repaints_per_sec: f32,
    pub p50_ms: f32,
    pub p95_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    pub avg_logic_ms: f32,
    pub avg_ui_ms: f32,
    pub avg_tess_ms: f32,
    pub avg_gl_paint_ms: f32,
    pub avg_gl_swap_ms: f32,
    pub avg_lock_us: u32,
    pub p95_lock_us: u32,
    pub max_lock_us: u32,
    pub hitches_8_3ms: u32,
    pub hitches_16_7ms: u32,
    pub avg_shapes: u32,
    pub avg_vertices: u32,
    pub avg_triangles: u32,
    pub avg_allocs: u32,
    pub textures_per_sec: u32,
    pub cover_uploads_per_sec: u32,
    pub texture_kib_per_sec: u32,
}

struct HudState {
    ring: Box<[FrameSample; RING_LEN]>,
    head: usize,
    len: usize,
    prev_idx: Option<usize>,
    last_timings_seq: u64,
    started: Instant,
    last_begin: Option<Instant>,
    logic_began: Option<Instant>,
    ui_began: Option<Instant>,
    logic_ms_cur: f32,
    lock_wait_us_cur: u32,
    lock_wait_max_us_cur: u32,
    allocs_at_begin: u64,
    cover_uploads_prev: u64,
    cause_file_cur: &'static str,
    cause_line_cur: u32,
    session_frames: u64,
    session_hitches_8_3ms: u64,
    session_hitches_16_7ms: u64,
    top_scopes: [(&'static str, f32); 8],
    top_scopes_len: usize,
    last_sys_at: Option<Instant>,
    prev_proc: Option<ProcessSnapshot>,
    sys: SystemSample,
    compact: bool,
    expanded_scopes: bool,
    poll_1hz_idle: bool,
    corner: HudCorner,
    copied_until: Option<Instant>,
    _prof_guard: nikgob_md3e::prof::ProfGuard,
}

impl HudState {
    fn new() -> Self {
        let now = Instant::now();
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let snap = memory::process_snapshot();
        let sys = SystemSample {
            rss_mb: bytes_to_mb(snap.rss_bytes),
            private_mb: bytes_to_mb(snap.private_bytes),
            rust_live_mb: bytes_to_mb(snap.rust_live_bytes as u64),
            cpu_pct_total: 0.0,
            cpu_pct_1core: 0.0,
            cores,
        };
        eframe::frame_timings::set_enabled(true);
        Self {
            ring: Box::new([FrameSample::default(); RING_LEN]),
            head: 0,
            len: 0,
            prev_idx: None,
            last_timings_seq: eframe::frame_timings::latest().map_or(0, |t| t.seq),
            started: now,
            last_begin: None,
            logic_began: None,
            ui_began: None,
            logic_ms_cur: 0.0,
            lock_wait_us_cur: 0,
            lock_wait_max_us_cur: 0,
            allocs_at_begin: memory::allocation_count(),
            cover_uploads_prev: nikgob_md3e::covers::total_uploads(),
            cause_file_cur: "",
            cause_line_cur: 0,
            session_frames: 0,
            session_hitches_8_3ms: 0,
            session_hitches_16_7ms: 0,
            top_scopes: [("", 0.0); 8],
            top_scopes_len: 0,
            last_sys_at: Some(now),
            prev_proc: Some(snap),
            sys,
            compact: false,
            expanded_scopes: false,
            poll_1hz_idle: false,
            corner: HudCorner::TopRight,
            copied_until: None,
            _prof_guard: nikgob_md3e::prof::guard(),
        }
    }

    fn reset_hitches(&mut self) {
        self.session_frames = 0;
        self.session_hitches_8_3ms = 0;
        self.session_hitches_16_7ms = 0;
        self.head = 0;
        self.len = 0;
        self.prev_idx = None;
    }

    fn sample_system_if_due(&mut self, now: Instant) {
        let Some(prev_at) = self.last_sys_at else {
            self.last_sys_at = Some(now);
            return;
        };
        let wall = now.duration_since(prev_at);
        if wall < SYS_SAMPLE_INTERVAL {
            return;
        }
        let cur = memory::process_snapshot();
        self.sys.rss_mb = bytes_to_mb(cur.rss_bytes);
        self.sys.private_mb = bytes_to_mb(cur.private_bytes);
        self.sys.rust_live_mb = bytes_to_mb(cur.rust_live_bytes as u64);
        if let Some(prev) = self.prev_proc {
            let wall_ns = wall.as_nanos().max(1) as f64;
            let cpu_ns = cur.cpu_time_ns.saturating_sub(prev.cpu_time_ns) as f64;
            let one_core = (cpu_ns / wall_ns * 100.0) as f32;
            let total = (one_core / self.sys.cores.max(1) as f32).clamp(0.0, 100.0);
            self.sys.cpu_pct_1core = one_core.max(0.0);
            self.sys.cpu_pct_total = total;
        }
        self.prev_proc = Some(cur);
        self.last_sys_at = Some(now);
    }

    fn ordered_sample(&self, offset_from_oldest: usize) -> FrameSample {
        let start = if self.len == RING_LEN { self.head } else { 0 };
        self.ring[(start + offset_from_oldest) % RING_LEN]
    }

    fn latest_sample(&self) -> Option<FrameSample> {
        if self.len == 0 {
            return None;
        }
        let idx = (self.head + RING_LEN - 1) % RING_LEN;
        Some(self.ring[idx])
    }

    fn summarize(&self) -> WindowSummary {
        summarize_ring(&self.ring, self.head, self.len)
    }
}

impl Drop for HudState {
    fn drop(&mut self) {
        eframe::frame_timings::set_enabled(false);
    }
}

/// Live performance HUD controller stored on `Core`.
///
/// When `enabled == false`, `state` is `None` (zero ring allocation, zero
/// timers, zero syscalls).
pub struct PerfHud {
    enabled: bool,
    state: Option<Box<HudState>>,
}

impl Default for PerfHud {
    fn default() -> Self {
        Self { enabled: false, state: None }
    }
}

impl PerfHud {
    /// Checks `NIKGOB_PERF_HUD=1` and `--perf-hud`; OFF by default.
    pub fn from_env_and_args() -> Self {
        let env_on = std::env::var("NIKGOB_PERF_HUD")
            .ok()
            .is_some_and(|v| matches!(v.trim(), "1" | "true" | "TRUE" | "yes" | "on"));
        let arg_on = std::env::args().any(|a| a == "--perf-hud");
        let mut hud = Self::default();
        if env_on || arg_on {
            hud.set_open(true);
        }
        hud
    }

    /// True while the HUD is open (one branch when hidden).
    #[inline]
    pub fn is_open(&self) -> bool {
        self.enabled
    }

    pub fn toggle(&mut self) {
        self.set_open(!self.enabled);
    }

    pub fn set_open(&mut self, open: bool) {
        if self.enabled == open {
            return;
        }
        self.enabled = open;
        if open {
            self.state = Some(Box::new(HudState::new()));
        } else {
            // Dropping `HudState` disables `eframe::frame_timings` and drops `ProfGuard`.
            self.state = None;
        }
    }

    /// Called at the start of `Window::logic` (only when `is_open()`).
    pub fn begin_logic(&mut self, ctx: &egui::Context, info: &eframe::IntegrationInfo) {
        let Some(st) = self.state.as_deref_mut() else { return };
        let now = Instant::now();
        // Back-fill the previous frame's eframe CPU usage and glow timings.
        if let Some(prev_idx) = st.prev_idx {
            let prev = &mut st.ring[prev_idx];
            if let Some(cpu_s) = info.cpu_usage {
                let active_ms = (cpu_s * 1000.0 - prev.pacer_sleep_ms).max(prev.logic_ms + prev.ui_ms);
                prev.cpu_total_ms = active_ms;
                // Count hitches accurately once full CPU frame time is known.
                if prev.cpu_total_ms > HITCH_120HZ_MS {
                    st.session_hitches_8_3ms += 1;
                }
                if prev.cpu_total_ms > HITCH_60HZ_MS {
                    st.session_hitches_16_7ms += 1;
                }
            }
            if let Some(t) = eframe::frame_timings::latest()
                && t.seq != st.last_timings_seq
            {
                st.last_timings_seq = t.seq;
                prev.tessellate_ms = t.tessellate_us as f32 / 1000.0;
                prev.gl_paint_ms = t.gl_paint_us as f32 / 1000.0;
                prev.gl_swap_ms = t.gl_swap_us as f32 / 1000.0;
                prev.shapes = t.shapes;
                prev.vertices = t.vertices;
                prev.triangles = t.triangles;
                prev.textures_set = u16::try_from(t.textures_set).unwrap_or(u16::MAX);
                prev.texture_bytes = u32::try_from(t.texture_bytes).unwrap_or(u32::MAX);
            }
        }
        st.logic_began = Some(now);
        st.logic_ms_cur = 0.0;
        st.lock_wait_us_cur = 0;
        st.lock_wait_max_us_cur = 0;
        st.allocs_at_begin = memory::allocation_count();
        let causes = ctx.repaint_causes();
        if let Some(first) = causes.first() {
            st.cause_file_cur = first.file;
            st.cause_line_cur = first.line;
        } else {
            st.cause_file_cur = "";
            st.cause_line_cur = 0;
        }
    }

    /// Called at the end of `Window::logic` (only when `is_open()`).
    pub fn end_logic(&mut self) {
        let Some(st) = self.state.as_deref_mut() else { return };
        if let Some(at) = st.logic_began {
            st.logic_ms_cur = at.elapsed().as_secs_f32() * 1000.0;
        }
    }

    /// Records one `rt.state()` read-lock acquisition wait (only when `is_open()`).
    #[inline]
    pub fn record_lock_wait(&mut self, wait: Duration) {
        let Some(st) = self.state.as_deref_mut() else { return };
        let us = u32::try_from(wait.as_micros()).unwrap_or(u32::MAX);
        st.lock_wait_us_cur = st.lock_wait_us_cur.saturating_add(us);
        st.lock_wait_max_us_cur = st.lock_wait_max_us_cur.max(us);
    }

    /// Called at the start of `Window::ui` (only when `is_open()`).
    pub fn begin_ui(&mut self) {
        let Some(st) = self.state.as_deref_mut() else { return };
        st.ui_began = Some(Instant::now());
    }

    /// Records the frame, updates 1 Hz system metrics, and renders the HUD overlay.
    ///
    /// Pass `frames_csv_active = true` if `NIKGOB_FRAMES` is also running so we
    /// peek `prof` scopes without clearing them out from under `Frames::end`.
    pub fn end_ui(
        &mut self,
        ctx: &egui::Context,
        refresh_hz: Option<f64>,
        unsynced: bool,
        frames_csv_active: bool,
    ) {
        let Some(st) = self.state.as_deref_mut() else { return };
        let now = Instant::now();
        let ui_ms = st.ui_began.take().map_or(0.0, |t| now.duration_since(t).as_secs_f32() * 1000.0);
        let began = st.logic_began.take().unwrap_or(now);
        let dt_ms = st.last_begin.map_or(0.0, |prev| began.duration_since(prev).as_secs_f32() * 1000.0);
        st.last_begin = Some(began);

        let allocs_now = memory::allocation_count();
        let allocs_delta = u32::try_from(allocs_now.saturating_sub(st.allocs_at_begin)).unwrap_or(u32::MAX);
        let covers_total = nikgob_md3e::covers::total_uploads();
        let cover_delta = u16::try_from(covers_total.saturating_sub(st.cover_uploads_prev)).unwrap_or(u16::MAX);
        st.cover_uploads_prev = covers_total;

        // Read top `prof` scopes without heap allocation.
        st.top_scopes_len = nikgob_md3e::prof::peek_top(&mut st.top_scopes);
        if !frames_csv_active {
            nikgob_md3e::prof::clear();
        }

        let sample = FrameSample {
            at_s: began.duration_since(st.started).as_secs_f64(),
            dt_ms,
            // Initial estimate before eframe fills `cpu_usage` on next frame.
            cpu_total_ms: st.logic_ms_cur + ui_ms,
            logic_ms: st.logic_ms_cur,
            ui_ms,
            lock_wait_us: st.lock_wait_us_cur,
            lock_wait_max_us: st.lock_wait_max_us_cur,
            tessellate_ms: 0.0,
            gl_paint_ms: 0.0,
            gl_swap_ms: 0.0,
            pacer_sleep_ms: 0.0,
            allocs: allocs_delta,
            shapes: 0,
            vertices: 0,
            triangles: 0,
            textures_set: 0,
            cover_uploads: cover_delta,
            texture_bytes: 0,
            cause_file: st.cause_file_cur,
            cause_line: st.cause_line_cur,
            continuous: dt_ms > 0.0 && dt_ms < IDLE_GAP_MS,
        };
        let write_idx = st.head;
        st.ring[write_idx] = sample;
        st.head = (st.head + 1) % RING_LEN;
        if st.len < RING_LEN {
            st.len += 1;
        }
        st.prev_idx = Some(write_idx);
        st.session_frames += 1;

        st.sample_system_if_due(now);

        let mut close_clicked = false;
        let mut copy_clicked = false;
        let mut reset_clicked = false;

        paint_overlay(
            ctx,
            st,
            refresh_hz,
            unsynced,
            now,
            &mut close_clicked,
            &mut copy_clicked,
            &mut reset_clicked,
        );

        if copy_clicked {
            let atlas = ctx.fonts(|f| f.font_image_size());
            let json = build_json_snapshot(st, refresh_hz, atlas);
            ctx.copy_text(json);
            st.copied_until = Some(now + COPY_FEEDBACK);
        }
        if reset_clicked {
            st.reset_hitches();
        }
        if st.poll_1hz_idle && !close_clicked {
            ctx.request_repaint_after(SYS_SAMPLE_INTERVAL);
        }
        if close_clicked {
            self.set_open(false);
        }
    }

    /// Records the pacer's sleep duration so it is subtracted from `cpu_usage`.
    pub fn record_sleep(&mut self, slept: Duration) {
        let Some(st) = self.state.as_deref_mut() else { return };
        if let Some(idx) = st.prev_idx {
            st.ring[idx].pacer_sleep_ms = slept.as_secs_f32() * 1000.0;
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_overlay(
    ctx: &egui::Context,
    st: &mut HudState,
    refresh_hz: Option<f64>,
    unsynced: bool,
    now: Instant,
    close_clicked: &mut bool,
    copy_clicked: &mut bool,
    reset_clicked: &mut bool,
) {
    let summary = st.summarize();
    let covers_mem = nikgob_md3e::covers::memory();
    let atlas = ctx.fonts(|f| f.font_image_size());
    let theme = nikgob_md3e::Theme::get(ctx);
    let s = theme.scheme;

    let bg = s.surface_container_highest.gamma_multiply(0.92);
    let border = Stroke::new(1.0, s.outline_variant);
    let text_main = s.on_surface;
    let text_dim = s.on_surface_variant;
    let ok_col = s.primary;
    let warn_col = Color32::from_rgb(245, 158, 11);
    let bad_col = s.error;

    let full = ctx.content_rect();
    let card_w = if st.compact { 268.0 } else { 336.0 };
    let est_h = if st.compact {
        32.0
    } else if st.expanded_scopes {
        336.0
    } else {
        258.0
    };
    let anchor = match st.corner {
        HudCorner::TopRight => pos2((full.right() - card_w - 12.0).max(full.left() + 8.0), full.top() + 44.0),
        HudCorner::TopLeft => pos2(full.left() + 12.0, full.top() + 44.0),
        HudCorner::BottomRight => pos2(
            (full.right() - card_w - 12.0).max(full.left() + 8.0),
            (full.bottom() - est_h - 16.0).max(full.top() + 44.0),
        ),
    };

    let mono_sm = FontId::monospace(11.0);
    let mono_xs = FontId::monospace(10.0);

    egui::Area::new(Id::new("nikgob-perf-hud"))
        .order(Order::Debug)
        .fixed_pos(anchor)
        .interactable(true)
        .fade_in(false)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(bg)
                .stroke(border)
                .corner_radius(CornerRadius::same(if st.compact { 14 } else { 16 }))
                .inner_margin(egui::Margin::symmetric(10, if st.compact { 5 } else { 8 }))
                .show(ui, |ui| {
                    ui.set_width(card_w - 20.0);
                    ui.spacing_mut().item_spacing = vec2(6.0, 4.0);

                    if st.compact {
                        ui.horizontal(|ui| {
                            let dot_col = frame_color(summary.p95_ms, ok_col, warn_col, bad_col);
                            let (r, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 3.5, dot_col);
                            ui.label(
                                egui::RichText::new(format!(
                                    "{:.0}fps · p95 {:.1}ms · {:.1}% · {:.0}M",
                                    summary.fps, summary.p95_ms, st.sys.cpu_pct_total, st.sys.rss_mb
                                ))
                                .font(mono_sm.clone())
                                .color(text_main),
                            );
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if mini_btn(ui, "×", text_dim, mono_sm.clone()).clicked() {
                                    *close_clicked = true;
                                }
                                if mini_btn(ui, "▾", text_dim, mono_sm.clone()).clicked() {
                                    st.compact = false;
                                }
                            });
                        });
                        return;
                    }

                    // Header row
                    ui.horizontal(|ui| {
                        let hz_str = match refresh_hz {
                            Some(hz) if unsynced => format!("Perf · {:.0}Hz*", hz),
                            Some(hz) => format!("Perf · {:.0}Hz", hz),
                            None => "Perf HUD".to_owned(),
                        };
                        ui.label(egui::RichText::new(hz_str).font(mono_sm.clone()).strong().color(text_main));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if mini_btn(ui, "×", text_dim, mono_sm.clone()).on_hover_text("Закрыть (Ctrl+Shift+F12)").clicked() {
                                *close_clicked = true;
                            }
                            if mini_btn(ui, "▴", text_dim, mono_sm.clone()).on_hover_text("Свернуть").clicked() {
                                st.compact = true;
                            }
                            let copied = st.copied_until.is_some_and(|u| now < u);
                            let copy_label = if copied { "OK" } else { "JSON" };
                            let copy_col = if copied { ok_col } else { text_main };
                            if mini_btn(ui, copy_label, copy_col, mono_xs.clone()).on_hover_text("Копировать JSON").clicked() {
                                *copy_clicked = true;
                            }
                            if mini_btn(ui, "↺", text_dim, mono_sm.clone()).on_hover_text("Сбросить счётчики").clicked() {
                                *reset_clicked = true;
                            }
                            let poll_col = if st.poll_1hz_idle { ok_col } else { text_dim };
                            if mini_btn(ui, "1Hz", poll_col, mono_xs.clone())
                                .on_hover_text("Обновлять CPU/RSS в простое (1 Гц)")
                                .clicked()
                            {
                                st.poll_1hz_idle = !st.poll_1hz_idle;
                            }
                            if mini_btn(ui, st.corner.label(), text_dim, mono_xs.clone()).on_hover_text("Сменить угол").clicked() {
                                st.corner = st.corner.next();
                            }
                        });
                    });

                    // 240-frame sparkline
                    let spark_h = 52.0;
                    let (spark_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), spark_h), Sense::hover());
                    paint_sparkline(ui.painter(), spark_rect, st, summary.max_ms, s.surface_container_low, ok_col, warn_col, bad_col, text_dim);

                    // Percentiles & FPS
                    ui.label(
                        egui::RichText::new(format!(
                            "FPS {:>3.0} ({:>3.0} rep/s)  p50 {:4.1} p95 {:4.1} p99 {:4.1} max {:4.1} ms",
                            summary.fps,
                            summary.repaints_per_sec,
                            summary.p50_ms,
                            summary.p95_ms,
                            summary.p99_ms,
                            summary.max_ms,
                        ))
                        .font(mono_xs.clone())
                        .color(text_main),
                    );

                    // Hitches
                    let hitch_col = if summary.hitches_16_7ms > 0 {
                        bad_col
                    } else if summary.hitches_8_3ms > 0 {
                        warn_col
                    } else {
                        text_dim
                    };
                    ui.label(
                        egui::RichText::new(format!(
                            "Hitches (240f/sess): >8.3ms {}/{} · >16.7ms {}/{}",
                            summary.hitches_8_3ms,
                            st.session_hitches_8_3ms,
                            summary.hitches_16_7ms,
                            st.session_hitches_16_7ms,
                        ))
                        .font(mono_xs.clone())
                        .color(hitch_col),
                    );

                    // Stage breakdown bar
                    let (bar_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), Sense::hover());
                    paint_stage_bar(ui.painter(), bar_rect, &summary, s.surface_container_low, ok_col, s.tertiary, warn_col, bad_col, s.secondary);
                    ui.label(
                        egui::RichText::new(format!(
                            "log {:.2} ui {:.2} tess {:.2} gl {:.2} swp {:.2}ms · lock {}µs (max {}µs)",
                            summary.avg_logic_ms,
                            summary.avg_ui_ms,
                            summary.avg_tess_ms,
                            summary.avg_gl_paint_ms,
                            summary.avg_gl_swap_ms,
                            summary.avg_lock_us,
                            summary.max_lock_us,
                        ))
                        .font(mono_xs.clone())
                        .color(text_dim),
                    );

                    // GPU / Textures / Geometry
                    ui.label(
                        egui::RichText::new(format!(
                            "GPU: {:.1}k vtx · {} shp · Tex {}/s (cov {}/s) · Atlas {}×{}",
                            summary.avg_vertices as f32 / 1000.0,
                            summary.avg_shapes,
                            summary.textures_per_sec,
                            summary.cover_uploads_per_sec,
                            atlas[0],
                            atlas[1],
                        ))
                        .font(mono_xs.clone())
                        .color(text_dim),
                    );

                    // Process 1 Hz CPU% & Memory
                    ui.label(
                        egui::RichText::new(format!(
                            "Sys: CPU {:4.1}% ({:3.0}% 1c) · RSS {:.0}M (Rust {:.0}M) · Cov {:.0}/{:.0}M · {} alc/f",
                            st.sys.cpu_pct_total,
                            st.sys.cpu_pct_1core,
                            st.sys.rss_mb,
                            st.sys.rust_live_mb,
                            bytes_to_mb(covers_mem.textures as u64),
                            bytes_to_mb(covers_mem.budget as u64),
                            summary.avg_allocs,
                        ))
                        .font(mono_xs.clone())
                        .color(text_dim),
                    );

                    // Repaint cause + collapsible scopes toggle
                    ui.horizontal(|ui| {
                        let cause = short_cause(st.cause_file_cur, st.cause_line_cur);
                        ui.label(egui::RichText::new(format!("Wake: {cause}")).font(mono_xs.clone()).color(text_dim));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            let label = if st.expanded_scopes { "Scopes ▾" } else { "Scopes ▸" };
                            if mini_btn(ui, label, text_dim, mono_xs.clone()).clicked() {
                                st.expanded_scopes = !st.expanded_scopes;
                            }
                        });
                    });

                    if st.expanded_scopes {
                        ui.separator();
                        if st.top_scopes_len == 0 {
                            ui.label(egui::RichText::new("No active scopes").font(mono_xs.clone()).color(text_dim));
                        } else {
                            for &(name, ms) in &st.top_scopes[..st.top_scopes_len.min(6)] {
                                ui.label(
                                    egui::RichText::new(format!("  {name:<16} {ms:6.2} ms"))
                                        .font(mono_xs.clone())
                                        .color(text_main),
                                );
                            }
                        }
                    }
                });
        });
}

fn mini_btn(ui: &mut egui::Ui, text: &str, color: Color32, font: FontId) -> egui::Response {
    ui.add(
        egui::Button::new(egui::RichText::new(text).font(font).color(color))
            .frame(false)
            .min_size(Vec2::new(16.0, 18.0)),
    )
}

fn frame_color(ms: f32, ok: Color32, warn: Color32, bad: Color32) -> Color32 {
    if ms > HITCH_60HZ_MS {
        bad
    } else if ms > HITCH_120HZ_MS {
        warn
    } else {
        ok
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_sparkline(
    painter: &egui::Painter,
    rect: egui::Rect,
    st: &HudState,
    ring_max_ms: f32,
    bg: Color32,
    ok: Color32,
    warn: Color32,
    bad: Color32,
    label_col: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(6), bg);
    let ceiling = ring_max_ms.clamp(20.0, 50.0);
    let y_of = |ms: f32| rect.bottom() - (ms / ceiling).clamp(0.0, 1.0) * rect.height();

    // Reference budget lines: 8.33 ms (120 Hz) and 16.67 ms (60 Hz).
    let y120 = y_of(HITCH_120HZ_MS);
    let y60 = y_of(HITCH_60HZ_MS);
    painter.line_segment(
        [pos2(rect.left(), y120), pos2(rect.right(), y120)],
        Stroke::new(1.0, warn.gamma_multiply(0.35)),
    );
    painter.line_segment(
        [pos2(rect.left(), y60), pos2(rect.right(), y60)],
        Stroke::new(1.0, bad.gamma_multiply(0.45)),
    );

    if st.len > 0 {
        let bar_w = rect.width() / RING_LEN as f32;
        let offset = RING_LEN - st.len;
        for i in 0..st.len {
            let sample = st.ordered_sample(i);
            let ms = sample.cpu_total_ms.max(0.0);
            let x0 = rect.left() + (offset + i) as f32 * bar_w;
            let x1 = (x0 + bar_w.max(1.0)).min(rect.right());
            let y0 = y_of(ms);
            let bar_rect = egui::Rect::from_min_max(pos2(x0, y0), pos2(x1, rect.bottom()));
            painter.rect_filled(bar_rect, 0.0, frame_color(ms, ok, warn, bad));
        }
    }

    painter.text(
        pos2(rect.left() + 3.0, y60 - 1.0),
        Align2::LEFT_BOTTOM,
        "16.7",
        FontId::monospace(8.5),
        label_col.gamma_multiply(0.8),
    );
    painter.text(
        pos2(rect.left() + 3.0, y120 - 1.0),
        Align2::LEFT_BOTTOM,
        "8.3",
        FontId::monospace(8.5),
        label_col.gamma_multiply(0.8),
    );
    painter.rect_stroke(rect, CornerRadius::same(6), Stroke::new(0.5, label_col.gamma_multiply(0.25)), StrokeKind::Inside);
}

#[allow(clippy::too_many_arguments)]
fn paint_stage_bar(
    painter: &egui::Painter,
    rect: egui::Rect,
    s: &WindowSummary,
    bg: Color32,
    c_logic: Color32,
    c_ui: Color32,
    c_tess: Color32,
    c_gl: Color32,
    c_swap: Color32,
) {
    painter.rect_filled(rect, CornerRadius::same(3), bg);
    let total = (s.avg_logic_ms + s.avg_ui_ms + s.avg_tess_ms + s.avg_gl_paint_ms + s.avg_gl_swap_ms).max(0.001);
    let mut x = rect.left();
    for (part, col) in [
        (s.avg_logic_ms, c_logic),
        (s.avg_ui_ms, c_ui),
        (s.avg_tess_ms, c_tess),
        (s.avg_gl_paint_ms, c_gl),
        (s.avg_gl_swap_ms, c_swap),
    ] {
        let w = (part / total) * rect.width();
        if w > 0.2 {
            let seg = egui::Rect::from_min_max(pos2(x, rect.top()), pos2((x + w).min(rect.right()), rect.bottom()));
            painter.rect_filled(seg, 0.0, col);
            x += w;
        }
    }
}

fn short_cause(file: &'static str, line: u32) -> String {
    if file.is_empty() {
        return "idle".to_owned();
    }
    let norm = file.replace('\\', "/");
    let mut parts: Vec<&str> = norm.rsplit('/').take(2).collect();
    parts.reverse();
    format!("{}:{line}", parts.join("/"))
}

fn bytes_to_mb(bytes: u64) -> f32 {
    bytes as f32 / (1024.0 * 1024.0)
}

/// Computes rolling statistics over `len` valid entries in `ring` using stack
/// scratch arrays (zero heap allocations).
pub fn summarize_ring(ring: &[FrameSample; RING_LEN], head: usize, len: usize) -> WindowSummary {
    if len == 0 {
        return WindowSummary::default();
    }
    let start = if len == RING_LEN { head } else { 0 };
    let mut cpu_buf = [0.0f32; RING_LEN];
    let mut lock_buf = [0u32; RING_LEN];

    let mut sum_logic = 0.0f64;
    let mut sum_ui = 0.0f64;
    let mut sum_tess = 0.0f64;
    let mut sum_gl = 0.0f64;
    let mut sum_swap = 0.0f64;
    let mut sum_lock = 0u64;
    let mut max_lock = 0u32;
    let mut sum_shapes = 0u64;
    let mut sum_verts = 0u64;
    let mut sum_tris = 0u64;
    let mut sum_allocs = 0u64;
    let mut hitches_8_3 = 0u32;
    let mut hitches_16_7 = 0u32;

    let mut cont_dt_sum = 0.0f64;
    let mut cont_count = 0usize;

    let newest = ring[(start + len - 1) % RING_LEN];
    let mut repaints_1s = 0u32;
    let mut tex_1s = 0u32;
    let mut cov_1s = 0u32;
    let mut tex_bytes_1s = 0u64;

    for i in 0..len {
        let s = ring[(start + i) % RING_LEN];
        cpu_buf[i] = s.cpu_total_ms;
        lock_buf[i] = s.lock_wait_us;
        sum_logic += f64::from(s.logic_ms);
        sum_ui += f64::from(s.ui_ms);
        sum_tess += f64::from(s.tessellate_ms);
        sum_gl += f64::from(s.gl_paint_ms);
        sum_swap += f64::from(s.gl_swap_ms);
        sum_lock += u64::from(s.lock_wait_us);
        max_lock = max_lock.max(s.lock_wait_max_us);
        sum_shapes += u64::from(s.shapes);
        sum_verts += u64::from(s.vertices);
        sum_tris += u64::from(s.triangles);
        sum_allocs += u64::from(s.allocs);
        if s.cpu_total_ms > HITCH_120HZ_MS {
            hitches_8_3 += 1;
        }
        if s.cpu_total_ms > HITCH_60HZ_MS {
            hitches_16_7 += 1;
        }
        if s.continuous {
            cont_dt_sum += f64::from(s.dt_ms);
            cont_count += 1;
        }
        if newest.at_s - s.at_s <= 1.0 {
            repaints_1s += 1;
            tex_1s = tex_1s.saturating_add(u32::from(s.textures_set));
            cov_1s = cov_1s.saturating_add(u32::from(s.cover_uploads));
            tex_bytes_1s = tex_bytes_1s.saturating_add(u64::from(s.texture_bytes));
        }
    }

    let cpu_slice = &mut cpu_buf[..len];
    cpu_slice.sort_by(f32::total_cmp);
    let lock_slice = &mut lock_buf[..len];
    lock_slice.sort_unstable();

    let n = len as f64;
    let fps = if cont_count > 0 && cont_dt_sum > 0.0 {
        (cont_count as f64 * 1000.0 / cont_dt_sum) as f32
    } else {
        repaints_1s as f32
    };

    WindowSummary {
        count: len,
        fps,
        repaints_per_sec: repaints_1s as f32,
        p50_ms: quantile_f32(cpu_slice, 0.50),
        p95_ms: quantile_f32(cpu_slice, 0.95),
        p99_ms: quantile_f32(cpu_slice, 0.99),
        max_ms: cpu_slice[len - 1],
        avg_logic_ms: (sum_logic / n) as f32,
        avg_ui_ms: (sum_ui / n) as f32,
        avg_tess_ms: (sum_tess / n) as f32,
        avg_gl_paint_ms: (sum_gl / n) as f32,
        avg_gl_swap_ms: (sum_swap / n) as f32,
        avg_lock_us: (sum_lock / len as u64) as u32,
        p95_lock_us: lock_slice[((len - 1) as f32 * 0.95).round() as usize],
        max_lock_us: max_lock,
        hitches_8_3ms: hitches_8_3,
        hitches_16_7ms: hitches_16_7,
        avg_shapes: (sum_shapes / len as u64) as u32,
        avg_vertices: (sum_verts / len as u64) as u32,
        avg_triangles: (sum_tris / len as u64) as u32,
        avg_allocs: (sum_allocs / len as u64) as u32,
        textures_per_sec: tex_1s,
        cover_uploads_per_sec: cov_1s,
        texture_kib_per_sec: u32::try_from(tex_bytes_1s / 1024).unwrap_or(u32::MAX),
    }
}

fn quantile_f32(sorted: &[f32], q: f32) -> f32 {
    if sorted.is_empty() {
        return 0.0;
    }
    let at = q.clamp(0.0, 1.0) * (sorted.len() - 1) as f32;
    let lo = at.floor() as usize;
    let hi = at.ceil() as usize;
    sorted[lo] + (sorted[hi] - sorted[lo]) * (at - lo as f32)
}

fn build_json_snapshot(st: &HudState, refresh_hz: Option<f64>, atlas: [usize; 2]) -> String {
    let s = st.summarize();
    let cov = nikgob_md3e::covers::memory();
    let scopes: Vec<serde_json::Value> = st.top_scopes[..st.top_scopes_len]
        .iter()
        .map(|&(name, ms)| serde_json::json!([name, (ms * 100.0).round() / 100.0]))
        .collect();
    let last_cause = st
        .latest_sample()
        .map(|f| short_cause(f.cause_file, f.cause_line))
        .unwrap_or_else(|| "idle".to_owned());
    let val = serde_json::json!({
        "app_version": env!("CARGO_PKG_VERSION"),
        "refresh_hz": refresh_hz,
        "window_frames": s.count,
        "fps": (s.fps * 10.0).round() / 10.0,
        "repaints_per_sec": s.repaints_per_sec,
        "cpu_frame_ms": {
            "p50": round2(s.p50_ms),
            "p95": round2(s.p95_ms),
            "p99": round2(s.p99_ms),
            "max": round2(s.max_ms),
        },
        "stages_avg_ms": {
            "logic": round2(s.avg_logic_ms),
            "ui": round2(s.avg_ui_ms),
            "tessellate": round2(s.avg_tess_ms),
            "gl_paint": round2(s.avg_gl_paint_ms),
            "gl_swap": round2(s.avg_gl_swap_ms),
        },
        "state_lock_wait_us": {
            "avg": s.avg_lock_us,
            "p95": s.p95_lock_us,
            "max": s.max_lock_us,
        },
        "hitches_240f": {
            "over_8_33ms": s.hitches_8_3ms,
            "over_16_67ms": s.hitches_16_7ms,
        },
        "hitches_session": {
            "frames": st.session_frames,
            "over_8_33ms": st.session_hitches_8_3ms,
            "over_16_67ms": st.session_hitches_16_7ms,
        },
        "geometry_avg": {
            "shapes": s.avg_shapes,
            "vertices": s.avg_vertices,
            "triangles": s.avg_triangles,
        },
        "textures": {
            "uploads_per_sec": s.textures_per_sec,
            "cover_uploads_per_sec": s.cover_uploads_per_sec,
            "upload_kib_per_sec": s.texture_kib_per_sec,
            "covers_mb": round2(bytes_to_mb(cov.textures as u64)),
            "covers_budget_mb": round2(bytes_to_mb(cov.budget as u64)),
            "atlas_px": atlas,
        },
        "allocs_per_frame_avg": s.avg_allocs,
        "last_repaint_cause": last_cause,
        "process_1hz": {
            "cpu_pct_total": round2(st.sys.cpu_pct_total),
            "cpu_pct_1core": round2(st.sys.cpu_pct_1core),
            "cores": st.sys.cores,
            "rss_mb": round2(st.sys.rss_mb),
            "private_mb": round2(st.sys.private_mb),
            "rust_live_mb": round2(st.sys.rust_live_mb),
        },
        "top_scopes_ms": scopes,
    });
    serde_json::to_string_pretty(&val).unwrap_or_default()
}

fn round2(x: f32) -> f64 {
    (f64::from(x) * 100.0).round() / 100.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_hud_holds_no_state_and_disables_timings_on_close() {
        let mut hud = PerfHud::default();
        assert!(!hud.is_open());
        assert!(hud.state.is_none());
        // Calling hooks while closed is a pure no-op.
        hud.record_lock_wait(Duration::from_micros(50));
        hud.record_sleep(Duration::from_millis(5));
        assert!(hud.state.is_none());

        hud.toggle();
        assert!(hud.is_open());
        assert!(hud.state.is_some());
        assert!(eframe::frame_timings::enabled());

        hud.toggle();
        assert!(!hud.is_open());
        assert!(hud.state.is_none());
        assert!(!eframe::frame_timings::enabled());
    }

    #[test]
    fn ring_summary_computes_exact_percentiles_and_hitches_with_wraparound() {
        let mut ring = [FrameSample::default(); RING_LEN];
        // Write 300 frames into a 240-slot ring (wraps 60 slots).
        let mut head = 0usize;
        let mut len = 0usize;
        for i in 0..300u32 {
            let ms = if i == 299 {
                20.0
            } else if i >= 295 {
                10.0
            } else {
                2.0
            };
            ring[head] = FrameSample {
                at_s: f64::from(i) * (1.0 / 120.0),
                dt_ms: 8.333,
                cpu_total_ms: ms,
                lock_wait_us: 15,
                lock_wait_max_us: 30,
                continuous: true,
                textures_set: u16::from(i >= 290),
                cover_uploads: u16::from(i >= 295),
                ..Default::default()
            };
            head = (head + 1) % RING_LEN;
            if len < RING_LEN {
                len += 1;
            }
        }
        let s = summarize_ring(&ring, head, len);
        assert_eq!(s.count, RING_LEN);
        assert!((s.p50_ms - 2.0).abs() < 0.01);
        assert!((s.max_ms - 20.0).abs() < 0.01);
        assert_eq!(s.hitches_8_3ms, 5);
        assert_eq!(s.hitches_16_7ms, 1);
        assert_eq!(s.textures_per_sec, 10);
        assert_eq!(s.cover_uploads_per_sec, 5);
        assert!((s.fps - 120.0).abs() < 1.0);
    }

    #[test]
    fn json_snapshot_parses_cleanly() {
        let st = HudState::new();
        let text = build_json_snapshot(&st, Some(144.0), [2048, 1024]);
        let parsed: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(parsed["refresh_hz"], 144.0);
        assert_eq!(parsed["textures"]["atlas_px"][0], 2048);
    }
}
