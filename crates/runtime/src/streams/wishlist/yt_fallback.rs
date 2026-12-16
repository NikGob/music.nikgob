//! The «Копия с YouTube» preference: a wished track that no source has is
//! saved from YouTube Music by itself, quietly. The pipeline calls
//! [`Worker::wish_nothing_found`] only where it concludes «nothing
//! anywhere» and every source that was asked answered — a source that was
//! silent, paused, rate-limited, unconfigured or turned us away leads to
//! [`Worker::wish_later`] (or «источники молчат») instead, never to a save,
//! and so does a torrent probe that failed to fetch or list. The save is
//! the manual one's ([`Worker::wish_save_from_youtube`]) without its toasts
//! (`quiet` on [`WishMsg::Saved`]): a failure just leaves the item «не
//! нашёл», and its «История» line is the same
//! ([`nikgob_core::i18n::status::StoredLine::SavingFromYoutube`]). A music
//! video, an upload or a short is never saved: only a source scored at
//! least [`score::STREAM_YOUTUBE`], or a clip's song counterpart when that
//! is all there is. At most one such save runs at a time; the rest wait in
//! [`WishState::yt_queue`] for the running one to end.

use super::*;
use super::super::resolve::{Found, IsrcSource, ResolveQuery, look_up, miss_key};
use nikgob_core::streaming::{RemoteId, StreamService, StreamTrack, TrackKind};

/// Under this length a video is a short, unless the wished track is about
/// as long (a genuinely short song).
const SHORT_MS: u64 = 60_000;

/// How close to the wished track's length a short video's must be to count
/// as the same song.
const CLOSE_MS: u64 = 10_000;

/// Whether a raw title says the video is a short or a preview («#shorts»,
/// «short», «TV Size», «teaser», «preview», «【MV short】»): the titles the
/// searching strips such words from ([`nikgob_core::clip_title`]), so the
/// raw one is what is checked.
fn marks_short(title: &str) -> bool {
    let low = title.to_lowercase();
    if ["#shorts", "tv size", "teaser", "preview"].iter().any(|m| low.contains(m)) {
        return true;
    }
    low.split(|c: char| !c.is_alphanumeric()).any(|w| w == "short" || w == "shorts")
}

/// Whether a video of the known length `video_ms` may be saved for a track
/// of `track_ms`: under [`SHORT_MS`] only when the track is about as long.
fn duration_fits(video_ms: Option<u64>, track_ms: Option<u64>) -> bool {
    match video_ms {
        Some(v) if v < SHORT_MS => track_ms.is_some_and(|t| t.abs_diff(v) <= CLOSE_MS),
        _ => true,
    }
}

/// Whether the fallback applies to `item` at all: the preference is on, it
/// is a track item that is not a better-copy lookup and is still looking,
/// it has no copy yet, and the YouTube service is on.
fn gate(item: &WishlistItem, pref: bool, has_copy: bool, yt_on: bool) -> bool {
    pref
        && matches!(item.status, WishlistStatus::Searching | WishlistStatus::NoTorrent)
        && item.scope == WishlistScope::Track
        && item.origin != WishlistOrigin::Upgrade
        && item.track_id.is_some()
        && !has_copy
        && yt_on
}

/// The track's best YouTube source, as the manual save takes it: the
/// highest scored one that is available and not trashed. `None` when there
/// is none; the bool tells the best is only a music video (scored below
/// [`score::STREAM_YOUTUBE`]), whose song counterpart is tried instead.
fn best_youtube_source(sources: &[nikgob_core::model::Source]) -> Option<(String, bool)> {
    sources
        .iter()
        .filter(|s| s.kind == SourceKind::Youtube && s.available && s.trashed_at.is_none())
        .max_by_key(|s| s.quality_score)
        .map(|s| (s.locator.clone(), s.quality_score < score::STREAM_YOUTUBE))
}

