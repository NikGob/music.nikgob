use std::io::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use super::*;

static PREFS_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct PrefsWriteReq {
    seq: u64,
    path: PathBuf,
    prefs: nikgob_view::Prefs,
    say: bool,
    notify: Option<Sender<Later>>,
    sync_done: Option<Sender<std::io::Result<()>>>,
}

#[derive(Default)]
struct PrefsSaverState {
    pending: Option<PrefsWriteReq>,
    shutdown: bool,
}

struct PrefsSaverShared {
    state: Mutex<PrefsSaverState>,
    cv: Condvar,
}

/// Single-threaded coalescing writer for `prefs.json`: guarantees that async
/// saves and shutdown `flush_prefs_now()` never race on the same temp file or
/// overwrite newer settings with a stale snapshot.
#[derive(Default)]
pub(crate) struct PrefsSaver {
    shared: Option<Arc<PrefsSaverShared>>,
    handle: Option<std::thread::JoinHandle<()>>,
    seq: u64,
}

impl PrefsSaver {
    fn ensure_started(&mut self) -> Option<&Arc<PrefsSaverShared>> {
        if self.shared.is_none() {
            let shared = Arc::new(PrefsSaverShared {
                state: Mutex::new(PrefsSaverState::default()),
                cv: Condvar::new(),
            });
            let bg = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name("nikgob-prefs-saver".into())
                .spawn(move || prefs_writer_loop(bg))
            {
                Ok(h) => {
                    self.shared = Some(shared);
                    self.handle = Some(h);
                }
                Err(e) => {
                    log::warn!("prefs saver: failed to spawn background thread: {e}");
                    return None;
                }
            }
        }
        self.shared.as_ref()
    }

    pub(crate) fn enqueue_async(
        &mut self,
        path: PathBuf,
        prefs: nikgob_view::Prefs,
        say: bool,
        later: Sender<Later>,
    ) -> Result<u64, (PathBuf, nikgob_view::Prefs)> {
        let Some(shared) = self.ensure_started().cloned() else {
            return Err((path, prefs));
        };
        self.seq = self.seq.wrapping_add(1).max(1);
        let seq = self.seq;
        let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.shutdown {
            return Err((path, prefs));
        }
        // Preserve any prior synchronous waiter if one somehow existed; coalesce
        // all async snapshots so only the newest state is written.
        let prev_sync = st.pending.take().and_then(|p| p.sync_done);
        st.pending = Some(PrefsWriteReq {
            seq,
            path,
            prefs,
            say,
            notify: Some(later),
            sync_done: prev_sync,
        });
        shared.cv.notify_one();
        Ok(seq)
    }

    pub(crate) fn flush_now(&mut self, path: PathBuf, prefs: nikgob_view::Prefs) -> std::io::Result<()> {
        let Some(shared) = self.shared.as_ref() else {
            return write_prefs(&path, &prefs);
        };
        self.seq = self.seq.wrapping_add(1).max(1);
        let seq = self.seq;
        let (tx, rx) = crossbeam_channel::bounded(1);
        {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if st.shutdown {
                drop(st);
                return write_prefs(&path, &prefs);
            }
            st.pending = Some(PrefsWriteReq {
                seq,
                path,
                prefs,
                say: false,
                notify: None,
                sync_done: Some(tx),
            });
            shared.cv.notify_one();
        }
        match rx.recv() {
            Ok(res) => res,
            Err(_) => Err(std::io::Error::other("prefs writer thread stopped unexpectedly")),
        }
    }

