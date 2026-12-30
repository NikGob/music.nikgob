//! Listening statistics loader (`Command::LoadStats`).
//!
//! Runs SQLite queries and cover/photo resolution off the worker loop and
//! publishes the resulting [`nikgob_view::StatsView`] via [`Later`].

use std::collections::{BTreeMap, HashMap};

use jiff::{Timestamp, Zoned, tz::TimeZone};
use nikgob_core::i18n::Locale;
use nikgob_library::DailyStat;
use nikgob_view as v;

use super::{Later, Worker};

const DAY_MS: i64 = 86_400_000;
const FORGOTTEN_DAYS: i64 = 60;
const TOP_LIMIT: u32 = 10;
const HISTORY_EVENTS_LIMIT: u32 = 250;
const HISTORY_DEDUP_MS: i64 = 60_000;

impl Worker {
    pub(crate) fn load_stats(&mut self, period: v::StatsPeriod) {
        self.load_stats_inner(period, false);
    }

    /// Forces a fresh stats reload even if the same `period` is already in
    /// flight (e.g. after a listening-history import completes mid-load).
    pub(crate) fn refresh_stats(&mut self, period: v::StatsPeriod) {
        self.load_stats_inner(period, true);
    }

    fn load_stats_inner(&mut self, period: v::StatsPeriod, force: bool) {
        // Single-flight coalescing: at most one `stats-load` thread may query
        // the SQLite read pool at a time. Duplicate UI requests for the period
        // already in flight are dropped; switches to another period (or forced
        // post-import refreshes) coalesce into `stats_pending`.
        if let Some(active) = self.stats_in_flight {
            if active == period && !force {
                // Keep a pending forced post-import refresh of `active` intact
                // when a duplicate non-forced UI `LoadStats` arrives.
                if self.stats_pending != Some(active) {
                    self.stats_pending = None;
                }
            } else {
                self.stats_pending = Some(period);
            }
            self.publish(|s| {
                s.stats.period = period;
                s.stats.loading = true;
            });
            return;
        }

        self.stats_seq = self.stats_seq.wrapping_add(1);
        let seq = self.stats_seq;
        self.stats_in_flight = Some(period);
        self.publish(|s| {
            s.stats.period = period;
            s.stats.loading = true;
        });

        let lib = self.lib.clone();
        let mut res = self.res.fork();
        let later = self.later_tx.clone();
        let loc = self.locale();

        let work = move || {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build_stats_view(&lib, &mut res, period, loc)
            }));
            if built.is_err() {
                log::error!("stats: loader thread panicked while building view");
            }
            let _ = later.send(Later::new("stats", move |w| {
                w.stats_in_flight = None;
                if let Some(next) = w.stats_pending.take() {
                    w.load_stats_inner(next, false);
                    return;
                }
                if w.stats_seq != seq {
                    return;
                }
                match built {
                    Ok(view) => w.publish(|s| s.stats = view),
                    Err(_) => w.publish(|s| s.stats.loading = false),
                }
            }));
        };

        if let Err(e) = std::thread::Builder::new().name("stats-load".into()).spawn(work) {
            log::warn!("stats: cannot spawn loader thread: {e}");
            self.stats_in_flight = None;
            self.stats_pending = None;
            self.publish(|s| s.stats.loading = false);
        }
    }

    /// `Command::LoadHistory`: reads recent `Start` playback events off the
    /// worker loop, deduplicates immediate back-to-back duplicate starts within
    /// 60s, resolves track rows, filters to local tracks when offline or
    /// downloaded-only is active, and publishes into `ViewState::history`.
    pub(crate) fn load_history(&mut self) {
        if self.history_in_flight {
            self.history_pending = true;
            self.publish(|s| {
                s.history.loading = true;
            });
            return;
        }

        self.history_seq = self.history_seq.wrapping_add(1);
        let seq = self.history_seq;
        self.history_in_flight = true;
        self.publish(|s| {
            s.history.loading = true;
        });

        let lib = self.lib.clone();
        let mut res = self.res.fork();
        let later = self.later_tx.clone();
        let loc = self.locale();
        let only_local = self.effective_offline() || self.state.read().prefs.library_only_downloaded;

        let work = move || {
            let built = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                build_history_entries(&lib, &mut res, only_local, loc)
            }));
            if built.is_err() {
                log::error!("history: loader thread panicked while building entries");
            }
            let _ = later.send(Later::new("history", move |w| {
                w.history_in_flight = false;
                let now_only_local =
                    w.effective_offline() || w.state.read().prefs.library_only_downloaded;
                let again = std::mem::take(&mut w.history_pending) || now_only_local != only_local;
                if again {
                    w.load_history();
                    return;
                }
                if w.history_seq != seq {
                    return;
                }
                match built {
                    Ok(entries) => w.publish(|s| {
                        s.history = v::HistoryView { loading: false, entries };
                    }),
                    Err(_) => w.publish(|s| s.history.loading = false),
                }
            }));
        };

        if let Err(e) = std::thread::Builder::new().name("history-load".into()).spawn(work) {
            log::warn!("history: cannot spawn loader thread: {e}");
            self.history_in_flight = false;
            self.history_pending = false;
            self.publish(|s| s.history.loading = false);
        }
    }
}