/// Whether `t` — the video, or a clip's song — may be saved as the copy:
/// not a video the user marked wrong before, not titled a short or a
/// preview, and of a length that fits the wished track.
fn ok_to_save(t: &StreamTrack, track_ms: Option<u64>, refused: &[String]) -> bool {
    !refused.iter().any(|r| *r == t.id.id) && !marks_short(&t.title) && duration_fits(t.duration_ms, track_ms)
}

/// How the fallback obtains the YouTube audio for a wished track: either from
/// an already-attached YouTube source or by resolving it on YouTube Music.
enum YtTarget {
    Locator {
        locator: String,
        clip: bool,
        known: Option<StreamTrack>,
    },
    Resolve {
        query: ResolveQuery,
        deezer: Option<IsrcSource>,
    },
}

/// What trying the fallback for an item did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Fallback {
    /// The save started.
    Started,
    /// Everything is in place but another YouTube-copy save runs: the item
    /// is queued for when it ends.
    Queued,
    /// Not applicable (preference off, not a plain track wish, a copy
    /// exists, YouTube off, no YouTube source, ...).
    No,
}

impl Worker {
    /// What the pipeline does when a search of `id` found nothing
    /// anywhere: with the «Копия с YouTube» preference on and every asked
    /// source answering (`clean`), the YouTube copy is saved by itself —
    /// then without the «ничего не нашлось» toast; else «не нашёл», told as
    /// usual. Only the two conclusions of a search call this.
    pub(super) fn wish_nothing_found(&mut self, id: WishlistId, clean: bool) {
        if clean
            && let Some(item) = self.lib.get_wishlist_item(id).ok().flatten()
            && item.scope == WishlistScope::Album
            && let Some(release) = item.release_id
            && self.album_fallback_to_tracks(id, release, item.origin)
        {
            self.no_torrent(id, false);
            self.wish_tick();
            return;
        }
        if clean {
            match self.yt_fallback_try(id) {
                // The copy is on its way: no «ничего не нашлось» toast.
                Fallback::Started => return,
                // Queued for when the running save ends: not found for now.
                Fallback::Queued => {
                    self.no_torrent(id, false);
                    return;
                }
                Fallback::No => {}
            }
        }
        self.no_torrent(id, true);
    }

    /// Tries to save the item's track from YouTube Music by itself, quietly:
    /// the save runs like the manual one's (its run, its «История» line),
    /// only without toasts.
    pub(super) fn yt_fallback_try(&mut self, id: WishlistId) -> Fallback {
        if !self.background_upgrades() {
            return Fallback::No;
        }
        let pref = self.state.read().prefs.youtube_fallback;
        let Some(item) = self.lib.get_wishlist_item(id).ok().flatten() else { return Fallback::No };
        let has_copy = self.copy_quality(&item).is_some();
        let yt = self.service(Service::Youtube);
        if !gate(&item, pref, has_copy, yt.is_some()) {
            return Fallback::No;
        }
        let Some(yt) = yt else { return Fallback::No };
        let Some(track) = item.track_id else { return Fallback::No };
        let Some(t) = self.lib.get_track(track).ok().flatten() else { return Fallback::No };
        // The raw title of the track: the title the searching uses has the
        // clip words stripped, the raw one does not.
        if marks_short(&t.title) {
            return Fallback::No;
        }
        let track_ms = t.duration_ms.map(u64::from);
        let refused = self.refused_videos();
        let sources = self.lib.sources_of_track(track).unwrap_or_default();
        let target = match best_youtube_source(&sources) {
            Some((locator, clip)) => {
                if refused.iter().any(|r| *r == locator) {
                    return Fallback::No;
                }
                let known = self.streaming.known.get(&RemoteId::new(Service::Youtube, locator.as_str())).cloned();
                YtTarget::Locator { locator, clip, known }
            }
            None => {
                if !self.can_resolve(track) {
                    return Fallback::No;
                }
                let Some((query, deezer)) = self.lookup_of(track) else { return Fallback::No };
                YtTarget::Resolve { query, deezer }
            }
        };
        // At most one such save at a time: the rest wait for it to end.
        if self.yt_save_running() {
            let q = &mut self.streaming.wish.yt_queue;
            if !q.contains(&id) {
                q.push(id);
            }
            return Fallback::Queued;
        }
        let dir = self.save_dir();
        let lib = self.lib.clone();
        let run = self.streaming.wish.runs.reserve();
        let task = self.streaming.spawn(async move {
            let result = match target {
                YtTarget::Locator { locator, clip, known } => {
                    save_yt_copy(&yt, &locator, clip, known, track_ms, &refused, &dir).await
                }
                YtTarget::Resolve { query, deezer } => {
                    resolve_and_save_yt_copy(&yt, query, deezer, &dir, &lib, track).await
                }
            };
            Msg::Wish(WishMsg::Saved { item: id, track, run, quiet: true, result })
        });
        self.set_item(id, |i| {
            i.status = WishlistStatus::Downloading;
            i.note = Some(note_code(WishNote::SavingYoutube));
        });
        self.streaming.wish.from.insert(id, "YouTube".into());
        let title = self.item_title(id);
        self.streaming.wish.runs.start(id, run, title, "YouTube".into(), None, None, Some(task));
        self.publish_wishlist();
        self.publish_running();
        Fallback::Started
    }

