//! «Где играть» as a sheet: this phone, then the owner's devices (those in
//! reach first). A device with music of its own, playing or paused, is
//! taken over as a remote by a tap (its queue is kept); one that is free
//! gets what plays here; ⇄ beside one with music moves the queue over it. This phone, while another device
//! plays, brings the music back here after a transfer, or lets the remote
//! go after an attach. While this phone plays nothing, the button beside a
//! device that plays brings its music here instead, and a capsule over the
//! mini player offers the same until it is dismissed.

use egui::{Context, Id, Rect, Sense, Stroke, Ui, UiBuilder, pos2, vec2};
use nikgob_md3e::components::paint::{self, Radii};
use nikgob_md3e::components::{BottomSheet, IconButton, anim};
use nikgob_md3e::screens::{HandoffPeer, handoff_dismiss, phone};
use nikgob_md3e::{Elevation, Icon, Theme, TypeRole};
use nikgob_view::{Command, MeshKind, RemoteHow, Status, ViewState};

#[cfg(test)]
use nikgob_core::i18n::locale;
use nikgob_core::i18n::{Locale, mobile_in, screens};

use crate::text;

const ROW_H: f32 = 72.0;
const SUPPORT_ICON: f32 = 16.0;

/// One place the music can play.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    /// `None`: this phone.
    pub node: Option<String>,
    pub name: String,
    pub kind: MeshKind,
    /// What plays there: «Артист — Трек».
    pub line: Option<String>,
    /// Whether the track shown in `line` is paused.
    pub paused: bool,
    pub online: bool,
    pub playing: bool,
    pub selected: bool,
    /// It has music of its own, playing or paused (a tap takes it over as
    /// a remote; only ⇄ writes its queue over).
    pub session: bool,
    /// ⇄ in its row.
    pub swap: bool,
    /// Its music can come here (this phone plays nothing): the row's button
    /// brings it, in place of ⇄.
    pub pull: bool,
}

fn track_line(artist: &str, title: &str) -> String {
    if artist.trim().is_empty() { title.to_owned() } else { format!("{artist} — {title}") }
}

/// This phone, then the paired devices, those in reach first, named in `loc`.
pub fn places_in(state: &ViewState, loc: Locale) -> Vec<Place> {
    let target = state.target.as_ref();
    let attached = target.is_some_and(|t| t.how == RemoteHow::Attached);
    let parked = state.parked.as_ref().filter(|_| target.is_some()).and_then(|p| p.current.as_ref());
    let mut out = vec![Place {
        node: None,
        name: mobile_in(loc).this_phone.to_owned(),
        kind: MeshKind::Phone,
        line: parked.map(|t| track_line(&t.artist, &t.title)),
        paused: parked.is_some(),
        online: true,
        playing: target.is_none() && state.player.status == Status::Playing,
        selected: target.is_none(),
        session: false,
        swap: attached,
        pull: false,
    }];
    let idle_here = target.is_none() && !matches!(state.player.status, Status::Playing | Status::Buffering);
    let mut nodes: Vec<_> = state.mesh.nodes.iter().collect();
    nodes.sort_by_key(|n| !n.online);
    for n in nodes {
        let is_target = target.is_some_and(|t| t.node_id == n.id);
        let playing_now = n.playing.as_ref().filter(|_| n.online);
        let plays = playing_now.is_some_and(|p| !p.paused);
        let session = playing_now.is_some();
        let pull = plays && idle_here;
        out.push(Place {
            node: Some(n.id.clone()),
            name: n.name.clone(),
            kind: n.kind,
            line: playing_now.map(|p| track_line(&p.artists.join(", "), &p.title)),
            paused: playing_now.is_some_and(|p| p.paused),
            online: n.online || is_target,
            playing: plays,
            selected: is_target,
            session,
            swap: session && (!is_target || attached) && !pull,
            pull,
        });
    }
    out
}

/// This phone, then the paired devices, those in reach first, in the active
/// process locale.
#[cfg(test)]
pub fn places(state: &ViewState) -> Vec<Place> {
    places_in(state, locale())
}