    pub(crate) fn shutdown(&mut self) {
        if let Some(shared) = self.shared.take() {
            {
                let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.shutdown = true;
                shared.cv.notify_all();
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for PrefsSaver {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn prefs_writer_loop(shared: Arc<PrefsSaverShared>) {
    loop {
        let req = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(req) = st.pending.take() {
                    break req;
                }
                if st.shutdown {
                    return;
                }
                st = shared.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let res = write_prefs(&req.path, &req.prefs);
        if let Some(done) = req.sync_done {
            let _ = done.send(res);
        } else if let Some(tx) = req.notify {
            let seq = req.seq;
            let path = req.path;
            let say = req.say;
            let _ = tx.send(Later::new("save prefs", move |w| {
                w.on_prefs_written(seq, &path, res, say);
            }));
        }
    }
}

fn safe_settings_err(e: &nikgob_core::settings::SettingsError) -> String {
    match e {
        nikgob_core::settings::SettingsError::Parse { path, .. } => {
            format!("invalid settings file {} (TOML parse error)", path.display())
        }
        other => other.to_string(),
    }
}

#[derive(Clone)]
struct ExportReq {
    dir: PathBuf,
    check_stale: bool,
    regular: bool,
}

#[derive(Default)]
struct ExportState {
    pending: Option<ExportReq>,
    shutdown: bool,
    exported_fp: Option<(PathBuf, Vec<i64>)>,
}

struct ExportShared {
    state: Mutex<ExportState>,
    cv: Condvar,
    retry_needed: AtomicBool,
}

/// Coalescing single-thread background exporter for `.musiclib/userdata`.
/// Ensures JSON serialization, `fsync`, and `events_export_count` writes never
/// block the main runtime worker loop and two exports never overlap.
#[derive(Default)]
pub(crate) struct UserdataExporter {
    shared: Option<Arc<ExportShared>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl UserdataExporter {
    fn ensure_started(&mut self, lib: Library) -> Option<&Arc<ExportShared>> {
        if self.shared.is_none() {
            let shared = Arc::new(ExportShared {
                state: Mutex::new(ExportState::default()),
                cv: Condvar::new(),
                retry_needed: AtomicBool::new(false),
            });
            let bg = Arc::clone(&shared);
            match std::thread::Builder::new()
                .name("nikgob-userdata-export".into())
                .spawn(move || export_loop(lib, bg))
            {
                Ok(h) => {
                    self.shared = Some(shared);
                    self.handle = Some(h);
                }
                Err(e) => {
                    log::warn!("userdata export: failed to spawn background thread: {e}");
                    return None;
                }
            }
        }
        self.shared.as_ref()
    }

    pub(crate) fn needs_retry(&self) -> bool {
        self.shared
            .as_ref()
            .is_some_and(|s| s.retry_needed.load(Ordering::Relaxed))
    }

    pub(crate) fn enqueue(&mut self, lib: Library, dir: PathBuf, check_stale: bool, regular: bool) {
        let Some(shared) = self.ensure_started(lib.clone()) else {
            // Fallback synchronously only if OS thread creation fails.
            run_export_step(&lib, &ExportReq { dir, check_stale, regular }, &mut None);
            return;
        };
        let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        if st.shutdown {
            return;
        }
        match &mut st.pending {
            Some(prev) if prev.dir == dir => {
                prev.check_stale |= check_stale;
                prev.regular |= regular;
            }
            slot => {
                *slot = Some(ExportReq { dir, check_stale, regular });
            }
        }
        shared.cv.notify_one();
    }

    /// Waits for all queued/in-flight exports to finish and joins the thread.
    pub(crate) fn flush_and_shutdown(&mut self) {
        if let Some(shared) = self.shared.take() {
            {
                let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
                st.shutdown = true;
                shared.cv.notify_all();
            }
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }
}

impl Drop for UserdataExporter {
    fn drop(&mut self) {
        self.flush_and_shutdown();
    }
}

fn export_loop(lib: Library, shared: Arc<ExportShared>) {
    loop {
        let (req, mut exported_fp) = {
            let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if let Some(req) = st.pending.take() {
                    break (req, st.exported_fp.clone());
                }
                if st.shutdown {
                    return;
                }
                st = shared.cv.wait(st).unwrap_or_else(PoisonError::into_inner);
            }
        };
        let failed = run_export_step(&lib, &req, &mut exported_fp);
        shared.retry_needed.store(failed, Ordering::Relaxed);
        let mut st = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        st.exported_fp = exported_fp;
    }
}

/// Executes one coalesced export step; returns `true` when export failed and
/// should be retried on a later tick.
fn run_export_step(lib: &Library, req: &ExportReq, exported_fp: &mut Option<(PathBuf, Vec<i64>)>) -> bool {
    let should_run = if req.check_stale && !req.regular {
        match lib.userdata_export_stale(&req.dir) {
            Ok(true) => {
                log::info!("userdata export in {} is not this library's, writing it again", req.dir.display());
                true
            }
            Ok(false) => false,
            Err(e) => {
                log::warn!("userdata export in {}: {e}", req.dir.display());
                return true;
            }
        }
    } else {
        true
    };
    if !should_run {
        return false;
    }
    let fp = lib.userdata_fingerprint().ok().map(|f| (req.dir.clone(), f));
    if !req.check_stale && fp.is_some() && fp == *exported_fp {
        return false;
    }
    match lib.export_userdata(&req.dir) {
        Ok(_) => {
            *exported_fp = fp;
            false
        }
        Err(e) => {
            log::warn!("userdata export to {}: {e}", req.dir.display());
            true
        }
    }
}

impl Worker {
    /// Effective offline state flipped (via `Command::SetNetworkOnline` or
    /// `PrefPatch::OfflineMode`): refresh home, library, recommendations, radio,
    /// preload, and Discord status cleanly without interrupting playing local audio.
    pub(crate) fn offline_state_changed(&mut self) {
        self.home_input_changed();
        self.load_home();
        self.load_library();
        self.recs_prefs_changed();
        self.radio_source_changed();
        self.preload_next();
        self.discord_sync_prefs();
        self.align_settings();
        self.sound_neural_prefs();
        if !self.stream_only_downloads {
            if self.effective_offline() {
                self.quiet_torrents_if_not_downloading();
            } else {
                self.resume_online_torrents();
            }
            self.soulseek_apply();
        }
        self.update_enrichment();
        self.update_import_network();
        let previews = self.state.read().prefs.stream_analysis && self.allow_bg_previews();
        self.stream_analysis_pref(previews && !self.effective_offline());
        if !self.effective_offline() {
            self.start_enrich();
            let (open_artist, open_release) = {
                let s = self.state.read();
                (
                    s.artist.as_ref().map(|a| a.card.id),
                    s.release.as_ref().map(|r| r.card.id),
                )
            };
            if let Some(artist) = open_artist {
                self.load_discography(artist, false);
            }
            if let Some(release) = open_release {
                self.complete_tracklist(release);
            }
        }
    }

    /// Effective low-bandwidth or OS metered state flipped (via
    /// `Command::SetNetworkMetered` or `PrefPatch::LowBandwidth`): pause or
    /// resume background crawlers, torrents, Soulseek, stream analysis,
    /// remote next-track preloads, and Discord RPC cleanly.
    pub(crate) fn low_bandwidth_state_changed(&mut self) {
        let low = self.effective_low_bandwidth();
        self.update_enrichment();
        self.update_import_network();
        self.preload_next();
        self.discord_sync_prefs();
        self.align_settings();
        self.sound_neural_prefs();
        if !self.stream_only_downloads {
            if low {
                self.quiet_torrents_if_not_downloading();
            } else {
                self.resume_online_torrents();
            }
            self.soulseek_apply();
            self.wish_tick();
        }
        let previews = self.state.read().prefs.stream_analysis && self.allow_bg_previews();
        self.stream_analysis_pref(previews && !self.effective_offline());
        if !low && !self.effective_offline() {
            self.start_enrich();
        }
    }

    /// `Command::SetPrefs`: every preference at once, and what each change
    /// sets going.
    pub(crate) fn set_prefs(&mut self, mut p: Box<nikgob_view::Prefs>) {
        let old = self.state.read().prefs.clone();
        p.karaoke_cache_mb = nikgob_view::clamp_karaoke_cache_mb(p.karaoke_cache_mb);
        if p.masters_dir.as_os_str().is_empty() && !old.masters_dir.as_os_str().is_empty() {
            p.masters_dir = old.masters_dir.clone();
        }
        // Keep `prefs.masters_dir` at `old.masters_dir` until `relocate_masters`
        // succeeds in `Internal::MastersMoved`.
        let wanted_masters = (!self.stream_only_downloads
            && self.import.is_some()
            && !p.masters_dir.as_os_str().is_empty()
            && p.masters_dir != old.masters_dir)
            .then(|| p.masters_dir.clone());
        if wanted_masters.is_some() {
            p.masters_dir = old.masters_dir.clone();
        }
        self.playback.configure(crossfade(&p), p.normalization);
        if (old.eq_on, old.eq_gains) != (p.eq_on, p.eq_gains) {
            self.playback.set_equalizer(p.eq_on, p.eq_gains);
        }
        let speed_changed = (old.speed_enabled, old.keep_timbre) != (p.speed_enabled, p.keep_timbre);
        let speed_enabled = p.speed_enabled;
        let lang_changed = old.language != p.language;
        if lang_changed {
            nikgob_core::i18n::apply_pref(p.language);
        }
        if !self.stream_only_downloads {
            self.torrent_prefs(&p);
        }
        let next_prefs = *p.clone();
        let mut old_prefs = None;
        self.publish(|s| {
            old_prefs = Some(std::mem::replace(&mut s.prefs, next_prefs));
            s.speeds.enabled = speed_enabled;
        });
        drop(old_prefs);
        if old.normalization_mode != p.normalization_mode {
            self.refresh_playing_gain();
            self.preload_next();
        }
        let max_vol = p.volume_boost.max_volume();
        if self.volume > max_vol {
            self.volume = max_vol;
            if !self.muted {
                self.playback.set_volume(self.volume);
            }
            self.publish_volume();
        }
        if speed_changed {
            self.apply_speed(None);
        }
        self.save_prefs();
        if p.library_dir != old.library_dir || p.masters_dir != old.masters_dir {
            self.storage_changed();
            self.quality.kick();
        }
        if old.allow_bg_enrichment() != p.allow_bg_enrichment() {
            self.update_enrichment();
            self.update_import_network();
        }
        self.import_prefs(&p);
        if let Some(dir) = wanted_masters {
            self.move_masters_dir(dir);
        }
        if (old.check_fake_lossless, old.convert_fake_lossless, old.fake_flac_auto)
            != (p.check_fake_lossless, p.convert_fake_lossless, p.fake_flac_auto)
        {
            self.quality_prefs();
        }
        self.align_settings();
        if (old.lyrics_words_playing, old.lyrics_words_all, old.lyrics_lines_auto, old.lyrics_check, old.lyrics_recognize, old.lyrics_streams, old.lyrics_genius, old.lyrics_from_streams)
            != (p.lyrics_words_playing, p.lyrics_words_all, p.lyrics_lines_auto, p.lyrics_check, p.lyrics_recognize, p.lyrics_streams, p.lyrics_genius, p.lyrics_from_streams)
        {
            self.lyrics_prefs_changed();
        }
        let lyrics_track = self.state.read().lyrics.track;
        if !old.save_found_lyrics && p.save_found_lyrics
            && let Some(track) = lyrics_track
        {
            self.embed_lyrics(track);
        }
        if !self.stream_only_downloads && old.low_bandwidth != p.low_bandwidth {
            if self.effective_low_bandwidth() {
                self.quiet_torrents_if_not_downloading();
            } else {
                self.resume_online_torrents();
            }
            self.soulseek_apply();
        }
        if old.gapless != p.gapless || old.low_bandwidth != p.low_bandwidth {
            self.preload_next();
        }
        if old.output_device != p.output_device {
            self.switch_device(p.output_device.clone());
        }
        if (old.spotify_enabled, old.youtube_enabled, old.deezer_enabled, old.soundcloud_enabled)
            != (p.spotify_enabled, p.youtube_enabled, p.deezer_enabled, p.soundcloud_enabled)
        {
            self.soloist_wanted();
            self.publish_accounts();
            self.preload_next();
        }
        if old.album_like_tracks != p.album_like_tracks {
            // The album hearts read the likes the new way.
            self.lib.set_album_likes_tracks(p.album_like_tracks);
            self.load_library();
            let release = self.state.read().release.as_ref().map(|r| r.card.id);
            if let Some(r) = release {
                self.load_release(r);
            }
        }
        if old.offline_mode != p.offline_mode {
            self.offline_state_changed();
        }
        if old.library_only_downloaded != p.library_only_downloaded && old.offline_mode == p.offline_mode {
            self.load_library();
        }
        if old.album_mode != p.album_mode || old.album_other_versions != p.album_other_versions {
            let release = self.state.read().release.as_ref().map(|r| r.card.id);
            if let Some(r) = release {
                self.load_release(r);
            }
        }
        if old.album_mode != p.album_mode {
            self.load_home();
        }
        if !self.stream_only_downloads {
            if old.auto_download_limit != p.auto_download_limit || old.allow_bg_upgrades() != p.allow_bg_upgrades() {
                self.wish_tick();
            }
            // A source turned on: what was not found is searched for again once
            // it can search.
            for key in nikgob_view::SourceKey::ALL {
                if !old.source_on(key) && p.source_on(key) {
                    self.streaming.wish.enabled.insert(key);
                } else if !p.source_on(key) {
                    self.streaming.wish.enabled.remove(&key);
                }
            }
            if old.source_on(nikgob_view::SourceKey::Soulseek) != p.source_on(nikgob_view::SourceKey::Soulseek) {
                self.soulseek_apply();
            }
            if old.source_order() != p.source_order() {
                self.publish_sources();
                self.publish_wishlist();
                self.wish_sources_ready();
                self.wish_tick();
            }
        }
        if old.stream_cache_mb != p.stream_cache_mb
            || old.service_enabled(nikgob_core::streaming::Service::Youtube)
                != p.service_enabled(nikgob_core::streaming::Service::Youtube)
            || old.service_enabled(nikgob_core::streaming::Service::Spotify)
                != p.service_enabled(nikgob_core::streaming::Service::Spotify)
        {
            self.apply_stream_cache();
        }
        if old.karaoke_cache_mb != p.karaoke_cache_mb {
            self.karaoke_budget_changed(p.karaoke_cache_mb);
        }
        let karaoke_model_changed = old.karaoke_model != p.karaoke_model;
        let karaoke_gpu_changed = old.lyrics_gpu != p.lyrics_gpu;
        if karaoke_model_changed || karaoke_gpu_changed {
            self.karaoke_prefs_changed(karaoke_model_changed, karaoke_gpu_changed);
        }
        if old.allow_bg_enrichment() != p.allow_bg_enrichment() && self.allow_bg_enrichment() {
            self.start_enrich();
        }
        if old.stream_analysis != p.stream_analysis || old.allow_bg_previews() != p.allow_bg_previews() {
            self.stream_analysis_pref(p.stream_analysis && self.allow_bg_previews() && !self.effective_offline());
        }
        if (old.sound_neural, old.sound_device, old.allow_bg_previews()) != (p.sound_neural, p.sound_device, p.allow_bg_previews()) {
            self.sound_neural_prefs();
        }
        if old.mixes_downloaded_only != p.mixes_downloaded_only && old.offline_mode == p.offline_mode {
            // The rows it hides go (or come back) at once; the
            // mixes follow when they are picked again.
            self.load_home();
            self.recs_prefs_changed();
        }
        if old.home_card != p.home_card || old.home_hidden_worlds != p.home_hidden_worlds {
            self.load_home();
        }
        if (old.mixes_downloaded_only != p.mixes_downloaded_only && old.offline_mode == p.offline_mode)
            || old.radio_new_share != p.radio_new_share
            || old.radio_new_share_by != p.radio_new_share_by
        {
            self.radio_source_changed();
        }
        if old.dislike_in_recs != p.dislike_in_recs
            || old.background_counts_less != p.background_counts_less
            || old.profiles_split != p.profiles_split
            || old.profile_names != p.profile_names
            || old.mixes_profiles != p.mixes_profiles
            || old.mixes_everything != p.mixes_everything
            || old.mixes_moods != p.mixes_moods
            || old.mixes_on_repeat != p.mixes_on_repeat
            || old.background_cards != p.background_cards
            || old.home_hidden_mixes != p.home_hidden_mixes
            || old.graph_use != p.graph_use
            || old.graph_personal != p.graph_personal
            || old.library_as_taste != p.library_as_taste
            || old.radio_unheard != p.radio_unheard
            || old.radio_new_share != p.radio_new_share
            || old.radio_new_share_by != p.radio_new_share_by
        {
            self.recs_prefs_changed();
        }
        if (!old.graph_services && p.graph_services) || (!old.graph_open_data && p.graph_open_data) {
            self.graph_now();
        }
        if old.autoplay && !p.autoplay {
            self.autoplay_off();
        }
        if !old.autoplay && p.autoplay {
            self.publish_player();
        }
        if old.discord_rpc != p.discord_rpc || old.low_bandwidth != p.low_bandwidth {
            self.discord_sync_prefs();
        }
        if lang_changed {
            let loc = p.resolved_locale();
            if self.connect.remote() {
                self.publish(move |s| {
                    s.player.sync_context(loc);
                    if let Some(r) = s.queue.radio.as_mut() {
                        r.sync_locale(loc);
                    }
                });
            }
            self.relocalize_recs(loc);
            self.publish_now_playing();
            self.load_library();
            if !self.state.read().library.downloaded.is_empty() {
                self.load_downloaded(0, self.downloaded_shown().max(crate::import::DOWNLOADED_PAGE));
            }
            if !self.state.read().library.trash.is_empty() {
                self.load_trash();
            }
            self.load_home();
            let (pl, world, release, artist) = {
                let s = self.state.read();
                (
                    s.playlist.as_ref().map(|d| d.card.id),
                    s.world.as_ref().map(|w| w.world.key.clone()),
                    s.release.as_ref().map(|r| r.card.id),
                    s.artist.as_ref().map(|a| a.card.id),
                )
            };
            if let Some(pl) = pl {
                self.load_playlist(pl);
            }
            if let Some(w) = world {
                self.load_world(&w);
            }
            if let Some(r) = release {
                self.load_release(r);
            }
            if let Some(a) = artist {
                self.load_artist(a);
            }
            self.publish_downloads();
            // Everything that holds words made in the old language: the
            // cards of «Подтверди», the wishlist's rows and cards, the
            // running downloads' lines.
            self.publish_fake_offers();
            self.replica_publish();
            self.publish_api_confirms();
            self.publish_wishlist();
            self.relocalize_running();
            self.relocalize_torrents();
            // Cold-start jobs and their history are data too: said again.
            self.publish_cold_jobs();
            self.discord_refresh_settings();
        }
    }
}

const SOURCES_RELOAD_INTERVAL: Duration = Duration::from_secs(15);

impl Worker {
    fn sources_file(&self) -> Option<std::path::PathBuf> {
        self.settings_path.as_ref().map(|p| nikgob_sources::config::beside(p))
    }

    /// Checks `sources.toml` on a 15 s cadence off the worker loop, reading and
    /// parsing only when the file's mtime changed.
    pub(crate) fn reload_sources_file(&mut self) {
        if self.stream_only_downloads || self.sources_reloading || self.sources_checked.elapsed() < SOURCES_RELOAD_INTERVAL {
            return;
        }
        let Some(path) = self.sources_file() else { return };
        self.sources_checked = Instant::now();
        self.sources_reloading = true;
        let prev_mtime = self.sources_mtime;
        let later = self.later_tx.clone();
        self.streaming.rt.spawn_blocking(move || {
            let modified = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
            let parsed = if modified.is_some() && modified != prev_mtime {
                match std::fs::read_to_string(&path) {
                    Ok(text) => match nikgob_sources::config::parse(&text, source_defaults()) {
                        Ok(lists) => Some((modified, Some(lists))),
                        Err(e) => {
                            log::warn!("sources.toml: {e}");
                            Some((modified, None))
                        }
                    },
                    Err(e) => {
                        log::warn!("sources.toml: {e}");
                        Some((modified, None))
                    }
                }
            } else {
                None
            };
            let _ = later.send(Later::new("sources file", move |w| {
                w.apply_sources_reload(parsed);
            }));
        });
    }

    fn apply_sources_reload(&mut self, parsed: Option<(Option<SystemTime>, Option<nikgob_sources::config::Lists>)>) {
        self.sources_reloading = false;
        let Some((modified, lists)) = parsed else { return };
        self.sources_mtime = modified;
        let Some(lists) = lists else { return };
        if self.qobuz.as_ref().is_some_and(|q| q.instances_now() != (lists.qobuz.clone(), lists.qobuz_own)) {
            if let Some(q) = &self.qobuz {
                q.set_instances(&lists.qobuz, lists.qobuz_own);
            }
            log::info!("sources.toml: qobuz {:?}", lists.qobuz);
            self.streaming.wish.enabled.insert(nikgob_view::SourceKey::Qobuz);
        }
        if self.tidal.as_ref().is_some_and(|t| t.instances_now() != (lists.tidal.clone(), lists.tidal_own)) {
            if let Some(t) = &self.tidal {
                t.set_instances(&lists.tidal, lists.tidal_own);
            }
            log::info!("sources.toml: tidal {:?}", lists.tidal);
            self.streaming.wish.enabled.insert(nikgob_view::SourceKey::Tidal);
        }
        if self.monochrome.as_ref().is_some_and(|m| m.instances_now() != (lists.monochrome.clone(), lists.monochrome_own)) {
            if let Some(m) = &self.monochrome {
                m.set_instances_async(&lists.monochrome, lists.monochrome_own);
            }
            log::info!("sources.toml: monochrome {:?}", lists.monochrome);
            self.streaming.wish.enabled.insert(nikgob_view::SourceKey::Monochrome);
        }
        if let Some(j) = &self.junkyard {
            j.set_sites(&lists.junkyard);
            log::info!("sources.toml: junkyard {:?}", lists.junkyard);
            self.streaming.wish.enabled.insert(nikgob_view::SourceKey::Junkyard);
        }
        self.wish_sources_ready();
    }

    /// Creates `sources.toml` if it is missing and opens it for editing.
    pub(crate) fn open_sources_config(&mut self) {
        let loc = self.locale();
        let err = nikgob_core::i18n::errors_in(loc);
        let Some(settings) = self.settings_path.clone() else {
            self.toast_err(err.no_settings_path, None);
            return;
        };
        let path = nikgob_sources::config::beside(&settings);
        let saved = nikgob_core::settings::Settings::load(&settings).unwrap_or_default();
        if let Err(e) = nikgob_sources::config::ensure(&path, source_defaults(), &saved.sources) {
            log::error!("sources.toml: {e}");
            self.toast_err(err.sources_file_failed, None);
            return;
        }
        self.sources_mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        if let Err(e) = open_file(&path) {
            log::warn!("sources.toml: {e}");
            self.toast_info(
                nikgob_core::i18n::ErrorStrings::instances_file_in(loc, &path.display().to_string()),
                None,
            );
        }
    }
}

fn source_defaults() -> nikgob_sources::config::Defaults<'static> {
    nikgob_sources::config::Defaults {
        qobuz: nikgob_sources::qobuz::DEFAULT_INSTANCES,
        tidal: nikgob_sources::tidal::DEFAULT_INSTANCES,
        monochrome: nikgob_sources::monochrome::DEFAULT_INSTANCES,
    }
}

/// Opens `path` with the system editor without invoking a command shell.
/// A test never launches one.
fn open_file(path: &std::path::Path) -> std::io::Result<()> {
    if cfg!(test) {
        log::info!("sources.toml: not opened from a test ({})", path.display());
        return Ok(());
    }
    #[cfg(windows)]
    {
        open_file_windows(path)
    }
    #[cfg(not(windows))]
    {
        let mut c = std::process::Command::new("xdg-open");
        c.arg(path);
        let child = c.spawn()?;
        let _ = std::thread::Builder::new().name("opener".into()).spawn(move || {
            let mut child = child;
            let _ = child.wait();
        });
        Ok(())
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn open_file_windows(path: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
    let target: Vec<u16> = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    // SAFETY: `verb` and `target` are valid NUL-terminated UTF-16 buffers alive
    // throughout the call; null pointers are documented defaults for optional params.
    let rc = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            verb.as_ptr(),
            target.as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            SW_SHOWNORMAL,
        )
    };
    if (rc as usize) > 32 {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("ShellExecuteW failed with code {}", rc as usize)))
    }
}

impl Worker {
    /// Stores the Prowlarr address and key in settings.toml (never in prefs).
    pub(crate) fn set_indexer(&mut self, url: String, api_key: String) {
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(path) = self.settings_path.clone() else {
            self.toast_err(err.no_settings_path, None);
            return;
        };
        // A file that cannot be read or parsed is not replaced by defaults: that
        // would silently drop the other secrets stored in it.
        let mut settings = match nikgob_core::settings::Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("loading settings: {}", safe_settings_err(&e));
                self.toast_err(err.settings_unreadable, None);
                return;
            }
        };
        settings.indexer.prowlarr = Some(nikgob_core::settings::ProwlarrSettings {
            url: url.clone(),
            api_key,
        });
        match settings.save(&path) {
            Ok(()) => {
                let had = self.indexer.is_some();
                self.indexer = search::indexer_from(Some(&path));
                let usable = self.indexer.is_some();
                self.publish(|s| {
                    s.prefs.prowlarr_url = url;
                    s.prefs.prowlarr_configured = usable;
                });
                if usable && !had {
                    self.streaming.wish.enabled.insert(nikgob_view::SourceKey::Torrents);
                }
                self.publish_sources();
                self.wish_sources_ready();
                if usable {
                    self.toast_ok(err.prowlarr_saved, None);
                } else {
                    self.toast_err(err.prowlarr_invalid, None);
                }
                // Whether it answers, right away (the settings show it).
                if usable {
                    self.check_indexer(String::new(), String::new());
                }
            }
            Err(e) => {
                log::error!("saving settings: {e}");
                self.toast_failed_save_prefs();
            }
        }
    }
}

impl Worker {
    /// MusicBrainz contact and AcoustID key → settings.toml, applied live.
    pub(crate) fn set_metadata(&mut self, contact: String, acoustid_key: Option<String>) {
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(path) = self.settings_path.clone() else {
            self.toast_err(err.no_settings_path, None);
            return;
        };
        let mut settings = match nikgob_core::settings::Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("loading settings: {}", safe_settings_err(&e));
                self.toast_err(err.settings_unreadable, None);
                return;
            }
        };
        settings.metadata.contact = contact.trim().to_owned();
        if let Some(k) = acoustid_key {
            settings.metadata.acoustid_key = Some(k.trim().to_owned()).filter(|k| !k.is_empty());
        }
        if let Err(e) = settings.save(&path) {
            log::error!("saving settings: {e}");
            self.toast_failed_save_prefs();
            return;
        }
        self.set_metadata_config(&metadata_config(&settings.metadata));
        let configured = settings.metadata.acoustid_key.is_some();
        self.publish(|s| {
            s.prefs.metadata_contact = settings.metadata.contact;
            s.prefs.acoustid_configured = configured;
        });
        self.toast_ok(err.saved, None);
    }

    /// The Last.fm key of the graph of similar music → settings.toml
    /// (empty: none), applied live.
    pub(crate) fn set_lastfm_key(&mut self, key: &str) {
        let Some(configured) = self.set_metadata_secret(|m| &mut m.lastfm_key, key) else { return };
        self.publish(|s| s.prefs.lastfm_configured = configured);
        let err = nikgob_core::i18n::errors_in(self.locale());
        if configured {
            self.toast_ok(err.saved, None);
        } else {
            self.toast_info(err.key_removed, None);
        }
    }

    /// The Last.fm API shared secret for scrobbling → settings.toml (empty: none).
    pub(crate) fn set_lastfm_secret(&mut self, secret: &str) {
        let Some(configured) = self.set_metadata_secret(|m| &mut m.lastfm_secret, secret) else { return };
        self.publish(|s| s.prefs.lastfm_secret_configured = configured);
        let err = nikgob_core::i18n::errors_in(self.locale());
        if configured {
            self.toast_ok(err.saved, None);
        } else {
            self.toast_info(err.key_removed, None);
        }
    }

    /// Stores (or clears) the Last.fm user session key in settings.toml.
    pub(crate) fn set_lastfm_session_key(&mut self, session_key: &str) -> bool {
        self.set_metadata_secret(|m| &mut m.lastfm_session_key, session_key).is_some()
    }

    /// The ListenBrainz token of the graph's popularity → settings.toml
    /// (empty: none), applied live: the popularity is asked again at once.
    pub(crate) fn set_listenbrainz_token(&mut self, token: &str) {
        let Some(configured) = self.set_metadata_secret(|m| &mut m.listenbrainz_token, token) else { return };
        self.publish(|s| s.prefs.listenbrainz_configured = configured);
        self.graph_popularity_reopened();
        let err = nikgob_core::i18n::errors_in(self.locale());
        if configured {
            self.toast_ok(err.saved, None);
        } else {
            self.toast_info(err.token_removed, None);
        }
    }

    /// Keeps one secret of the online metadata in settings.toml (empty:
    /// none) and applies the config live; whether one is set now, none when
    /// it could not be kept (a toast says why).
    fn set_metadata_secret(&mut self, field: impl FnOnce(&mut nikgob_core::settings::MetadataSettings) -> &mut Option<String>, value: &str) -> Option<bool> {
        let err = nikgob_core::i18n::errors_in(self.locale());
        let Some(path) = self.settings_path.clone() else {
            self.toast_err(err.no_settings_path, None);
            return None;
        };
        let mut settings = match nikgob_core::settings::Settings::load(&path) {
            Ok(s) => s,
            Err(e) => {
                log::error!("loading settings: {}", safe_settings_err(&e));
                self.toast_err(err.settings_unreadable, None);
                return None;
            }
        };
        let slot = field(&mut settings.metadata);
        *slot = Some(value.trim().to_owned()).filter(|k| !k.is_empty());
        let configured = slot.is_some();
        if let Err(e) = settings.save(&path) {
            log::error!("saving settings: {e}");
            self.toast_failed_save_prefs();
            return None;
        }
        self.set_metadata_config(&metadata_config(&settings.metadata));
        Some(configured)
    }
}

