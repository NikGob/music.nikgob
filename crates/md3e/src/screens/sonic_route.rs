//! «Звуковой маршрут» (Sonic Route): pick a destination library track B from a
//! starting track A and build a smooth audio bridge between them.

use std::collections::HashSet;

use egui::{Align, Context, Id, Layout, Rect, ScrollArea, Sense, Stroke, UiBuilder, pos2, vec2};
use nikgob_view::{Command, TrackId, TrackRow, TrackSort, ViewState};

use crate::{
    Icon, Theme, TypeRole,
    components::{Button, IconButton, ModalWindow, Radii, Size, Slider, Style, TextField, paint},
    tokens::shape,
};

const DIALOG_ID: &str = "md3e-sonic-route-dialog";
const MIN_TRACKS: u8 = 4;
const MAX_TRACKS: u8 = 20;
const DEFAULT_TRACKS: u8 = 10;
const MAX_SHOWN: usize = 40;

#[derive(Clone)]
struct RouteDialogState {
    open: bool,
    start: Option<TrackRow>,
    end: Option<TrackRow>,
    query: String,
    length: u8,
    focus_search: bool,
    cached_query: String,
    cached_rev: u64,
    cached_start: Option<TrackId>,
    cached_hits: Vec<TrackRow>,
}

impl Default for RouteDialogState {
    fn default() -> Self {
        Self {
            open: false,
            start: None,
            end: None,
            query: String::new(),
            length: DEFAULT_TRACKS,
            focus_search: false,
            cached_query: String::new(),
            cached_rev: u64::MAX,
            cached_start: None,
            cached_hits: Vec::new(),
        }
    }
}

/// Opens the Sonic Route dialog starting from `start`.
pub fn open(ctx: &Context, start: TrackRow, state: &ViewState, out: &mut Vec<Command>) {
    let id = Id::new(DIALOG_ID);
    let mut st = ctx.data(|d| d.get_temp::<RouteDialogState>(id)).unwrap_or_default();
    if !st.open {
        ModalWindow::rewind(ctx, id);
    }
    st.open = true;
    st.start = Some(start);
    st.end = None;
    st.query.clear();
    st.focus_search = true;
    st.cached_query.clear();
    st.cached_rev = u64::MAX;
    st.cached_start = None;
    st.cached_hits.clear();
    if state.library.tracks.is_empty() {
        out.push(Command::LoadTracks { offset: 0, limit: 500, sort: TrackSort::Title });
    }
    ctx.data_mut(|d| d.insert_temp(id, st));
}

