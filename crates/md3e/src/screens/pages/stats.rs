//! Listening statistics screen (`Route::Stats`).

use egui::{Align, Color32, CornerRadius, FontId, Layout, Rect, Sense, Stroke, Ui, pos2, vec2};
use nikgob_core::i18n;
use nikgob_view::{
    Command, Cover, QueueOrigin, Route, StatsAlbumRow, StatsArtistRow, StatsDay, StatsPeriod, StatsTrackRow, StatsView,
    ViewState,
};

use super::{PageState, fmt_size, widgets, settings_help::SettingId};
use crate::{
    Icon, Theme, TypeRole,
    components::{Button, Card, ConnectedGroup, IconButton, LoadingIndicator, Size, Style, TooltipExt as _, anim},
    screens::common,
    tokens::shape,
};

/// How long a click/tap peek stays visible on a chart bar before smoothly fading away.
const PEEK_HOLD_S: f64 = 1.0;
const PEEK_FADE_S: f64 = 0.35;
const PEEK_TOTAL_S: f64 = PEEK_HOLD_S + PEEK_FADE_S;

/// Formats an integer with narrow non-breaking spaces every 3 digits (`2 672`).
fn fmt_num(n: u32) -> String {
    let s = n.to_string();
    let len = s.len();
    if len <= 3 {
        return s;
    }
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in s.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push('\u{202F}');
        }
        out.push(ch);
    }
    out
}

/// Allocates a fixed-width column with explicit `top_down(Align::LEFT)` layout.
/// Always use this inside `ui.horizontal_top` so child cards stack vertically
/// instead of inheriting horizontal layout.
fn col<R>(ui: &mut Ui, width: f32, add_contents: impl FnOnce(&mut Ui) -> R) -> R {
    ui.allocate_ui_with_layout(vec2(width, 0.0), Layout::top_down(Align::LEFT), |ui| {
        ui.set_min_width(width);
        ui.set_max_width(width);
        add_contents(ui)
    })
    .inner
}

pub fn show(ui: &mut Ui, state: &ViewState, pages: &mut PageState, out: &mut Vec<Command>) -> Option<Route> {
    let st = &state.stats;
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;

    // Trigger initial load once if the page opened without a load in flight.
    // Debounce in egui temp state so 60 FPS frames don't spam `LoadStats`
    // before the runtime has processed the first command and set `loading`.
    let req_id = egui::Id::new("stats_initial_load_req_t");
    if st.loaded || st.loading {
        ui.ctx().data_mut(|d| d.remove::<f64>(req_id));
    } else {
        let now = ui.input(|i| i.time);
        let remaining = ui.ctx().data(|d| d.get_temp::<f64>(req_id)).and_then(|t| {
            let elapsed = now - t;
            (0.0..5.0).contains(&elapsed).then_some(5.0 - elapsed)
        });
        if let Some(wait_s) = remaining {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(wait_s.max(0.1)));
        } else {
            ui.ctx().data_mut(|d| d.insert_temp(req_id, now));
            out.push(Command::LoadStats(st.period));
        }
    }

    // Header row: title + subtitle on left, refresh button on far right.
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(TypeRole::HeadlineMedium.style().rich(t.title, s.on_surface));
            ui.label(TypeRole::BodySmall.style().rich(t.subtitle, s.on_surface_variant));
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if ui
                .add(
                    IconButton::new(Icon::Refresh)
                        .tooltip(t.refresh)
                        .enabled(!st.loading)
                        .id_salt("stats-refresh"),
                )
                .clicked()
            {
                out.push(Command::LoadStats(st.period));
            }
        });
    });

    ui.add_space(10.0);
    period_selector(ui, st.period, out);
    ui.add_space(16.0);

    if !st.loaded {
        ui.add_space(64.0);
        ui.vertical_centered(|ui| ui.add(LoadingIndicator::new()));
        return None;
    }

    let mut nav = None;

    // 1. KPI Summary Grid (4 cards in a row on wide screens, 2×2 on narrow).
    kpi_grid(ui, st);
    ui.add_space(16.0);

    // 2. Empty listening state banner (library health still shown below).
    if st.plays == 0 {
        Card::filled().id_salt("stats-empty").show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.vertical_centered(|ui| {
                ui.add_space(16.0);
                ui.add(Icon::Equalizer.widget(false, s.on_surface_variant, 40.0));
                ui.add_space(8.0);
                ui.label(TypeRole::TitleMedium.style().rich(t.empty_title, s.on_surface));
                ui.add_space(4.0);
                ui.label(TypeRole::BodyMedium.style().rich_para(t.empty_body, s.on_surface_variant));
                ui.add_space(12.0);
                if ui
                    .add(
                        Button::new(t.empty_import_hint)
                            .icon(Icon::UploadFile)
                            .style(Style::Tonal)
                            .size(Size::S)
                            .id_salt("stats-open-import"),
                    )
                    .clicked()
                {
                    pages.open_setting(SettingId::ImportFiles);
                }
                ui.add_space(12.0);
            });
        });
        ui.add_space(16.0);
    } else {
        // 3. Charts row: Daily Activity + 24-Hour Rhythm.
        let avail = ui.available_width();
        if avail >= 760.0 {
            let gap = 12.0;
            let left_w = ((avail - gap) * 0.56).floor();
            let right_w = (avail - gap - left_w).max(220.0);
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = gap;
                col(ui, left_w, |ui| activity_card(ui, st.period, &st.timeline));
                col(ui, right_w, |ui| hourly_card(ui, st));
            });
        } else {
            activity_card(ui, st.period, &st.timeline);
            ui.add_space(12.0);
            hourly_card(ui, st);
        }
        ui.add_space(16.0);

        // 4. Top Artists & Top Albums side-by-side.
        if !st.top_artists.is_empty() || !st.top_albums.is_empty() {
            if avail >= 760.0 && !st.top_artists.is_empty() && !st.top_albums.is_empty() {
                let gap = 12.0;
                let col_w = ((avail - gap) * 0.5).floor();
                ui.horizontal_top(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    let a_nav = col(ui, col_w, |ui| top_artists_card(ui, &st.top_artists));
                    let b_nav = col(ui, col_w, |ui| top_albums_card(ui, &st.top_albums));
                    nav = a_nav.or(b_nav).or(nav.take());
                });
            } else {
                if !st.top_artists.is_empty() {
                    nav = top_artists_card(ui, &st.top_artists).or(nav.take());
                    ui.add_space(12.0);
                }
                if !st.top_albums.is_empty() {
                    nav = top_albums_card(ui, &st.top_albums).or(nav.take());
                }
            }
            ui.add_space(16.0);
        }

        // 5. Top Tracks.
        if !st.top_tracks.is_empty() {
            tracks_card(ui, "stats-top-tracks", t.section_tracks, None, &st.top_tracks, out);
            ui.add_space(16.0);
        }
    }

    // 6. Forgotten Gems (shown even if selected recent window has 0 plays).
    if !st.forgotten_gems.is_empty() {
        tracks_card(
            ui,
            "stats-forgotten",
            t.section_forgotten,
            Some(t.forgotten_subtitle),
            &st.forgotten_gems,
            out,
        );
        ui.add_space(16.0);
    }

    // 7. Bottom Row: Listening Contexts + Library Health & Formats.
    let avail = ui.available_width();
    if avail >= 760.0 && !st.by_context.is_empty() {
        let gap = 12.0;
        let left_w = ((avail - gap) * 0.40).floor();
        let right_w = (avail - gap - left_w).max(220.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            col(ui, left_w, |ui| contexts_card(ui, &st.by_context));
            col(ui, right_w, |ui| library_health_card(ui, st));
        });
    } else {
        if !st.by_context.is_empty() {
            contexts_card(ui, &st.by_context);
            ui.add_space(12.0);
        }
        library_health_card(ui, st);
    }

    nav
}

