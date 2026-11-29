//! Listening History screen (`Route::History`): chronological recent plays
//! grouped by calendar day («Сегодня», «Вчера», «На этой неделе», «Ранее»),
//! rendered with virtualized single-tap track rows and scroll-ahead cover
//! prefetching.

use std::time::{SystemTime, UNIX_EPOCH};

use egui::{Id, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use nikgob_core::i18n::mobile;
use nikgob_md3e::components::IconButton;
use nikgob_md3e::{Icon, Theme, TypeRole};
use nikgob_view::{Command, QueueOrigin, Route, TrackId, ViewState};

use crate::parts::{self, PageOut};
use crate::rows::{self, Look};
use crate::{PageFrame, text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DayBucket {
    Today,
    Yesterday,
    ThisWeek,
    Earlier,
}

impl DayBucket {
    fn from_unix(played_at: i64, now_secs: i64) -> Self {
        const DAY: i64 = 86_400;
        let secs = if played_at > 10_000_000_000 { played_at / 1000 } else { played_at };
        let diff = now_secs.div_euclid(DAY) - secs.div_euclid(DAY);
        if diff <= 0 {
            Self::Today
        } else if diff == 1 {
            Self::Yesterday
        } else if diff < 7 {
            Self::ThisWeek
        } else {
            Self::Earlier
        }
    }

    fn label(self) -> &'static str {
        let m = mobile();
        match self {
            Self::Today => m.history_today,
            Self::Yesterday => m.history_yesterday,
            Self::ThisWeek => m.history_this_week,
            Self::Earlier => m.history_earlier,
        }
    }
}

pub(crate) fn show(ui: &mut Ui, frame: PageFrame, state: &ViewState, out: &mut Vec<Command>) -> PageOut {
    let mut page = PageOut::default();
    let rect = frame.rect;
    let s = Theme::get(ui.ctx()).scheme;
    let m = mobile();

    let head = Rect::from_min_size(pos2(rect.left(), rect.top() + frame.top), vec2(rect.width(), parts::BAR_H));
    let back_r = Rect::from_min_size(pos2(head.left() + 4.0, head.center().y - 24.0), vec2(48.0, 48.0));
    if parts::put(ui, back_r, IconButton::new(Icon::ArrowBack).id_salt("phone-hist-back")).clicked() {
        page.back = true;
    }
    let style = TypeRole::TitleLarge.emphasized();
    text::paint_line(
        ui,
        pos2(back_r.right() + 4.0, head.center().y - style.line_height * 0.5),
        m.history,
        style,
        s.on_surface,
        (head.right() - 16.0 - (back_r.right() + 4.0)).max(48.0),
    );

    let body = Rect::from_min_max(pos2(rect.left(), head.bottom()), rect.max);
    let mut bui = ui.new_child(UiBuilder::new().max_rect(body).id_salt("phone-history-body"));
    bui.set_clip_rect(body.intersect(ui.clip_rect()));
    let drag = !nikgob_md3e::is_horizontal_drag(ui.ctx());
    crate::scroll_drag(&bui, "phone-history", frame.reset, drag).show(&mut bui, |ui| {
        let entries = &state.history.entries;
        if state.history.loading && entries.is_empty() {
            parts::loading(ui);
            ui.add_space(24.0 + frame.bottom_pad);
            return;
        }
        if entries.is_empty() {
            empty_state(ui, m.history_empty);
            ui.add_space(24.0 + frame.bottom_pad);
            return;
        }

        let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut groups: Vec<(DayBucket, usize, usize)> = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let bucket = DayBucket::from_unix(entry.played_at, now_secs);
            if let Some(last) = groups.last_mut()
                && last.0 == bucket
            {
                last.2 = i + 1;
            } else {
                groups.push((bucket, i, i + 1));
            }
        }

        let has_mesh_peer = rows::has_mesh_peer(state);
        for (bucket, start, end) in groups {
            parts::section_head(ui, bucket.label());
            let slice = &entries[start..end];
            let area = rows::list(ui, ("phone-hist-sec", start), slice.len(), rows::ROW_H, |ui, i, r| {
                let t = &slice[i].track;
                let look = Look::list_with_peer(t, state, has_mesh_peer);
                let o = rows::track(ui, r, Id::new(("phone-hist-row", start + i, t.id)), t, look, state);
                if o.tap {
                    out.push(if look.playing {
                        Command::TogglePlay
                    } else {
                        let tracks: Vec<TrackId> = entries.iter().map(|e| e.track.id).collect();
                        Command::PlayTracks { tracks, start: start + i, context: QueueOrigin::Library }
                    });
                }
                if o.play_next {
                    out.push(Command::PlayNext(vec![t.id]));
                }
                if o.menu {
                    page.menu = Some((t.clone(), Route::History));
                }
            });
            rows::prefetch_covers(ui, area, rows::ROW_H, slice.len(), |i| {
                slice[i].track.cover.as_ref().map(|c| c.uri())
            });
        }
        ui.add_space(24.0 + frame.bottom_pad);
    });
    page
}

fn empty_state(ui: &mut Ui, message: &str) {
    let s = Theme::get(ui.ctx()).scheme;
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 200.0), Sense::hover());
    Icon::History
        .widget(false, s.on_surface_variant, 48.0)
        .paint_at(ui, Rect::from_center_size(pos2(r.center().x, r.top() + 72.0), vec2(48.0, 48.0)));
    let g = text::centred(ui, message, TypeRole::TitleMedium.style(), s.on_surface_variant, (r.width() - 48.0).max(64.0), 2);
    ui.painter().galley(pos2(r.center().x, r.top() + 114.0), g, s.on_surface_variant);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_buckets_classify_relative_calendar_days() {
        const DAY: i64 = 86_400;
        let now = 20_000 * DAY + 14 * 3600;
        assert_eq!(DayBucket::from_unix(now - 60, now), DayBucket::Today);
        assert_eq!(DayBucket::from_unix(20_000 * DAY, now), DayBucket::Today);
        assert_eq!(DayBucket::from_unix(19_999 * DAY + 23 * 3600, now), DayBucket::Yesterday);
        assert_eq!(DayBucket::from_unix(19_998 * DAY, now), DayBucket::ThisWeek);
        assert_eq!(DayBucket::from_unix(19_994 * DAY, now), DayBucket::ThisWeek);
        assert_eq!(DayBucket::from_unix(19_993 * DAY, now), DayBucket::Earlier);
        // Millisecond timestamps are gracefully normalized to seconds.
        assert_eq!(DayBucket::from_unix((now - 120) * 1000, now), DayBucket::Today);
    }
}
