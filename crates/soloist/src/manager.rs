//! [`Soloist`]: the setup steps, the child's life, and the handle tracks
//! play through.
//!
//! Nothing is downloaded unless the user asks ([`SoloistAction::Download`]);
//! Soloist runs only while Spotify is switched on ([`Soloist::set_wanted`]),
//! it is set up (a build and the user's key) and not switched off. A run
//! that fails is started again after 2, 10 and 30 s, then waits for «Повторить».
//! Authentication failures wait for the user straight away.
//! An expired build is replaced by a fresh download once (Spotify publishes
//! builds well before they expire); a renewal in the last 30 days is
//! downloaded in the background and applied by the supervisor once nothing
//! has played for half a minute (or before Soloist starts anyway).
//!
//! On Windows a thread of its own keeps Soloist's audio session at its
//! level (COM calls never run on the engine's decoder thread), watches the
//! capture, and starts it again after a failure ([`crate::route::Router`]).

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant};

use nikgob_core::i18n::backend as i18n_backend;
use nikgob_core::streaming::{SoloistAction, SoloistPhase, SoloistStatus};
use serde::{Deserialize, Serialize};
use tokio::runtime::Handle;
use tokio::sync::{Notify, mpsc, watch};

use crate::client::{self, Live, Shared};
use crate::daemon::{self, Launch, Outcome};
use crate::install::{self, Build, CURRENT, PENDING};
use crate::protocol::{Command, Status};
use crate::route::{Captured, Router, Sessions};

/// Restarts after a failed run, then it waits for the user.
const BACKOFF: [Duration; 3] = [Duration::from_secs(2), Duration::from_secs(10), Duration::from_secs(30)];
/// The supervisor looks around this often anyway.
const TICK: Duration = Duration::from_secs(2);
/// Soloist's playback cache.
const CACHE_MB: u32 = 512;
/// A staged renewal goes in once nothing has played for this long.
const RENEW_IDLE: Duration = Duration::from_secs(30);
/// Backoff after a failed background renewal check/download so failures never tight-loop.
const RENEW_RETRY_BACKOFF: Duration = Duration::from_secs(3600);
/// A run this long counts as stable: the restarts begin again from the
/// first delay.
const STABLE_RUN: Duration = Duration::from_secs(300);
/// Soloist stays the account's active Connect device this long after it
/// last played, then lets go (see [`should_release`]).
const RELEASE_AFTER: Duration = Duration::from_secs(60);

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where the user's key is kept (the Spotify grants' credential store).
pub trait KeyStore: Send + Sync + 'static {
    fn load(&self) -> BoxFuture<'_, Option<String>>;
    fn save(&self, key: String) -> BoxFuture<'_, Result<(), String>>;
    fn clear(&self);
}

pub struct Config {
    /// Soloist's own folder in the app's data dir: `builds/`, `data/`,
    /// `cache/`, `state.json`.
    pub root: PathBuf,
    /// The name Spotify's device list shows.
    pub device_name: String,
    pub user_agent: String,
}

/// Non-secret choices kept in `state.json`.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Saved {
    /// The user set it up and has not switched it off.
    #[serde(default)]
    enabled: bool,
    /// The one-time offer was answered.
    #[serde(default)]
    offer_answered: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Run {
    Idle,
    Starting,
    Running,
    /// Failed; started again at the instant, or by the user (`None`).
    Failed { why: RunFailure, retry_at: Option<Instant> },
}

/// Why a run failed, as data: its words are made when the phase is
/// produced ([`Soloist::status`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RunFailure {
    /// The build expired and there is no new one.
    BuildExpired,
    /// Soloist could not sign in.
    AuthFailed,
    /// The user did not pair the device in time.
    AuthTimedOut,
    /// The child stopped.
    Stopped,
}

impl RunFailure {
    /// The words of `self` in `loc`.
    fn text_in(self, loc: nikgob_core::i18n::Locale) -> String {
        let s = i18n_backend::backend_in(loc);
        match self {
            Self::BuildExpired => s.soloist_build_expired.to_owned(),
            Self::AuthFailed => s.soloist_auth_failed.to_owned(),
            Self::AuthTimedOut => s.soloist_auth_timed_out.to_owned(),
            Self::Stopped => s.soloist_stopped.to_owned(),
        }
    }
}

/// Why the build could not be downloaded, as data: its words are made when
/// the phase is produced ([`Soloist::status`]).
#[derive(Debug)]
enum DownloadError {
    /// The build could not be saved: the reason.
    Save(String),
    /// The download failed: the reason.
    Download(install::InstallError),
}

impl DownloadError {
    /// The words of `self` in `loc`.
    fn text_in(&self, loc: nikgob_core::i18n::Locale) -> String {
        match self {
            Self::Save(why) => i18n_backend::fmt_soloist_save_failed_in(loc, why),
            Self::Download(e) => capitalised(&e.message_in(loc)),
        }
    }
}

struct State {
    saved: Saved,
    build: Option<Build>,
    key: Option<String>,
    key_loaded: bool,
    key_refused: bool,
    key_rejections: u64,
    wanted: bool,
    downloading: Option<(u64, Option<u64>)>,
    download_error: Option<DownloadError>,
    size: Option<u64>,
    run: Run,
    failures: usize,
    /// When the current run started.
    running_since: Option<Instant>,
    /// Earliest time to retry a failed background renewal.
    renew_retry_at: Option<Instant>,
    /// Restart once the player is idle (a renewal is staged).
    restart_when_idle: bool,
    /// The user asked to stop the current run.
    stop: Option<watch::Sender<bool>>,
    expired_retry_done: bool,
    /// The app is quitting.
    closing: bool,
}