fn period_selector(ui: &mut Ui, current: StatsPeriod, out: &mut Vec<Command>) {
    let t = i18n::stats();
    let labels = [t.period_week, t.period_month, t.period_year, t.period_all];
    let avail = ui.available_width();
    let gap = 2.0;
    let natural_w: f32 = labels
        .iter()
        .map(|l| Button::new(*l).size(Size::S).natural_width(ui))
        .sum::<f32>()
        + gap * (labels.len().saturating_sub(1) as f32);

    if natural_w <= avail + 0.5 {
        if let Some(i) = ConnectedGroup::new("stats-period", &labels).show(ui, current.index()) {
            let next = StatsPeriod::from_index(i);
            if next != current {
                out.push(Command::LoadStats(next));
            }
        }
        return;
    }

    // Compact segmented pills for 320-360 dp phone widths so all 4 periods fit cleanly.
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let n = labels.len();
    let style = TypeRole::LabelMedium.emphasized();
    let text_ws: Vec<f32> = labels
        .iter()
        .map(|l| crate::typography::layout(ui.painter(), style.job(*l, s.on_surface)).size().x)
        .collect();
    let min_pad_x = 8.0;
    let min_total: f32 = text_ws.iter().map(|w| w + min_pad_x * 2.0).sum::<f32>() + gap * (n.saturating_sub(1) as f32);
    let extra_each = ((avail - min_total).max(0.0)) / (n as f32);
    let widths: Vec<f32> = text_ws.iter().map(|w| (w + min_pad_x * 2.0 + extra_each).floor()).collect();
    let row_h = 36.0;
    let selected = current.index();
    let mut picked = None;

    let mut draw_pills = |ui: &mut Ui| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (i, label) in labels.iter().enumerate() {
                let sel = i == selected;
                let (rect, resp) = ui.allocate_exact_size(vec2(widths[i], row_h), Sense::click());
                let l = if i == 0 || sel { shape::FULL } else { 8.0 };
                let r = if i + 1 == n || sel { shape::FULL } else { 8.0 };
                let radii = crate::components::Radii::sides(l, r);
                let (bg, fg) = if sel {
                    (s.secondary_container, s.on_secondary_container)
                } else {
                    (s.surface_container_high, s.on_surface_variant)
                };
                crate::components::paint::container(ui.painter(), rect, radii, bg, Stroke::NONE);
                let press_k = anim::fraction(
                    ui.ctx(),
                    ui.id().with(("stats-period-pill", i)),
                    if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 },
                    theme.motion.fast_effects,
                );
                if press_k > 0.001 {
                    crate::components::paint::state_layer(ui.painter(), rect, radii, fg, press_k);
                }
                let g = crate::typography::layout(ui.painter(), style.job(*label, fg));
                let pos = rect.center() - g.size() * 0.5;
                ui.painter().with_clip_rect(rect).galley(pos, g, fg);
                if resp.clicked() && !sel {
                    picked = Some(i);
                }
            }
        });
    };

    if min_total > avail + 0.5 {
        crate::horizontal_scroll(ui, "stats-period-scroll").show(ui, draw_pills);
    } else {
        draw_pills(ui);
    }

    if let Some(i) = picked {
        let next = StatsPeriod::from_index(i);
        if next != current {
            out.push(Command::LoadStats(next));
        }
    }
}