/// What a tap on a place does (`None`: nothing).
pub fn choice(p: &Place, state: &ViewState) -> Option<Command> {
    match &p.node {
        None => state.target.as_ref().map(|t| match t.how {
            RemoteHow::Attached => Command::OutputDetach,
            RemoteHow::Transferred => Command::OutputTransfer { node_id: None },
        }),
        Some(_) if !p.online || p.selected => None,
        Some(id) if p.session => Some(Command::OutputAttach { node_id: id.clone() }),
        Some(id) => Some(Command::OutputTransfer { node_id: Some(id.clone()) }),
    }
}

/// What the button at the end of a place's row does: that device's music
/// here, or ⇄ (this queue over it, or its music back here).
pub fn trailing_choice(p: &Place) -> Option<Command> {
    match &p.node {
        Some(id) if p.pull && p.online => Some(Command::OutputPull { node_id: id.clone() }),
        _ if p.swap => Some(Command::OutputTransfer { node_id: p.node.clone() }),
        _ => None,
    }
}

#[derive(Default)]
pub struct OutputSheet {
    open: bool,
}

impl OutputSheet {
    pub fn open(&mut self) {
        self.open = true;
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    /// Draws the sheet; «Карта сети» asked: true.
    pub fn show(&mut self, ctx: &Context, state: &ViewState, out: &mut Vec<Command>) -> bool {
        let loc = state.prefs.resolved_locale();
        let places = places_in(state, loc);
        let screen = ctx.content_rect();
        let extra = if state.mesh.nodes.is_empty() { 16.0 } else { 64.0 };
        let h = (36.0 + places.len() as f32 * ROW_H + extra + 16.0).min(screen.height() * 0.8);
        let mut picked: Option<Command> = None;
        let mut map = false;
        BottomSheet::new("phone-output")
            .height(h)
            .max_width(screen.width())
            .show(ctx, &mut self.open, |ui| {
                for (i, p) in places.iter().enumerate() {
                    let (tap, end) = row(ui, i, p);
                    if tap {
                        picked = choice(p, state);
                    }
                    if end && let Some(c) = trailing_choice(p) {
                        if let (true, Some(node)) = (p.pull, &p.node) {
                            handoff_dismiss(ctx, node);
                        }
                        picked = Some(c);
                    }
                }
                if !state.mesh.nodes.is_empty() {
                    ui.add_space(8.0);
                    if ui
                        .add(
                            nikgob_md3e::components::Button::new(mobile_in(loc).network_map)
                                .icon(Icon::SpeakerGroup)
                                .style(nikgob_md3e::components::Style::Text)
                                .id_salt("phone-output-map"),
                        )
                        .clicked()
                    {
                        map = true;
                    }
                }
            });
        if let Some(c) = picked {
            out.push(c);
            self.open = false;
        }
        if map {
            self.open = false;
        }
        map
    }
}

/// A place's row: its avatar, its name over what plays there, the check
/// of the chosen one, ⇄, or the button that brings its music here.
/// (tapped, the end button tapped)
fn row(ui: &mut Ui, i: usize, p: &Place) -> (bool, bool) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), Sense::hover());
    let id = Id::new(("phone-output-row", i));
    let resp = ui.interact(r, id, Sense::click());
    let fill = if p.selected { s.secondary_container } else { egui::Color32::TRANSPARENT };
    paint::container(ui.painter(), r.shrink2(vec2(0.0, 4.0)), Radii::all(16.0), fill, Stroke::NONE);
    let layer = anim::fraction(ui.ctx(), id.with("l"), if resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
    paint::state_layer(ui.painter(), r.shrink2(vec2(0.0, 4.0)), Radii::all(16.0), s.on_surface, layer);
    let center = pos2(r.left() + 12.0 + 20.0, r.center().y);
    phone::device_avatar(ui, center, 40.0, &format!("out-{i}"), p.kind, p.online, p.playing);
    let x = center.x + 20.0 + 16.0;
    let right = r.right() - 56.0;
    let alpha = if p.online { 1.0 } else { 0.38 };
    let ts = TypeRole::BodyLarge.style();
    let ss = TypeRole::BodyMedium.style();
    let has_line = p.line.is_some();
    let y = r.center().y - (ts.line_height + if has_line { ss.line_height } else { 0.0 }) * 0.5;
    let on = if p.selected { s.on_secondary_container } else { s.on_surface };
    text::paint_line(ui, pos2(x, y), p.name.clone(), ts, on.gamma_multiply(alpha), right - x);
    if let Some(l) = &p.line {
        let sy = y + ts.line_height;
        let sub = (if p.selected { s.on_secondary_container } else { s.on_surface_variant }).gamma_multiply(alpha);
        let icon = if p.paused { Icon::Pause } else { Icon::PlayArrow };
        let at = Rect::from_min_size(pos2(x, sy + (ss.line_height - SUPPORT_ICON) * 0.5), vec2(SUPPORT_ICON, SUPPORT_ICON));
        icon.widget(true, sub, SUPPORT_ICON).paint_at(ui, at);
        let tx = x + SUPPORT_ICON + 4.0;
        text::paint_line(ui, pos2(tx, sy), l.clone(), ss, sub, (right - tx).max(1.0));
    }
    let end = Rect::from_min_size(pos2(r.right() - 52.0, r.center().y - 24.0), vec2(48.0, 48.0));
    let mut swap = false;
    if p.pull {
        let b = IconButton::new(Icon::Login).style(nikgob_md3e::components::Style::Tonal).tooltip(screens().move_here).id_salt(("phone-output-pull", i));
        swap = crate::parts::put(ui, end, b).clicked();
    } else if p.swap {
        let tip = if p.node.is_some() { screens().move_queue_here } else { screens().move_here };
        swap = crate::parts::put(ui, end, IconButton::new(Icon::SwapHoriz).tooltip(tip).id_salt(("phone-output-swap", i))).clicked();
    } else if p.selected {
        Icon::Check.widget(true, s.primary, 24.0).paint_at(ui, Rect::from_center_size(end.center(), vec2(24.0, 24.0)));
    }
    (resp.clicked() && !swap, swap)
}

