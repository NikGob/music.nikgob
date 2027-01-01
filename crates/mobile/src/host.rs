//! The running phone player shared by `nikgob-phone` (PC) and the native
//! Android library (`nikgob-android`): its library, prefs, audio engine,
//! runtime (without heavy background analysis passes), local API, home-network
//! mesh (as a [`MeshKind::Phone`]), web cover cache and OS media-notice
//! publisher.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Instant;

use nikgob_core::i18n::mobile_in;
use nikgob_core::streaming::StreamService;
use nikgob_runtime::{NullPlayback, Playback, Runtime, RuntimeConfig, RuntimeHandle, RuntimeOptions, StreamSchedule};
use nikgob_view::{Command, MeshKind, Prefs, ViewState};

use crate::bridge::{MediaNotice, NoticeTracker, PlayerSnapshot, RuntimeDispatch, SystemBridge};

pub use nikgob_mesh::SocketBinder;

/// Registers a platform socket binder for both home-network mesh UDP sockets
/// and non-loopback LAN API TCP listeners (e.g. Android physical Wi-Fi binding
/// while a VPN is active).
pub fn set_socket_binder(binder: SocketBinder) {
    nikgob_mesh::set_socket_binder(Arc::clone(&binder));
    nikgob_api::set_socket_binder(binder);
}

/// Re-invokes the registered socket binder on both open mesh UDP sockets and
/// any active non-loopback API TCP listener.
pub fn rebind_sockets() {
    nikgob_mesh::rebind_sockets();
    nikgob_api::rebind_sockets();
}
pub use nikgob_runtime::{WebLogin, WebLoginError};
pub use nikgob_core::streaming::Service;
pub use nikgob_view::InstallUpdateRequest;

/// Callback invoked whenever the OS media session (notification / lock screen /
/// Bluetooth AVRCP) should be updated. Runs on a dedicated background thread
/// so track advances keep updating even when the screen is off.
pub type NoticeSink = Arc<dyn Fn(&MediaNotice) + Send + Sync>;

/// Optional callback invoked right after the library DB opens, before the
/// runtime starts (used by `nikgob-phone --demo` to seed sample albums).
pub type LibrarySeed = Box<dyn FnOnce(&nikgob_library::Library, &Path) + Send>;

/// How a phone player is configured to start.
pub struct PhoneConfig {
    /// Persistent data directory for the library, preferences, service accounts and mesh keys.
    pub data_dir: PathBuf,
    /// Cache directory. Defaults to `<data_dir>/cache`.
    pub cache_dir: Option<PathBuf>,
    /// Where local music files live; defaults to `<data_dir>/Music`.
    pub music_dir: Option<PathBuf>,
    /// Friendly name shown to the owner's other devices on the mesh
    /// (e.g. Android `Build.MODEL` or `--name`).
    pub device_name: Option<String>,
    /// Join the owner's home-network mesh as a phone.
    pub enable_mesh: bool,
    /// Run the local in-process API (required for mesh tunneling).
    pub enable_api: bool,
    /// Disable online lyrics, cover and metadata lookups.
    pub offline: bool,
    /// Start with `ViewState::network_offline = true` (e.g., OS reports no
    /// internet at launch) without permanently disabling online lookups once
    /// connectivity returns.
    pub network_offline: bool,
    /// Start with `ViewState::network_metered = true` (e.g., OS reports a
    /// cellular or metered network at launch) so background crawlers and bulk
    /// replication stay paused until unmetered connectivity returns.
    pub network_metered: bool,
    /// Run without opening an audio output device (headless / screenshot runs).
    pub no_audio: bool,
    /// Launch Spotify PKCE in the platform browser. Returns false if unavailable.
    pub spotify_browser: Option<fn(&str) -> bool>,
    /// Override streaming services (None = all four real services).
    pub streams: Option<Vec<Arc<dyn StreamService>>>,
    /// Optional one-shot hook to populate an empty library before startup.
    pub seed_library: Option<LibrarySeed>,
}

impl PhoneConfig {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            cache_dir: None,
            music_dir: None,
            device_name: None,
            enable_mesh: true,
            enable_api: true,
            offline: false,
            network_offline: false,
            network_metered: false,
            no_audio: false,
            spotify_browser: None,
            streams: None,
            seed_library: None,
        }
    }
}

struct Paths {
    data: PathBuf,
    cache: PathBuf,
    db: PathBuf,
    prefs: PathBuf,
    settings: PathBuf,
    music: PathBuf,
    covers_cache: PathBuf,
}

impl Paths {
    fn of(data: PathBuf, cache_override: Option<PathBuf>, music_override: Option<PathBuf>) -> Self {
        let cache = cache_override
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| data.join("cache"));
        let music = music_override.unwrap_or_else(|| data.join("Music"));
        Self {
            db: data.join("library.sqlite"),
            prefs: data.join("prefs.json"),
            settings: data.join("settings.toml"),
            covers_cache: cache.join("covers"),
            cache,
            music,
            data,
        }
    }
}