fn kpi_grid(ui: &mut Ui, st: &StatsView) {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;

    let listened_val = i18n::stats::fmt_duration(st.listened_ms);
    let listened_sub = st
        .completion_pct()
        .map(|p| format!("{p}% {}", t.completion_rate))
        .unwrap_or_else(|| "—".to_owned());

    let plays_val = fmt_num(st.plays);
    let plays_sub = format!("{} · {}", fmt_num(st.completes), fmt_num(st.skips));
    let plays_sub_full = match i18n::locale() {
        i18n::Locale::Ru => format!("{} до конца · {} проп.", fmt_num(st.completes), fmt_num(st.skips)),
        i18n::Locale::En => format!("{} full · {} skipped", fmt_num(st.completes), fmt_num(st.skips)),
    };
    let _ = plays_sub;

    let days_val = fmt_num(st.active_days);
    let days_sub = if st.best_streak > 0 {
        format!("{}: {} · {}: {}", t.streak_current, st.current_streak, t.streak_best, st.best_streak)
    } else {
        "—".to_owned()
    };

    let unique_val = fmt_num(st.distinct_tracks);
    let unique_sub = format!("{} {}", fmt_num(st.health.tracks), t.lib_tracks.to_lowercase());

    let cards = [
        ("kpi-time", Icon::HourglassEmpty, t.kpi_listened, listened_val, listened_sub, s.primary_container, s.on_primary_container),
        ("kpi-plays", Icon::PlayArrow, t.kpi_plays, plays_val, plays_sub_full, s.secondary_container, s.on_secondary_container),
        ("kpi-days", Icon::Equalizer, t.kpi_active_days, days_val, days_sub, s.tertiary_container, s.on_tertiary_container),
        ("kpi-tracks", Icon::MusicNote, t.kpi_unique_tracks, unique_val, unique_sub, s.surface_container_high, s.on_surface),
    ];

    let avail = ui.available_width();
    let gap = if crate::is_phone(ui.ctx()) && avail < 360.0 { 8.0 } else { 12.0 };
    let cols = if avail >= 720.0 { 4 } else { 2 };
    let col_w = ((avail - gap * (cols as f32 - 1.0)) / cols as f32).floor().max(120.0);

    for (row_idx, chunk) in cards.chunks(cols).enumerate() {
        if row_idx > 0 {
            ui.add_space(10.0);
        }
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for (salt, icon, title, value, sub, badge_bg, badge_fg) in chunk {
                col(ui, col_w, |ui| {
                    Card::filled().id_salt(*salt).show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            let (badge_rect, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
                            ui.painter().rect_filled(badge_rect, CornerRadius::same(10), *badge_bg);
                            icon.widget(true, *badge_fg, 18.0)
                                .paint_at(ui, Rect::from_center_size(badge_rect.center(), vec2(18.0, 18.0)));
                            common::label(ui, title, TypeRole::LabelLarge, s.on_surface_variant);
                        });
                        ui.add_space(12.0);
                        common::label(ui, value, TypeRole::HeadlineMedium, s.on_surface);
                        ui.add_space(4.0);
                        common::label(ui, sub, TypeRole::BodySmall, s.on_surface_variant);
                    });
                });
            }
        });
    }
}

/// Paints an instant floating callout pill near `bar_rect` (clamped inside `bounds`),
/// avoiding standard tooltip lag and sliding cleanly beside very tall bars so the
/// highlighted bar stays clearly visible.
fn paint_chart_callout(ui: &Ui, bounds: Rect, bar_rect: Rect, title: &str, detail: &str, alpha: f32) {
    let alpha = alpha.clamp(0.0, 1.0);
    if alpha <= 0.01 {
        return;
    }
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let painter = ui.painter();
    let (bg_base, fg_base, border_base) = crate::glass::surface::tooltip(&theme)
        .unwrap_or((s.inverse_surface, s.inverse_on_surface, Stroke::new(1.0, s.outline_variant.gamma_multiply(0.35))));
    let fg = fg_base.gamma_multiply(alpha);
    let fg_sub = fg_base.gamma_multiply(0.86 * alpha);
    let bg = bg_base.gamma_multiply(alpha);
    let border = Stroke::new(border_base.width, border_base.color.gamma_multiply(alpha));
    let title_g = crate::typography::layout(painter, TypeRole::LabelMedium.emphasized().job(title, fg));
    let detail_g = crate::typography::layout(painter, TypeRole::BodySmall.style().job(detail, fg_sub));
    let pad_x = 10.0;
    let pad_y = 6.0;
    let gap = 2.0;
    let w = title_g.size().x.max(detail_g.size().x) + pad_x * 2.0;
    let h = title_g.size().y + gap + detail_g.size().y + pad_y * 2.0;
    let min_x = bounds.left();
    let max_x = (bounds.right() - w).max(min_x);
    let (x, y) = if bar_rect.top() - h - 8.0 >= bounds.top() {
        ((bar_rect.center().x - w * 0.5).clamp(min_x, max_x), bar_rect.top() - h - 8.0)
    } else {
        // Tall bar: place cleanly beside it on whichever side has more room.
        let space_left = bar_rect.left() - bounds.left();
        let space_right = bounds.right() - bar_rect.right();
        let x = if space_left >= space_right {
            (bar_rect.left() - w - 8.0).clamp(min_x, max_x)
        } else {
            (bar_rect.right() + 8.0).clamp(min_x, max_x)
        };
        (x, bounds.top() + 4.0)
    };
    let box_rect = Rect::from_min_size(pos2(x, y), vec2(w, h));
    painter.rect_filled(box_rect, CornerRadius::same(8), bg);
    if border.width > 0.0 && border.color.a() > 0 {
        painter.rect_stroke(
            box_rect,
            CornerRadius::same(8),
            border,
            egui::StrokeKind::Inside,
        );
    }
    painter.galley(pos2(box_rect.left() + pad_x, box_rect.top() + pad_y), title_g, fg);
    painter.galley(
        pos2(box_rect.left() + pad_x, box_rect.bottom() - pad_y - detail_g.size().y),
        detail_g,
        fg_sub,
    );
}

/// Evaluates an active timed tap-peek `(bar_idx, clicked_at)` and returns its
/// `(index, opacity 0..=1)` while requesting repaints only until it fades out.
fn peek_alpha(ctx: &egui::Context, peek: &mut Option<(usize, f64)>, len: usize) -> Option<(usize, f32)> {
    let (idx, t0) = (*peek)?;
    if idx >= len {
        *peek = None;
        return None;
    }
    let age = (anim::now(ctx) - t0).max(0.0);
    if age >= PEEK_TOTAL_S {
        *peek = None;
        return None;
    }
    ctx.request_repaint();
    let alpha = if age <= PEEK_HOLD_S {
        1.0
    } else {
        (1.0 - (age - PEEK_HOLD_S) / PEEK_FADE_S).clamp(0.0, 1.0) as f32
    };
    Some((idx, alpha))
}

