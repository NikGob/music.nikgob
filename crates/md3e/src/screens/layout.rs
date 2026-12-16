use super::*;

impl Md3eUi {
    pub(super) fn layout(
        &mut self,
        ui: &mut Ui,
        full: Rect,
        class: SizeClass,
        state: &ViewState,
        out: &mut Vec<Command>,
    ) {
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let liquid = crate::glass::liquid(&ctx);
        let sea = crate::glass::sea(&ctx);
        let glass = theme.glass.is_some();

        // Rail.
        // "Always compact": icons only, whatever the window size.
        let compact_rail = state.prefs.rail_compact;
        let can_toggle = class >= SizeClass::Large && !compact_rail;
        let wants_expanded = self.rail_expanded && can_toggle;
        let expansion = anim::fraction(
            &ctx,
            egui::Id::new("rail-expansion"),
            if wants_expanded { 1.0 } else { 0.0 },
            // Widths move the whole layout: no bounce, or everything wobbles.
            theme.motion.default_spatial.without_bounce(),
        );
        let rail_w = if liquid { sidebar::width(expansion) } else { rail::width(expansion) };
        let rail_slot = rail_w;
        let rail_rect = Rect::from_min_size(full.min, vec2(rail_w, full.height()));

        // Supporting pane (inline on Large/XL). A part turned off in
        // Settings closes, and the pane comes back on a part that is on.
        if self.pane.is_some_and(|t| !t.on(&state.prefs)) {
            self.pane = None;
        }
        if let Some(t) = PaneTab::ALL.into_iter().find(|t| t.on(&state.prefs))
            && !self.last_pane.on(&state.prefs)
        {
            self.last_pane = t;
        }
        let inline_pane = class >= SizeClass::Large;
        // Dropping below Large turns the inline pane into a modal sheet: do
        // not pop it open over the content just because it was visible.
        if !inline_pane && self.was_inline {
            self.pane = None;
        }
        self.was_inline = inline_pane;
        let pane_target = if inline_pane && self.pane.is_some() {
            if class == SizeClass::ExtraLarge { 412.0 } else { 360.0 }
        } else {
            0.0
        };
        let pane_w = anim::f32(
            &ctx,
            egui::Id::new("pane-width"),
            pane_target,
            theme.motion.default_spatial.without_bounce(),
        )
        .max(0.0);
        let gap = 24.0 * (pane_w / 360.0).min(1.0);
        let content = Rect::from_min_max(
            pos2(full.left() + rail_slot, full.top()),
            pos2(full.right() - pane_w - gap, full.bottom()),
        );
        self.content_rect = content;

        self.rail(ui, rail_rect, expansion, can_toggle, state, out);
        // Rail collapse toggle on Large+, in the rail's top space (gone
        // when the rail is always compact).
        // Liquid Glass's sidebar renders its own collapse/expand button in
        // both expanded and compact modes.
        if can_toggle && !liquid {
            // Centred over the FAB icon (x 48 collapsed, 40 expanded).
            // In Sea Glass, sit inside the glass island head aligned with the top bar.
            let toggle_y = if sea { 14.0 } else { 2.0 };
            let r = Rect::from_min_size(rail_rect.min + vec2(28.0 - 8.0 * expansion, toggle_y), vec2(40.0, 40.0));
            let mut tui = ui.new_child(UiBuilder::new().max_rect(r).id_salt("rail-toggle"));
            let expanded = self.rail_expanded;
            let draw_toggle = |tui: &mut Ui| {
                tui.add(
                    crate::components::IconButton::new(if expanded { Icon::ChevronLeft } else { Icon::ChevronRight })
                        .size(crate::components::Size::S)
                        .tooltip(if expanded { nikgob_core::i18n::pages().collapse_menu } else { nikgob_core::i18n::pages().expand_menu }),
                )
                .clicked()
            };
            let clicked = if sea {
                crate::glass::with_glass_scope(&ctx, || draw_toggle(&mut tui))
            } else {
                draw_toggle(&mut tui)
            };
            if clicked {
                self.rail_expanded = !expanded;
            }
        }
        let route = self.route().clone();

        // Content panel: search bar on top, page under it, player floating.
        let margin = class.margin();
        let inner = content.shrink2(vec2(margin, 0.0));
        let search_focused = ctx.memory(|m| m.has_focus(egui::Id::new("main-search").with("edit")));
        let search_wide = search_focused || !self.search.is_empty() || !self.pages.library_filter().is_empty();
        // Liquid Glass: a light top bar with a compact capsule on the right
        // aligned at y_center = 35 with the sidebar head.
        // Sea Glass: a balanced 46 dp capsule beside history buttons at y_center = 37.
        // Material 3 Expressive: full-width 56 dp search bar untouched.
        let search_rect = if liquid {
            let w = anim::f32(
                &ctx,
                egui::Id::new("liquid-search-w"),
                if search_wide { 420.0 } else { 300.0 },
                theme.motion.default_spatial.without_bounce(),
            );
            let w = w.min(inner.width() - 104.0).max(160.0);
            Rect::from_min_size(pos2(inner.right() - w, content.top() + 15.0), vec2(w, 40.0))
        } else if sea {
            let hist_span = 38.0 + 8.0 + 38.0 + 16.0;
            let avail_after_hist = (inner.width() - hist_span).max(160.0);
            let target_w = if search_wide { 640.0 } else { 520.0 };
            let w = anim::f32(
                &ctx,
                egui::Id::new("sea-search-w"),
                target_w,
                theme.motion.default_spatial.without_bounce(),
            )
            .min(avail_after_hist)
            .max(160.0_f32.min(avail_after_hist));
            let span_left = inner.left() + hist_span;
            let ideal_x = inner.center().x - w * 0.5;
            let x = ideal_x.clamp(span_left, (inner.right() - w).max(span_left));
            Rect::from_min_size(pos2(x, content.top() + 14.0), vec2(w, 46.0))
        } else {
            Rect::from_min_size(inner.min + vec2(0.0, 16.0), vec2(inner.width(), 56.0))
        };
        // Liquid Glass only: the page runs edge to edge under the floating
        // top bar (its first rows start below it and scroll up under it);
        // Settings, «Карта сети» and the search page keep their own heads.
        // Sea Glass clips cleanly below the search capsule so content never
        // parks behind or above the search bar.
        let edge_to_edge = liquid
            && !matches!(route, Route::Settings | Route::Devices)
            && !(self.search_page && !self.search.trim().is_empty());
        let page_rect = if edge_to_edge {
            Rect::from_min_max(pos2(inner.left(), content.top()), inner.max)
        } else if sea {
            Rect::from_min_max(pos2(inner.left(), search_rect.bottom() + 12.0), inner.max)
        } else {
            Rect::from_min_max(pos2(inner.left(), search_rect.bottom() + 16.0), inner.max)
        };
        self.pages.top_inset = if edge_to_edge { search_rect.bottom() + 15.0 - content.top() } else { 0.0 };
        // History ← and → in their own tight Order::Middle Area (both Liquid
        // Glass and Sea Glass), leaving the gap between them and Search open
        // for page interaction.
        if liquid || sea {
            let (btn_sz, y_off, back_id, fwd_id) = if liquid {
                (36.0, 2.0, "liquid-back", "liquid-forward")
            } else {
                (38.0, 4.0, "sea-back", "sea-forward")
            };
            let back = Rect::from_min_size(pos2(inner.left(), search_rect.top() + y_off), vec2(btn_sz, btn_sz));
            let forward = back.translate(vec2(btn_sz + 8.0, 0.0));
            let mut go_back = false;
            let mut go_forward = false;
            let can_back = !self.past.is_empty() || self.stack.len() > 1;
            let can_forward = !self.future.is_empty();
            chrome_area(&ctx, "md3e-chrome-history", back.union(forward), |hist_ui| {
                let common = nikgob_core::i18n::common();
                if liquid::glass_button(hist_ui, back, egui::Id::new(back_id), Icon::ChevronLeft, can_back, common.back).clicked() {
                    go_back = true;
                }
                if liquid::glass_button(hist_ui, forward, egui::Id::new(fwd_id), Icon::ChevronRight, can_forward, common.forward).clicked() {
                    go_forward = true;
                }
            });
            if go_back && !self.history_back(&ctx, out) {
                self.back(&ctx, out);
            }
            if go_forward {
                self.history_forward(&ctx, out);
            }
        }

        if std::mem::take(&mut self.pages.focus_search) {
            self.search_focus = true;
        }
        // One field: on Библиотека (when not on the Search Page) the bar filters
        // the library (Enter or «Искать везде» opens the full Search Page);
        // elsewhere typing opens a compact Preview Dropdown over the current page,
        // and Enter / «Все результаты» opens the dedicated Search Page.
        let on_settings = route == Route::Settings;
        let mut draw_search = |bar_ui: &mut Ui| {
            if self.search.is_empty() && !self.search_page && self.pages.bar_filters_library(&route) {
                self.search_preview_open = false;
                self.search_preview_rect = Rect::NOTHING;
                pages::library_bar(bar_ui, search_rect, &mut self.pages, &mut self.search_focus, out);
            } else {
                let bar = pages::search_bar(bar_ui, search_rect, &mut self.search, &mut self.search_focus, self.search_page);
                let pasted = ctx.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Paste(_))));
                if bar.escaped {
                    ctx.input_mut(|i| {
                        i.consume_key(Modifiers::NONE, Key::Escape);
                    });
                    if self.search_preview_open || self.search_page || !self.search.is_empty() {
                        self.search_preview_open = false;
                        self.search_page = false;
                        self.search.clear();
                        if let Some(f) = ctx.memory(|m| m.focused()) {
                            ctx.memory_mut(|m| m.surrender_focus(f));
                        }
                    }
                } else {
                    if bar.back_clicked {
                        self.search.clear();
                        self.search_page = false;
                        self.search_preview_open = false;
                    } else if bar.cleared {
                        self.search_page = false;
                        self.search_preview_open = true;
                    }
                    if bar.edited {
                        self.search_edited = Some(std::time::Instant::now());
                        if !self.search_page {
                            self.search_preview_open = true;
                        }
                        if self.search.trim().is_empty() && self.search_page {
                            self.search_page = false;
                            self.search_preview_open = true;
                        }
                    } else if bar.focused && !self.search_page {
                        self.search_preview_open = true;
                    }

                    if (bar.submitted || (bar.edited && pasted)) && looks_like_music_url(&self.search) {
                        let url = self.search.trim().to_owned();
                        self.search.clear();
                        self.search_page = false;
                        self.search_preview_open = false;
                        self.search_sent.clear();
                        self.search_edited = None;
                        out.push(Command::OpenUrl(url));
                    } else if bar.submitted && !self.search.trim().is_empty() {
                        // Enter: open the dedicated Search Page immediately & save to history.
                        self.search_page = true;
                        self.search_preview_open = false;
                        self.search_edited = None;
                        Self::remember_search(state, &self.search, out);
                        if state.prefs.prowlarr_configured {
                            out.push(Command::SearchTorrents(self.search.trim().to_owned()));
                        }
                    }

                    // Dismiss preview dropdown on a pointer press outside both the bar and dropdown,
                    // or when the window loses focus.
                    if self.search_preview_open && !self.search_page {
                        let clicked_outside = ctx.input(|i| {
                            !i.focused
                                || (i.pointer.any_pressed()
                                    && i.pointer.interact_pos().is_some_and(|p| {
                                        !search_rect.contains(p) && !self.search_preview_rect.contains(p)
                                    }))
                        });
                        if clicked_outside {
                            self.search_preview_open = false;
                        }
                    }
                }
            }
        };
        if glass {
            chrome_area(&ctx, "md3e-chrome-search", search_rect, draw_search);
        } else {
            draw_search(ui);
        }
        if let Some(q) = self.pages.search_everywhere.take() {
            self.pages.set_library_filter("");
            self.search = q;
            self.search_page = true;
            self.search_preview_open = false;
            self.search_edited = None;
            Self::remember_search(state, &self.search, out);
            self.search_focus = true;
        }
        if self.search_preview_open && !self.search_page {
            pages::ensure_mixed_sources(&ctx, state, out);
        }
        self.flush_search(&ctx, out);

        // Page with nav transition.
        let t = anim::now(&ctx);
        let (k, settled) = self.nav_anim.value_and_settled(t);
        if !settled {
            ctx.request_repaint();
        }
        let k = k.clamp(0.0, 1.0);
        let offset = if self.nav_dir != 0.0 {
            vec2(self.nav_dir * 22.0 * k, 0.0)
        } else {
            vec2(0.0, 8.0 * k)
        };
        let page_ui_rect = page_rect.translate(offset);
        let mut page_ui = ui.new_child(
            UiBuilder::new()
                .max_rect(page_ui_rect)
                .id_salt(("page", self.stack.len())),
        );
        page_ui.set_clip_rect(page_rect.expand2(vec2(6.0, 0.0)).intersect(content));
        page_ui.multiply_opacity((1.0 - k * 1.35).clamp(0.0, 1.0));
        let bar_shown = state.player.current.is_some()
            || !state.queue.next.is_empty()
            || state.target.is_some()
            || output::handoff_visible(&ctx, state).is_some();
        let bottom_inset = if glass {
            if bar_shown {
                if liquid { liquid_player::HEIGHT + 14.0 + 16.0 } else { 64.0 + 16.0 + 16.0 }
            } else {
                24.0
            }
        } else {
            64.0 + 16.0 + 16.0
        };
        let mut nav = None;
        let _page_scope = crate::prof::scope("layout.page");
        self.pages.liquid_bar_title = None;
        if self.search_page && !self.search.trim().is_empty() {
            nav = pages::search_results(&mut page_ui, &self.search, on_settings, state, bottom_inset, &mut self.pages, out).or(nav);
        } else {
            nav = pages::page(&mut page_ui, &route, state, bottom_inset, &mut self.pages, out);
        }
        // Liquid Glass: a detail page whose editorial title scrolled out of
        // sight hands its title to the top bar, centred between ←/→ and Search.
        if liquid
            && let Some(title) = self.pages.liquid_bar_title.as_deref()
            && !title.is_empty()
        {
            let span_left = inner.left() + 80.0 + 16.0;
            let span_right = search_rect.left() - 16.0;
            let max_pill_w = span_right - span_left;
            if max_pill_w >= 96.0 {
                let color = crate::glass::label(&theme);
                let galley = crate::components::text_line(
                    ui.painter(),
                    title,
                    crate::TypeRole::TitleSmall.emphasized(),
                    color,
                    (max_pill_w - 28.0).max(40.0),
                );
                let pill_w = (galley.size().x + 28.0).min(max_pill_w);
                let pill_h = 36.0;
                let ideal_x = inner.center().x - pill_w * 0.5;
                let x = ideal_x.clamp(span_left, (span_right - pill_w).max(span_left));
                let title_rect = Rect::from_min_size(
                    pos2(x, search_rect.center().y - pill_h * 0.5),
                    vec2(pill_w, pill_h),
                );
                chrome_area(&ctx, "md3e-chrome-title", title_rect, |tui| {
                    crate::glass::Glass::new(title_rect).paint(tui.painter());
                    let pos = title_rect.center() - galley.size() * 0.5;
                    tui.painter().with_clip_rect(title_rect.shrink2(vec2(10.0, 0.0))).galley(pos, galley, color);
                });
            }
        }

        // Floating Search Preview dropdown over the current page (distinct from the Search Page).
        if self.search_preview_open && !self.search_page {
            let is_url = looks_like_music_url(&self.search);
            // Liquid Glass: wider than its pill, along its right edge.
            let anchor = if liquid {
                Rect::from_min_max(pos2((search_rect.right() - 480.0).max(inner.left()), search_rect.top()), search_rect.max)
            } else {
                search_rect
            };
            let prev = pages::search_preview(&ctx, anchor, &self.search, on_settings, is_url, state, out);
            self.search_preview_rect = prev.rect;
            if prev.rect.is_positive() {
                self.chrome.wheel_block(prev.rect);
            }
            if let Some(id) = prev.open_setting {
                self.search.clear();
                self.search_preview_open = false;
                self.search_page = false;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
                self.pages.open_setting(id);
            } else if let Some(url) = prev.open_url {
                self.search.clear();
                self.search_preview_open = false;
                self.search_page = false;
                self.search_sent.clear();
                self.search_edited = None;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
                out.push(Command::OpenUrl(url));
            } else if let Some(q) = prev.pick_query {
                self.search = q;
                self.search_page = true;
                self.search_preview_open = false;
                self.search_edited = None;
                Self::remember_search(state, &self.search, out);
                self.flush_search(&ctx, out);
                ctx.request_repaint();
            } else if prev.open_full_page {
                self.search_page = true;
                self.search_preview_open = false;
                self.search_edited = None;
                Self::remember_search(state, &self.search, out);
                if state.prefs.prowlarr_configured {
                    out.push(Command::SearchTorrents(self.search.trim().to_owned()));
                }
                self.flush_search(&ctx, out);
                ctx.request_repaint();
            } else if let Some(r) = prev.nav {
                Self::remember_search(state, &self.search, out);
                self.search_preview_open = false;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
                nav = Some(r);
            } else if prev.played {
                Self::remember_search(state, &self.search, out);
                self.search_preview_open = false;
                if let Some(f) = ctx.memory(|m| m.focused()) {
                    ctx.memory_mut(|m| m.surrender_focus(f));
                }
            }
        } else {
            self.search_preview_rect = Rect::NOTHING;
        }
        // The settings' live stage, when the page asked for it: in a layer
        // just over the page's, under the pane, menus, dialogs and snackbars.
        self.stage.draw(
            &ctx,
            page_ui.layer_id(),
            page_ui.clip_rect(),
            page_ui.opacity(),
            state,
            (self.pages.levels_bass, &self.chrome.bands),
        );
        if let Some(r) = nav {
            if !self.search.trim().is_empty() {
                Self::remember_search(state, &self.search, out);
            }
            self.navigate(&ctx, r, out);
        }
        // Liquid Glass: scroll-gated top edge dissolve with an opaque cap over
        // the gap above the floating bar. Sea Glass & Material: subtle 18 dp
        // linear alpha feather at page_rect.top() once scrolled (zero GPU pass).
        if edge_to_edge {
            let scroll_k = (self.pages.scroll_now / 28.0).clamp(0.0, 1.0);
            if scroll_k > 0.001 {
                let band = Rect::from_min_max(pos2(page_rect.left(), content.top()), pos2(page_rect.right(), search_rect.bottom() + 30.0));
                let top_cap_px = (search_rect.top() - content.top()).max(0.0);
                crate::glass::scroll_edge_strength(
                    &ui.painter().with_clip_rect(page_rect),
                    band,
                    crate::glass::EdgeSide::Top,
                    s.surface,
                    scroll_k,
                    top_cap_px,
                );
            }
        } else if self.pages.scroll_now > 1.0 {
            let strength = (self.pages.scroll_now / 24.0).clamp(0.0, 1.0) * if sea { 1.0 } else { 0.85 };
            let band = Rect::from_min_max(
                pos2(page_rect.left(), page_rect.top()),
                pos2(page_rect.right(), (page_rect.top() + 18.0).min(page_rect.bottom())),
            );
            paint_top_feather(&ui.painter().with_clip_rect(page_rect), band, s.surface, strength);
        }

        drop(_page_scope);
        // Floating player.
        // A running sleep timer's chip or a handoff pill widens the pill by its
        // own room (where the window has it), so it takes nothing from the rest.
        let max_bar_w = (content.width() - 32.0).max(0.0);
        let sleep_extra = sleep_ui::chip_width(ui, state, "bar-sleep", false);
        let handoff_h = if liquid { 30.0 } else { 32.0 };
        let handoff_extra = output::handoff_bar_extra(ui, "bar-handoff", output::handoff_visible(&ctx, state).as_ref(), handoff_h);
        let bar_cap = if liquid { 900.0 } else { 960.0 } + sleep_extra + handoff_extra;
        let bar_w = max_bar_w.min(bar_cap);
        let bar_headroom = (max_bar_w - bar_w).max(0.0);
        let bar = if liquid {
            // Liquid Glass: a slimmer capsule.
            let h = liquid_player::HEIGHT;
            Rect::from_center_size(pos2(content.center().x, content.bottom() - 14.0 - h * 0.5), vec2(bar_w, h))
        } else {
            Rect::from_center_size(
                pos2(content.center().x, content.bottom() - 16.0 - 32.0),
                vec2(bar_w, 64.0),
            )
        };
        self.bar_rect = bar;
        // While Now Playing grows out of it, the overlay draws the bar.
        if bar_shown && !self.chrome.np_covering {
            let bo = chrome_area(&ctx, "md3e-chrome-player", bar, |bar_ui| {
                player_bar::show(
                    bar_ui,
                    bar,
                    bar_headroom,
                    state,
                    self.pane,
                    class == SizeClass::Medium,
                    &mut self.chrome,
                    out,
                )
            });
            if bo.open_now_playing || std::mem::take(&mut self.pages.open_now_playing) {
                self.set_now_playing(&ctx, true);
            }
            if let Some(tab) = bo.toggle_pane {
                self.pane = if self.pane == Some(tab) { None } else { Some(tab) };
            }
        } else if self.chrome.np_covering && state.player.current.is_some() {
            // The overlay's layers miss a click now and then (an area's first
            // frame takes no input): the pill's spot still turns Now Playing
            // around instead of clicking the page under it.
            if ui.interact(bar, ui.id().with("bar-under-np"), egui::Sense::click()).clicked() {
                let open = !self.now_playing;
                self.set_now_playing(&ctx, open);
            }
        }

        // Supporting pane.
        let mut configure_lyrics = false;
        if let Some(mut tab) = self.pane.or(Some(self.last_pane)) {
            if inline_pane && pane_w > 1.0 {
                let po = if glass {
                    let inset = if liquid { 10.0 } else { 12.0 };
                    let k_pane = (pane_w / pane_target.max(1.0)).clamp(0.0, 1.0);
                    let rect = Rect::from_min_max(
                        pos2(full.right() - pane_w, full.top() + inset),
                        pos2(full.right() - inset * k_pane, full.bottom() - inset),
                    );
                    let radius = if liquid { sidebar::RADIUS } else { 24.0 };
                    let mut gp = ui.painter().clone();
                    gp.set_clip_rect(crate::glass::shadow_extent(rect).intersect(full));
                    crate::glass::Glass::new(rect).squircle(radius).large(true).paint(&gp);
                    let mut pui = ui.new_child(
                        UiBuilder::new()
                            .max_rect(rect.shrink(16.0))
                            .id_salt("pane"),
                    );
                    pui.set_clip_rect(rect);
                    crate::glass::with_glass_scope(&ctx, || {
                        pane::show(&mut pui, state, &mut tab, self.pages.levels_bass, out)
                    })
                } else {
                    let rect = Rect::from_min_max(
                        pos2(full.right() - pane_w, full.top() + 16.0),
                        pos2(full.right() - 16.0 * (pane_w / pane_target.max(1.0)), full.bottom() - 16.0),
                    );
                    ui.painter().rect_filled(
                        rect,
                        crate::tokens::shape::EXTRA_LARGE as u8,
                        s.surface_container_low,
                    );
                    let mut pui = ui.new_child(
                        UiBuilder::new()
                            .max_rect(rect.shrink(16.0))
                            .id_salt("pane"),
                    );
                    pui.set_clip_rect(rect);
                    pane::show(&mut pui, state, &mut tab, self.pages.levels_bass, out)
                };
                configure_lyrics = po.configure_lyrics;
                let closed = po.closed;
                if self.pane.is_some() {
                    self.pane = (!closed).then_some(tab);
                    self.last_pane = tab;
                }
            } else if !inline_pane {
                // Medium/Expanded: a modal side sheet over the content.
                let mut open = self.pane.is_some();
                let mut closed = false;
                SideSheet::new("md3e-pane-sheet").show(&ctx, &mut open, |ui| {
                    let po = pane::show(ui, state, &mut tab, self.pages.levels_bass, out);
                    configure_lyrics = po.configure_lyrics;
                    closed = po.closed;
                });
                open &= !closed;
                if self.pane.is_some() {
                    self.pane = open.then_some(tab);
                    if open {
                        self.last_pane = tab;
                    }
                }
            }
        }
        if configure_lyrics {
            self.pages.open_setting_group(lyrics_ui::SETTINGS);
        }
    }
}

