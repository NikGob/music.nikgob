//! Android `GameActivity` entry point, JNI shims to `NativeBridge.kt`,
//! streaming sign-in bridges, and lifecycle coordination.

#![allow(unsafe_code)]

use std::mem::ManuallyDrop;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use android_activity::AndroidApp;
use jni::objects::{Global, JByteArray, JClass, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong};
use jni::{Env, EnvUnowned, JavaVM, jni_sig, jni_str};
use nikgob_core::i18n::Locale;
use nikgob_mobile::app::{MobileApp, PlatformHooks};
use nikgob_mobile::bridge::SystemEvent;
use nikgob_mobile::host::{PhoneConfig, PhoneHost, Service, WebLogin, WebLoginError};

use crate::{protocol, qr_scan, wifi_bind};

/// Cached JVM handle + resolved `dev.nikgob.music.NativeBridge` class reference.
/// Caching the class via the Activity's class loader guarantees JNI calls from
/// Rust background threads (like `mobile-media-notice`) always find it.
struct JvmBridge {
    vm: JavaVM,
    bridge_class: Global<JClass<'static>>,
}

static JVM: OnceLock<JvmBridge> = OnceLock::new();
/// Process-wide player instance synchronized with pre-boot system events so no
/// early event can ever be stranded during startup.
static HOST_GATE: protocol::EventGate<PhoneHost> = protocol::EventGate::new();
/// Serializes one-time `PhoneHost` startup between headless service boot and
/// `MainActivity`'s `android_main` so `PhoneHost::start` can never double-init.
static HOST_INIT_LOCK: Mutex<()> = Mutex::new(());
/// Pending Android soft-keyboard IME and key events drained into `egui::RawInput`.
static IME_EVENTS: Mutex<Vec<eframe::egui::Event>> = Mutex::new(Vec::new());
/// Latest connectivity and metered state reported by Android before or after `HOST` boots.
static CONNECTIVITY: protocol::ConnectivitySlot = protocol::ConnectivitySlot::new();
/// Cache directory reported by Android before the host starts.
static CACHE_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Whether Android's system locale has been applied to the Rust i18n layer.
static SYSTEM_LOCALE_SET: AtomicBool = AtomicBool::new(false);
/// Tracks whether MainActivity is currently in the foreground so headless
/// startup and onStop/onStart keep Mesh background throttling in sync.
static APP_FOREGROUND: AtomicBool = AtomicBool::new(false);

static YT_LOGIN: protocol::LoginWait = protocol::LoginWait::new();
static SC_LOGIN: protocol::LoginWait = protocol::LoginWait::new();

fn init_jvm(app: &AndroidApp) -> Option<&'static JvmBridge> {
    if let Some(existing) = JVM.get() {
        return Some(existing);
    }
    // SAFETY: `AndroidApp` guarantees valid JavaVM and Activity jobject pointers
    // for the lifetime of `android_main`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    let res: jni::errors::Result<Global<JClass<'static>>> = vm.attach_current_thread(|env| {
        // Borrow GameActivity's global reference without taking ownership so we
        // never call DeleteLocalRef on GameActivity's pointer.
        let borrowed = ManuallyDrop::new(unsafe { JObject::from_raw(env, activity_ptr.cast()) });
        // Pass the process-wide Application context so rustls-platform-verifier's
        // static GLOBAL never pins a destroyed MainActivity instance.
        let tls_ctx = match env
            .call_method(
                &*borrowed,
                jni_str!("getApplicationContext"),
                jni_sig!(() -> android.content.Context),
                &[],
            )
            .and_then(|v| v.l())
        {
            Ok(ctx) if !ctx.as_raw().is_null() => ctx,
            Ok(_) => env.new_local_ref(&*borrowed)?,
            Err(e) => {
                if env.exception_check() {
                    env.exception_clear();
                }
                log::warn!("android-jni: getApplicationContext failed, falling back to Activity: {e}");
                env.new_local_ref(&*borrowed)?
            }
        };
        if let Err(e) = rustls_platform_verifier::android::init_with_env(env, tls_ctx) {
            if env.exception_check() {
                env.exception_clear();
            }
            log::warn!("rustls-platform-verifier init failed: {e}");
        }
        let loader = env
            .call_method(&*borrowed, jni_str!("getClassLoader"), jni_sig!(() -> JClassLoader), &[])?
            .l()?;
        let name = env.new_string("dev.nikgob.music.NativeBridge")?;
        let cls_obj = env
            .call_method(
                &loader,
                jni_str!("loadClass"),
                jni_sig!((name: JString) -> JClass),
                &[JValue::Object(&name)],
            )?
            .l()?;
        let cls = env.cast_local::<JClass<'_>>(cls_obj)?;
        env.new_global_ref(cls)
    });
    match res {
        Ok(bridge_class) => {
            log::info!("android-jni: cached NativeBridge class");
            let _ = JVM.set(JvmBridge { vm, bridge_class });
            JVM.get()
        }
        Err(e) => {
            log::error!("android-jni: failed to cache NativeBridge class: {e}");
            None
        }
    }
}

