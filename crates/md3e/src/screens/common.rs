//! Small helpers shared by MD3E screens.

use std::time::Duration;

use egui::{Color32, Rect, Stroke, Ui, vec2};
use nikgob_view::{AlbumDate, Cover, ReleaseDay};

use crate::{
    Icon, Theme,
    components::{Radii, paint},
};

/// How soon a progress line `width` points long moves by one screen pixel
/// while `p` plays (never sooner than 8 ms); `None` when that is slower than
/// the 250 ms the time labels tick by anyway, or nothing plays.
pub fn progress_frame_in(ctx: &egui::Context, p: &nikgob_view::PlayerView, width: f32) -> Option<Duration> {
    if p.status != nikgob_view::Status::Playing {
        return None;
    }
    let d = p.duration.filter(|d| !d.is_zero())?;
    let px_per_s = width.max(0.0) * ctx.pixels_per_point() * p.rate.max(0.0) / d.as_secs_f32();
    progress_interval(px_per_s)
}

/// The frame interval for a line moving `px_per_s` screen pixels a second:
/// half a screen pixel per frame (anti-aliased smooth glide without wasting
/// dozens of full-window redraws per pixel), capped at 30 frames a second;
/// `None` when slower than once a second (the time labels tick it anyway).
fn progress_interval(px_per_s: f32) -> Option<Duration> {
    let fps = (px_per_s * PROGRESS_STEPS_PER_PX).min(30.0);
    (fps > 1.0).then(|| Duration::from_secs_f32(1.0 / fps))
}

/// Frames for each screen pixel the progress line moves.
const PROGRESS_STEPS_PER_PX: f32 = 2.0;

/// Asks for the next frame when the progress line moves by a pixel
/// ([`progress_frame_in`]), so it glides instead of stepping 4 times a second.
pub fn progress_frames(ctx: &egui::Context, p: &nikgob_view::PlayerView, width: f32) {
    if let Some(after) = progress_frame_in(ctx, p, width) {
        ctx.request_repaint_after(after);
    }
}

