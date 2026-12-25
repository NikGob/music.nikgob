//! Native phone Mesh destination. Cards follow the live view, including when a
//! selected peer changes its name, starts playing, or leaves the network.

use egui::{Color32, Context, Id, Rect, Response, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::mesh::{fmt_forget_in, fmt_forget_text_in, fmt_free_in, fmt_low_space_in};
use nikgob_core::i18n::{Locale, common_in, mesh_in, mobile_in};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{
    BottomSheet, Button, Dialog, DialogAction, Divider, IconButton, Size, Style, Switch, TextField,
    anim, button::Colors, dialog::DESTRUCTIVE_COOLDOWN_S, wavy_progress,
    wavy_progress_indeterminate,
};
use nikgob_md3e::screens::{phone, tv_pair_dialog};
use nikgob_md3e::{Icon, Theme, TypeRole, TypeStyle};
use nikgob_view::{
    ApiActor, ApiTokenView, Command, FAVORITES_CAP_DEFAULT, LIKED_PLAYLIST, MeshForgetAsk, MeshKind, MeshNodeView,
    MeshPlaying, MeshProfile, MeshScope, MeshTransfer, MeshView, RemoteHow, Status, ViewState,
    free_in, size_in,
};

use crate::pair::{self, JoinMeCopy, JoinMePlateOpts};
use crate::parts::{self, PageOut};
use crate::settings::{self, settings_text, words};
use crate::{PageFrame, detail, tv_pair};

#[derive(Default)]
pub struct MeshPage {
    passport_open: bool,
    // Keep the content during the sheet's closing animation.
    peer_id: Option<String>,
    rename: Option<String>,
    settings_open: bool,
    name: String,
    leave_confirm: bool,
    rotate_confirm: bool,
    forget_open: bool,
    forget_ask: Option<MeshForgetAsk>,
    purge_ask: Option<settings::PurgeAsk>,
    copied: Option<(JoinMeCopy, f64)>,
}

fn profile_rank(profile: MeshProfile) -> u8 {
    match profile {
        MeshProfile::Full => 3,
        MeshProfile::Library => 2,
        MeshProfile::Favorites { .. } => 1,
        MeshProfile::SoundOnly => 0,
    }
}

fn phone_profiles(current: MeshProfile) -> [MeshProfile; 3] {
    let cap_bytes = match current {
        MeshProfile::Favorites { cap_bytes } => cap_bytes,
        _ => FAVORITES_CAP_DEFAULT,
    };
    [
        MeshProfile::Library,
        MeshProfile::Favorites { cap_bytes },
        MeshProfile::SoundOnly,
    ]
}

fn profile_label(profile: MeshProfile, loc: Locale) -> &'static str {
    let m = mesh_in(loc);
    match profile {
        MeshProfile::Full => m.profile_full,
        MeshProfile::Library => m.profile_library,
        MeshProfile::Favorites { .. } => m.favorites,
        MeshProfile::SoundOnly => m.profile_sound_only,
    }
}

fn profile_selector(
    ui: &mut Ui,
    node: &MeshNodeView,
    loc: Locale,
    phone: bool,
) -> Option<MeshProfile> {
    let [library, favorites, audio] = phone_profiles(node.profile);
    let all = [MeshProfile::Full, library, favorites, audio];
    let options = &all[usize::from(phone)..];
    if phone && node.profile == MeshProfile::Full {
        note(
            ui,
            words(loc)(
                "Выбери профиль для телефона",
                "Choose a phone storage profile",
            ),
        );
        ui.add_space(8.0);
    }
    let labels = all.map(|profile| profile_label(profile, loc));
    // Four long labels have more room in two connected pairs on compact screens.
    let columns = if !phone && ui.available_width() < 400.0 {
        2
    } else {
        options.len()
    };
    let mut picked = None;
    for (row, chunk) in options.chunks(columns).enumerate() {
        if row > 0 {
            ui.add_space(4.0);
        }
        let start = usize::from(phone) + row * columns;
        let selected = chunk
            .iter()
            .position(|&p| p == node.profile)
            .unwrap_or(chunk.len());
        let rect = slot(ui, 48.0);
        if let Some(i) = settings::segmented_bar(
            ui,
            ("mesh-profile", node.id.as_str(), row),
            rect,
            &labels[start..start + chunk.len()],
            selected,
        ) {
            picked = Some(chunk[i]);
        }
    }
    picked
}

fn transfer_line(transfer: MeshTransfer, loc: Locale) -> String {
    let t = words(loc);
    let done = size_in(loc, transfer.done);
    let amount = if transfer.total > 0 {
        format!(
            "{done} {} {}",
            mesh_in(loc).size_of,
            size_in(loc, transfer.total)
        )
    } else {
        done
    };
    if transfer.paused {
        format!("{} · {amount}", t("Пауза", "Paused"))
    } else if transfer.speed > 0 {
        format!(
            "{amount} · {}/{}",
            size_in(loc, transfer.speed),
            t("с", "s")
        )
    } else {
        amount
    }
}

fn this_mesh_subtitle(mesh: &MeshView, loc: Locale) -> String {
    let t = words(loc);
    if !mesh.paired {
        return t("Не связано с другими устройствами", "Not paired yet").to_owned();
    }
    if let Some(transfer) = mesh.this.transfer {
        return transfer_line(transfer, loc);
    }
    if let Some(copy) = mesh.this.copy.filter(|c| c.goal > 0) {
        let goal = size_in(loc, copy.goal);
        if copy.done >= copy.goal {
            return format!("{} · {goal}", t("Синхронизировано", "Synced"));
        }
        return format!(
            "{} {} {} {goal}",
            t("Скопировано", "Copied"),
            size_in(loc, copy.done),
            mesh_in(loc).size_of
        );
    }
    t("Подключено к Mesh", "Connected to Mesh").to_owned()
}

fn guest_tvs(state: &ViewState) -> impl Iterator<Item = &ApiTokenView> {
    state.api.tokens.iter().filter(|token| {
        !token.revoked
            && token.actor == ApiActor::Guest
            && !nikgob_view::is_mcp_token(&token.name)
    })
}

pub(crate) fn mesh_subtitle(state: &ViewState, loc: Locale) -> String {
    let t = words(loc);
    let mesh = &state.mesh;
    let mut status = if !mesh.enabled {
        t("Mesh выключена", "Mesh off").to_owned()
    } else if mesh.error.is_some() {
        t("Ошибка Mesh", "Mesh error").to_owned()
    } else if !mesh.running {
        t("Запуск Mesh", "Starting Mesh").to_owned()
    } else if !mesh.paired {
        t("Нет связанных устройств", "No paired devices").to_owned()
    } else if mesh.awaiting_ring_key {
        mesh_in(loc).awaiting_ring_key_title.to_owned()
    } else if mesh.this.transfer.is_some() || mesh.this.copy.is_some_and(|c| c.done < c.goal) {
        this_mesh_subtitle(mesh, loc)
    } else {
        let online = mesh.nodes.iter().filter(|node| node.online).count();
        let total = mesh.nodes.len();
        let profile = profile_label(mesh.this.profile, loc);
        match loc {
            Locale::Ru => format!("В сети {online} из {total} · {profile}"),
            Locale::En => format!("{online} of {total} online · {profile}"),
        }
    };
    if !mesh.enabled || !mesh.paired {
        let count = guest_tvs(state).count();
        if count > 0 {
            status.push_str(&format!(" · {} · {count}", t("Гостевые ТВ", "Guest TVs")));
        }
    }
    status
}

fn kind(kind: MeshKind, loc: Locale) -> &'static str {
    let m = mesh_in(loc);
    match kind {
        MeshKind::Pc => m.kind_pc,
        MeshKind::Pi => m.kind_pi,
        MeshKind::Phone => m.kind_phone,
        MeshKind::Tv => m.kind_tv,
        MeshKind::Server => m.kind_server,
    }
}

fn local_name(mesh: &MeshView, loc: Locale) -> &str {
    [mesh.name_setting.trim(), mesh.this.name.trim()]
        .into_iter()
        .find(|name| !name.is_empty())
        .unwrap_or(mobile_in(loc).this_phone)
}

