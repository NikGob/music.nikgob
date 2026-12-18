//! Compact bottom update card for mobile / Android when a new GitHub Release
//! is available, downloading, or ready to launch the installer.
//!
//! Anchored cleanly above the floating mini-player / bottom navigation bar so
//! it never overlaps top search bars, History/Stats header buttons, `←` back
//! buttons, or the expanded Now Playing screen.

use std::time::Duration;

use egui::{Align, Align2, Area, CornerRadius, Id, Layout, Order, Pos2, Rect, Stroke, Ui, pos2, vec2};
use nikgob_md3e::{
    Elevation, Icon, Theme, TypeRole,
    components::{Button, IconButton, Size, Style},
    tokens::shape,
};
use nikgob_view::{Command, UpdateStatus, ViewState};

const MARGIN: f32 = 12.0;
const FLOOR_GAP: f32 = 10.0;
const TOP_BAR_CLEARANCE: f32 = crate::parts::BAR_H + 8.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct MobilePlacement {
    pub anchor: Pos2,
    pub width: f32,
    pub bounds: Rect,
    pub max_notes_height: f32,
}

pub(crate) fn compute_placement(full: Rect, top_inset: f32, bottom_floor: f32) -> MobilePlacement {
    let width = (full.width() - MARGIN * 2.0).clamp(160.0, 480.0);
    let left_x = full.center().x - width * 0.5;
    let bottom_y = (bottom_floor - FLOOR_GAP).min(full.bottom() - MARGIN);
    let safe_top = (full.top() + top_inset + TOP_BAR_CLEARANCE).min((bottom_y - 56.0).max(full.top() + top_inset));
    let bounds = Rect::from_min_max(
        pos2(left_x, safe_top),
        pos2(left_x + width, bottom_y.max(safe_top + 56.0)),
    );
    let max_notes_height = (bounds.height() - 120.0).clamp(48.0, 110.0);
    MobilePlacement {
        anchor: pos2(left_x, bottom_y),
        width,
        bounds,
        max_notes_height,
    }
}