/// Draws the Sonic Route dialog while open or animating out.
pub fn dialog(ctx: &Context, state: &ViewState, out: &mut Vec<Command>) {
    let id = Id::new(DIALOG_ID);
    let mut st = ctx.data(|d| d.get_temp::<RouteDialogState>(id)).unwrap_or_default();
    let was_open = st.open;
    let Some(start) = st.start.clone() else {
        return;
    };

    let loc = nikgob_core::i18n::locale();
    let scr = nikgob_core::i18n::screens_in(loc);
    let common = nikgob_core::i18n::common_in(loc);

    let mut close = false;
    let mut launch = false;

    let dismissed = ModalWindow::new(id, vec2(520.0, 560.0)).height(560.0).show(ctx, st.open, |ui, _inner| {
        let theme = Theme::get(ui.ctx());
        let s = theme.scheme;

        // Header.
        ui.horizontal(|ui| {
            ui.add(Icon::AutoAwesome.widget(true, s.primary, 24.0));
            ui.add_space(6.0);
            ui.label(TypeRole::HeadlineSmall.style().rich(scr.sonic_route_title, s.on_surface));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if ui.add(IconButton::new(Icon::Close).size(Size::Xs).id_salt("route-dlg-close")).clicked() {
                    close = true;
                }
            });
        });

        ui.add_space(12.0);

        // Start track (A) card.
        ui.label(TypeRole::LabelMedium.emphasized().rich(scr.sonic_route_from, s.on_surface_variant));
        ui.add_space(4.0);
        track_badge(ui, &start, true);

        ui.add_space(12.0);

        // Destination track (B) picker.
        ui.label(TypeRole::LabelMedium.emphasized().rich(scr.sonic_route_to, s.on_surface_variant));
        ui.add_space(4.0);
        let has_query = !st.query.is_empty();
        let mut field = TextField::new(&mut st.query, scr.sonic_route_to)
            .filled()
            .leading_icon(Icon::Search)
            .placeholder(scr.sonic_route_search_hint)
            .id_salt("route-dlg-search");
        if has_query {
            field = field.trailing_icon(Icon::Close);
        }
        if st.focus_search {
            field = field.request_focus(true);
            st.focus_search = false;
        }
        let field_out = field.show(ui);
        if field_out.trailing_clicked {
            st.query.clear();
        }

        // Filter locally from ViewState tracks without clobbering global
        // `Command::FilterTracks` / `state.library.track_hits`.
        let trimmed = st.query.trim().to_owned();
        if trimmed != st.cached_query || state.revision != st.cached_rev || st.cached_start != Some(start.id) {
            let pool = collect_pool(state);
            st.cached_hits = filter_tracks(&pool, start.id, &trimmed);
            st.cached_query = trimmed.clone();
            st.cached_rev = state.revision;
            st.cached_start = Some(start.id);
        }

        ui.add_space(8.0);

        let list_h = 166.0;
        let list_w = ui.available_width();
        let (list_bg, _) = ui.allocate_exact_size(vec2(list_w, list_h), Sense::hover());
        paint::container(ui.painter(), list_bg, Radii::all(shape::MEDIUM), s.surface_container, Stroke::NONE);
        let mut list_ui = ui.new_child(UiBuilder::new().max_rect(list_bg.shrink(6.0)).layout(Layout::top_down(Align::Min)));
        ScrollArea::vertical()
            .id_salt("route-dlg-candidates")
            .max_height(list_h - 12.0)
            .auto_shrink([false, false])
            .show(&mut list_ui, |ui| {
                let mut shown = 0usize;
                for row in st.cached_hits.iter().take(MAX_SHOWN) {
                    shown += 1;
                    let selected = st.end.as_ref().is_some_and(|e| e.id == row.id);
                    if candidate_row(ui, row, selected) {
                        st.end = Some(row.clone());
                    }
                    ui.add_space(2.0);
                }
                if shown == 0 {
                    ui.add_space(24.0);
                    let empty_msg = if trimmed.is_empty() { scr.sonic_route_search_hint } else { scr.nothing_found };
                    ui.vertical_centered(|ui| {
                        ui.label(TypeRole::BodyMedium.style().rich(empty_msg, s.on_surface_variant));
                    });
                }
            });

        ui.add_space(12.0);

        // Route length slider (4..=20 tracks).
        let span = f32::from(MAX_TRACKS - MIN_TRACKS);
        let frac = (f32::from(st.length.saturating_sub(MIN_TRACKS)) / span).clamp(0.0, 1.0);
        let snap = move |f: f32| -> u8 {
            (f32::from(MIN_TRACKS) + f.clamp(0.0, 1.0) * span).round().clamp(f32::from(MIN_TRACKS), f32::from(MAX_TRACKS)) as u8
        };
        ui.horizontal(|ui| {
            ui.label(TypeRole::LabelLarge.style().rich(scr.sonic_route_tracks, s.on_surface_variant));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.label(TypeRole::TitleMedium.emphasized().rich(st.length.to_string(), s.primary));
            });
        });
        let slider_out = Slider::new("route-dlg-len", frac)
            .value_label(move |f| snap(f).to_string())
            .show(ui);
        if let Some(f) = slider_out.dragging.or(slider_out.committed) {
            st.length = snap(f);
        }

        // Footer.
        ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
            ui.horizontal(|ui| {
                if let Some(end) = &st.end {
                    let preview = format!("→ {}", end.title);
                    ui.label(TypeRole::BodySmall.style().rich(preview, s.primary));
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(
                            Button::new(scr.sonic_route_start)
                                .style(Style::Filled)
                                .size(Size::S)
                                .icon(Icon::AutoAwesome)
                                .enabled(st.end.is_some())
                                .id_salt("route-dlg-go"),
                        )
                        .clicked()
                    {
                        launch = true;
                    }
                    if ui
                        .add(Button::new(common.cancel).style(Style::Text).size(Size::S).id_salt("route-dlg-cancel"))
                        .clicked()
                    {
                        close = true;
                    }
                });
            });
        });
    });

    if launch && let Some(end) = st.end.as_ref() {
        out.push(Command::StartSonicRoute { start: start.id, end: end.id, length: st.length });
        st.open = false;
    } else if close || dismissed {
        st.open = false;
    }
    if st.open || was_open {
        ctx.data_mut(|d| d.insert_temp(id, st));
    }
}