    /// Starts the next queued fallback save, if a slot freed now.
    pub(super) fn yt_fallback_next(&mut self) {
        loop {
            let Some(id) = self.streaming.wish.yt_queue.first().copied() else { return };
            match self.yt_fallback_try(id) {
                Fallback::Started => {
                    self.streaming.wish.yt_queue.retain(|q| *q != id);
                    return; // one at a time
                }
                // Still busy: it stays queued.
                Fallback::Queued => return,
                // No longer applicable (a copy came, it was dismissed): drop it.
                Fallback::No => {
                    self.streaming.wish.yt_queue.retain(|q| *q != id);
                }
            }
        }
    }

    /// A save from YouTube runs already (its run, or its file the importer
    /// is taking): the fallback starts at most one at a time.
    fn yt_save_running(&self) -> bool {
        if !self.streaming.wish.saving.is_empty() {
            return true;
        }
        self.lib
            .list_wishlist_by_status(WishlistStatus::Downloading)
            .unwrap_or_default()
            .iter()
            .any(|i| {
                self.streaming.wish.runs.runs(i.id)
                    && self.streaming.wish.from.get(&i.id).is_some_and(|f| f == "YouTube")
            })
    }
}

async fn save_yt_video(
    yt: &Arc<dyn StreamService>,
    video: StreamTrack,
    clip: bool,
    track_ms: Option<u64>,
    refused: &[String],
    dir: &Path,
) -> Result<PathBuf, StreamError> {
    if !ok_to_save(&video, track_ms, refused) {
        return Err(StreamError::Unavailable);
    }
    // A music video or an upload is never saved directly, whatever its
    // stored score says: only a song is.
    let clip = clip || video.kind != TrackKind::Song;
    let save_id = if clip {
        match yt.song_for_video(&video).await? {
            Some(song) if song.kind == TrackKind::Song && ok_to_save(&song, track_ms, refused) => song.id.id,
            _ => return Err(StreamError::Unavailable),
        }
    } else {
        video.id.id.clone()
    };
    yt.save_audio(&save_id, dir).await
}

/// Saves the audio of the track's best YouTube source into `dir`: the
/// video's own data is asked of the service when the app has not seen it
/// yet; when the best source is only a clip — or the video turns out not to
/// be a song whatever its stored score says — its song counterpart is used,
/// and only when found. A video that is a short or a preview, or one the
/// user marked wrong before, is not saved: `Err` then, a quiet skip.
async fn save_yt_copy(
    yt: &Arc<dyn StreamService>,
    locator: &str,
    clip: bool,
    known: Option<StreamTrack>,
    track_ms: Option<u64>,
    refused: &[String],
    dir: &Path,
) -> Result<PathBuf, StreamError> {
    let video = match known {
        Some(v) => v,
        None => yt.track(locator).await?,
    };
    save_yt_video(yt, video, clip, track_ms, refused, dir).await
}

