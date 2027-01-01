//! The desktop around the player: tray item and media controls (Windows
//! media overlay / SMTC, media keys), both alive with or without a window.

use std::time::{Duration, Instant};

use fastframe_now_playing::{self as np, NowPlaying};
use fastframe_tray::{self as tray, Tray};
use nikgob_core::i18n::{self, Locale};
use nikgob_view::{Command, Repeat, Status, TrackId, TrackRow, ViewState};

/// How often playback position is republished while playing (matches
/// `fastframe_now_playing`'s own throttle so we avoid allocating `np::Track`
/// strings on intermediate frames).
const POSITION_INTERVAL: Duration = Duration::from_secs(1);

struct Published {
    playback: np::Playback,
    track_id: Option<TrackId>,
    track: Option<np::Track>,
    position: Duration,
    volume: f64,
    shuffle: bool,
    repeat: np::Repeat,
    controls: np::Controls,
    sent_at: Instant,
}

struct Snapshot<'a> {
    playback: np::Playback,
    current: Option<&'a TrackRow>,
    position: Duration,
    volume: f64,
    shuffle: bool,
    repeat: np::Repeat,
    controls: np::Controls,
}

/// What the desktop asked the app itself to do (beyond player commands).
#[derive(Default)]
pub struct Requests {
    pub show: bool,
    pub toggle: bool,
    pub quit: bool,
}

pub struct Desktop {
    tray: Option<Tray>,
    controls: NowPlaying,
    last_track: Option<TrackId>,
    last_label: Option<bool>,
    last_locale: Locale,
    published: Option<Published>,
    volume_requested: bool,
}

pub use crate::icon_art::icon_rgba;

impl Desktop {
    pub fn start(wake: impl Fn() + Send + Sync + Clone + 'static, with_tray: bool) -> Self {
        let loc = i18n::locale();
        let n = i18n::nav_in(loc);
        let tray = with_tray.then(|| {
            Tray::spawn(
                tray::Config {
                    id: "music.nikgob",
                    title: "music.nikgob".into(),
                    icon: icon_rgba,
                    template_icon: None,
                    themed_icon: false,
                    menu_on_click: false,
                    menu: vec![
                        tray::MenuItem::action("show", n.tray_show_hide),
                        tray::MenuItem::Separator,
                        tray::MenuItem::action("play-pause", n.tray_play),
                        tray::MenuItem::action("next", n.tray_next),
                        tray::MenuItem::action("previous", n.tray_previous),
                        tray::MenuItem::Separator,
                        tray::MenuItem::action("quit", n.tray_quit),
                    ],
                },
                wake.clone(),
            )
        }).flatten();
        let mut app = np::App::new("nikgob", "music.nikgob");
        app.can_raise = true;
        app.can_quit = true;
        let controls = NowPlaying::start(app, wake);
        Self {
            tray,
            controls,
            last_track: None,
            last_label: None,
            last_locale: loc,
            published: None,
            volume_requested: false,
        }
    }

    /// The window may hide to the tray only if the tray is really there.
    pub fn can_hide(&self) -> bool {
        self.tray.as_ref().is_some_and(Tray::is_shown)
    }

    pub fn attach(&mut self) {
        if let Some(t) = self.tray.as_mut() {
            t.attach();
        }
    }

    /// Drains tray and media-control events into player commands and app
    /// requests, and publishes what is playing.
    pub fn poll(&mut self, state: &ViewState, out: &mut Vec<Command>) -> Requests {
        let mut req = Requests::default();
        if let Some(t) = &self.tray {
            for e in t.events() {
                match e {
                    tray::Event::Toggle | tray::Event::Menu("show") => req.toggle = true,
                    tray::Event::Show => req.show = true,
                    tray::Event::Menu("play-pause") => out.push(Command::TogglePlay),
                    tray::Event::Menu("next") => out.push(Command::Next),
                    tray::Event::Menu("previous") => out.push(Command::Previous),
                    tray::Event::Menu("quit") => req.quit = true,
                    tray::Event::Menu(_) => {}
                }
            }
        }
        for c in self.controls.commands() {
            match c {
                np::Command::Play => out.push(Command::Play),
                np::Command::Pause => out.push(Command::Pause),
                np::Command::PlayPause => out.push(Command::TogglePlay),
                np::Command::Stop => out.push(Command::Pause),
                np::Command::Next => out.push(Command::Next),
                np::Command::Previous => out.push(Command::Previous),
                np::Command::SeekBy(ms) => out.push(Command::SeekBy(ms)),
                np::Command::SetPosition { position, .. } => out.push(Command::Seek(position)),
                np::Command::SetVolume(v) => {
                    self.volume_requested = true;
                    out.push(Command::SetVolume(v as f32));
                }
                np::Command::SetShuffle(on) => {
                    if on != state.player.shuffle {
                        out.push(Command::ToggleShuffle);
                    }
                }
                np::Command::SetRepeat(mode) => {
                    for _ in 0..repeat_steps(state.player.repeat, mode) {
                        out.push(Command::CycleRepeat);
                    }
                }
                np::Command::Raise => req.show = true,
                np::Command::Quit => req.quit = true,
                np::Command::OpenUri(_) => {}
            }
        }
        self.publish(state);
        req
    }