struct HandleDispatch(RuntimeHandle);

impl RuntimeDispatch for HandleDispatch {
    fn snapshot(&self) -> PlayerSnapshot {
        let state = self.0.state();
        PlayerSnapshot::from_view(&state)
    }

    fn send_all(&self, commands: Vec<Command>) {
        self.0.send_all(commands);
    }
}

#[derive(Default)]
struct NoticeState {
    seq: u64,
    force: bool,
    stop: bool,
    sink: Option<NoticeSink>,
}

struct NoticeSignal {
    state: Mutex<NoticeState>,
    cv: Condvar,
}

impl NoticeSignal {
    fn new() -> Self {
        Self { state: Mutex::new(NoticeState::default()), cv: Condvar::new() }
    }

    fn bump(&self) {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.seq = g.seq.wrapping_add(1);
        self.cv.notify_one();
    }

    fn set_sink(&self, sink: Option<NoticeSink>) {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.sink = sink;
        g.force = true;
        g.seq = g.seq.wrapping_add(1);
        self.cv.notify_one();
    }

    fn republish(&self) {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.force = true;
        g.seq = g.seq.wrapping_add(1);
        self.cv.notify_one();
    }

    fn stop(&self) {
        let mut g = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        g.stop = true;
        self.cv.notify_all();
    }
}

/// The running phone player and its background services.
pub struct PhoneHost {
    pub runtime: Runtime,
    pub library: nikgob_library::Library,
    pub bridge: Arc<SystemBridge>,
    pub analyzer: Option<nikgob_playback::AnalyzerSlot>,
    /// The active UI context, updated whenever a window / Android surface binds.
    pub window: Arc<Mutex<Option<egui::Context>>>,
    pub covers_cache_dir: PathBuf,
    offline: Arc<AtomicBool>,
    metered: Arc<AtomicBool>,
    covers_offline: Arc<AtomicBool>,
    api: Mutex<Option<nikgob_api::ApiHandle>>,
    mesh: Mutex<Option<nikgob_mesh::MeshHandle>>,
    notice: Arc<NoticeSignal>,
    notice_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl PhoneHost {
    pub fn start(mut cfg: PhoneConfig) -> Result<Self, String> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        let paths = Paths::of(cfg.data_dir, cfg.cache_dir, cfg.music_dir);
        for dir in [&paths.data, &paths.cache, &paths.music] {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        if paths.cache != paths.data.join("cache") {
            migrate_legacy_caches(&paths.data, &paths.cache);
        }
        log::info!("phone data in {}", paths.data.display());

        let library = nikgob_library::Library::open(&paths.db)
            .map_err(|e| format!("cannot open the library at {}: {e}", paths.db.display()))?;
        if let Some(seed) = cfg.seed_library.take()
            && library.count_tracks(nikgob_library::TrackFilter::All).unwrap_or(0) == 0
        {
            seed(&library, &paths.music);
        }

        let settings = nikgob_core::settings::Settings::load(&paths.settings).unwrap_or_else(|e| {
            log::info!("{e}; using defaults");
            nikgob_core::settings::Settings::default()
        });
        let mut prefs = read_prefs(&paths.prefs);
        prefs.spotify_personal_app = settings.streaming.spotify_client_id.is_some();
        prefs.library_dir = paths.music.clone();
        if prefs.inbox_dir.as_os_str().is_empty() {
            prefs.inbox_dir = paths.data.join("Inbox");
        }
        if prefs.masters_dir.as_os_str().is_empty() {
            prefs.masters_dir = paths.music.join(".musiclib").join("masters");
        }
        prefs.output_devices = nikgob_audio::output_device_names().unwrap_or_default();

        let streams = cfg.streams.unwrap_or_else(|| {
            real_streams_with(
                &paths.data,
                &paths.cache,
                settings.streaming.spotify_client_id.clone(),
                cfg.spotify_browser,
            )
        });
        prefs.first_run = first_run_at_start(&prefs, &library, &streams, &settings.streaming);
        let (backend, links): (Box<dyn Playback>, _) = if cfg.no_audio {
            (Box::new(NullPlayback), None)
        } else {
            let device = prefs.output_device.clone().filter(|d| prefs.output_devices.contains(d));
            match nikgob_playback::Engine::start(device, streams.clone(), nikgob_playback::LivePlayers::default()) {
                Ok((engine, links)) => (Box::new(engine), Some(links)),
                Err(e) => {
                    log::error!("the audio engine did not start: {e}");
                    (Box::new(nikgob_runtime::NoAudio), None)
                }
            }
        };

        let window: Arc<Mutex<Option<egui::Context>>> = Arc::new(Mutex::new(None));
        let api_wake = nikgob_api::Wake::new();
        let notice = Arc::new(NoticeSignal::new());
        let repaint_only: Arc<dyn Fn() + Send + Sync> = {
            let w = Arc::clone(&window);
            Arc::new(move || {
                if let Some(ctx) = w.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    ctx.request_repaint();
                }
            })
        };
        let wake = {
            let w = Arc::clone(&window);
            let a = api_wake.clone();
            let n = Arc::clone(&notice);
            move || {
                if let Some(ctx) = w.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    ctx.request_repaint();
                }
                a.wake();
                n.bump();
            }
        };