fn build_history_entries(
    lib: &nikgob_library::Library,
    res: &mut crate::convert::Resolver,
    only_local: bool,
    loc: Locale,
) -> Vec<v::HistoryEntry> {
    let events = lib.recent_events(HISTORY_EVENTS_LIMIT).unwrap_or_default();
    let mut entries = Vec::with_capacity(events.len().min(64));
    let mut last_kept: Option<(nikgob_core::model::TrackId, i64)> = None;
    for ev in events {
        if ev.event_type != nikgob_core::model::EventType::Start {
            continue;
        }
        if last_kept.is_some_and(|(id, ts)| id == ev.track_id && (ts - ev.ts).abs() <= HISTORY_DEDUP_MS) {
            continue;
        }
        last_kept = Some((ev.track_id, ev.ts));
        let Some(row) = lib.get_track_row(ev.track_id).ok().flatten() else {
            continue;
        };
        if only_local && !row.has_local {
            continue;
        }
        entries.push(v::HistoryEntry {
            track: res.track_in(&row, loc),
            played_at: ev.ts / 1000,
        });
    }
    entries
}

fn build_stats_view(
    lib: &nikgob_library::Library,
    res: &mut crate::convert::Resolver,
    period: v::StatsPeriod,
    loc: Locale,
) -> v::StatsView {
    let now_zoned = Zoned::now();
    let tz_offset_s = i64::from(now_zoned.offset().seconds());
    let now_ms = now_zoned.timestamp().as_millisecond();
    // Local day index matching `listening_report`'s local-midnight boundaries.
    let today_local = now_ms.saturating_add(tz_offset_s.saturating_mul(1000)).div_euclid(DAY_MS);
    let to_ms = now_ms + 1;

    // Local start of today (midnight in user's timezone) as Unix ms.
    let local_midnight_ms = now_zoned
        .date()
        .at(0, 0, 0, 0)
        .to_zoned(now_zoned.time_zone().clone())
        .map(|z| z.timestamp().as_millisecond())
        .unwrap_or_else(|_| today_local * DAY_MS - tz_offset_s * 1000);

    let from_ms = match period {
        v::StatsPeriod::Week => local_midnight_ms - 6 * DAY_MS,
        v::StatsPeriod::Month => local_midnight_ms - 29 * DAY_MS,
        v::StatsPeriod::Year => local_midnight_ms - 364 * DAY_MS,
        v::StatsPeriod::AllTime => 0,
    };

    let report = lib
        .listening_report(from_ms, to_ms, TOP_LIMIT, tz_offset_s)
        .unwrap_or_default();
    let all_daily = lib.stats_daily_local(0, today_local, tz_offset_s).unwrap_or_default();
    let forgotten = lib
        .forgotten_gems(now_ms - FORGOTTEN_DAYS * DAY_MS, 3, TOP_LIMIT)
        .unwrap_or_default();
    let health = lib.library_health(0).unwrap_or_default();

    let (current_streak, best_streak) = compute_streaks(&all_daily.days, today_local);

    let period_from_day = match period {
        v::StatsPeriod::Week => today_local - 6,
        v::StatsPeriod::Month => today_local - 29,
        v::StatsPeriod::Year => today_local - 364,
        v::StatsPeriod::AllTime => all_daily.days.first().map_or(today_local, |d| d.day),
    };
    let active_days = all_daily
        .days
        .iter()
        .filter(|d| d.day >= period_from_day && d.day <= today_local && (d.plays > 0 || d.completes > 0 || d.skips > 0))
        .count() as u32;

    let timeline = build_timeline(&all_daily.days, period, today_local, loc);

    let top_artists = report
        .top_artists
        .into_iter()
        .map(|a| v::StatsArtistRow {
            photo: a.id.and_then(|id| res.photo(id)),
            id: a.id,
            name: a.name,
            plays: a.plays,
        })
        .collect();

    let top_albums = report
        .top_albums
        .into_iter()
        .map(|a| v::StatsAlbumRow {
            cover: res.release_cover(a.id),
            id: a.id,
            title: a.title,
            artist: a.artist,
            plays: a.plays,
        })
        .collect();

    let resolve_tracks = |rows: Vec<nikgob_library::StatTrack>, res: &mut crate::convert::Resolver| -> Vec<v::StatsTrackRow> {
        rows.into_iter()
            .filter_map(|t| {
                let row = lib.get_track_row(t.id).ok().flatten()?;
                Some(v::StatsTrackRow {
                    track: res.track_in(&row, loc),
                    plays: t.plays,
                    completes: t.completes,
                    skips: t.skips,
                    last_played_ms: t.last_played,
                })
            })
            .collect()
    };

    let top_tracks = resolve_tracks(report.top_tracks, res);
    let forgotten_gems = resolve_tracks(forgotten, res);

    let stats_health = v::StatsHealth {
        tracks: health.tracks,
        local_tracks: health.local_tracks,
        albums: health.albums,
        artists: health.artists,
        playlists: health.playlists,
        liked_tracks: health.liked_tracks,
        local_bytes: health.local_bytes.max(0) as u64,
        local_ms: health.local_ms.max(0),
        masters: health.masters,
        masters_bytes: health.masters_bytes.max(0) as u64,
        without_synced_lyrics: health.without_synced_lyrics,
        fake_lossless: health.fake_lossless,
        formats: health
            .formats
            .into_iter()
            .map(|f| v::StatsFormatRow {
                group: f.group,
                files: f.files,
                bytes: f.bytes.max(0) as u64,
            })
            .collect(),
    };

    v::StatsView {
        period,
        loaded: true,
        loading: false,
        plays: report.plays,
        completes: report.completes,
        skips: report.skips,
        early_skips: report.early_skips,
        listened_ms: report.listened_ms.max(0),
        distinct_tracks: report.distinct_tracks,
        active_days,
        current_streak,
        best_streak,
        timeline,
        by_hour: report.by_hour,
        by_context: report.by_context,
        top_artists,
        top_albums,
        top_tracks,
        forgotten_gems,
        health: stats_health,
    }
}