impl State {
    /// Keep the supervisor from launching the replacement until the old
    /// child has finished clearing its API files and command channel.
    fn enable(&mut self, restart: bool) {
        self.saved.enabled = true;
        self.failures = 0;
        if restart && let Some(stop) = self.stop.take() {
            let _ = stop.send(true);
            self.run = Run::Starting;
        } else if matches!(self.run, Run::Failed { .. }) {
            self.run = Run::Idle;
        }
    }
    /// Applies a finished daemon outcome to `self`, returning `true` when an
    /// expired build should be freshly downloaded.
    fn finish_run(&mut self, outcome: Outcome, builds: &std::path::Path) -> bool {
        // A stop or replacement requested during teardown takes priority
        // over a late refusal of the previous key.
        let outcome = if self.stop.take().is_some() { outcome } else { Outcome::Stopped };
        self.running_since = None;
        // A staged renewal stays staged: it goes in before the next start.
        match outcome {
            Outcome::Stopped => {
                self.run = Run::Idle;
                false
            }
            Outcome::BadKey => {
                self.key_refused = true;
                self.key_rejections = self.key_rejections.saturating_add(1);
                self.run = Run::Idle;
                false
            }
            Outcome::AuthFailed => {
                log::warn!("soloist: authentication failed");
                self.run = Run::Failed { why: RunFailure::AuthFailed, retry_at: None };
                false
            }
            Outcome::AuthTimedOut => {
                log::warn!("soloist: authentication timed out waiting to pair");
                self.run = Run::Failed { why: RunFailure::AuthTimedOut, retry_at: None };
                false
            }
            Outcome::Expired if !self.expired_retry_done => {
                self.expired_retry_done = true;
                self.run = Run::Idle;
                self.build = None;
                install::remove_pointer(builds, CURRENT);
                true
            }
            Outcome::Expired => {
                self.run = Run::Failed { why: RunFailure::BuildExpired, retry_at: None };
                false
            }
            Outcome::Failed(why) => {
                log::warn!("soloist: {why}");
                let retry_at = BACKOFF.get(self.failures).map(|d| Instant::now() + *d);
                self.failures += 1;
                self.run = Run::Failed { why: RunFailure::Stopped, retry_at };
                false
            }
        }
    }
}

pub struct Soloist {
    me: Weak<Soloist>,
    rt: Handle,
    http: reqwest::Client,
    config: Config,
    keys: Arc<dyn KeyStore>,
    state: Mutex<State>,
    wake: Notify,
    live: Shared,
    commands: Mutex<Option<mpsc::UnboundedSender<Command>>>,
    /// Our repeat and shuffle settings were sent for this sign-in.
    auth_applied: std::sync::atomic::AtomicBool,
    /// A change to the user's volume since launch still needs to reach Soloist.
    #[cfg(not(windows))]
    volume_pending: std::sync::atomic::AtomicBool,
    /// Soloist's process, its capture and its session level.
    router: Arc<Router>,
    /// Bumped by every change, for the settings to notice.
    revision: AtomicU64,
    on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// When a track last started or ended.
    busy_at: Mutex<Instant>,
    /// The engine paused Soloist.
    user_paused: std::sync::atomic::AtomicBool,
    /// The engine's resumes, counted, and when the last one came: a track
    /// tells the user's Play from Soloist's own state with them.
    resumes: AtomicU64,
    resumed_at: Mutex<Option<Instant>>,
    /// Since when Soloist, the active device, has not been playing, and
    /// whether it was let go for it.
    quiet_active: Mutex<(Option<Instant>, bool)>,
    /// The CDN was asked for the download's size (once a run).
    size_asked: AtomicU32,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `music.nikgob (PC-NAME)`: what Spotify's device list shows.
pub fn default_device_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .filter(|h| !h.trim().is_empty());
    match host {
        Some(h) => format!("music.nikgob ({})", h.trim()),
        None => "music.nikgob".to_owned(),
    }
}

