//! Liquid Glass's mini-player: a slim glass capsule. A compact cover and
//! the title on the left, plain white transport that lights up under the
//! pointer, a hairline progress with its times, then the like, the volume
//! as an icon and a thin slider, and ⋮. The same commands and menus as
//! Material's pill.

use std::time::Duration;

use egui::{Align, Color32, Layout, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use nikgob_view::{Command, LikeTarget, Repeat, Status, ViewState};

use super::{
    PaneTab,
    chrome::{self, Act, Chrome, WheelZone, Where},
    common, liquid,
    player_bar::{BarOutput, repeat_icon, repeat_tip},
};
use crate::{Icon, Theme, TypeRole, components::paint::{self, Radii}, glass, tokens::Elevation};

/// The capsule's height.
pub const HEIGHT: f32 = 58.0;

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
    let ctx = ui.ctx().clone();
    let theme = Theme::get(&ctx);
    let s = theme.scheme;
    let p = &state.player;
    let mut result = BarOutput { open_now_playing: false, toggle_pane: None };
    let label = glass::label(&theme);
    let quiet = glass::label_variant(&theme);
    // Icons that are on: the accent that keeps 3:1 on the glass at its worst.
    let on_accent = glass::accent(&theme);
    let track = label.gamma_multiply(if theme.dark { 0.22 } else { 0.16 });
    chrome.set_volume_button(None);
    if !chrome.np_covering {
        chrome.volume_zone(rect, WheelZone::Bar);
    }
    let wide = !medium && rect.width() >= 760.0;
    let roomy = rect.width() >= 620.0;

    // The capsule absorbs both clicks (Now Playing) and drags so gestures on
    // empty chrome space never bleed into shelves or scroll areas beneath.
    let bg = ui.interact(rect, ui.id().with("liquid-bar-bg"), Sense::click_and_drag());
    let touch = glass::Touch::of(ui, ui.id().with("liquid-bar-glass"), &bg);
    glass::Glass::new(rect).squircle(22.0).touch(glass::Touch { press: 0.0, ..touch }).paint(ui.painter());

    glass::with_glass_scope(&ctx, || {
        let inner = rect.shrink2(vec2(8.0, 7.0));
        let mut row = ui.new_child(UiBuilder::new().max_rect(inner).layout(Layout::left_to_right(Align::Center)).id_salt("liquid-bar"));
        row.spacing_mut().item_spacing.x = 2.0;
        let ui = &mut row;

        // Cover and title: Now Playing; each artist opens their page.
        let current = p.current.as_ref();
        let info_w = if wide {
            230.0
        } else {
            (180.0 - (680.0 - rect.width()).max(0.0) * 0.5).max(80.0)
        };
        let (info_rect, info) = ui.allocate_exact_size(vec2(info_w, 44.0), Sense::click());
        // Concentric inner cover corner inside the 22 dp squircle pill (inset 8 -> 14 dp).
        let cover_r = glass::concentric(22.0, 8.0, 12.0);
        let cover_rect = Rect::from_min_size(info_rect.min + vec2(0.0, (info_rect.height() - 42.0) * 0.5), vec2(42.0, 42.0));
        paint::shadow(ui.painter(), cover_rect, Radii::all(cover_r), Elevation::Level1);
        common::cover_swap(ui, egui::Id::new("liquid-bar-cover"), current.and_then(|t| t.cover.as_ref()), cover_rect, cover_r);
        ui.painter().rect_stroke(
            cover_rect,
            cover_r,
            egui::Stroke::new(0.5, Color32::WHITE.gamma_multiply(0.25)),
            egui::StrokeKind::Inside,
        );
        let text_rect = Rect::from_min_max(info_rect.min + vec2(52.0, 1.0), info_rect.max - vec2(4.0, 1.0));
        let enter = common::enter_k(ui.ctx(), egui::Id::new("liquid-bar-text"), current.map(|t| t.id));
        let text_rect = text_rect.translate(vec2(0.0, 6.0 * (1.0 - enter)));
        let mut tui = ui.new_child(UiBuilder::new().max_rect(text_rect).layout(Layout::top_down(Align::Min)));
        tui.set_clip_rect(text_rect.intersect(ui.clip_rect()));
        tui.multiply_opacity(enter.clamp(0.0, 1.0));
        tui.spacing_mut().item_spacing.y = 0.0;
        match current {
            Some(t) => {
                let style = TypeRole::TitleSmall.style();
                let w = tui.available_width().max(1.0);
                let (_, r) = tui.allocate_space(vec2(w, style.line_height));
                crate::components::marquee::paint_moving(&tui, r.min, egui::Id::new("bar-title"), &t.title, style, label, w, p.status == Status::Playing);
                let format = TypeRole::BodySmall.style().text_format(quiet);
                if let Some(r) = super::artist_links::label(&mut tui, "bar-artists", &t.artist, &t.artists, format) {
                    chrome.nav = Some(r);
                }
            }
            None => {
                common::label(&mut tui, nikgob_core::i18n::player().nothing_playing, TypeRole::TitleSmall, label);
            }
        }
        if info.clicked() && current.is_some() {
            result.open_now_playing = true;
        }
        ui.add_space(6.0);

        // Transport: white glyphs, toggles in the accent while on.
        let tr = nikgob_core::i18n::player();
        let buttons = state.prefs.player_buttons;
        let btn = |ui: &mut Ui, salt: &str, icon: Icon, color, size: f32, filled: bool, tip: &str| {
            let (r, _) = ui.allocate_exact_size(vec2(36.0, 36.0), Sense::hover());
            // Drawn twice while Now Playing grows out of it: ids of this ui.
            let id = ui.make_persistent_id(salt);
            liquid::icon_button(ui, r, id, icon, color, size, filled, tip)
        };
        if buttons.shuffle && super::wave_plays(state) {
            if btn(ui, "bar-vibe", Icon::Refresh, label, 20.0, false, tr.wave_direction).clicked() {
                out.push(Command::OtherVibe);
            }
        } else if buttons.shuffle {
            let tip = if p.shuffle { tr.shuffle_on_tip } else { tr.shuffle_queue_tip };
            if btn(ui, "bar-shuffle", Icon::Shuffle, if p.shuffle { on_accent } else { quiet }, 20.0, false, tip).clicked() {
                out.push(Command::ToggleShuffle);
            }
        }
        if btn(ui, "bar-prev", Icon::SkipPrevious, label, 26.0, true, tr.prev_tooltip).clicked() {
            chrome.clear_pending_play();
            chrome::press_previous(ui.ctx(), state, out);
        }
        let mut playing = p.status == Status::Playing && !super::output::lost(state);
        let raw_buffering = p.status == Status::Buffering || super::output::reconnecting(state);
        let buffering = chrome.buffering_spinner(&ctx, state);
        // Remote Connect presses may show ahead of peer echo (never masking Buffering).
        if !raw_buffering
            && let Some(target) = chrome.pending_play_for(state)
        {
            playing = target;
        }
        let tip = if buffering { tr.buffering_tip } else { tr.play_pause_tip };
        let (play_rect, _) = ui.allocate_exact_size(vec2(40.0, 40.0), Sense::hover());
        let play_id = ui.make_persistent_id("bar-play");
        let play = if buffering {
            liquid::icon_button_blank(ui, play_rect, play_id, tip)
        } else {
            liquid::icon_button(ui, play_rect, play_id, if playing || raw_buffering { Icon::Pause } else { Icon::PlayArrow }, label, 32.0, true, tip)
        };
        if buffering {
            common::buffering_overlay(ui, play.rect, egui::Color32::TRANSPARENT, label);
        }
        if play.clicked() {
            chrome.toggle_play(&ctx, state, out);
        }
        if btn(ui, "bar-next", Icon::SkipNext, label, 26.0, true, tr.next_tooltip).clicked() {
            chrome.clear_pending_play();
            out.push(Command::Next);
        }
        if buttons.repeat {
            let on = p.repeat != Repeat::Off;
            if btn(ui, "bar-repeat", repeat_icon(p.repeat), if on { on_accent } else { quiet }, 20.0, false, repeat_tip(p.repeat)).clicked() {
                out.push(Command::CycleRepeat);
            }
        }
        ui.add_space(10.0);

        // What follows the progress: like, the output, the volume, the sleep
        // timer, ⋮.
        let mut show_like = roomy && buttons.like;
        let mut show_lyrics = wide && PaneTab::Lyrics.on(&state.prefs) && buttons.lyrics;
        let mut show_volume = wide;
        let vol_w = 84.0;
        let output_accent = glass::surface::palette(&theme).map_or((s.primary, s.on_primary), |p| (p.accent_fill, p.on_accent_fill));
        let output_look = super::output::Look { circle: 36.0, pill: 26.0, content: label, accent: output_accent, collapsed: true };
        // Keep the overflow menu reachable even as animated slots shrink.
        let room = inner.right() - ui.cursor().left();
        let output_on = super::output::available(state) && state.target.is_some() && room >= 78.0;
        let output_w = super::output::slot_width(ui, state, "bar-output", output_look, output_on);
        let sleep_w = super::sleep_ui::chip_width(ui, state, "bar-sleep", true);
        let karaoke_avail = state.karaoke.available && current.is_some();
        let output_slot = if output_w > 0.0 { output_w + 4.0 } else { 0.0 };
        let sleep_slot = if sleep_w > 0.0 { sleep_w + 2.0 } else { 0.0 };
        let show_output = room >= 38.0 + output_slot;
        let show_sleep = room >= 38.0 + output_slot + sleep_slot;
        let volume_slot = 38.0 + vol_w + 2.0 + 8.0;
        let trailing = 38.0 + output_slot + sleep_slot
            + if show_like { 38.0 } else { 0.0 }
            + if show_lyrics { 38.0 } else { 0.0 }
            + if show_volume { volume_slot } else { 0.0 };
        // Another device plays while nothing plays here: an inner glass pill
        // that brings its music here, smaller as room runs short, gone
        // before the progress line would.
        let handoff = super::output::handoff_visible(&ctx, state);
        let mut handoff_look = super::output::HandoffLook {
            height: 30.0,
            colors: (glass::inner_fill(&theme, 1.0), label),
            size: if wide { super::output::HandoffSize::Full } else { super::output::HandoffSize::Short },
        };
        let handoff_extra_now = super::output::handoff_bar_extra(ui, "bar-handoff", handoff.as_ref(), handoff_look.height);
        let handoff_room = |ui: &Ui, look| {
            let w = super::output::handoff_measure(ui, handoff.as_ref(), look);
            let growth = (w + 4.0 - handoff_extra_now).max(0.0).min(bar_headroom);
            ui.available_width() + growth - trailing - 12.0 - w - 4.0
        };
        let mut handoff_on = handoff.is_some();
        if handoff_on {
            let min_room = if current.is_some() { 110.0 } else { 0.0 };
            loop {
                let need = match handoff_look.size {
                    super::output::HandoffSize::Full | super::output::HandoffSize::Short => 180.0,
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
        let handoff_slot = if handoff_w > 0.0 { handoff_w + 4.0 } else { 0.0 };
        let mut avail = room - trailing - handoff_slot - 12.0;
        // Fold secondary controls into ⋮ before sacrificing the seek line.
        for (shown, width) in [(&mut show_lyrics, 38.0), (&mut show_like, 38.0), (&mut show_volume, volume_slot)] {
            if avail < 40.0 && *shown {
                *shown = false;
                avail += width;
            }
        }
        let show_handoff = avail >= -12.0;

        // Progress: its times either side of a hairline, with live elapsed
        // readout while scrubbing.
        let dur = p.duration.unwrap_or_default();
        let speed = p.speed;
        let progress_id = ui.make_persistent_id("bar-progress");
        if avail >= 180.0 {
            let (elapsed_rect, _) = ui.allocate_exact_size(vec2(40.0, 20.0), Sense::hover());
            let (line, _) = ui.allocate_exact_size(vec2(avail - 2.0 * 44.0, 24.0), Sense::hover());
            let o = liquid::thin_slider(ui, line, progress_id, p.fraction_now(), label, track);
            common::progress_frames(ui.ctx(), p, line.width());
            if let Some(v) = o.committed {
                out.push(Command::Seek(dur.mul_f32(v)));
            }
            let elapsed = o.held.map_or_else(|| p.position_now(), |v| dur.mul_f32(v));
            let paint_time = |ui: &Ui, slot: Rect, d: Duration| {
                let text = common::fmt_time(nikgob_view::heard_time(d, speed));
                let g = crate::typography::layout(ui.painter(), TypeRole::LabelSmall.style().job(text, quiet));
                ui.painter().galley(slot.center() - g.size() * 0.5, g, quiet);
            };
            paint_time(ui, elapsed_rect, elapsed);
            let (total_rect, _) = ui.allocate_exact_size(vec2(40.0, 20.0), Sense::hover());
            paint_time(ui, total_rect, dur);
        } else if avail > 0.0 {
            let (line, _) = ui.allocate_exact_size(vec2(avail, 24.0), Sense::hover());
            let o = liquid::thin_slider(ui, line, progress_id, p.fraction_now(), label, track);
            common::progress_frames(ui.ctx(), p, line.width());
            if let Some(v) = o.committed {
                out.push(Command::Seek(dur.mul_f32(v)));
            }
            if let Some(v) = o.held {
                let text = common::fmt_time(nikgob_view::heard_time(dur.mul_f32(v), speed));
                let (bg_col, fg_col, stroke) = glass::surface::tooltip(&theme).unwrap_or((
                    if theme.dark {
                        Color32::from_rgba_unmultiplied(38, 38, 42, 235)
                    } else {
                        Color32::from_rgba_unmultiplied(252, 252, 255, 242)
                    },
                    label,
                    egui::Stroke::new(0.75, label.gamma_multiply(0.14)),
                ));
                let layer = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, progress_id.with("indicator")));
                let g = crate::typography::layout(&layer, TypeRole::LabelSmall.emphasized().job(text, fg_col));
                let bsize = g.size() + vec2(16.0, 8.0);
                let tx = line.left() + line.width() * v.clamp(0.0, 1.0);
                let bx = tx.clamp(rect.left() + bsize.x * 0.5 + 8.0, rect.right() - bsize.x * 0.5 - 8.0);
                let bubble = Rect::from_center_size(pos2(bx, rect.top() - bsize.y * 0.5 - 8.0), bsize);
                let br = Radii::all(bubble.height() * 0.5);
                paint::shadow(&layer, bubble, br, Elevation::Level1);
                paint::container(&layer, bubble, br, bg_col, stroke);
                layer.galley(bubble.center() - g.size() * 0.5, g, fg_col);
            }
        }
        if avail > 0.0 {
            ui.add_space(8.0);
        }

        if show_like {
            let liked = current.is_some_and(|t| t.liked);
            let tip = format!("{} (Ctrl+L)", super::pages::like_label(liked));
            if btn(ui, "bar-like", Icon::Favorite, if liked { on_accent } else { quiet }, 20.0, liked, &tip).clicked()
                && let Some(t) = current
            {
                out.push(Command::Like(LikeTarget::Track(t.id), !liked));
            }
        }
        if show_lyrics
            && btn(ui, "bar-lyrics", Icon::Lyrics, if pane == Some(PaneTab::Lyrics) { on_accent } else { quiet }, 20.0, false, nikgob_core::i18n::lyrics().title).clicked()
        {
            result.toggle_pane = Some(PaneTab::Lyrics);
        }
        if show_handoff {
            super::output::handoff_pill(ui, "bar-handoff", handoff.as_ref(), handoff_look, handoff_on, out);
        }
        if show_output {
            super::output::button(ui, state, "bar-output", output_look, output_on, chrome);
        }
        if show_volume {
            let level = chrome.volume_now(&ctx, state);
            if btn(ui, "bar-volume", Icon::volume(level, p.muted), quiet, 20.0, false, tr.volume_tip).clicked() {
                out.push(Command::ToggleMute);
            }
            let (line, _) = ui.allocate_exact_size(vec2(vol_w, 24.0), Sense::hover());
            let max = state.prefs.volume_boost.max_volume().max(0.01);
            let shown = if p.muted { 0.0 } else { level / max };
            let volume_id = ui.make_persistent_id("bar-volume-line");
            let o = liquid::thin_slider(ui, line, volume_id, shown, label, track);
            if let Some(v) = o.held.or(o.committed) {
                chrome.push_volume(state, v * max, out);
            }
            ui.add_space(8.0);
        }
        if show_sleep {
            super::sleep_ui::chip(ui, state, "bar-sleep", glass::inner_fill(&theme, 1.0), label, true, out);
        }
        let more_rect = Rect::from_center_size(pos2(inner.right() - 18.0, inner.center().y), vec2(36.0, 36.0));
        let more_id = ui.make_persistent_id("bar-more");
        let more = liquid::icon_button(
            ui, more_rect, more_id, Icon::MoreVert, quiet, 20.0, false,
            nikgob_core::i18n::common().more,
        );
        let mut top = Vec::new();
        top.extend((!show_like).then_some(Act::Like));
        top.extend((!show_lyrics).then_some(Act::Lyrics));
        top.extend((!show_volume).then_some(Act::Volume));
        top.extend((super::output::available(state) && !(output_on && show_output)).then_some(Act::Output));
        top.push(Act::Visualizer);
        top.push(Act::SleepMenu);
        if karaoke_avail {
            top.push(Act::Karaoke);
        }
        if let Some(t) = current {
            chrome.track_menu(&more, "bar-more", || Chrome::player_rows(&ctx, t, state, &top, true, false), t, state, Where::Bar, out);
            chrome.track_context_menu(&info, "bar-track", || Chrome::player_rows(&ctx, t, state, &top, true, false), t, state, Where::Bar, out);
        } else {
            chrome.own_menu(&more, "bar-more", || Chrome::own_rows(state, &top), state, out);
        }
    });

    if bg.clicked() && p.current.is_some() {
        result.open_now_playing = true;
    }
    if matches!(p.status, Status::Playing | Status::Buffering) {
        ctx.request_repaint_after(Duration::from_millis(250));
    }
    result
}