pub(crate) fn show(
    ui: &mut Ui,
    full: Rect,
    top_inset: f32,
    bottom_floor: f32,
    state: &ViewState,
    out: &mut Vec<Command>,
) -> Option<Rect> {
    if !state.update.banner_visible() || !full.is_positive() {
        return None;
    }
    let ctx = ui.ctx().clone();
    let u = nikgob_core::i18n::update();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let placement = compute_placement(full, top_inset, bottom_floor);
    let width = placement.width;
    let notes_id = Id::new("mobile-update-banner-notes");
    let mut show_notes = ctx.data(|d| d.get_temp::<bool>(notes_id).unwrap_or(false));

    let resp = Area::new(Id::new("mobile-update-banner"))
        .order(Order::Middle)
        .pivot(Align2::LEFT_BOTTOM)
        .fixed_pos(placement.anchor)
        .default_size(vec2(width, 96.0))
        .fade_in(false)
        .constrain_to(placement.bounds)
        .show(&ctx, |ui| {
            ui.set_width(width);
            egui::Frame::new()
                .fill(s.surface_container_high)
                .stroke(Stroke::new(1.0, s.outline_variant))
                .corner_radius(CornerRadius::same(shape::LARGE as u8))
                .shadow(Elevation::Level2.shadow_for(theme.dark))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| match &state.update.status {
                    UpdateStatus::Available(offer) => {
                        ui.horizontal(|ui| {
                            ui.add(Icon::Download.widget(false, s.primary, 18.0));
                            ui.label(
                                TypeRole::LabelLarge
                                    .emphasized()
                                    .rich(format!("{} v{}", u.available_short, offer.version), s.on_surface),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(IconButton::new(Icon::Close).id_salt("m-upd-close").size(Size::Xs))
                                    .clicked()
                                {
                                    out.push(Command::DismissUpdate { skip_version: false });
                                }
                            });
                        });

                        if !offer.notes.is_empty() {
                            ui.add_space(4.0);
                            if show_notes {
                                egui::ScrollArea::vertical()
                                    .id_salt("m-upd-notes-scroll")
                                    .max_height(placement.max_notes_height)
                                    .show(ui, |ui| {
                                        ui.label(
                                            TypeRole::BodySmall
                                                .style()
                                                .rich_para(&offer.notes, s.on_surface_variant),
                                        );
                                    });
                            } else {
                                let preview = compact_notes_preview(&offer.notes, 96);
                                if !preview.is_empty() {
                                    ui.label(
                                        TypeRole::BodySmall
                                            .style()
                                            .rich_para(preview, s.on_surface_variant),
                                    );
                                }
                            }
                        }

                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let label = if offer.can_auto_install {
                                u.download_btn
                            } else {
                                u.open_release_btn
                            };
                            if ui
                                .add(
                                    Button::new(label)
                                        .id_salt("m-upd-go")
                                        .style(Style::Filled)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::StartUpdateDownload);
                            }
                            if !offer.notes.is_empty() {
                                let notes_label = if show_notes { u.hide_notes_btn } else { u.whats_new_btn };
                                if ui
                                    .add(
                                        Button::new(notes_label)
                                            .id_salt("m-upd-notes-toggle")
                                            .style(Style::Text)
                                            .size(Size::Xs),
                                    )
                                    .clicked()
                                {
                                    show_notes = !show_notes;
                                    ctx.data_mut(|d| d.insert_temp(notes_id, show_notes));
                                }
                            }
                            if ui
                                .add(
                                    Button::new(u.skip_btn)
                                        .id_salt("m-upd-skip")
                                        .style(Style::Text)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::DismissUpdate { skip_version: true });
                            }
                        });
                    }
                    UpdateStatus::Downloading { version, received, total } => {
                        let pct = state.update.status.download_percent();
                        let progress_detail = format_download_detail(*received, *total, pct);
                        ui.horizontal(|ui| {
                            ui.add(Icon::Download.widget(false, s.primary, 18.0));
                            ui.label(
                                TypeRole::LabelMedium
                                    .emphasized()
                                    .rich(format!("{} v{}", u.downloading, version), s.on_surface),
                            );
                            if !progress_detail.is_empty() {
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    ui.label(
                                        TypeRole::LabelMedium
                                            .emphasized()
                                            .rich(progress_detail, s.primary),
                                    );
                                });
                            }
                        });
                        ui.add_space(6.0);
                        paint_download_bar(ui, *received, *total, s.surface_container_highest, s.primary);
                    }
                    UpdateStatus::ReadyToInstall { version, .. } => {
                        ui.horizontal(|ui| {
                            ui.add(Icon::DownloadDone.widget(false, s.primary, 18.0));
                            ui.label(
                                TypeRole::LabelLarge
                                    .emphasized()
                                    .rich(format!("{} v{}", u.ready_title, version), s.on_surface),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(IconButton::new(Icon::Close).id_salt("m-upd-later").size(Size::Xs))
                                    .clicked()
                                {
                                    out.push(Command::DismissUpdate { skip_version: false });
                                }
                            });
                        });
                        ui.add_space(6.0);
                        ui.horizontal_wrapped(|ui| {
                            let install_label = if cfg!(target_os = "android") {
                                u.install_apk_btn
                            } else {
                                u.install_restart_btn
                            };
                            if ui
                                .add(
                                    Button::new(install_label)
                                        .id_salt("m-upd-install")
                                        .style(Style::Filled)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::InstallReadyUpdate);
                            }
                            if ui
                                .add(
                                    Button::new(u.skip_btn)
                                        .id_salt("m-upd-ready-skip")
                                        .style(Style::Text)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::DismissUpdate { skip_version: true });
                            }
                        });
                    }
                    _ => {}
                });
        });
    Some(resp.response.rect)
}

fn compact_notes_preview(notes: &str, max_chars: usize) -> String {
    let mut parts = Vec::new();
    for line in notes.lines() {
        let cleaned = line
            .trim()
            .trim_start_matches(['#', '-', '*', '•', ' '])
            .trim();
        if cleaned.is_empty() {
            continue;
        }
        parts.push(cleaned);
        if parts.len() >= 2 {
            break;
        }
    }
    let joined = parts.join(" · ");
    let mut out = String::new();
    for (idx, ch) in joined.chars().enumerate() {
        if idx >= max_chars {
            let trimmed = out.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '(' | '[' | '-' | ',' | ':'));
            let mut res = trimmed.to_owned();
            res.push('…');
            return res;
        }
        out.push(ch);
    }
    out
}