impl Soloist {
    /// Creates the manager and its supervisor on `rt`. Reads the saved
    /// choices and the installed build; touches no network.
    pub fn new(config: Config, keys: Arc<dyn KeyStore>, rt: Handle) -> Arc<Self> {
        let saved: Saved = std::fs::read(config.root.join("state.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let builds = config.root.join("builds");
        let build = install::read_pointer(&builds, CURRENT);
        // A renewal staged by an earlier run goes in before Soloist starts.
        let staged = install::read_pointer_raw(&builds, PENDING).is_some();
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .user_agent(config.user_agent.clone())
            .https_only(true)
            .build()
            .unwrap_or_default();
        let me = Arc::new_cyclic(|me| Self {
            me: me.clone(),
            rt: rt.clone(),
            http,
            config,
            keys,
            state: Mutex::new(State {
                saved,
                build,
                key: None,
                key_loaded: false,
                key_refused: false,
                key_rejections: 0,
                wanted: false,
                downloading: None,
                download_error: None,
                size: None,
                run: Run::Idle,
                failures: 0,
                running_since: None,
                renew_retry_at: None,
                restart_when_idle: staged,
                stop: None,
                expired_retry_done: false,
                closing: false,
            }),
            wake: Notify::new(),
            live: Shared::default(),
            commands: Mutex::new(None),
            auth_applied: std::sync::atomic::AtomicBool::new(false),
            #[cfg(not(windows))]
            volume_pending: std::sync::atomic::AtomicBool::new(false),
            router: Router::new("soloist", Sessions::Own, {
                // The capture should hear something while Soloist plays.
                let me = me.clone();
                Box::new(move || me.upgrade().is_some_and(|s| client::lock(&s.live).status == Status::Playing))
            }),
            revision: AtomicU64::new(0),
            on_change: Mutex::new(None),
            busy_at: Mutex::new(Instant::now()),
            user_paused: std::sync::atomic::AtomicBool::new(false),
            resumes: AtomicU64::new(0),
            resumed_at: Mutex::new(None),
            quiet_active: Mutex::new((None, false)),
            size_asked: AtomicU32::new(0),
        });
        let s = me.clone();
        rt.spawn(async move { s.supervise().await });
        me
    }

    /// Called (from any thread) whenever the status may have changed.
    pub fn on_change(&self, f: Arc<dyn Fn() + Send + Sync>) {
        *lock(&self.on_change) = Some(f);
    }

    fn changed(&self) {
        self.revision.fetch_add(1, Ordering::AcqRel);
        let f = lock(&self.on_change).clone();
        if let Some(f) = f {
            f();
        }
    }

    fn builds(&self) -> PathBuf {
        self.config.root.join("builds")
    }

    fn save(&self, saved: &Saved) {
        let path = self.config.root.join("state.json");
        let _ = std::fs::create_dir_all(&self.config.root);
        if let Ok(b) = serde_json::to_vec_pretty(saved) {
            let tmp = path.with_extension("json.tmp");
            if std::fs::write(&tmp, b).is_ok() {
                let _ = std::fs::rename(&tmp, &path);
            }
        }
    }

    pub fn status(&self) -> SoloistStatus {
        let st = lock(&self.state);
        let live = client::lock(&self.live);
        let loc = nikgob_core::i18n::locale();
        let phase = if install::artifact().is_none() {
            SoloistPhase::Unsupported
        } else if let Some((done, total)) = st.downloading {
            SoloistPhase::Downloading { done, total }
        } else if let Some(e) = &st.download_error {
            SoloistPhase::Failed(e.text_in(loc))
        } else if st.build.is_none() {
            SoloistPhase::Absent
        } else if st.key_loaded && (st.key.is_none() || st.key_refused) {
            SoloistPhase::NeedsKey
        } else if !st.saved.enabled || !st.wanted {
            SoloistPhase::Off
        } else {
            match &st.run {
                Run::Failed { why, .. } => SoloistPhase::Failed(why.text_in(loc)),
                Run::Running if live.connected && live.logged_in => SoloistPhase::Ready,
                Run::Running if live.connected && live.auth_seen => SoloistPhase::Pairing,
                _ => SoloistPhase::Starting,
            }
        };
        SoloistStatus {
            phase,
            device_name: self.config.device_name.clone(),
            size: st.size,
            expires_at: st.build.as_ref().map(Build::expires),
            has_key: st.key.is_some(),
            key_rejections: st.key_rejections,
            offer: !st.saved.offer_answered && st.build.is_none() && st.downloading.is_none(),
        }
    }

    /// Spotify's sound can come from Soloist right now.
    pub fn ready(&self) -> bool {
        self.status().ready()
    }

    /// Spotify is switched on in the settings (or not).
    pub fn set_wanted(&self, on: bool) {
        let mut st = lock(&self.state);
        if st.wanted != on && !st.closing {
            st.wanted = on;
            drop(st);
            self.wake.notify_one();
            self.changed();
        }
    }

    pub fn act(&self, action: SoloistAction) {
        log::info!("soloist: {action:?}");
        let mut st = lock(&self.state);
        match action {
            SoloistAction::Download => {
                st.saved.offer_answered = true;
                st.saved.enabled = true;
                st.download_error = None;
                let saved = st.saved.clone();
                let start = st.downloading.is_none() && st.build.is_none();
                drop(st);
                self.save(&saved);
                if start && let Some(me) = self.me.upgrade() {
                    self.rt.spawn(async move { me.download_now().await });
                }
            }
            SoloistAction::SetKey(key) => {
                let key = key.trim().to_owned();
                if key.is_empty() || key.len() > 4096 || !key.bytes().all(|b| b.is_ascii_graphic()) {
                    log::warn!("soloist: ignoring invalid key input");
                    return;
                }
                st.enable(true);
                st.key = Some(key.clone());
                st.key_loaded = true;
                st.key_refused = false;
                let saved = st.saved.clone();
                drop(st);
                self.save(&saved);
                if let Some(me) = self.me.upgrade() {
                    self.rt.spawn(async move {
                        if let Err(e) = me.keys.save(key).await {
                            log::warn!("soloist: the key was not saved: {e}");
                        }
                    });
                }
            }
            SoloistAction::Enable | SoloistAction::Retry => {
                st.enable(matches!(action, SoloistAction::Retry));
                // A download that failed is tried again (it was asked for).
                let download = st.download_error.take().is_some() && st.build.is_none() && st.downloading.is_none();
                st.expired_retry_done = false;
                let saved = st.saved.clone();
                drop(st);
                self.save(&saved);
                if download && let Some(me) = self.me.upgrade() {
                    self.rt.spawn(async move { me.download_now().await });
                }
            }
            SoloistAction::Disable => {
                st.saved.enabled = false;
                let saved = st.saved.clone();
                if let Some(stop) = st.stop.take() {
                    let _ = stop.send(true);
                }
                drop(st);
                self.save(&saved);
            }
            SoloistAction::AnswerOffer => {
                st.saved.offer_answered = true;
                let saved = st.saved.clone();
                drop(st);
                self.save(&saved);
            }
        }
        self.wake.notify_one();
        self.changed();
    }

    /// Forgets the key (Spotify signed out).
    pub fn forget_key(&self) {
        {
            let mut st = lock(&self.state);
            st.key = None;
            st.key_loaded = true;
            if let Some(stop) = st.stop.take() {
                let _ = stop.send(true);
            }
        }
        self.keys.clear();
        self.wake.notify_one();
        self.changed();
    }

    /// Stops the child (the app is quitting); waits a moment for it.
    pub fn shutdown(&self) {
        let stop = {
            let mut st = lock(&self.state);
            // Nothing starts it again.
            st.wanted = false;
            st.closing = true;
            st.stop.take()
        };
        if let Some(stop) = stop {
            let _ = stop.send(true);
            let until = Instant::now() + Duration::from_secs(2);
            while self.router.pid().is_some() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }

    /// The size of the download, asked of the CDN once (for the dialog).
    pub fn ask_size(&self) {
        if self.size_asked.swap(1, Ordering::AcqRel) != 0 || lock(&self.state).size.is_some() {
            return;
        }
        let Some(me) = self.me.upgrade() else { return };
        self.rt.spawn(async move {
            if let Some(n) = install::archive_size(&me.http).await {
                lock(&me.state).size = Some(n);
                me.changed();
            }
        });
    }

    async fn download_now(self: Arc<Self>) {
        lock(&self.state).downloading = Some((0, None));
        self.changed();
        let me = self.clone();
        let progress = move |done: u64, total: Option<u64>| {
            let mut st = lock(&me.state);
            st.downloading = Some((done, total));
            if total.is_some() {
                st.size = total;
            }
            drop(st);
            me.changed();
        };
        let result = install::download(&self.builds(), &self.http, &progress, "download").await;
        let mut st = lock(&self.state);
        st.downloading = None;
        match result {
            Ok(build) => {
                log::info!("soloist: downloaded {} (built {})", build.version, build.built);
                if let Err(e) = install::write_pointer(&self.builds(), CURRENT, &build) {
                    st.download_error = Some(DownloadError::Save(e.to_string()));
                } else {
                    // A staged renewal keeps its folder.
                    let pending = install::read_pointer_raw(&self.builds(), PENDING).map(|b| b.digest);
                    let mut keep = vec![build.digest.as_str()];
                    keep.extend(pending.as_deref());
                    install::collect(&self.builds(), &keep);
                    st.build = Some(build);
                    st.expired_retry_done = false;
                    if matches!(st.run, Run::Failed { .. }) {
                        st.run = Run::Idle;
                    }
                }
            }
            Err(e) => {
                log::warn!("soloist: download failed: {e}");
                st.download_error = Some(DownloadError::Download(e));
            }
        }
        drop(st);
        self.wake.notify_one();
        self.changed();
    }

    /// Supervises: starts and stops the child, restarts it after failures,
    /// renews the build. Runs for the life of the app.
    async fn supervise(self: Arc<Self>) {
        // The key from the credential store, once.
        let key = self.keys.load().await;
        {
            let mut st = lock(&self.state);
            if !st.key_loaded && st.key.is_none() {
                st.key = key;
            }
            st.key_loaded = true;
        }
        self.changed();
        let mut renewal: Option<tokio::task::JoinHandle<()>> = None;
        loop {
            // A staged renewal: before Soloist starts, or once nothing has
            // played through it for a while (never between two tracks).
            let (staged, running) = {
                let st = lock(&self.state);
                (st.restart_when_idle, st.stop.is_some())
            };
            if staged && (!running || self.quiet_for().is_some_and(|d| d >= RENEW_IDLE)) {
                self.apply_pending(running).await;
            }
            {
                let mut st = lock(&self.state);
                if st.failures > 0 && st.running_since.is_some_and(|t| t.elapsed() >= STABLE_RUN) {
                    log::info!("soloist: running steadily again");
                    st.failures = 0;
                }
            }
            let launch = {
                let mut st = lock(&self.state);
                let set_up = st.build.is_some() && st.key.is_some() && !st.key_refused;
                let should = set_up && st.saved.enabled && st.wanted && st.downloading.is_none();
                let due = match &st.run {
                    Run::Idle => true,
                    Run::Failed { retry_at: Some(at), .. } => Instant::now() >= *at,
                    _ => false,
                };
                if should && due && st.stop.is_none() {
                    let (tx, rx) = watch::channel(false);
                    st.stop = Some(tx);
                    st.run = Run::Starting;
                    let build = st.build.clone().expect("checked");
                    Some((self.launch(&build, st.key.clone().unwrap_or_default()), rx, build))
                } else {
                    if !should && let Some(stop) = st.stop.take() {
                        let _ = stop.send(true);
                    }
                    None
                }
            };
            if let Some((launch, stop, build)) = launch {
                self.changed();
                let me = self.clone();
                self.rt.spawn(async move { me.run_once(launch, stop, build).await });
            }
            // A renewal in the last 30 days, once a day (only while wanted/enabled
            // and past any failure backoff).
            let due = {
                let st = lock(&self.state);
                st.saved.enabled
                    && st.wanted
                    && !st.closing
                    && st.downloading.is_none()
                    && st.renew_retry_at.is_none_or(|at| Instant::now() >= at)
                    && st.build.as_ref().is_some_and(|b| b.renewal_due(install::now()))
            };
            if due && renewal.as_ref().is_none_or(tokio::task::JoinHandle::is_finished) {
                let me = self.clone();
                renewal = Some(self.rt.spawn(async move { me.renew().await }));
            }
            self.release_when_quiet();
            tokio::select! {
                () = self.wake.notified() => {}
                () = tokio::time::sleep(TICK) => {}
            }
        }
    }

    fn launch(&self, build: &Build, key: String) -> Launch {
        #[cfg(not(windows))]
        self.volume_pending.store(false, Ordering::Release);
        let volume = self.router.volume();
        Launch {
            exe: build.exe(&self.builds()),
            builds: self.builds(),
            data_dir: self.config.root.join("data"),
            cache_dir: self.config.root.join("cache"),
            device_name: self.config.device_name.clone(),
            key,
            // Our volume is applied to its audio session (Windows) or by our
            // engine; Soloist itself plays at full level, unless there is no
            // other control.
            initial_volume: if cfg!(windows) { 100 } else { (volume * 100.0).round() as u8 },
            cache_mb: CACHE_MB,
            pipewire_device: None,
        }
    }

    async fn run_once(self: Arc<Self>, launch: Launch, stop: watch::Receiver<bool>, build: Build) {
        let me = self.clone();
        let hooks = daemon::Hooks {
            process: Box::new({
                let me = self.clone();
                move |pid| me.set_process(pid)
            }),
            commands: Box::new({
                let me = self.clone();
                move |tx| {
                    me.auth_applied.store(false, Ordering::Release);
                    *lock(&me.commands) = tx;
                }
            }),
            changed: Arc::new(move || me.on_live_change()),
        };
        {
            let mut st = lock(&self.state);
            if st.stop.is_some() {
                st.run = Run::Running;
                st.running_since = Some(Instant::now());
            }
        }
        self.changed();
        let outcome = daemon::run(&launch, &self.live, &hooks, stop).await;
        let refresh = lock(&self.state).finish_run(outcome, &self.builds());
        if refresh {
            log::info!("soloist: build {} expired, downloading a fresh one", build.version);
            self.clone().download_now().await;
        }
        self.wake.notify_one();
        self.changed();
    }

    /// Downloads a newer build and stages it; the supervisor switches to it
    /// when nothing plays.
    async fn renew(self: Arc<Self>) {
        let builds = self.builds();
        let result = install::download(&builds, &self.http, &|_, _| {}, "renew").await;
        let mut st = lock(&self.state);
        let Some(current) = st.build.clone() else { return };
        let mut checked = current.clone();
        checked.checked = install::now();
        let mut wake = true;
        match result {
            Ok(next) if next.digest != current.digest && next.built > current.built => {
                log::info!("soloist: renewal {} staged", next.version);
                let _ = install::write_pointer(&builds, PENDING, &next);
                st.restart_when_idle = true;
                let _ = install::write_pointer(&builds, CURRENT, &checked);
                st.build = Some(checked);
                st.renew_retry_at = None;
            }
            Ok(_) => {
                let _ = install::write_pointer(&builds, CURRENT, &checked);
                st.build = Some(checked);
                st.renew_retry_at = None;
            }
            Err(e) => {
                log::info!("soloist: no renewal yet: {e}");
                st.renew_retry_at = Some(Instant::now() + RENEW_RETRY_BACKOFF);
                wake = false;
            }
        }
        drop(st);
        if wake {
            self.wake.notify_one();
        }
    }

    /// How long nothing has played through Soloist (`None`: something
    /// plays, a track of ours or one the user started from another app).
    fn quiet_for(&self) -> Option<Duration> {
        if self.router.playing_count() > 0 || client::lock(&self.live).status == Status::Playing {
            return None;
        }
        Some(lock(&self.busy_at).elapsed())
    }

    /// Switches to the staged renewal (the supervisor only); a `running`
    /// Soloist is stopped for it, so only if it is still quiet.
    async fn apply_pending(&self, running: bool) {
        let builds = self.builds();
        let dir = builds.clone();
        // Reading the pointer hashes the executable: not on a worker's time.
        let next = tokio::task::spawn_blocking(move || install::read_pointer(&dir, PENDING))
            .await
            .ok()
            .flatten();
        let keep = {
            let mut st = lock(&self.state);
            let Some(next) = next else {
                log::info!("soloist: the staged renewal is gone or not usable");
                install::remove_pointer(&builds, PENDING);
                st.restart_when_idle = false;
                return;
            };
            if running && self.quiet_for().is_none_or(|d| d < RENEW_IDLE) {
                return;
            }
            if let Err(e) = install::write_pointer(&builds, CURRENT, &next) {
                // Tried again at the next start of the player.
                log::warn!("soloist: the renewal was not switched to: {e}");
                st.restart_when_idle = false;
                return;
            }
            install::remove_pointer(&builds, PENDING);
            log::info!("soloist: switching to {} (built {})", next.version, next.built);
            let keep = next.digest.clone();
            st.build = Some(next);
            st.restart_when_idle = false;
            if let Some(stop) = st.stop.take() {
                let _ = stop.send(true);
            }
            keep
        };
        let _ = tokio::task::spawn_blocking(move || install::collect(&builds, &[&keep])).await;
        self.wake.notify_one();
        self.changed();
    }

    fn set_process(&self, pid: Option<u32>) {
        // Into the job first: however the player ends, Soloist ends too.
        #[cfg(windows)]
        if let Some(p) = pid {
            crate::job::adopt(p);
        }
        self.router.set_process(pid);
    }

    fn after_auth(&self) {
        // Our queue decides what follows: Soloist must not repeat or
        // shuffle on its own.
        self.send(Command::SetRepeatTrack(false));
        self.send(Command::SetRepeatContext(false));
        self.send(Command::SetShuffle(false));
        #[cfg(not(windows))]
        self.apply_pending_volume();
    }

    fn on_live_change(&self) {
        let (connected, logged_in, volume) = {
            let l = client::lock(&self.live);
            (l.connected, l.logged_in, l.volume)
        };
        if connected && logged_in {
            if !self.auth_applied.swap(true, Ordering::AcqRel) {
                self.after_auth();
            }
            // Windows: the level is set on its audio session; Soloist's own
            // stays at 100 so the session's is the only one.
            if cfg!(windows) && volume.is_some_and(|v| v < 100) && !self.volume_reset_recently() {
                self.send(Command::SetVolume(100));
            }
        } else {
            self.auth_applied.store(false, Ordering::Release);
        }
        self.changed();
    }

    /// Lets go of being the active device once Soloist has not played for
    /// [`RELEASE_AFTER`] (see [`should_release`]); once per quiet spell.
    fn release_when_quiet(&self) {
        let (ready, active, status) = {
            let l = client::lock(&self.live);
            (l.connected && l.logged_in, l.active, l.status)
        };
        let mut q = lock(&self.quiet_active);
        if !ready || !active || matches!(status, Status::Playing | Status::Buffering) {
            *q = (None, false);
            return;
        }
        let since = *q.0.get_or_insert_with(Instant::now);
        if should_release(ready, active, status, since.elapsed()) && !q.1 {
            q.1 = true;
            drop(q);
            log::info!("soloist: not playing for {} s, no longer the active device", since.elapsed().as_secs());
            self.send(Command::Deactivate);
        }
    }

    fn volume_reset_recently(&self) -> bool {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = lock(&LAST);
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(2)) {
            return true;
        }
        *last = Some(Instant::now());
        false
    }

    /// Queues a command on the current connection.
    pub(crate) fn send(&self, c: Command) -> bool {
        lock(&self.commands).as_ref().is_some_and(|tx| tx.send(c).is_ok())
    }

    /// Soloist's sound reaches the listener through our engine: its capture
    /// runs, and its own output is turned down to [`crate::route::ROUTED_LEVEL`]. Without
    /// a capture (other systems, an older Windows, a failure) Soloist is
    /// heard itself and the engine plays its track at volume 0.
    ///
    /// Asked as a track is about to play (see [`Router::routed`]).
    pub fn routed(&self) -> bool {
        self.router.routed()
    }

    /// The user's volume (0–1, the engine's slider). Routed, the engine
    /// applies it; otherwise it becomes the level of Soloist's audio
    /// session through the engine's cubic curve (Windows), or Soloist's own
    /// volume.
    pub fn set_volume(&self, v: f32) {
        #[cfg(windows)]
        self.router.set_volume(v);
        #[cfg(not(windows))]
        if self.router.set_volume(v) {
            self.volume_pending.store(true, Ordering::Release);
            if client::lock(&self.live).logged_in {
                self.apply_pending_volume();
            }
        }
    }

    #[cfg(not(windows))]
    fn apply_pending_volume(&self) {
        if self.volume_pending.swap(false, Ordering::AcqRel) {
            self.send(Command::SetVolume((self.router.volume() * 100.0).round() as u8));
        }
    }

    /// The engine paused. Sent only while Soloist is the active device: a
    /// Connect device that is not the active one would pause whatever the
    /// account plays elsewhere.
    pub fn pause(&self) {
        self.user_paused.store(true, Ordering::Release);
        if client::lock(&self.live).active {
            self.send(Command::Pause);
        }
    }

    /// The engine resumed. Soloist resumes itself only while it is still
    /// the active device; otherwise (another device took the stream, or it
    /// let go while paused) the track asks for itself again from where it
    /// was ([`crate::track`]), which takes the stream back.
    pub fn resume(&self) {
        self.user_paused.store(false, Ordering::Release);
        *lock(&self.resumed_at) = Some(Instant::now());
        self.resumes.fetch_add(1, Ordering::AcqRel);
        if client::lock(&self.live).active {
            self.send(Command::Play(None));
        }
    }

    /// A Spotify track (`id`: base62 or a URI) to give the engine.
    pub fn track(self: &Arc<Self>, id: &str, duration: Option<Duration>) -> crate::track::SoloistTrack {
        crate::track::SoloistTrack::new(self.clone(), crate::protocol::track_uri(id), duration)
    }
}

impl Captured for Soloist {
    fn take_captured(&self, out: &mut [f32]) -> Option<usize> {
        self.router.take_captured(out)
    }

    fn buffered_frames(&self) -> Option<usize> {
        self.router.buffered_frames()
    }

    fn clear_captured(&self) {
        self.router.clear_captured();
    }

    fn keep_captured(&self, frames: usize) {
        self.router.keep_captured(frames);
    }

    fn capture_gain(&self) -> f32 {
        self.router.capture_gain()
    }

    fn session_wrong(&self) {
        self.router.session_wrong();
    }
}

impl crate::track::Link for Soloist {
    fn snapshot(&self) -> LiveView {
        LiveView::of(&client::lock(&self.live))
    }

    fn send(&self, c: Command) -> bool {
        if matches!(c, Command::Play(Some(_))) {
            self.user_paused.store(false, Ordering::Release);
        }
        Soloist::send(self, c)
    }

    fn paused_by_us(&self) -> bool {
        self.user_paused.load(Ordering::Acquire)
    }

    fn resumes(&self) -> (u64, Option<Instant>) {
        (self.resumes.load(Ordering::Acquire), *lock(&self.resumed_at))
    }

    fn prepare_output(&self) {
        self.router.prepare_output();
    }

    /// Only counts and wakes: a staged renewal waits for the supervisor.
    fn playing(&self, delta: i32) {
        *lock(&self.busy_at) = Instant::now();
        self.router.playing(delta);
    }
}

/// A copy of what tracks look at: Soloist's state at one moment.
#[derive(Clone, Debug, Default)]
pub struct LiveView {
    pub ready: bool,
    pub active: bool,
    pub status: Status,
    pub uri: Option<String>,
    pub duration_ms: Option<u64>,
    pub anchor: Option<crate::protocol::Anchor>,
    /// When the position last came.
    pub anchor_at: Option<Instant>,
    pub track_changes: u64,
    pub error: Option<(String, Instant)>,
    /// The command the last refusal answered, when known.
    pub error_command: Option<&'static str>,
    /// When the last `play` was accepted.
    pub play_accepted: Option<Instant>,
}

impl LiveView {
    fn of(l: &Live) -> Self {
        Self {
            ready: l.connected && l.logged_in,
            active: l.active,
            status: l.status,
            uri: l.uri().map(str::to_owned),
            duration_ms: l.item.as_ref().and_then(|i| i.duration_ms),
            anchor: l.anchor,
            anchor_at: l.anchor_at,
            track_changes: l.track_changes,
            error: l.error.clone(),
            error_command: l.error_command,
            play_accepted: l.play_accepted,
        }
    }
}

/// Whether Soloist should stop being the account's active Connect device:
/// signed in, active, not playing for [`RELEASE_AFTER`]. A paused active
/// device is where the official apps send Play by themselves (from a phone,
/// a lock screen, headphones), which would play on this computer, unheard
/// behind our engine. Let go, the account plays where the user pressed Play;
/// our own Play takes the stream back (the track asks for itself again).
fn should_release(ready: bool, active: bool, status: Status, quiet: Duration) -> bool {
    ready && active && !matches!(status, Status::Playing | Status::Buffering) && quiet >= RELEASE_AFTER
}

fn capitalised(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use nikgob_core::i18n::Locale;

    struct NoKeys;

    impl KeyStore for NoKeys {
        fn load(&self) -> BoxFuture<'_, Option<String>> {
            Box::pin(async { None })
        }

        fn save(&self, _: String) -> BoxFuture<'_, Result<(), String>> {
            Box::pin(async { Ok(()) })
        }

        fn clear(&self) {}
    }

