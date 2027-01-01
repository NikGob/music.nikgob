//! Desktop storage usage and safe cache cleanup. The view owns all byte
//! arithmetic, including which karaoke recordings have to stay on disk.

use std::sync::Arc;

use egui::{
    Color32, Galley, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};
use nikgob_core::i18n::{self, Locale, StorageStrings};
use nikgob_view::{
    Command, DiskSpace, KARAOKE_CACHE_MB_MAX, KARAOKE_CACHE_MB_OFF, KARAOKE_CACHE_MB_UNLIMITED,
    Prefs, StorageCleanup, StorageSummary, ViewState, allocate_bar_segments, clamp_karaoke_cache_mb,
    free_in, size_in,
};

use super::super::{
    PageState,
    settings_help::{self, SettingId as Id},
};
use super::rows::{self, Note, Num};
use crate::{
    ColorScheme, Icon, Theme, TypeRole, lerp_color,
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
    p: &mut Prefs,
    pages: &mut PageState,
    out: &mut Vec<Command>,
) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::storage_in(loc);
    let summary = StorageSummary::compute(state, true);
    let now = anim::now(ui.ctx());
    let mem = &mut pages.settings_memory;
    let target = pages.storage_target;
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
    let hover_id = ui.make_persistent_id("storage-hover");
    let prev_hover = ui.ctx().data(|d| d.get_temp::<Segment>(hover_id));
    let mut hover = Hover {
        active: prev_hover.filter(|seg| {
            summary.known && seg.bytes(&summary) > 0 && !crate::suppress_hover(ui.ctx())
        }),
        next: None,
    };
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
                center.summary_card(ui, &state.downloads.storage.disks, &mut hover, &mut request);
            });
        let mut focus = Rect::from_min_max(top, pos2(top.x + full, ui.cursor().top()));
        // A cache shortcut can arrive before the first full disk scan.
        if summary.known || summary.total_bytes > 0 || target.is_some() {
            ui.add_space(12.0);
            ui.label(
                TypeRole::TitleSmall
                    .style()
                    .rich(st.breakdown_toggle, center.theme.scheme.on_surface_variant),
            );
            ui.add_space(8.0);
            let categories = center.categories(state, p);
            if let Some(row) = center.breakdown(ui, categories, target, &mut hover, &mut request) {
                focus = row;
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
    if hover.next != prev_hover {
        ui.ctx().data_mut(|d| {
            if let Some(seg) = hover.next {
                d.insert_temp(hover_id, seg);
            } else {
                d.remove::<Segment>(hover_id);
            }
        });
        ui.ctx().request_repaint();
    }
    cache_limits(ui, state, p, loc);
    folders(ui, p, pages, loc);
    Theme::set(ui.ctx(), app_theme);
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Segment {
    Music,
    Streams,
    Karaoke,
    Covers,
    Models,
    DbLogs,
    Temp,
}

impl Segment {
    const ALL: [Self; 7] = [
        Self::Music,
        Self::Streams,
        Self::Karaoke,
        Self::Covers,
        Self::Models,
        Self::DbLogs,
        Self::Temp,
    ];

    fn bytes(self, sum: &StorageSummary) -> u64 {
        match self {
            Self::Music => sum.music_bytes,
            Self::Streams => sum.stream_bytes,
            Self::Karaoke => sum.karaoke_bytes,
            Self::Covers => sum.covers_bytes,
            Self::Models => sum.models_bytes,
            Self::DbLogs => sum.db_logs_bytes,
            Self::Temp => sum.temp_bytes,
        }
    }

    fn tint(self, s: &ColorScheme) -> Color32 {
        match self {
            Self::Music => s.primary,
            Self::Streams => s.tertiary,
            Self::Karaoke => lerp_color(s.primary, s.tertiary, 0.5),
            Self::Covers => lerp_color(s.secondary, s.tertiary, 0.5),
            Self::Models => s.secondary,
            Self::DbLogs => s.outline,
            Self::Temp => s.on_surface_variant,
        }
    }

    fn legend(self, st: &StorageStrings) -> &'static str {
        match self {
            Self::Music => st.seg_music,
            Self::Streams => st.seg_streams,
            Self::Karaoke => st.seg_karaoke,
            Self::Covers => st.seg_covers,
            Self::Models => st.seg_models,
            Self::DbLogs => st.seg_db_logs,
            Self::Temp => st.seg_temp,
        }
    }
}

struct Hover {
    active: Option<Segment>,
    next: Option<Segment>,
}

impl Hover {
    // Use the entire row, including its child button, as a single hover region.
    fn observe(&mut self, ui: &Ui, seg: Segment, rect: Rect) {
        if ui.rect_contains_pointer(rect) && !crate::suppress_hover(ui.ctx()) {
            self.next = Some(seg);
        }
    }
}

fn line(ui: &Ui, role: TypeRole, text: &str, color: Color32) -> Arc<Galley> {
    typography::layout_one_line(ui.painter(), text, role.style(), color, None)
}

fn paragraph(ui: &Ui, role: TypeRole, text: &str, color: Color32, width: f32) -> Arc<Galley> {
    typography::layout_bidi_paragraph(ui.painter(), text, role.style(), color, width, false)
}

impl Center {
    fn summary_card(
        &self,
        ui: &mut Ui,
        disks: &[DiskSpace],
        hover: &mut Hover,
        request: &mut Option<Command>,
    ) {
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
                .md3_tooltip(st.updating, None);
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

        let head_w = width - TARGET - 8.0;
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
            self.status(&mut header, st.calculating, true);
        }
        ui.allocate_space(vec2(width, header.min_size().y.max(TARGET)));
        ui.add_space(12.0);
        self.bar_and_legend(ui, hover);
        if sum.known || sum.cleaning || sum.total_reclaimable_bytes > 0 {
            ui.add_space(16.0);
            self.footer(ui, request);
        }
    }

    fn footer(&self, ui: &mut Ui, request: &mut Option<Command>) {
        let st = self.st;
        let s = self.theme.scheme;
        let sum = self.summary;
        if sum.cleaning || sum.total_reclaimable_bytes == 0 {
            let status = if sum.cleaning {
                st.clearing_cache
            } else if sum.total_bytes > 0 {
                st.cache_is_clear
            } else {
                st.nothing_to_clear
            };
            self.status(ui, status, sum.cleaning);
            return;
        }

        let width = ui.available_width();
        let size = size_in(self.loc, sum.total_reclaimable_bytes);
        let mut clear = Button::new(i18n::fmt_clear_cta_in(self.loc, &size)).size(Size::S);
        if clear.natural_width(ui) > width {
            let hint = format!("{} {size}", st.free_up_prefix);
            ui.label(TypeRole::BodySmall.style().rich(hint, s.on_surface_variant));
            ui.add_space(6.0);
            clear = Button::new(st.clear_cache_btn).size(Size::S);
        }
        let clear = clear
            .style(Style::Tonal)
            .enabled(!self.busy)
            .id_salt("storage-clear");
        let note = line(ui, TypeRole::BodySmall, st.safe_note, s.on_surface_variant);
        let clicked = if clear.natural_width(ui) + 16.0 + note.size().x <= width {
            ui.allocate_ui_with_layout(
                vec2(width, Size::S.height()),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.spacing_mut().item_spacing.x = 16.0;
                    let response = ui.add(clear);
                    let (_, slot) = ui.allocate_space(note.size());
                    ui.painter().galley(slot.min, note, s.on_surface_variant);
                    response.clicked()
                },
            )
            .inner
        } else {
            let clicked = ui.add(clear).clicked();
            ui.add_space(6.0);
            ui.add(
                egui::Label::new(
                    TypeRole::BodySmall.style().rich_para(st.safe_note, s.on_surface_variant),
                )
                .wrap(),
            );
            clicked
        };
        if clicked {
            *request = Some(Command::CleanStorage(StorageCleanup::AllCaches));
        }
    }

    fn status(&self, ui: &mut Ui, label: &str, loading: bool) {
        let s = self.theme.scheme;
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), 24.0),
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
    fn emphasis(&self, ui: &Ui, id: egui::Id, active: bool) -> f32 {
        let target = if active { 1.0 } else { 0.0 };
        if self.theme.reduced_motion {
            target
        } else {
            anim::fraction(ui.ctx(), id, target, self.theme.motion.fast_effects).clamp(0.0, 1.0)
        }
    }

    fn bar_and_legend(&self, ui: &mut Ui, hover: &mut Hover) {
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
        let bytes = Segment::ALL.map(|seg| seg.bytes(&sum));
        let rects = segment_rects(ui, track, bytes);
        let mut x = track.left();
        let mut y = track.bottom() + 10.0;
        let mut height = 0.0_f32;
        for (seg, rect) in Segment::ALL.into_iter().zip(rects) {
            if !rect.is_positive() {
                continue;
            }
            let title = seg.legend(self.st);
            let bytes = seg.bytes(&sum);
            let size = size_in(self.loc, bytes);
            let pct = 100.0 * bytes as f64 / sum.total_bytes as f64;
            let share = if pct < 1.0 {
                "<1%".to_owned()
            } else {
                format!("{pct:.0}%")
            };
            let tip = format!("{title}: {size} ({share})");
            let id = ui.make_persistent_id(("storage-segment", seg));
            let active = self.emphasis(ui, id.with("active"), hover.active == Some(seg));
            let dim = self.emphasis(ui, id.with("dim"), hover.active.is_some_and(|a| a != seg));
            let tint = seg.tint(&s);
            let color = tint.gamma_multiply(1.0 - 0.65 * dim);
            let radii = Radii::sides(
                if rect.left() == track.left() { 6.0 } else { 2.0 },
                if rect.right() == track.right() { 6.0 } else { 2.0 },
            );
            let border = if seg == Segment::DbLogs
                && crate::contrast_ratio(tint, s.surface_container_low) < 1.5
            {
                Stroke::new(1.0, s.on_surface_variant)
            } else {
                Stroke::NONE
            };
            let raised = rect.expand2(vec2(0.0, 2.0 * active));
            paint::container(ui.painter(), raised, radii, color, border);
            ui.interact(raised, id, Sense::hover()).md3_tooltip(&tip, None);
            hover.observe(ui, seg, raised);

            // The same padding and type metrics at rest and on hover keep chips in place.
            let ink = lerp_color(s.on_surface_variant, s.on_surface, active)
                .gamma_multiply(1.0 - 0.3 * dim);
            let label = format!("{title} · {size}");
            let galley = paragraph(
                ui,
                TypeRole::BodySmall,
                &label,
                Color32::PLACEHOLDER,
                width - 30.0,
            );
            let w = 30.0 + galley.size().x;
            if x > track.left() && x + w > track.right() {
                x = track.left();
                y += height + 4.0;
                height = 0.0;
            }
            let entry = Rect::from_min_size(pos2(x, y), vec2(w, galley.size().y + 8.0));
            ui.interact(entry, id.with("legend"), Sense::hover())
                .md3_tooltip(&tip, None);
            hover.observe(ui, seg, entry);
            paint::container(
                ui.painter(),
                entry,
                Radii::all(shape::FULL),
                s.surface_container_highest.gamma_multiply(active),
                Stroke::NONE,
            );
            ui.painter().circle_filled(pos2(x + 12.0, entry.center().y), 4.0, color);
            ui.painter().galley(pos2(x + 22.0, y + 4.0), galley, ink);
            x += w + 4.0;
            height = height.max(entry.height());
        }
        ui.advance_cursor_after_rect(Rect::from_min_max(
            track.left_bottom(),
            pos2(track.right(), y + height),
        ));
    }
}