fn init_jvm_from_env(
    env: &mut Env<'_>,
    bridge_class: &JClass<'_>,
    app_context: &JObject<'_>,
) -> jni::errors::Result<()> {
    if JVM.get().is_some() {
        return Ok(());
    }
    if !app_context.as_raw().is_null() {
        let local_for_tls = env.new_local_ref(app_context)?;
        if let Err(e) = rustls_platform_verifier::android::init_with_env(env, local_for_tls) {
            if env.exception_check() {
                env.exception_clear();
            }
            log::warn!("rustls-platform-verifier init failed: {e}");
        }
    }
    let vm = env.get_java_vm()?;
    let global_class = env.new_global_ref(bridge_class)?;
    if JVM.set(JvmBridge { vm, bridge_class: global_class }).is_ok() {
        log::info!("android-jni: cached NativeBridge class (headless)");
    }
    Ok(())
}

fn call_bool(method: &jni::strings::JNIStr, value: bool) {
    let Some(jvm) = JVM.get() else { return };
    if let Err(e) = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let _ = env.call_static_method(
            &jvm.bridge_class,
            method,
            jni_sig!((v: jboolean) -> void),
            &[JValue::Bool(value)],
        )?;
        Ok(())
    }) {
        log::error!("android-jni: call_bool({method:?}) failed: {e}");
    }
}

fn call_void(method: &jni::strings::JNIStr) -> bool {
    let Some(jvm) = JVM.get() else { return false };
    if let Err(e) = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let _ = env.call_static_method(&jvm.bridge_class, method, jni_sig!(() -> void), &[])?;
        Ok(())
    }) {
        log::error!("android-jni: call_void({method:?}) failed: {e}");
        return false;
    }
    true
}

fn call_long(method: &jni::strings::JNIStr, value: jlong) -> bool {
    let Some(jvm) = JVM.get() else { return false };
    if let Err(e) = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let _ = env.call_static_method(
            &jvm.bridge_class,
            method,
            jni_sig!((v: jlong) -> void),
            &[JValue::Long(value)],
        )?;
        Ok(())
    }) {
        log::error!("android-jni: call_long({method:?}, {value}) failed: {e}");
        return false;
    }
    true
}

fn open_spotify_url(url: &str) -> bool {
    let Some(jvm) = JVM.get() else { return false };
    jvm.vm
        .attach_current_thread(|env| -> jni::errors::Result<bool> {
            let url = env.new_string(url)?;
            env.call_static_method(
                &jvm.bridge_class,
                jni_str!("openUrl"),
                jni_sig!((url: JString) -> jboolean),
                &[JValue::Object(&url)],
            )?
            .z()
        })
        .unwrap_or(false)
}

pub(crate) fn notify_first_frame_drawn() {
    call_void(jni_str!("onFirstFrameDrawn"));
}

fn call_string(method: &jni::strings::JNIStr, value: &str) {
    let Some(jvm) = JVM.get() else { return };
    if let Err(e) = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let jstr = env.new_string(value)?;
        let _ = env.call_static_method(
            &jvm.bridge_class,
            method,
            jni_sig!((s: JString) -> void),
            &[JValue::Object(&jstr)],
        )?;
        Ok(())
    }) {
        log::error!("android-jni: call_string({method:?}) failed: {e}");
    }
}