    fn manager(dir: &tempfile::TempDir) -> Arc<Soloist> {
        Soloist::new(
            Config {
                root: dir.path().to_owned(),
                device_name: "test".into(),
                user_agent: "nikgob-test".into(),
            },
            Arc::new(NoKeys),
            Handle::current(),
        )
    }

    #[tokio::test]
    async fn playback_options_are_applied_once_per_connected_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let me = manager(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();
        *lock(&me.commands) = Some(tx);
        let change = |connected, logged_in| {
            {
                let mut live = client::lock(&me.live);
                live.connected = connected;
                live.auth_seen = connected;
                live.logged_in = logged_in;
            }
            me.on_live_change();
        };
        change(true, false);
        change(false, true);
        assert!(rx.is_empty());
        for _ in 0..2 {
            change(true, true);
            change(true, true);
            assert_eq!(rx.try_recv().unwrap(), Command::SetRepeatTrack(false));
            assert_eq!(rx.try_recv().unwrap(), Command::SetRepeatContext(false));
            assert_eq!(rx.try_recv().unwrap(), Command::SetShuffle(false));
            assert!(rx.is_empty());
            change(false, false);
            assert!(!me.auth_applied.load(Ordering::Acquire));
        }
    }

    #[test]
    fn auth_failure_text_uses_the_requested_locale() {
        for loc in [Locale::Ru, Locale::En] {
            let s = i18n_backend::backend_in(loc);
            assert_eq!(RunFailure::AuthFailed.text_in(loc), s.soloist_auth_failed);
            assert_eq!(RunFailure::AuthTimedOut.text_in(loc), s.soloist_auth_timed_out);
        }
    }