fn track_line(track: &MeshPlaying, loc: Locale) -> String {
    let m = mesh_in(loc);
    let status = if track.paused { m.paused } else { m.playing };
    let artists = track.artists.join(", ");
    if artists.is_empty() {
        format!("{status} · {}", track.title)
    } else {
        format!("{status} · {artists} — {}", track.title)
    }
}

fn low_space(node: &MeshNodeView) -> bool {
    node.profile.stores() && node.storage.is_some_and(|disk| disk.free < 2 << 30)
}

fn peer_subtitle(node: &MeshNodeView, loc: Locale) -> (String, bool) {
    if let Some(track) = node.playing.as_ref().filter(|_| node.online) {
        return (track_line(track, loc), false);
    }
    if let Some(transfer) = node.transfer {
        return (transfer_line(transfer, loc), false);
    }
    let t = words(loc);
    let status = if node.online {
        t("В сети", "Online")
    } else {
        t("Не в сети", "Offline")
    };
    let mut sub = format!("{status} · {}", profile_label(node.profile, loc));
    if let Some(disk) = node.storage.filter(|_| node.profile.stores()) {
        sub.push_str(" · ");
        if low_space(node) {
            sub.push_str(&fmt_low_space_in(loc, &free_in(loc, disk.free)));
        } else {
            sub.push_str(&size_in(loc, disk.used));
        }
    }
    (sub, low_space(node))
}

fn back_here(state: &ViewState) -> Option<Command> {
    let target = state.target.as_ref()?;
    let transfer = state.mesh.node(&target.node_id).is_some_and(|n| {
        n.online
            && (target.how == RemoteHow::Transferred
                || n.playing.is_some()
                || state.player.current.is_some())
    });
    Some(if transfer {
        Command::OutputTransfer { node_id: None }
    } else {
        Command::OutputDetach
    })
}

fn slot(ui: &mut Ui, height: f32) -> Rect {
    ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover())
        .0
}

fn square(row: Rect) -> Rect {
    Rect::from_center_size(pos2(row.right() - 24.0, row.center().y), vec2(48.0, 48.0))
}

fn label(ui: &mut Ui, value: &str, style: TypeStyle, color: Color32) {
    let g = settings_text(ui, value, style, color, ui.available_width());
    let rect = slot(ui, g.size().y);
    ui.painter().galley(rect.min, g, color);
}

fn note(ui: &mut Ui, value: &str) {
    label(
        ui,
        value,
        TypeRole::BodyMedium.style(),
        Theme::get(ui.ctx()).scheme.on_surface_variant,
    );
}

fn heading(ui: &mut Ui, value: &str) {
    label(
        ui,
        value,
        TypeRole::TitleSmall.emphasized(),
        Theme::get(ui.ctx()).scheme.primary,
    );
}

fn section(ui: &mut Ui, value: &str) {
    ui.add_space(if ui.min_rect().height() <= 0.0 {
        12.0
    } else {
        20.0
    });
    let s = Theme::get(ui.ctx()).scheme;
    let g = settings_text(
        ui,
        value,
        TypeRole::TitleSmall.emphasized(),
        s.primary,
        ui.available_width() - 64.0,
    );
    let r = slot(ui, g.size().y + 8.0);
    ui.painter().galley(r.min + vec2(32.0, 0.0), g, s.primary);
}

fn card(
    ui: &mut Ui,
    fill: Color32,
    index: usize,
    count: usize,
    content: impl FnOnce(&mut Ui),
) -> Rect {
    if index > 0 {
        ui.add_space(2.0);
    }
    let [nw, ne, se, sw] = settings::row_radii(index, count)
        .0
        .map(|radius| radius as u8);
    egui::Frame::NONE
        .outer_margin(egui::Margin::symmetric(16, 0))
        .inner_margin(egui::Margin::symmetric(12, 12))
        .corner_radius(egui::CornerRadius { nw, ne, se, sw })
        .fill(fill)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            content(ui);
        })
        .response
        .rect
        .shrink2(vec2(16.0, 0.0))
}

/// Measure both lines before placing the avatar and trailing control. A name,
/// playback line, or translated label can wrap independently.
struct DeviceRow<'a> {
    salt: &'a str,
    name: &'a str,
    subtitle: &'a str,
    kind: MeshKind,
    online: bool,
    playing: bool,
    guest: bool,
    warning: bool,
}

impl<'a> DeviceRow<'a> {
    fn new(salt: &'a str, name: &'a str, subtitle: &'a str, kind: MeshKind) -> Self {
        Self {
            salt,
            name,
            subtitle,
            kind,
            online: true,
            playing: false,
            guest: false,
            warning: false,
        }
    }

    fn peer(node: &'a MeshNodeView, subtitle: &'a str) -> Self {
        Self {
            online: node.online,
            playing: node.online && node.playing.as_ref().is_some_and(|p| !p.paused),
            guest: node.scope == MeshScope::Guest,
            ..Self::new(&node.id, &node.name, subtitle, node.kind)
        }
    }

    fn show(&self, ui: &mut Ui, loc: Locale, avatar: f32, trailing: f32) -> Rect {
        let s = Theme::get(ui.ctx()).scheme;
        let text_width = ui.available_width() - avatar - 12.0 - trailing;
        let name = if self.name.trim().is_empty() {
            kind(self.kind, loc)
        } else {
            self.name
        };
        let badge = self.guest.then(|| {
            settings_text(
                ui,
                mesh_in(loc).guest,
                TypeRole::LabelMedium.emphasized(),
                s.on_secondary_container,
                text_width,
            )
        });
        let badge_w = badge.as_ref().map_or(0.0, |g| g.size().x + 22.0);
        let title = settings_text(
            ui,
            name,
            TypeRole::TitleMedium.emphasized(),
            s.on_surface,
            text_width - badge_w,
        );
        let ink = if self.warning {
            s.error
        } else {
            s.on_surface_variant
        };
        let subtitle = settings_text(
            ui,
            self.subtitle,
            TypeRole::BodyMedium.style(),
            ink,
            text_width,
        );
        let title_h = title.size().y.max(24.0);
        let height = title_h + 2.0 + subtitle.size().y;
        let row = slot(ui, height.max(48.0));
        let center = pos2(row.left() + avatar * 0.5, row.center().y);
        phone::device_avatar(
            ui,
            center,
            avatar,
            self.salt,
            self.kind,
            self.online,
            self.playing,
        );
        let at = pos2(row.left() + avatar + 12.0, center.y - height * 0.5);
        if let Some(g) = badge {
            let pill = Rect::from_min_size(
                at + vec2(title.size().x + 6.0, 0.0),
                vec2(g.size().x + 16.0, 24.0),
            );
            paint::container(
                ui.painter(),
                pill,
                Radii::all(12.0),
                s.secondary_container,
                Stroke::NONE,
            );
            ui.painter()
                .galley(pill.center() - g.size() * 0.5, g, s.on_secondary_container);
        }
        ui.painter().galley(at, title, s.on_surface);
        ui.painter()
            .galley(at + vec2(0.0, title_h + 2.0), subtitle, ink);
        row
    }
}

fn add_device(ui: &mut Ui, loc: Locale) -> Response {
    ui.add_space(16.0);
    let btn = slot(ui, Size::M.height()).shrink2(vec2(16.0, 0.0));
    let button = Button::new(mesh_in(loc).add_device)
        .icon(Icon::Add)
        .style(Style::Tonal)
        .size(Size::M)
        .min_width(btn.width())
        .id_salt("mesh-add-device");
    let response = parts::put(ui, btn, button);
    if response.clicked() {
        tv_pair_dialog::request_open_add_device(ui.ctx());
    }
    response
}

