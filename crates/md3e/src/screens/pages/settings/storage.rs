//! Desktop storage usage and safe cache cleanup. The view owns all byte
//! arithmetic, including which karaoke recordings have to stay on disk.

use std::sync::Arc;

use egui::{
    Color32, Galley, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use nikgob_core::i18n::{self, Locale, StorageStrings};
use nikgob_view::{
    Command, DiskSpace, Prefs, StorageCleanup, StorageSummary, ViewState, allocate_bar_segments,
    free_in, size_in,
};

use super::super::{
    PageState,
    settings_help::{self, SettingId as Id},
};
use super::rows;
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, Card, IconButton, LoadingIndicator, Position, Size, Style, TooltipExt, anim, paint,
        paint::Radii,
    },
    tokens::{shape, spacing, state},
    typography,
};

const PAD: f32 = 16.0;
const TARGET: f32 = spacing::TARGET;
const GAP: f32 = 2.0;
const MIN_SEGMENT: f32 = 6.0;

pub(super) fn open_category(pages: &mut PageState, category: Id) {
    pages.open_setting(Id::Storage);
    pages.storage_target = Some(category);
    pages.settings_memory.storage_open = true;
}

struct Center {
    loc: Locale,
    st: &'static StorageStrings,
    theme: Theme,
    summary: StorageSummary,
    busy: bool,
}

pub(super) fn show(
    ui: &mut Ui,
    state: &ViewState,
    p: &Prefs,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::storage_in(loc);
    let summary = StorageSummary::compute(state, true);
    let now = anim::now(ui.ctx());
    let mem = &mut pages.settings_memory;
    let target = &mut pages.storage_target;
    if target.is_some() {
        mem.storage_open = true;
    }
    // The stream and karaoke commands can finish without ever publishing
    // "cleaning". Release the guard on their result or after a short timeout
    // if the runtime rejected a command or there was nothing left to clean.
    if let Some((sent, bytes)) = mem.storage_pending {
        let left = sent + 1.0 - now;
        if summary.cleaning
            || summary.refreshing
            || bytes != summary.total_reclaimable_bytes
            || left <= 0.0
        {
            mem.storage_pending = None;
        } else {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_secs_f64(left));
        }
    }
    let app_theme = Theme::get(ui.ctx());
    let center = Center {
        loc,
        st,
        theme: app_theme.with_glass(None),
        summary,
        busy: summary.cleaning || summary.refreshing || mem.storage_pending.is_some(),
    };
    // Keep the shared card and buttons Material even with a different shell style.
    Theme::set(ui.ctx(), center.theme);
    rows::group(ui, st.group_title);
    let _ = rows::item(ui, Id::Storage, |ui| {
        let full = rows::column_room(ui);
        ui.set_width(full);
        ui.spacing_mut().item_spacing.y = 0.0;
        let mut request = None;
        let top = ui.cursor().min;
        // Card has a fixed medium radius. Limit the large corner override
        // to the elevated background and its shadows, before any content.
        let layer = ui.layer_id();
        let start = ui
            .ctx()
            .graphics(|g| g.get(layer).map_or(0, |l| l.next_idx().0));
        Card::elevated()
            .width(full)
            .padding(PAD)
            .id_salt("storage-summary")
            .show(ui, |ui| {
                ui.ctx().graphics_mut(|g| {
                    let list = g.entry(layer);
                    for index in start..list.next_idx().0 {
                        list.mutate_shape(egui::layers::ShapeIdx(index), |clipped| {
                            if let egui::Shape::Rect(r) = &mut clipped.shape {
                                r.corner_radius = shape::corner(shape::LARGE, r.rect);
                            }
                        });
                    }
                });
                center.summary_card(ui, &state.downloads.storage.disks, &mut request);
            });
        let mut focus = Rect::from_min_max(top, pos2(top.x + full, ui.cursor().top()));
        if summary.known {
            let deep = rows::mode(ui.ctx()).deep;
            let categories = center.categories(state, p);
            if !deep {
                ui.add_space(8.0);
                let hint = if summary.total_reclaimable_bytes > 0 {
                    i18n::fmt_to_clear_in(loc, &size_in(loc, summary.total_reclaimable_bytes))
                } else {
                    categories.len().to_string()
                };
                if center.toggle(ui, mem.storage_open, &hint) {
                    mem.storage_open = !mem.storage_open;
                    *target = None;
                }
            }
            let key = ui.make_persistent_id("storage-reveal");
            let open = deep || mem.storage_open;
            if deep || target.is_some() || center.theme.reduced_motion {
                anim::snap_f32(ui.ctx(), key, if open { 1.0 } else { 0.0 });
            }
            let reveal = anim::fraction(
                ui.ctx(),
                key,
                if open { 1.0 } else { 0.0 },
                center.theme.motion.fast_spatial,
            )
            .clamp(0.0, 1.0);
            if reveal > 0.0 {
                ui.add_space(8.0 * reveal);
                if let Some(row) = center.breakdown(ui, categories, reveal, *target, &mut request) {
                    focus = row;
                }
            }
        }
        settings_help::report_control(ui.ctx(), focus);
        if let Some(command) = request
            && !center.busy
        {
            mem.storage_pending = Some((now, summary.total_reclaimable_bytes));
            out.push(command);
            ui.ctx().request_repaint();
        }
    });
    Theme::set(ui.ctx(), app_theme);
}