/// Animate cumulative boundaries instead of independent widths. Reserving
/// the remaining minimums keeps even an overshooting spring inside the track.
fn segment_rects(ui: &Ui, track: Rect, bytes: [u64; 7]) -> [Rect; 7] {
    let widths = allocate_bar_segments(track.width(), GAP, MIN_SEGMENT, bytes);
    let mut left = track.left();
    let mut target = left;
    let mut remaining = widths.iter().filter(|w| **w > 0.0).count();
    let theme = Theme::get(ui.ctx());
    let ppp = ui.ctx().pixels_per_point();
    let mut rects = [Rect::NOTHING; 7];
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
    segment: Segment,
    icon: Icon,
    title: &'static str,
    subtitle: String,
    action: Option<Action>,
}

struct Action {
    command: Command,
    label: &'static str,
    tip: String,
}

impl Action {
    fn button(&self) -> Button {
        Button::new(self.label).size(Size::Xs).style(Style::Outlined)
    }
}

impl Center {
    fn categories(&self, state: &ViewState, p: &Prefs) -> Vec<Category> {
        let Self {
            loc,
            st,
            summary: sum,
            ..
        } = *self;
        let mut rows = Vec::with_capacity(7);
        let action = |bytes: u64, command, tip: &str| {
            (bytes > 0).then(|| Action {
                label: if command == Command::CleanStorage(StorageCleanup::DatabaseAndLogs) {
                    st.action_optimize
                } else {
                    st.action_clear
                },
                command,
                tip: format!("{tip} · {}", size_in(loc, bytes)),
            })
        };
        rows.push(Category {
            segment: Segment::Music,
            icon: Icon::LibraryMusic,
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
            action: None,
        });
        rows.push(Category {
            segment: Segment::Streams,
            icon: Icon::Radio,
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
                && let Some(action) = &mut clear
            {
                action.tip.push_str(" · ");
                action.tip.push_str(st.tip_clear_karaoke_saved_kept);
            }
            rows.push(Category {
                segment: Segment::Karaoke,
                icon: Icon::Lyrics,
                title: st.cat_karaoke,
                subtitle,
                action: clear,
            });
        }
        rows.push(Category {
            segment: Segment::Covers,
            icon: Icon::Album,
            title: st.cat_covers,
            subtitle: st.covers_sub.to_owned(),
            action: action(
                sum.covers_bytes,
                Command::CleanStorage(StorageCleanup::Covers),
                st.tip_clear_covers,
            ),
        });
        if sum.models_bytes > 0 {
            rows.push(Category {
                segment: Segment::Models,
                icon: Icon::DeveloperBoard,
                title: st.cat_models,
                subtitle: st.models_sub.to_owned(),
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
            subtitle.push_str(&i18n::storage::fmt_db_reclaim_in(
                loc,
                &size_in(loc, sum.db_logs_reclaimable_bytes),
            ));
        }
        rows.push(Category {
            segment: Segment::DbLogs,
            icon: Icon::Dns,
            title: st.cat_db_logs,
            subtitle,
            action: action(
                sum.db_logs_reclaimable_bytes,
                Command::CleanStorage(StorageCleanup::DatabaseAndLogs),
                st.tip_optimize_db,
            ),
        });
        if sum.temp_bytes > 0 {
            rows.push(Category {
                segment: Segment::Temp,
                icon: Icon::HourglassEmpty,
                title: st.cat_temp,
                subtitle: st.temp_sub.to_owned(),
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
        target: Option<Id>,
        hover: &mut Hover,
        request: &mut Option<Command>,
    ) -> Option<Rect> {
        let s = self.theme.scheme;
        let width = ui.available_width();
        let count = categories.len();
        let values = categories
            .iter()
            .map(|cat| {
                let size = size_in(self.loc, cat.segment.bytes(&self.summary));
                line(ui, TypeRole::LabelLarge, &size, s.on_surface)
            })
            .collect::<Vec<_>>();
        let value_w = values.iter().map(|v| v.size().x).fold(0.0, f32::max);
        let action_w = categories
            .iter()
            .filter_map(|cat| cat.action.as_ref())
            .map(|action| action.button().natural_width(ui))
            .fold(0.0, f32::max);
        // Keep a single edge for all values. Move every action below its text
        // together if the longest localized button would crowd a category.
        let trailing = if action_w > 0.0 { action_w + 12.0 } else { 0.0 };
        let body_w = width - 2.0 * PAD - 24.0 - 12.0;
        let stacked = body_w - value_w - 12.0 - trailing < 170.0;
        let column = if stacked { 0.0 } else { trailing };
        let mut focus = None;
        for (i, (cat, value)) in categories.into_iter().zip(values).enumerate() {
            if i > 0 {
                ui.add_space(GAP);
            }
            let seg = cat.segment;
            let tint = seg.tint(&s);
            let text_w = (body_w - column - value.size().x - 12.0).max(1.0);
            let title = paragraph(ui, TypeRole::BodyLarge, cat.title, s.on_surface, text_w);
            let sub = paragraph(
                ui,
                TypeRole::BodyMedium,
                &cat.subtitle,
                s.on_surface_variant,
                if stacked { body_w } else { text_w },
            );
            let text_h = title.size().y + 2.0 + sub.size().y;
            let extra = if stacked && cat.action.is_some() {
                12.0 + Size::Xs.height()
            } else {
                0.0
            };
            let h = (text_h + 24.0 + extra).max(72.0);
            let (rect, response) = ui.allocate_exact_size(vec2(width, h), Sense::hover());
            if matches!(
                (target, seg),
                (Some(Id::StreamCache), Segment::Streams) | (Some(Id::KaraokeCache), Segment::Karaoke)
            ) {
                focus = Some(rect);
            }
            response.widget_info(|| {
                WidgetInfo::labeled(
                    WidgetType::Label,
                    true,
                    format!("{} · {} · {}", cat.title, value.text(), cat.subtitle),
                )
            });
            if seg.bytes(&self.summary) > 0 {
                hover.observe(ui, seg, rect);
            }
            let id = ui.make_persistent_id(("storage-row", seg));
            let active = self.emphasis(ui, id, hover.active == Some(seg));
            let radii = Position::of(i, count).radii();
            let painter = ui.painter();
            paint::container(
                painter,
                rect,
                radii,
                lerp_color(s.surface_container_low, s.surface_container_high, active),
                Stroke::new(1.5, tint.gamma_multiply(active)),
            );
            paint::state_layer(painter, rect, radii, tint, state::HOVER * active);
            let y = rect.center().y - (text_h + extra) * 0.5;
            let cy = if stacked {
                y + TypeRole::BodyLarge.style().line_height * 0.5
            } else {
                rect.center().y
            };
            let icon = Rect::from_center_size(pos2(rect.left() + PAD + 12.0, cy), Vec2::splat(24.0));
            cat.icon.widget(false, tint, 24.0).paint_at(ui, icon);
            let x = icon.right() + 12.0;
            let sub_y = y + title.size().y + 2.0;
            painter.galley(pos2(x, y), title, s.on_surface);
            painter.galley(pos2(x, sub_y), sub, s.on_surface_variant);
            painter.galley(
                pos2(rect.right() - PAD - column - value.size().x, cy - value.size().y * 0.5),
                value,
                s.on_surface,
            );
            if let Some(action) = cat.action {
                let button = action
                    .button()
                    .id_salt(("storage-clear-row", seg))
                    .enabled(!self.busy);
                let w = button.natural_width(ui);
                let h = Size::Xs.height();
                let top = if stacked { rect.bottom() - 12.0 - h } else { cy - h * 0.5 };
                let slot = Rect::from_min_size(pos2(rect.right() - PAD - w, top), vec2(w, h));
                if ui.place(slot, button).md3_tooltip(&action.tip, None).clicked() {
                    *request = Some(action.command);
                }
            }
        }
        focus
    }
}

fn usage(loc: Locale, bytes: u64, entries: u32) -> String {
    let st = i18n::storage_in(loc);
    if bytes == 0 {
        return st.empty.to_owned();
    }
    let size = size_in(loc, bytes);
    if entries > 0 {
        format!("{} · {size}", i18n::tracks_count_in(loc, u64::from(entries)))
    } else {
        format!("{}: {size}", st.used_prefix)
    }
}

/// A shortcut on Services or Lyrics. Only the destination registers a settings row.
pub(super) fn cache_jump_card(
    ui: &mut Ui,
    state: &ViewState,
    p: &Prefs,
    pages: &mut PageState,
    category: Id,
) {
    let loc = rows::current_locale(ui.ctx());
    let st = i18n::storage_in(loc);
    let (title, bytes, entries, limit) = match category {
        Id::StreamCache => (st.cat_streams, state.stream_cache_bytes, 0, p.stream_cache_mb),
        Id::KaraokeCache => (
            st.cat_karaoke,
            state.karaoke.cache_bytes,
            state.karaoke.cache_entries,
            p.karaoke_cache_mb,
        ),
        _ => return,
    };
    let budget = match limit {
        0 => st.caching_off.to_owned(),
        KARAOKE_CACHE_MB_UNLIMITED if category == Id::KaraokeCache => {
            i18n::karaoke_in(loc).cache_unlimited.to_owned()
        }
        mb => i18n::fmt_limit_in(loc, &size_in(loc, u64::from(mb) << 20)),
    };
    let summary = if bytes == 0 && limit == 0 {
        budget
    } else {
        format!("{} · {budget}", usage(loc, bytes, entries))
    };
    let theme = Theme::get(ui.ctx());
    Theme::set(ui.ctx(), theme.with_glass(None));
    rows::titles(ui);
    Card::outlined()
        .width(rows::column_room(ui))
        .padding(12.0)
        .id_salt(("cache-link", category))
        .show(ui, |ui| {
            let s = theme.scheme;
            let button = Button::new(st.open_in_storage)
                .icon(Icon::ArrowForward)
                .style(Style::Text)
                .size(Size::Xs)
                .id_salt(("storage-open", category));
            let w = button.natural_width(ui);
            let width = ui.available_width();
            let stacked = width < w + 12.0 + 180.0;
            let text_w = if stacked { width } else { width - w - 12.0 };
            let title = paragraph(ui, TypeRole::BodyLarge, title, s.on_surface, text_w);
            let note = paragraph(ui, TypeRole::BodyMedium, &summary, s.on_surface_variant, text_w);
            let text_h = title.size().y + 2.0 + note.size().y;
            let h = if stacked { text_h + 12.0 + Size::Xs.height() } else { text_h.max(TARGET) };
            let (_, rect) = ui.allocate_space(vec2(width, h));
            let y = if stacked { rect.top() } else { rect.center().y - text_h * 0.5 };
            let sub_y = y + title.size().y + 2.0;
            ui.painter().galley(pos2(rect.left(), y), title, s.on_surface);
            ui.painter().galley(pos2(rect.left(), sub_y), note, s.on_surface_variant);
            let top = if stacked {
                rect.bottom() - Size::Xs.height()
            } else {
                rect.center().y - Size::Xs.height() * 0.5
            };
            let slot = Rect::from_min_size(pos2(rect.right() - w, top), vec2(w, Size::Xs.height()));
            if ui.place(slot, button).clicked() {
                open_category(pages, category);
            }
        });
    Theme::set(ui.ctx(), theme);
}

fn cache_limits(ui: &mut Ui, state: &ViewState, p: &mut Prefs, loc: Locale) {
    let st = i18n::storage_in(loc);
    rows::group(ui, st.group_cache_limits);
    rows::titles(ui);
    ui.scope(|ui| {
        // Each slider decides when to stack using its own localized readout width.
        ui.set_max_width(rows::column_room(ui));
        let streams = usage(loc, state.stream_cache_bytes, 0);
        if let Some(v) = rows::slider_note_with(
            ui,
            Id::StreamCache,
            Some(Note::Value(&streams)),
            p.stream_cache_mb.min(4000) as f32,
            Num::new(0.0, 4000.0, 100.0, 0, i18n::settings_tabs_in(loc).suffix_mb),
            0.0,
            |_| {},
        ) {
            p.stream_cache_mb = v as u32;
        }
        if !state.karaoke.available && state.karaoke.cache_bytes == 0 {
            return;
        }
        let k = i18n::karaoke_in(loc);
        let karaoke = usage(loc, state.karaoke.cache_bytes, state.karaoke.cache_entries);
        let unlimited_stop = (KARAOKE_CACHE_MB_MAX + 128) as f32;
        let value = if p.karaoke_cache_mb == KARAOKE_CACHE_MB_UNLIMITED {
            unlimited_stop
        } else {
            p.karaoke_cache_mb as f32
        };
        let num = Num::new(0.0, unlimited_stop, 128.0, 0, "")
            .zero(k.cache_off)
            .max_label(k.cache_unlimited)
            .mb_auto_gb();
        if let Some(v) = rows::slider_note_with(
            ui,
            Id::KaraokeCache,
            Some(Note::Value(&karaoke)),
            value,
            num,
            0.0,
            |_| {},
        ) {
            p.karaoke_cache_mb = if v >= (KARAOKE_CACHE_MB_MAX + 64) as f32 {
                KARAOKE_CACHE_MB_UNLIMITED
            } else if v < 64.0 {
                KARAOKE_CACHE_MB_OFF
            } else {
                clamp_karaoke_cache_mb(v.round() as u32)
            };
        }
    });
}

fn folders(ui: &mut Ui, p: &Prefs, pages: &mut PageState, loc: Locale) {
    let st = i18n::storage_in(loc);
    rows::group(ui, st.group_folders);
    rows::titles(ui);
    Card::outlined()
        .width(rows::column_room(ui))
        .padding(PAD)
        .id_salt("storage-folders")
        .show(ui, |ui| {
            let s = Theme::get(ui.ctx()).scheme;
            ui.spacing_mut().item_spacing.y = 4.0;
            let masters = super::system::masters_dir(p);
            for (id, path) in [(Id::LibraryDir, &p.library_dir), (Id::MastersDir, &masters)] {
                ui.label(TypeRole::LabelLarge.style().rich(id.label_in(loc), s.on_surface_variant));
                let path = path.display().to_string();
                let text = if path.is_empty() { "—" } else { &path };
                typography::paint_bidi_paragraph(ui, text, TypeRole::BodyMedium.style(), s.on_surface, false);
                ui.add_space(6.0);
            }
            ui.add(
                egui::Label::new(TypeRole::BodySmall.style().rich_para(st.folders_hint, s.on_surface_variant))
                    .wrap(),
            );
            ui.add_space(8.0);
            let open = Button::new(st.open_in_system)
                .icon(Icon::Folder)
                .style(Style::Outlined)
                .size(Size::S)
                .id_salt("storage-system");
            if ui.add(open).clicked() {
                pages.open_setting_group(Id::LibraryDir);
            }
        });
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
        state.prefs.library_dir = "Music".into();
        state.prefs.masters_dir = Default::default();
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
        painted: Vec<(Rect, Color32, Stroke)>,
        hovered: Option<Segment>,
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
                painted: Vec::new(),
                hovered: None,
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
                        vec2(col_right + 80.0, 2400.0),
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
                    let mut prefs = state.prefs.clone();
                    show(ui, state, &mut prefs, &mut self.pages, &mut self.out);
                    let id = ui.make_persistent_id("storage-hover");
                    self.hovered = ui.ctx().data(|d| d.get_temp::<Segment>(id));
                },
            );
            output.textures_delta.clear();
            self.painted.clear();
            self.text.clear();
            for shape in &output.shapes {
                match &shape.shape {
                    egui::Shape::Rect(r) => self.painted.push((r.rect, r.fill, r.stroke)),
                    egui::Shape::Text(t) => self.text.push((
                        t.galley.text().to_owned(),
                        t.galley.rect.translate(t.pos.to_vec2()),
                    )),
                    _ => {}
                }
            }
            let rows = settings_help::drawn_rows(&self.ctx).1;
            let row = rows.iter().find(|r| r.id == Id::Storage).expect("storage block");
            assert_eq!(row.button, Rect::NOTHING);
            let control = row.control.expect("summary or linked category");
            for rect in self
                .ctx
                .interactive_rects_last_pass()
                .into_iter()
                .chain(rows.iter().map(|r| r.rect))
                .chain(rows.iter().filter_map(|r| r.control))
                .chain(self.text.iter().map(|(_, r)| *r))
            {
                assert!(
                    rect.is_finite() && rect.height() > 0.0
                        && rect.left() >= -1.0 && rect.right() <= col_right + 1.0,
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

        fn labels(&self, name: &str) -> Vec<Rect> {
            self.text.iter().filter(|(t, _)| t == name).map(|(_, r)| *r).collect()
        }

        fn hover(&mut self, state: &ViewState, pos: Pos2) {
            self.frame(state, vec![Event::PointerMoved(pos)]);
            self.frame(state, vec![]);
        }

        fn click(&mut self, state: &ViewState, pos: Pos2) {
            for pressed in [true, false] {
                self.frame(state, click_events(pos, pressed));
            }
        }
    }

    fn click_events(pos: Pos2, pressed: bool) -> Vec<Event> {
        vec![
            Event::PointerMoved(pos),
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            },
        ]
    }

    #[test]
    fn storage_matrix_has_finite_geometry_inside_each_column() {
        let mut cleaning = populated();
        cleaning.downloads.storage.caches.cleaning = true;
        let mut refreshing = populated();
        refreshing.downloads.storage.caches.refreshing = true;
        let mut zero = ViewState::default();
        zero.downloads.storage.known = true;
        let mut single = clean(true);
        single.stream_cache_bytes = 240 * MB;
        single.karaoke.available = false;
        single.prefs.library_dir = "Long folder name ".repeat(6).into();
        single.prefs.masters_dir = "Archive".into();
        let cases = [
            populated(),
            clean(false),
            clean(true),
            single,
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
                        screen.frame(state, vec![]);
                        let summary = screen.frame(state, vec![]);
                        assert_eq!(screen.label(st.calculating).is_some(), !sum.known);
                        assert_eq!(screen.label(st.breakdown_toggle).is_some(), sum.known);
                        assert_eq!(screen.label(st.cat_streams).is_some(), sum.known);
                        assert_eq!(screen.label(st.cat_temp).is_some(), sum.temp_bytes > 0);
                        assert_eq!(screen.label(st.cat_models).is_some(), sum.models_bytes > 0);
                        assert_eq!(screen.label(st.clearing_cache).is_some(), sum.cleaning);
                        for seg in Segment::ALL {
                            let bytes = seg.bytes(&sum);
                            let name = format!("{} · {}", seg.legend(st), size_in(loc, bytes));
                            assert_eq!(screen.label(&name).is_some(), bytes > 0);
                        }
                        let clears = [
                            sum.stream_bytes,
                            sum.karaoke_reclaimable_bytes,
                            sum.covers_bytes,
                            sum.temp_bytes,
                        ].into_iter().filter(|&n| n > 0).count();
                        assert_eq!(screen.labels(st.action_clear).len(), clears);
                        let optimize = sum.db_logs_reclaimable_bytes > 0;
                        assert_eq!(screen.label(st.action_optimize).is_some(), optimize);
                        assert_eq!(
                            screen.text.iter().any(|(t, _)| t.contains(st.db_reclaim_detail)),
                            optimize
                        );
                        if sum.known {
                            let total = screen.label(&size_in(loc, sum.total_bytes)).expect("total");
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
                                let size = size_in(loc, sum.total_reclaimable_bytes);
                                let cta = screen.label(&i18n::fmt_clear_cta_in(loc, &size)).unwrap();
                                let note = screen.label(st.safe_note).expect("safe note");
                                assert!(!cta.intersects(note));
                                assert!(summary.contains_rect(cta) && summary.contains_rect(note));
                                if width >= 540.0 {
                                    assert!((cta.center().y - note.center().y).abs() <= 1.0);
                                }
                            }
                        }
                        if sum.karaoke_bytes > 0 && sum.karaoke_reclaimable_bytes == 0 {
                            assert!(screen.text.iter().any(|(t, _)| t.contains(st.all_saved)));
                        }
                        let mut expected = vec![Id::Storage, Id::StreamCache];
                        if state.karaoke.available || sum.karaoke_bytes > 0 {
                            expected.push(Id::KaraokeCache);
                        }
                        let rows = settings_help::drawn_rows(&screen.ctx).1;
                        assert_eq!(rows.iter().map(|r| r.id).collect::<Vec<_>>(), expected);
                        for row in &rows[1..] {
                            assert_eq!(row.group, st.group_cache_limits);
                            assert!(row.control.is_some_and(|r| r.width() >= 160.0));
                        }
                        for label in [
                            st.group_folders,
                            Id::LibraryDir.label_in(loc),
                            Id::MastersDir.label_in(loc),
                            st.folders_hint,
                            st.open_in_system,
                        ] {
                            assert!(screen.label(label).is_some(), "{label}");
                        }
                        let p = &state.prefs;
                        let masters = if p.masters_dir.as_os_str().is_empty() {
                            p.library_dir.join(".musiclib").join("masters")
                        } else {
                            p.masters_dir.clone()
                        };
                        assert!(screen.label(&masters.display().to_string()).is_some());
                        if !p.library_dir.as_os_str().is_empty() {
                            assert!(screen.label(&p.library_dir.display().to_string()).is_some());
                        }
                        assert!(screen.out.is_empty());
                    }
                }
            }
        }
    }

