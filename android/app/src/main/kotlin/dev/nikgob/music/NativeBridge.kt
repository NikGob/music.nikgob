package dev.nikgob.music

import android.os.Build
import android.os.Handler
import android.os.Looper
import java.lang.ref.WeakReference

/**
 * Thin JNI boundary between Android OS components and libnikgob_android.so.
 * All player logic, UI rendering, audio decoding and mesh networking live in Rust.
 */
object NativeBridge {
    const val ACTION_PLAY = 1
    const val ACTION_PAUSE = 2
    const val ACTION_TOGGLE_PLAY = 3
    const val ACTION_STOP = 4
    const val ACTION_NEXT = 5
    const val ACTION_PREVIOUS = 6
    const val ACTION_TOGGLE_LIKE = 7
    const val ACTION_CYCLE_REPEAT = 8

    const val FOCUS_GAIN = 1
    const val FOCUS_LOSS = 2
    const val FOCUS_LOSS_TRANSIENT = 3
    const val FOCUS_LOSS_TRANSIENT_CAN_DUCK = 4

    private val mainHandler = Handler(Looper.getMainLooper())
    @Volatile
    private var activityRef: WeakReference<MainActivity> = WeakReference(null)
    @Volatile
    private var serviceRef: WeakReference<MediaPlaybackService> = WeakReference(null)
    @Volatile
    private var lastNoticeJson: String? = null

    init {
        System.loadLibrary("nikgob_android")
    }

    fun attachActivity(activity: MainActivity?) {
        activityRef = WeakReference(activity)
    }

    fun attachService(service: MediaPlaybackService?) {
        serviceRef = WeakReference(service)
        val cached = lastNoticeJson
        if (service != null && cached != null) {
            mainHandler.post { service.applyNoticeJson(cached) }
        }
    }

    // --- Kotlin -> Rust ---
    @JvmStatic external fun onMediaAction(code: Int)
    @JvmStatic external fun onSeekTo(positionMs: Long)
    @JvmStatic external fun onAudioFocus(code: Int)
    @JvmStatic external fun onAudioBecomingNoisy()
    @JvmStatic external fun onInsetsChanged(topDp: Float, bottomDp: Float, imeBottomDp: Float)
    @JvmStatic external fun onBackPressed()
    @JvmStatic external fun onAppForeground(foreground: Boolean)
    @JvmStatic external fun onReducedMotion(reduced: Boolean)
    @JvmStatic external fun onLowMemory()
    @JvmStatic external fun requestMediaNotice()

    // --- Rust -> Kotlin ---
    @JvmStatic
    fun deviceModel(): String = Build.MODEL ?: "Android"

    @JvmStatic
    fun onMediaNotice(json: String) {
        lastNoticeJson = json
        mainHandler.post {
            serviceRef.get()?.applyNoticeJson(json)
        }
    }

    @JvmStatic
    fun setWantsKeyboard(wants: Boolean) {
        mainHandler.post { activityRef.get()?.applyKeyboard(wants) }
    }

    @JvmStatic
    fun setLightStatusBar(light: Boolean) {
        mainHandler.post { activityRef.get()?.applyStatusBarLight(light) }
    }

    @JvmStatic
    fun setKeepScreenOn(keep: Boolean) {
        mainHandler.post { activityRef.get()?.applyKeepScreenOn(keep) }
    }

    @JvmStatic
    fun setCanGoBack(can: Boolean) {
        mainHandler.post { activityRef.get()?.applyCanGoBack(can) }
    }

    @JvmStatic
    fun moveTaskToBack() {
        mainHandler.post { activityRef.get()?.moveTaskToBack(true) }
    }

    @JvmStatic
    fun copyToClipboard(text: String) {
        mainHandler.post { activityRef.get()?.applyCopyToClipboard(text) }
    }
}
