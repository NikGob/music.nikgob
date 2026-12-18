//! Floating MD3E update card shown when a newer GitHub Release is available,
//! downloading, or ready to install.
//!
//! Anchored bottom-right inside the main shell's content area cleanly above the
//! floating mini-player bar (never over the top search bar, page headers, or
//! Now Playing's top-right action buttons), and deferred while immersive views
//! (Now Playing, Compact mini-player, Visualizer, First Run) are active.

use egui::{Align, Align2, Area, Context, CornerRadius, Id, Layout, Order, Pos2, Rect, Stroke, Ui, pos2, vec2};
use nikgob_view::{Command, UpdateStatus, ViewState};

use crate::{
    Elevation, Icon, Theme, TypeRole,
    components::{Button, IconButton, Size, Style},
    tokens::shape,
};

pub(crate) const BANNER_W: f32 = 340.0;
pub(crate) const MARGIN: f32 = 16.0;
pub(crate) const BAR_GAP: f32 = 16.0;
pub(crate) const SNACK_GAP: f32 = 12.0;

/// Computed anchor, width, and safe bounds for the desktop update banner.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placement {
    /// Bottom-right anchor point (`Align2::RIGHT_BOTTOM`).
    pub anchor: Pos2,
    /// Card width in logical points.
    pub width: f32,
    /// Safe bounding rectangle strictly below the top bar and above the player bar.
    pub bounds: Rect,
    /// Maximum height for the expandable release-notes scroll area.
    pub max_notes_height: f32,
}

/// Computes the banner width that fits comfortably inside `content_width`.
pub(crate) fn banner_width(content_width: f32) -> f32 {
    let avail = (content_width - MARGIN * 2.0).max(0.0);
    if avail >= 240.0 {
        BANNER_W.min(avail)
    } else {
        avail.max((content_width - 16.0).max(120.0))
    }
}

/// Fallback card height estimate used on the very first frame before egui has
/// measured the card's exact rendered height.
pub(crate) fn estimated_height(status: &UpdateStatus) -> f32 {
    match status {
        UpdateStatus::Downloading { .. } => 68.0,
        UpdateStatus::Available(_) | UpdateStatus::ReadyToInstall { .. } => 96.0,
        _ => 0.0,
    }
}

/// Computes a collision-free bottom-right placement inside `content`, clear of
/// the top bar (`top_clearance`) and any visible floating player bar (`bar_rect`).
pub(crate) fn compute_placement(content: Rect, bar_rect: Option<Rect>, top_clearance: f32) -> Placement {
    let width = banner_width(content.width());
    let bottom_y = match bar_rect.filter(|r| r.is_positive()) {
        Some(bar) => (bar.top() - BAR_GAP).min(content.bottom() - MARGIN),
        None => content.bottom() - MARGIN,
    };
    let safe_top = (content.top() + top_clearance.max(MARGIN)).min((bottom_y - 48.0).max(content.top()));
    let right_x = (content.right() - MARGIN).max(content.left() + width);
    let left_x = (content.left() + MARGIN).min((right_x - width).max(content.left()));
    let bounds = Rect::from_min_max(pos2(left_x, safe_top), pos2(right_x, bottom_y.max(safe_top + 48.0)));
    let max_notes_height = (bounds.height() - 116.0).clamp(48.0, 130.0);
    Placement {
        anchor: pos2(right_x, bottom_y),
        width,
        bounds,
        max_notes_height,
    }
}