        let import = import_setup(&paths, &prefs, &settings, cfg.offline);
        let phone_loc = prefs.resolved_locale();
        let runtime = Runtime::start_with(
            RuntimeConfig {
                library: library.clone(),
                library_dir: prefs.library_dir.clone(),
                prefs,
                prefs_path: Some(paths.prefs.clone()),
                settings_path: Some(paths.settings.clone()),
                import: Some(import),
                streams,
            },
            backend,
            Arc::new(wake),
            StreamSchedule::default(),
            RuntimeOptions {
                // Heavy sound analysis, alignment and file integrity scans come
                // pre-computed from the desktop or Raspberry Pi over mesh.
                background_compute: false,
                userdata_export: false,
                initial_network_offline: cfg.network_offline,
                initial_network_metered: cfg.network_metered,
                // Mobile downloads directly from Spotify/YouTube streams without
                // FLAC/Qobuz/Tidal/Soulseek/Torrent acquisition or local masters.
                stream_only_downloads: true,
                data_dir: Some(paths.data.clone()),
                cache_dir: Some(paths.cache.clone()),
                log_dir: Some(paths.data.join("logs")),
                ..RuntimeOptions::default()
            },
        );
        if let Some(l) = &links {
            l.connect(runtime.playback_sender());
        }

        let bridge = Arc::new(SystemBridge::new());
        bridge.set_wake(Arc::clone(&repaint_only));
        bridge.attach_runtime(Arc::new(HandleDispatch(runtime.handle())));

        let api = if cfg.enable_api {
            match nikgob_api::start(nikgob_api::ApiContext {
                runtime: runtime.handle(),
                library: library.clone(),
                wake: api_wake.clone(),
                media_roots: vec![paths.covers_cache.clone()],
            }) {
                Ok(a) => Some(a),
                Err(e) => {
                    log::error!("the API did not start: {e}");
                    None
                }
            }
        } else {
            None
        };