fn line(ui: &Ui, role: TypeRole, text: &str, color: Color32) -> Arc<Galley> {
    typography::layout_one_line(ui.painter(), text, role.style(), color, None)
}

fn paragraph(ui: &Ui, role: TypeRole, text: &str, color: Color32, width: f32) -> Arc<Galley> {
    typography::layout_bidi_paragraph(ui.painter(), text, role.style(), color, width, false)
}

impl Center {
    fn summary_card(&self, ui: &mut Ui, disks: &[DiskSpace], request: &mut Option<Command>) {
        let Self {
            loc,
            st,
            summary: sum,
            theme,
            busy,
        } = *self;
        let s = theme.scheme;
        let width = ui.available_width();
        let top = ui.cursor().min;
        let refresh = Rect::from_min_size(top + vec2(width - TARGET, 0.0), Vec2::splat(TARGET));
        if sum.refreshing && sum.known {
            ui.place(refresh, LoadingIndicator::new().size(20.0))
                .on_hover_text(st.updating);
        } else {
            let button = IconButton::new(Icon::Refresh)
                .tooltip(st.recalculate_tooltip)
                .colors(Style::Standard.colors(&s, None))
                .enabled(!busy)
                .id_salt("storage-refresh");
            if ui.place(refresh, button).clicked() {
                *request = Some(Command::RefreshStorage);
            }
        }

        let size = size_in(loc, sum.total_reclaimable_bytes);
        let mut clear = Button::new(i18n::fmt_clear_cta_in(loc, &size))
            .size(Size::S)
            .style(Style::Filled);
        let short = clear.natural_width(ui) > width;
        if short {
            clear = Button::new(st.clear_cache_btn).size(Size::S);
        }
        let button_w = clear.natural_width(ui);
        let note = line(ui, TypeRole::BodySmall, st.safe_note, s.on_surface_variant);
        let status = if sum.cleaning {
            st.clearing_cache
        } else if sum.total_bytes > 0 {
            st.cache_is_clear
        } else {
            st.nothing_to_clear
        };
        let status_w = line(ui, TypeRole::LabelLarge, status, s.on_surface_variant)
            .size()
            .x
            + 28.0;
        let action_w = if sum.total_reclaimable_bytes > 0 || sum.cleaning {
            button_w.max(note.size().x).max(status_w)
        } else {
            status_w
        };
        // At 600 dp and up the action sits between the numbers and Refresh.
        // Leave the left column enough room for the localized disk lines.
        let wide = sum.known && width + 2.0 * PAD >= 600.0 && width - TARGET - action_w >= 248.0;
        let head_w = width - TARGET - 8.0 - if wide { action_w + 16.0 } else { 0.0 };
        let mut header = ui.new_child(
            UiBuilder::new().max_rect(Rect::from_min_size(top, vec2(head_w.max(1.0), TARGET))),
        );
        header.spacing_mut().item_spacing.y = 2.0;
        header.label(
            TypeRole::LabelLarge
                .style()
                .rich(st.app_data, s.on_surface_variant),
        );
        if sum.known {
            header.label(
                TypeRole::HeadlineMedium
                    .emphasized()
                    .rich(size_in(loc, sum.total_bytes), s.on_surface),
            );
            for disk in disks {
                let total = (disk.total > 0).then(|| free_in(loc, disk.total));
                let text = i18n::fmt_storage_disk_in(
                    loc,
                    &disk.name,
                    &free_in(loc, disk.free),
                    total.as_deref(),
                );
                header.add(
                    egui::Label::new(
                        TypeRole::BodySmall
                            .style()
                            .rich_para(text, s.on_surface_variant),
                    )
                    .wrap(),
                );
            }
        } else {
            self.status(&mut header, st.calculating, true, false);
        }
        // Only stack the action below the legend when it cannot share the
        // header. Measure both columns before advancing to the full-width bar.
        let mut head_h = header.min_size().y.max(TARGET);
        if !wide {
            ui.allocate_space(vec2(width, head_h));
            ui.add_space(12.0);
            self.bar_and_legend(ui);
            if !sum.known {
                return;
            }
            ui.add_space(16.0);
        }
        let (action_top, room) = if wide {
            (pos2(refresh.left() - 8.0 - action_w, top.y), action_w)
        } else {
            (ui.cursor().min, width)
        };
        let mut footer = ui.new_child(
            UiBuilder::new()
                .id_salt("storage-footer")
                .max_rect(Rect::from_min_size(action_top, vec2(room, TARGET))),
        );
        footer.spacing_mut().item_spacing.y = 8.0;
        let show_clear = !sum.cleaning && sum.total_reclaimable_bytes > 0;
        let progress = anim::fraction(
            ui.ctx(),
            ui.make_persistent_id("storage-action"),
            if show_clear { 1.0 } else { 0.0 },
            theme.motion.fast_effects,
        )
        .clamp(0.0, 1.0);
        if !theme.reduced_motion {
            footer.multiply_opacity(0.5 + 0.5 * if show_clear { progress } else { 1.0 - progress });
        }
        if show_clear {
            if short {
                let hint = format!("{} {size}", st.free_up_prefix);
                footer.label(TypeRole::BodySmall.style().rich(hint, s.on_surface_variant));
            }
            let clear = clear
                .colors(Style::Filled.colors(&s, None))
                .enabled(!busy)
                .id_salt("storage-clear");
            let beside =
                !wide && width + 2.0 * PAD >= 520.0 && button_w + 16.0 + note.size().x <= room;
            let clicked = if beside {
                footer
                    .horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 16.0;
                        let response = ui.add(clear);
                        ui.label(
                            TypeRole::BodySmall
                                .style()
                                .rich(st.safe_note, s.on_surface_variant),
                        );
                        response.clicked()
                    })
                    .inner
            } else {
                let clicked = footer.add(clear).clicked();
                footer.add(
                    egui::Label::new(
                        TypeRole::BodySmall
                            .style()
                            .rich_para(st.safe_note, s.on_surface_variant),
                    )
                    .wrap(),
                );
                clicked
            };
            if clicked {
                *request = Some(Command::CleanStorage(StorageCleanup::AllCaches));
            }
        } else {
            self.status(&mut footer, status, sum.cleaning, wide);
        }
        if wide {
            head_h = head_h.max(footer.min_size().y);
            ui.allocate_space(vec2(width, head_h));
            ui.add_space(12.0);
            self.bar_and_legend(ui);
        } else {
            ui.advance_cursor_after_rect(footer.min_rect());
        }
    }

    fn status(&self, ui: &mut Ui, label: &str, loading: bool, match_target_height: bool) {
        let s = self.theme.scheme;
        let min_h = if match_target_height { TARGET } else { 24.0 };
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), min_h),
            egui::Layout::left_to_right(egui::Align::Center),
            |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if loading {
                    ui.add(LoadingIndicator::new().size(20.0));
                } else {
                    ui.add(Icon::Check.widget(false, s.primary, 20.0));
                }
                ui.label(
                    TypeRole::LabelLarge
                        .style()
                        .rich(label, s.on_surface_variant),
                );
            },
        );
    }
}

