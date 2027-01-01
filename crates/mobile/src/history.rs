//! Listening History screen (`Route::History`): chronological recent plays
//! grouped by calendar day («Сегодня», «Вчера», «На этой неделе», «Ранее»),
//! rendered with virtualized single-tap track rows and scroll-ahead cover
//! prefetching.

use egui::{Id, Rect, Sense, Ui, UiBuilder, pos2, vec2};
use jiff::{Timestamp, tz::TimeZone};
use nikgob_core::i18n::{Locale, mobile_in};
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
    fn from_unix_in_tz(played_at: i64, now_secs: i64, tz: &TimeZone) -> Self {
        const DAY: i64 = 86_400;
        let secs = if played_at > 10_000_000_000 { played_at / 1000 } else { played_at };
        let diff = match (Timestamp::from_second(secs), Timestamp::from_second(now_secs)) {
            (Ok(played_ts), Ok(now_ts)) => {
                let played_day = played_ts.to_zoned(tz.clone()).date();
                let now_day = now_ts.to_zoned(tz.clone()).date();
                now_day.duration_since(played_day).as_secs() / DAY
            }
            _ => now_secs.div_euclid(DAY) - secs.div_euclid(DAY),
        };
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

    fn label(self, loc: Locale) -> &'static str {
        let m = mobile_in(loc);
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
    let loc = state.prefs.resolved_locale();
    let m = mobile_in(loc);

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

        let tz = TimeZone::system();
        let now_secs = Timestamp::now().as_second();
        let mut groups: Vec<(DayBucket, usize, usize)> = Vec::new();
        for (i, entry) in entries.iter().enumerate() {
            let bucket = DayBucket::from_unix_in_tz(entry.played_at, now_secs, &tz);
            if let Some(last) = groups.last_mut()
                && last.0 == bucket
            {
                last.2 = i + 1;
            } else {
                groups.push((bucket, i, i + 1));
            }
        }

        let has_mesh_peer = rows::has_mesh_peer(state);
        let allow_web_prefetch = state.prefs.allow_bg_enrichment();
        for (bucket, start, end) in groups {
            parts::section_head(ui, bucket.label(loc));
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
                slice[i]
                    .track
                    .cover
                    .as_ref()
                    .filter(|c| allow_web_prefetch || c.web_url().is_none())
                    .map(|c| c.uri())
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
    use jiff::tz::Offset;

    #[test]
    fn day_buckets_classify_relative_calendar_days() {
        const DAY: i64 = 86_400;
        let utc = TimeZone::UTC;
        let now = 20_000 * DAY + 14 * 3600;
        assert_eq!(DayBucket::from_unix_in_tz(now - 60, now, &utc), DayBucket::Today);
        assert_eq!(DayBucket::from_unix_in_tz(20_000 * DAY, now, &utc), DayBucket::Today);
        assert_eq!(DayBucket::from_unix_in_tz(19_999 * DAY + 23 * 3600, now, &utc), DayBucket::Yesterday);
        assert_eq!(DayBucket::from_unix_in_tz(19_998 * DAY, now, &utc), DayBucket::ThisWeek);
        assert_eq!(DayBucket::from_unix_in_tz(19_994 * DAY, now, &utc), DayBucket::ThisWeek);
        assert_eq!(DayBucket::from_unix_in_tz(19_993 * DAY, now, &utc), DayBucket::Earlier);
        // Millisecond timestamps are gracefully normalized to seconds.
        assert_eq!(DayBucket::from_unix_in_tz((now - 120) * 1000, now, &utc), DayBucket::Today);
    }

    #[test]
    fn day_buckets_follow_local_midnight_instead_of_utc() {
        // 2026-06-15 22:30:00 UTC:
        // - In UTC+3 (e.g. Moscow), local time is already 2026-06-16 01:30.
        // - A play 2 hours earlier (20:30 UTC = 23:30 local on 2026-06-15) was
        //   Yesterday locally even though both timestamps share the same UTC day.
        let tz_plus3 = TimeZone::fixed(Offset::constant(3));
        let now = "2026-06-15T22:30:00Z".parse::<Timestamp>().unwrap().as_second();
        let before_local_midnight = "2026-06-15T20:30:00Z".parse::<Timestamp>().unwrap().as_second();
        let after_local_midnight = "2026-06-15T21:05:00Z".parse::<Timestamp>().unwrap().as_second();
        assert_eq!(DayBucket::from_unix_in_tz(before_local_midnight, now, &tz_plus3), DayBucket::Yesterday);
        assert_eq!(DayBucket::from_unix_in_tz(after_local_midnight, now, &tz_plus3), DayBucket::Today);

        // In UTC-5, 2026-06-16 02:30 UTC is still 2026-06-15 21:30 locally, so
        // 2026-06-15 23:00 UTC (18:00 local) is still Today locally despite
        // crossing UTC midnight.
        let tz_minus5 = TimeZone::fixed(Offset::constant(-5));
        let now_west = "2026-06-16T02:30:00Z".parse::<Timestamp>().unwrap().as_second();
        let earlier_same_local_day = "2026-06-15T23:00:00Z".parse::<Timestamp>().unwrap().as_second();
        assert_eq!(DayBucket::from_unix_in_tz(earlier_same_local_day, now_west, &tz_minus5), DayBucket::Today);
    }

    #[test]
    fn day_buckets_follow_dst_calendar_boundaries() {
        // US Eastern DST spring-forward on 2026-03-08 (23-hour local day).
        let eastern = TimeZone::posix("EST5EDT,M3.2.0,M11.1.0").unwrap();
        // 2026-03-09 00:30 EDT == 04:30 UTC; 2026-03-08 00:15 EST == 05:15 UTC
        // (only 23h15m apart, yet still Yesterday by local calendar date).
        let now = "2026-03-09T04:30:00Z".parse::<Timestamp>().unwrap().as_second();
        let prev_day = "2026-03-08T05:15:00Z".parse::<Timestamp>().unwrap().as_second();
        let same_day = "2026-03-09T04:05:00Z".parse::<Timestamp>().unwrap().as_second();
        assert_eq!(DayBucket::from_unix_in_tz(prev_day, now, &eastern), DayBucket::Yesterday);
        assert_eq!(DayBucket::from_unix_in_tz(same_day, now, &eastern), DayBucket::Today);
    }
}