fn query_string(method: &jni::strings::JNIStr) -> Option<String> {
    let jvm = JVM.get()?;
    jvm.vm
        .attach_current_thread(|env| -> jni::errors::Result<String> {
            let obj = env
                .call_static_method(&jvm.bridge_class, method, jni_sig!(() -> JString), &[])?
                .l()?;
            let jstr = env.cast_local::<JString<'_>>(obj)?;
            jstr.try_to_string(env)
        })
        .ok()
        .filter(|s| !s.trim().is_empty())
}

fn query_device_model() -> Option<String> {
    query_string(jni_str!("deviceModel"))
}

fn query_system_locale_tag() -> Option<String> {
    query_string(jni_str!("systemLocaleTag"))
}

fn query_cache_dir() -> Option<PathBuf> {
    query_string(jni_str!("cacheDir")).map(PathBuf::from)
}

fn query_has_camera_hardware() -> bool {
    let Some(jvm) = JVM.get() else { return false };
    jvm.vm
        .attach_current_thread(|env| -> jni::errors::Result<bool> {
            env.call_static_method(
                &jvm.bridge_class,
                jni_str!("hasCameraHardware"),
                jni_sig!(() -> jboolean),
                &[],
            )?
            .z()
        })
        .unwrap_or(false)
}

fn android_http_get(url: &str, user_agent: &str) -> Result<(u16, Vec<u8>), String> {
    let jvm = JVM.get().ok_or_else(|| "JVM not initialized".to_owned())?;
    let raw = jvm
        .vm
        .attach_current_thread(|env| -> jni::errors::Result<Option<Vec<u8>>> {
            let jurl = env.new_string(url)?;
            let jua = env.new_string(user_agent)?;
            let obj = env
                .call_static_method(
                    &jvm.bridge_class,
                    jni_str!("httpGet"),
                    jni_sig!((url: JString, user_agent: JString) -> [jbyte]),
                    &[JValue::Object(&jurl), JValue::Object(&jua)],
                )?
                .l()?;
            if obj.as_raw().is_null() {
                return Ok(None);
            }
            let arr = env.cast_local::<JByteArray<'_>>(obj)?;
            Ok(Some(env.convert_byte_array(&arr)?))
        })
        .map_err(|e| format!("android httpGet JNI error: {e}"))?;
    let bytes = raw.ok_or_else(|| "android httpGet failed".to_owned())?;
    if bytes.len() < 2 {
        return Err("android httpGet returned truncated response".to_owned());
    }
    let status = u16::from_be_bytes([bytes[0], bytes[1]]);
    Ok((status, bytes[2..].to_vec()))
}

fn push_ime_event(ev: eframe::egui::Event) {
    {
        let mut q = IME_EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
        if q.len() >= 256 {
            q.drain(..128);
        }
        q.push(ev);
    }
    if let Some(host) = HOST_GATE.get()
        && let Some(ctx) = host.window.lock().unwrap_or_else(PoisonError::into_inner).as_ref()
    {
        ctx.request_repaint();
    }
}

fn android_keycode_to_egui(key_code: i32) -> Option<eframe::egui::Key> {
    use eframe::egui::Key;
    match key_code {
        67 => Some(Key::Backspace),   // KEYCODE_DEL
        112 => Some(Key::Delete),     // KEYCODE_FORWARD_DEL
        66 | 160 => Some(Key::Enter), // KEYCODE_ENTER | KEYCODE_NUMPAD_ENTER
        21 => Some(Key::ArrowLeft),   // KEYCODE_DPAD_LEFT
        22 => Some(Key::ArrowRight),  // KEYCODE_DPAD_RIGHT
        19 => Some(Key::ArrowUp),     // KEYCODE_DPAD_UP
        20 => Some(Key::ArrowDown),   // KEYCODE_DPAD_DOWN
        111 => Some(Key::Escape),     // KEYCODE_ESCAPE
        _ => None,
    }
}