fn activity_card(ui: &mut Ui, period: StatsPeriod, timeline: &[StatsDay]) {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let heading = match period {
        StatsPeriod::Week | StatsPeriod::Month => t.section_activity,
        StatsPeriod::Year => t.section_activity_months,
        StatsPeriod::AllTime => {
            if timeline.first().is_some_and(|d| d.tooltip_date.contains('–')) {
                t.section_activity_weeks
            } else if timeline.first().is_some_and(|d| d.tooltip_date.contains('.')) {
                t.section_activity
            } else {
                t.section_activity_months
            }
        }
    };
    let peek_id = egui::Id::new(("stats-activity-peek", period));
    let mut peek = ui.ctx().data(|d| d.get_temp::<Option<(usize, f64)>>(peek_id)).flatten();
    let active_peek = peek_alpha(ui.ctx(), &mut peek, timeline.len());

    Card::filled().id_salt("stats-activity-card").show(ui, |ui| {
        ui.set_width(ui.available_width());
        let max_val = timeline.iter().map(|d| d.plays).max().unwrap_or(0);
        ui.horizontal(|ui| {
            ui.label(TypeRole::TitleMedium.style().rich(heading, s.on_surface));
            if max_val > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let pill = format!("max {}", fmt_num(max_val));
                    ui.label(TypeRole::LabelMedium.style().rich(pill, s.on_surface_variant));
                });
            }
        });
        ui.add_space(12.0);

        if timeline.is_empty() {
            ui.label(TypeRole::BodySmall.style().rich("—", s.on_surface_variant));
            return;
        }

        let max_plays = max_val.max(1);
        let chart_h = 156.0;
        let label_h = 22.0;
        let width = ui.available_width().max(160.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, chart_h + label_h), Sense::click());
        let plot = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.max.y - label_h));
        let painter = ui.painter();

        let guide = s.outline_variant.gamma_multiply(0.32);
        for frac in [0.0, 0.5, 1.0] {
            let y = plot.bottom() - plot.height() * frac;
            painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, guide));
        }

        let n = timeline.len();
        let slot_w = plot.width() / n as f32;
        let gap = (slot_w * 0.24).clamp(2.0, 12.0);
        let bar_w = (slot_w - gap).clamp(3.0, 44.0);
        let pointer = resp.hover_pos();
        let mut hovered_idx = None;
        let mut bar_rects: Vec<Rect> = Vec::with_capacity(n);
        let step = if n <= 12 { 1 } else { (n / 6).max(2) };

        for (i, d) in timeline.iter().enumerate() {
            let x0 = plot.left() + i as f32 * slot_w + (slot_w - bar_w) * 0.5;
            let hit = Rect::from_min_max(
                pos2(plot.left() + i as f32 * slot_w, plot.top()),
                pos2(plot.left() + (i + 1) as f32 * slot_w, rect.bottom()),
            );
            let is_hov = pointer.is_some_and(|p| hit.contains(p));
            if is_hov {
                hovered_idx = Some(i);
            }
            let peek_k = active_peek.filter(|(pi, _)| *pi == i).map(|(_, a)| a).unwrap_or(0.0);
            let focus_k = if is_hov { 1.0 } else { peek_k };

            if focus_k > 0.01 {
                painter.rect_filled(
                    Rect::from_min_max(pos2(hit.left(), plot.top()), pos2(hit.right(), plot.bottom())),
                    CornerRadius::same(6),
                    s.primary.gamma_multiply(0.09 * focus_k),
                );
            }

            let frac = d.plays as f32 / max_plays as f32;
            let bar_h = if d.plays == 0 {
                3.0
            } else {
                (plot.height() * frac).max(6.0)
            };
            let bar_rect = Rect::from_min_max(pos2(x0, plot.bottom() - bar_h), pos2(x0 + bar_w, plot.bottom()));
            bar_rects.push(bar_rect);
            let radius = (bar_w * 0.45).min(7.0).round() as u8;
            let corners = CornerRadius { nw: radius, ne: radius, sw: 2, se: 2 };
            let fill = if d.plays == 0 {
                crate::lerp_color(s.surface_container_highest, s.outline, focus_k)
            } else {
                crate::lerp_color(s.primary, s.tertiary, focus_k)
            };
            painter.rect_filled(bar_rect, corners, fill);

            if i % step == 0 || i + 1 == n || focus_k > 0.25 {
                painter.text(
                    pos2(x0 + bar_w * 0.5, plot.bottom() + 12.0),
                    egui::Align2::CENTER_CENTER,
                    &d.label,
                    FontId::proportional(11.0),
                    crate::lerp_color(s.on_surface_variant, s.on_surface, focus_k),
                );
            }
        }

        if resp.clicked() {
            if let Some(i) = hovered_idx {
                peek = Some((i, anim::now(ui.ctx())));
                ui.ctx().request_repaint();
            }
        }
        ui.ctx().data_mut(|d| d.insert_temp(peek_id, peek));

        let callout = hovered_idx.map(|i| (i, 1.0)).or(active_peek);
        if let Some((i, alpha)) = callout {
            let d = &timeline[i];
            let detail = format!(
                "{} · {}",
                i18n::stats::fmt_plays(d.plays),
                i18n::stats::fmt_duration(d.listened_ms),
            );
            paint_chart_callout(ui, plot, bar_rects[i], &d.tooltip_date, &detail, alpha);
        }
    });
}