    #[test]
    fn unlimited_karaoke_cache_fits_one_line_on_first_frame_and_resize() {
        let mut state = populated();
        state.prefs.karaoke_cache_mb = KARAOKE_CACHE_MB_UNLIMITED;
        for loc in [Locale::Ru, Locale::En] {
            let mut screen = Screen::new(460.0, loc, true);
            for width in [460.0, 840.0, 480.0, 420.0] {
                screen.width = width;
                screen.frame(&state, vec![]);
                let value = screen.label(i18n::karaoke_in(loc).cache_unlimited).expect("cache readout");
                assert!(value.height() <= TypeRole::BodyMedium.style().line_height + 1.0, "{loc:?} {width}: {value:?}");
                let rows = settings_help::drawn_rows(&screen.ctx).1;
                let row = rows.iter().find(|r| r.id == Id::KaraokeCache).unwrap();
                let control = row.control.unwrap();
                assert!(control.expand(1.0).contains_rect(value));
                if width <= 460.0 {
                    assert!(control.top() > row.button.bottom());
                }
            }
        }
    }

    #[test]
    fn clicks_dispatch_only_the_requested_cleanup_or_refresh() {
        let state = populated();
        for (loc, width) in [(Locale::Ru, 420.0), (Locale::En, 840.0)] {
            let st = i18n::storage_in(loc);
            let mut screen = Screen::new(width, loc, true);
            let summary = screen.frame(&state, vec![]);
            let refresh = summary.right_top() + vec2(-PAD - TARGET * 0.5, PAD + TARGET * 0.5);
            let clear = screen.label(&i18n::fmt_clear_cta_in(loc, &size_in(loc, 412 * MB))).unwrap();
            let tonal = Theme::get(&screen.ctx).scheme.secondary_container;
            assert!(screen.painted.iter().any(|(r, fill, _)| r.contains_rect(clear) && *fill == tonal));
            let buttons = screen.labels(st.action_clear);
            assert_eq!(buttons.len(), 4);
            let optimize = screen.label(st.action_optimize).unwrap();
            let karaoke = screen.label(st.cat_karaoke).unwrap().center();
            screen.click(&state, karaoke);
            assert!(screen.out.is_empty());
            for (pos, expected) in [
                (clear.center(), Command::CleanStorage(StorageCleanup::AllCaches)),
                (buttons[0].center(), Command::ClearStreamCache),
                (buttons[1].center(), Command::CleanStorage(StorageCleanup::KaraokeUnsaved)),
                (buttons[2].center(), Command::CleanStorage(StorageCleanup::Covers)),
                (optimize.center(), Command::CleanStorage(StorageCleanup::DatabaseAndLogs)),
                (buttons[3].center(), Command::CleanStorage(StorageCleanup::Temp)),
                (refresh, Command::RefreshStorage),
            ] {
                screen.click(&state, pos);
                screen.click(&state, pos);
                assert_eq!(screen.out, [expected], "one command even with a rapid repeat click");
                screen.out.clear();
                screen.time += 2.0;
                screen.frame(&state, vec![Event::PointerGone]);
            }
            let folders = screen.label(st.open_in_system).unwrap().center();
            screen.click(&state, folders);
            assert_eq!(screen.pages.focus_setting, Some(Id::LibraryDir));
            assert!(screen.pages.focus_group && screen.out.is_empty());
        }
    }