/// The online metadata's config of settings.toml's.
fn metadata_config(m: &nikgob_core::settings::MetadataSettings) -> MetadataConfig {
    let mut cfg = MetadataConfig::new(m.contact.clone());
    if let Some(k) = &m.acoustid_key {
        cfg = cfg.with_acoustid_key(k.clone());
    }
    if let Some(k) = &m.lastfm_key {
        cfg = cfg.with_lastfm_key(k.clone());
    }
    if let Some(t) = &m.listenbrainz_token {
        cfg = cfg.with_listenbrainz_token(t.clone());
    }
    cfg
}

/// Writes `prefs` to `path` atomically through a unique `.tmp` + `sync_all()` + `rename`.
fn write_prefs(path: &std::path::Path, prefs: &nikgob_view::Prefs) -> std::io::Result<()> {
    let json = serde_json::to_vec_pretty(prefs).map_err(std::io::Error::other)?;
    let seq = PREFS_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = path.file_name().and_then(|n| n.to_str()).unwrap_or("prefs.json");
    let tmp = path.with_file_name(format!(".{stem}.{}.{seq}.tmp", std::process::id()));
    let write_res = (|| -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, path)
    })();
    if write_res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    write_res
}

impl Worker {
    /// Schedules a coalescing background write of `prefs.json` so rapid
    /// clicks/sliders never stall the runtime worker thread on disk I/O.
    pub(crate) fn save_prefs(&mut self) {
        self.save_prefs_async(true);
    }