struct AndroidWebLogin {
    wait: &'static protocol::LoginWait,
    open: &'static jni::strings::JNIStr,
    close: &'static jni::strings::JNIStr,
    clear: &'static jni::strings::JNIStr,
}

impl WebLogin for AndroidWebLogin {
    fn sign_in(&self, cancel: &AtomicBool, _loc: Locale) -> Result<String, WebLoginError> {
        let Some(attempt_id) = self.wait.begin(cancel) else {
            return Err(WebLoginError::Cancelled);
        };
        if !call_long(self.open, attempt_id) {
            return Err(WebLoginError::NoWebView);
        }
        self.wait.wait(attempt_id, cancel, Duration::from_secs(10 * 60), |id| {
            call_long(self.close, id);
        })
    }

    fn forget(&self) {
        call_void(self.clear);
    }
}

struct AndroidHooks;

impl PlatformHooks for AndroidHooks {
    fn on_wants_keyboard(&mut self, wants: bool) {
        call_bool(jni_str!("setWantsKeyboard"), wants);
    }

    fn on_light_status_bar(&mut self, light: bool) {
        call_bool(jni_str!("setLightStatusBar"), light);
    }

    fn on_keep_screen_on(&mut self, keep: bool) {
        call_bool(jni_str!("setKeepScreenOn"), keep);
    }

    fn on_can_go_back(&mut self, can: bool) {
        call_bool(jni_str!("setCanGoBack"), can);
    }

    fn on_back_unhandled(&mut self) {
        call_void(jni_str!("moveTaskToBack"));
    }

    fn on_copy_text(&mut self, _ctx: &eframe::egui::Context, text: &str) {
        call_string(jni_str!("copyToClipboard"), text);
    }

    fn on_open_url(&mut self, _ctx: &eframe::egui::Context, url: &str) {
        call_string(jni_str!("openExternalUrl"), url);
    }

    fn on_install_update(&mut self, req: &nikgob_mobile::host::InstallUpdateRequest) {
        let path = req
            .file_path
            .as_deref()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let payload = format!("{path}\n{}", req.fallback_url);
        call_string(jni_str!("installUpdate"), &payload);
    }
}

struct AndroidAppShell {
    inner: MobileApp<AndroidHooks>,
    has_camera: bool,
    frames_drawn: u8,
    first_frame_notified: bool,
}

impl AndroidAppShell {
    fn new(host: Arc<PhoneHost>) -> Self {
        Self {
            inner: MobileApp::new(host, AndroidHooks),
            has_camera: query_has_camera_hardware(),
            frames_drawn: 0,
            first_frame_notified: false,
        }
    }
}

impl eframe::App for AndroidAppShell {
    fn clear_color(&self, visuals: &eframe::egui::Visuals) -> [f32; 4] {
        self.inner.clear_color(visuals)
    }

    fn raw_input_hook(
        &mut self,
        ctx: &eframe::egui::Context,
        raw_input: &mut eframe::egui::RawInput,
    ) {
        {
            let mut q = IME_EVENTS.lock().unwrap_or_else(PoisonError::into_inner);
            if !q.is_empty() {
                raw_input.events.append(&mut *q);
            }
        }
        self.inner.raw_input_hook(ctx, raw_input);
    }

    fn ui(&mut self, ui: &mut eframe::egui::Ui, frame: &mut eframe::Frame) {
        let scanner = eframe::egui::Id::new(qr_scan::AVAILABLE_KEY);
        ui.ctx().data_mut(|d| d.insert_temp(scanner, self.has_camera));
        self.inner.ui(ui, frame);
        let scan = eframe::egui::Id::new(qr_scan::REQUEST_KEY);
        let loc = ui.ctx().data_mut(|d| {
            let loc = d.get_temp::<Locale>(scan);
            if loc.is_some() {
                d.remove::<Locale>(scan);
            }
            loc
        });
        if self.has_camera
            && let Some(loc) = loc
        {
            call_string(jni_str!("openQrScanner"), &qr_scan::scanner_strings(loc));
        }
        if !self.first_frame_notified {
            let full = ui.max_rect();
            if full.width() >= 16.0 && full.height() >= 16.0 {
                if self.frames_drawn >= protocol::FIRST_FRAME_SETTLE_FRAMES {
                    self.first_frame_notified = true;
                    protocol::notify_first_frame_drawn();
                } else {
                    self.frames_drawn = self.frames_drawn.saturating_add(1);
                    ui.ctx().request_repaint();
                }
            }
        }
    }
}