impl Center {
    fn bar_and_legend(&self, ui: &mut Ui) {
        let st = self.st;
        let s = self.theme.scheme;
        let sum = self.summary;
        let width = ui.available_width();
        let (_, track) = ui.allocate_space(vec2(width, 12.0));
        if !sum.known || sum.total_bytes == 0 {
            paint::container(
                ui.painter(),
                track,
                Radii::all(6.0),
                s.surface_container_highest,
                Stroke::NONE,
            );
            return;
        }
        let bytes = [
            sum.music_bytes,
            sum.models_bytes,
            sum.db_logs_bytes,
            sum.cache_segment_bytes,
        ];
        let labels = [st.seg_music, st.seg_models, st.seg_db_logs, st.seg_cache];
        let colors = [s.primary, s.secondary, s.outline_variant, s.tertiary];
        let rects = segment_rects(ui, track, bytes);
        let mut x = track.left();
        let mut y = track.bottom() + 8.0;
        let mut height = 0.0_f32;
        for (i, &rect) in rects.iter().enumerate() {
            if !rect.is_positive() {
                continue;
            }
            let size = size_in(self.loc, bytes[i]);
            let pct = 100.0 * bytes[i] as f64 / sum.total_bytes as f64;
            let share = if pct < 1.0 {
                "<1%".to_owned()
            } else {
                format!("{pct:.0}%")
            };
            let tip = format!("{}: {size} ({share})", labels[i]);
            let label = format!("{} · {size}", labels[i]);
            let galley = paragraph(
                ui,
                TypeRole::BodySmall,
                &label,
                s.on_surface_variant,
                width - 14.0,
            );
            let w = 14.0 + galley.size().x;
            if x > track.left() && x + w > track.right() {
                x = track.left();
                y += height + 6.0;
                height = 0.0;
            }
            let entry = Rect::from_min_size(pos2(x, y), vec2(w, galley.size().y));
            let id = ui.make_persistent_id(("storage-segment", i));
            let segment = ui
                .interact(rect, id, Sense::hover())
                .md3_tooltip(&tip, None);
            let legend = ui
                .interact(entry, id.with("legend"), Sense::hover())
                .md3_tooltip(&tip, None);
            let hover = !crate::suppress_hover(ui.ctx()) && (segment.hovered() || legend.hovered());
            let alpha = anim::fraction(
                ui.ctx(),
                id.with("hover"),
                if hover { state::HOVER } else { 0.0 },
                self.theme.motion.fast_effects,
            );
            let radii = Radii::sides(
                if rect.left() == track.left() {
                    6.0
                } else {
                    2.0
                },
                if rect.right() == track.right() {
                    6.0
                } else {
                    2.0
                },
            );
            let border =
                if i == 2 && crate::contrast_ratio(colors[i], s.surface_container_low) < 1.5 {
                    Stroke::new(1.0, s.outline)
                } else {
                    Stroke::NONE
                };
            paint::container(ui.painter(), rect, radii, colors[i], border);
            paint::state_layer(ui.painter(), rect, radii, s.on_surface, alpha);
            ui.painter()
                .circle_filled(pos2(x + 4.0, entry.center().y), 4.0, colors[i]);
            ui.painter()
                .galley(pos2(x + 14.0, y), galley, s.on_surface_variant);
            x += w + 12.0;
            height = height.max(entry.height());
        }
        ui.advance_cursor_after_rect(Rect::from_min_max(
            track.left_bottom(),
            pos2(track.right(), y + height),
        ));
    }