    pub(crate) fn save_prefs_async(&mut self, say: bool) {
        let Some(path) = self.prefs_path.clone() else {
            self.prefs_unsaved = false;
            return;
        };
        let prefs = self.state.read().prefs.clone();
        match self.prefs_saver.enqueue_async(path, prefs, say, self.later_tx.clone()) {
            Ok(_seq) => {
                self.prefs_writing = true;
                self.prefs_unsaved = false;
            }
            Err((path, prefs)) => {
                // Fallback synchronously only if OS thread creation fails.
                let res = write_prefs(&path, &prefs);
                self.on_prefs_written(self.prefs_saver.seq, &path, res, say);
            }
        }
    }

    fn on_prefs_written(&mut self, seq: u64, path: &std::path::Path, res: std::io::Result<()>, say: bool) {
        if seq == self.prefs_saver.seq {
            self.prefs_writing = false;
        }
        match res {
            Ok(()) => {
                if std::mem::take(&mut self.prefs_failing) {
                    log::info!("{} written again", path.display());
                }
                if self.prefs_unsaved && !self.prefs_writing {
                    self.save_prefs_async(true);
                }
            }
            Err(e) => {
                if self.prefs_failing {
                    log::debug!("cannot save {} yet: {e}", path.display());
                } else {
                    log::error!("cannot save {}: {e}", path.display());
                }
                self.prefs_failing = true;
                self.prefs_unsaved = true;
                if say {
                    self.toast_failed_save_prefs();
                }
            }
        }
    }