fn guest_tv(ui: &mut Ui, loc: Locale, tv: &ApiTokenView, out: &mut Vec<Command>) -> Response {
    let sub = words(loc)("Гостевой доступ", "Guest access");
    let row = DeviceRow::new(&tv.id, &tv.name, sub, MeshKind::Tv).show(ui, loc, 40.0, 52.0);
    let disconnect = IconButton::new(Icon::Close)
        .size(Size::S)
        .style(Style::Standard)
        .tooltip(words(loc)("Отключить телевизор", "Disconnect TV"))
        .id_salt(("mesh-tv-revoke", tv.id.as_str()));
    let response = parts::put(ui, square(row), disconnect);
    if response.clicked() {
        out.push(Command::ApiRevokeToken(tv.id.clone()));
    }
    response
}

fn pins(ui: &mut Ui, loc: Locale, state: &ViewState, out: &mut Vec<Command>) {
    let node = &state.mesh.this;
    let title = words(loc)("Избранное на устройстве", "Favorites on this device");
    settings::group(ui, title, |group| {
        let mut toggle = |id, name: &str, on| {
            if group.switch(("mesh-pin", id), name, "", on, true).is_some() {
                out.push(Command::MeshSetPins {
                    node_id: node.id.clone(),
                    pins: detail::toggle_pin(&node.pins, id),
                });
            }
        };
        toggle(LIKED_PLAYLIST, mesh_in(loc).liked, node.pins.liked);
        for pl in state
            .library
            .playlists
            .iter()
            .filter(|pl| pl.id != LIKED_PLAYLIST && !pl.pinned)
        {
            toggle(pl.id, &pl.name, node.pins.playlists.contains(&pl.id));
        }
    });
}

impl MeshPage {
    pub fn show(
        &mut self,
        ui: &mut Ui,
        frame: PageFrame,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) -> PageOut {
        let mut page = PageOut::default();
        let loc = state.prefs.resolved_locale();
        let t = words(loc);
        let m = mesh_in(loc);
        let mesh = &state.mesh;
        let s = Theme::get(ui.ctx()).scheme;
        let head = Rect::from_min_size(
            frame.rect.min + vec2(0.0, frame.top),
            vec2(frame.rect.width(), parts::BAR_H),
        );
        let title = settings_text(
            ui,
            "Mesh",
            TypeRole::TitleLarge.emphasized(),
            s.on_surface,
            head.width() - 72.0,
        );
        ui.painter().galley(
            pos2(head.left() + 16.0, head.center().y - title.size().y * 0.5),
            title,
            s.on_surface,
        );
        let gear = IconButton::new(Icon::Settings)
            .size(Size::S)
            .id_salt("mesh-open-settings");
        if parts::put(ui, square(head.shrink2(vec2(4.0, 0.0))), gear).clicked() {
            self.settings_open = true;
            self.name = local_name(mesh, loc).to_owned();
        }

        let body = frame.rect.with_min_y(head.bottom());
        let mut child = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-mesh"));
        child.set_clip_rect(body.intersect(ui.clip_rect()));
        crate::scroll(&child, "phone-mesh-scroll", frame.reset).show(&mut child, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if !mesh.enabled {
                ui.add_space(12.0);
                card(ui, s.surface_container, 0, 1, |ui| {
                    label(
                        ui,
                        m.mesh_off,
                        TypeRole::TitleMedium.emphasized(),
                        s.on_surface,
                    );
                    ui.add_space(16.0);
                    if ui
                        .add(
                            Button::new(m.turn_on)
                                .style(Style::Filled)
                                .size(Size::M)
                                .min_width(ui.available_width())
                                .id_salt("mesh-enable"),
                        )
                        .clicked()
                    {
                        out.push(Command::MeshSetEnabled(true));
                    }
                });
            } else {
                if let Some(err) = &mesh.error {
                    card(ui, s.error_container, 0, 1, |ui| {
                        label(
                            ui,
                            &err.text_in(loc),
                            TypeRole::BodyMedium.style(),
                            s.on_error_container,
                        );
                    });
                }
                section(ui, t("Это устройство", "This device"));
                card(ui, s.surface_container, 0, 1, |ui| {
                    self.this_device(ui, loc, state, out, &mut page);
                });
                if mesh.paired
                    && !mesh.this.id.is_empty()
                    && matches!(mesh.this.profile, MeshProfile::Favorites { .. })
                {
                    pins(ui, loc, state, out);
                }
                if mesh.paired && !mesh.nodes.is_empty() {
                    section(ui, t("Устройства в сети", "Devices in network"));
                    let mut nodes: Vec<_> = mesh.nodes.iter().collect();
                    nodes.sort_by_key(|n| !n.online);
                    for (i, node) in nodes.into_iter().enumerate() {
                        let rect = card(ui, s.surface_container, i, mesh.nodes.len(), |ui| {
                            let (sub, warning) = peer_subtitle(node, loc);
                            let mut peer = DeviceRow::peer(node, &sub);
                            peer.warning = warning;
                            let row = peer.show(ui, loc, 40.0, 32.0);
                            let icon = Rect::from_center_size(
                                row.right_center() - vec2(12.0, 0.0),
                                vec2(24.0, 24.0),
                            );
                            Icon::ChevronRight
                                .widget(false, s.on_surface_variant, 24.0)
                                .paint_at(ui, icon);
                        });
                        let id = Id::new(("mesh-peer", node.id.as_str()));
                        let tap = ui.interact(rect, id, Sense::click());
                        tap.widget_info(|| {
                            egui::WidgetInfo::labeled(egui::WidgetType::Button, true, &node.name)
                        });
                        if tap.is_pointer_button_down_on() {
                            paint::state_layer(
                                ui.painter(),
                                rect,
                                settings::row_radii(i, mesh.nodes.len()),
                                s.on_surface,
                                0.10,
                            );
                        }
                        if tap.clicked() {
                            self.peer_id = Some(node.id.clone());
                            self.passport_open = true;
                            self.rename = None;
                        }
                    }
                }
                if !mesh.nearby.is_empty() {
                    section(ui, m.nearby_devices);
                    for (i, nearby) in mesh.nearby.iter().enumerate() {
                        card(ui, s.surface_container, i, mesh.nearby.len(), |ui| {
                            let text = settings_text(
                                ui,
                                m.connect,
                                Size::S.label().style(),
                                s.primary,
                                ui.available_width(),
                            );
                            let width = text.size().x + 2.0 * Size::S.side_padding();
                            let row = DeviceRow::new(
                                &nearby.id,
                                &nearby.name,
                                kind(nearby.kind, loc),
                                nearby.kind,
                            )
                            .show(ui, loc, 40.0, width + 8.0);
                            let btn = Button::new(m.connect)
                                .style(Style::Tonal)
                                .size(Size::S)
                                .enabled(mesh.can_pair())
                                .id_salt(("mesh-connect", nearby.id.as_str()));
                            let rect = Rect::from_center_size(
                                row.right_center() - vec2(width * 0.5, 0.0),
                                vec2(width, 48.0),
                            );
                            if parts::put(ui, rect, btn).clicked() && mesh.can_pair() {
                                tv_pair::request_open_nearby(ui.ctx(), &nearby.id);
                            }
                        });
                    }
                }
            }

            // TV access belongs to the API and can still be revoked with Mesh off.
            let count = guest_tvs(state).count();
            if count > 0 {
                section(ui, t("Гостевые ТВ", "Guest TVs"));
                for (i, tv) in guest_tvs(state).enumerate() {
                    card(ui, s.surface_container, i, count, |ui| {
                        guest_tv(ui, loc, tv, out);
                    });
                }
            }
            add_device(ui, loc);
            ui.add_space(24.0 + frame.bottom_pad);
        });
        page
    }

    fn this_device(
        &mut self,
        ui: &mut Ui,
        loc: Locale,
        state: &ViewState,
        out: &mut Vec<Command>,
        page: &mut PageOut,
    ) {
        let mesh = &state.mesh;
        let node = &mesh.this;
        let m = mesh_in(loc);
        let subtitle = this_mesh_subtitle(mesh, loc);
        let mut device = DeviceRow::new("mesh-this", local_name(mesh, loc), &subtitle, node.kind);
        device.playing = state.target.is_none() && state.player.status == Status::Playing;
        device.guest = mesh.is_guest();
        let row = device.show(
            ui,
            loc,
            44.0,
            if node.transfer.is_some() { 52.0 } else { 0.0 },
        );
        if let Some(transfer) = node.transfer {
            let icon = if transfer.paused {
                Icon::PlayArrow
            } else {
                Icon::Pause
            };
            let toggle = IconButton::new(icon)
                .size(Size::S)
                .id_salt("mesh-pause-transfer");
            if parts::put(ui, square(row), toggle).clicked() {
                out.push(Command::MeshPauseTransfer {
                    node_id: node.id.clone(),
                    paused: !transfer.paused,
                });
            }
        }
        if let Some(cmd) = back_here(state) {
            ui.add_space(12.0);
            if ui
                .add(
                    Button::new(m.back_here)
                        .style(Style::Tonal)
                        .id_salt("mesh-return"),
                )
                .clicked()
            {
                out.push(cmd);
            }
        }
        if mesh.paired && mesh.awaiting_ring_key {
            ui.add_space(12.0);
            pair::awaiting_key_block(ui, mesh, loc, out, "mesh-sync-ring-key");
        }
        if !mesh.paired && (mesh.join_qr_url.is_some() || mesh.code.is_some()) {
            ui.add_space(12.0);
            let opts = JoinMePlateOpts::new("mesh-this-join", pair::recent_copy(ui.ctx(), self.copied));
            if let Some((kind, value)) = pair::join_me_plate(ui, mesh, loc, opts) {
                page.copy_text = Some(value);
                self.copied = Some((kind, anim::now(ui.ctx())));
            }
        }
        if mesh.paired && !node.id.is_empty() {
            ui.add_space(12.0);
            if let Some(profile) = profile_selector(ui, node, loc, true) {
                self.change_profile(state, profile, out);
            }
        }
        if let Some(transfer) = node.transfer {
            ui.add_space(12.0);
            let width = ui.available_width();
            if transfer.total > 0 {
                wavy_progress(
                    ui,
                    "mesh-transfer",
                    transfer.done as f32 / transfer.total as f32,
                    width,
                );
            } else {
                wavy_progress_indeterminate(ui, width);
            }
        }
    }

    fn change_profile(&mut self, state: &ViewState, profile: MeshProfile, out: &mut Vec<Command>) {
        let node = &state.mesh.this;
        if node.id.is_empty()
            || profile == node.profile
            || !phone_profiles(node.profile).contains(&profile)
        {
            return;
        }
        out.push(Command::MeshSetProfile {
            node_id: node.id.clone(),
            profile,
        });
        let st = &state.downloads.storage;
        if profile_rank(profile) < profile_rank(node.profile)
            && settings::has_cleanup(st)
            && !st.cleaning_lossless
        {
            self.purge_ask = Some(settings::local_purge(st));
        }
    }
}