/// Computes `(current_streak, best_streak)` in consecutive UTC days from sorted `days`.
/// Current streak counts consecutive active days ending on `today_day` or `today_day - 1`.
fn compute_streaks(days: &[DailyStat], today_day: i64) -> (u32, u32) {
    let mut active: Vec<i64> = days
        .iter()
        .filter(|d| d.plays > 0 || d.completes > 0 || d.skips > 0)
        .map(|d| d.day)
        .collect();
    active.sort_unstable();
    active.dedup();
    if active.is_empty() {
        return (0, 0);
    }

    let mut best = 1u32;
    let mut run = 1u32;
    for pair in active.windows(2) {
        if pair[1] == pair[0] + 1 {
            run += 1;
            best = best.max(run);
        } else {
            run = 1;
        }
    }

    let last = *active.last().unwrap();
    let current = if last == today_day || last == today_day - 1 {
        let mut cur = 1u32;
        for pair in active.windows(2).rev() {
            if pair[1] == pair[0] + 1 {
                cur += 1;
            } else {
                break;
            }
        }
        cur
    } else {
        0
    };

    (current, best)
}

fn weekday_short(weekday: jiff::civil::Weekday, loc: Locale) -> &'static str {
    use jiff::civil::Weekday as W;
    match (loc, weekday) {
        (Locale::Ru, W::Monday) => "Пн",
        (Locale::Ru, W::Tuesday) => "Вт",
        (Locale::Ru, W::Wednesday) => "Ср",
        (Locale::Ru, W::Thursday) => "Чт",
        (Locale::Ru, W::Friday) => "Пт",
        (Locale::Ru, W::Saturday) => "Сб",
        (Locale::Ru, W::Sunday) => "Вс",
        (Locale::En, W::Monday) => "Mon",
        (Locale::En, W::Tuesday) => "Tue",
        (Locale::En, W::Wednesday) => "Wed",
        (Locale::En, W::Thursday) => "Thu",
        (Locale::En, W::Friday) => "Fri",
        (Locale::En, W::Saturday) => "Sat",
        (Locale::En, W::Sunday) => "Sun",
    }
}

