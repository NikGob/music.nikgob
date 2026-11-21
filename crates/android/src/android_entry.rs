//! Android `GameActivity` entry point and JNI shims to `NativeBridge.kt`.

#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use android_activity::AndroidApp;
use jni::objects::{Global, JClass, JClassLoader, JObject, JString, JValue};
use jni::sys::{jboolean, jfloat, jint, jlong};
use jni::{EnvUnowned, JavaVM, jni_sig, jni_str};
use nikgob_mobile::app::{MobileApp, PlatformHooks};
use nikgob_mobile::bridge::SystemEvent;
use nikgob_mobile::host::{PhoneConfig, PhoneHost};

use crate::protocol;

/// Cached JVM handle + resolved `dev.nikgob.music.NativeBridge` class reference.
/// Caching the class via the Activity's class loader guarantees JNI calls from
/// Rust background threads (like `mobile-media-notice`) always find it.
struct JvmBridge {
    vm: JavaVM,
    bridge_class: Global<JClass<'static>>,
}

static JVM: OnceLock<JvmBridge> = OnceLock::new();
/// Process-wide player instance: survives Android Activity destruction and
/// recreation so audio playback and Mesh stay uninterrupted.
static HOST: OnceLock<Arc<PhoneHost>> = OnceLock::new();

fn init_jvm(app: &AndroidApp) -> Option<&'static JvmBridge> {
    if let Some(existing) = JVM.get() {
        return Some(existing);
    }
    // SAFETY: `AndroidApp` guarantees valid JavaVM and Activity jobject pointers
    // for the lifetime of `android_main`.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let activity_ptr = app.activity_as_ptr();
    let res: jni::errors::Result<Global<JClass<'static>>> = vm.attach_current_thread(|env| {
        let activity = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        if let Err(e) = rustls_platform_verifier::android::init_with_env(env, activity) {
            log::warn!("rustls-platform-verifier init failed: {e}");
        }
        let activity_ref = unsafe { JObject::from_raw(env, activity_ptr.cast()) };
        let loader = env
            .call_method(&activity_ref, jni_str!("getClassLoader"), jni_sig!(() -> JClassLoader), &[])?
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
        let cls = env.cast_local::<JClass>(cls_obj)?;
        env.new_global_ref(cls)
    });
    match res {
        Ok(bridge_class) => {
            let _ = JVM.set(JvmBridge { vm, bridge_class });
            JVM.get()
        }
        Err(e) => {
            log::error!("failed to cache NativeBridge JNI class: {e}");
            None
        }
    }
}

fn call_bool(method: &jni::strings::JNIStr, value: bool) {
    let Some(jvm) = JVM.get() else { return };
    let _ = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let _ = env.call_static_method(
            &jvm.bridge_class,
            method,
            jni_sig!((v: jboolean) -> void),
            &[JValue::Bool(value)],
        )?;
        Ok(())
    });
}

fn call_void(method: &jni::strings::JNIStr) {
    let Some(jvm) = JVM.get() else { return };
    let _ = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let _ = env.call_static_method(&jvm.bridge_class, method, jni_sig!(() -> void), &[])?;
        Ok(())
    });
}

fn call_string(method: &jni::strings::JNIStr, value: &str) {
    let Some(jvm) = JVM.get() else { return };
    let _ = jvm.vm.attach_current_thread(|env| -> jni::errors::Result<()> {
        let jstr = env.new_string(value)?;
        let _ = env.call_static_method(
            &jvm.bridge_class,
            method,
            jni_sig!((s: JString) -> void),
            &[JValue::Object(&jstr)],
        )?;
        Ok(())
    });
}

fn query_device_model() -> Option<String> {
    let jvm = JVM.get()?;
    jvm.vm
        .attach_current_thread(|env| -> jni::errors::Result<String> {
            let obj = env
                .call_static_method(
                    &jvm.bridge_class,
                    jni_str!("deviceModel"),
                    jni_sig!(() -> JString),
                    &[],
                )?
                .l()?;
            let jstr = env.cast_local::<JString>(obj)?;
            Ok(jstr.try_to_string(env)?)
        })
        .ok()
        .filter(|s| !s.trim().is_empty())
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

    fn on_copy_text(&mut self, _ctx: &egui::Context, text: &str) {
        call_string(jni_str!("copyToClipboard"), text);
    }
}

fn host_for(app: &AndroidApp) -> Result<Arc<PhoneHost>, String> {
    if let Some(existing) = HOST.get() {
        return Ok(Arc::clone(existing));
    }
    let data_dir = app
        .internal_data_path()
        .unwrap_or_else(|| PathBuf::from("/data/local/tmp/nikgob"));
    let mut cfg = PhoneConfig::new(data_dir);
    cfg.device_name = query_device_model();
    let host = Arc::new(PhoneHost::start(cfg)?);
    host.set_notice_sink(Some(Arc::new(|notice| {
        if let Some(json) = protocol::encode_media_notice(notice) {
            call_string(jni_str!("onMediaNotice"), &json);
        }
    })));
    let _ = HOST.set(Arc::clone(&host));
    Ok(HOST.get().map(Arc::clone).unwrap_or(host))
}

#[unsafe(no_mangle)]
pub fn android_main(app: AndroidApp) {
    crate::logcat::init();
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
            Ok(Box::new(MobileApp::new(app_host, AndroidHooks)))
        }),
    ) {
        log::error!("eframe exited with error: {e}");
    }
    // Activity surface ended; keep the player running for MediaPlaybackService.
    host.detach_ui();
}

fn push_event(event: SystemEvent) {
    if let Some(host) = HOST.get() {
        host.bridge.push(event);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onMediaAction(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    code: jint,
) {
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
    if let Some(ev) = protocol::decode_audio_focus(code) {
        push_event(ev);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onAudioBecomingNoisy(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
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
    push_event(SystemEvent::AppForeground(foreground != 0));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onReducedMotion(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
    reduced: jboolean,
) {
    push_event(SystemEvent::ReducedMotion(reduced != 0));
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_onLowMemory(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    push_event(SystemEvent::LowMemory);
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_nikgob_music_NativeBridge_requestMediaNotice(
    _env: EnvUnowned<'_>,
    _class: JClass<'_>,
) {
    if let Some(host) = HOST.get() {
        host.republish_notice();
    }
}