/// The capsule's height, and the room between it and what it stands on.
pub const HANDOFF_H: f32 = 56.0;
pub const HANDOFF_GAP: f32 = 8.0;

/// The capsule that picks up what another device plays, this frame: in (1)
/// or gone (0) on its spring, and the device it names (the last one while
/// it leaves).
pub struct Handoff {
    show: f32,
    peer: Option<HandoffPeer>,
    live: bool,
}

impl Handoff {
    /// `peer`: the device offered ([`nikgob_md3e::screens::handoff_visible`]);
    /// `wanted`: nothing covers the place it stands in.
    pub fn frame(ctx: &Context, peer: Option<HandoffPeer>, wanted: bool) -> Self {
        let id = Id::new("phone-handoff");
        let live = wanted && peer.is_some();
        let peer = ctx.data_mut(|d| {
            let last = d.get_temp_mut_or_default::<Option<HandoffPeer>>(id.with("last"));
            if let Some(p) = peer.filter(|_| live) {
                *last = Some(p);
            }
            last.clone()
        });
        let show = anim::f32(ctx, id.with("show"), if live { 1.0 } else { 0.0 }, Theme::get(ctx).motion.default_spatial).max(0.0);
        Self { show, peer, live }
    }

    /// The room it takes over the mini player (or the navigation bar) now:
    /// what the pages and the snackbars keep clear.
    pub fn room(&self) -> f32 {
        if self.show <= 0.001 { 0.0 } else { (HANDOFF_H + HANDOFF_GAP) * self.show.min(1.0) }
    }

    /// Where it stands between `left` and `right`, its bottom `HANDOFF_GAP`
    /// over `floor` (it rises into place as it comes); `None` while gone.
    pub fn rect(&self, left: f32, right: f32, floor: f32) -> Option<Rect> {
        if self.show <= 0.001 || self.peer.is_none() || right - left < 120.0 {
            return None;
        }
        let bottom = floor - HANDOFF_GAP + (1.0 - self.show) * 16.0;
        Some(Rect::from_min_max(pos2(left, bottom - HANDOFF_H), pos2(right, bottom)))
    }