/// Collects deduplicated candidate tracks already available in [`ViewState`].
fn collect_pool(state: &ViewState) -> Vec<TrackRow> {
    let mut seen: HashSet<TrackId> = HashSet::new();
    let mut out: Vec<TrackRow> = Vec::new();
    let mut push = |t: &TrackRow| {
        if seen.insert(t.id) {
            out.push(t.clone());
        }
    };
    for t in &state.library.tracks {
        push(t);
    }
    for day in &state.library.downloaded {
        for t in &day.tracks {
            push(t);
        }
    }
    if let Some(rel) = &state.release {
        for t in &rel.tracks {
            push(t);
        }
    }
    if let Some(ar) = &state.artist {
        for t in &ar.top_tracks {
            push(t);
        }
    }
    for t in &state.home.listen_again {
        push(t);
    }
    for t in &state.home.mix {
        push(t);
    }
    for lane in &state.home.lanes {
        for t in &lane.tracks {
            push(t);
        }
    }
    if let Some(cur) = &state.player.current {
        push(cur);
    }
    for e in &state.queue.next {
        push(&e.track);
    }
    for e in &state.queue.prev {
        push(&e.track);
    }
    for t in &state.search.tracks {
        push(t);
    }
    out
}

fn fold(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}

fn one_edit(a: &[char], b: &[char]) -> bool {
    let (n, m) = (a.len(), b.len());
    if n.abs_diff(m) > 1 {
        return false;
    }
    let mut i = 0;
    let mut j = 0;
    let mut diffs = 0;
    while i < n && j < m {
        if a[i] == b[j] {
            i += 1;
            j += 1;
        } else {
            diffs += 1;
            if diffs > 1 {
                return false;
            }
            if n == m && i + 1 < n && a[i] == b[j + 1] && a[i + 1] == b[j] {
                // Adjacent transposition counts as 1 edit.
                i += 2;
                j += 2;
            } else if n > m {
                i += 1;
            } else if m > n {
                j += 1;
            } else {
                i += 1;
                j += 1;
            }
        }
    }
    diffs + (n - i) + (m - j) <= 1
}

fn term_score(term: &str, text: &str) -> u32 {
    if text.is_empty() {
        return 0;
    }
    let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    if words.iter().any(|w| *w == term) {
        return 100;
    }
    if words.iter().any(|w| w.starts_with(term)) {
        return 80;
    }
    if text.contains(term) {
        return 60;
    }
    let tc: Vec<char> = term.chars().collect();
    if tc.len() >= 4
        && words.iter().any(|w| {
            let wc: Vec<char> = w.chars().collect();
            (tc.len() >= 5 || tc.first() == wc.first()) && one_edit(&tc, &wc)
        })
    {
        return 45;
    }
    0
}