/// Returns the bottom inset that `SnackbarHost` should use so a centered toast
/// never overlaps the bottom-right update banner on normal or narrow viewports.
/// On wide viewports where the centered snackbar and right-aligned banner have
/// at least 16 dp of horizontal breathing room, `base_snack_bottom` is returned
/// unchanged so they sit side by side cleanly.
pub(crate) fn snackbar_bottom_clearance(
    content: Rect,
    base_snack_bottom: f32,
    banner_rect: Option<Rect>,
    status: &UpdateStatus,
) -> f32 {
    let Some(rect) = banner_rect.filter(|r| r.is_positive()) else {
        return base_snack_bottom;
    };
    let snack_max_w = (content.width() - 32.0).clamp(200.0, 600.0);
    let snack_right = content.center().x + snack_max_w * 0.5;
    if snack_right + MARGIN <= rect.left() {
        return base_snack_bottom;
    }
    let banner_top = if rect.height() > 1.0 {
        rect.top()
    } else {
        rect.bottom() - estimated_height(status)
    };
    let needed = (content.bottom() - banner_top) + SNACK_GAP;
    base_snack_bottom.max(needed)
}

/// Draws the unobtrusive bottom-right update card when an update banner should
/// be visible on the main desktop shell.
pub(crate) fn show(
    ctx: &Context,
    content: Rect,
    bar_rect: Option<Rect>,
    top_clearance: f32,
    state: &ViewState,
    out: &mut Vec<Command>,
) -> Option<Rect> {
    if !state.update.banner_visible() || !content.is_positive() {
        return None;
    }
    let u = nikgob_core::i18n::update();
    let theme = Theme::get(ctx);
    let s = theme.scheme;
    let glass = crate::glass::on(ctx);
    let notes_id = Id::new("update-banner-notes");
    let mut show_notes = ctx.data(|d| d.get_temp::<bool>(notes_id).unwrap_or(false));

    let placement = compute_placement(content, bar_rect, top_clearance);
    let width = placement.width;
    let est_h = estimated_height(&state.update.status).max(64.0);

    let resp = Area::new(Id::new("md3e-update-banner"))
        .order(Order::Middle)
        .pivot(Align2::RIGHT_BOTTOM)
        .fixed_pos(placement.anchor)
        .default_size(vec2(width, est_h))
        .fade_in(false)
        .constrain_to(placement.bounds)
        .show(ctx, |ui| {
            ui.set_width(width);
            let fill = if glass {
                s.surface_container_high.gamma_multiply(0.94)
            } else {
                s.surface_container_high
            };
            let frame = egui::Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, s.outline_variant))
                .corner_radius(CornerRadius::same(shape::LARGE as u8))
                .shadow(Elevation::Level2.shadow_for(theme.dark))
                .inner_margin(egui::Margin::symmetric(14, 12));

            frame.show(ui, |ui| match &state.update.status {
                UpdateStatus::Available(offer) => {
                    ui.allocate_ui_with_layout(
                        vec2(ui.available_width(), Size::Xs.height()),
                        Layout::left_to_right(Align::Center),
                        |ui| {
                            ui.add(Icon::Download.widget(false, s.primary, 18.0));
                            ui.label(
                                TypeRole::TitleSmall
                                    .emphasized()
                                    .rich(format!("{} · v{}", u.title, offer.version), s.on_surface),
                            );
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(IconButton::new(Icon::Close).id_salt("upd-close").size(Size::Xs))
                                    .clicked()
                                {
                                    out.push(Command::DismissUpdate { skip_version: false });
                                }
                            });
                        },
                    );

                    if !offer.notes.is_empty() && show_notes {
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("upd-notes-scroll")
                            .max_height(placement.max_notes_height)
                            .show(ui, |ui| {
                                ui.label(TypeRole::BodySmall.style().rich_para(&offer.notes, s.on_surface_variant));
                            });
                    }

                    ui.add_space(8.0);
                    let primary_label = if offer.can_auto_install {
                        u.download_btn
                    } else {
                        u.open_release_btn
                    };
                    if width >= 310.0 {
                        ui.horizontal(|ui| {
                            if ui
                                .add(
                                    Button::new(primary_label)
                                        .id_salt("upd-go")
                                        .style(Style::Filled)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::StartUpdateDownload);
                            }
                            if !offer.notes.is_empty() {
                                let label = if show_notes { u.hide_notes_btn } else { u.whats_new_btn };
                                if ui
                                    .add(
                                        Button::new(label)
                                            .id_salt("upd-notes-toggle")
                                            .style(Style::Text)
                                            .size(Size::Xs),
                                    )
                                    .clicked()
                                {
                                    show_notes = !show_notes;
                                    ctx.data_mut(|d| d.insert_temp(notes_id, show_notes));
                                }
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                if ui
                                    .add(
                                        Button::new(u.skip_btn)
                                            .id_salt("upd-skip")
                                            .style(Style::Text)
                                            .size(Size::Xs),
                                    )
                                    .clicked()
                                {
                                    out.push(Command::DismissUpdate { skip_version: true });
                                }
                            });
                        });
                    } else {
                        ui.horizontal_wrapped(|ui| {
                            if ui
                                .add(
                                    Button::new(primary_label)
                                        .id_salt("upd-go")
                                        .style(Style::Filled)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::StartUpdateDownload);
                            }
                            if !offer.notes.is_empty() {
                                let label = if show_notes { u.hide_notes_btn } else { u.whats_new_btn };
                                if ui
                                    .add(
                                        Button::new(label)
                                            .id_salt("upd-notes-toggle")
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
                                        .id_salt("upd-skip")
                                        .style(Style::Text)
                                        .size(Size::Xs),
                                )
                                .clicked()
                            {
                                out.push(Command::DismissUpdate { skip_version: true });
                            }
                        });
                    }
                }
                UpdateStatus::Downloading { version, received, total } => {
                    ui.horizontal(|ui| {
                        ui.add(Icon::Download.widget(false, s.primary, 18.0));
                        let pct = total
                            .filter(|&t| t > 0)
                            .map(|t| format!(" · {}%", (received.saturating_mul(100) / t).min(100)))
                            .unwrap_or_default();
                        ui.label(
                            TypeRole::TitleSmall
                                .emphasized()
                                .rich(format!("{} v{}{pct}", u.downloading, version), s.on_surface),
                        );
                    });
                    ui.add_space(8.0);
                    paint_progress(ui, *received, *total, s.surface_container_highest, s.primary);
                }
                UpdateStatus::ReadyToInstall { version, .. } => {
                    ui.horizontal(|ui| {
                        ui.add(Icon::DownloadDone.widget(false, s.primary, 18.0));
                        ui.label(
                            TypeRole::TitleSmall
                                .emphasized()
                                .rich(format!("{} · v{}", u.ready_title, version), s.on_surface),
                        );
                    });
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add(
                                Button::new(u.install_restart_btn)
                                    .id_salt("upd-install")
                                    .style(Style::Filled)
                                    .size(Size::Xs),
                            )
                            .clicked()
                        {
                            out.push(Command::InstallReadyUpdate);
                        }
                        if ui
                            .add(
                                Button::new(u.later_btn)
                                    .id_salt("upd-later")
                                    .style(Style::Text)
                                    .size(Size::Xs),
                            )
                            .clicked()
                        {
                            out.push(Command::DismissUpdate { skip_version: false });
                        }
                    });
                }
                _ => {}
            });
        });
    Some(resp.response.rect)
}