fn full_button(ui: &mut Ui, button: Button) -> bool {
    let rect = slot(ui, Size::M.height());
    parts::put(ui, rect, button.size(Size::M).min_width(rect.width())).clicked()
}

fn toggle_row(
    ui: &mut Ui,
    id: &'static str,
    text: &str,
    value: bool,
    enabled: bool,
) -> Option<bool> {
    let s = Theme::get(ui.ctx()).scheme;
    let ink = if enabled {
        s.on_surface
    } else {
        s.on_surface_variant
    };
    let g = settings_text(
        ui,
        text,
        TypeRole::BodyLarge.style(),
        ink,
        ui.available_width() - 68.0,
    );
    let rect = slot(ui, (g.size().y + 12.0).max(48.0));
    let hit = ui.interact(
        rect,
        Id::new(id),
        if enabled {
            Sense::click()
        } else {
            Sense::hover()
        },
    );
    ui.painter()
        .galley(rect.left_center() - vec2(0.0, g.size().y * 0.5), g, ink);
    let mut next = value;
    let sw = Rect::from_center_size(rect.right_center() - vec2(26.0, 0.0), vec2(52.0, 32.0));
    parts::put(
        ui,
        sw,
        Switch::new(&mut next)
            .enabled(enabled)
            .label(text)
            .id_salt(id),
    );
    (enabled && (next != value || hit.clicked())).then_some(!value)
}

fn name_editor(
    ui: &mut Ui,
    loc: Locale,
    name: &mut String,
    current: &str,
    peer: Option<&str>,
    out: &mut Vec<Command>,
) -> bool {
    let m = mesh_in(loc);
    let field = if peer.is_some() {
        m.name_label
    } else {
        m.device_name
    };
    let edit = TextField::new(name, field)
        .filled()
        .width(ui.available_width())
        .id_salt(("mesh-rename", peer))
        .show(ui);
    ui.add_space(12.0);
    let trimmed = name.trim();
    let changed = !trimmed.is_empty() && trimmed != current.trim();
    let save = Button::new(common_in(loc).save)
        .style(Style::Tonal)
        .enabled(changed)
        .id_salt(("mesh-save", peer));
    if (ui.add(save).clicked() || edit.submitted) && changed {
        out.push(Command::MeshRename {
            node_id: peer.map(str::to_owned),
            name: trimmed.to_owned(),
        });
        edit.response.surrender_focus();
        return true;
    }
    false
}

fn listen(
    ui: &mut Ui,
    state: &ViewState,
    node: &MeshNodeView,
    loc: Locale,
    out: &mut Vec<Command>,
) {
    let m = mesh_in(loc);
    if let Some(track) = node.playing.as_ref().filter(|_| node.online) {
        let s = Theme::get(ui.ctx()).scheme;
        ui.add_space(12.0);
        egui::Frame::NONE
            .fill(s.surface_container_high)
            .corner_radius(16)
            .inner_margin(12)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                label(
                    ui,
                    &track_line(track, loc),
                    TypeRole::BodyMedium.style(),
                    s.on_surface,
                );
            });
    }
    let target = state.target.as_ref().filter(|t| t.node_id == node.id);
    let session = node.online && node.playing.is_some();
    let there = if let Some(t) = target {
        ui.add_space(12.0);
        if full_button(
            ui,
            Button::new(m.back_here)
                .icon(Icon::Login)
                .id_salt("mesh-back-here"),
        ) && let Some(cmd) = back_here(state)
        {
            out.push(cmd);
        }
        node.online
            && t.how == RemoteHow::Attached
            && state.parked.as_ref().is_some_and(|p| p.current.is_some())
    } else {
        if session {
            ui.add_space(12.0);
            if full_button(
                ui,
                Button::new(m.remote)
                    .icon(Icon::Tune)
                    .style(Style::Filled)
                    .id_salt("mesh-remote"),
            ) {
                out.push(Command::OutputAttach {
                    node_id: node.id.clone(),
                });
            }
        }
        node.online
    };
    if there {
        let style = if session || target.is_some() {
            Style::Tonal
        } else {
            Style::Filled
        };
        ui.add_space(8.0);
        if full_button(
            ui,
            Button::new(m.play_there)
                .icon(Icon::SpeakerGroup)
                .style(style)
                .id_salt("mesh-play-there"),
        ) {
            out.push(Command::OutputTransfer {
                node_id: Some(node.id.clone()),
            });
        }
    }
}

fn storage(ui: &mut Ui, node: &MeshNodeView, loc: Locale, out: &mut Vec<Command>) {
    let m = mesh_in(loc);
    heading(ui, m.stores);
    ui.add_space(8.0);
    if let Some(profile) = profile_selector(ui, node, loc, node.kind == MeshKind::Phone) {
        out.push(Command::MeshSetProfile {
            node_id: node.id.clone(),
            profile,
        });
    }
    if let Some(disk) = node.storage {
        ui.add_space(12.0);
        let s = Theme::get(ui.ctx()).scheme;
        let free = free_in(loc, disk.free);
        let (space, ink) = if low_space(node) {
            (fmt_low_space_in(loc, &free), s.error)
        } else {
            (fmt_free_in(loc, &free), s.on_surface_variant)
        };
        let used = size_in(loc, disk.used);
        label(
            ui,
            &format!("{used} · {space}"),
            TypeRole::BodyMedium.style(),
            ink,
        );
    }
    for (key, value) in [
        (m.version, node.version.as_deref()),
        (m.address, node.addr.as_deref()),
    ] {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            ui.add_space(6.0);
            note(ui, &format!("{key} · {value}"));
        }
    }
}