fn hourly_card(ui: &mut Ui, st: &StatsView) {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let peek_id = egui::Id::new(("stats-hours-peek", st.period));
    let mut peek = ui.ctx().data(|d| d.get_temp::<Option<(usize, f64)>>(peek_id)).flatten();
    let active_peek = peek_alpha(ui.ctx(), &mut peek, 24);

    Card::filled().id_salt("stats-hours-card").show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.label(TypeRole::TitleMedium.style().rich(t.section_hours, s.on_surface));
            if let Some((h, _)) = st.peak_hour() {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let pill_text = format!("{}: {:02}:00", t.peak_hour, h);
                    ui.label(TypeRole::LabelMedium.style().rich(pill_text, s.primary));
                });
            }
        });
        ui.add_space(12.0);

        let max_h = st.by_hour.iter().copied().max().unwrap_or(0).max(1);
        let peak_h = st.peak_hour().map(|(h, _)| h);
        let chart_h = 156.0;
        let label_h = 22.0;
        let width = ui.available_width().max(160.0);
        let (rect, resp) = ui.allocate_exact_size(vec2(width, chart_h + label_h), Sense::click());
        let plot = Rect::from_min_max(rect.min, pos2(rect.max.x, rect.max.y - label_h));
        let painter = ui.painter();

        let guide = s.outline_variant.gamma_multiply(0.32);
        for frac in [0.0, 0.5, 1.0] {
            let y = plot.bottom() - plot.height() * frac;
            painter.line_segment([pos2(plot.left(), y), pos2(plot.right(), y)], Stroke::new(1.0, guide));
        }

        let slot_w = plot.width() / 24.0;
        let gap = (slot_w * 0.24).clamp(1.5, 5.0);
        let bar_w = (slot_w - gap).max(3.0);
        let pointer = resp.hover_pos();
        let mut hovered_h = None;
        let mut bar_rects: Vec<Rect> = Vec::with_capacity(24);

        for (h, &plays) in st.by_hour.iter().enumerate() {
            let x0 = plot.left() + h as f32 * slot_w + (slot_w - bar_w) * 0.5;
            let hit = Rect::from_min_max(
                pos2(plot.left() + h as f32 * slot_w, plot.top()),
                pos2(plot.left() + (h + 1) as f32 * slot_w, rect.bottom()),
            );
            let is_hov = pointer.is_some_and(|p| hit.contains(p));
            if is_hov {
                hovered_h = Some(h);
            }
            let peek_k = active_peek.filter(|(ph, _)| *ph == h).map(|(_, a)| a).unwrap_or(0.0);
            let focus_k = if is_hov { 1.0 } else { peek_k };

            if focus_k > 0.01 {
                painter.rect_filled(
                    Rect::from_min_max(pos2(hit.left(), plot.top()), pos2(hit.right(), plot.bottom())),
                    CornerRadius::same(4),
                    s.secondary.gamma_multiply(0.11 * focus_k),
                );
            }

            let frac = plays as f32 / max_h as f32;
            let bar_h = if plays == 0 {
                3.0
            } else {
                (plot.height() * frac).max(6.0)
            };
            let bar_rect = Rect::from_min_max(pos2(x0, plot.bottom() - bar_h), pos2(x0 + bar_w, plot.bottom()));
            bar_rects.push(bar_rect);
            let radius = (bar_w * 0.45).min(6.0).round() as u8;
            let corners = CornerRadius { nw: radius, ne: radius, sw: 2, se: 2 };
            let fill = if plays == 0 {
                crate::lerp_color(s.surface_container_highest, s.outline, focus_k)
            } else if peak_h == Some(h) {
                s.tertiary
            } else {
                crate::lerp_color(s.secondary, s.tertiary, focus_k)
            };
            painter.rect_filled(bar_rect, corners, fill);

            if matches!(h, 0 | 4 | 8 | 12 | 16 | 20 | 23) || focus_k > 0.25 {
                painter.text(
                    pos2(x0 + bar_w * 0.5, plot.bottom() + 12.0),
                    egui::Align2::CENTER_CENTER,
                    format!("{h:02}"),
                    FontId::proportional(11.0),
                    crate::lerp_color(s.on_surface_variant, s.on_surface, focus_k),
                );
            }
        }

        if resp.clicked() {
            if let Some(h) = hovered_h {
                peek = Some((h, anim::now(ui.ctx())));
                ui.ctx().request_repaint();
            }
        }
        ui.ctx().data_mut(|d| d.insert_temp(peek_id, peek));

        let callout = hovered_h.map(|h| (h, 1.0)).or(active_peek);
        if let Some((h, alpha)) = callout {
            let range = format!("{h:02}:00 – {h:02}:59");
            let detail = i18n::stats::fmt_plays(st.by_hour[h]);
            paint_chart_callout(ui, plot, bar_rects[h], &range, &detail, alpha);
        }
    });
}

fn top_artists_card(ui: &mut Ui, artists: &[StatsArtistRow]) -> Option<Route> {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let max_plays = artists.first().map_or(1, |a| a.plays.max(1));
    let mut nav = None;

    Card::filled().id_salt("stats-artists-card").show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(TypeRole::TitleMedium.style().rich(t.section_artists, s.on_surface));
        ui.add_space(10.0);

        for (i, a) in artists.iter().enumerate() {
            let row_h = 52.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            if resp.hovered() && a.id.is_some() {
                ui.painter().rect_filled(rect, CornerRadius::same(12), s.on_surface.gamma_multiply(0.06));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked()
                && let Some(id) = a.id
            {
                nav = Some(Route::Artist(id));
            }

            ui.painter().text(
                pos2(rect.left() + 14.0, rect.center().y),
                egui::Align2::CENTER_CENTER,
                format!("{}", i + 1),
                TypeRole::LabelLarge.font_id(),
                s.on_surface_variant,
            );

            let avatar_rect = Rect::from_center_size(pos2(rect.left() + 48.0, rect.center().y), vec2(38.0, 38.0));
            // The artist's portrait, or the initials in the role and shape
            // its name picks (as in Библиотека), never a generic person.
            let photo = a.photo.as_ref().map(Cover::uri);
            widgets::artist_face(ui, &a.name, photo.as_deref(), avatar_rect);

            let text_left = rect.left() + 78.0;
            let count_w = 52.0;
            let bar_right = (rect.right() - count_w - 8.0).max(text_left + 40.0);
            let name_rect = Rect::from_min_max(pos2(text_left, rect.top() + 8.0), pos2(bar_right, rect.top() + 28.0));
            let mut nui = ui.new_child(egui::UiBuilder::new().max_rect(name_rect).id_salt(("st-art", i)));
            common::label(&mut nui, &a.name, TypeRole::BodyLarge, s.on_surface);

            let bar_track = Rect::from_min_max(pos2(text_left, rect.bottom() - 13.0), pos2(bar_right, rect.bottom() - 7.0));
            ui.painter().rect_filled(bar_track, CornerRadius::same(3), s.on_surface.gamma_multiply(0.10));
            let frac = (a.plays as f32 / max_plays as f32).clamp(0.04, 1.0);
            let bar_fill = Rect::from_min_max(bar_track.min, pos2(bar_track.left() + bar_track.width() * frac, bar_track.max.y));
            ui.painter().rect_filled(bar_fill, CornerRadius::same(3), s.primary);

            ui.painter().text(
                pos2(rect.right() - 8.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                fmt_num(a.plays),
                TypeRole::LabelLarge.font_id(),
                s.on_surface_variant,
            );
        }
    });

    nav
}

