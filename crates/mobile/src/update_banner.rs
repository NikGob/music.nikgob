//! Compact bottom update card for mobile / Android when a new GitHub Release
//! is available, downloading, or ready to launch the installer.
//!
//! Anchored cleanly above the floating mini-player / bottom navigation bar so
//! it never overlaps top search bars, History/Stats header buttons, `←` back
//! buttons, or the expanded Now Playing screen.

use std::time::Duration;

use egui::{Align2, Area, CornerRadius, Id, Order, Pos2, Rect, Stroke, Ui, pos2, vec2};
use nikgob_md3e::{
    Elevation, Icon, Theme, TypeRole,
    components::{Button, IconButton, Size, Style},
    tokens::shape,
};
use nikgob_view::{Command, UpdateStatus, ViewState};

const MARGIN: f32 = 12.0;
const FLOOR_GAP: f32 = 10.0;
const TOP_BAR_CLEARANCE: f32 = crate::parts::BAR_H + 8.0;
const ICON_SIZE: f32 = 18.0;
const DETAIL_GAP: f32 = 12.0;
const CLOSE_BTN_W: f32 = Size::Xs.height();
const HEADER_CLOSE_GAP: f32 = 12.0;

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
    let u = nikgob_core::i18n::update_in(state.prefs.resolved_locale());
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
                        if header_with_close(
                            ui,
                            Icon::Download,
                            s.primary,
                            format!("{} v{}", u.available_short, offer.version),
                            s.on_surface,
                            "m-upd-close",
                        ) {
                            out.push(Command::DismissUpdate { skip_version: false });
                        }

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
                        ui.spacing_mut().item_spacing.y = 0.0;
                        download_header(ui, format!("{} v{version}", u.downloading), progress_detail);
                        ui.add_space(6.0);
                        paint_download_bar(ui, *received, *total, s.surface_container_highest, s.primary);
                    }
                    UpdateStatus::ReadyToInstall { version, .. } => {
                        if header_with_close(
                            ui,
                            Icon::DownloadDone,
                            s.primary,
                            format!("{} v{}", u.ready_title, version),
                            s.on_surface,
                            "m-upd-later",
                        ) {
                            out.push(Command::DismissUpdate { skip_version: false });
                        }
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

// Measure and paint the very same galleys. Both lines use the text column
// after the icon, even when a long version or byte count must wrap.
fn banner_text(ui: &Ui, role: TypeRole, text: String, color: egui::Color32, width: f32) -> std::sync::Arc<egui::Galley> {
    let mut job = role.emphasized().job(text, color);
    job.wrap.max_width = width.max(1.0);
    job.wrap.overflow_character = None;
    nikgob_md3e::typography::layout(ui.painter(), job)
}

fn download_header(ui: &mut Ui, title: String, detail: String) {
    let s = Theme::get(ui.ctx()).scheme;
    let width = ui.available_width();
    let inset = ICON_SIZE + 8.0;
    let room = width - inset;
    let title = banner_text(ui, TypeRole::LabelLarge, title, s.on_surface, room);
    let detail = (!detail.is_empty()).then(|| banner_text(ui, TypeRole::LabelMedium, detail, s.primary, room));
    let stacked = detail.as_ref().is_some_and(|d| {
        title.rows.len() > 1 || d.rows.len() > 1 || title.size().x + DETAIL_GAP + d.size().x > room
    });
    let detail_h = detail.as_ref().map_or(0.0, |d| d.size().y);
    let line_h = title.size().y.max(ICON_SIZE).max(if stacked { 0.0 } else { detail_h });
    let height = if stacked { line_h + 2.0 + detail_h } else { line_h };
    let (row, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
    let cy = row.top() + line_h * 0.5;
    let icon = Rect::from_center_size(pos2(row.left() + ICON_SIZE * 0.5, cy), vec2(ICON_SIZE, ICON_SIZE));
    Icon::Download.widget(false, s.primary, ICON_SIZE).paint_at(ui, icon);
    let x = row.left() + inset;
    ui.painter().galley(pos2(x, cy - title.size().y * 0.5), title, s.on_surface);
    if let Some(d) = detail {
        let at = if stacked {
            pos2(x, row.top() + line_h + 2.0)
        } else {
            pos2(row.right() - d.size().x, cy - d.size().y * 0.5)
        };
        ui.painter().galley(at, d, s.primary);
    }
}

fn header_with_close(
    ui: &mut Ui,
    icon: Icon,
    icon_color: egui::Color32,
    title: String,
    text_color: egui::Color32,
    close_salt: &'static str,
) -> bool {
    let width = ui.available_width();
    let inset = ICON_SIZE + 8.0;
    let room = width - inset - HEADER_CLOSE_GAP - CLOSE_BTN_W;
    let title = banner_text(ui, TypeRole::LabelLarge, title, text_color, room);
    let height = title.size().y.max(Size::Xs.height());
    let (row, _) = ui.allocate_exact_size(vec2(width, height), egui::Sense::hover());
    let cy = row.center().y;
    let leading = Rect::from_center_size(pos2(row.left() + ICON_SIZE * 0.5, cy), vec2(ICON_SIZE, ICON_SIZE));
    icon.widget(false, icon_color, ICON_SIZE).paint_at(ui, leading);
    ui.painter().galley(pos2(row.left() + inset, cy - title.size().y * 0.5), title, text_color);
    let close = Rect::from_center_size(pos2(row.right() - CLOSE_BTN_W * 0.5, cy), vec2(CLOSE_BTN_W, Size::Xs.height()));
    ui.place(close, IconButton::new(Icon::Close).id_salt(close_salt).size(Size::Xs)).clicked()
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

    fn collect_text_rects(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Text(txt) => {
                out.push((
                    txt.galley.text().to_owned(),
                    txt.galley.rect.translate(txt.pos.to_vec2()),
                ));
            }
            egui::Shape::Vec(shapes) => {
                for s in shapes {
                    collect_text_rects(s, out);
                }
            }
            _ => {}
        }
    }

    fn render_banner(state: &ViewState, width: f32) -> (Option<Rect>, Vec<(String, Rect)>) {
        let ctx = egui::Context::default();
        let mut fonts = egui::FontDefinitions::default();
        nikgob_md3e::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        nikgob_md3e::icons::install(&ctx);
        Theme::default().install(&ctx);

        let full = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 844.0));
        let mut rect = None;
        let mut texts = Vec::new();
        for step in 0..2 {
            let mut out = Vec::new();
            let mut done = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(full),
                    time: Some(step as f64 * 0.1),
                    ..Default::default()
                },
                |ui| {
                    rect = show(ui, full, 24.0, full.bottom() - 80.0, state, &mut out);
                },
            );
            done.textures_delta.clear();
            texts.clear();
            for clipped in &done.shapes {
                collect_text_rects(&clipped.shape, &mut texts);
            }
        }
        (rect, texts)
    }

    #[test]
    fn downloading_banner_keeps_version_and_progress_separated_across_phone_widths() {
        for lang in [nikgob_view::LangPref::Ru, nikgob_view::LangPref::En] {
            for width in [360.0_f32, 392.0, 480.0] {
                let mut state = ViewState::default();
                state.prefs.language = lang;
                state.update.status = UpdateStatus::Downloading {
                    version: "0.2.4".into(),
                    received: 14_260_633,
                    total: Some(32_505_856),
                };

                let (banner_rect, texts) = render_banner(&state, width);
                let banner = banner_rect.expect("downloading banner should render");

                let title_rect = texts
                    .iter()
                    .find(|(t, _)| t.contains("v0.2.4"))
                    .map(|(_, r)| *r)
                    .unwrap_or_else(|| panic!("{lang:?} width={width}: missing version label in {texts:?}"));
                let detail_rect = texts
                    .iter()
                    .find(|(t, _)| t == "43% · 13.6/31.0 MB")
                    .map(|(_, r)| *r)
                    .unwrap_or_else(|| panic!("{lang:?} width={width}: missing progress detail in {texts:?}"));

                assert!(
                    !title_rect.intersects(detail_rect),
                    "{lang:?} width={width}: version {title_rect:?} overlaps progress {detail_rect:?}"
                );
                let distinct_lines = detail_rect.top() >= title_rect.bottom() + 1.0;
                let horizontal_gap = detail_rect.left() - title_rect.right();
                if distinct_lines {
                    assert!((detail_rect.left() - title_rect.left()).abs() < 1.0, "stacked text must share an inset");
                }
                assert!(
                    distinct_lines || horizontal_gap >= DETAIL_GAP - 0.5,
                    "{lang:?} width={width}: version {title_rect:?} and progress {detail_rect:?} collided (gap={horizontal_gap:.1})"
                );
                assert!(
                    banner.width() <= width - 2.0 * MARGIN + 0.5
                        && title_rect.right() <= banner.right() - 11.5 && detail_rect.right() <= banner.right() - 11.5,
                    "{lang:?} width={width}: labels overflowed banner {banner:?}: title={title_rect:?}, detail={detail_rect:?}"
                );
            }
        }
    }

    #[test]
    fn long_version_and_three_digit_percentage_wrap_inside_the_phone_card() {
        for lang in [nikgob_view::LangPref::Ru, nikgob_view::LangPref::En] {
            let mut state = ViewState::default();
            state.prefs.language = lang;
            let version = "2026.12.22-release-candidate.123456";
            state.update.status = UpdateStatus::Downloading {
                version: version.into(), received: 128 << 20, total: Some(128 << 20),
            };
            for width in [360.0, 392.0] {
                let (banner, texts) = render_banner(&state, width);
                let banner = banner.unwrap();
                let (_, title) = texts.iter().find(|(t, _)| t.contains(version)).expect("full version");
                let (_, detail) = texts.iter().find(|(t, _)| t == "100% · 128.0/128.0 MB").expect("full progress");
                assert!(title.bottom() < detail.top() && (title.left() - detail.left()).abs() < 1.0);
                assert!(banner.contains_rect(*title) && banner.contains_rect(*detail));
                assert!(banner.width() <= width - 2.0 * MARGIN + 0.5);
            }
        }
    }

    #[test]
    fn available_and_ready_headers_keep_clearance_from_close_button_at_360dp() {
        for lang in [nikgob_view::LangPref::Ru, nikgob_view::LangPref::En] {
            for status in [
                UpdateStatus::Available(nikgob_view::ReleaseOffer {
                    version: "0.2.4".into(),
                    tag: "v0.2.4".into(),
                    notes: String::new(),
                    html_url: String::new(),
                    asset_name: None,
                    asset_url: None,
                    asset_size: None,
                    sha256: None,
                    can_auto_install: true,
                }),
                UpdateStatus::ReadyToInstall {
                    version: "0.2.4".into(),
                    file_path: Default::default(),
                    html_url: String::new(),
                },
            ] {
                let mut state = ViewState::default();
                state.prefs.language = lang;
                state.update.status = status;

                let (banner_rect, texts) = render_banner(&state, 360.0);
                let banner = banner_rect.expect("banner should render");
                let title_rect = texts
                    .iter()
                    .find(|(t, _)| t.contains("v0.2.4"))
                    .map(|(_, r)| *r)
                    .unwrap_or_else(|| panic!("{lang:?}: missing header label in {texts:?}"));
                let close_left = banner.right() - 12.0 - CLOSE_BTN_W;
                assert!(
                    title_rect.right() <= close_left - 8.0,
                    "{lang:?}: header {title_rect:?} too close to close button at x={close_left}"
                );
            }
        }
    }
}