fn month_short(month: i8, loc: Locale) -> &'static str {
    match (loc, month) {
        (Locale::Ru, 1) => "Янв",
        (Locale::Ru, 2) => "Фев",
        (Locale::Ru, 3) => "Мар",
        (Locale::Ru, 4) => "Апр",
        (Locale::Ru, 5) => "Май",
        (Locale::Ru, 6) => "Июн",
        (Locale::Ru, 7) => "Июл",
        (Locale::Ru, 8) => "Авг",
        (Locale::Ru, 9) => "Сен",
        (Locale::Ru, 10) => "Окт",
        (Locale::Ru, 11) => "Ноя",
        (Locale::Ru, 12) => "Дек",
        (_, 1) => "Jan",
        (_, 2) => "Feb",
        (_, 3) => "Mar",
        (_, 4) => "Apr",
        (_, 5) => "May",
        (_, 6) => "Jun",
        (_, 7) => "Jul",
        (_, 8) => "Aug",
        (_, 9) => "Sep",
        (_, 10) => "Oct",
        (_, 11) => "Nov",
        _ => "Dec",
    }
}

fn utc_date(day_index: i64) -> Option<jiff::civil::Date> {
    let ts = Timestamp::from_second(day_index.checked_mul(86_400)?).ok()?;
    Some(ts.to_zoned(TimeZone::UTC).date())
}