    fn publish(&mut self, state: &ViewState) {
        let p = &state.player;
        let playback = match p.status {
            Status::Playing | Status::Buffering => np::Playback::Playing,
            Status::Paused => np::Playback::Paused,
            Status::Stopped => np::Playback::Stopped,
        };
        let position = p.position_now();
        let volume = f64::from(p.volume);
        let shuffle = p.shuffle;
        let repeat = match p.repeat {
            Repeat::Off => np::Repeat::Off,
            Repeat::One => np::Repeat::Track,
            Repeat::All => np::Repeat::Playlist,
        };
        let controls = np::Controls {
            play: true,
            pause: true,
            next: !state.queue.next.is_empty() || p.repeat != Repeat::Off,
            previous: p.current.is_some(),
            seek: p.current.is_some(),
        };
        let track_id = p.current.as_ref().map(|t| t.id);
        let changed = track_id != self.last_track;
        self.last_track = track_id;

        let snap = Snapshot {
            playback,
            current: p.current.as_ref(),
            position,
            volume,
            shuffle,
            repeat,
            controls,
        };
        let now = Instant::now();
        let (due, metadata_changed) = should_publish(self.published.as_ref(), &snap, self.volume_requested, now);
        if due {
            self.volume_requested = false;
            let track = if !metadata_changed {
                self.published.as_ref().and_then(|prev| prev.track.clone())
            } else {
                p.current.as_ref().map(np_track)
            };
            self.controls.update(np::State {
                playback,
                track: track.clone(),
                position,
                volume: Some(volume),
                shuffle: Some(shuffle),
                repeat: Some(repeat),
                controls,
            });
            // Timestamp after `controls.update` so our throttle never fires
            // microseconds before `fastframe_now_playing`'s own interval.
            self.published = Some(Published {
                playback,
                track_id,
                track,
                position,
                volume,
                shuffle,
                repeat,
                controls,
                sent_at: Instant::now(),
            });
        }
        if changed {
            self.controls.seeked(position);
        }
        let playing = p.status == Status::Playing;
        let loc = i18n::locale();
        let locale_changed = self.last_locale != loc;
        if (locale_changed || self.last_label != Some(playing) || changed)
            && let Some(t) = self.tray.as_mut()
        {
            let n = i18n::nav_in(loc);
            if locale_changed {
                t.set_label("show", n.tray_show_hide);
                t.set_label("next", n.tray_next);
                t.set_label("previous", n.tray_previous);
                t.set_label("quit", n.tray_quit);
                self.last_locale = loc;
            }
            t.set_label("play-pause", if playing { n.tray_pause } else { n.tray_play });
            let tip = match &p.current {
                Some(c) => format!("music.nikgob\n{} — {}", c.title, c.artist),
                None => "music.nikgob".to_owned(),
            };
            t.set_tooltip(&tip);
            self.last_label = Some(playing);
        }
    }
}

fn np_track(t: &TrackRow) -> np::Track {
    np::Track {
        id: t.id.to_string(),
        title: t.title.clone(),
        artists: vec![t.artist.clone()],
        album: t.album.clone().unwrap_or_default(),
        duration: t.duration,
        art_file: t.cover.as_ref().and_then(|c| c.file()).map(std::path::Path::to_path_buf),
        ..np::Track::default()
    }
}

fn track_matches(cached_id: Option<TrackId>, cached: Option<&np::Track>, current: Option<&TrackRow>) -> bool {
    match (cached_id, cached, current) {
        (None, None, None) => true,
        (Some(cid), Some(c), Some(t)) => {
            cid == t.id
                && c.title == t.title
                && c.artists.len() == 1
                && c.artists[0] == t.artist
                && c.album == t.album.as_deref().unwrap_or("")
                && c.duration == t.duration
                && c.art_file.as_deref() == t.cover.as_ref().and_then(|cv| cv.file())
        }
        _ => false,
    }
}

/// Decides whether `fastframe_now_playing` needs a new `State` update and
/// whether `np::Track` metadata must be rebuilt from `current`.
fn should_publish(
    published: Option<&Published>,
    next: &Snapshot<'_>,
    volume_requested: bool,
    now: Instant,
) -> (bool, bool) {
    let Some(prev) = published else {
        return (true, true);
    };
    let metadata_changed = !track_matches(prev.track_id, prev.track.as_ref(), next.current);
    let state_changed = volume_requested
        || metadata_changed
        || prev.playback != next.playback
        || (prev.volume - next.volume).abs() >= 0.005
        || prev.shuffle != next.shuffle
        || prev.repeat != next.repeat
        || prev.controls != next.controls;
    let position_moved = prev.position != next.position;
    let position_due =
        next.playback != np::Playback::Playing || now.duration_since(prev.sent_at) >= POSITION_INTERVAL;
    (state_changed || (position_moved && position_due), metadata_changed)
}