    fn toggle(&self, ui: &mut Ui, open: bool, hint_text: &str) -> bool {
        let s = self.theme.scheme;
        let title = self.st.breakdown_toggle;
        let label = paragraph(
            ui,
            TypeRole::TitleSmall,
            title,
            s.on_surface,
            ui.available_width() - 68.0,
        );
        let (rect, response) = ui.allocate_exact_size(
            vec2(ui.available_width(), TARGET.max(label.size().y + 16.0)),
            Sense::click(),
        );
        response.widget_info(|| WidgetInfo::selected(WidgetType::Button, true, open, title));
        let radii = Radii::all(shape::LARGE);
        let opacity = if response.is_pointer_button_down_on() {
            state::PRESSED
        } else if response.hovered() && !crate::suppress_hover(ui.ctx()) {
            state::HOVER
        } else {
            0.0
        };
        let alpha = anim::fraction(
            ui.ctx(),
            response.id.with("hover"),
            opacity,
            self.theme.motion.fast_effects,
        );
        paint::state_layer(ui.painter(), rect, radii, s.on_surface, alpha);
        if response.has_focus() {
            paint::focus_ring(ui.painter(), rect, radii, s.secondary);
        }
        let cy = rect.center().y;
        let hint = line(ui, TypeRole::BodySmall, hint_text, s.on_surface_variant);
        let hint_x = rect.right() - 52.0 - hint.size().x;
        if rect.left() + PAD + label.size().x + 12.0 <= hint_x {
            ui.painter().galley(
                pos2(hint_x, cy - hint.size().y * 0.5),
                hint,
                s.on_surface_variant,
            );
        }
        ui.painter().galley(
            pos2(rect.left() + PAD, cy - label.size().y * 0.5),
            label,
            s.on_surface,
        );
        let arrow = if open {
            Icon::ExpandLess
        } else {
            Icon::ExpandMore
        };
        arrow.widget(false, s.on_surface_variant, 24.0).paint_at(
            ui,
            Rect::from_center_size(pos2(rect.right() - 32.0, cy), Vec2::splat(24.0)),
        );
        response
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
    }
}

/// Animate cumulative boundaries instead of independent widths. Reserving
/// the remaining minimums keeps even an overshooting spring inside the track.
fn segment_rects(ui: &Ui, track: Rect, bytes: [u64; 4]) -> [Rect; 4] {
    let widths = allocate_bar_segments(track.width(), GAP, MIN_SEGMENT, bytes);
    let mut left = track.left();
    let mut target = left;
    let mut remaining = widths.iter().filter(|w| **w > 0.0).count();
    let theme = Theme::get(ui.ctx());
    let ppp = ui.ctx().pixels_per_point();
    let mut rects = [Rect::NOTHING; 4];
    for (i, w) in widths.into_iter().enumerate() {
        if w == 0.0 {
            continue;
        }
        remaining -= 1;
        target += w;
        let id = ui.make_persistent_id(("storage-boundary", i));
        let offset = target - track.left();
        let boundary = if theme.reduced_motion {
            offset
        } else {
            anim::f32(ui.ctx(), id, offset, theme.motion.fast_spatial)
        };
        let right = if remaining == 0 {
            track.right()
        } else {
            let max = track.right() - remaining as f32 * (GAP + MIN_SEGMENT);
            let snapped = ((track.left() + boundary) * ppp).round() / ppp;
            snapped
                .clamp(left + MIN_SEGMENT, max.max(left + MIN_SEGMENT))
                .min(track.right())
        };
        rects[i] = Rect::from_min_max(pos2(left, track.top()), pos2(right, track.bottom()));
        target += GAP;
        left = right + GAP;
    }
    rects
}

struct Category {
    icon: Icon,
    tint: Color32,
    title: &'static str,
    subtitle: String,
    bytes: u64,
    action: Option<(Command, String)>,
}