    /// Draws it ([`Self::rect`]): a tap brings that device's music here, ×
    /// dismisses it until that device stops playing.
    pub fn show(&self, ui: &mut Ui, left: f32, right: f32, floor: f32, out: &mut Vec<Command>) {
        let (Some(rect), Some(peer)) = (self.rect(left, right, floor), &self.peer) else { return };
        let ctx = ui.ctx().clone();
        let theme = Theme::get(&ctx);
        let s = theme.scheme;
        let id = Id::new("phone-handoff");
        let alpha = self.show.clamp(0.0, 1.0);
        let radii = Radii::all(HANDOFF_H / 2.0);
        let mut cui = ui.new_child(UiBuilder::new().max_rect(rect.expand(12.0)).id_salt("phone-handoff"));
        cui.set_opacity(alpha);
        let resp = cui.interact(rect, id.with("tap"), if self.live { Sense::click() } else { Sense::hover() });
        paint::shadow(cui.painter(), rect, radii, Elevation::Level2);
        paint::container(cui.painter(), rect, radii, s.secondary_container, Stroke::NONE);
        let fg = s.on_secondary_container;
        let sub = fg.gamma_multiply(0.72);
        let layer = anim::fraction(&ctx, id.with("layer"), if self.live && resp.is_pointer_button_down_on() { 0.10 } else { 0.0 }, theme.motion.fast_effects);
        paint::state_layer(cui.painter(), rect, radii, fg, layer);
        let icon_at = Rect::from_center_size(pos2(rect.left() + 28.0, rect.center().y), vec2(24.0, 24.0));
        phone::device_icon(peer.kind).widget(true, fg, 24.0).paint_at(&cui, icon_at);
        let x = icon_at.right() + 12.0;
        let close = Rect::from_center_size(pos2(rect.right() - 28.0, rect.center().y), vec2(48.0, 48.0));
        let max_w = (close.left() - 4.0 - x).max(1.0);
        let ts = TypeRole::TitleSmall.style();
        let ss = TypeRole::BodySmall.style();
        let has_line = !peer.track_line.is_empty();
        let y = rect.center().y - (ts.line_height + if has_line { ss.line_height } else { 0.0 }) * 0.5;
        text::paint_line(&cui, pos2(x, y), nikgob_core::i18n::screens::fmt_continue_from(&peer.name), ts, fg, max_w);
        if has_line {
            text::paint_line(&cui, pos2(x, y + ts.line_height), peer.track_line.clone(), ss, sub, max_w);
        }
        if !self.live || alpha < 0.5 {
            return;
        }
        let dismissed = crate::parts::put(&mut cui, close, IconButton::new(Icon::Close).tooltip(screens().dismiss).id_salt("phone-handoff-close")).clicked();
        if dismissed {
            handoff_dismiss(&ctx, &peer.node_id);
        } else if resp.clicked() {
            handoff_dismiss(&ctx, &peer.node_id);
            out.push(Command::OutputPull { node_id: peer.node_id.clone() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_view::{MeshNodeView, MeshPlaying, RemoteLink, RemoteTarget};

    fn node(id: &str, online: bool, playing: bool) -> MeshNodeView {
        MeshNodeView {
            id: id.into(),
            name: id.into(),
            online,
            playing: playing.then(|| MeshPlaying { title: "Song".into(), artists: vec!["A".into()], ..MeshPlaying::default() }),
            ..MeshNodeView::default()
        }
    }

    #[test]
    fn a_tap_takes_over_what_plays_and_moves_the_music_to_what_is_free() {
        let mut state = ViewState::default();
        state.mesh.nodes = vec![node("pi", true, true), node("tv", true, false), node("off", false, false)];
        let p = places(&state);
        assert_eq!(p[0].node, None);
        assert_eq!(choice(&p[0], &state), None, "this phone plays already");
        assert_eq!(choice(&p[1], &state), Some(Command::OutputAttach { node_id: "pi".into() }));
        assert_eq!(choice(&p[2], &state), Some(Command::OutputTransfer { node_id: Some("tv".into()) }));
        assert_eq!(choice(&p[3], &state), None, "out of reach");
        assert!(p[1].pull && !p[1].swap && !p[2].swap && !p[2].pull);
    }

    /// A paused device keeps its queue: a tap drives it as it is, and only
    /// ⇄ at the end of its row writes this phone's queue over it.
    #[test]
    fn a_paused_device_is_driven_not_written_over() {
        let mut state = ViewState::default();
        let mut paused = node("tv", true, true);
        paused.playing.as_mut().unwrap().paused = true;
        state.mesh.nodes = vec![paused];
        let p = places(&state);
        assert_eq!(choice(&p[1], &state), Some(Command::OutputAttach { node_id: "tv".into() }));
        assert!(p[1].session && p[1].swap && !p[1].pull);
        assert_eq!(trailing_choice(&p[1]), Some(Command::OutputTransfer { node_id: Some("tv".into()) }));
    }

    /// The button at the end of a playing device's row: its music here
    /// while this phone plays nothing; ⇄ (this queue over it) while it plays;
    /// none while driving it after a transfer.
    #[test]
    fn the_end_button_pulls_while_this_phone_is_idle() {
        let mut state = ViewState::default();
        state.mesh.nodes = vec![node("pc", true, true), node("tv", true, false)];
        let p = places(&state);
        assert_eq!(trailing_choice(&p[1]), Some(Command::OutputPull { node_id: "pc".into() }));
        assert_eq!(trailing_choice(&p[2]), None, "nothing plays there");
        state.player.status = Status::Paused;
        assert_eq!(trailing_choice(&places(&state)[1]), Some(Command::OutputPull { node_id: "pc".into() }), "paused here is free");

        state.player.status = Status::Playing;
        let p = places(&state);
        assert!(!p[1].pull);
        assert_eq!(trailing_choice(&p[1]), Some(Command::OutputTransfer { node_id: Some("pc".into()) }));

        state.player.status = Status::Stopped;
        state.target = Some(RemoteTarget {
            node_id: "pc".into(),
            name: "PC".into(),
            kind: MeshKind::Pc,
            link: RemoteLink::default(),
            volume: 1.0,
            muted: false,
            how: RemoteHow::Transferred,
        });
        let p = places(&state);
        assert!(p.iter().all(|p| !p.pull), "driving a device: no pull");
        assert_eq!(trailing_choice(&p[1]), None, "the queue went there already");
    }

    #[test]
    fn back_to_this_phone_as_the_remote_was_reached() {
        let mut state = ViewState::default();
        state.mesh.nodes = vec![node("pi", true, true)];
        state.target = Some(RemoteTarget {
            node_id: "pi".into(),
            name: "Pi".into(),
            kind: MeshKind::Pi,
            link: RemoteLink::default(),
            volume: 1.0,
            muted: false,
            how: RemoteHow::Attached,
        });
        let p = places(&state);
        assert_eq!(choice(&p[0], &state), Some(Command::OutputDetach));
        assert!(p[1].selected);
    }

    #[test]
    fn places_distinguish_paused_and_playing_tracks() {
        let mut state = ViewState::default();
        let mut paused_pi = node("pi", true, true);
        paused_pi.playing.as_mut().unwrap().paused = true;
        let playing_tv = node("tv", true, true);
        state.mesh.nodes = vec![paused_pi, playing_tv];
        state.target = Some(RemoteTarget {
            node_id: "tv".into(),
            name: "TV".into(),
            kind: MeshKind::Tv,
            link: RemoteLink::default(),
            volume: 1.0,
            muted: false,
            how: RemoteHow::Attached,
        });
        state.parked = Some(nikgob_view::ParkedView {
            current: Some(nikgob_view::ZoneTrack {
                id: nikgob_view::TrackId::new(),
                title: "Parked".into(),
                artist: "Phone".into(),
                album: None,
                duration_ms: None,
                liked: false,
            }.row()),
            position: std::time::Duration::from_secs(5),
        });
        let p = places(&state);
        assert_eq!(p[0].line.as_deref(), Some("Phone — Parked"));
        assert!(p[0].paused);
        assert!(!p[0].playing);
        assert_eq!(p[1].line.as_deref(), Some("A — Song"));
        assert!(p[1].paused);
        assert!(!p[1].playing);
        assert_eq!(p[2].line.as_deref(), Some("A — Song"));
        assert!(!p[2].paused);
        assert!(p[2].playing);
    }
}