    #[test]
    fn segment_colors_are_distinct_and_readable_on_both_surfaces() {
        for dark in [false, true] {
            let s = ColorScheme::baseline(dark);
            let colors = Segment::ALL.map(|seg| seg.tint(&s));
            for (i, &color) in colors.iter().enumerate() {
                assert!(!colors[..i].contains(&color));
                assert!(crate::contrast_ratio(color, s.surface_container_low) >= 3.0);
            }
        }
    }

    #[test]
    fn hover_links_the_bar_legend_and_rows_in_both_directions() {
        let state = populated();
        let mut screen = Screen::new(840.0, Locale::En, false);
        let st = i18n::storage_in(screen.loc);
        let s = Theme::get(&screen.ctx).scheme;
        screen.frame(&state, vec![]);
        let bar = screen.painted.iter()
            .find(|(r, fill, _)| *fill == s.tertiary && r.height() == 12.0)
            .expect("streams segment").0;
        let streams = screen.label(st.cat_streams).unwrap().center();
        let karaoke = screen.label(st.cat_karaoke).unwrap().center();
        let chip = screen.label(&format!("{} · {}", st.seg_karaoke, size_in(screen.loc, 120 * MB)))
            .unwrap().center();
        screen.hover(&state, bar.center());
        assert_eq!(screen.hovered, Some(Segment::Streams));
        assert!(screen.painted.iter().any(|(r, _, stroke)| {
            r.contains(streams) && stroke.color == s.tertiary && stroke.width == 1.5
        }));
        let button = screen.labels(st.action_clear)[1].center();
        for pos in [karaoke, button, chip] {
            screen.hover(&state, pos);
            assert_eq!(screen.hovered, Some(Segment::Karaoke));
            let tint = Segment::Karaoke.tint(&s);
            assert!(screen.painted.iter().any(|(r, fill, _)| *fill == tint && r.height() == 16.0));
            assert!(screen.painted.iter().any(|(r, fill, _)| r.contains(chip) && *fill == s.surface_container_highest));
            assert!(screen.painted.iter().any(|(r, fill, _)| *r == bar && fill.a() < 128));
        }
        screen.hover(&state, pos2(850.0, 8.0));
        assert_eq!(screen.hovered, None);
        assert!(screen.painted.iter().any(|(r, fill, _)| *r == bar && *fill == s.tertiary));
        screen.hover(&state, streams);
        crate::set_touch_mode(&screen.ctx, true);
        screen.hover(&state, streams);
        assert_eq!(screen.hovered, None);
        crate::set_touch_mode(&screen.ctx, false);
        let empty = clean(false);
        screen.frame(&empty, vec![]);
        let empty_streams = screen.label(st.cat_streams).unwrap().center();
        screen.hover(&empty, empty_streams);
        assert_eq!(screen.hovered, None);
    }