fn paint_progress(ui: &mut Ui, received: u64, total: Option<u64>, track: egui::Color32, fill: egui::Color32) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 5.0), egui::Sense::hover());
    let r = CornerRadius::same(3);
    ui.painter().rect_filled(rect, r, track);
    let frac = match total.filter(|&t| t > 0) {
        Some(t) => (received as f32 / t as f32).clamp(0.02, 1.0),
        None => 0.35,
    };
    let filled = Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height()));
    ui.painter().rect_filled(filled, r, fill);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screens::Md3eUi;
    use nikgob_view::{Design, DownloadsTab, LibraryTab, ReleaseOffer, Route, Toast, ToastKind, TrackId, TrackRow};

    fn test_ctx() -> Context {
        let ctx = Context::default();
        let mut fonts = egui::FontDefinitions::default();
        crate::typography::install_fonts(&mut fonts);
        ctx.set_fonts(fonts);
        crate::icons::install(&ctx);
        ctx
    }

    fn sample_offer() -> ReleaseOffer {
        ReleaseOffer {
            version: "0.2.1".to_owned(),
            tag: "v0.2.1".to_owned(),
            notes: "Bug fixes and layout polish".to_owned(),
            html_url: "https://github.com/NikGob/music.nikgob/releases/tag/v0.2.1".to_owned(),
            asset_name: Some("nikgob-0.2.1.exe".to_owned()),
            asset_url: Some("https://example.invalid/nikgob-0.2.1.exe".to_owned()),
            asset_size: Some(25_000_000),
            sha256: None,
            can_auto_install: true,
        }
    }

    fn sample_track() -> TrackRow {
        TrackRow {
            id: TrackId::new(),
            title: "Test Track".to_owned(),
            artist: "Test Artist".to_owned(),
            album: Some("Test Album".to_owned()),
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: Some(std::time::Duration::from_secs(210)),
            quality: None,
            source: None,
            has_local: true,
            recording_local: true,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    fn state_with_update() -> ViewState {
        let mut state = ViewState::default();
        state.prefs.first_run = false;
        state.player.current = Some(sample_track());
        state.update.status = UpdateStatus::Available(sample_offer());
        state
    }

    fn run_frame(ctx: &Context, ui: &mut Md3eUi, state: &ViewState, time: f64, width: f32, height: f32) -> egui::FullOutput {
        let mut commands = Vec::new();
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(width, height))),
                time: Some(time),
                ..Default::default()
            },
            |root| ui.frame(root, state, &mut commands),
        );
        out.textures_delta.clear();
        out
    }

    fn banner_painted(output: &egui::FullOutput) -> bool {
        output.shapes.iter().any(|shape| match &shape.shape {
            egui::Shape::Text(text) => text.galley.text().contains("0.2.1"),
            _ => false,
        })
    }

    #[test]
    fn placement_never_intersects_top_bar_headers_or_player_bar() {
        for (w, h, bar_h, bar_margin, top_clear) in [
            (1280.0_f32, 900.0_f32, 64.0_f32, 16.0_f32, 88.0_f32), // Material desktop
            (1280.0, 900.0, 58.0, 14.0, 70.0),                     // Liquid Glass desktop
            (960.0, 720.0, 64.0, 16.0, 72.0),                      // Sea Glass expanded
            (640.0, 600.0, 64.0, 16.0, 88.0),                      // Narrow medium window
            (800.0, 400.0, 64.0, 16.0, 88.0),                      // Short window
        ] {
            let content = Rect::from_min_max(pos2(80.0, 0.0), pos2(w, h));
            let top_bar = Rect::from_min_max(pos2(content.left() + 16.0, 14.0), pos2(content.right() - 16.0, top_clear - 12.0));
            let bar_w = (content.width() - 32.0).min(960.0);
            let bar_rect = Rect::from_center_size(
                pos2(content.center().x, content.bottom() - bar_margin - bar_h * 0.5),
                vec2(bar_w, bar_h),
            );
            let p = compute_placement(content, Some(bar_rect), top_clear);
            let card = Rect::from_min_max(
                pos2(p.anchor.x - p.width, (p.anchor.y - 96.0).max(p.bounds.top())),
                p.anchor,
            );
            assert!(!card.intersects(top_bar), "{w}x{h}: banner {card:?} intersected top bar {top_bar:?}");
            assert!(!card.intersects(bar_rect), "{w}x{h}: banner {card:?} intersected player bar {bar_rect:?}");
            assert!(card.bottom() <= bar_rect.top() - BAR_GAP + 0.5, "{w}x{h}: insufficient gap above player bar");
            assert!(card.left() >= content.left() && card.right() <= content.right(), "{w}x{h}: banner overflowed content");
        }
    }

    #[test]
    fn snackbar_clearance_stacks_on_normal_and_narrow_and_shares_row_on_ultrawide() {
        let status = UpdateStatus::Available(sample_offer());
        // Narrow/normal content: centered snackbar would overlap bottom-right banner -> lift snackbar.
        let narrow = Rect::from_min_size(pos2(80.0, 0.0), vec2(900.0, 800.0));
        let banner = Rect::from_min_max(pos2(narrow.right() - 16.0 - 340.0, 600.0), pos2(narrow.right() - 16.0, 704.0));
        let clearance = snackbar_bottom_clearance(narrow, 96.0, Some(banner), &status);
        let snack_bottom_y = narrow.bottom() - clearance;
        assert!(
            snack_bottom_y <= banner.top() - SNACK_GAP + 0.5,
            "snackbar bottom {snack_bottom_y} must clear banner top {}",
            banner.top()
        );

        // Ultrawide content: centered snackbar (max 600dp) and bottom-right banner (340dp) do not overlap.
        let wide = Rect::from_min_size(pos2(240.0, 0.0), vec2(1680.0, 1080.0));
        let wide_banner = Rect::from_min_max(pos2(wide.right() - 16.0 - 340.0, 880.0), pos2(wide.right() - 16.0, 984.0));
        let wide_clearance = snackbar_bottom_clearance(wide, 96.0, Some(wide_banner), &status);
        assert_eq!(wide_clearance, 96.0, "ultrawide viewport should keep snackbar at base inset");
    }

    #[test]
    fn banner_is_deferred_while_now_playing_compact_mini_visualizer_or_first_run_is_open() {
        let ctx = test_ctx();
        let mut ui = Md3eUi::new();
        let mut state = state_with_update();

        // 1. Main shell (Home): banner is visible and clear of top bar & player bar.
        run_frame(&ctx, &mut ui, &state, 0.0, 1280.0, 900.0);
        let out = run_frame(&ctx, &mut ui, &state, 0.1, 1280.0, 900.0);
        assert!(banner_painted(&out), "update banner should render on main shell Home");
        let rect = ctx
            .memory(|m| m.area_rect(Id::new("md3e-update-banner")))
            .expect("md3e-update-banner rect");
        assert!(rect.top() >= 88.0, "banner {rect:?} must stay below top search bar");
        assert!(
            rect.bottom() <= ui.bar_rect.top() - 12.0,
            "banner {rect:?} must stay above floating player bar {:?}",
            ui.bar_rect
        );
        assert!(!rect.intersects(ui.bar_rect), "banner must never intersect player bar");

        // 2. Open Now Playing: banner is suppressed mid-transition AND fully open (never overlaps NP top-right buttons).
        ui.set_now_playing(&ctx, true);
        let mid = run_frame(&ctx, &mut ui, &state, 0.15, 1280.0, 900.0);
        assert!(!banner_painted(&mid), "update banner must be suppressed during Now Playing transition");
        let full_np = run_frame(&ctx, &mut ui, &state, 2.0, 1280.0, 900.0);
        assert!(!banner_painted(&full_np), "update banner must be suppressed while Now Playing is open");

        // 3. Close Now Playing: banner returns cleanly (deferred, not dismissed).
        ui.set_now_playing(&ctx, false);
        run_frame(&ctx, &mut ui, &state, 2.05, 1280.0, 900.0);
        let back = run_frame(&ctx, &mut ui, &state, 4.0, 1280.0, 900.0);
        assert!(banner_painted(&back), "update banner must reappear after closing Now Playing");

        // 4. Compact mini-mode (embedded Now Playing): banner is suppressed.
        let mini = run_frame(&ctx, &mut ui, &state, 4.1, 420.0, 700.0);
        assert!(!banner_painted(&mini), "update banner must be suppressed in Compact mini-player mode");

        // 5. Visualizer open: banner is suppressed.
        ui.chrome.visualizer = true;
        let viz = run_frame(&ctx, &mut ui, &state, 4.2, 1280.0, 900.0);
        assert!(!banner_painted(&viz), "update banner must be suppressed while visualizer is open");
        ui.chrome.visualizer = false;

        // 6. First run onboarding: banner is suppressed.
        state.prefs.first_run = true;
        let fr = run_frame(&ctx, &mut ui, &state, 4.3, 1280.0, 900.0);
        assert!(!banner_painted(&fr), "update banner must be suppressed during first-run onboarding");
    }

    #[test]
    fn banner_clears_top_controls_and_player_bar_across_all_pages_themes_and_widths() {
        let routes = [
            Route::Home,
            Route::Library(LibraryTab::All),
            Route::Downloads(DownloadsTab::Active),
            Route::Stats,
            Route::Settings,
        ];
        let designs = [Design::Md3e, Design::SeaGlass, Design::Glass];

        for design in designs {
            for width in [640.0_f32, 960.0, 1280.0] {
                let ctx = test_ctx();
                let mut ui = Md3eUi::new();
                let mut state = state_with_update();
                state.prefs.design = design;
                let mut t = 0.0;
                for route in &routes {
                    let mut cmds = Vec::new();
                    ui.navigate(&ctx, route.clone(), &mut cmds);
                    run_frame(&ctx, &mut ui, &state, t, width, 760.0);
                    t += 0.1;
                    let out = run_frame(&ctx, &mut ui, &state, t, width, 760.0);
                    t += 0.1;
                    assert!(
                        banner_painted(&out),
                        "design={design:?} width={width} route={route:?}: banner should be visible"
                    );
                    let banner = ctx
                        .memory(|m| m.area_rect(Id::new("md3e-update-banner")))
                        .expect("banner rect");
                    // Top search bar + page header top-right controls zone (top 140 dp of content).
                    let top_controls = Rect::from_min_max(
                        pos2(ui.content_rect.left(), ui.content_rect.top()),
                        pos2(ui.content_rect.right(), ui.content_rect.top() + 140.0),
                    );
                    assert!(
                        !banner.intersects(top_controls),
                        "design={design:?} width={width} route={route:?}: banner {banner:?} overlapped top controls {top_controls:?}"
                    );
                    assert!(
                        !banner.intersects(ui.bar_rect),
                        "design={design:?} width={width} route={route:?}: banner {banner:?} overlapped player bar {:?}",
                        ui.bar_rect
                    );
                    assert!(
                        banner.bottom() <= ui.bar_rect.top() - 12.0,
                        "design={design:?} width={width} route={route:?}: banner {banner:?} too close to player bar {:?}",
                        ui.bar_rect
                    );
                    assert!(
                        banner.left() >= ui.content_rect.left() - 0.5 && banner.right() <= ui.content_rect.right() + 0.5,
                        "design={design:?} width={width} route={route:?}: banner {banner:?} escaped content {:?}",
                        ui.content_rect
                    );
                }
            }
        }
    }

    #[test]
    fn banner_never_intersects_visible_snackbar_on_narrow_and_normal_viewports() {
        for width in [680.0_f32, 1100.0] {
            let ctx = test_ctx();
            let mut ui = Md3eUi::new();
            let mut state = state_with_update();
            state.toasts.push(Toast {
                id: 42,
                text: "Добавлено в Любимые".to_owned(),
                action: None,
                open: None,
                at: std::time::Instant::now(),
                kind: ToastKind::Success,
                long: false,
                again: 0,
            });
            // Step a few frames so the snackbar spring settles.
            for step in 0..8 {
                run_frame(&ctx, &mut ui, &state, step as f64 * 0.25, width, 800.0);
            }
            let banner = ctx
                .memory(|m| m.area_rect(Id::new("md3e-update-banner")))
                .expect("banner rect");
            let toast_id = Id::new("toasts").with(("area", 42_u64));
            let toast = ctx
                .memory(|m| m.area_rect(toast_id))
                .expect("snackbar area rect");
            assert!(
                !banner.intersects(toast),
                "width={width}: update banner {banner:?} intersected snackbar {toast:?}"
            );
            assert!(
                toast.bottom() <= banner.top() - 4.0,
                "width={width}: snackbar {toast:?} should sit cleanly above banner {banner:?}"
            );
        }
    }
}