/// Resolves a track with no attached YouTube source on YouTube Music, attaches
/// the found YouTube source (and any Deezer ISRC retrieved along the way) to
/// `lib`, and saves its audio if it satisfies the fallback checks.
async fn resolve_and_save_yt_copy(
    yt: &Arc<dyn StreamService>,
    query: ResolveQuery,
    deezer: Option<IsrcSource>,
    dir: &Path,
    lib: &nikgob_library::Library,
    track: TrackId,
) -> Result<PathBuf, StreamError> {
    let track_ms = query.duration_ms;
    let refused = query.exclude.clone();
    let (found, filled) = look_up(Arc::clone(yt), query, deezer).await;
    if let Some(full) = &filled
        && full.isrc.is_some()
        && let Err(e) = lib.attach_stream_source(track, full)
    {
        log::warn!("keeping the ISRC of {track}: {e}");
    }
    match found {
        Found::Hit(hit) => {
            if let Err(e) = lib.attach_stream_source(track, &hit) {
                log::warn!("attaching the YouTube copy of {track}: {e}");
            }
            save_yt_video(yt, hit, false, track_ms, &refused, dir).await
        }
        Found::Miss => {
            let _ = lib.cache_put(&miss_key(track, Service::Youtube), nikgob_library::now_ms(), "");
            Err(StreamError::Unavailable)
        }
        Found::Limited(retry_after) => Err(StreamError::RateLimited { retry_after }),
        Found::Failed => Err(StreamError::Unavailable),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::model::Codec;
    use nikgob_core::streaming::FakeService;

    fn temp_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("nikgob-yt-fallback-{name}-{}", nikgob_library::now_ms()))
    }

    fn item(scope: WishlistScope, origin: WishlistOrigin) -> WishlistItem {
        let mut i = WishlistItem::new(WishlistStatus::Searching, 1);
        i.scope = scope;
        i.origin = origin;
        i.track_id = Some(TrackId::new());
        i
    }

    /// The fallback runs only for a plain track wish on a genuine miss:
    /// the preference on, no copy yet, YouTube on.
    #[test]
    fn the_fallback_runs_only_for_a_plain_track_miss() {
        let ok = item(WishlistScope::Track, WishlistOrigin::Like);
        assert!(gate(&ok, true, false, true));
        assert!(!gate(&ok, false, false, true), "the preference is off");
        assert!(!gate(&item(WishlistScope::Track, WishlistOrigin::Upgrade), true, false, true), "a better copy");
        assert!(!gate(&item(WishlistScope::Album, WishlistOrigin::Like), true, false, true), "an album item");
        let mut gone = ok.clone();
        gone.status = WishlistStatus::Dismissed;
        assert!(!gate(&gone, true, false, true), "dismissed meanwhile");
        let mut no_track = ok.clone();
        no_track.track_id = None;
        assert!(!gate(&no_track, true, false, true), "no track");
        assert!(!gate(&ok, true, true, true), "it has a copy already");
        assert!(!gate(&ok, true, false, false), "the YouTube service is off");
    }

    /// A raw title that says a short or a preview is not saved; a word only
    /// inside another word is not one.
    #[test]
    fn a_short_or_preview_title_marks_the_video() {
        assert!(marks_short("Song #shorts"));
        assert!(marks_short("Song (Short)"));
        assert!(marks_short("Song 【MV short】"));
        assert!(marks_short("Song TV Size"));
        assert!(marks_short("Song - teaser"));
        assert!(marks_short("Preview of Song"));
        assert!(!marks_short("Shortage"));
        assert!(!marks_short("Группа крови"));
        assert!(!marks_short("Song (Official Video)"));
    }

    /// A video under a minute is saved only for a track about as short.
    #[test]
    fn a_short_video_fits_only_a_short_track() {
        assert!(duration_fits(Some(240_000), Some(245_000)));
        assert!(duration_fits(Some(45_000), Some(50_000)), "the track is as short");
        assert!(!duration_fits(Some(45_000), Some(240_000)));
        assert!(!duration_fits(Some(45_000), None), "the track's length unknown");
        assert!(duration_fits(None, Some(240_000)), "the video's length unknown");
    }

    fn yt_source(track: TrackId, score: i32, locator: &str) -> nikgob_core::model::Source {
        let mut s = nikgob_core::model::Source::new(track, SourceKind::Youtube, locator, Codec::Opus);
        s.quality_score = score;
        s
    }

    /// The best available YouTube source is the one taken; a clip only tells
    /// its song is to be asked.
    #[test]
    fn the_best_available_youtube_source_is_taken() {
        let t = TrackId::new();
        let mut trashed = yt_source(t, score::STREAM_YOUTUBE, "gone");
        trashed.trashed_at = Some(1);
        let mut down = yt_source(t, score::STREAM_YOUTUBE, "down");
        down.available = false;
        let local = nikgob_core::model::Source::new(t, SourceKind::LocalFile, "/x.flac", Codec::Flac);
        let clip = yt_source(t, score::STREAM_YOUTUBE_CLIP, "clip");
        let song = yt_source(t, score::STREAM_YOUTUBE, "song");
        assert_eq!(best_youtube_source(&[trashed, down, local.clone(), clip.clone(), song]), Some(("song".to_string(), false)));
        assert_eq!(best_youtube_source(&[clip]), Some(("clip".to_string(), true)), "a clip only: its song is asked");
        assert_eq!(best_youtube_source(&[local]), None, "no YouTube source");
        assert_eq!(best_youtube_source(&[]), None);
    }

    #[tokio::test]
    async fn a_song_source_is_saved_by_itself() {
        let yt: Arc<dyn StreamService> = Arc::new(FakeService::youtube().with_song("s", "Song", "Artist", "Album", 240));
        let dir = temp_dir("song");
        let path = save_yt_copy(&yt, "yt-x-s", false, None, Some(240_000), &[], &dir).await.unwrap();
        assert!(path.ends_with("yt-x-s.wav"), "{path:?}");
        assert!(std::fs::metadata(&path).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A clip is saved only as its song counterpart; a clip without one is
    /// skipped.
    #[tokio::test]
    async fn a_clip_is_saved_only_as_its_song() {
        let yt: Arc<dyn StreamService> = Arc::new(
            FakeService::youtube()
                .with_song("s", "Song", "Artist", "Album", 240)
                .with_video("v", "Artist - Song (Official Video)", "Artist", 245, Some("yt-x-s"))
                .with_video("v2", "Artist - Other (Official Video)", "Artist", 200, None),
        );
        let dir = temp_dir("clip");
        let path = save_yt_copy(&yt, "yt-video-v", true, None, Some(240_000), &[], &dir).await.unwrap();
        assert!(path.ends_with("yt-x-s.wav"), "the song, not the video: {path:?}");
        assert!(save_yt_copy(&yt, "yt-video-v2", true, None, Some(200_000), &[], &dir).await.is_err(), "no counterpart");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A video that is not a song whatever its stored score says (an
    /// upload, a video) is saved only as its song counterpart, never
    /// directly.
    #[tokio::test]
    async fn a_non_song_video_is_saved_only_as_its_song() {
        let yt: Arc<dyn StreamService> = Arc::new(
            FakeService::youtube()
                .with_song("s", "Song", "Artist", "Album", 240)
                .with_video("v", "Artist - Song (Official Video)", "Artist", 245, Some("yt-x-s")),
        );
        let mut upload = yt.track("yt-video-v").await.unwrap();
        upload.kind = TrackKind::Upload;
        let dir = temp_dir("upload");
        // Scored as a song (clip = false) but an upload: its song is saved.
        let path = save_yt_copy(&yt, "yt-video-v", false, Some(upload), Some(240_000), &[], &dir).await.unwrap();
        assert!(path.ends_with("yt-x-s.wav"), "the song, not the upload: {path:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A short or preview video, a too-short one for a full-length track,
    /// and a video the user marked wrong before are not saved.
    #[tokio::test]
    async fn a_short_preview_or_refused_video_is_not_saved() {
        let yt: Arc<dyn StreamService> = Arc::new(
            FakeService::youtube()
                .with_song("s", "Song", "Artist", "Album", 240)
                .with_video("sh", "Artist - Song #shorts", "Artist", 30, Some("yt-x-s")),
        );
        let yt2: Arc<dyn StreamService> = Arc::new(FakeService::youtube().with_song("t", "Tiny", "Artist", "Album", 45));
        let dir = temp_dir("skip");
        assert!(save_yt_copy(&yt, "yt-video-sh", true, None, Some(240_000), &[], &dir).await.is_err(), "#shorts in the title");
        assert!(save_yt_copy(&yt2, "yt-x-t", false, None, Some(240_000), &[], &dir).await.is_err(), "under a minute for a full-length track");
        let path = save_yt_copy(&yt2, "yt-x-t", false, None, Some(50_000), &[], &dir).await.unwrap();
        assert!(path.ends_with("yt-x-t.wav"), "the track is as short: {path:?}");
        assert!(save_yt_copy(&yt2, "yt-x-t", false, None, Some(240_000), &["yt-x-t".to_owned()], &dir).await.is_err(), "marked wrong before");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A track with no YouTube source attached yet is resolved on YouTube
    /// Music, attached to the library, and saved; a miss records the lookup
    /// miss cache cleanly.
    #[tokio::test]
    async fn track_without_youtube_source_resolves_and_saves() {
        let lib = nikgob_library::Library::open_in_memory().unwrap();
        let mut sp = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-only-1"), "Feel Good Inc.");
        sp.artists = vec![nikgob_core::streaming::ArtistRef::new(None, "Gorillaz")];
        sp.duration_ms = Some(222_000);
        let track = lib.upsert_stream_track(&sp).unwrap();
        assert!(best_youtube_source(&lib.sources_of_track(track).unwrap()).is_none());

        let yt: Arc<dyn StreamService> =
            Arc::new(FakeService::youtube().with_song("fg", "Feel Good Inc.", "Gorillaz", "Demon Days", 222));
        let query = ResolveQuery {
            title: "Feel Good Inc.".into(),
            artist: "Gorillaz".into(),
            duration_ms: Some(222_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: vec!["Gorillaz".into()],
            album: Some("Demon Days".into()),
        };
        let dir = tempfile::tempdir().unwrap();
        let path = resolve_and_save_yt_copy(&yt, query, None, dir.path(), &lib, track).await.unwrap();
        assert!(path.ends_with("yt-x-fg.wav"), "{path:?}");
        assert!(path.is_file());
        let attached = lib.sources_of_track(track).unwrap();
        assert_eq!(best_youtube_source(&attached), Some(("yt-x-fg".to_owned(), false)));

        // A track YouTube does not have records the miss cache cleanly.
        let mut missing_sp = StreamTrack::new(RemoteId::new(Service::Spotify, "sp-only-2"), "Unlisted Track");
        missing_sp.artists = vec![nikgob_core::streaming::ArtistRef::new(None, "Unknown Artist")];
        missing_sp.duration_ms = Some(180_000);
        let missing_track = lib.upsert_stream_track(&missing_sp).unwrap();
        let miss_query = ResolveQuery {
            title: "Unlisted Track".into(),
            artist: "Unknown Artist".into(),
            duration_ms: Some(180_000),
            isrc: None,
            exclude: Vec::new(),
            aliases: vec!["Unknown Artist".into()],
            album: None,
        };
        let err = resolve_and_save_yt_copy(&yt, miss_query, None, dir.path(), &lib, missing_track).await.unwrap_err();
        assert!(matches!(err, StreamError::Unavailable), "{err:?}");
        assert!(lib.cache_get(&miss_key(missing_track, Service::Youtube)).unwrap().is_some());
    }
}