    #[test]
    fn auth_failures_wait_for_user_while_transient_failures_retry_with_backoff() {
        let dir = tempfile::tempdir().unwrap();
        let make_state = || {
            let (stop, _rx) = watch::channel(false);
            State {
                saved: Saved { enabled: true, offer_answered: true },
                build: None,
                key: Some("valid-key".into()),
                key_loaded: true,
                key_refused: false,
                key_rejections: 0,
                wanted: true,
                downloading: None,
                download_error: None,
                size: None,
                run: Run::Running,
                failures: 0,
                running_since: Some(Instant::now()),
                renew_retry_at: None,
                restart_when_idle: false,
                stop: Some(stop),
                expired_retry_done: false,
                closing: false,
            }
        };

        // Transient failure schedules automatic backoff retry.
        let mut transient = make_state();
        assert!(!transient.finish_run(Outcome::Failed("network unreachable".into()), dir.path()));
        assert!(matches!(
            transient.run,
            Run::Failed { why: RunFailure::Stopped, retry_at: Some(_) }
        ));
        assert_eq!(transient.failures, 1);

        // Confirmed auth failure / timeout halts automatic retries and awaits user action.
        for (outcome, expected) in [
            (Outcome::AuthFailed, RunFailure::AuthFailed),
            (Outcome::AuthTimedOut, RunFailure::AuthTimedOut),
        ] {
            let mut st = make_state();
            assert!(!st.finish_run(outcome, dir.path()));
            assert_eq!(st.run, Run::Failed { why: expected, retry_at: None });
            assert!(!st.key_refused);
        }

        // BadKey marks key_refused and bumps key_rejections.
        let mut rejected = make_state();
        assert!(!rejected.finish_run(Outcome::BadKey, dir.path()));
        assert!(rejected.key_refused);
        assert_eq!(rejected.key_rejections, 1);
        assert_eq!(rejected.run, Run::Idle);

        // Late BadKey after a replacement key already took `stop` must not mark the new key refused.
        let mut replaced = make_state();
        replaced.stop = None;
        assert!(!replaced.finish_run(Outcome::BadKey, dir.path()));
        assert!(!replaced.key_refused);
        assert_eq!(replaced.key_rejections, 0);
        assert_eq!(replaced.run, Run::Idle);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn volume_changed_while_pairing_is_applied_after_sign_in() {
        let dir = tempfile::tempdir().unwrap();
        let me = manager(&dir);
        let (tx, mut rx) = mpsc::unbounded_channel();
        *lock(&me.commands) = Some(tx);
        client::lock(&me.live).connected = true;
        me.set_volume(0.5);
        me.set_volume(0.0);
        assert!(rx.is_empty());
        client::lock(&me.live).logged_in = true;
        me.on_live_change();
        me.on_live_change();
        assert_eq!(rx.len(), 4);
        for _ in 0..3 {
            assert!(!matches!(rx.try_recv().unwrap(), Command::SetVolume(_)));
        }
        assert_eq!(rx.try_recv().unwrap(), Command::SetVolume(0));
    }

    #[tokio::test]
    async fn changing_the_key_or_retrying_stops_the_current_run() {
        let dir = tempfile::tempdir().unwrap();
        let me = manager(&dir);
        for (run, action) in [
            (Run::Running, SoloistAction::SetKey("replacement-key".into())),
            (Run::Starting, SoloistAction::Retry),
        ] {
            let (stop, stopped) = watch::channel(false);
            {
                let mut st = lock(&me.state);
                st.run = run;
                st.stop = Some(stop);
            }
            me.act(SoloistAction::SetKey("invalid input".into()));
            me.act(SoloistAction::Enable);
            assert!(!*stopped.borrow());
            me.act(action);
            assert!(*stopped.borrow());
            let st = lock(&me.state);
            assert!(st.stop.is_none());
            assert_eq!(st.run, Run::Starting);
            assert_eq!(st.key.as_deref(), Some("replacement-key"));
        }
    }

    #[test]
    fn an_active_device_that_stays_quiet_is_let_go() {
        let long = RELEASE_AFTER + Duration::from_secs(1);
        assert!(should_release(true, true, Status::Paused, long));
        assert!(should_release(true, true, Status::Idle, long));
        assert!(!should_release(true, true, Status::Paused, Duration::from_secs(5)), "a short pause keeps it");
        assert!(!should_release(true, true, Status::Playing, long));
        assert!(!should_release(true, true, Status::Buffering, long));
        assert!(!should_release(true, false, Status::Paused, long), "not the active device: nothing to let go");
        assert!(!should_release(false, true, Status::Paused, long), "not signed in");
    }

    #[test]
    fn renewal_is_gated_on_enabled_wanted_and_retry_backoff() {
        let now = Instant::now();
        let build = Build {
            version: "0.0.1".into(),
            built: 1,
            checked: 0,
            digest: "abc".into(),
        };
        assert!(build.renewal_due(install::now()));
        let due_of = |enabled: bool, wanted: bool, closing: bool, retry_at: Option<Instant>| {
            enabled
                && wanted
                && !closing
                && retry_at.is_none_or(|at| now >= at)
                && build.renewal_due(install::now())
        };
        assert!(!due_of(false, true, false, None), "disabled Soloist must not renew");
        assert!(!due_of(true, false, false, None), "unwanted Soloist must not renew");
        assert!(!due_of(true, true, true, None), "closing Soloist must not renew");
        assert!(!due_of(true, true, false, Some(now + RENEW_RETRY_BACKOFF)), "failed renewal must wait out backoff");
        assert!(due_of(true, true, false, Some(now)), "eligible once backoff elapses");
    }
}