fn format_download_detail(received: u64, total: Option<u64>, pct: Option<u8>) -> String {
    match (pct, total.filter(|&t| t > 0)) {
        (Some(p), Some(t)) => {
            let got_mb = received as f64 / (1024.0 * 1024.0);
            let tot_mb = t as f64 / (1024.0 * 1024.0);
            format!("{p}% · {got_mb:.1}/{tot_mb:.1} MB")
        }
        (Some(p), None) => format!("{p}%"),
        (None, _) if received > 0 => {
            let got_mb = received as f64 / (1024.0 * 1024.0);
            format!("{got_mb:.1} MB")
        }
        _ => String::new(),
    }
}

fn paint_download_bar(ui: &mut Ui, received: u64, total: Option<u64>, track: egui::Color32, fill: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), egui::Sense::hover());
    let r = CornerRadius::same(3);
    ui.painter().rect_filled(rect, r, track);
    match total.filter(|&t| t > 0) {
        Some(t) => {
            let frac = (received as f32 / t as f32).clamp(0.02, 1.0);
            ui.painter().rect_filled(
                Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height())),
                r,
                fill,
            );
        }
        None => {
            // Smooth indeterminate sweep while total content length is unknown.
            let t = ui.ctx().input(|i| i.time) as f32;
            let phase = (t * 0.85) % 1.0;
            let seg_w = rect.width() * 0.32;
            let start_x = rect.left() - seg_w + (rect.width() + seg_w) * phase;
            let bar = Rect::from_min_max(
                pos2(start_x.max(rect.left()), rect.top()),
                pos2((start_x + seg_w).min(rect.right()), rect.bottom()),
            );
            if bar.width() > 1.0 {
                ui.painter().rect_filled(bar, r, fill);
            }
            ui.ctx().request_repaint_after(Duration::from_millis(32));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_preview_strips_markdown_and_truncates_cleanly() {
        let raw = "\n## What's new\n- Faster playback\n- Better updates\n";
        assert_eq!(compact_notes_preview(raw, 96), "What's new · Faster playback");

        let long = "- Very long release note (with parenthetical details that exceed our cap)";
        let cut = compact_notes_preview(long, 24);
        assert!(cut.ends_with('…'));
        assert!(!cut.contains("(…"));
    }

    #[test]
    fn download_detail_shows_percent_and_megabytes() {
        let mb = 1024 * 1024;
        assert_eq!(format_download_detail(5 * mb, Some(10 * mb), Some(50)), "50% · 5.0/10.0 MB");
        assert_eq!(format_download_detail(3 * mb, None, None), "3.0 MB");
        assert_eq!(format_download_detail(0, None, None), "");
    }

    #[test]
    fn mobile_placement_clears_top_bar_and_mini_player() {
        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(392.0, 844.0));
        let top_inset = 44.0;
        let top_search = crate::parts::search_rect(full, top_inset);
        let top_bar = Rect::from_min_size(pos2(0.0, top_inset), vec2(full.width(), crate::parts::BAR_H));
        let mini_player = Rect::from_min_size(pos2(12.0, 680.0), vec2(368.0, 64.0));

        let p = compute_placement(full, top_inset, mini_player.top());
        let banner_rect = Rect::from_min_max(
            pos2(p.anchor.x, p.anchor.y - 104.0),
            pos2(p.anchor.x + p.width, p.anchor.y),
        );
        assert!(!banner_rect.intersects(top_search), "must not overlap mobile top search bar");
        assert!(!banner_rect.intersects(top_bar), "must not overlap mobile top bar / header shortcuts");
        assert!(!banner_rect.intersects(mini_player), "must not overlap mobile mini-player");
        assert!(banner_rect.bottom() <= mini_player.top() - FLOOR_GAP + 0.5);
        assert!(p.bounds.top() >= top_bar.bottom());
    }
}