    #[test]
    fn cache_links_focus_the_category_in_simple_mode() {
        let state = populated();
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
            assert!(!screen.pages.focus_group);
            assert!(screen.out.is_empty());
        }
    }

    #[test]
    fn cache_shortcuts_are_read_only_and_navigate_to_storage() {
        let state = populated();
        for (source, id, loc, width) in [
            (settings_help::TAB_SERVICES, Id::StreamCache, Locale::Ru, 420.0),
            (settings_help::TAB_LYRICS, Id::KaraokeCache, Locale::En, 600.0),
        ] {
            let ctx = context();
            let st = i18n::storage_in(loc);
            let mut pages = PageState { settings_tab: source, ..Default::default() };
            let mut time = 0.0;
            let mut shortcut = |pages: &mut PageState, events| {
                time += 0.1;
                let input = RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(width + 80.0, 600.0))),
                    time: Some(time),
                    events,
                    ..Default::default()
                };
                let mut frame = ctx.run_ui(input, |ui| {
                    rows::set_locale(ui.ctx(), loc);
                    rows::set_column_right(ui.ctx(), width);
                    rows::group(ui, st.group_cache_limits);
                    cache_jump_card(ui, &state, &state.prefs, pages, id);
                });
                frame.textures_delta.clear();
                assert!(settings_help::drawn_rows(&ctx).1.is_empty());
                let mut button = None;
                for shape in &frame.shapes {
                    if let egui::Shape::Text(t) = &shape.shape {
                        let rect = t.galley.rect.translate(t.pos.to_vec2());
                        assert!(rect.right() <= width + 1.0);
                        if t.galley.text() == st.open_in_storage {
                            button = Some(rect.center());
                        }
                    }
                }
                button.expect("link to storage")
            };
            let pos = shortcut(&mut pages, vec![]);
            for pressed in [true, false] {
                shortcut(&mut pages, click_events(pos, pressed));
            }
            assert_eq!(pages.focus_setting, Some(Id::Storage));
            assert_eq!(pages.storage_target, Some(id));
            let input = RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 1200.0))),
                time: Some(1.0),
                ..Default::default()
            };
            let mut out = Vec::new();
            let mut frame = ctx.run_ui(input, |ui| {
                super::super::page(ui, &state, 0.0, None, &mut pages, &mut out);
            });
            frame.textures_delta.clear();
            assert_eq!(pages.settings_tab, settings_help::TAB_STORAGE);
            let ids: Vec<_> = settings_help::drawn_rows(&ctx).1.iter().map(|r| r.id).collect();
            assert_eq!(ids, [Id::Storage, Id::StreamCache, Id::KaraokeCache]);
            assert!(out.is_empty());
        }
    }
}