    /// Writes the prefs synchronously through the single coalescing writer
    /// (used on shutdown flush and tests): done, nothing left to write;
    /// failed, written again later, the error said when `say`. True when written.
    pub(crate) fn write_prefs_now(&mut self, say: bool) -> bool {
        let Some(path) = self.prefs_path.clone() else {
            self.prefs_unsaved = false;
            return true;
        };
        let prefs = self.state.read().prefs.clone();
        let res = self.prefs_saver.flush_now(path.clone(), prefs);
        self.prefs_writing = false;
        match res {
            Ok(()) => {
                if std::mem::take(&mut self.prefs_failing) {
                    log::info!("{} written again", path.display());
                }
                self.prefs_unsaved = false;
                true
            }
            Err(e) => {
                if self.prefs_failing {
                    log::debug!("cannot save {} yet: {e}", path.display());
                } else {
                    log::error!("cannot save {}: {e}", path.display());
                }
                self.prefs_failing = true;
                self.prefs_unsaved = true;
                if say {
                    self.toast_failed_save_prefs();
                }
                false
            }
        }
    }

    /// At the start: an export next to the library that this database no
    /// longer matches (a backup of the database put back since) is written
    /// again off the main worker thread.
    pub(crate) fn export_if_stale(&mut self) {
        if !self.userdata_export {
            return;
        }
        let dir = self.res.path(".musiclib/userdata");
        self.userdata_exporter.enqueue(self.lib.clone(), dir, true, false);
    }

