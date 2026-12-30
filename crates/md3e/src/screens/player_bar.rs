//! The floating player: a vibrant floating toolbar with cover, title,
//! transport, progress and quick toggles.

use std::time::Duration;

use egui::{Rect, Sense, Ui, vec2};

/// The seek bar's room (its times beside it) below which the output pill
/// shows its button alone.
const SLIDER_ROOMY: f32 = 360.0;
/// Slider room needed to keep the full «Продолжить с <устройство>» pill.
const HANDOFF_FULL_ROOM: f32 = 200.0;
/// Slider room needed to keep the short «Продолжить» pill (preserves times).
const HANDOFF_SHORT_ROOM: f32 = 165.0;
use nikgob_view::{Command, LikeTarget, Repeat, Status, ViewState};

use super::{
    PaneTab,
    chrome::{self, Act, Chrome, WheelZone, Where},
    common,
};
use crate::{
    Icon, Theme, TypeRole,
    components::{
        IconButton, Size, Slider, Style, ToolbarColor, button::Colors, floating_toolbar, toolbar,
    },
};

pub struct BarOutput {
    pub open_now_playing: bool,
    pub toggle_pane: Option<PaneTab>,
}

/// Draws the player in `rect` (64 tall). `medium` = Medium size class.
/// `bar_headroom` is how much wider the floating bar can still grow inside
/// the window for the handoff pill once its entrance spring settles.
#[allow(clippy::too_many_arguments)]
pub fn show(
    ui: &mut Ui,
    rect: Rect,
    bar_headroom: f32,
    state: &ViewState,
    pane: Option<PaneTab>,
    medium: bool,
    chrome: &mut Chrome,
    out: &mut Vec<Command>,
) -> BarOutput {
    // Liquid Glass has a player of its own.
    if crate::glass::liquid(ui.ctx()) {
        return super::liquid_player::show(ui, rect, bar_headroom, state, pane, medium, chrome, out);
    }
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let sea = crate::glass::sea(&ctx);
    let sea_palette = sea.then(|| crate::glass::surface::palette(&theme)).flatten();
    let s = theme.scheme;
    let p = &state.player;
    let mut result = BarOutput {
        open_now_playing: false,
        toggle_pane: None,
    };
    let item = toolbar::themed_item_colors(ToolbarColor::Vibrant, &theme);
    // Narrow pills drop the extras (they live in Now Playing) and show a
    // thin progress line instead of the slider.
    let wide = !medium && rect.width() >= 820.0;
    let compact = medium || rect.width() < 700.0;
    let (bar_bg, on) = toolbar::themed_colors(ToolbarColor::Vibrant, &theme);
    chrome.set_volume_button(None);
    if !chrome.np_covering {
        chrome.volume_zone(rect, WheelZone::Bar);
    }
    // The hero button must stand out from the pill whatever the palette:
    // primary on primary-container can be nearly the same tone.
    let play_colors = if crate::color::contrast_ratio(s.primary, bar_bg) >= 2.5 {
        Colors { container: s.primary, content: s.on_primary, border: egui::Color32::TRANSPARENT }
    } else {
        Colors { container: on, content: bar_bg, border: egui::Color32::TRANSPARENT }
    };
    let play_btn_colors = if sea {
        crate::glass::surface::hero_button(&theme).unwrap_or(play_colors)
    } else {
        play_colors
    };
    let mut title_rect = Rect::NOTHING;
    let mut no_slider = false;

    let (pill, ()) = floating_toolbar(ui, rect, ToolbarColor::Vibrant, |ui| {
        let mut content = |ui: &mut Ui| {
            // Cover + title: opens Now Playing.
            let info_w = if wide { 220.0 } else { 172.0 };
            let (info_rect, info) = ui.allocate_exact_size(vec2(info_w, 48.0), Sense::click());
            let cover = Rect::from_min_size(info_rect.min, vec2(48.0, 48.0));
            let current = p.current.as_ref();
            common::cover_swap(ui, egui::Id::new("bar-cover"), current.and_then(|t| t.cover.as_ref()), cover, 24.0);
            if sea {
                let rim = crate::glass::surface::card(&theme, 0, true).map_or_else(
                    || {
                        egui::Stroke::new(
                            0.5,
                            if theme.dark {
                                egui::Color32::WHITE.gamma_multiply(0.10)
                            } else {
                                egui::Color32::BLACK.gamma_multiply(0.06)
                            },
                        )
                    },
                    |c| c.cover_rim,
                );
                ui.painter().rect_stroke(cover, 24.0, rim, egui::StrokeKind::Inside);
            }
            let text_rect = Rect::from_min_max(
                info_rect.min + vec2(56.0, 4.0),
                info_rect.max - vec2(0.0, 4.0),
            );
            title_rect = text_rect;
            // A new track's title and artists rise into place.
            let enter = common::enter_k(ui.ctx(), egui::Id::new("bar-text"), current.map(|t| t.id));
            let mut tui = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(text_rect.translate(vec2(0.0, 6.0 * (1.0 - enter))))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            tui.multiply_opacity(enter.clamp(0.0, 1.0));
            tui.spacing_mut().item_spacing.y = 0.0;
            match current {
                Some(t) => {
                    let style = TypeRole::TitleSmall.style();
                    let avail_w = tui.available_width().max(1.0);
                    let (_, r) = tui.allocate_space(vec2(avail_w, style.line_height));
                    crate::components::marquee::paint_moving(&tui, r.min, egui::Id::new("bar-title"), &t.title, style, on, avail_w, p.status == Status::Playing);
                    // Each artist opens their page; the rest of the block opens
                    // Now Playing.
                    let format = TypeRole::BodySmall.style().text_format(on.gamma_multiply(0.8));
                    if let Some(r) = super::artist_links::label(&mut tui, "bar-artists", &t.artist, &t.artists, format) {
                        chrome.nav = Some(r);
                    }
                }
                None => {
                    common::label(&mut tui, nikgob_core::i18n::player().nothing_playing, TypeRole::TitleSmall, on);
                }
            }
            if info.clicked() && current.is_some() {
                result.open_now_playing = true;
            }

            ui.add_space(8.0);
            // Toggles sit on a tinted disc while on: the pill's flat item
            // colours alone look the same either way.
            let toggle_colors = |on_: bool| {
                if sea {
                    crate::glass::surface::toggle_in_glass(&theme, on_).unwrap_or(item)
                } else if on_ {
                    Colors { container: on.gamma_multiply(0.24), ..item }
                } else {
                    item
                }
            };
            // The optional buttons only where Settings → Вид shows them (their
            // keys work anyway).
            let buttons = state.prefs.player_buttons;
            // While «Моя волна» plays, shuffling means nothing: the same slot
            // turns the wave to another of the user's clusters.
            if buttons.shuffle
                && super::wave_plays(state)
                && ui
                    .add(IconButton::new(Icon::Refresh).colors(item).tooltip(nikgob_core::i18n::player().wave_direction).id_salt("bar-vibe"))
                    .clicked()
            {
                out.push(Command::OtherVibe);
            }
            if buttons.shuffle
                && !super::wave_plays(state)
                && ui
                    .add(
                        IconButton::new(Icon::Shuffle)
                            .selected(p.shuffle)
                            .colors(toggle_colors(p.shuffle))
                            .tooltip(if p.shuffle { nikgob_core::i18n::player().shuffle_on_tip } else { nikgob_core::i18n::player().shuffle_queue_tip })
                            .id_salt("bar-shuffle"),
                    )
                    .clicked()
            {
                out.push(Command::ToggleShuffle);
            }
            if ui
                .add(IconButton::new(Icon::SkipPrevious).colors(item).tooltip(nikgob_core::i18n::player().prev_tooltip))
                .clicked()
            {
                chrome.clear_pending_play();
                chrome::press_previous(ui.ctx(), state, out);
            }
            // Another device's music while its link is lost is not shown as
            // playing; while its state comes late, the loading indicator.
            let mut playing = p.status == Status::Playing && !super::output::lost(state);
            let raw_buffering = p.status == Status::Buffering || super::output::reconnecting(state);
            let buffering = chrome.buffering_spinner(ui.ctx(), state);
            // Remote Connect presses may show ahead of peer echo (never masking Buffering).
            if !raw_buffering
                && let Some(target) = chrome.pending_play_for(state)
            {
                playing = target;
            }
            // Play/pause: filled toggle M; playing = square, paused = round.
            // A stream that is still opening shows a loading indicator instead.
            let mut play_btn = IconButton::new(Icon::PlayArrow)
                .selected_icon(Icon::Pause)
                .size(Size::M)
                .style(Style::Filled)
                .selected(playing || raw_buffering)
                .colors(play_btn_colors)
                .filled_icon(true)
                .tooltip(if buffering { nikgob_core::i18n::player().buffering_tip } else { nikgob_core::i18n::player().play_pause_tip })
                .id_salt("bar-play");
            if sea && buffering {
                play_btn = play_btn.glyph(|_, _, _| {});
            }
            let play = ui.add(play_btn);
            if buffering {
                let bg = if sea { egui::Color32::TRANSPARENT } else { play_btn_colors.container };
                common::buffering_overlay(ui, play.rect, bg, play_btn_colors.content);
            }
            if play.clicked() {
                chrome.toggle_play(ui.ctx(), state, out);
            }
            if ui
                .add(IconButton::new(Icon::SkipNext).colors(item).tooltip(nikgob_core::i18n::player().next_tooltip))
                .clicked()
            {
                chrome.clear_pending_play();
                out.push(Command::Next);
            }
            if buttons.repeat
                && ui
                    .add(
                        IconButton::new(repeat_icon(p.repeat))
                            .selected(p.repeat != Repeat::Off)
                            .colors(toggle_colors(p.repeat != Repeat::Off))
                            .tooltip(repeat_tip(p.repeat))
                            .id_salt("bar-repeat"),
                    )
                    .clicked()
            {
                out.push(Command::CycleRepeat);
            }
            ui.add_space(8.0);

            // The queue's button is Now Playing's alone (Q opens it from here);
            // the lyrics button only with the pane's lyrics turned on in
            // Settings. The room of a button that is off goes to the slider.
            let lyrics_on = PaneTab::Lyrics.on(&state.prefs);
            let (show_like, show_lyrics, show_volume) = (!compact && buttons.like, wide && lyrics_on && buttons.lyrics, wide);
            let trailing = [show_like, show_lyrics, show_volume, true].into_iter().filter(|b| *b).count();
            // The seek bar comes first: short of room for it, the pill of the
            // device's name gives way to the button alone (its name in the
            // tooltip, its accent kept), then goes into ⋮.
            let mut output_look = super::output::Look {
                circle: 40.0,
                pill: 26.0,
                content: item.content,
                accent: (play_btn_colors.container, play_btn_colors.content),
                collapsed: rect.width() < 520.0,
            };
            // On the pill only while another device plays (whose volume the
            // wheel turns); while this computer plays, «Где играть» is in ⋮.
            let mut output_on = super::output::available(state) && state.target.is_some();
            let slider_min = if compact { 112.0 } else { 160.0 };
            let sleep_full = super::sleep_ui::chip_width(ui, state, "bar-sleep", false);
            let karaoke_full = super::karaoke_ui::bar_chip_width(ui, state, "bar-karaoke", false);
            let karaoke_avail = state.karaoke.available && current.is_some();
            // Another device plays while nothing plays here: the pill that
            // brings its music here, smaller as room runs short (the seek
            // bar first), gone short of room for the bar.
            let handoff = super::output::handoff_visible(ui.ctx(), state);
            let (handoff_bg, handoff_fg) = if sea {
                crate::glass::surface::chip(&theme, true, true, true).map_or((on.gamma_multiply(0.24), on), |c| (c.fill, c.fg))
            } else {
                (on.gamma_multiply(0.24), on)
            };
            let mut handoff_look = super::output::HandoffLook {
                height: 32.0,
                colors: (handoff_bg, handoff_fg),
                size: if wide { super::output::HandoffSize::Full } else { super::output::HandoffSize::Short },
            };
            let handoff_extra_now = super::output::handoff_bar_extra(ui, "bar-handoff", handoff.as_ref(), handoff_look.height);
            let handoff_room = |ui: &Ui, look| {
                let w = super::output::handoff_measure(ui, handoff.as_ref(), look);
                let growth = (w + 4.0 - handoff_extra_now).max(0.0).min(bar_headroom);
                ui.available_width() + growth
                    - trailing as f32 * 44.0
                    - w
                    - 4.0
                    - sleep_full
                    - karaoke_full
                    - 8.0
            };
            let mut handoff_on = handoff.is_some();
            if handoff_on {
                let min_room = if current.is_some() { 112.0 } else { 0.0 };
                loop {
                    let need = match handoff_look.size {
                        super::output::HandoffSize::Full => HANDOFF_FULL_ROOM,
                        super::output::HandoffSize::Short => HANDOFF_SHORT_ROOM,
                        super::output::HandoffSize::Icon => min_room,
                    };
                    if handoff_room(ui, handoff_look) >= need {
                        break;
                    }
                    let Some(smaller) = handoff_look.size.smaller() else {
                        handoff_on = false;
                        break;
                    };
                    handoff_look.size = smaller;
                }
            }
            let handoff_w = super::output::handoff_width(ui, "bar-handoff", handoff.as_ref(), handoff_look, handoff_on);
            let handoff_room_w = if handoff_w > 0.0 { handoff_w + 4.0 } else { 0.0 };
            let room_for = |ui: &Ui, look, on| {
                let w = super::output::slot_width(ui, state, "bar-output", look, on);
                ui.available_width()
                    - trailing as f32 * 44.0
                    - if w > 0.0 { w + 4.0 } else { 0.0 }
                    - handoff_room_w
                    - sleep_full
                    - karaoke_full
                    - 8.0
            };
            if output_on && !output_look.collapsed && room_for(ui, output_look, true) < SLIDER_ROOMY {
                output_look.collapsed = true;
            }
            if output_on && room_for(ui, output_look, true) < slider_min {
                output_on = false;
            }
            let output_w = super::output::slot_width(ui, state, "bar-output", output_look, output_on);
            let output_room = if output_w > 0.0 { output_w + 4.0 } else { 0.0 } + handoff_room_w;

            // Progress: label, slider, label; a bare slider when narrower; a
            // line under the title when there is no room at all.
            // A running sleep timer's chip before the ⋮: with its time while
            // the slider keeps its room, else the moon alone (never a button
            // less).
            let buttons_w = trailing as f32 * 44.0 + output_room;
            let sleep_small = !wide
                || ui.available_width() - buttons_w - sleep_full - karaoke_full - 8.0 < slider_min;
            let sleep_w = if sleep_small {
                super::sleep_ui::chip_width(ui, state, "bar-sleep", true)
            } else {
                sleep_full
            };
            let karaoke_small = !wide
                || ui.available_width() - buttons_w - sleep_w - karaoke_full - 8.0 < slider_min;
            let karaoke_w = if karaoke_small {
                super::karaoke_ui::bar_chip_width(ui, state, "bar-karaoke", true)
            } else {
                karaoke_full
            };
            let trailing_w = buttons_w + sleep_w + karaoke_w;
            let avail = ui.available_width() - trailing_w - 8.0;
            // Too narrow for the times beside it (a sleep timer's moon took
            // the room): the bare slider too.
            if (compact || avail <= 160.0) && avail >= 112.0 {
                let dur = p.duration.unwrap_or_default();
                let speed = p.speed;
                let mut sl = Slider::new("bar-progress", p.fraction_now())
                    .wave_group("live-player-progress")
                    .width(avail - 8.0)
                    .track(8.0)
                    .wavy(playing && state.prefs.progress_wave)
                    .value_label(move |v| common::fmt_time(nikgob_view::heard_time(dur.mul_f32(v), speed)));
                if !sea {
                    sl = sl.colors(on, on.gamma_multiply(0.24));
                }
                let out_s = sl.show(ui);
                common::progress_frames(ui.ctx(), p, out_s.response.rect.width());
                if let Some(v) = out_s.committed {
                    out.push(Command::Seek(dur.mul_f32(v)));
                }
                ui.add_space(4.0);
            } else if compact {
                no_slider = true;
                ui.add_space(avail.max(0.0));
            } else if avail > 160.0 {
                let pos = p.position_now();
                let dur = p.duration.unwrap_or_default();
                let speed = p.speed;
                time_label(ui, nikgob_view::heard_time(pos, speed), on);
                let slider_w = avail - 2.0 * 44.0;
                let mut sl = Slider::new("bar-progress", p.fraction_now())
                    .wave_group("live-player-progress")
                    .width(slider_w)
                    .wavy(playing && state.prefs.progress_wave)
                    .value_label(move |v| common::fmt_time(nikgob_view::heard_time(dur.mul_f32(v), speed)));
                if !sea {
                    sl = sl.colors(on, on.gamma_multiply(0.24));
                }
                let out_s = sl.show(ui);
                common::progress_frames(ui.ctx(), p, out_s.response.rect.width());
                if let Some(v) = out_s.committed {
                    out.push(Command::Seek(dur.mul_f32(v)));
                }
                time_label(ui, nikgob_view::heard_time(dur, speed), on);
            } else {
                ui.add_space(avail.max(0.0));
            }

            if show_like {
                let liked = current.is_some_and(|t| t.liked);
                let like_colors = if sea {
                    if liked {
                        let accent = sea_palette.map_or(item.content, |pal| pal.accent_stroke);
                        Colors { container: egui::Color32::TRANSPARENT, content: accent, border: egui::Color32::TRANSPARENT }
                    } else {
                        toggle_colors(false)
                    }
                } else {
                    item
                };
                if ui
                    .add(
                        IconButton::new(Icon::Favorite)
                            .selected(liked)
                            .colors(like_colors)
                            .tooltip(format!("{} (Ctrl+L)", super::pages::like_label(liked)))
                            .id_salt("bar-like"),
                    )
                    .clicked()
                    && let Some(t) = current
                {
                    out.push(Command::Like(LikeTarget::Track(t.id), !liked));
                }
            }
            if show_lyrics
                && ui
                    .add(
                        IconButton::new(Icon::Lyrics)
                            .selected(pane == Some(PaneTab::Lyrics))
                            .colors(if sea { toggle_colors(pane == Some(PaneTab::Lyrics)) } else { item })
                            .tooltip(nikgob_core::i18n::lyrics().title)
                            .id_salt("bar-lyrics"),
                    )
                    .clicked()
            {
                result.toggle_pane = Some(PaneTab::Lyrics);
            }
            super::output::handoff_pill(ui, "bar-handoff", handoff.as_ref(), handoff_look, handoff_on, out);
            super::output::button(ui, state, "bar-output", output_look, output_on, chrome);
            if show_volume {
                let level = chrome.volume_now(ui.ctx(), state);
                let mut btn = IconButton::new(Icon::volume(level, p.muted))
                    .colors(item)
                    .id_salt("bar-volume");
                if !chrome.volume_open() {
                    btn = btn.tooltip(nikgob_core::i18n::player().volume_tip);
                }
                let vol = ui.add(btn);
                if !chrome.np_covering {
                    chrome.set_volume_button(Some(vol.rect));
                }
                if vol.clicked() {
                    out.push(Command::ToggleMute);
                }
            }
            let (sleep_bg, sleep_fg) = if sea {
                crate::glass::surface::chip(&theme, true, true, true)
                    .map_or((on.gamma_multiply(0.24), on), |c| (c.fill, c.fg))
            } else {
                (on.gamma_multiply(0.24), on)
            };
            // Strictly MD3E tonal chip for active karaoke on the player bar.
            super::karaoke_ui::bar_chip(
                ui,
                state,
                "bar-karaoke",
                on.gamma_multiply(0.24),
                on,
                karaoke_small,
            );
            super::sleep_ui::chip(ui, state, "bar-sleep", sleep_bg, sleep_fg, sleep_small, out);
            let more = ui.add(
                IconButton::new(Icon::MoreVert)
                    .colors(item)
                    .tooltip(nikgob_core::i18n::common().more)
                    .id_salt("bar-more"),
            );
            // What does not fit in the pill lives in the menu, before the
            // track's one list.
            let mut top = Vec::new();
            top.extend((!show_like).then_some(Act::Like));
            // «Текст песни» whenever its button is not on the pill: the
            // side pane shows it, or Now Playing when the pane has none.
            top.extend((!show_lyrics).then_some(Act::Lyrics));
            top.extend((!show_volume).then_some(Act::Volume));
            top.extend((super::output::available(state) && !output_on).then_some(Act::Output));
            // Placed by «Меню трека» like Now Playing's (F12 anyway).
            top.push(Act::Visualizer);
            top.push(Act::SleepMenu);
            if karaoke_avail {
                top.push(Act::Karaoke);
            }
            if let Some(t) = current {
                // «Источник и качество»: the side pane when it is on, else its
                // own window.
                chrome.track_menu(&more, "bar-more", || Chrome::player_rows(ui.ctx(), t, state, &top, true, false), t, state, Where::Bar, out);
                // A right click on the track (its cover and title): the same.
                chrome.track_context_menu(&info, "bar-track", || Chrome::player_rows(ui.ctx(), t, state, &top, true, false), t, state, Where::Bar, out);
            } else {
                // Nothing plays: the player's own rows that need no track
                // (the volume, «Где играть», the sleep timer).
                chrome.own_menu(&more, "bar-more", || Chrome::own_rows(state, &top), state, out);
            }
        };
        if sea {
            crate::glass::with_glass_scope(&ctx, || content(ui));
        } else {
            content(ui);
        }
    });
    // A click on the pill between the controls opens Now Playing too.
    if pill.clicked() && p.current.is_some() {
        result.open_now_playing = true;
    }

    // No room for a slider: a 3 dp line under the title.
    if no_slider && title_rect.is_positive() {
        let f = p.fraction_now();
        let y = title_rect.bottom();
        let (x0, x1) = (title_rect.left(), title_rect.right() - 8.0);
        let (line_active, line_inactive) = if sea {
            crate::glass::surface::slider(&theme, true)
                .map_or((on, on.gamma_multiply(0.24)), |t| (t.active, t.inactive))
        } else {
            (on, on.gamma_multiply(0.24))
        };
        let stroke = |c| egui::Stroke::new(3.0, c);
        ui.painter().line_segment([egui::pos2(x0, y), egui::pos2(x1, y)], stroke(line_inactive));
        if f > 0.0 {
            // A path, not a line segment: those go to whole pixels, and the
            // end would tick along instead of gliding.
            ui.painter().add(egui::Shape::Path(egui::epaint::PathShape::line(
                vec![egui::pos2(x0, y), egui::pos2(x0 + (x1 - x0) * f, y)],
                stroke(line_active),
            )));
        }
        common::progress_frames(ui.ctx(), p, x1 - x0);
    }
    match p.status {
        Status::Playing => {
            // Wake on the next whole-second label boundary instead of polling 4x/sec;
            // the wave and flat progress line schedule finer frames themselves when active.
            let pos_ms = p.position_now().as_millis() as u64;
            let rem_ms = 1000 - (pos_ms % 1000);
            let rate = f64::from(p.rate.max(0.25));
            let wake_ms = ((rem_ms as f64 / rate).ceil() as u64).clamp(50, 1000);
            ui.ctx().request_repaint_after(Duration::from_millis(wake_ms));
        }
        Status::Buffering => {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        _ => {}
    }
    result
}

/// The repeat button's glyph: a "1" on it while one track repeats.
/// What the repeat button does now and on the next press.
pub fn repeat_tip(repeat: Repeat) -> &'static str {
    let p = nikgob_core::i18n::player();
    match repeat {
        Repeat::Off => p.repeat_off_tip,
        Repeat::All => p.repeat_all_tip,
        Repeat::One => p.repeat_one_tip,
    }
}

pub fn repeat_icon(repeat: Repeat) -> Icon {
    if repeat == Repeat::One { Icon::RepeatOne } else { Icon::Repeat }
}

fn time_label(ui: &mut Ui, d: Duration, color: egui::Color32) {
    let text = common::fmt_time(d);
    ui.add_sized(
        vec2(44.0, 20.0),
        egui::Label::new(TypeRole::LabelMedium.style().rich(text, color)).selectable(false),
    );
}