fn ensure_host(data_dir: PathBuf, cache_dir: Option<PathBuf>) -> Result<Arc<PhoneHost>, String> {
    if let Some(existing) = HOST_GATE.get() {
        return Ok(existing);
    }
    let _init_guard = HOST_INIT_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(existing) = HOST_GATE.get() {
        return Ok(existing);
    }

    // Bind home-network mesh UDP sockets directly to physical Wi-Fi before
    // PhoneHost starts iroh + mDNS, while streaming stays on the default route.
    nikgob_mobile::host::set_socket_binder(Arc::new(wifi_bind::bind_ports));
    // Fall back to Android's HttpURLConnection when Genius returns HTTP 403.
    nikgob_metadata::set_genius_http_fallback(android_http_get);

    crate::logcat::set_crash_log_dir(&data_dir);
    let mut cfg = PhoneConfig::new(data_dir);
    if !SYSTEM_LOCALE_SET.load(Ordering::Acquire)
        && let Some(tag) = query_system_locale_tag()
    {
        nikgob_core::i18n::set_system_locale_tag(&tag);
        SYSTEM_LOCALE_SET.store(true, Ordering::Release);
    }
    cfg.cache_dir = cache_dir
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| CACHE_DIR.lock().unwrap_or_else(PoisonError::into_inner).clone())
        .or_else(query_cache_dir);
    cfg.device_name = query_device_model();
    cfg.spotify_browser = Some(open_spotify_url);
    cfg.network_offline = CONNECTIVITY.initial_offline();
    cfg.network_metered = CONNECTIVITY.initial_metered();
    let host = Arc::new(PhoneHost::start(cfg)?);
    if !APP_FOREGROUND.load(Ordering::SeqCst) {
        host.set_backgrounded(true);
    }
    host.set_web_login(
        Service::Youtube,
        Arc::new(AndroidWebLogin {
            wait: &YT_LOGIN,
            open: jni_str!("openYoutubeLogin"),
            close: jni_str!("closeYoutubeLogin"),
            clear: jni_str!("clearYoutubeCookies"),
        }),
    );
    host.set_web_login(
        Service::Soundcloud,
        Arc::new(AndroidWebLogin {
            wait: &SC_LOGIN,
            open: jni_str!("openSoundCloudLogin"),
            close: jni_str!("closeSoundCloudLogin"),
            clear: jni_str!("clearSoundCloudCookies"),
        }),
    );
    host.set_notice_sink(Some(Arc::new(|notice| {
        if let Some(json) = protocol::encode_media_notice(notice) {
            call_string(jni_str!("onMediaNotice"), &json);
        }
    })));
    let (ready, buffered) = HOST_GATE.publish(host);
    // Re-sync after publish using SeqCst so an onAppForeground transition that
    // raced with startup cannot be missed by either thread.
    ready.set_backgrounded(!APP_FOREGROUND.load(Ordering::SeqCst));
    let (online, metered) = CONNECTIVITY.load();
    if let Some(online) = online {
        ready.set_network_online(online);
    }
    if let Some(metered) = metered {
        ready.set_network_metered(metered);
    }
    for ev in buffered {
        ready.bridge.push(ev);
    }
    Ok(ready)
}

fn host_for(app: &AndroidApp) -> Result<Arc<PhoneHost>, String> {
    if let Some(existing) = HOST_GATE.get() {
        return Ok(existing);
    }
    let data_dir = app
        .internal_data_path()
        .ok_or_else(|| "Android private data directory unavailable".to_owned())?;
    ensure_host(data_dir, None)
}