fn top_albums_card(ui: &mut Ui, albums: &[StatsAlbumRow]) -> Option<Route> {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let max_plays = albums.first().map_or(1, |a| a.plays.max(1));
    let mut nav = None;

    Card::filled().id_salt("stats-albums-card").show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(TypeRole::TitleMedium.style().rich(t.section_albums, s.on_surface));
        ui.add_space(10.0);

        for (i, a) in albums.iter().enumerate() {
            let row_h = 52.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(12), s.on_surface.gamma_multiply(0.06));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            if resp.clicked() {
                nav = Some(Route::Release(a.id));
            }

            ui.painter().text(
                pos2(rect.left() + 14.0, rect.center().y),
                egui::Align2::CENTER_CENTER,
                format!("{}", i + 1),
                TypeRole::LabelLarge.font_id(),
                s.on_surface_variant,
            );

            let cover_rect = Rect::from_center_size(pos2(rect.left() + 48.0, rect.center().y), vec2(40.0, 40.0));
            common::cover(ui, a.cover.as_ref(), cover_rect, 8.0);

            let text_left = rect.left() + 78.0;
            let count_w = 52.0;
            let bar_right = (rect.right() - count_w - 8.0).max(text_left + 40.0);

            let title_rect = Rect::from_min_max(pos2(text_left, rect.top() + 4.0), pos2(bar_right, rect.top() + 22.0));
            let mut tui = ui.new_child(egui::UiBuilder::new().max_rect(title_rect).id_salt(("st-alb-t", i)));
            common::label(&mut tui, &a.title, TypeRole::BodyMedium, s.on_surface);

            let artist_rect = Rect::from_min_max(pos2(text_left, rect.top() + 21.0), pos2(bar_right, rect.top() + 36.0));
            let mut aui = ui.new_child(egui::UiBuilder::new().max_rect(artist_rect).id_salt(("st-alb-a", i)));
            common::label(&mut aui, &a.artist, TypeRole::BodySmall, s.on_surface_variant);

            let bar_track = Rect::from_min_max(pos2(text_left, rect.bottom() - 9.0), pos2(bar_right, rect.bottom() - 4.0));
            ui.painter().rect_filled(bar_track, CornerRadius::same(2), s.on_surface.gamma_multiply(0.10));
            let frac = (a.plays as f32 / max_plays as f32).clamp(0.04, 1.0);
            let bar_fill = Rect::from_min_max(bar_track.min, pos2(bar_track.left() + bar_track.width() * frac, bar_track.max.y));
            ui.painter().rect_filled(bar_fill, CornerRadius::same(2), s.secondary);

            ui.painter().text(
                pos2(rect.right() - 8.0, rect.center().y),
                egui::Align2::RIGHT_CENTER,
                fmt_num(a.plays),
                TypeRole::LabelLarge.font_id(),
                s.on_surface_variant,
            );
        }
    });

    nav
}

fn tracks_card(
    ui: &mut Ui,
    salt: &str,
    title: &str,
    subtitle: Option<&str>,
    rows: &[StatsTrackRow],
    out: &mut Vec<Command>,
) {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let ids: Vec<_> = rows.iter().map(|r| r.track.id).collect();

    Card::filled().id_salt(salt).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(TypeRole::TitleMedium.style().rich(title, s.on_surface));
                if let Some(sub) = subtitle {
                    ui.label(TypeRole::BodySmall.style().rich(sub, s.on_surface_variant));
                }
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui
                    .add(
                        Button::new(t.play_all)
                            .icon(Icon::PlayArrow)
                            .style(Style::Tonal)
                            .size(Size::S)
                            .id_salt((salt, "play-all")),
                    )
                    .clicked()
                {
                    out.push(Command::PlayAll { tracks: ids.clone(), context: QueueOrigin::Library });
                }
            });
        });
        ui.add_space(10.0);

        let phone = crate::is_phone(ui.ctx());
        for (i, r) in rows.iter().enumerate() {
            let row_h = 52.0;
            let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), row_h), Sense::click());
            let play_slot = Rect::from_min_max(rect.min, pos2(rect.left() + 34.0, rect.max.y));
            if resp.hovered() {
                ui.painter().rect_filled(rect, CornerRadius::same(12), s.on_surface.gamma_multiply(0.06));
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let play_icon_click = resp.clicked()
                && !resp.double_clicked()
                && resp.interact_pointer_pos().is_some_and(|p| play_slot.contains(p));
            let activated = if phone {
                resp.clicked()
            } else {
                resp.double_clicked() || play_icon_click
            };
            if activated {
                out.push(Command::PlayTracks {
                    tracks: ids.clone(),
                    start: i,
                    context: QueueOrigin::Library,
                });
            }

            let rank_center = pos2(rect.left() + 16.0, rect.center().y);
            if resp.hovered() {
                Icon::PlayArrow
                    .widget(true, s.primary, 18.0)
                    .paint_at(ui, Rect::from_center_size(rank_center, vec2(18.0, 18.0)));
            } else {
                ui.painter().text(
                    rank_center,
                    egui::Align2::CENTER_CENTER,
                    format!("{}", i + 1),
                    TypeRole::LabelLarge.font_id(),
                    s.on_surface_variant,
                );
            }

            let cover_rect = Rect::from_center_size(pos2(rect.left() + 50.0, rect.center().y), vec2(40.0, 40.0));
            common::cover(ui, r.track.cover.as_ref(), cover_rect, 8.0);

            let dur = r.track.duration.map(common::fmt_time).unwrap_or_default();
            let plays_str = if phone && rect.width() < 380.0 {
                format!("×{}", fmt_num(r.plays))
            } else {
                i18n::stats::fmt_plays(r.plays)
            };
            let dur_g = (!dur.is_empty()).then(|| {
                ui.painter().layout_no_wrap(dur, TypeRole::BodySmall.font_id(), s.on_surface_variant)
            });
            let plays_g = ui.painter().layout_no_wrap(plays_str, TypeRole::LabelMedium.font_id(), s.primary);
            let dur_right = rect.right() - 8.0;
            let dur_slot = dur_g.as_ref().map_or(0.0, |g| g.size().x + 12.0);
            let plays_right = dur_right - dur_slot;
            let right_meta_w = 8.0 + dur_slot + plays_g.size().x + 12.0;

            let text_left = rect.left() + 80.0;
            let text_right = (rect.right() - right_meta_w).max(text_left + 48.0);

            let title_rect = Rect::from_min_max(pos2(text_left, rect.top() + 7.0), pos2(text_right, rect.top() + 26.0));
            let mut tui = ui.new_child(egui::UiBuilder::new().max_rect(title_rect).id_salt((salt, "t", i)));
            common::label(&mut tui, &r.track.title, TypeRole::BodyLarge, s.on_surface);

            let sub_line = match &r.track.album {
                Some(alb) if !alb.is_empty() => format!("{} · {alb}", r.track.artist),
                _ => r.track.artist.clone(),
            };
            let sub_rect = Rect::from_min_max(pos2(text_left, rect.top() + 26.0), pos2(text_right, rect.bottom() - 5.0));
            let mut sui = ui.new_child(egui::UiBuilder::new().max_rect(sub_rect).id_salt((salt, "a", i)));
            common::label(&mut sui, &sub_line, TypeRole::BodySmall, s.on_surface_variant);

            ui.painter().galley(
                pos2(plays_right - plays_g.size().x, rect.center().y - plays_g.size().y * 0.5),
                plays_g,
                s.primary,
            );
            if let Some(dg) = dur_g {
                ui.painter().galley(
                    pos2(dur_right - dg.size().x, rect.center().y - dg.size().y * 0.5),
                    dg,
                    s.on_surface_variant,
                );
            }
        }
    });
}

