//! The overlays every page shares: the playlist picker, the text-input
//! dialogs, the delete confirmations, the files of a torrent and the
//! snackbars ([`PageState::overlays`]).

use egui::{Context, Rect};
use nikgob_core::i18n;
use nikgob_view::{Command, LIKED_PLAYLIST, LibraryTab, Route, TorrentFiles, TrackId, ViewState};

use super::{
    Ask, Doomed, PageState, StreamAdd, apart_request_key, delete_request_key, dialogs, fmt_size, picker_request_key, sound, widgets,
};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        Button, DialogAction, LoadingIndicator, Menu, MenuItem, Size, SnackbarHost, SnackbarItem, Style, TextInputDialog,
        dialog::{DESTRUCTIVE_COOLDOWN_S, TextInputResult},
    },
};

impl PageState {
    /// The file picker of a torrent: checkboxes with sizes, all/none.
    fn files_dialog(&mut self, ctx: &Context, f: &TorrentFiles, out: &mut Vec<Command>) {
        let s = Theme::get(ctx).scheme;
        let key = (f.result, f.job, f.files.len());
        if self.files_key != Some(key) {
            self.files_key = Some(key);
            self.files_sel = f.files.iter().map(|(i, ..)| *i).collect();
        }
        let ready = !f.loading && f.error.is_none() && !f.files.is_empty();
        let chosen = |sel: &std::collections::BTreeSet<usize>| -> (usize, u64) {
            f.files
                .iter()
                .filter(|(i, ..)| sel.contains(i))
                .fold((0, 0), |(n, b), (_, _, size)| (n + 1, b + size))
        };
        let (n_sel, _) = chosen(&self.files_sel);
        let can_download = f.result.is_some() && ready && n_sel > 0;
        let mut open = true;
        let sel = &mut self.files_sel;
        let r = crate::components::Dialog::new("torrent-files", i18n::search().pick_files_title)
            .supporting(if f.name.is_empty() { i18n::search().torrent_word } else { f.name.as_str() })
            .max_width(560.0)
            .action(i18n::common().cancel)
            .action_with(DialogAction::new(i18n::menus().download).enabled(can_download))
            .show_with(ctx, &mut open, |ui| {
                ui.add_space(16.0);
                if f.loading {
                    ui.horizontal(|ui| {
                        ui.add(LoadingIndicator::new().size(32.0));
                        ui.label(TypeRole::BodyMedium.style().rich(i18n::search().reading_files, s.on_surface_variant));
                    });
                } else if let Some(e) = &f.error {
                    ui.label(TypeRole::BodyMedium.style().rich(e, s.error));
                } else if f.files.is_empty() {
                    ui.label(TypeRole::BodyMedium.style().rich(i18n::search().no_files, s.on_surface_variant));
                } else {
                    let (n, bytes) = chosen(sel);
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if ui.add(Button::new(i18n::common().all).style(Style::Text).size(Size::Xs).id_salt("files-all")).clicked() {
                            *sel = f.files.iter().map(|(i, ..)| *i).collect();
                        }
                        if ui.add(Button::new(i18n::search().select_none).style(Style::Text).size(Size::Xs).id_salt("files-none")).clicked() {
                            sel.clear();
                        }
                        ui.label(TypeRole::BodySmall.style().rich(
                            i18n::search::fmt_selected_files(n, f.files.len(), fmt_size(bytes)),
                            s.on_surface_variant,
                        ));
                    });
                    ui.add_space(4.0);
                    egui::ScrollArea::vertical()
                        .id_salt("files-scroll")
                        .max_height(280.0)
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                            for (i, path, size) in &f.files {
                                let mut on = sel.contains(i);
                                let text = format!("{path} · {}", fmt_size(*size));
                                if ui
                                    .checkbox(&mut on, TypeRole::BodyMedium.style().rich(text, s.on_surface))
                                    .changed()
                                {
                                    if on {
                                        sel.insert(*i);
                                    } else {
                                        sel.remove(i);
                                    }
                                }
                            }
                        });
                    if f.result.is_none() {
                        ui.add_space(8.0);
                        ui.label(TypeRole::BodySmall.style().rich_para(
                            i18n::search().files_readonly_note,
                            s.on_surface_variant,
                        ));
                    }
                }
            });
        if r.action == Some(1)
            && let Some(result) = f.result
        {
            let files: Vec<usize> = self.files_sel.iter().copied().collect();
            out.push(Command::DownloadTorrent { result, files: Some(files) });
            out.push(Command::CloseTorrentFiles);
            self.files_done = true;
            self.files_open = false;
        } else if r.action.is_some() || r.dismissed || !open {
            out.push(Command::CloseTorrentFiles);
            self.files_done = true;
            self.files_open = false;
        }
    }

    /// Interactive Spotify / YouTube Music / M3U export preview and selective import dialog.
    fn export_preview_dialog(&mut self, ctx: &Context, p: &nikgob_view::ExportPreviewView, default_saved: bool, out: &mut Vec<Command>) {
        let s = Theme::get(ctx).scheme;
        let t = i18n::export_import();
        let key = (p.path.clone(), p.music_plays, p.likes, p.saved, p.playlists.len());
        if !p.loading && self.export_key.as_ref() != Some(&key) {
            self.export_key = Some(key);
            self.export_history = p.music_plays > 0;
            self.export_likes = p.likes > 0;
            self.export_saved = default_saved && p.saved > 0;
            self.export_wishlist = false;
            self.export_playlists = p.playlists.iter().map(|pl| pl.index).collect();
        }
        let ready = !p.loading && p.error.is_none();
        let has_selection = (self.export_history && p.music_plays > 0)
            || (self.export_likes && p.likes > 0)
            || (self.export_saved && p.saved > 0)
            || !self.export_playlists.is_empty();
        let can_import = ready && has_selection;

        let mut open = true;
        let export_history = &mut self.export_history;
        let export_likes = &mut self.export_likes;
        let export_saved = &mut self.export_saved;
        let export_wishlist = &mut self.export_wishlist;
        let export_playlists = &mut self.export_playlists;

        let r = crate::components::Dialog::new("export-preview-dialog", t.dialog_title)
            .icon(Icon::UploadFile)
            .supporting(p.source_name.as_str())
            .max_width(560.0)
            .action(i18n::common().cancel)
            .action_with(DialogAction::new(t.import_btn).enabled(can_import))
            .show_with(ctx, &mut open, |ui| {
                ui.add_space(12.0);
                if p.loading {
                    ui.horizontal(|ui| {
                        ui.add(LoadingIndicator::new().size(28.0));
                        ui.label(TypeRole::BodyMedium.style().rich(t.reading, s.on_surface_variant));
                    });
                } else if let Some(err) = &p.error {
                    ui.label(TypeRole::BodyMedium.style().rich_para(err, s.error));
                } else {
                    if !p.services.is_empty() || p.files > 0 {
                        let names: Vec<&str> = p.services.iter().map(|svc| svc.display_name()).collect();
                        let summary = if names.is_empty() {
                            i18n::export_import::fmt_files(p.files)
                        } else {
                            format!("{}: {} · {}", t.sources_label, names.join(", "), i18n::export_import::fmt_files(p.files))
                        };
                        ui.label(TypeRole::BodySmall.style().rich(summary, s.on_surface_variant));
                        ui.add_space(8.0);
                    }

                    if p.music_plays > 0 {
                        let label = format!("{} ({})", t.opt_history, i18n::export_import::fmt_plays(p.music_plays));
                        ui.checkbox(export_history, TypeRole::BodyMedium.style().rich(label, s.on_surface));
                    }
                    if p.likes > 0 {
                        let label = format!("{} ({})", t.opt_likes, i18n::export_import::fmt_tracks(p.likes));
                        ui.checkbox(export_likes, TypeRole::BodyMedium.style().rich(label, s.on_surface));
                        if *export_likes {
                            ui.indent("export-wish-indent", |ui| {
                                ui.checkbox(export_wishlist, TypeRole::BodySmall.style().rich(t.opt_wishlist, s.on_surface));
                                ui.label(TypeRole::LabelSmall.style().rich(t.opt_wishlist_hint, s.on_surface_variant));
                            });
                        }
                    }
                    if p.saved > 0 {
                        let label = format!("{} ({})", t.opt_saved, i18n::export_import::fmt_tracks(p.saved));
                        ui.checkbox(export_saved, TypeRole::BodyMedium.style().rich(label, s.on_surface));
                        ui.indent("export-saved-indent", |ui| {
                            ui.label(TypeRole::LabelSmall.style().rich(t.opt_saved_hint, s.on_surface_variant));
                        });
                    }

                    if !p.playlists.is_empty() {
                        ui.add_space(10.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            ui.label(TypeRole::TitleSmall.style().rich(
                                format!("{} ({}/{})", t.playlists_head, export_playlists.len(), p.playlists.len()),
                                s.on_surface,
                            ));
                            if ui.add(Button::new(t.select_all).style(Style::Text).size(Size::Xs).id_salt("exp-pl-all")).clicked() {
                                *export_playlists = p.playlists.iter().map(|pl| pl.index).collect();
                            }
                            if ui.add(Button::new(t.select_none).style(Style::Text).size(Size::Xs).id_salt("exp-pl-none")).clicked() {
                                export_playlists.clear();
                            }
                        });
                        ui.add_space(4.0);
                        egui::ScrollArea::vertical()
                            .id_salt("exp-pl-scroll")
                            .max_height(210.0)
                            .auto_shrink([false, true])
                            .show(ui, |ui| {
                                for pl in &p.playlists {
                                    let mut on = export_playlists.contains(&pl.index);
                                    let line = format!(
                                        "{} · {} ({})",
                                        pl.name,
                                        i18n::export_import::fmt_tracks(pl.tracks),
                                        pl.service.display_name(),
                                    );
                                    if ui
                                        .checkbox(&mut on, TypeRole::BodyMedium.style().rich(line, s.on_surface))
                                        .changed()
                                    {
                                        if on {
                                            export_playlists.insert(pl.index);
                                        } else {
                                            export_playlists.remove(&pl.index);
                                        }
                                    }
                                }
                            });
                    }

                    if p.skipped_playlists > 0 {
                        ui.add_space(6.0);
                        ui.label(TypeRole::BodySmall.style().rich(
                            format!("{}: {}", t.skipped_playlists, p.skipped_playlists),
                            s.on_surface_variant,
                        ));
                    }

                    if !p.problems.is_empty() {
                        ui.add_space(8.0);
                        ui.label(TypeRole::LabelMedium.style().rich(t.warnings_head, s.error));
                        for w in p.problems.iter().take(4) {
                            ui.label(TypeRole::BodySmall.style().rich_para(w, s.on_surface_variant));
                        }
                    }
                }
            });

        if r.action == Some(1) && can_import {
            let options = nikgob_view::ExportImportOptions {
                import_history: self.export_history && p.music_plays > 0,
                import_likes: self.export_likes && p.likes > 0,
                import_saved: self.export_saved && p.saved > 0,
                selected_playlists: Some(self.export_playlists.iter().copied().collect()),
                queue_wishlist: self.export_likes && self.export_wishlist,
            };
            out.push(Command::CommitExportFiles {
                path: p.path.clone(),
                options,
            });
            self.export_done = true;
            self.export_open = false;
        } else if r.action.is_some() || r.dismissed || !open {
            out.push(Command::CloseExportPreview);
            self.export_done = true;
            self.export_open = false;
        }
    }

    /// Draws global overlays: the playlist picker, dialogs, snackbars.
    /// `snack`: where the snackbars sit, `(area, bottom inset)`.
    pub fn overlays(&mut self, ctx: &Context, state: &ViewState, area: Rect, snack: (Rect, f32), out: &mut Vec<Command>) {
        dialogs::drain(ctx, out);
        sound::overlay(ctx, state, out);
        crate::screens::info_window::overlay(ctx, state, out);
        // Playlist picker (for the player's and the queue's menus too).
        if let Some((tracks, anchor)) = ctx.data_mut(|d| d.remove_temp::<(Vec<TrackId>, Option<Rect>)>(picker_request_key())) {
            self.pending_add = Some(tracks);
            self.pending_add_anchor = anchor;
        }
        let build_picker = |id: &'static str, liked: bool, anchor: Rect| {
            let mut menu = Menu::new(id);
            if liked {
                menu = menu.item(MenuItem::new(i18n::pages().liked_short).icon(Icon::Favorite));
            }
            for p in state.library.playlists.iter().filter(|p| !p.pinned) {
                menu = menu.item(MenuItem::new(&p.name).icon(Icon::QueueMusic));
            }
            menu = menu.divider().item(MenuItem::new(i18n::pages().new_playlist_dots).icon(Icon::Add));
            if anchor.left() + 260.0 > ctx.content_rect().right() {
                menu = menu.align_right(true);
            }
            menu
        };
        if let Some(tracks) = self.pending_add.clone() {
            let mut open = true;
            let user: Vec<_> = state.library.playlists.iter().filter(|p| !p.pinned).collect();
            let anchor = self
                .pending_add_anchor
                .unwrap_or_else(|| Rect::from_center_size(area.center(), egui::vec2(1.0, 1.0)));
            self.closing_add_anchor = Some(anchor);
            let picked = build_picker("playlist-picker", true, anchor).popup(ctx, anchor, &mut open);
            match picked {
                Some(0) => out.push(Command::AddToPlaylist(LIKED_PLAYLIST, tracks)),
                Some(i) if i <= user.len() => {
                    out.push(Command::AddToPlaylist(user[i - 1].id, tracks));
                }
                Some(_) => self.open_ask(Ask::NewPlaylist { then_add: tracks }),
                None => {}
            }
            if picked.is_some() || !open {
                self.pending_add = None;
                self.pending_add_anchor = None;
                ctx.request_repaint();
            }
        } else if let Some(anchor) = self.closing_add_anchor {
            if Menu::is_animating(ctx, "playlist-picker") {
                let mut open = false;
                let _ = build_picker("playlist-picker", true, anchor).popup(ctx, anchor, &mut open);
            } else {
                self.closing_add_anchor = None;
            }
        }


        // The same picker for stream tracks or an album. «Любимые» only for
        // one stream track (a like of each of many would also download
        // each) or a library album (its tracks are here already).
        if let Some((album, anchor)) =
            ctx.data_mut(|d| d.remove_temp::<Option<(nikgob_view::RemoteId, Option<Rect>)>>(egui::Id::new("stream-album-playlist-request"))).flatten()
        {
            self.pending_add_stream = Some(StreamAdd::Album(album));
            self.pending_add_anchor = anchor;
        }
        if let Some((album, anchor)) =
            ctx.data_mut(|d| d.remove_temp::<Option<(nikgob_view::ReleaseId, Option<Rect>)>>(egui::Id::new("release-playlist-request"))).flatten()
        {
            self.pending_add_stream = Some(StreamAdd::Release(album));
            self.pending_add_anchor = anchor;
        }
        if let Some(add) = self.pending_add_stream.clone() {
            let mut open = true;
            let liked = matches!(&add, StreamAdd::Tracks(t) if t.len() == 1) || matches!(add, StreamAdd::Release(_));
            let user: Vec<_> = state.library.playlists.iter().filter(|p| !p.pinned).collect();
            let anchor = self
                .pending_add_anchor
                .unwrap_or_else(|| Rect::from_center_size(area.center(), egui::vec2(1.0, 1.0)));
            self.closing_add_stream = Some((liked, anchor));
            let picked = build_picker("playlist-picker-stream", liked, anchor)
                .popup(ctx, anchor, &mut open)
                .map(|i| if liked { i } else { i + 1 });
            match (picked, add) {
                (Some(0), StreamAdd::Tracks(tracks)) => {
                    out.extend(tracks.into_iter().map(|track| Command::LikeStream { track, on: true }))
                }
                (Some(0), StreamAdd::Release(album)) => out.push(Command::AddAlbumToPlaylist(LIKED_PLAYLIST, album)),
                (Some(0), StreamAdd::Album(_)) => {}
                (Some(i), add) if i <= user.len() => out.push(add.into_playlist(user[i - 1].id)),
                (Some(_), add) => self.open_ask(Ask::NewPlaylistStream(add)),
                (None, _) => {}
            }
            if picked.is_some() || !open {
                self.pending_add_stream = None;
                self.pending_add_anchor = None;
                ctx.request_repaint();
            }
        } else if let Some((liked, anchor)) = self.closing_add_stream {
            if Menu::is_animating(ctx, "playlist-picker-stream") {
                let mut open = false;
                let _ = build_picker("playlist-picker-stream", liked, anchor).popup(ctx, anchor, &mut open);
            } else {
                self.closing_add_stream = None;
            }
        }

        // Text input dialogs.
        let ask_dialog = |ask: &Ask| match ask {
            Ask::NewPlaylist { .. } | Ask::NewPlaylistStream(_) => (
                "ask-new-playlist",
                TextInputDialog::new("ask-new-playlist", i18n::pages().ask_title_new_playlist, i18n::pages().ask_name_label)
                    .icon(Icon::PlaylistAdd)
                    .buttons(i18n::pages().create_btn, i18n::common().cancel)
                    .validate(|t| t.trim().is_empty().then(|| i18n::pages().enter_name.to_owned())),
            ),
            Ask::RenamePlaylist(_) => (
                "ask-rename",
                TextInputDialog::new("ask-rename", i18n::pages().ask_title_rename, i18n::pages().ask_name_label)
                    .buttons(i18n::common().save, i18n::common().cancel)
                    .validate(|t| t.trim().is_empty().then(|| i18n::pages().enter_name.to_owned())),
            ),
            Ask::WishMagnet(_) => (
                "ask-wish-magnet",
                TextInputDialog::new("ask-wish-magnet", i18n::pages().magnet_title, i18n::pages().magnet_placeholder)
                    .icon(Icon::Link)
                    .supporting(i18n::pages().magnet_as_track)
                    .buttons(i18n::menus().download, i18n::common().cancel)
                    .validate(|t| {
                        (!t.trim().starts_with("magnet:")).then(|| i18n::pages().magnet_must_start.to_owned())
                    }),
            ),
            Ask::Magnet => (
                "ask-magnet",
                TextInputDialog::new("ask-magnet", i18n::pages().magnet_title, i18n::pages().magnet_placeholder)
                    .icon(Icon::Link)
                    .buttons(i18n::menus().download, i18n::common().cancel)
                    .validate(|t| {
                        (!t.trim().starts_with("magnet:")).then(|| i18n::pages().magnet_must_start.to_owned())
                    }),
            ),
        };
        if let Some(ask) = self.ask.clone() {
            let mut open = true;
            let (_, dialog) = ask_dialog(&ask);
            match dialog.show(ctx, &mut open, &mut self.ask_text) {
                Some(TextInputResult::Confirmed) => {
                    let text = self.ask_text.trim().to_owned();
                    match ask.clone() {
                        Ask::NewPlaylist { then_add } => {
                            out.push(Command::CreatePlaylist(text.clone()));
                            if !then_add.is_empty() {
                                self.add_after_create = Some((text, then_add));
                            }
                        }
                        Ask::RenamePlaylist(id) => out.push(Command::RenamePlaylist(id, text)),
                        Ask::Magnet => out.push(Command::AddMagnet(text)),
                        Ask::NewPlaylistStream(add) => {
                            out.push(Command::CreatePlaylist(text.clone()));
                            self.stream_after_create = Some((text, add));
                        }
                        Ask::WishMagnet(item) => out.push(Command::WishlistAttach {
                            item,
                            what: nikgob_view::WishlistAttach::Magnet(text),
                        }),
                    }
                    self.closing_ask = Some(ask);
                    self.ask = None;
                    ctx.request_repaint();
                }
                Some(TextInputResult::Cancelled) => {
                    self.closing_ask = Some(ask);
                    self.ask = None;
                    ctx.request_repaint();
                }
                None => {
                    if !open {
                        self.closing_ask = Some(ask);
                        self.ask = None;
                        ctx.request_repaint();
                    }
                }
            }
        } else if let Some(ask) = self.closing_ask.clone() {
            let (id, dialog) = ask_dialog(&ask);
            if crate::components::Dialog::is_animating(ctx, id) {
                let mut open = false;
                let _ = dialog.show(ctx, &mut open, &mut self.ask_text);
            } else {
                self.closing_ask = None;
            }
        }
        // Tracks waiting for a playlist we just created.
        if let Some((name, tracks)) = self.add_after_create.clone()
            && let Some(p) = state.library.playlists.iter().find(|p| p.name == name && !p.pinned)
        {
            out.push(Command::AddToPlaylist(p.id, tracks));
            self.add_after_create = None;
        }
        if let Some((name, add)) = self.stream_after_create.clone()
            && let Some(p) = state.library.playlists.iter().find(|p| p.name == name && !p.pinned)
        {
            out.push(add.into_playlist(p.id));
            self.stream_after_create = None;
        }

        // Delete confirmation.
        if let Some(id) = self.confirm_delete {
            let mut open = true;
            // A playlist that follows a service: that one stays as it is.
            let service = state
                .playlist
                .as_ref()
                .filter(|p| p.card.id == id)
                .and_then(|p| p.sync.as_ref())
                .map(|l| l.remote.service)
                // From a card's menu: what the card knows.
                .or_else(|| state.library.playlists.iter().find(|p| p.id == id).and_then(|p| p.service))
                .map(|s| s.display_name());
            let text = match service {
                Some(s) => i18n::pages::fill_service(i18n::pages().playlist_delete_kept, s),
                None => i18n::pages().playlist_delete_plain.to_owned(),
            };
            let r = crate::components::Dialog::new("confirm-delete", i18n::pages().delete_playlist_q)
                .icon(Icon::Delete)
                .supporting(&text)
                .action(i18n::common().cancel)
                .action_with(DialogAction::new(i18n::pages().delete_btn).cooldown(DESTRUCTIVE_COOLDOWN_S))
                .show(ctx, &mut open);
            if r.action == Some(1) {
                out.push(Command::DeletePlaylist(id));
                self.pending_nav = Some(Route::Library(LibraryTab::Playlists));
            }
            if r.action.is_some() || !open || r.dismissed {
                self.closing_confirm_delete = Some(text);
                self.confirm_delete = None;
                ctx.request_repaint();
            }
        } else if let Some(text) = self.closing_confirm_delete.as_deref() {
            if crate::components::Dialog::is_animating(ctx, "confirm-delete") {
                let mut open = false;
                let _ = crate::components::Dialog::new("confirm-delete", i18n::pages().delete_playlist_q)
                    .icon(Icon::Delete)
                    .supporting(text)
                    .action(i18n::common().cancel)
                    .action(i18n::pages().delete_btn)
                    .show(ctx, &mut open);
            } else {
                self.closing_confirm_delete = None;
            }
        }

        // «Связать с сервисом…»: a playlist is made in the service at once.
        if let Some(id) = self.confirm_link {
            let mut open = true;
            let r = crate::components::Dialog::new("confirm-link", i18n::pages().link_service_q)
                .icon(Icon::Sync)
                .supporting(i18n::pages().link_service_body)
                .action(i18n::common().cancel)
                .action(i18n::pages().link_btn)
                .show(ctx, &mut open);
            if r.action == Some(1) {
                out.push(widgets::playlist_link_command(id));
            }
            if r.action.is_some() || !open || r.dismissed {
                self.confirm_link = None;
                ctx.request_repaint();
            }
        } else if crate::components::Dialog::is_animating(ctx, "confirm-link") {
            let mut open = false;
            let _ = crate::components::Dialog::new("confirm-link", i18n::pages().link_service_q)
                .icon(Icon::Sync)
                .supporting(i18n::pages().link_service_body)
                .action(i18n::common().cancel)
                .action(i18n::pages().link_btn)
                .show(ctx, &mut open);
        }
        // A deletion asked from a menu without the pages at hand (a card's,
        // the player's).
        if let Some((what, title, forever)) = ctx.data_mut(|d| d.remove_temp::<(Doomed, String, bool)>(delete_request_key())) {
            if forever {
                self.confirm_purge = Some((what, title));
            } else {
                self.confirm_trash = Some((what, title));
            }
        }
        // «Разные песни»: for good, so asked.
        if let Some(apart) = ctx.data_mut(|d| d.remove_temp::<(TrackId, String, String)>(apart_request_key())) {
            self.confirm_apart = Some(apart);
        }
        if let Some((track, title, album)) = self.confirm_apart.clone() {
            let mut open = true;
            let r = crate::components::Dialog::new("confirm-apart", i18n::pages().apart_q)
                .icon(Icon::Close)
                .supporting(i18n::menus::fmt_apart_body(&title, &album))
                .action(i18n::common().cancel)
                .action(i18n::menus().apart)
                .show(ctx, &mut open);
            if r.action == Some(1) {
                out.push(Command::RecordingApart(track));
            }
            if r.action.is_some() || !open || r.dismissed {
                self.closing_confirm_apart = Some((title, album));
                self.confirm_apart = None;
                ctx.request_repaint();
            }
        } else if let Some((title, album)) = self.closing_confirm_apart.as_ref() {
            if crate::components::Dialog::is_animating(ctx, "confirm-apart") {
                let mut open = false;
                let _ = crate::components::Dialog::new("confirm-apart", i18n::pages().apart_q)
                    .icon(Icon::Close)
                    .supporting(i18n::menus::fmt_apart_body(title, album))
                    .action(i18n::common().cancel)
                    .action(i18n::menus().apart)
                    .show(ctx, &mut open);
            } else {
                self.closing_confirm_apart = None;
            }
        }
        // Deletion: into the Trash (30 days), or for good when it is off.
        if let Some((what, title)) = self.confirm_trash.clone() {
            let mut open = true;
            let trash = state.prefs.use_trash;
            let r = crate::components::Dialog::new(
                "confirm-trash",
                if trash { i18n::pages().trash_q } else { i18n::pages().purge_q },
            )
            .icon(Icon::Delete)
            .supporting(if trash {
                i18n::pages::fill(i18n::pages().trash_note_30, &title)
            } else {
                i18n::pages::fill(i18n::pages().trash_note_off, &title)
            })
            .action(i18n::common().cancel)
            .action_with(
                DialogAction::new(if trash { i18n::pages().delete_btn } else { i18n::pages().purge_forever_field })
                    .cooldown(DESTRUCTIVE_COOLDOWN_S),
            )
            .show(ctx, &mut open);
            if r.action == Some(1) {
                match what {
                    Doomed::Tracks(ids) => out.extend(ids.into_iter().map(Command::TrashTrack)),
                    Doomed::Release(id) => out.push(Command::TrashRelease(id)),
                }
            }
            if r.action.is_some() || !open || r.dismissed {
                self.closing_confirm_trash = Some((trash, title));
                self.confirm_trash = None;
                ctx.request_repaint();
            }
        } else if let Some((trash, title)) = self.closing_confirm_trash.as_ref() {
            if crate::components::Dialog::is_animating(ctx, "confirm-trash") {
                let mut open = false;
                let _ = crate::components::Dialog::new(
                    "confirm-trash",
                    if *trash { i18n::pages().trash_q } else { i18n::pages().purge_q },
                )
                .icon(Icon::Delete)
                .supporting(if *trash {
                    i18n::pages::fill(i18n::pages().trash_note_30, title)
                } else {
                    i18n::pages::fill(i18n::pages().trash_note_off, title)
                })
                .action(i18n::common().cancel)
                .action(if *trash { i18n::pages().delete_btn } else { i18n::pages().purge_forever_field })
                .show(ctx, &mut open);
            } else {
                self.closing_confirm_trash = None;
            }
        }
        if let Some((what, title)) = self.confirm_purge.clone() {
            let mut open = true;
            let r = crate::components::Dialog::new("confirm-purge", i18n::pages().purge_q)
                .icon(Icon::Delete)
                .supporting(i18n::pages::fill(i18n::pages().purge_note, &title))
                .action(i18n::common().cancel)
                .action_with(DialogAction::new(i18n::pages().purge_forever_field).cooldown(DESTRUCTIVE_COOLDOWN_S))
                .show(ctx, &mut open);
            if r.action == Some(1) {
                out.push(match what {
                    Doomed::Tracks(ids) => Command::DeleteForever(ids),
                    Doomed::Release(id) => Command::DeleteReleaseForever(id),
                });
            }
            if r.action.is_some() || !open || r.dismissed {
                self.closing_confirm_purge = Some(title);
                self.confirm_purge = None;
                ctx.request_repaint();
            }
        } else if let Some(title) = self.closing_confirm_purge.as_deref() {
            if crate::components::Dialog::is_animating(ctx, "confirm-purge") {
                let mut open = false;
                let _ = crate::components::Dialog::new("confirm-purge", i18n::pages().purge_q)
                    .icon(Icon::Delete)
                    .supporting(i18n::pages::fill(i18n::pages().purge_note, title))
                    .action(i18n::common().cancel)
                    .action(i18n::pages().purge_forever_field)
                    .show(ctx, &mut open);
            } else {
                self.closing_confirm_purge = None;
            }
        }
        if self.confirm_empty_trash {
            let mut open = true;
            let n = state.library.trash.len() as u64;
            let r = crate::components::Dialog::new("confirm-empty-trash", i18n::pages().empty_trash_q)
                .icon(Icon::Delete)
                .supporting(i18n::pages::fill_count(i18n::pages().empty_trash_forever, &i18n::tracks_count(n)))
                .action(i18n::common().cancel)
                .action_with(DialogAction::new(i18n::pages().clear_trash_btn).cooldown(DESTRUCTIVE_COOLDOWN_S))
                .show(ctx, &mut open);
            if r.action == Some(1) {
                out.push(Command::EmptyTrash);
            }
            if r.action.is_some() || !open || r.dismissed {
                self.confirm_empty_trash = false;
                ctx.request_repaint();
            }
        } else if crate::components::Dialog::is_animating(ctx, "confirm-empty-trash") {
            let mut open = false;
            let n = state.library.trash.len() as u64;
            let _ = crate::components::Dialog::new("confirm-empty-trash", i18n::pages().empty_trash_q)
                .icon(Icon::Delete)
                .supporting(i18n::pages::fill_count(i18n::pages().empty_trash_forever, &i18n::tracks_count(n)))
                .action(i18n::common().cancel)
                .action(i18n::pages().clear_trash_btn)
                .show(ctx, &mut open);
        }

        // Seeding cleanup.
        if self.confirm_clean {
            let mut open = true;
            let r = crate::components::Dialog::new("confirm-clean", i18n::pages().clean_seeding_q)
                .icon(Icon::Delete)
                .supporting(i18n::pages().clean_seeding_body)
                .action(i18n::common().cancel)
                .action_with(DialogAction::new(i18n::pages().clear_trash_btn).cooldown(DESTRUCTIVE_COOLDOWN_S))
                .show(ctx, &mut open);
            if r.action == Some(1) {
                out.push(Command::CleanSeeding);
            }
            if r.action.is_some() || !open || r.dismissed {
                self.confirm_clean = false;
                ctx.request_repaint();
            }
        } else if crate::components::Dialog::is_animating(ctx, "confirm-clean") {
            let mut open = false;
            let _ = crate::components::Dialog::new("confirm-clean", i18n::pages().clean_seeding_q)
                .icon(Icon::Delete)
                .supporting(i18n::pages().clean_seeding_body)
                .action(i18n::common().cancel)
                .action(i18n::pages().clear_trash_btn)
                .show(ctx, &mut open);
        }

        // Files of a torrent ("Выбрать файлы…").
        match &state.downloads.files {
            Some(f) if !self.files_done => {
                self.files_open = true;
                self.files_dialog(ctx, f, out);
            }
            Some(_) => {
                self.files_open = false;
            }
            None => {
                self.files_done = false;
                self.files_open = false;
            }
        }

        // Interactive export import preview (Spotify / YouTube Music / M3U).
        match &state.export_preview {
            Some(p) if !self.export_done => {
                self.export_open = true;
                self.export_preview_dialog(ctx, p, state.prefs.import_saved_songs, out);
            }
            Some(_) => {
                self.export_open = false;
            }
            None => {
                self.export_done = false;
                self.export_open = false;
                self.export_key = None;
            }
        }

        // A row's «Хочу скачать» mark was clicked.
        if ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new(widgets::OPEN_WISHLIST))).unwrap_or(false) {
            self.pending_nav = Some(Route::Downloads(nikgob_view::DownloadsTab::Wishlist));
        }

        // Snackbars: «Уведомления на экране» seconds (0 = until closed).
        let duration = match state.prefs.toast_s {
            0 => f64::INFINITY,
            s => f64::from(s),
        };
        let items: Vec<SnackbarItem<'_>> = state
            .toasts
            .iter()
            .map(|t| {
                let i = SnackbarItem::new(t.id, &t.text).kind(match t.kind {
                    nikgob_view::ToastKind::Info => crate::components::SnackbarKind::Info,
                    nikgob_view::ToastKind::Success => crate::components::SnackbarKind::Success,
                    nikgob_view::ToastKind::Working => crate::components::SnackbarKind::Working,
                    nikgob_view::ToastKind::Error => crate::components::SnackbarKind::Error,
                });
                let i = if t.long { i.longer(duration) } else { i }.again(t.again);
                match (&t.action, &t.open) {
                    (Some((label, _)), _) | (None, Some((label, _))) => i.action(label),
                    (None, None) => i,
                }
            })
            .collect();
        // One at a time (M3): a new one replaces the one up, an undo stays.
        let ev = SnackbarHost::new("toasts")
            .replacing(true)
            .max_visible(1)
            .show_close(true)
            .duration(duration)
            .show(ctx, snack.0, snack.1, &items);
        if let Some(id) = ev.action_clicked
            && let Some(t) = state.toasts.iter().find(|t| t.id == id)
        {
            match (&t.action, &t.open) {
                (Some((_, cmd)), _) => out.push(cmd.clone()),
                (None, Some((_, link))) => self.follow(link.clone()),
                (None, None) => {}
            }
        }
        for id in ev.dismissed {
            out.push(Command::DismissToast(id));
        }
    }

    /// True while a modal overlay this frame drew is up: the sound panel
    /// (Equalizer & Speed), the track-info sheet, a playlist picker, an ask
    /// dialog, any confirmation/files/export/mesh dialog, the blend or passport
    /// sheet, or the artist chooser.
    pub(crate) fn has_modal_overlay(&self, ctx: &Context) -> bool {
        sound::is_open(ctx)
            || crate::screens::info_window::is_open(ctx)
            || self.pending_add.is_some()
            || self.pending_add_stream.is_some()
            || self.ask.is_some()
            || self.confirm_delete.is_some()
            || self.confirm_link.is_some()
            || self.confirm_apart.is_some()
            || self.confirm_trash.is_some()
            || self.confirm_purge.is_some()
            || self.confirm_empty_trash
            || self.confirm_clean
            || self.files_open
            || self.export_open
            || self.soloist_dialog != super::sources::SoloistDialog::None
            || super::home::blend_is_open(ctx)
            || self.mesh.has_overlay()
            || crate::screens::artist_links::chooser_is_open(ctx)
            || crate::screens::mcp_pair_dialog::is_open(ctx)
    }

    /// Closes the topmost of those overlays. True when one was closed.
    pub(crate) fn close_modal_overlay(&mut self, ctx: &Context, out: &mut Vec<Command>) -> bool {
        if crate::screens::mcp_pair_dialog::close(ctx, out) {
            return true;
        }
        if crate::screens::artist_links::close_chooser(ctx) {
            return true;
        }
        if sound::close(ctx) {
            return true;
        }
        if crate::screens::info_window::close(ctx, out) {
            return true;
        }
        if self.pending_add.take().is_some() {
            self.pending_add_anchor = None;
            return true;
        }
        if self.pending_add_stream.take().is_some() {
            self.pending_add_anchor = None;
            return true;
        }
        if self.ask.take().is_some() {
            self.ask_text.clear();
            return true;
        }
        if self.confirm_delete.take().is_some() {
            return true;
        }
        if self.confirm_link.take().is_some() {
            return true;
        }
        if self.confirm_apart.take().is_some() {
            return true;
        }
        if self.confirm_trash.take().is_some() {
            return true;
        }
        if self.confirm_purge.take().is_some() {
            return true;
        }
        if self.confirm_empty_trash {
            self.confirm_empty_trash = false;
            return true;
        }
        if self.confirm_clean {
            self.confirm_clean = false;
            return true;
        }
        if self.files_open {
            self.files_open = false;
            self.files_done = true;
            out.push(Command::CloseTorrentFiles);
            return true;
        }
        if self.export_open {
            self.export_open = false;
            self.export_done = true;
            out.push(Command::CloseExportPreview);
            return true;
        }
        if self.soloist_dialog != super::sources::SoloistDialog::None {
            self.soloist_dialog = super::sources::SoloistDialog::None;
            self.soloist_flow = false;
            return true;
        }
        if super::home::close_blend(ctx) {
            return true;
        }
        if self.mesh.close_overlay(out) {
            return true;
        }
        false
    }
}

/// True while Главная's name question is up over the app.
pub(crate) fn name_dialog_open(p: &nikgob_view::Prefs) -> bool {
    super::home::asks_name(p)
}