// BottomSheet adds its own system inset and caps the body above the keyboard.
// Measure wrapping, including long names and sync errors, on its first spring frame.
fn sheet(
    ctx: &Context,
    id: &'static str,
    open: bool,
    blocked: bool,
    body: impl FnOnce(&mut Ui),
) -> bool {
    let height_key = Id::new(id).with("height");
    let height = ctx
        .data(|d| d.get_temp::<f32>(height_key))
        .unwrap_or(ctx.content_rect().height());
    let mut visible = open;
    BottomSheet::new(id)
        .max_width(520.0)
        .padding(16.0, 16.0)
        .height(height)
        .header_height(56.0)
        .escape(!blocked)
        .show(ctx, &mut visible, |ui| {
            if blocked || !open {
                ui.disable();
            }
            ui.spacing_mut().item_spacing.y = 0.0;
            body(ui);
            let measured = (ui.min_rect().height() + 28.0 + 8.0 + 16.0).ceil();
            if open && (measured - height).abs() >= 1.0 {
                ctx.data_mut(|d| d.insert_temp(height_key, measured));
                ctx.request_discard("Mesh sheet content changed");
            }
        });
    visible
}

impl MeshPage {
    pub fn has_overlay(&self) -> bool {
        self.passport_open
            || self.settings_open
            || self.leave_confirm
            || self.rotate_confirm
            || self.forget_open
            || self.purge_ask.is_some()
    }

    pub fn close_overlay(&mut self, state: &ViewState, out: &mut Vec<Command>) -> bool {
        if self.forget_open {
            self.forget_open = false;
            if self.forget_ask == state.mesh.forget_ask && let Some(ask) = &self.forget_ask {
                out.push(Command::MeshForgetAnswer { node_id: ask.node_id.clone(), forget: false });
            }
        } else if self.rotate_confirm {
            self.rotate_confirm = false;
        } else if self.leave_confirm {
            self.leave_confirm = false;
        } else if self.purge_ask.take().is_some() {
            return true;
        } else if self.settings_open {
            self.settings_open = false;
        } else if self.passport_open {
            if self.rename.take().is_none() {
                self.passport_open = false;
            }
        } else {
            return false;
        }
        true
    }

    pub fn show_overlays(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        let mesh = &state.mesh;
        if !mesh.paired || !mesh.ring_holder {
            self.rotate_confirm = false;
        }
        if !mesh.paired {
            self.leave_confirm = false;
        }
        let peer = self.peer_id.as_deref().and_then(|id| mesh.node(id));
        if peer.is_none() {
            self.passport_open = false;
            self.peer_id = None;
            self.rename = None;
        }
        let blocked = self.forget_open
            || self.purge_ask.is_some()
            || self.leave_confirm
            || self.rotate_confirm;
        let visible = sheet(
            ctx,
            "phone-mesh-passport",
            self.passport_open,
            blocked,
            |ui| {
                if let Some(node) = peer {
                    self.passport(ui, state, node, out);
                }
            },
        );
        if !blocked {
            self.passport_open &= visible;
        }
        let visible = sheet(
            ctx,
            "phone-mesh-settings",
            self.settings_open,
            blocked,
            |ui| {
                self.settings(ui, state, out);
            },
        );
        if blocked {
            if !visible && self.settings_open {
                self.leave_confirm = false;
                self.rotate_confirm = false;
            }
        } else {
            self.settings_open &= visible;
        }
        if !self.settings_open {
            self.leave_confirm = false;
            self.rotate_confirm = false;
        }
        settings::show_purge_dialog(ctx, state, &mut self.purge_ask, out);
        self.security_dialogs(ctx, state, out);
        self.forget_dialog(ctx, state, out);
    }

    fn passport(
        &mut self,
        ui: &mut Ui,
        state: &ViewState,
        node: &MeshNodeView,
        out: &mut Vec<Command>,
    ) {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let holder = state.mesh.ring_holder;
        let mut peer = DeviceRow::peer(node, kind(node.kind, loc));
        peer.guest = false;
        let row = peer.show(ui, loc, 48.0, 100.0);
        let edit = IconButton::new(Icon::Edit)
            .size(Size::S)
            .id_salt("mesh-peer-edit");
        if parts::put(ui, square(row).translate(vec2(-48.0, 0.0)), edit).clicked() {
            self.rename = self.rename.is_none().then(|| node.name.clone());
        }
        let close = IconButton::new(Icon::Close)
            .size(Size::S)
            .id_salt("mesh-peer-close");
        if parts::put(ui, square(row), close).clicked() {
            self.passport_open = false;
        }
        if let Some(name) = &mut self.rename {
            ui.add_space(12.0);
            if name_editor(ui, loc, name, &node.name, Some(&node.id), out) {
                self.rename = None;
            }
        }
        listen(ui, state, node, loc, out);
        ui.add(Divider::new().margin(16.0));
        storage(ui, node, loc, out);
        ui.add(Divider::new().margin(12.0));
        if let Some(guest) = toggle_row(
            ui,
            "mesh-guest",
            m.guest,
            node.scope == MeshScope::Guest,
            holder,
        ) {
            out.push(Command::MeshSetScope {
                node_id: node.id.clone(),
                scope: if guest {
                    MeshScope::Guest
                } else {
                    MeshScope::Owner
                },
            });
        }
        if let Some(on) = toggle_row(
            ui,
            "mesh-sync",
            words(loc)("Синхронизация", "Sync"),
            !node.sync.off,
            true,
        ) {
            out.push(Command::MeshSetSync {
                node_id: node.id.clone(),
                on,
            });
        }
        if let Some(error) = &node.sync.error {
            label(
                ui,
                &error.text_in(loc),
                TypeRole::BodyMedium.style(),
                Theme::get(ui.ctx()).scheme.error,
            );
        }
        ui.add_space(16.0);
        let forget = Button::new(m.forget_device)
            .icon(Icon::Delete)
            .style(Style::Outlined)
            .enabled(holder)
            .id_salt("mesh-forget");
        if full_button(ui, forget) && holder {
            self.forget_ask = None;
            out.push(Command::MeshForget {
                node_id: node.id.clone(),
            });
            self.passport_open = false;
        }
    }

    fn settings(&mut self, ui: &mut Ui, state: &ViewState, out: &mut Vec<Command>) {
        let s = Theme::get(ui.ctx()).scheme;
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let mesh = &state.mesh;
        let title = settings_text(
            ui,
            m.mesh_settings_title,
            TypeRole::TitleLarge.emphasized(),
            s.on_surface,
            ui.available_width() - 52.0,
        );
        let row = slot(ui, title.size().y.max(48.0));
        ui.painter().galley(
            row.left_center() - vec2(0.0, title.size().y * 0.5),
            title,
            s.on_surface,
        );
        let close = IconButton::new(Icon::Close)
            .size(Size::S)
            .id_salt("mesh-settings-close");
        if parts::put(ui, square(row), close).clicked() {
            self.settings_open = false;
        }
        ui.add_space(8.0);
        if let Some(on) = toggle_row(ui, "mesh-enabled", m.mesh_network, mesh.enabled, true) {
            out.push(Command::MeshSetEnabled(on));
        }
        ui.add_space(12.0);
        name_editor(ui, loc, &mut self.name, local_name(mesh, loc), None, out);
        if mesh.paired {
            ui.add_space(8.0);
            ui.add(Divider::new());
            ui.add_space(8.0);
            heading(ui, m.security_section);
            ui.add_space(12.0);
            if full_button(
                ui,
                Button::new(m.leave_network)
                    .icon(Icon::Logout)
                    .style(Style::Outlined)
                    .id_salt("mesh-leave"),
            ) {
                self.leave_confirm = true;
            }
            if mesh.ring_holder {
                ui.add_space(12.0);
                let rotate = Button::new(m.rotate_key)
                    .icon(Icon::Refresh)
                    .style(Style::Outlined)
                    .colors(Colors {
                        content: s.error,
                        border: s.error,
                        container: Color32::TRANSPARENT,
                    })
                    .id_salt("mesh-rotate");
                if full_button(ui, rotate) {
                    self.rotate_confirm = true;
                }
            }
        }
    }