fn filter_tracks(pool: &[TrackRow], start_id: TrackId, query: &str) -> Vec<TrackRow> {
    let folded = fold(query);
    let terms: Vec<&str> = folded
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    if terms.is_empty() {
        return pool.iter().filter(|t| t.id != start_id).take(MAX_SHOWN).cloned().collect();
    }
    let mut scored: Vec<(u32, usize, TrackRow)> = Vec::new();
    for (idx, t) in pool.iter().enumerate() {
        if t.id == start_id {
            continue;
        }
        let title = fold(&t.title);
        let artist = fold(&t.artist);
        let album = t.album.as_deref().map(fold).unwrap_or_default();
        let mut total = 0u32;
        let mut all_ok = true;
        for term in &terms {
            let ts = term_score(term, &title) * 3;
            let as_ = term_score(term, &artist) * 2;
            let als = term_score(term, &album);
            let best = ts.max(as_).max(als);
            if best == 0 {
                all_ok = false;
                break;
            }
            total += best;
        }
        if all_ok {
            scored.push((total, idx, t.clone()));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(MAX_SHOWN).map(|(_, _, t)| t).collect()
}

fn track_badge(ui: &mut egui::Ui, track: &TrackRow, accent: bool) {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let h = 52.0;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::hover());
    let bg = if accent { s.secondary_container } else { s.surface_container_highest };
    let fg = if accent { s.on_secondary_container } else { s.on_surface };
    let sub = if accent { s.on_secondary_container.gamma_multiply(0.76) } else { s.on_surface_variant };
    paint::container(ui.painter(), rect, Radii::all(shape::MEDIUM), bg, Stroke::NONE);
    let cover = Rect::from_min_size(pos2(rect.left() + 8.0, rect.center().y - 18.0), vec2(36.0, 36.0));
    let cover_uri = track.cover.as_ref().map(|c| c.uri());
    crate::components::paint_image(ui, cover, cover_uri.as_deref(), egui::CornerRadius::same(8), Icon::MusicNote);
    let tx = cover.right() + 10.0;
    let tw = (rect.right() - tx - 12.0).max(40.0);
    let mut tjob = TypeRole::TitleSmall.emphasized().job(track.title.clone(), fg);
    tjob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
    let tg = ui.painter().layout_job(tjob);
    ui.painter().galley(pos2(tx, rect.top() + 8.0), tg, fg);
    let mut ajob = TypeRole::BodySmall.style().job(track.artist.clone(), sub);
    ajob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
    let ag = ui.painter().layout_job(ajob);
    ui.painter().galley(pos2(tx, rect.top() + 28.0), ag, sub);
}

fn candidate_row(ui: &mut egui::Ui, track: &TrackRow, selected: bool) -> bool {
    let theme = Theme::get(ui.ctx());
    let s = theme.scheme;
    let h = 44.0;
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click());
    let bg = if selected {
        s.secondary_container
    } else if resp.hovered() {
        s.surface_container_high
    } else {
        egui::Color32::TRANSPARENT
    };
    let fg = if selected { s.on_secondary_container } else { s.on_surface };
    let sub = if selected { s.on_secondary_container.gamma_multiply(0.76) } else { s.on_surface_variant };
    if bg != egui::Color32::TRANSPARENT {
        paint::container(ui.painter(), rect, Radii::all(shape::SMALL), bg, Stroke::NONE);
    }
    let cover = Rect::from_min_size(pos2(rect.left() + 6.0, rect.center().y - 16.0), vec2(32.0, 32.0));
    let cover_uri = track.cover.as_ref().map(|c| c.uri());
    crate::components::paint_image(ui, cover, cover_uri.as_deref(), egui::CornerRadius::same(6), Icon::MusicNote);
    let tx = cover.right() + 10.0;
    let right_pad = if selected { 34.0 } else { 10.0 };
    let tw = (rect.right() - tx - right_pad).max(40.0);
    let mut tjob = TypeRole::BodyMedium.emphasized().job(track.title.clone(), fg);
    tjob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
    let tg = ui.painter().layout_job(tjob);
    ui.painter().galley(pos2(tx, rect.top() + 5.0), tg, fg);
    let mut ajob = TypeRole::BodySmall.style().job(track.artist.clone(), sub);
    ajob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
    let ag = ui.painter().layout_job(ajob);
    ui.painter().galley(pos2(tx, rect.top() + 23.0), ag, sub);
    if selected {
        Icon::Check
            .widget(true, s.primary, 18.0)
            .paint_at(ui, Rect::from_center_size(pos2(rect.right() - 18.0, rect.center().y), vec2(18.0, 18.0)));
    }
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(title: &str, artist: &str) -> TrackRow {
        TrackRow {
            id: TrackId::new(),
            title: title.into(),
            artist: artist.into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: None,
            source: None,
            has_local: true, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary: false,
        }
    }

    #[test]
    fn local_filter_folds_yo_handles_typos_and_excludes_start() {
        let start = row("Звезда", "Кино");
        let a = row("Звезда по имени Солнце", "Кино");
        let b = row("Песня без слов", "Звезда");
        let c = row("Группа крови", "Кино");
        let pool = vec![start.clone(), b.clone(), a.clone(), c.clone()];

        let yo = filter_tracks(&pool, start.id, "звёзда");
        assert!(!yo.iter().any(|t| t.id == start.id));
        assert_eq!(yo[0].id, a.id, "title match outranks artist match");

        let typo = filter_tracks(&pool, start.id, "група крови");
        assert_eq!(typo.len(), 1);
        assert_eq!(typo[0].id, c.id);

        assert!(filter_tracks(&pool, start.id, "несуществующий").is_empty());
    }
}