fn build_timeline(days: &[DailyStat], period: v::StatsPeriod, today_day: i64, loc: Locale) -> Vec<v::StatsDay> {
    let by_day: HashMap<i64, DailyStat> = days.iter().copied().map(|d| (d.day, d)).collect();
    match period {
        v::StatsPeriod::Week => (today_day - 6..=today_day)
            .map(|day| {
                let d = by_day.get(&day).copied().unwrap_or_default();
                let (label, tip) = utc_date(day).map_or_else(
                    || ("—".to_owned(), String::new()),
                    |date| (
                        weekday_short(date.weekday(), loc).to_owned(),
                        format!("{:02}.{:02}.{}", date.day(), date.month(), date.year()),
                    ),
                );
                v::StatsDay {
                    label,
                    tooltip_date: tip,
                    plays: d.plays,
                    completes: d.completes,
                    listened_ms: d.listened_ms,
                }
            })
            .collect(),
        v::StatsPeriod::Month => (today_day - 29..=today_day)
            .map(|day| {
                let d = by_day.get(&day).copied().unwrap_or_default();
                let (label, tip) = utc_date(day).map_or_else(
                    || ("—".to_owned(), String::new()),
                    |date| (
                        date.day().to_string(),
                        format!("{:02}.{:02}.{}", date.day(), date.month(), date.year()),
                    ),
                );
                v::StatsDay {
                    label,
                    tooltip_date: tip,
                    plays: d.plays,
                    completes: d.completes,
                    listened_ms: d.listened_ms,
                }
            })
            .collect(),
        v::StatsPeriod::Year => {
            let Some(today_date) = utc_date(today_day) else {
                return Vec::new();
            };
            let mut buckets: BTreeMap<(i16, i8), (u32, u32, i64)> = BTreeMap::new();
            let (mut y, mut m) = (today_date.year(), today_date.month());
            for _ in 0..12 {
                buckets.insert((y, m), (0, 0, 0));
                if m == 1 {
                    y -= 1;
                    m = 12;
                } else {
                    m -= 1;
                }
            }
            for d in days {
                if d.day < today_day - 364 || d.day > today_day {
                    continue;
                }
                if let Some(date) = utc_date(d.day)
                    && let Some(slot) = buckets.get_mut(&(date.year(), date.month()))
                {
                    slot.0 = slot.0.saturating_add(d.plays);
                    slot.1 = slot.1.saturating_add(d.completes);
                    slot.2 = slot.2.saturating_add(d.listened_ms);
                }
            }
            buckets
                .into_iter()
                .map(|((yr, mo), (plays, completes, listened_ms))| v::StatsDay {
                    label: month_short(mo, loc).to_owned(),
                    tooltip_date: format!("{} {yr}", month_short(mo, loc)),
                    plays,
                    completes,
                    listened_ms,
                })
                .collect()
        }
        v::StatsPeriod::AllTime => {
            let active_days: Vec<&DailyStat> = days
                .iter()
                .filter(|d| d.plays > 0 || d.completes > 0 || d.skips > 0)
                .collect();
            if active_days.is_empty() {
                return Vec::new();
            }
            let first_day = active_days.first().unwrap().day;
            let span_days = (today_day - first_day).max(0) + 1;
            let (Some(start), Some(end)) = (utc_date(first_day), utc_date(today_day)) else {
                return Vec::new();
            };
            if span_days <= 45 {
                return (first_day..=today_day)
                    .map(|day| {
                        let d = by_day.get(&day).copied().unwrap_or_default();
                        let (label, tip) = utc_date(day).map_or_else(
                            || ("—".to_owned(), String::new()),
                            |date| (
                                format!("{:02}.{:02}", date.day(), date.month()),
                                format!("{:02}.{:02}.{}", date.day(), date.month(), date.year()),
                            ),
                        );
                        v::StatsDay {
                            label,
                            tooltip_date: tip,
                            plays: d.plays,
                            completes: d.completes,
                            listened_ms: d.listened_ms,
                        }
                    })
                    .collect();
            }
            if span_days <= 180 {
                // Align weeks to Monday (`1970-01-01` was Thursday, so `(day + 3).div_euclid(7)`).
                let first_week = (first_day + 3).div_euclid(7);
                let last_week = (today_day + 3).div_euclid(7);
                let mut buckets: BTreeMap<i64, (u32, u32, i64)> = (first_week..=last_week)
                    .map(|w| (w, (0, 0, 0)))
                    .collect();
                for d in active_days {
                    let w = (d.day + 3).div_euclid(7);
                    if let Some(slot) = buckets.get_mut(&w) {
                        slot.0 = slot.0.saturating_add(d.plays);
                        slot.1 = slot.1.saturating_add(d.completes);
                        slot.2 = slot.2.saturating_add(d.listened_ms);
                    }
                }
                return buckets
                    .into_iter()
                    .map(|(w, (plays, completes, listened_ms))| {
                        let mon_day = w * 7 - 3;
                        let sun_day = (mon_day + 6).min(today_day);
                        let (label, tip) = match (utc_date(mon_day), utc_date(sun_day)) {
                            (Some(a), Some(b)) => (
                                format!("{} {}", a.day(), month_short(a.month(), loc)),
                                format!(
                                    "{:02}.{:02} – {:02}.{:02}.{}",
                                    a.day(),
                                    a.month(),
                                    b.day(),
                                    b.month(),
                                    b.year()
                                ),
                            ),
                            _ => ("—".to_owned(), String::new()),
                        };
                        v::StatsDay {
                            label,
                            tooltip_date: tip,
                            plays,
                            completes,
                            listened_ms,
                        }
                    })
                    .collect();
            }
            let total_months = (i32::from(end.year()) - i32::from(start.year())) * 12
                + (i32::from(end.month()) - i32::from(start.month()))
                + 1;
            if total_months <= 24 {
                let mut buckets: BTreeMap<(i16, i8), (u32, u32, i64)> = BTreeMap::new();
                let (mut y, mut m) = (start.year(), start.month());
                while (y, m) <= (end.year(), end.month()) {
                    buckets.insert((y, m), (0, 0, 0));
                    if m == 12 {
                        y += 1;
                        m = 1;
                    } else {
                        m += 1;
                    }
                }
                for d in active_days {
                    if let Some(date) = utc_date(d.day)
                        && let Some(slot) = buckets.get_mut(&(date.year(), date.month()))
                    {
                        slot.0 = slot.0.saturating_add(d.plays);
                        slot.1 = slot.1.saturating_add(d.completes);
                        slot.2 = slot.2.saturating_add(d.listened_ms);
                    }
                }
                buckets
                    .into_iter()
                    .map(|((yr, mo), (plays, completes, listened_ms))| v::StatsDay {
                        label: format!("{} '{:02}", month_short(mo, loc), yr.rem_euclid(100)),
                        tooltip_date: format!("{} {yr}", month_short(mo, loc)),
                        plays,
                        completes,
                        listened_ms,
                    })
                    .collect()
            } else {
                // Multi-year history: aggregate by quarter for clean readable bars.
                let mut buckets: BTreeMap<(i16, i8), (u32, u32, i64)> = BTreeMap::new();
                let start_q = (start.month() - 1) / 3 + 1;
                let end_q = (end.month() - 1) / 3 + 1;
                let (mut y, mut q) = (start.year(), start_q);
                while (y, q) <= (end.year(), end_q) {
                    buckets.insert((y, q), (0, 0, 0));
                    if q == 4 {
                        y += 1;
                        q = 1;
                    } else {
                        q += 1;
                    }
                }
                for d in active_days {
                    if let Some(date) = utc_date(d.day) {
                        let quarter = (date.month() - 1) / 3 + 1;
                        if let Some(slot) = buckets.get_mut(&(date.year(), quarter)) {
                            slot.0 = slot.0.saturating_add(d.plays);
                            slot.1 = slot.1.saturating_add(d.completes);
                            slot.2 = slot.2.saturating_add(d.listened_ms);
                        }
                    }
                }
                buckets
                    .into_iter()
                    .map(|((yr, q), (plays, completes, listened_ms))| v::StatsDay {
                        label: format!("Q{q} '{:02}", yr.rem_euclid(100)),
                        tooltip_date: format!("Q{q} {yr}"),
                        plays,
                        completes,
                        listened_ms,
                    })
                    .collect()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(day: i64, plays: u32) -> DailyStat {
        DailyStat { day, plays, completes: plays, skips: 0, early_skips: 0, listened_ms: i64::from(plays) * 180_000 }
    }

    #[test]
    fn streaks_count_current_and_best_properly() {
        let days = vec![day(100, 2), day(101, 1), day(102, 5), day(103, 1), day(108, 3), day(109, 2)];
        assert_eq!(compute_streaks(&days, 110), (2, 4));
        assert_eq!(compute_streaks(&days, 109), (2, 4));
        assert_eq!(compute_streaks(&days, 111), (0, 4));
        assert_eq!(compute_streaks(&[], 110), (0, 0));
    }

    #[test]
    fn timeline_fills_continuous_week_and_month_buckets() {
        let today = 20_050;
        let days = vec![day(today - 2, 4), day(today, 7)];
        let week = build_timeline(&days, v::StatsPeriod::Week, today, Locale::Ru);
        assert_eq!(week.len(), 7);
        assert_eq!(week[4].plays, 4);
        assert_eq!(week[6].plays, 7);
        assert_eq!(week[0].plays, 0);

        let month = build_timeline(&days, v::StatsPeriod::Month, today, Locale::En);
        assert_eq!(month.len(), 30);
        assert_eq!(month[29].plays, 7);

        let year = build_timeline(&days, v::StatsPeriod::Year, today, Locale::Ru);
        assert_eq!(year.len(), 12);
        assert_eq!(year.iter().map(|b| b.plays).sum::<u32>(), 11);

        // A ~50-day AllTime history uses weekly buckets instead of 2 huge monthly slabs.
        let fifty_days = vec![day(today - 50, 3), day(today - 20, 5), day(today, 2)];
        let all_time = build_timeline(&fifty_days, v::StatsPeriod::AllTime, today, Locale::Ru);
        assert!((7..=9).contains(&all_time.len()), "expected 7-9 weekly bars, got {}", all_time.len());
        assert_eq!(all_time.iter().map(|b| b.plays).sum::<u32>(), 10);
    }

    #[test]
    fn history_filters_starts_deduplicates_back_to_back_and_respects_only_local() {
        use nikgob_core::model::{
            ArtistCredit, Codec, EventContext, EventMeta, EventType, Source, SourceKind, Track,
        };
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let t_local = lib.upsert_track(&Track::new("Local Song", ArtistCredit::single("Artist A", None))).unwrap();
        lib.add_source(&Source::new(t_local.id, SourceKind::LocalFile, "a.flac", Codec::Flac)).unwrap();
        let t_stream = lib.upsert_track(&Track::new("Stream Song", ArtistCredit::single("Artist B", None))).unwrap();
        lib.add_source(&Source::new(t_stream.id, SourceKind::Youtube, "vid1", Codec::Opus)).unwrap();

        let mk = |track_id, event_type, ts| {
            let mut ev = lib.make_event(
                track_id,
                event_type,
                None,
                Some(0),
                EventContext::Library,
                EventMeta::default(),
            );
            ev.ts = ts;
            ev
        };
        // Chronological order (oldest -> newest):
        // 100_000: local start (kept)
        // 130_000: local complete (ignored, not Start)
        // 200_000: local start (>60s after 100s -> kept)
        // 215_000: stream start (kept when !only_local, skipped when only_local)
        // 230_000: local start (separated by stream start -> kept!)
        // 250_000: local start (within 60s back-to-back with 230_000 -> newest 250_000 wins, 230_000 dropped)
        lib.record_events_raw(&[
            mk(t_local.id, EventType::Start, 100_000),
            mk(t_local.id, EventType::Complete, 130_000),
            mk(t_local.id, EventType::Start, 200_000),
            mk(t_stream.id, EventType::Start, 215_000),
            mk(t_local.id, EventType::Start, 230_000),
            mk(t_local.id, EventType::Start, 250_000),
        ])
        .unwrap();

        let dir = tempfile::tempdir().unwrap();
        let mut res = crate::convert::Resolver::new(lib.clone(), dir.path().to_path_buf());
        let all = build_history_entries(&lib, &mut res, false, Locale::Ru);
        assert_eq!(
            all.iter().map(|e| (e.track.id, e.played_at)).collect::<Vec<_>>(),
            vec![
                (t_local.id, 250),
                (t_stream.id, 215),
                (t_local.id, 200),
                (t_local.id, 100),
            ]
        );

        let local_only = build_history_entries(&lib, &mut res, true, Locale::Ru);
        assert_eq!(
            local_only.iter().map(|e| (e.track.id, e.played_at)).collect::<Vec<_>>(),
            vec![(t_local.id, 250), (t_local.id, 200), (t_local.id, 100)]
        );
    }
}