        let mesh = if cfg.enable_mesh {
            let ctx = nikgob_mesh::MeshContext {
                data_dir: paths.data.clone(),
                device_name: cfg
                    .device_name
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| mobile_in(phone_loc).phone_device_name.to_owned()),
                kind: MeshKind::Phone,
                runtime: runtime.handle(),
                api: api.as_ref().map(nikgob_api::ApiHandle::local),
                wake: api_wake,
                version: env!("CARGO_PKG_VERSION").to_owned(),
                headless: false,
                library: Some(library.clone()),
            };
            match nikgob_mesh::start(ctx) {
                Ok(m) => Some(m),
                Err(e) => {
                    log::error!("the mesh did not start: {e}");
                    None
                }
            }
        } else {
            None
        };

        let offline = Arc::new(AtomicBool::new(cfg.network_offline));
        let metered = Arc::new(AtomicBool::new(cfg.network_metered));
        let covers_offline = Arc::new(AtomicBool::new({
            let s = runtime.state();
            covers_offline_for(cfg.offline, &s)
        }));
        let notice_thread = spawn_notice_watcher(
            runtime.handle(),
            Arc::clone(&notice),
            paths.covers_cache.clone(),
            Arc::clone(&covers_offline),
            Arc::clone(&repaint_only),
            cfg.offline,
        );

        Ok(Self {
            runtime,
            library,
            bridge,
            analyzer: links.map(|l| l.analyzer),
            window,
            covers_cache_dir: paths.covers_cache,
            offline,
            metered,
            covers_offline,
            api: Mutex::new(api),
            mesh: Mutex::new(mesh),
            notice,
            notice_thread: Mutex::new(notice_thread),
        })
    }

    /// Installs fonts, icons, streaming cover loader and initial theme on `ctx`
    /// and connects runtime wakes to it. Safe to call again when Android
    /// recreates an Activity surface over the same running player.
    pub fn install_ui(&self, ctx: &egui::Context) {
        crate::fonts::install(ctx);
        nikgob_md3e::icons::install(ctx);
        nikgob_md3e::covers::install(ctx);
        nikgob_md3e::covers::set_budget(ctx, cover_texture_budget());
        let w = Arc::clone(&self.window);
        let n = Arc::clone(&self.notice);
        crate::web_images::WebImages::install(
            ctx,
            self.covers_cache_dir.clone(),
            Arc::new(move || {
                if let Some(c) = w.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                    c.request_repaint();
                }
            }),
            Arc::clone(&self.covers_offline),
            Some(Arc::new(move || n.bump())),
        );
        nikgob_md3e::Theme::new(nikgob_md3e::ColorScheme::baseline(true), true).install(ctx);
        *self.window.lock().unwrap_or_else(PoisonError::into_inner) = Some(ctx.clone());
        self.set_backgrounded(false);
    }

    /// Tells the Mesh service whether the app UI is backgrounded so LAN
    /// discovery and polling throttle while minimized, not only on detach.
    pub fn set_backgrounded(&self, backgrounded: bool) {
        if let Some(m) = self.mesh.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            m.set_backgrounded(backgrounded);
        }
    }

    /// Releases transient UI, library and thread-local allocations after an
    /// Android memory trim notification.
    ///
    /// When `ctx` is `None` (e.g. an OS trim callback while backgrounded and
    /// `eframe` is not rendering frames), falls back to the stored UI context
    /// so cover textures and `WebImages` bytes are released immediately.
    pub fn trim_memory(&self, ctx: Option<&egui::Context>) {
        let stored = if ctx.is_none() {
            self.window.lock().unwrap_or_else(PoisonError::into_inner).clone()
        } else {
            None
        };
        if let Some(ctx) = ctx.or(stored.as_ref()) {
            nikgob_md3e::covers::trim_to_current(ctx);
            for loader in ctx.loaders().bytes.lock().iter() {
                loader.forget_all();
            }
        }
        self.library.shrink_memory();
        nikgob_runtime::release_thread_memory();
    }

    /// Detaches the UI context when a surface is destroyed while background
    /// playback stays alive.
    pub fn detach_ui(&self) {
        let prev_ctx = self.window.lock().unwrap_or_else(PoisonError::into_inner).take();
        crate::fonts::detach();
        self.trim_memory(prev_ctx.as_ref());
        self.set_backgrounded(true);
    }

    /// Updates platform internet connectivity state: stops web-cover HTTP
    /// fetches while offline, informs the runtime, and wakes the UI/media
    /// notice publisher when connectivity returns.
    pub fn set_network_online(&self, online: bool) {
        let was_offline = self.offline.swap(!online, Ordering::AcqRel);
        if !online {
            self.covers_offline.store(true, Ordering::Release);
        }
        self.runtime.send(Command::SetNetworkOnline(online));
        if was_offline && online {
            if let Some(c) = self.window.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                c.request_repaint();
            }
            self.notice.republish();
        }
    }

    /// Updates whether the active network is metered (cellular / hotspot) so
    /// the runtime and mesh can throttle background work and bulk replication.
    pub fn set_network_metered(&self, metered: bool) {
        self.metered.store(metered, Ordering::Release);
        self.runtime.send(Command::SetNetworkMetered(metered));
    }

    /// Updates both online and metered network flags together.
    pub fn set_network_state(&self, online: bool, metered: bool) {
        self.set_network_online(online);
        self.set_network_metered(metered);
    }

    /// Registers an interactive sign-in window handler (for example Android's
    /// in-app WebView for YouTube Music Google sign-in).
    pub fn set_web_login(&self, service: Service, login: Arc<dyn WebLogin>) {
        self.runtime.set_web_login(service, login);
    }

    /// Registers a sink receiving deduplicated [`MediaNotice`] updates whenever
    /// playback state, metadata, artwork or seek position changes — including
    /// while the UI surface is suspended in the background.
    pub fn set_notice_sink(&self, sink: Option<NoticeSink>) {
        self.notice.set_sink(sink);
    }

    /// Forces the current [`MediaNotice`] to be re-emitted (e.g. when Android
    /// binds or restarts its foreground media service).
    pub fn republish_notice(&self) {
        self.notice.republish();
    }

    /// Stops the notice watcher, mesh, API and player runtime (saving session
    /// and prefs cleanly).
    pub fn shutdown(&self) {
        self.notice.stop();
        if let Some(t) = self.notice_thread.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = t.join();
        }
        if let Some(m) = self.mesh.lock().unwrap_or_else(PoisonError::into_inner).take() {
            m.stop();
        }
        if let Some(a) = self.api.lock().unwrap_or_else(PoisonError::into_inner).take() {
            a.stop();
        }
        self.runtime.shutdown();
    }

    /// Live bass energy for the currently playing track.
    ///
    /// Mobile UI effects only consume bass energy, so this runs the bass-only
    /// analyzer pass and returns an empty `Vec` (zero allocation per frame).
    /// Call [`Self::levels_into`] when full spectrum bands are needed.
    pub fn levels(&self) -> (f32, Vec<f32>) {
        let Some(slot) = &self.analyzer else { return (0.0, Vec::new()) };
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_mut() {
            Some(a) => {
                a.update_bass_only();
                (a.bass_energy(), Vec::new())
            }
            None => (0.0, Vec::new()),
        }
    }

    /// Live bass energy and full spectrum bands copied into `bands`, reusing
    /// its allocation.
    pub fn levels_into(&self, bands: &mut Vec<f32>) -> f32 {
        let Some(slot) = &self.analyzer else {
            bands.clear();
            return 0.0;
        };
        let mut guard = slot.lock().unwrap_or_else(PoisonError::into_inner);
        match guard.as_mut() {
            Some(a) => {
                a.update();
                a.copy_bands_into(bands);
                a.bass_energy()
            }
            None => {
                bands.clear();
                0.0
            }
        }
    }
}