/// `m:ss` or `h:mm:ss`.
pub fn fmt_time(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// An album's release date as [`AlbumDate`] says: «2026», «Октябрь 2026»
/// or «23 октября 2026». What is not known falls back to what is (no day:
/// the month and year; no month: the year); `None` without even a year.
pub fn fmt_album_date(released: Option<ReleaseDay>, year: Option<i32>, how: AlbumDate) -> Option<String> {
    let of = nikgob_core::i18n::screens::months_gen();
    let month = nikgob_core::i18n::screens::months_nom();
    let Some(d) = released else { return year.map(|y| y.to_string()) };
    let m = usize::from(d.month.clamp(1, 12) - 1);
    Some(match (how, d.day) {
        (AlbumDate::Year, _) => d.year.to_string(),
        (AlbumDate::Full, Some(day)) => format!("{day} {} {}", of[m], d.year),
        (AlbumDate::MonthYear | AlbumDate::Full, _) => format!("{} {}", month[m], d.year),
    })
}

/// A cover image in a rounded rect, or a tonal placeholder with a note icon.
pub fn cover(ui: &Ui, cover: Option<&Cover>, rect: Rect, radius: f32) {
    let s = Theme::get(ui.ctx()).scheme;
    let radii = Radii::all(radius);
    match cover {
        Some(c) => {
            paint::container(ui.painter(), rect, radii, s.surface_container_highest, Stroke::NONE);
            let uri = c.uri();
            if let Some(texture) = crate::covers::texture(ui.ctx(), &uri, rect.size(), 1.0) {
                let alpha = crate::covers::fade_alpha(ui.ctx(), &uri);
                egui::Image::from_texture(texture)
                    .texture_options(crate::components::PHOTO_TEXTURE)
                    .tint(Color32::WHITE.gamma_multiply(alpha))
                    .corner_radius(radius.min(255.0) as u8)
                    .paint_at(ui, rect);
            }
        }
        None => {
            paint::container(ui.painter(), rect, radii, s.secondary_container, Stroke::NONE);
            let icon = (rect.width() * 0.4).clamp(16.0, 96.0);
            Icon::MusicNote
                .widget(false, s.on_secondary_container, icon)
                .paint_at(ui, Rect::from_center_size(rect.center(), vec2(icon, icon)));
        }
    }
}

/// How far what came with a new `key` (the track) has come in, 0..1 on a
/// spatial spring (it may pass 1 a little): text that changes with the
/// track rises into place instead of being swapped in one frame. The first
/// key seen is in place at once.
pub fn enter_k(ctx: &egui::Context, id: egui::Id, key: impl std::hash::Hash) -> f32 {
    let key = {
        use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
        egui::Id::new(BuildHasherDefault::<DefaultHasher>::default().hash_one(key))
    };
    let (key_id, anim_id) = (id.with("enter-key"), id.with("enter"));
    let last = ctx.data(|d| d.get_temp::<egui::Id>(key_id));
    if last != Some(key) {
        ctx.data_mut(|d| d.insert_temp(key_id, key));
        if last.is_some() && !Theme::get(ctx).reduced_motion {
            crate::components::anim::fraction_starts_at(ctx, anim_id, 0.0);
            crate::components::anim::snap_f32(ctx, anim_id, 0.0);
        } else {
            crate::components::anim::fraction_starts_at(ctx, anim_id, 1.0);
            crate::components::anim::snap_f32(ctx, anim_id, 1.0);
        }
    }
    crate::components::anim::fraction(ctx, anim_id, 1.0, Theme::get(ctx).motion.default_spatial)
}

/// [`cover`] for a slot whose cover changes with the track (the player's):
/// the old cover flows into the new one ([`crate::covers::swap`]).
pub fn cover_swap(ui: &Ui, id: egui::Id, cover: Option<&Cover>, rect: Rect, radius: f32) {
    let uri = cover.map(Cover::uri);
    let swap = crate::covers::swap(ui.ctx(), id, uri.as_deref(), rect.size());
    let Some(under) = swap.under else {
        self::cover(ui, cover, rect, radius);
        return;
    };
    let s = Theme::get(ui.ctx()).scheme;
    let radii = Radii::all(radius);
    let image = |uri: &str, alpha: f32| {
        if let Some(texture) = crate::covers::texture(ui.ctx(), uri, rect.size(), 1.0) {
            egui::Image::from_texture(texture)
                .texture_options(crate::components::PHOTO_TEXTURE)
                .tint(Color32::WHITE.gamma_multiply(alpha))
                .corner_radius(radius.min(255.0) as u8)
                .paint_at(ui, rect);
            true
        } else {
            false
        }
    };
    let icon = (rect.width() * 0.4).clamp(16.0, 96.0);
    let note = |alpha: f32| {
        Icon::MusicNote
            .widget(false, s.on_secondary_container.gamma_multiply(alpha), icon)
            .paint_at(ui, Rect::from_center_size(rect.center(), vec2(icon, icon)));
    };
    // The old one whole, the new one over it.
    paint::container(ui.painter(), rect, radii, s.surface_container_highest, Stroke::NONE);
    if !image(&under, 1.0) {
        note(1.0 - swap.k);
    }
    match uri.as_deref() {
        Some(u) => {
            if !image(u, swap.k) {
                note(swap.k);
            }
        }
        None => {
            paint::container(ui.painter(), rect, radii, s.secondary_container.gamma_multiply(swap.k), Stroke::NONE);
            note(swap.k);
        }
    }
}

/// Ellipsized single-line text.
pub fn label(ui: &mut Ui, text: &str, role: crate::TypeRole, color: Color32) -> egui::Response {
    ui.add(
        egui::Label::new(role.style().rich(text, color))
            .truncate()
            .selectable(false),
    )
}

/// A stream still opening: the play button's icon gives way to a loading
/// indicator in the button's own colours (`bg` hides the icon).
pub fn buffering_overlay(ui: &mut Ui, button: Rect, bg: Color32, fg: Color32) {
    let size = (button.height().min(button.width()) * 0.62).max(20.0);
    let c = button.center();
    ui.painter().circle_filled(c, size * 0.5, bg);
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(c, vec2(size, size))).id_salt(("buffering", button.min.x as i32, button.min.y as i32)));
    child.add(crate::components::LoadingIndicator::new().size(size).color(fg));
}