    fn security_dialogs(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let c = common_in(loc);
        let leave = Dialog::new("phone-mesh-leave-dialog", m.leave_network_title)
            .icon(Icon::Logout)
            .supporting(m.leave_network_body)
            .action(c.cancel)
            .action(m.leave_network_confirm)
            .show(ctx, &mut self.leave_confirm);
        if leave.action == Some(1) {
            out.push(Command::MeshLeave);
            self.settings_open = false;
        }
        let rotate = Dialog::new("phone-mesh-rotate-dialog", m.rotate_key_title)
            .icon(Icon::Refresh)
            .supporting(m.rotate_key_body)
            .action(c.cancel)
            .action_with(DialogAction::new(m.rotate_key_confirm).cooldown(3.0))
            .show(ctx, &mut self.rotate_confirm);
        if rotate.action == Some(1) {
            out.push(Command::MeshRotateKey);
            self.settings_open = false;
        }
    }

    fn forget_dialog(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
        // Retain an answered request until the runtime acknowledges it. Replacing
        // a visible warning must restart the countdown, even for the same peer.
        if self.forget_ask.is_none() {
            self.forget_ask.clone_from(&state.mesh.forget_ask);
            self.forget_open = self.forget_ask.is_some();
        }
        let Some(ask) = &self.forget_ask else { return };
        let replacing = self.forget_ask != state.mesh.forget_ask;
        self.forget_open &= !replacing;
        let loc = state.prefs.resolved_locale();
        let m = mesh_in(loc);
        let res = Dialog::new("phone-mesh-forget-dialog", fmt_forget_in(loc, &ask.name))
            .icon(Icon::Error)
            .supporting(fmt_forget_text_in(loc, ask.originals))
            .action(common_in(loc).cancel)
            .action_with(DialogAction::new(m.forget_anyway).cooldown(DESTRUCTIVE_COOLDOWN_S))
            .show(ctx, &mut self.forget_open);
        if replacing {
            self.forget_ask.clone_from(&state.mesh.forget_ask);
            self.forget_open = self.forget_ask.is_some();
            ctx.request_repaint();
        } else if res.action.is_some() || res.dismissed {
            out.push(Command::MeshForgetAnswer {
                node_id: ask.node_id.clone(),
                forget: res.action == Some(1),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pair::fixtures::join_ticket;
    use egui::{Event, Pos2};
    use nikgob_core::i18n::mesh::{fmt_awaiting_ring_key_from_in, fmt_ring_key_holder_outdated_in};
    use nikgob_core::i18n::settings_tabs_in;
    use nikgob_core::mesh_ticket::{pair_deep_link, pair_url};
    use nikgob_view::{ApiPreset, LangPref, MeshNearbyView, RemoteLink, RemoteTarget};

    fn tv() -> ApiTokenView {
        ApiTokenView {
            id: "guest-tv".into(),
            name: "LG OLED C3".into(),
            preset: ApiPreset::Read,
            actor: ApiActor::Guest,
            created_ms: 0,
            last_used_ms: None,
            revoked: false,
            hash: String::new(),
        }
    }

    fn peer() -> MeshNodeView {
        MeshNodeView {
            id: "pi".into(),
            name: "Living room".into(),
            kind: MeshKind::Pi,
            online: true,
            playing: Some(MeshPlaying {
                title: "Song".into(),
                paused: true,
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    struct Phone {
        ctx: Context,
        page: MeshPage,
        state: ViewState,
        time: f64,
        commands: Vec<Command>,
        copied: Option<String>,
        shapes: Vec<egui::epaint::ClippedShape>,
    }

    impl Phone {
        fn new() -> Self {
            let ctx = Context::default();
            let mut fonts = egui::FontDefinitions::default();
            nikgob_md3e::typography::install_fonts(&mut fonts);
            ctx.set_fonts(fonts);
            nikgob_md3e::icons::install(&ctx);
            Theme::default().install(&ctx);
            nikgob_md3e::set_phone(&ctx, true);
            let mut state = ViewState::default();
            state.prefs.language = LangPref::En;
            state.mesh.enabled = true;
            state.mesh.running = true;
            state.mesh.paired = true;
            state.mesh.ring_holder = true;
            state.mesh.this = MeshNodeView {
                id: "local".into(),
                name: "My phone".into(),
                kind: MeshKind::Phone,
                profile: MeshProfile::Library,
                ..Default::default()
            };
            Self {
                ctx,
                state,
                page: MeshPage::default(),
                time: 0.0,
                commands: vec![],
                copied: None,
                shapes: vec![],
            }
        }

        fn draw(&mut self, events: Vec<Event>) {
            self.time += 0.1;
            let rect = Rect::from_min_size(Pos2::ZERO, vec2(360.0, 1200.0));
            let input = egui::RawInput {
                time: Some(self.time),
                screen_rect: Some(rect),
                events,
                ..Default::default()
            };
            let mut output = self.ctx.run_ui(input, |root| {
                egui::CentralPanel::default()
                    .frame(egui::Frame::NONE)
                    .show(root, |ui| {
                        let frame = PageFrame {
                            rect,
                            top: 0.0,
                            bottom_pad: 80.0,
                            reset: false,
                        };
                        let page = self.page.show(ui, frame, &self.state, &mut self.commands);
                        if page.copy_text.is_some() {
                            self.copied = page.copy_text;
                        }
                        self.page
                            .show_overlays(ui.ctx(), &self.state, &mut self.commands);
                    });
            });
            output.textures_delta.clear();
            self.shapes = output.shapes;
        }

        fn settle(&mut self) {
            for _ in 0..6 {
                self.draw(vec![]);
            }
        }

        fn text(&self, value: &str) -> Option<Pos2> {
            self.shapes.iter().rev().find_map(|s| match &s.shape {
                egui::Shape::Text(txt) if txt.galley.text() == value => {
                    Some(txt.galley.rect.translate(txt.pos.to_vec2()).center())
                }
                _ => None,
            })
        }

        fn tap_at(&mut self, pos: Pos2) {
            self.commands.clear();
            self.draw(vec![Event::PointerMoved(pos)]);
            for pressed in [true, false] {
                self.draw(vec![Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                }]);
            }
        }

        fn tap(&mut self, value: &str) {
            self.settle();
            let pos = self
                .text(value)
                .unwrap_or_else(|| panic!("missing {value}"));
            self.tap_at(pos);
        }

        fn settings(&mut self) {
            self.settle();
            self.tap_at(pos2(332.0, parts::BAR_H * 0.5));
            assert!(self.page.settings_open);
        }
    }

    #[test]
    fn phone_profiles_preserve_the_cap_and_a_legacy_downgrade_offers_local_cleanup() {
        let favorites = MeshProfile::Favorites { cap_bytes: 8 << 30 };
        for current in [
            MeshProfile::Full,
            MeshProfile::Library,
            favorites,
            MeshProfile::SoundOnly,
        ] {
            let options = phone_profiles(current);
            assert!(!options.contains(&MeshProfile::Full));
            assert!(options.contains(&MeshProfile::Library));
            assert!(options.contains(&MeshProfile::SoundOnly));
        }
        assert_eq!(phone_profiles(favorites)[1], favorites);
        let mut phone = Phone::new();
        phone.state.mesh.this.profile = MeshProfile::Full;
        phone.state.downloads.storage.known = true;
        phone.state.downloads.storage.masters = 20 << 20;
        phone.state.downloads.storage.flac_ready_tracks = 5;
        phone.state.downloads.storage.flac_ready_bytes = 20 << 20;
        phone.tap(mesh_in(Locale::En).profile_library);
        assert_eq!(
            phone.commands,
            [Command::MeshSetProfile {
                node_id: "local".into(),
                profile: MeshProfile::Library
            }]
        );
        assert!(phone.page.purge_ask.is_some());
        phone.tap("Remove FLAC");
        assert_eq!(
            phone.commands,
            [Command::PurgeLossless {
                masters: true,
                convert_tracks: false
            }]
        );
        assert!(!phone.page.has_overlay());
    }

    #[test]
    fn profile_downgrade_keeps_unreplaceable_flac_without_a_cleanup_prompt() {
        let mut phone = Phone::new();
        phone.state.mesh.this.profile = MeshProfile::Full;
        let storage = &mut phone.state.downloads.storage;
        storage.known = true;
        storage.masters = 20 << 20;
        storage.flac_unreplaceable_tracks = 1;
        storage.flac_unreplaceable_bytes = storage.masters;
        assert_eq!((storage.flac_ready_tracks, storage.flac_convert_tracks), (0, 0));
        phone.tap(mesh_in(Locale::En).profile_library);
        assert_eq!(
            phone.commands,
            [Command::MeshSetProfile {
                node_id: "local".into(),
                profile: MeshProfile::Library,
            }]
        );
        assert!(phone.page.purge_ask.is_none());
    }

    #[test]
    fn guest_tv_and_add_device_keep_their_full_touch_targets() {
        let mut phone = Phone::new();
        let loc = Locale::En;
        let mut disconnect = Rect::NOTHING;
        let mut add = Rect::NOTHING;
        let mut frame = phone.ctx.run_ui(egui::RawInput::default(), |root| {
            egui::CentralPanel::default().show(root, |ui| {
                ui.set_width(304.0);
                disconnect = guest_tv(ui, loc, &tv(), &mut vec![]).rect;
                add = add_device(ui, loc).rect;
            });
        });
        frame.textures_delta.clear();
        assert_eq!(disconnect.size(), vec2(48.0, 48.0));
        assert_eq!(add.height(), Size::M.height());
        assert!(add.height() >= 48.0);

        phone.state.api.tokens = vec![
            tv(),
            ApiTokenView {
                revoked: true,
                ..tv()
            },
        ];
        assert_eq!(guest_tvs(&phone.state).count(), 1);
        phone.settle();
        let at = phone.text("LG OLED C3").unwrap();
        phone.tap_at(pos2(360.0 - 16.0 - 12.0 - 24.0, at.y + 11.0));
        assert_eq!(phone.commands, [Command::ApiRevokeToken("guest-tv".into())]);
        phone.tap(mesh_in(loc).add_device);
        assert!(tv_pair_dialog::take_open_add_device_request(&phone.ctx));
    }

    #[test]
    fn unpaired_code_copies_unformatted_digits_and_expires() {
        let mut phone = Phone::new();
        phone.state.mesh.paired = false;
        phone.state.mesh.code = Some("042917".into());
        phone.tap("042 917");
        assert_eq!(phone.copied.as_deref(), Some("042917"));
        phone.draw(vec![]);
        assert!(phone.text("Copied").is_some());
        phone.time += 2.5;
        phone.draw(vec![]);
        assert!(phone.text(mesh_in(Locale::En).this_device_code).is_some());
    }

    #[test]
    fn nearby_connect_opens_the_code_sheet_directly() {
        let mut phone = Phone::new();
        phone.state.mesh.nearby.push(MeshNearbyView {
            id: "desk".into(),
            name: "Desk".into(),
            ..Default::default()
        });
        phone.tap(mesh_in(Locale::En).connect);
        let mut sheet = tv_pair::TvPairSheet::default();
        for _ in 0..6 {
            phone.time += 0.2;
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(360.0, 800.0))),
                time: Some(phone.time),
                ..Default::default()
            };
            let mut output = phone.ctx.run_ui(input, |root| {
                let _ = sheet.show(root.ctx(), &phone.state, &mut phone.commands);
            });
            output.textures_delta.clear();
        }
        assert!(sheet.is_open());
        assert!(
            phone
                .ctx
                .read_response(Id::new("phone-nearby-pair-code").with("edit"))
                .is_some()
        );
    }

    #[test]
    fn peer_passport_drives_the_remote_and_unwinds_on_back() {
        let mut phone = Phone::new();
        let m = mesh_in(Locale::En);
        phone.state.mesh.nodes.push(peer());
        phone.tap("Living room");
        assert!(phone.page.passport_open);
        phone.tap(m.remote);
        assert_eq!(
            phone.commands,
            [Command::OutputAttach {
                node_id: "pi".into()
            }]
        );
        phone.tap(m.play_there);
        assert_eq!(
            phone.commands,
            [Command::OutputTransfer {
                node_id: Some("pi".into())
            }]
        );
        phone.state.target = Some(RemoteTarget {
            node_id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            link: RemoteLink::Live,
            volume: 0.5,
            muted: false,
            how: RemoteHow::Attached,
        });
        phone.tap(m.back_here);
        assert_eq!(phone.commands, [Command::OutputTransfer { node_id: None }]);
        phone.state.mesh.nodes[0].online = false;
        phone.tap(m.back_here);
        assert_eq!(phone.commands, [Command::OutputDetach]);
        phone.tap(m.guest);
        assert_eq!(
            phone.commands,
            [Command::MeshSetScope {
                node_id: "pi".into(),
                scope: MeshScope::Guest
            }]
        );
        assert!(phone.page.close_overlay(&phone.state, &mut phone.commands));
        assert!(!phone.page.has_overlay());
        phone.tap("Living room");
        phone.tap(m.forget_device);
        assert_eq!(
            phone.commands,
            [Command::MeshForget {
                node_id: "pi".into()
            }]
        );
        assert!(!phone.page.passport_open);
        phone.state.mesh.forget_ask = Some(MeshForgetAsk {
            node_id: "pi".into(),
            name: "Living room".into(),
            originals: Some(2),
        });
        phone.settle();
        assert!(phone.page.has_overlay());
        phone.commands.clear();
        assert!(phone.page.close_overlay(&phone.state, &mut phone.commands));
        phone.settle();
        assert_eq!(
            phone.commands,
            [Command::MeshForgetAnswer {
                node_id: "pi".into(),
                forget: false
            }]
        );
        assert!(!phone.page.has_overlay());
        phone.state.mesh.forget_ask.as_mut().unwrap().originals = Some(3);
        phone.settle();
        assert!(phone.page.has_overlay(), "a new warning for the same peer needs an answer");
        assert!(phone.text(&format!("{} (2)", m.forget_anyway)).is_some());
    }

    #[test]
    fn favorites_toggle_and_transfer_controls_target_this_phone() {
        let mut phone = Phone::new();
        phone.state.mesh.this.profile = MeshProfile::Favorites { cap_bytes: FAVORITES_CAP_DEFAULT };
        phone.state.mesh.this.transfer = Some(MeshTransfer {
            done: 1 << 20,
            total: 4 << 20,
            paused: false,
            speed: 0,
        });
        phone.tap(mesh_in(Locale::En).liked);
        assert_eq!(phone.commands, [Command::MeshSetPins {
            node_id: "local".into(),
            pins: detail::toggle_pin(&phone.state.mesh.this.pins, LIKED_PLAYLIST),
        }]);
        let at = phone.text("My phone").unwrap();
        phone.tap_at(pos2(308.0, at.y + 11.0));
        assert_eq!(phone.commands, [Command::MeshPauseTransfer { node_id: "local".into(), paused: true }]);
    }

    #[test]
    fn non_holder_cannot_revoke_membership_and_disappearing_peer_closes_the_passport() {
        let mut phone = Phone::new();
        let m = mesh_in(Locale::En);
        phone.state.mesh.ring_holder = false;
        phone.state.mesh.nodes.push(peer());
        phone.tap("Living room");
        phone.tap(m.guest);
        assert!(phone.commands.is_empty());
        phone.tap(m.forget_device);
        assert!(phone.commands.is_empty() && phone.page.passport_open);
        phone.tap("Sync");
        assert_eq!(phone.commands, [Command::MeshSetSync { node_id: "pi".into(), on: false }]);
        phone.state.mesh.nodes.clear();
        phone.draw(vec![]);
        assert!(!phone.page.has_overlay());
    }

    #[test]
    fn leave_requires_confirmation_and_back_preserves_settings() {
        let mut phone = Phone::new();
        let m = mesh_in(Locale::En);
        phone.settings();
        phone.tap(m.leave_network);
        assert!(phone.page.leave_confirm && phone.commands.is_empty());
        assert!(phone.page.close_overlay(&phone.state, &mut phone.commands));
        assert!(phone.page.settings_open && !phone.page.leave_confirm);
        phone.tap(m.leave_network);
        phone.tap(m.leave_network_confirm);
        assert_eq!(phone.commands, [Command::MeshLeave]);
        assert!(!phone.page.has_overlay());
    }

    #[test]
    fn rotation_waits_three_seconds_before_confirmation() {
        let mut phone = Phone::new();
        phone.state.prefs.language = LangPref::Ru;
        let m = mesh_in(Locale::Ru);
        phone.settings();
        phone.tap(m.rotate_key);
        let start = phone.time;
        assert!(phone.page.rotate_confirm);
        phone.settle();
        let pos = phone.text("Перевыпустить (3)").expect("initial countdown");
        phone.tap_at(pos);
        assert!(phone.commands.is_empty() && phone.page.rotate_confirm);
        phone.time = start + 2.7;
        phone.draw(vec![]);
        assert!(phone.text("Перевыпустить (1)").is_some());
        phone.tap(m.rotate_key_confirm);
        assert_eq!(phone.commands, [Command::MeshRotateKey]);
        assert!(!phone.page.has_overlay());
    }

    #[test]
    fn awaiting_ring_key_shows_holder_or_offline_and_requests_key_sync() {
        let mut phone = Phone::new();
        let m = mesh_in(Locale::En);
        phone.state.mesh.ring_holder = false;
        phone.state.mesh.awaiting_ring_key = true;
        phone.state.mesh.online_holders = vec!["Studio PC".into()];
        phone.settle();
        assert_eq!(mesh_subtitle(&phone.state, Locale::En), m.awaiting_ring_key_title);
        assert!(
            phone
                .text(&fmt_awaiting_ring_key_from_in(Locale::En, "Studio PC"))
                .is_some()
        );
        phone.tap(m.sync_ring_key_btn);
        assert_eq!(phone.commands, [Command::MeshSyncRingKey]);

        phone.state.mesh.online_holders.clear();
        phone.settle();
        assert!(phone.text(m.awaiting_ring_key_offline).is_some());
    }

    #[test]
    fn this_device_shows_outdated_holders_and_blocks_repeated_key_requests() {
        let mut phone = Phone::new();
        let loc = Locale::En;
        let m = mesh_in(loc);
        let mesh = &mut phone.state.mesh;
        mesh.ring_holder = false;
        mesh.awaiting_ring_key = true;
        mesh.online_holders = vec!["Studio PC".into()];
        mesh.outdated_holders = vec!["Laptop".into()];
        mesh.ring_key_sync_busy = true;
        let outdated = fmt_ring_key_holder_outdated_in(loc, "Laptop");
        phone.tap(m.sync_ring_key_btn);
        assert!(phone.commands.is_empty());
        assert!(phone.text(m.ring_key_sync_requested).is_some());
        assert!(phone.text(&fmt_awaiting_ring_key_from_in(loc, "Studio PC")).is_some());
        assert!(phone.text(&outdated).is_some());

        phone.state.mesh.online_holders.clear();
        phone.state.mesh.ring_key_sync_busy = false;
        phone.tap(m.sync_ring_key_btn);
        assert_eq!(phone.commands, [Command::MeshSyncRingKey]);
        assert!(phone.text(&outdated).is_some());
        assert!(phone.text(m.awaiting_ring_key_offline).is_none());
        assert!(phone.text(m.ring_key_sync_requested).is_none());
    }

    #[test]
    fn unpaired_join_qr_copies_share_link_and_settings_hides_security_when_unpaired() {
        let mut phone = Phone::new();
        let m = mesh_in(Locale::En);
        phone.state.mesh.paired = false;
        let ticket = join_ticket();
        phone.state.mesh.join_qr_url = Some(pair_url(&ticket));
        phone.state.mesh.join_deep_link = Some(pair_deep_link(&ticket));
        phone.tap(m.qr_join_copy_link);
        assert_eq!(phone.copied, Some(pair_url(&ticket)));
        phone.draw(vec![]);
        assert!(phone.text(settings_tabs_in(Locale::En).copied).is_some());
        assert!(phone.text(m.copy_offline_link).is_none());

        phone.settings();
        phone.settle();
        assert!(phone.text(m.security_section).is_none());
        assert!(phone.text(m.security_hint).is_none());
        // Save stays disabled while the name is unchanged.
        phone.tap(common_in(Locale::En).save);
        assert!(phone.commands.is_empty());
        phone.page.name = "Travel phone".into();
        phone.tap(common_in(Locale::En).save);
        assert_eq!(
            phone.commands,
            [Command::MeshRename {
                node_id: None,
                name: "Travel phone".into(),
            }]
        );
    }

    #[test]
    fn zero_elision_at_360dp_in_ru_and_en() {
        for lang in [LangPref::Ru, LangPref::En] {
            for (enabled, paired, awaiting_key) in [
                (true, true, false),
                (true, true, true),
                (true, false, false),
                (false, false, false),
            ] {
                let mut phone = Phone::new();
                phone.state.prefs.language = lang;
                let mesh = &mut phone.state.mesh;
                mesh.enabled = enabled;
                mesh.paired = paired;
                mesh.ring_holder = paired && !awaiting_key;
                mesh.awaiting_ring_key = awaiting_key;
                if awaiting_key {
                    mesh.online_holders = vec!["Desktop".into()];
                    mesh.outdated_holders = vec!["Living room laptop".into()];
                    mesh.ring_key_sync_busy = true;
                }
                mesh.code = Some("042917".into());
                if !paired {
                    let ticket = join_ticket();
                    mesh.join_qr_url = Some(pair_url(&ticket));
                    mesh.join_deep_link = Some(pair_deep_link(&ticket));
                }
                mesh.this.name = "Длинное имя телефона для проверки переноса".into();
                mesh.nodes.push(MeshNodeView {
                    scope: MeshScope::Guest,
                    name: "Living room speaker with a long name".into(),
                    ..peer()
                });
                mesh.nearby.push(MeshNearbyView {
                    id: "nearby".into(),
                    name: "Computer with a very long name".into(),
                    ..Default::default()
                });
                phone.state.api.tokens.push(tv());
                phone.state.api.tokens.push(ApiTokenView {
                    id: "mcp-guest".into(),
                    name: nikgob_view::mcp_token_name("Claude Desktop"),
                    preset: ApiPreset::Control,
                    actor: ApiActor::Guest,
                    created_ms: 0,
                    last_used_ms: None,
                    revoked: false,
                    hash: String::new(),
                });
                phone.draw(vec![]);
                assert!(phone.text("MCP: Claude Desktop").is_none());
                let m = mesh_in(phone.state.prefs.resolved_locale());
                if enabled && !paired {
                    assert!(phone.text("042 917").is_some());
                    assert!(phone.text(m.join_me_qr_hint).is_some());
                    assert!(phone.text(m.copy_ticket).is_none());
                }
                if awaiting_key {
                    assert!(phone.text(m.ring_key_sync_requested).is_some());
                }
                assert!(
                    phone
                        .text(mesh_in(phone.state.prefs.resolved_locale()).add_device)
                        .is_some()
                );
                for shape in &phone.shapes {
                    if let egui::Shape::Text(txt) = &shape.shape {
                        assert!(
                            !txt.galley.elided,
                            "{lang:?} {enabled} {paired} {awaiting_key}: {}",
                            txt.galley.text()
                        );
                        let bounds = txt.galley.rect.translate(txt.pos.to_vec2());
                        assert!(
                            bounds.left() >= -0.5 && bounds.right() <= 360.5,
                            "{bounds:?} {}",
                            txt.galley.text()
                        );
                    }
                }
            }
        }
    }
}