fn contexts_card(ui: &mut Ui, contexts: &[(String, u32)]) {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let total: u32 = contexts.iter().map(|(_, n)| *n).sum::<u32>().max(1);

    Card::filled().id_salt("stats-contexts-card").show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(TypeRole::TitleMedium.style().rich(t.section_contexts, s.on_surface));
        ui.add_space(12.0);

        for (key, count) in contexts.iter().take(6) {
            let pct = ((*count as f32 / total as f32) * 100.0).round() as u32;
            let label = i18n::stats::context_label(key);
            ui.horizontal(|ui| {
                ui.label(TypeRole::BodyMedium.style().rich(label, s.on_surface));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(TypeRole::LabelMedium.style().rich(format!("{pct}% ({})", fmt_num(*count)), s.on_surface_variant));
                });
            });
            ui.add_space(2.0);
            let (bar_rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
            ui.painter().rect_filled(bar_rect, CornerRadius::same(4), s.on_surface.gamma_multiply(0.10));
            let frac = (*count as f32 / total as f32).clamp(0.02, 1.0);
            let fill = Rect::from_min_max(bar_rect.min, pos2(bar_rect.left() + bar_rect.width() * frac, bar_rect.max.y));
            ui.painter().rect_filled(fill, CornerRadius::same(4), s.primary);
            ui.add_space(8.0);
        }
    });
}