fn covers_offline_for(disabled: bool, state: &ViewState) -> bool {
    disabled || state.network_offline || state.prefs.offline_mode
}

fn spawn_notice_watcher(
    handle: RuntimeHandle,
    signal: Arc<NoticeSignal>,
    covers_cache_dir: PathBuf,
    covers_offline: Arc<AtomicBool>,
    repaint: Arc<dyn Fn() + Send + Sync>,
    disabled: bool,
) -> Option<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("mobile-media-notice".into())
        .spawn(move || {
            let mut tracker = NoticeTracker::with_covers_cache_dir(covers_cache_dir);
            let mut seen_seq = 0u64;
            loop {
                let (sink, force) = {
                    let mut g = signal.state.lock().unwrap_or_else(PoisonError::into_inner);
                    while !g.stop && g.seq == seen_seq {
                        g = signal.cv.wait(g).unwrap_or_else(PoisonError::into_inner);
                    }
                    if g.stop {
                        return;
                    }
                    seen_seq = g.seq;
                    let force = std::mem::take(&mut g.force);
                    (g.sink.clone(), force)
                };
                let (blocked, snapshot) = {
                    let state = handle.state();
                    let blocked = covers_offline_for(disabled, &state);
                    let snapshot = sink.as_ref().map(|_| MediaNotice::capture(&state));
                    (blocked, snapshot)
                };
                let was_blocked = covers_offline.swap(blocked, Ordering::AcqRel);
                if was_blocked && !blocked {
                    repaint();
                }
                let (Some(sink), Some(snapshot)) = (sink, snapshot) else { continue };
                if force {
                    tracker.invalidate();
                }
                if let Some(notice) = tracker.update_snapshot(snapshot, Instant::now()) {
                    sink(&notice);
                }
            }
        })
        .map_err(|e| log::warn!("mobile-media-notice thread failed: {e}"))
        .ok()
}

fn cover_texture_budget() -> usize {
    cover_texture_budget_for_ram(total_ram_bytes())
}

fn cover_texture_budget_for_ram(ram_bytes: u64) -> usize {
    const GIB: u64 = 1u64 << 30;
    if ram_bytes >= 7 * GIB {
        48 << 20
    } else if ram_bytes >= 5 * GIB {
        40 << 20
    } else if ram_bytes >= 3 * GIB {
        32 << 20
    } else {
        24 << 20
    }
}

fn total_ram_bytes() -> u64 {
    #[cfg(any(target_os = "android", target_os = "linux"))]
    if let Ok(text) = std::fs::read_to_string("/proc/meminfo") {
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("MemTotal:")
                && let Some(kb) = rest.split_whitespace().next().and_then(|s| s.parse::<u64>().ok())
            {
                return kb.saturating_mul(1024);
            }
        }
    }
    4u64 << 30
}

fn move_or_remove_dir(src: &Path, dst: &Path) {
    if src == dst || !src.exists() {
        return;
    }
    if !dst.exists() {
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::rename(src, dst).is_ok() {
            return;
        }
    }
    let _ = std::fs::remove_dir_all(src);
}

fn migrate_legacy_caches(data_dir: &Path, cache_dir: &Path) {
    let legacy_cache = data_dir.join("cache");
    for name in ["covers", "streams", "stems", "remote"] {
        move_or_remove_dir(&legacy_cache.join(name), &cache_dir.join(name));
    }
    move_or_remove_dir(&data_dir.join("updates"), &cache_dir.join("updates"));
    let _ = std::fs::remove_dir_all(data_dir.join("tmp").join("cue"));
    let _ = std::fs::remove_dir(data_dir.join("tmp"));
    let _ = std::fs::remove_dir(legacy_cache);
}

fn read_prefs(path: &Path) -> Prefs {
    let Ok(bytes) = std::fs::read(path) else { return Prefs::first_start_mobile() };
    serde_json::from_slice::<serde_json::Value>(&bytes)
        .and_then(Prefs::from_json_lenient)
        .unwrap_or_else(|e| {
            log::warn!("{}: {e}; using first-start prefs", path.display());
            Prefs::first_start_mobile()
        })
}

/// Decides whether mobile first-run onboarding should show at startup: pending
/// in prefs (new install), and either already started before quitting midway or
/// no evidence the phone player was used before (tracks, history, sign-in, or
/// saved streaming secrets).
fn first_run_at_start(
    prefs: &Prefs,
    library: &nikgob_library::Library,
    streams: &[Arc<dyn StreamService>],
    secrets: &nikgob_core::settings::StreamingSettings,
) -> bool {
    if !prefs.first_run {
        return false;
    }
    let tracks = library.count_tracks(nikgob_library::TrackFilter::All).unwrap_or(0);
    let events = library.count_events().unwrap_or(0);
    let signed_in = streams.iter().any(|s| s.account().is_logged_in());
    let stored = secrets.youtube_cookies.as_deref().is_some_and(|c| !c.trim().is_empty())
        || secrets.spotify_client_id.as_deref().is_some_and(|c| !c.trim().is_empty());
    let used = tracks > 0 || events > 0 || signed_in || stored;
    nikgob_view::first_run::due(true, prefs.first_run_started, used)
}