impl Center {
    fn categories(&self, state: &ViewState, p: &Prefs) -> Vec<Category> {
        let Self {
            loc,
            st,
            summary: sum,
            theme,
            ..
        } = *self;
        let s = theme.scheme;
        let mut rows = Vec::with_capacity(7);
        let action = |bytes: u64, command, tip: &str| {
            (bytes > 0 && sum.reclaimable_categories >= 2).then(|| {
                let tip = if command == Command::CleanStorage(StorageCleanup::DatabaseAndLogs) {
                    tip.to_owned()
                } else {
                    format!("{tip} · {}", size_in(loc, bytes))
                };
                (command, tip)
            })
        };
        rows.push(Category {
            icon: Icon::LibraryMusic,
            tint: s.primary,
            title: st.cat_music,
            subtitle: if sum.masters_bytes == 0 {
                st.music_library_files.to_owned()
            } else {
                format!(
                    "{} {} · {} {}",
                    st.music_library_prefix,
                    size_in(loc, sum.library_bytes),
                    st.music_originals_prefix,
                    size_in(loc, sum.masters_bytes)
                )
            },
            bytes: sum.music_bytes,
            action: None,
        });
        rows.push(Category {
            icon: Icon::Radio,
            tint: s.tertiary,
            title: st.cat_streams,
            subtitle: if p.stream_cache_mb == 0 {
                st.caching_off.to_owned()
            } else {
                let limit = size_in(loc, u64::from(p.stream_cache_mb) << 20);
                format!(
                    "{} · {}",
                    st.streams_recent,
                    i18n::fmt_limit_in(loc, &limit)
                )
            },
            bytes: sum.stream_bytes,
            action: action(
                sum.stream_bytes,
                Command::ClearStreamCache,
                st.tip_clear_streams,
            ),
        });
        if state.karaoke.available || sum.karaoke_bytes > 0 {
            let subtitle = if sum.karaoke_bytes == 0 {
                if p.karaoke_cache_mb == 0 {
                    st.caching_off
                } else {
                    st.empty
                }
                .to_owned()
            } else {
                let tracks = i18n::tracks_count_in(loc, u64::from(state.karaoke.cache_entries));
                if sum.karaoke_reclaimable_bytes == 0 {
                    format!("{tracks} · {}", st.all_saved)
                } else if sum.karaoke_saved_bytes > 0 {
                    format!(
                        "{tracks} · {}",
                        i18n::fmt_saved_in(loc, &size_in(loc, sum.karaoke_saved_bytes))
                    )
                } else {
                    tracks
                }
            };
            let mut clear = action(
                sum.karaoke_reclaimable_bytes,
                Command::CleanStorage(StorageCleanup::KaraokeUnsaved),
                st.tip_clear_karaoke,
            );
            if sum.karaoke_saved_bytes > 0
                && let Some((_, tip)) = &mut clear
            {
                tip.push_str(" · ");
                tip.push_str(st.tip_clear_karaoke_saved_kept);
            }
            rows.push(Category {
                icon: Icon::Lyrics,
                tint: s.tertiary,
                title: st.cat_karaoke,
                subtitle,
                bytes: sum.karaoke_bytes,
                action: clear,
            });
        }
        rows.push(Category {
            icon: Icon::Album,
            tint: s.tertiary,
            title: st.cat_covers,
            subtitle: st.covers_sub.to_owned(),
            bytes: sum.covers_bytes,
            action: action(
                sum.covers_bytes,
                Command::CleanStorage(StorageCleanup::Covers),
                st.tip_clear_covers,
            ),
        });
        if sum.models_bytes > 0 {
            rows.push(Category {
                icon: Icon::DeveloperBoard,
                tint: s.secondary,
                title: st.cat_models,
                subtitle: st.models_sub.to_owned(),
                bytes: sum.models_bytes,
                action: None,
            });
        }
        let mut subtitle = format!(
            "{} {} · {} {}",
            st.db_prefix,
            size_in(loc, sum.db_bytes),
            st.logs_prefix,
            size_in(loc, sum.logs_bytes)
        );
        if sum.db_logs_reclaimable_bytes > 0 {
            subtitle.push_str(" · ");
            subtitle.push_str(&i18n::fmt_to_clear_in(
                loc,
                &size_in(loc, sum.db_logs_reclaimable_bytes),
            ));
        }
        rows.push(Category {
            icon: Icon::Dns,
            tint: s.on_surface_variant,
            title: st.cat_db_logs,
            subtitle,
            bytes: sum.db_logs_bytes,
            action: action(
                sum.db_logs_reclaimable_bytes,
                Command::CleanStorage(StorageCleanup::DatabaseAndLogs),
                st.tip_optimize_db,
            ),
        });
        if sum.temp_bytes > 0 {
            rows.push(Category {
                icon: Icon::HourglassEmpty,
                tint: s.tertiary,
                title: st.cat_temp,
                subtitle: st.temp_sub.to_owned(),
                bytes: sum.temp_bytes,
                action: action(
                    sum.temp_bytes,
                    Command::CleanStorage(StorageCleanup::Temp),
                    st.tip_clear_temp,
                ),
            });
        }
        rows
    }