#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    crate::logcat::init();
    if let Some(data_dir) = app.internal_data_path() {
        crate::logcat::set_crash_log_dir(&data_dir);
    }
    init_jvm(&app);

    let host = match host_for(&app) {
        Ok(h) => h,
        Err(e) => {
            log::error!("music.nikgob failed to start: {e}");
            return;
        }
    };

    let options = eframe::NativeOptions {
        android_app: Some(app),
        ..Default::default()
    };
    let app_host = Arc::clone(&host);
    if let Err(e) = eframe::run_native(
        "music.nikgob",
        options,
        Box::new(move |cc| {
            app_host.install_ui(&cc.egui_ctx);
            Ok(Box::new(AndroidAppShell::new(app_host)))
        }),
    ) {
        log::error!("eframe exited with error: {e}");
    }
    host.detach_ui();
    IME_EVENTS.lock().unwrap_or_else(PoisonError::into_inner).clear();
}

fn push_event(event: SystemEvent) {
    if let Some((host, ev)) = HOST_GATE.push_or_get(event) {
        host.bridge.push(ev);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_isHostReady(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) -> jboolean {
    HOST_GATE.get().is_some()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_startHostHeadless(
    mut unowned_env: EnvUnowned<'_>,
    bridge_class: JClass<'_>,
    app_context: JObject<'_>,
    data_dir: JString<'_>,
    cache_dir: JString<'_>,
) -> jboolean {
    crate::logcat::init();
    let dirs = unowned_env
        .with_env(|env| -> jni::errors::Result<_> {
            init_jvm_from_env(env, &bridge_class, &app_context)?;
            let data = data_dir.try_to_string(env)?;
            if data.trim().is_empty() {
                return Ok(None);
            }
            let cache = if cache_dir.as_raw().is_null() {
                String::new()
            } else {
                cache_dir.try_to_string(env)?
            };
            let cache = (!cache.trim().is_empty()).then(|| PathBuf::from(cache));
            Ok(Some((PathBuf::from(data), cache)))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    let Some((dir, cache)) = dirs else {
        log::error!("android-headless: invalid data directory");
        return false;
    };
    if let Some(path) = &cache {
        *CACHE_DIR.lock().unwrap_or_else(PoisonError::into_inner) = Some(path.clone());
    }
    match ensure_host(dir, cache) {
        Ok(_) => true,
        Err(e) => {
            log::error!("android-headless: failed to start PhoneHost: {e}");
            false
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_shutdownHost(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    if let Some(host) = HOST_GATE.get() {
        log::info!("android-lifecycle: shutting down PhoneHost cleanly");
        host.shutdown();
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onWifiNetwork(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    network_handle: jlong,
    tailscale_active: jboolean,
) {
    wifi_bind::set_wifi_network(network_handle as u64, tailscale_active);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onYoutubeLoginResult(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    attempt_id: jlong,
    status: jint,
    cookies: JString<'_>,
) {
    let raw: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> {
            Ok(Some(cookies.try_to_string(env)?))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    YT_LOGIN.finish(attempt_id, status, raw.as_deref().and_then(protocol::cookie_header_to_netscape));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onSoundCloudLoginResult(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    attempt_id: jlong,
    status: jint,
    cookie: JString<'_>,
) {
    let raw: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> { Ok(Some(cookie.try_to_string(env)?)) })
        .resolve::<jni::errors::LogErrorAndDefault>();
    SC_LOGIN.finish(
        attempt_id,
        status,
        raw.filter(|v| v.starts_with("oauth_token=") && v.len() > "oauth_token=".len()),
    );
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onMediaAction(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    code: jint,
) {
    log::info!("android-media: action code={code}");
    if let Some(ev) = protocol::decode_media_action(code) {
        push_event(ev);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onSeekTo(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    position_ms: jlong,
) {
    push_event(protocol::decode_seek_ms(position_ms));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onAudioFocus(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    code: jint,
) {
    log::info!("android-audio: focus code={code}");
    if let Some(ev) = protocol::decode_audio_focus(code) {
        push_event(ev);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onAudioBecomingNoisy(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    log::info!("android-audio: becoming noisy -> pause");
    push_event(SystemEvent::AudioBecomingNoisy);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onInsetsChanged(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    top_dp: jfloat,
    bottom_dp: jfloat,
    ime_bottom_dp: jfloat,
) {
    push_event(SystemEvent::InsetsChanged(protocol::decode_insets(
        top_dp,
        bottom_dp,
        ime_bottom_dp,
    )));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onBackPressed(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    push_event(SystemEvent::BackPressed);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onAppForeground(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    foreground: jboolean,
) {
    APP_FOREGROUND.store(foreground, Ordering::SeqCst);
    push_event(SystemEvent::AppForeground(foreground));
    if let Some(host) = HOST_GATE.get() {
        host.set_backgrounded(!foreground);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onReducedMotion(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    reduced: jboolean,
) {
    push_event(SystemEvent::ReducedMotion(reduced));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onSystemLocaleChanged(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    tag: JString<'_>,
) {
    let value: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> {
            let tag = tag.try_to_string(env)?;
            Ok((!tag.trim().is_empty()).then_some(tag))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    let Some(tag) = value else { return };
    nikgob_core::i18n::set_system_locale_tag(&tag);
    SYSTEM_LOCALE_SET.store(true, Ordering::Release);
    if let Some(host) = HOST_GATE.get() {
        let pref = { host.runtime.state().prefs.language };
        nikgob_core::i18n::apply_pref(pref);
        let ctx = host.window.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(ctx) = ctx {
            ctx.request_repaint();
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onCacheDir(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    cache_dir: JString<'_>,
) {
    let value: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> {
            let path = cache_dir.try_to_string(env)?;
            Ok((!path.trim().is_empty()).then_some(path))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    if let Some(path) = value {
        *CACHE_DIR.lock().unwrap_or_else(PoisonError::into_inner) = Some(PathBuf::from(path));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_appLocaleCode<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
) -> JObject<'local> {
    unowned_env
        .with_env(|env| -> jni::errors::Result<JObject<'local>> {
            Ok(JObject::from(env.new_string(nikgob_core::i18n::locale().code())?))
        })
        .resolve::<jni::errors::LogErrorAndDefault>()
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onLowMemory(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    push_event(SystemEvent::LowMemory);
    if let Some(host) = HOST_GATE.get() {
        host.trim_memory(None);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_requestMediaNotice(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    if let Some(host) = HOST_GATE.get() {
        host.republish_notice();
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onConnectivityChanged(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    online: jboolean,
    metered: jboolean,
) {
    let (online, metered) = CONNECTIVITY.record(online, metered);
    if let Some(host) = HOST_GATE.get() {
        host.set_network_online(online);
        host.set_network_metered(metered);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onImePreedit(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    text: JString<'_>,
) {
    let value: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> {
            Ok(Some(text.try_to_string(env)?))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    if let Some(text) = value {
        push_ime_event(eframe::egui::Event::Ime(
            eframe::egui::ImeEvent::Preedit {
                text,
                active_range_chars: None,
            },
        ));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onImeCommit(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    text: JString<'_>,
) {
    let value: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> {
            Ok(Some(text.try_to_string(env)?))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    if let Some(text) = value {
        push_ime_event(eframe::egui::Event::Ime(
            eframe::egui::ImeEvent::Commit(text),
        ));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onImeDeleteSurrounding(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    before: jint,
    after: jint,
) {
    let before_chars = usize::try_from(before).unwrap_or(0);
    let after_chars = usize::try_from(after).unwrap_or(0);
    if before_chars > 0 || after_chars > 0 {
        push_ime_event(eframe::egui::Event::Ime(
            eframe::egui::ImeEvent::DeleteSurrounding {
                before_chars,
                after_chars,
            },
        ));
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onImeKey(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    key_code: jint,
    pressed: jboolean,
) {
    if let Some(key) = android_keycode_to_egui(key_code) {
        push_ime_event(eframe::egui::Event::Key {
            key,
            physical_key: Some(key),
            pressed,
            repeat: false,
            modifiers: eframe::egui::Modifiers::NONE,
        });
    }
}

fn classify_deep_link(raw: &str) -> &'static str {
    let clean = raw
        .trim()
        .trim_matches(|c| matches!(c, '"' | '\'' | '<' | '>'));
    if clean.is_empty() {
        return "other";
    }
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("nkm1") || lower.starts_with("nkj1") {
        return "mesh_pair";
    }
    if let Some(rest) = lower.strip_prefix("nikgob://") {
        let before_hash = rest.split('#').next().unwrap_or(rest);
        let (path_part, query_part) = before_hash.split_once('?').unwrap_or((before_hash, ""));
        let first_seg = path_part.trim_matches('/').split('/').next().unwrap_or("");
        return match first_seg {
            "pair" => "mesh_pair",
            "tv-pair" | "tv" => "tv_pair",
            "auth" => "auth",
            "track" | "album" | "release" | "artist" | "playlist" => "share",
            "open" | "" => {
                if let Some(inner) = query_part
                    .split('&')
                    .find_map(|pair| pair.strip_prefix("url="))
                {
                    if inner.contains("%2fpair")
                        || inner.contains("/pair")
                        || inner.contains("nkm1")
                        || inner.contains("nkj1")
                    {
                        "mesh_pair"
                    } else if inner.contains("tv-pair")
                        || inner.contains("%2ftv")
                        || inner.contains("/tv")
                    {
                        "tv_pair"
                    } else {
                        "share"
                    }
                } else {
                    "other"
                }
            }
            _ => "other",
        };
    }
    if let Some(rest) = lower
        .strip_prefix("https://")
        .or_else(|| lower.strip_prefix("http://"))
    {
        let (authority, path_and_q) = match rest.find(['/', '?', '#']) {
            Some(i) if rest.as_bytes()[i] == b'/' => (&rest[..i], &rest[i + 1..]),
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let host = authority.split(':').next().unwrap_or(authority);
        let path = path_and_q
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .trim_matches('/');
        let first_seg = path.split('/').next().unwrap_or("");
        if matches!(host, "music.nikgob.com" | "music-api.nikgob.com") {
            return match first_seg {
                "pair" => "mesh_pair",
                "tv" => "tv_pair",
                "auth" => "auth",
                "t" | "a" | "p" | "s" | "pl" => "share",
                seg if !seg.is_empty() && path.contains('/') => "share",
                _ => "other",
            };
        }
        if matches!(
            host,
            "open.spotify.com"
                | "play.spotify.com"
                | "youtu.be"
                | "music.youtube.com"
                | "www.youtube.com"
                | "youtube.com"
                | "m.youtube.com"
                | "deezer.com"
                | "www.deezer.com"
                | "soundcloud.com"
                | "www.soundcloud.com"
                | "m.soundcloud.com"
        ) {
            return "share";
        }
        return "other";
    }
    if lower.starts_with("spotify:") {
        return "share";
    }
    "other"
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onOpenUrl(
    mut unowned_env: EnvUnowned<'_>,
    _class: JClass<'_>,
    url: JString<'_>,
) {
    let value: Option<String> = unowned_env
        .with_env(|env| -> jni::errors::Result<Option<String>> {
            Ok(Some(url.try_to_string(env)?))
        })
        .resolve::<jni::errors::LogErrorAndDefault>();
    if let Some(url) = value
        && !url.trim().is_empty()
    {
        let route_kind = classify_deep_link(&url);
        log::info!("android-deep-link: opening route={route_kind}");
        push_event(SystemEvent::OpenUrl(url));
    }
}

/// Called by `QrScannerActivity` for each decoded QR payload. Returns the
/// deep link to open, or `null` when the code is not a music.nikgob pairing code.
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_acceptScannedQr<'local>(
    mut unowned_env: EnvUnowned<'local>,
    _class: JClass<'local>,
    text: JString<'local>,
) -> JObject<'local> {
    unowned_env
        .with_env(|env| -> jni::errors::Result<JObject<'local>> {
            let raw = text.try_to_string(env)?;
            match qr_scan::accept(&raw) {
                Some(link) => Ok(JObject::from(env.new_string(link)?)),
                None => Ok(JObject::null()),
            }
        })
        .resolve::<jni::errors::LogErrorAndDefault>()
}