fn import_setup(
    paths: &Paths,
    prefs: &Prefs,
    settings: &nikgob_core::settings::Settings,
    offline: bool,
) -> nikgob_runtime::ImportSetup {
    let mut cfg = nikgob_runtime::ImportConfig::new(
        prefs.library_dir.clone(),
        prefs.inbox_dir.clone(),
        paths.data.join("Downloads"),
        paths.data.join("Trash"),
    );
    cfg.masters_dir = prefs.masters_dir.clone();
    cfg.opus_bitrate_kbps = prefs.opus_bitrate;
    cfg.skip_masters = true;
    cfg.stream_downloads_permanent = true;
    cfg.work_dir = paths.cache.join("tmp").join("cue");
    cfg.fetch_lyrics = !offline;
    cfg.fetch_cover_online = !offline;
    nikgob_runtime::ImportSetup {
        config: cfg,
        metadata: (!offline).then(|| nikgob_runtime::MetadataConfig::new(settings.metadata.contact.clone())),
        watch_inbox: false,
        torrent_state_dir: paths.data.join("torrents"),
        torrent_offline: true,
        models_dir: None,
    }
}

/// Real streaming services for the phone, without desktop capture players.
pub fn real_streams(data: &Path) -> Vec<Arc<dyn StreamService>> {
    real_streams_with(data, &data.join("cache"), None, None)
}