    fn breakdown(
        &self,
        ui: &mut Ui,
        categories: Vec<Category>,
        reveal: f32,
        target: Option<Id>,
        request: &mut Option<Command>,
    ) -> Option<Rect> {
        let s = self.theme.scheme;
        let width = ui.available_width();
        let top = ui.cursor().min;
        let count = categories.len();
        // Keep values on a common right edge. Reserve the trailing slot only
        // when there are actual category actions anywhere in the group.
        let trailing = if categories.iter().any(|c| c.action.is_some()) {
            8.0 + TARGET + 8.0
        } else {
            PAD
        };
        let mut bottom = top.y;
        let mut rows = Vec::with_capacity(count);
        for cat in categories {
            let size = size_in(self.loc, cat.bytes);
            let value = line(ui, TypeRole::LabelLarge, &size, s.on_surface);
            let text_w = (width - PAD - 24.0 - 12.0 - trailing - value.size().x - 12.0).max(1.0);
            let title = paragraph(ui, TypeRole::BodyLarge, cat.title, s.on_surface, text_w);
            let sub = paragraph(
                ui,
                TypeRole::BodyMedium,
                &cat.subtitle,
                s.on_surface_variant,
                text_w,
            );
            let h = (title.size().y + 2.0 + sub.size().y + 24.0).max(72.0);
            let rect = Rect::from_min_size(pos2(top.x, bottom), vec2(width, h));
            rows.push((cat, rect, size, value, title, sub));
            bottom = rect.bottom() + GAP;
        }
        let visible = Rect::from_min_size(top, vec2(width, (bottom - GAP - top.y) * reveal));
        ui.advance_cursor_after_rect(visible);
        let mut list = ui.new_child(UiBuilder::new().max_rect(visible).id_salt("storage-list"));
        list.shrink_clip_rect(visible);
        let mut focus = None;
        for (i, (cat, rect, size, value, title, sub)) in rows.into_iter().enumerate() {
            if matches!(
                (target, cat.icon),
                (Some(Id::StreamCache), Icon::Radio) | (Some(Id::KaraokeCache), Icon::Lyrics)
            ) {
                focus = Some(rect);
            }
            if rect.top() >= visible.bottom() {
                break;
            }
            let response = list.interact(rect, list.make_persistent_id(cat.icon), Sense::hover());
            response.widget_info(|| {
                WidgetInfo::labeled(
                    WidgetType::Label,
                    true,
                    format!("{} · {size} · {}", cat.title, cat.subtitle),
                )
            });
            let painter = list.painter();
            paint::container(
                painter,
                rect,
                Position::of(i, count).radii(),
                s.surface_container_low,
                Stroke::NONE,
            );
            let cy = rect.center().y;
            let icon =
                Rect::from_center_size(pos2(rect.left() + PAD + 12.0, cy), Vec2::splat(24.0));
            cat.icon.widget(false, cat.tint, 24.0).paint_at(&list, icon);
            let x = icon.right() + 12.0;
            let y = cy - (title.size().y + 2.0 + sub.size().y) * 0.5;
            let sub_y = y + title.size().y + 2.0;
            painter.galley(pos2(x, y), title, s.on_surface);
            painter.galley(pos2(x, sub_y), sub, s.on_surface_variant);
            painter.galley(
                pos2(
                    rect.right() - trailing - value.size().x,
                    cy - value.size().y * 0.5,
                ),
                value,
                s.on_surface,
            );
            if let Some((command, tip)) = cat.action {
                let action = if cat.icon == Icon::Dns {
                    Icon::AutoAwesome
                } else {
                    Icon::Delete
                };
                let button = IconButton::new(action)
                    .tooltip(tip)
                    .id_salt(("storage-clear-row", cat.icon))
                    .colors(Style::Standard.colors(&s, None))
                    .enabled(!self.busy && reveal >= 1.0);
                let slot = Rect::from_center_size(
                    pos2(rect.right() - 8.0 - TARGET * 0.5, cy),
                    Vec2::splat(TARGET),
                );
                if list.place(slot, button).clicked() && reveal >= 1.0 {
                    *request = Some(command);
                }
            }
        }
        focus
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, Pos2, RawInput};
    use nikgob_view::{CacheBreakdown, StorageView};

    fn context() -> egui::Context {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        Theme::default().with_reduced_motion(true).install(&ctx);
        ctx
    }

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    fn populated() -> ViewState {
        let mut state = ViewState::default();
        state.downloads.storage = StorageView {
            known: true,
            library: 30 * GB,
            masters: 10 * GB,
            disks: vec![
                DiskSpace {
                    name: "C:".into(),
                    free: 62 * GB,
                    total: 237 * GB,
                },
                DiskSpace {
                    name: "D:".into(),
                    free: 410 * GB,
                    total: 931 * GB,
                },
            ],
            caches: CacheBreakdown {
                known: true,
                covers_bytes: 64 * MB,
                models_bytes: 2 * GB,
                db_bytes: 96 * MB,
                db_reclaimable_bytes: 2 * MB,
                logs_bytes: 12 * MB,
                logs_clearable_bytes: 6 * MB,
                temp_bytes: 20 * MB,
                ..Default::default()
            },
            ..Default::default()
        };
        state.prefs.stream_cache_mb = 500;
        state.prefs.karaoke_cache_mb = 1024;
        state.stream_cache_bytes = 240 * MB;
        state.karaoke.available = true;
        state.karaoke.cache_entries = 3;
        state.karaoke.cache_bytes = 120 * MB;
        state.karaoke.saved_entries = 1;
        state.karaoke.saved_bytes = 40 * MB;
        state
    }

