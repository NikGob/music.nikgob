//! Compact top update pill for mobile / Android when a new GitHub Release
//! is available, downloading, or ready to launch the APK installer.

use egui::{Align, Area, CornerRadius, Id, Layout, Order, Rect, Stroke, pos2, vec2};
use nikgob_md3e::{
    Icon, Theme, TypeRole,
    components::{Button, IconButton, Size, Style},
    tokens::shape,
};
use nikgob_view::{Command, UpdateStatus, ViewState};

pub(crate) fn show(ui: &mut egui::Ui, full: Rect, top_inset: f32, state: &ViewState, out: &mut Vec<Command>) {
    if !state.update.banner_visible() {
        return;
    }
    let ctx = ui.ctx().clone();
    let u = nikgob_core::i18n::update();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let margin = 12.0;
    let width = (full.width() - margin * 2.0).max(200.0);
    let pos = pos2(full.left() + margin, full.top() + top_inset + 8.0);

    Area::new(Id::new("mobile-update-banner"))
        .order(Order::Foreground)
        .fixed_pos(pos)
        .default_width(width)
        .show(&ctx, |ui| {
            ui.set_width(width);
            egui::Frame::new()
                .fill(s.surface_container_high)
                .stroke(Stroke::new(1.0, s.outline_variant))
                .corner_radius(CornerRadius::same(shape::LARGE as u8))
                .inner_margin(egui::Margin::symmetric(12, 10))
                .show(ui, |ui| match &state.update.status {
                    UpdateStatus::Available(offer) => {
                        ui.horizontal(|ui| {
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
                            });
                        });
                    }
                    UpdateStatus::Downloading { version, received, total } => {
                        let pct = total
                            .filter(|&t| t > 0)
                            .map(|t| format!(" {}%", (received.saturating_mul(100) / t).min(100)))
                            .unwrap_or_default();
                        ui.label(
                            TypeRole::LabelMedium
                                .style()
                                .rich(format!("{} v{}{pct}", u.downloading, version), s.on_surface),
                        );
                        ui.add_space(6.0);
                        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 4.0), egui::Sense::hover());
                        let r = CornerRadius::same(2);
                        ui.painter().rect_filled(rect, r, s.surface_container_highest);
                        let frac = total
                            .filter(|&t| t > 0)
                            .map_or(0.35, |t| (*received as f32 / t as f32).clamp(0.02, 1.0));
                        ui.painter().rect_filled(
                            Rect::from_min_size(rect.min, vec2(rect.width() * frac, rect.height())),
                            r,
                            s.primary,
                        );
                    }
                    UpdateStatus::ReadyToInstall { version, .. } => {
                        ui.horizontal(|ui| {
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
                                if ui
                                    .add(
                                        Button::new(u.install_apk_btn)
                                            .id_salt("m-upd-install")
                                            .style(Style::Filled)
                                            .size(Size::Xs),
                                    )
                                    .clicked()
                                {
                                    out.push(Command::InstallReadyUpdate);
                                }
                            });
                        });
                    }
                    _ => {}
                });
        });
}