fn real_streams_with(
    data: &Path,
    cache_root: &Path,
    spotify_client_id: Option<String>,
    spotify_browser: Option<fn(&str) -> bool>,
) -> Vec<Arc<dyn StreamService>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut out: Vec<Arc<dyn StreamService>> = Vec::new();
    let cache = cache_root.join("streams");
    match nikgob_youtube::Youtube::new(nikgob_youtube::YoutubeConfig::new(data.join("youtube"))) {
        Ok(yt) => {
            let yt = yt.with_audio_cache(cache.join("youtube"));
            out.push(yt);
        }
        Err(e) => log::error!("YouTube Music did not start: {e}"),
    }
    match nikgob_deezer::Deezer::new(nikgob_deezer::DeezerConfig::default()) {
        Ok(dz) => out.push(dz),
        Err(e) => log::error!("Deezer did not start: {e}"),
    }
    let mut config = nikgob_spotify::SpotifyConfig::new(data.join("spotify"));
    config.personal_client_id = spotify_client_id;
    config.lazy_start = true;
    let spotify = nikgob_spotify::Spotify::new(config).with_audio_cache(cache.join("spotify"));
    if let Some(open) = spotify_browser {
        spotify.set_browser_opener(Arc::new(open));
    }
    out.push(spotify);
    let config = nikgob_soundcloud::SoundcloudConfig::new(data.join("soundcloud"));
    match nikgob_soundcloud::Soundcloud::new_lazy(config) {
        Ok(sc) => out.push(sc),
        Err(e) => log::error!("SoundCloud did not start: {e}"),
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::streaming::{FakeService, LoginInput};
    use std::time::Duration;

    #[test]
    fn phone_streams_include_all_services_without_warming_youtube() {
        let dir = tempfile::tempdir().unwrap();
        let services = real_streams_with(dir.path(), &dir.path().join("cache"), None, Some(|_| false));
        assert_eq!(services.len(), Service::ALL.len());
        for service in Service::ALL {
            assert!(services.iter().any(|s| s.service() == *service));
        }
    }

    #[derive(Default)]
    struct CookieWindow {
        opened: AtomicBool,
        cleared: AtomicBool,
    }

    impl WebLogin for CookieWindow {
        fn sign_in(&self, _: &AtomicBool, _: nikgob_core::i18n::Locale) -> Result<String, WebLoginError> {
            self.opened.store(true, Ordering::SeqCst);
            Ok("oauth_token=example".into())
        }

        fn forget(&self) {
            self.cleared.store(true, Ordering::SeqCst);
        }
    }

    fn wait_for(host: &PhoneHost, what: &str, ready: impl Fn(&ViewState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let done = { ready(&host.runtime.state()) };
            if done {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    #[test]
    fn phone_routes_spotify_without_audio_to_youtube_and_forgets_the_soundcloud_window() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs { like_downloads: false, ..Prefs::default() };
        std::fs::write(dir.path().join("prefs.json"), serde_json::to_vec(&prefs).unwrap()).unwrap();
        let mut cfg = PhoneConfig::new(dir.path().to_owned());
        cfg.no_audio = true;
        cfg.enable_mesh = false;
        cfg.enable_api = false;
        cfg.offline = true; // No external metadata or cover downloads.
        let spotify = FakeService::spotify().premium_without_audio();
        for id in spotify.liked_ids() {
            spotify.set_liked_remotely(&id, false);
        }
        let song = spotify.tracks().into_iter().find(|t| t.id.id == "sp-gruppa-1").unwrap();
        let sc = FakeService::new(Service::Soundcloud).logged_out();
        for id in sc.liked_ids() {
            sc.set_liked_remotely(&id, false);
        }
        cfg.streams = Some(vec![Arc::new(spotify), Arc::new(FakeService::youtube().logged_out()), Arc::new(sc)]);
        let host = PhoneHost::start(cfg).unwrap();
        let window = Arc::new(CookieWindow::default());
        host.set_web_login(Service::Soundcloud, window.clone());
        let track = host.library.upsert_stream_track(&song).unwrap();
        host.runtime.send(Command::PlayTracks { tracks: vec![track], start: 0, context: "test".into() });
        wait_for(&host, "YouTube fallback", |s| s.player.audio_service == Some(Service::Youtube));
        host.runtime.send(Command::StreamLogin { service: Service::Spotify, input: LoginInput::Playback });
        wait_for(&host, "Spotify audio", |s| s.account(Service::Spotify).is_some_and(|a| a.audio));
        host.runtime.send(Command::StreamLogin { service: Service::Soundcloud, input: LoginInput::Browser });
        wait_for(&host, "SoundCloud sign-in", |s| {
            s.account(Service::Soundcloud).is_some_and(|a| a.account.is_logged_in() && !a.busy)
        });
        assert!(window.opened.load(Ordering::SeqCst));
        host.runtime.send(Command::StreamLogout(Service::Soundcloud));
        wait_for(&host, "SoundCloud sign-out", |s| {
            window.cleared.load(Ordering::SeqCst)
                && s.account(Service::Soundcloud).is_some_and(|a| !a.account.is_logged_in())
        });
        host.shutdown();
    }

    #[test]
    fn phone_downloads_spotify_and_youtube_without_flac_sources_or_masters() {
        let dir = tempfile::tempdir().unwrap();
        let prefs = Prefs { like_downloads: false, ..Prefs::default() };
        std::fs::write(dir.path().join("prefs.json"), serde_json::to_vec(&prefs).unwrap()).unwrap();
        let mut cfg = PhoneConfig::new(dir.path().to_owned());
        cfg.no_audio = true;
        cfg.enable_mesh = false;
        cfg.enable_api = false;
        cfg.offline = true; // Disables external metadata HTTP while keeping stream services online.
        let spotify = FakeService::spotify().logged_out();
        let youtube = FakeService::youtube().logged_out();
        let sp_song = spotify.tracks().into_iter().find(|t| t.id.id == "sp-discovery-1").unwrap();
        let yt_song = youtube.tracks().into_iter().find(|t| t.id.id == "yt-michi-1").unwrap();
        cfg.streams = Some(vec![Arc::new(spotify), Arc::new(youtube)]);

        let host = PhoneHost::start(cfg).unwrap();
        wait_for(&host, "stream-only download capability", |s| {
            s.downloads.sources.is_empty() && s.downloads.wishlist.can_search
        });

        let sp_id = host.library.upsert_stream_track(&sp_song).unwrap();
        let yt_id = host.library.upsert_stream_track(&yt_song).unwrap();
        host.runtime.send(Command::DownloadTracks(vec![sp_id, yt_id]));

        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let ready = [sp_id, yt_id].iter().all(|&id| {
                host.library
                    .active_source(id)
                    .unwrap()
                    .is_some_and(|s| s.kind.is_local() && s.quality_score > nikgob_core::model::score::SAVED_STREAM)
            });
            if ready {
                break;
            }
            assert!(Instant::now() < deadline, "timed out waiting for Spotify & YouTube mobile downloads");
            std::thread::sleep(Duration::from_millis(25));
        }

        for id in [sp_id, yt_id] {
            let row = host.library.get_track_row(id).unwrap().unwrap();
            assert!(row.is_downloaded(), "track must be downloaded");
            assert!(!row.is_temporary(), "mobile stream download must not be marked temporary");
        }
        assert!(host.runtime.state().downloads.sources.is_empty(), "no FLAC download sources on mobile");
        let masters_dir = dir.path().join("Music").join(".musiclib").join("masters");
        fn has_any_file(dir: &Path) -> bool {
            let Ok(entries) = std::fs::read_dir(dir) else { return false };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_file() || (p.is_dir() && has_any_file(&p)) {
                    return true;
                }
            }
            false
        }
        assert!(!has_any_file(&masters_dir), "mobile must never archive FLAC masters");
        host.shutdown();
    }

    #[test]
    fn migrate_legacy_caches_moves_only_disposable_data() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let cache = dir.path().join("external-cache");
        let legacy = ["cache/covers", "cache/streams", "cache/stems", "cache/remote", "updates"];
        let persistent = [
            "library.sqlite", "prefs.json", "settings.toml", "Music/track", "logs/player.log",
            "mesh/keys", "youtube/session", "spotify/session", "soundcloud/session",
        ];
        for name in legacy.into_iter().chain(["tmp/cue"]) {
            std::fs::create_dir_all(data.join(name)).unwrap();
            std::fs::write(data.join(name).join("item"), name).unwrap();
        }
        for name in persistent {
            let path = data.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, name).unwrap();
        }

        migrate_legacy_caches(&data, &cache);

        for name in legacy {
            let dest = cache.join(name.strip_prefix("cache/").unwrap_or(name));
            assert_eq!(std::fs::read_to_string(dest.join("item")).unwrap(), name);
        }
        assert!(!data.join("cache").exists());
        assert!(!data.join("updates").exists());
        assert!(!data.join("tmp").exists());
        assert!(!cache.join("tmp/cue").exists());
        for name in persistent {
            assert_eq!(std::fs::read_to_string(data.join(name)).unwrap(), name);
        }
    }

    #[test]
    fn migrate_legacy_caches_removes_sources_when_destination_exists() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let cache = dir.path().join("external-cache");
        std::fs::create_dir_all(data.join("cache").join("covers")).unwrap();
        std::fs::write(data.join("cache").join("covers").join("old.img"), b"old").unwrap();
        std::fs::create_dir_all(cache.join("covers")).unwrap();
        std::fs::write(cache.join("covers").join("new.img"), b"new").unwrap();
        std::fs::write(data.join("cache/keep"), b"keep").unwrap();
        std::fs::create_dir_all(data.join("tmp/keep")).unwrap();

        migrate_legacy_caches(&data, &cache);

        assert!(!data.join("cache").join("covers").exists());
        assert!(cache.join("covers").join("new.img").is_file());
        assert!(!cache.join("covers").join("old.img").exists());
        assert!(data.join("cache/keep").is_file());
        assert!(data.join("tmp/keep").is_dir());
    }

    #[test]
    fn missing_or_invalid_prefs_use_mobile_first_start_cache_size() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read_prefs(&dir.path().join("missing.json")).stream_cache_mb, 250);
        let path = dir.path().join("prefs.json");
        std::fs::write(&path, b"not json").unwrap();
        assert_eq!(read_prefs(&path).stream_cache_mb, 250);
        std::fs::write(&path, br#"{"stream_cache_mb":640}"#).unwrap();
        assert_eq!(read_prefs(&path).stream_cache_mb, 640);
    }

    #[test]
    fn cover_texture_budget_scales_with_device_ram() {
        const GIB: u64 = 1u64 << 30;
        assert_eq!(cover_texture_budget_for_ram(3 * GIB - 1), 24 << 20);
        assert_eq!(cover_texture_budget_for_ram(3 * GIB), 32 << 20);
        assert_eq!(cover_texture_budget_for_ram(5 * GIB), 40 << 20);
        assert_eq!(cover_texture_budget_for_ram(7 * GIB), 48 << 20);
    }

    #[test]
    fn foreground_covers_stay_enabled_when_background_enrichment_is_disabled() {
        let mut state = ViewState::default();
        assert!(!covers_offline_for(false, &state));

        // Disabling background enrichment or enabling low-bandwidth mode must
        // NOT block on-demand visible artwork while online.
        state.prefs.net_bg_enrichment = false;
        assert!(!state.prefs.allow_bg_enrichment());
        assert!(!covers_offline_for(false, &state));

        state.prefs.net_bg_enrichment = true;
        state.prefs.low_bandwidth = true;
        assert!(!state.prefs.allow_bg_enrichment());
        assert!(!covers_offline_for(false, &state));

        // Explicit offline mode, platform network offline, or host-level
        // offline config still block web cover fetches.
        state.prefs.offline_mode = true;
        assert!(covers_offline_for(false, &state));
        state.prefs.offline_mode = false;
        state.network_offline = true;
        assert!(covers_offline_for(false, &state));
        state.network_offline = false;
        assert!(covers_offline_for(true, &state));
    }

    #[test]
    fn phone_host_forwards_metered_network_state() {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = PhoneConfig::new(dir.path().to_owned());
        cfg.no_audio = true;
        cfg.enable_mesh = false;
        cfg.enable_api = false;
        cfg.offline = true;
        cfg.network_metered = true;
        cfg.streams = Some(Vec::new());

        let host = PhoneHost::start(cfg).unwrap();
        assert!(host.runtime.state().network_metered, "initial network_metered must propagate to ViewState");

        host.set_network_metered(false);
        wait_for(&host, "network_metered false", |s| !s.network_metered);

        host.set_network_state(true, true);
        wait_for(&host, "network_metered true", |s| s.network_metered && !s.network_offline);

        host.shutdown();
    }
}