fn library_health_card(ui: &mut Ui, st: &StatsView) {
    let t = i18n::stats();
    let s = Theme::get(ui.ctx()).scheme;
    let h = &st.health;

    Card::filled().id_salt("stats-library-card").show(ui, |ui| {
        let inner_w = ui.available_width();
        ui.set_width(inner_w);
        ui.horizontal(|ui| {
            ui.label(TypeRole::TitleMedium.style().rich(t.section_library, s.on_surface));
            if h.local_bytes > 0 {
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let meta = format!("{} · {}", fmt_size(h.local_bytes), i18n::stats::fmt_duration(h.local_ms));
                    ui.label(TypeRole::LabelMedium.style().rich(meta, s.on_surface_variant));
                });
            }
        });
        ui.add_space(12.0);

        let mut pills: Vec<(&str, String)> = vec![
            (t.lib_tracks, fmt_num(h.tracks)),
            (t.lib_local, fmt_num(h.local_tracks)),
            (t.lib_albums, fmt_num(h.albums)),
            (t.lib_artists, fmt_num(h.artists)),
            (t.lib_playlists, fmt_num(h.playlists)),
            (t.lib_liked, fmt_num(h.liked_tracks)),
        ];
        if h.masters > 0 {
            pills.push((t.lib_masters, format!("{} ({})", fmt_num(h.masters), fmt_size(h.masters_bytes))));
        }
        if h.without_synced_lyrics > 0 {
            pills.push((t.lib_no_lyrics, fmt_num(h.without_synced_lyrics)));
        }
        if h.fake_lossless > 0 {
            pills.push((t.lib_fakes, fmt_num(h.fake_lossless)));
        }

        // Fixed-column grid prevents frames from overflowing horizontally and stretching the card.
        let pill_cols = if inner_w >= 540.0 { 3 } else { 2 };
        let pill_gap = 8.0;
        let pill_w = ((inner_w - pill_gap * (pill_cols as f32 - 1.0)) / pill_cols as f32).floor().max(110.0);
        for (ri, chunk) in pills.chunks(pill_cols).enumerate() {
            if ri > 0 {
                ui.add_space(8.0);
            }
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = pill_gap;
                for (k, v) in chunk {
                    col(ui, pill_w, |ui| {
                        egui::Frame::new()
                            .fill(s.surface_container_high)
                            .corner_radius(CornerRadius::same(shape::MEDIUM as u8))
                            .inner_margin(egui::Margin::symmetric(10, 7))
                            .show(ui, |ui| {
                                ui.set_width((pill_w - 20.0).max(40.0));
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    ui.label(TypeRole::LabelLarge.style().rich(v, s.on_surface));
                                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                        common::label(ui, k, TypeRole::LabelSmall, s.on_surface_variant);
                                    });
                                });
                            });
                    });
                }
            });
        }

        if !h.formats.is_empty() {
            ui.add_space(14.0);
            let total_files: u32 = h.formats.iter().map(|f| f.files).sum::<u32>().max(1);
            let palette: [Color32; 6] = [
                s.primary,
                s.tertiary,
                s.primary_container,
                s.secondary,
                s.secondary_container,
                s.outline,
            ];
            let (bar_rect, bar_resp) = ui.allocate_exact_size(vec2(inner_w, 12.0), Sense::hover());
            ui.painter().rect_filled(bar_rect, CornerRadius::same(6), s.on_surface.gamma_multiply(0.10));
            let seg_gap = if h.formats.len() > 1 { 3.0 } else { 0.0 };
            let usable_w = (bar_rect.width() - seg_gap * (h.formats.len().saturating_sub(1)) as f32).max(1.0);
            let mut x = bar_rect.left();
            let pointer = bar_resp.hover_pos();
            let mut hovered_fmt = None;
            for (i, f) in h.formats.iter().enumerate() {
                let w = (usable_w * (f.files as f32 / total_files as f32)).max(6.0);
                let x1 = if i + 1 == h.formats.len() {
                    bar_rect.right()
                } else {
                    (x + w).min(bar_rect.right())
                };
                if x1 > x {
                    let seg = Rect::from_min_max(pos2(x, bar_rect.top()), pos2(x1, bar_rect.bottom()));
                    if pointer.is_some_and(|p| seg.contains(p)) {
                        hovered_fmt = Some(i);
                    }
                    ui.painter().rect_filled(seg, CornerRadius::same(5), palette[i % palette.len()]);
                }
                x = x1 + seg_gap;
            }
            if let Some(i) = hovered_fmt {
                let f = &h.formats[i];
                let pct = ((f.files as f32 / total_files as f32) * 100.0).round() as u32;
                let tip = format!(
                    "{}: {} ({pct}%) · {}",
                    i18n::stats::format_label(&f.group),
                    fmt_num(f.files),
                    fmt_size(f.bytes),
                );
                bar_resp.md3_tooltip(&tip, None);
            }
            ui.add_space(10.0);
            ui.horizontal_wrapped(|ui| {
                ui.set_max_width(inner_w);
                ui.spacing_mut().item_spacing = vec2(14.0, 6.0);
                for (i, f) in h.formats.iter().enumerate() {
                    let color = palette[i % palette.len()];
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        let (dot, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
                        ui.painter().circle_filled(dot.center(), 4.0, color);
                        let label = format!(
                            "{} · {} ({})",
                            i18n::stats::format_label(&f.group),
                            fmt_num(f.files),
                            fmt_size(f.bytes),
                        );
                        ui.label(TypeRole::BodySmall.style().rich(label, s.on_surface_variant));
                    });
                }
            });
        }

        // Coverage breakdown bars below formats: gives meaningful library health
        // context and visually balances height with «Откуда слушаешь» beside it.
        let mut coverage: Vec<(&str, f32, String, Color32)> = Vec::new();
        if h.tracks > 0 {
            let frac = (h.local_tracks as f32 / h.tracks as f32).clamp(0.0, 1.0);
            let pct = (frac * 100.0).round() as u32;
            coverage.push((
                t.cov_local,
                frac,
                format!("{pct}% ({} {} {})", fmt_num(h.local_tracks), t.cov_of, fmt_num(h.tracks)),
                s.primary,
            ));
        }
        if h.local_tracks > 0 {
            let with_lyrics = h.local_tracks.saturating_sub(h.without_synced_lyrics);
            let frac = (with_lyrics as f32 / h.local_tracks as f32).clamp(0.0, 1.0);
            let pct = (frac * 100.0).round() as u32;
            coverage.push((
                t.cov_lyrics,
                frac,
                format!("{pct}% ({} {} {})", fmt_num(with_lyrics), t.cov_of, fmt_num(h.local_tracks)),
                s.tertiary,
            ));
            if h.masters > 0 {
                let frac = (h.masters as f32 / h.local_tracks as f32).clamp(0.0, 1.0);
                let pct = (frac * 100.0).round() as u32;
                coverage.push((
                    t.cov_masters,
                    frac,
                    format!("{pct}% ({} · {})", fmt_num(h.masters), fmt_size(h.masters_bytes)),
                    s.secondary,
                ));
            } else if h.liked_tracks > 0 {
                let frac = (h.liked_tracks as f32 / h.tracks.max(1) as f32).clamp(0.0, 1.0);
                let pct = (frac * 100.0).round() as u32;
                coverage.push((
                    t.cov_liked,
                    frac,
                    format!("{pct}% ({})", fmt_num(h.liked_tracks)),
                    s.secondary,
                ));
            }
        }
        if !coverage.is_empty() {
            ui.add_space(12.0);
            let (div, _) = ui.allocate_exact_size(vec2(inner_w, 1.0), Sense::hover());
            ui.painter().line_segment(
                [pos2(div.left(), div.center().y), pos2(div.right(), div.center().y)],
                Stroke::new(1.0, s.outline_variant.gamma_multiply(0.35)),
            );
            ui.add_space(10.0);
            for (idx, (label, frac, right_txt, color)) in coverage.iter().enumerate() {
                if idx > 0 {
                    ui.add_space(8.0);
                }
                ui.horizontal(|ui| {
                    ui.label(TypeRole::BodySmall.style().rich(*label, s.on_surface));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        ui.label(TypeRole::LabelMedium.style().rich(right_txt, s.on_surface_variant));
                    });
                });
                ui.add_space(3.0);
                let (bar_rect, _) = ui.allocate_exact_size(vec2(inner_w, 6.0), Sense::hover());
                ui.painter().rect_filled(bar_rect, CornerRadius::same(3), s.on_surface.gamma_multiply(0.10));
                if *frac > 0.0 {
                    let fill = Rect::from_min_max(
                        bar_rect.min,
                        pos2(bar_rect.left() + bar_rect.width() * frac.clamp(0.02, 1.0), bar_rect.max.y),
                    );
                    ui.painter().rect_filled(fill, CornerRadius::same(3), *color);
                }
            }
        }
    });
}