    fn clean(saved: bool) -> ViewState {
        let mut state = ViewState::default();
        state.downloads.storage = StorageView {
            known: true,
            library: if saved { 22 * GB } else { 142 * GB / 10 },
            disks: vec![DiskSpace {
                name: "C:".into(),
                free: 48 * GB,
                total: 128 * GB,
            }],
            caches: CacheBreakdown {
                known: true,
                db_bytes: 42 * MB,
                logs_bytes: MB,
                ..Default::default()
            },
            ..Default::default()
        };
        if saved {
            state.karaoke.available = true;
            state.karaoke.cache_entries = 4;
            state.karaoke.saved_entries = 4;
            state.karaoke.cache_bytes = 160 * MB;
            state.karaoke.saved_bytes = 160 * MB;
        }
        state
    }

    struct Screen {
        ctx: egui::Context,
        pages: PageState,
        width: f32,
        loc: Locale,
        deep: bool,
        time: f64,
        out: Vec<Command>,
        text: Vec<(String, Rect)>,
    }

    impl Screen {
        fn new(width: f32, loc: Locale, deep: bool) -> Self {
            Self {
                ctx: context(),
                pages: PageState::default(),
                width,
                loc,
                deep,
                time: 0.0,
                out: Vec::new(),
                text: Vec::new(),
            }
        }

