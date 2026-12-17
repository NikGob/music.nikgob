//! Floating MD3E update card shown when a newer GitHub Release is available,
//! downloading, or ready to install.

use egui::{Align, Align2, Area, Context, CornerRadius, Id, Layout, Order, Rect, Stroke, Ui, pos2, vec2};
use nikgob_view::{Command, UpdateStatus, ViewState};

use crate::{
    Icon, Theme, TypeRole,
    components::{Button, IconButton, Size, Style},
    tokens::shape,
};

const BANNER_W: f32 = 340.0;
const MARGIN: f32 = 16.0;

/// Draws the unobtrusive top-right update card when an update banner should be visible.
pub(crate) fn show(ctx: &Context, content: Rect, state: &ViewState, out: &mut Vec<Command>) -> Option<Rect> {
    if !state.update.banner_visible() {
        return None;
    }
    let u = nikgob_core::i18n::update();
    let theme = Theme::get(ctx);
    let s = theme.scheme;
    let glass = crate::glass::on(ctx);
    let notes_id = Id::new("update-banner-notes");
    let mut show_notes = ctx.data(|d| d.get_temp::<bool>(notes_id).unwrap_or(false));

    let width = BANNER_W.min((content.width() - MARGIN * 2.0).max(240.0));
    let anchor = pos2(content.right() - MARGIN, content.top() + MARGIN);

    let resp = Area::new(Id::new("md3e-update-banner"))
        .order(Order::Foreground)
        .pivot(Align2::RIGHT_TOP)
        .fixed_pos(anchor)
        .default_width(width)
        .constrain_to(content.shrink(8.0))
        .show(ctx, |ui| {
            ui.set_width(width);
            let fill = if glass {
                s.surface_container_high.gamma_multiply(0.92)
            } else {
                s.surface_container_high
            };
            let frame = egui::Frame::new()
                .fill(fill)
                .stroke(Stroke::new(1.0, s.outline_variant))
                .corner_radius(CornerRadius::same(shape::LARGE as u8))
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
                            .max_height(130.0)
                            .show(ui, |ui| {
                                ui.label(TypeRole::BodySmall.style().rich_para(&offer.notes, s.on_surface_variant));
                            });
                    }

                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let primary_label = if offer.can_auto_install {
                            u.download_btn
                        } else {
                            u.open_release_btn
                        };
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
                    ui.horizontal(|ui| {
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