/// What plays, in one quiet line: «YouTube · Opus ~160 кбит/с» for a
/// stream (where its sound really comes from: a Spotify track may play
/// from YouTube Music), «YouTube · клип · Opus ~160 кбит/с» for a music
/// video without its song, the file's own format for a local track — a
/// temporary copy (saved from YouTube Music until a real file is found)
/// names where it came from, like a stream does.
pub fn sound_line(state: &nikgob_view::ViewState) -> Option<String> {
    let p = &state.player;
    let clip = p.current.as_ref().is_some_and(|t| t.clip);
    let quality = nikgob_view::player_quality_label(state);
    let service = p
        .audio_service
        // The file is local, but it is a stand-in: said where it came from.
        .or_else(|| p.current.as_ref().filter(|t| t.temporary).map(|_| nikgob_view::Service::Youtube))
        .map(|s| match s {
            nikgob_view::Service::Spotify => "Spotify",
            // A Deezer entry plays from YouTube Music.
            nikgob_view::Service::Youtube | nikgob_view::Service::Deezer => "YouTube",
            nikgob_view::Service::Soundcloud => "SoundCloud",
        });
    let service = service.map(|s| if clip { format!("{s} · {}", nikgob_core::i18n::screens().clip_word) } else { s.to_owned() });
    match (service, quality) {
        (Some(s), Some(q)) => Some(format!("{s} · {q}")),
        (Some(s), None) => Some(s),
        (None, Some(q)) => Some(q),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use nikgob_view::{AlbumDate, ReleaseDay, TrackId};

    /// A playing track with a quality of its own.
    fn current(quality: Option<&str>, temporary: bool) -> nikgob_view::TrackRow {
        nikgob_view::TrackRow {
            id: TrackId::new(),
            title: "Песня".into(),
            artist: "Кино".into(),
            album: None,
            release_id: None,
            artists: Default::default(),
            disc_no: 1,
            track_no: 1,
            duration: None,
            quality: quality.map(str::to_owned),
            source: None,
            has_local: true, recording_local: false,
            liked: false,
            cover: None,
            clip: false,
            in_library: true,
            temporary,
        }
    }

    /// One frame at `time` running `f`.
    fn at<R>(ctx: &egui::Context, time: f64, f: impl FnOnce(&egui::Context) -> R) -> R {
        let (mut out, mut f) = (None, Some(f));
        ctx.run_ui(egui::RawInput { time: Some(time), ..Default::default() }, |ui| {
            if let Some(f) = f.take() {
                out = Some(f(ui.ctx()));
            }
        })
        .drop_without_applying_deltas();
        out.expect("ran")
    }

    #[test]
    fn the_progress_line_gets_a_frame_every_half_pixel() {
        // A 3.5 minute song on a 600 px bar moves ~2.86 px/s: ~5.7 fps (half a
        // physical pixel per frame), avoiding excessive passive full-window redraws.
        let slow = super::progress_interval(600.0 / 210.0).expect("frames");
        assert!((slow.as_secs_f32() - 210.0 / 1200.0).abs() < 1e-3, "{slow:?}");
        // Fast lines cap at 30 frames a second.
        assert!((super::progress_interval(500.0).unwrap().as_secs_f32() - 1.0 / 30.0).abs() < 1e-4);
        // Barely moving: the 1 s label tick is enough.
        assert!(super::progress_interval(0.3).is_none());
    }

    #[test]
    fn a_new_track_rises_in_and_the_first_is_in_place() {
        let ctx = egui::Context::default();
        crate::Theme::new(crate::ColorScheme::baseline(true), true).install(&ctx);
        let id = egui::Id::new("t");
        assert_eq!(at(&ctx, 1.0, |c| super::enter_k(c, id, 1_u32)), 1.0);
        assert_eq!(at(&ctx, 1.1, |c| super::enter_k(c, id, 1_u32)), 1.0);
        let start = at(&ctx, 1.2, |c| super::enter_k(c, id, 2_u32));
        assert!(start < 0.05, "a new key starts out of place, got {start}");
        let mid = at(&ctx, 1.28, |c| super::enter_k(c, id, 2_u32));
        assert!(mid > start && mid < 1.0, "it rises, got {mid}");
        let end = at(&ctx, 3.0, |c| super::enter_k(c, id, 2_u32));
        assert!((end - 1.0).abs() < 0.01, "it settles in place, got {end}");
    }

    #[test]
    fn a_cover_slot_flows_from_the_old_cover_to_the_new_one() {
        let ctx = egui::Context::default();
        crate::Theme::new(crate::ColorScheme::baseline(true), true).install(&ctx);
        let id = egui::Id::new("slot");
        let size = egui::vec2(48.0, 48.0);
        let swap = |t, uri: Option<&str>| at(&ctx, t, |c| crate::covers::swap(c, id, uri, size));
        let first = swap(1.0, Some("file:///a.jpg"));
        assert!(first.under.is_none() && first.k == 1.0, "the first cover is simply there");
        // No cover next: nothing to wait for, the old one fades out.
        let start = swap(1.1, None);
        assert_eq!(start.under.as_deref(), Some("file:///a.jpg"));
        assert!(start.k < 0.05);
        let mid = swap(1.27, None);
        assert!(mid.under.is_some() && mid.k > 0.3 && mid.k < 0.9, "half way, got {}", mid.k);
        let end = swap(1.6, None);
        assert!(end.under.is_none() && end.k == 1.0, "done, the old cover let go");
    }

    #[test]
    fn a_press_shows_for_a_moment_after_a_quick_click() {
        let ctx = egui::Context::default();
        let id = egui::Id::new("b");
        let shown = |t, down| at(&ctx, t, |c| crate::components::button::press_shown(c, id, down));
        assert!(!shown(1.0, false));
        assert!(shown(1.016, true));
        // Let go a frame later: still shown until the press had its time.
        assert!(shown(1.032, false));
        assert!(shown(1.1, false));
        assert!(!shown(1.2, false));
    }

    #[test]
    fn a_temporary_copy_names_its_service_like_a_stream() {
        use nikgob_view::ViewState;
        // Default hides bitrate (codec only).
        let mut state = ViewState::default();
        state.player.current = Some(current(Some("Opus · 160"), false));
        assert_eq!(super::sound_line(&state).as_deref(), Some("Opus"));
        state.player.current = Some(current(Some("Opus · 160"), true));
        assert_eq!(super::sound_line(&state).as_deref(), Some("YouTube · Opus"));
        state.player.audio_service = Some(nikgob_view::Service::Youtube);
        state.player.audio_quality = Some("Opus ~160 кбит/с".into());
        assert_eq!(super::sound_line(&state).as_deref(), Some("YouTube · Opus"));
        // With show_bitrate enabled, the bitrate stays visible.
        state.prefs.show_bitrate = true;
        assert_eq!(super::sound_line(&state).as_deref(), Some("YouTube · Opus ~160 кбит/с"));
        state.player.audio_service = None;
        state.player.audio_quality = None;
        state.player.current = Some(current(Some("Opus · 160"), false));
        assert_eq!(super::sound_line(&state).as_deref(), Some("Opus · 160"));
    }

    #[test]
    fn album_dates_read_in_russian_as_chosen() {
        let day = Some(ReleaseDay { year: 2026, month: 10, day: Some(23) });
        let month = Some(ReleaseDay { year: 2003, month: 12, day: None });
        let f = super::fmt_album_date;
        assert_eq!(f(day, Some(2026), AlbumDate::Year).as_deref(), Some("2026"));
        assert_eq!(f(day, Some(2026), AlbumDate::MonthYear).as_deref(), Some("Октябрь 2026"));
        assert_eq!(f(day, Some(2026), AlbumDate::Full).as_deref(), Some("23 октября 2026"));
        // Only the month known: the full date is the month and year.
        assert_eq!(f(month, None, AlbumDate::Full).as_deref(), Some("Декабрь 2003"));
        assert_eq!(f(month, None, AlbumDate::Year).as_deref(), Some("2003"));
        // Only the year known: every option is the year.
        for how in [AlbumDate::Year, AlbumDate::MonthYear, AlbumDate::Full] {
            assert_eq!(f(None, Some(1999), how).as_deref(), Some("1999"));
            assert_eq!(f(None, None, how), None);
        }
    }
}