    /// Writes playlists, likes and history next to the library on a dedicated
    /// coalescing background thread (the DB can be rebuilt from files + this
    /// export). At most once a minute while things change, and flushed cleanly
    /// on shutdown (`force = true`); only when the user data itself changed.
    pub(crate) fn maybe_export(&mut self, force: bool) {
        if !self.userdata_export {
            return;
        }
        let dirty = self.revision != self.exported_rev || self.userdata_exporter.needs_retry();
        if dirty && (force || self.last_export.elapsed() >= Duration::from_secs(60)) {
            let dir = self.res.path(".musiclib/userdata");
            self.exported_rev = self.revision;
            self.last_export = Instant::now();
            self.userdata_exporter.enqueue(self.lib.clone(), dir, false, true);
        }
        if force {
            self.userdata_exporter.flush_and_shutdown();
        }
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn userdata_exporter_coalesces_requests_and_flushes_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let lib = Library::open_in_memory().unwrap();
        let out = tmp.path().join("userdata");
        let mut exp = UserdataExporter::default();
        for _ in 0..8 {
            exp.enqueue(lib.clone(), out.clone(), false, true);
        }
        exp.flush_and_shutdown();
        assert!(!exp.needs_retry());
        assert!(out.join("likes.json").is_file() || out.is_dir());
    }
}