        fn frame(&mut self, state: &ViewState, events: Vec<Event>) -> Rect {
            self.time += 0.05;
            let col_right = self.width;
            // Keep space beyond the column so viewport clipping cannot hide overflow.
            let mut output = self.ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        Pos2::ZERO,
                        vec2(col_right + 80.0, 1400.0),
                    )),
                    time: Some(self.time),
                    events,
                    ..Default::default()
                },
                |ui| {
                    rows::set_column_right(ui.ctx(), col_right);
                    rows::set_mode(
                        ui.ctx(),
                        rows::Mode {
                            deep: self.deep,
                            dev: false,
                            opacity: 1.0,
                            stage: false,
                        },
                    );
                    rows::set_locale(ui.ctx(), self.loc);
                    show(ui, state, &state.prefs, &mut self.pages, &mut self.out);
                },
            );
            output.textures_delta.clear();
            self.text = output
                .shapes
                .iter()
                .filter_map(|s| match &s.shape {
                    egui::Shape::Text(t) => Some((
                        t.galley.text().to_owned(),
                        t.galley.rect.translate(t.pos.to_vec2()),
                    )),
                    _ => None,
                })
                .collect();
            let rows = settings_help::drawn_rows(&self.ctx).1;
            let row = rows
                .iter()
                .find(|r| r.id == Id::Storage)
                .expect("storage block");
            assert_eq!(row.button, Rect::NOTHING);
            let control = row.control.expect("summary or linked category");
            for rect in self
                .ctx
                .interactive_rects_last_pass()
                .into_iter()
                .chain([row.rect, control])
                .chain(self.text.iter().map(|(_, r)| *r))
            {
                assert!(
                    rect.is_finite() && rect.height() > 0.0 && rect.right() <= col_right + 1.0,
                    "{:?} deep={} width={col_right}: {rect:?}",
                    self.loc,
                    self.deep
                );
            }
            control
        }

        fn label(&self, name: &str) -> Option<Rect> {
            self.text.iter().find(|(t, _)| t == name).map(|(_, r)| *r)
        }

        fn click(&mut self, state: &ViewState, pos: Pos2) {
            for pressed in [true, false] {
                self.frame(
                    state,
                    vec![
                        Event::PointerMoved(pos),
                        Event::PointerButton {
                            pos,
                            button: PointerButton::Primary,
                            pressed,
                            modifiers: Modifiers::NONE,
                        },
                    ],
                );
            }
        }
    }

    #[test]
    fn storage_matrix_has_finite_geometry_inside_each_column() {
        let mut cleaning = populated();
        cleaning.downloads.storage.caches.cleaning = true;
        let mut refreshing = populated();
        refreshing.downloads.storage.caches.refreshing = true;
        let mut zero = ViewState::default();
        zero.downloads.storage.known = true;
        let cases = [
            populated(),
            clean(false),
            clean(true),
            cleaning,
            refreshing,
            zero,
            ViewState::default(),
        ];
        for loc in [Locale::Ru, Locale::En] {
            let st = i18n::storage_in(loc);
            for deep in [false, true] {
                let mut screen = Screen::new(420.0, loc, deep);
                for width in [420.0, 540.0, 600.0, 840.0] {
                    screen.width = width;
                    for state in &cases {
                        let sum = StorageSummary::compute(state, true);
                        // The elevated card resolves its background on the next pass.
                        screen.frame(state, vec![]);
                        let summary = screen.frame(state, vec![]);
                        assert_eq!(screen.label(st.calculating).is_some(), !sum.known);
                        assert_eq!(
                            screen.label(st.breakdown_toggle).is_some(),
                            sum.known && !deep
                        );
                        assert_eq!(screen.label(st.cat_streams).is_some(), sum.known && deep);
                        assert_eq!(
                            screen.label(st.cat_temp).is_some(),
                            deep && sum.temp_bytes > 0
                        );
                        assert_eq!(
                            screen.label(st.cat_models).is_some(),
                            deep && sum.models_bytes > 0
                        );
                        assert_eq!(screen.label(st.clearing_cache).is_some(), sum.cleaning);
                        if sum.known {
                            let total =
                                screen.label(&size_in(loc, sum.total_bytes)).expect("total");
                            assert!(summary.contains(total.center()));
                            if sum.total_reclaimable_bytes == 0 {
                                let status = if sum.total_bytes == 0 {
                                    st.nothing_to_clear
                                } else {
                                    st.cache_is_clear
                                };
                                assert!(screen.label(status).is_some());
                                assert!(screen.label(st.safe_note).is_none());
                            } else if !sum.cleaning {
                                let cta = screen
                                    .label(&i18n::fmt_clear_cta_in(loc, &size_in(loc, 412 * MB)))
                                    .expect("full clear label");
                                let note = screen.label(st.safe_note).expect("safe note");
                                assert!(!cta.intersects(note));
                                assert!(
                                    summary.contains(cta.center())
                                        && summary.contains(note.center())
                                );
                            }
                        }
                        if deep && sum.karaoke_bytes > 0 && sum.karaoke_reclaimable_bytes == 0 {
                            assert!(screen.label(st.cat_karaoke).is_some());
                            assert!(screen.text.iter().any(|(t, _)| t.contains(st.all_saved)));
                        }
                        assert!(screen.out.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn clicks_dispatch_only_the_requested_cleanup_or_refresh() {
        let loc = Locale::En;
        let st = i18n::storage_in(loc);
        let state = populated();
        for width in [420.0, 840.0] {
            let mut screen = Screen::new(width, loc, true);
            let summary = screen.frame(&state, vec![]);
            let refresh = summary.right_top() + vec2(-PAD - TARGET * 0.5, PAD + TARGET * 0.5);
            let clear = screen
                .label(&i18n::fmt_clear_cta_in(loc, &size_in(loc, 412 * MB)))
                .unwrap()
                .center();
            let karaoke = screen.label(st.cat_karaoke).unwrap().center();
            // The title is passive. Find the actual trailing hit target on that line.
            let delete = screen
                .ctx
                .interactive_rects_last_pass()
                .into_iter()
                .find(|r| r.contains(pos2(width - 32.0, karaoke.y)) && r.width() <= TARGET + 1.0)
                .expect("karaoke delete button")
                .center();
            screen.click(&state, karaoke);
            assert!(screen.out.is_empty());
            for (pos, expected) in [
                (clear, Command::CleanStorage(StorageCleanup::AllCaches)),
                (
                    delete,
                    Command::CleanStorage(StorageCleanup::KaraokeUnsaved),
                ),
                (refresh, Command::RefreshStorage),
            ] {
                screen.click(&state, pos);
                screen.click(&state, pos);
                assert_eq!(
                    screen.out,
                    [expected],
                    "one command per operation, including rapid repeat clicks"
                );
                screen.out.clear();
                screen.time += 2.0;
                screen.frame(&state, vec![]);
            }
        }
    }

    #[test]
    fn cache_links_expand_simple_mode_and_single_category_has_no_duplicate_action() {
        let mut state = clean(true);
        state.stream_cache_bytes = 240 * MB;
        let mut screen = Screen::new(420.0, Locale::Ru, false);
        let st = i18n::storage_in(screen.loc);
        for (id, label) in [
            (Id::StreamCache, st.cat_streams),
            (Id::KaraokeCache, st.cat_karaoke),
        ] {
            open_category(&mut screen.pages, id);
            assert_eq!(screen.pages.focus_setting, Some(Id::Storage));
            let anchor = screen.frame(&state, vec![]);
            assert!(anchor.contains(screen.label(label).unwrap().center()));
            assert!(
                !screen
                    .ctx
                    .interactive_rects_last_pass()
                    .iter()
                    .any(|r| anchor.contains(r.center()))
            );
            let toggle = screen.label(st.breakdown_toggle).unwrap().center();
            screen.click(&state, toggle);
            assert!(screen.label(label).is_none());
            assert!(screen.out.is_empty());
        }
    }
}