/// Hosts a floating chrome island in a tightly-scoped `Order::Middle`
/// `egui::Area` so `AreaState` registers in `memory.areas` and occludes
/// `Order::Background` hit-tests without clipping outer drop shadows.
fn chrome_area<R>(
    ctx: &Context,
    id: impl egui::AsId,
    rect: Rect,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Area::new(egui::Id::new(id))
        .order(egui::Order::Middle)
        .fixed_pos(rect.min)
        .default_size(rect.size())
        .fade_in(false)
        .constrain(false)
        .interactable(true)
        .show(ctx, |ui| {
            ui.set_min_size(rect.size());
            ui.set_max_size(rect.size());
            let mut child = ui.new_child(UiBuilder::new().max_rect(rect));
            child.set_clip_rect(rect.expand(36.0).intersect(ctx.content_rect()));
            add(&mut child)
        })
        .inner
}

/// Non-blurring linear alpha feather into `surface` at the top of a scrolled
/// Sea Glass page (zero GPU blur pass).
fn paint_top_feather(painter: &egui::Painter, band: Rect, surface: egui::Color32, strength: f32) {
    let strength = strength.clamp(0.0, 1.0);
    if !band.is_positive() || strength <= 0.001 {
        return;
    }
    let (y0, h) = (band.top(), band.height().max(1.0));
    let mut mesh = egui::Mesh::default();
    let rows = 8u32;
    for i in 0..=rows {
        let f = i as f32 / rows as f32;
        let y = y0 + h * f;
        let t = 1.0 - f;
        let m = t * t * (3.0 - 2.0 * t);
        let color = surface.gamma_multiply(m * strength);
        mesh.vertices.push(egui::epaint::Vertex { pos: pos2(band.left(), y), uv: egui::epaint::WHITE_UV, color });
        mesh.vertices.push(egui::epaint::Vertex { pos: pos2(band.right(), y), uv: egui::epaint::WHITE_UV, color });
        if i > 0 {
            let b = i * 2;
            mesh.add_triangle(b - 2, b - 1, b + 1);
            mesh.add_triangle(b - 2, b + 1, b);
        }
    }
    painter.add(egui::Shape::mesh(mesh));
}