/// How many `Command::CycleRepeat` steps advance `cur` to the OS media
/// controls' requested `want` mode (`Off -> All -> One -> Off`).
fn repeat_steps(cur: Repeat, want: np::Repeat) -> usize {
    let target = match want {
        np::Repeat::Off => Repeat::Off,
        np::Repeat::Track => Repeat::One,
        np::Repeat::Playlist => Repeat::All,
    };
    let mut steps = 0;
    let mut r = cur;
    while r != target && steps < 3 {
        r = r.next();
        steps += 1;
    }
    steps
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use super::*;
    use nikgob_view::{ArtistLinks, Cover};

    fn local_cover(path: &str) -> Cover {
        Cover { path: PathBuf::from(path), seed: None, ambient: None }
    }

    fn sample_row(id: TrackId) -> TrackRow {
        TrackRow {
            id,
            title: "Song".into(),
            artist: "Band".into(),
            album: Some("Record".into()),
            release_id: None,
            artists: ArtistLinks::default(),
            disc_no: 1,
            track_no: 1,
            duration: Some(Duration::from_secs(180)),
            quality: None,
            source: None,
            has_local: true,
            liked: false,
            cover: Some(local_cover("/tmp/cover.jpg")),
            clip: false,
            in_library: true,
            temporary: false,
            recording_local: false,
        }
    }

    fn snapshot<'a>(row: Option<&'a TrackRow>, playback: np::Playback, position: Duration) -> Snapshot<'a> {
        Snapshot {
            playback,
            current: row,
            position,
            volume: 0.8,
            shuffle: false,
            repeat: np::Repeat::Off,
            controls: np::Controls::default(),
        }
    }

    fn published_of(snap: &Snapshot<'_>, sent_at: Instant) -> Published {
        Published {
            playback: snap.playback,
            track_id: snap.current.map(|t| t.id),
            track: snap.current.map(np_track),
            position: snap.position,
            volume: snap.volume,
            shuffle: snap.shuffle,
            repeat: snap.repeat,
            controls: snap.controls,
            sent_at,
        }
    }

    #[test]
    fn skips_unchanged_frames_while_playing_until_position_interval() {
        let row = sample_row(TrackId::new());
        let t0 = Instant::now();
        let first = snapshot(Some(&row), np::Playback::Playing, Duration::from_secs(1));
        assert_eq!(should_publish(None, &first, false, t0), (true, true));

        let prev = published_of(&first, t0);
        // Intermediate frame 16 ms later: position advances, metadata unchanged.
        let mid = snapshot(Some(&row), np::Playback::Playing, Duration::from_millis(1016));
        assert_eq!(should_publish(Some(&prev), &mid, false, t0 + Duration::from_millis(16)), (false, false));

        // 1 second later: position update is due, but metadata still matches.
        let tick = snapshot(Some(&row), np::Playback::Playing, Duration::from_secs(2));
        assert_eq!(should_publish(Some(&prev), &tick, false, t0 + Duration::from_secs(1)), (true, false));
    }

    #[test]
    fn publishes_immediately_when_metadata_or_controls_change() {
        let id = TrackId::new();
        let row = sample_row(id);
        let t0 = Instant::now();
        let base = snapshot(Some(&row), np::Playback::Playing, Duration::from_secs(5));
        let prev = published_of(&base, t0);

        // Cover art arriving asynchronously for the same TrackId forces rebuild.
        let mut with_new_art = row.clone();
        with_new_art.cover = Some(local_cover("/tmp/cover2.jpg"));
        let art_snap = snapshot(Some(&with_new_art), np::Playback::Playing, Duration::from_secs(5));
        assert_eq!(should_publish(Some(&prev), &art_snap, false, t0 + Duration::from_millis(50)), (true, true));

        // Volume request from OS media controls republishes immediately.
        assert_eq!(should_publish(Some(&prev), &base, true, t0 + Duration::from_millis(50)), (true, false));

        // Seeking while paused publishes immediately without rebuilding track.
        let paused = snapshot(Some(&row), np::Playback::Paused, Duration::from_secs(5));
        let prev_paused = published_of(&paused, t0);
        let seeked = snapshot(Some(&row), np::Playback::Paused, Duration::from_secs(12));
        assert_eq!(should_publish(Some(&prev_paused), &seeked, false, t0 + Duration::from_millis(16)), (true, false));
    }

    #[test]
    fn repeat_steps_maps_every_mpris_smtc_mode_accurately() {
        for cur in [Repeat::Off, Repeat::All, Repeat::One] {
            for (want, expected) in [
                (np::Repeat::Off, Repeat::Off),
                (np::Repeat::Playlist, Repeat::All),
                (np::Repeat::Track, Repeat::One),
            ] {
                let mut r = cur;
                for _ in 0..repeat_steps(cur, want) {
                    r = r.next();
                }
                assert_eq!(r, expected, "cur={cur:?}, want={want:?}");
            }
        }
        assert_eq!(repeat_steps(Repeat::Off, np::Repeat::Off), 0);
        assert_eq!(repeat_steps(Repeat::Off, np::Repeat::Track), 2);
        assert_eq!(repeat_steps(Repeat::Off, np::Repeat::Playlist), 1);
    }
}
