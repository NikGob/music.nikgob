package dev.nikgob.music

import android.content.Intent
import android.graphics.Color
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.webkit.CookieManager
import androidx.browser.customtabs.CustomTabColorSchemeParams
import androidx.browser.customtabs.CustomTabsIntent
import java.io.ByteArrayOutputStream
import java.lang.ref.WeakReference
import java.net.HttpURLConnection
import java.net.URL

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

    const val LOGIN_OK = 0
    const val LOGIN_CLOSED = 1
    const val LOGIN_REFUSED = 2
    const val LOGIN_ERROR = 3

    private const val HTTP_MAX_BODY_BYTES = 4 * 1024 * 1024

    private val mainHandler = Handler(Looper.getMainLooper())
    @Volatile
    private var activityRef: WeakReference<MainActivity> = WeakReference(null)
    @Volatile
    private var loginRef: WeakReference<YoutubeLoginActivity> = WeakReference(null)
    private var youtubeLatestAttempt: Long = 0L
    private var youtubeActiveAttempt: Long = 0L
    private var youtubeAttachedAttempt: Long = 0L
    private var soundCloudLogin = WeakReference<SoundCloudLoginActivity>(null)
    private var soundCloudLatestAttempt: Long = 0L
    private var soundCloudActiveAttempt: Long = 0L
    private var soundCloudAttachedAttempt: Long = 0L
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

    fun detachActivity(activity: MainActivity) {
        if (activityRef.get() === activity) {
            activityRef = WeakReference(null)
        }
    }

    fun hasActivity(): Boolean = activityRef.get() != null

    fun attachLoginActivity(attemptId: Long, activity: YoutubeLoginActivity): Boolean {
        if (attemptId <= 0L || youtubeActiveAttempt != attemptId) {
            return false
        }
        loginRef = WeakReference(activity)
        youtubeAttachedAttempt = attemptId
        return true
    }

    fun detachLoginActivity(attemptId: Long, activity: YoutubeLoginActivity) {
        if (youtubeAttachedAttempt == attemptId && loginRef.get() === activity) {
            loginRef = WeakReference(null)
            youtubeAttachedAttempt = 0L
        }
    }

    fun hasService(): Boolean = serviceRef.get() != null

    fun attachService(service: MediaPlaybackService?) {
        serviceRef = WeakReference(service)
        val cached = lastNoticeJson
        if (service != null && cached != null) {
            mainHandler.post { service.applyNoticeJson(cached) }
        }
    }

    // --- Kotlin -> Rust ---
    @JvmStatic external fun shutdownHost()
    @JvmStatic external fun onWifiNetwork(networkHandle: Long, tailscaleActive: Boolean)
    @JvmStatic external fun onSoundCloudLoginResult(attemptId: Long, status: Int, cookie: String)
    @JvmStatic external fun onYoutubeLoginResult(attemptId: Long, status: Int, cookies: String)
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
    @JvmStatic external fun onConnectivityChanged(online: Boolean)
    @JvmStatic external fun onImePreedit(text: String)
    @JvmStatic external fun onImeCommit(text: String)
    @JvmStatic external fun onImeDeleteSurrounding(before: Int, after: Int)
    @JvmStatic external fun onImeKey(keyCode: Int, pressed: Boolean)
    @JvmStatic external fun onOpenUrl(url: String)

    // --- Rust -> Kotlin ---
    @JvmStatic
    fun deviceModel(): String = Build.MODEL ?: "Android"

    /**
     * Performs a synchronous HTTP GET via Android's platform stack (used as a
     * fallback when Genius blocks the Rust TLS fingerprint). Returns a byte
     * array prefixed with a 2-byte big-endian HTTP status code followed by the
     * response body (capped at 4 MiB), or `null` on transport error.
     */
    @JvmStatic
    fun httpGet(url: String, userAgent: String): ByteArray? {
        var conn: HttpURLConnection? = null
        return try {
            conn = (URL(url).openConnection() as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 15_000
                readTimeout = 20_000
                instanceFollowRedirects = true
                setRequestProperty("User-Agent", userAgent)
                setRequestProperty(
                    "Accept",
                    "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
                )
                setRequestProperty("Accept-Language", "en-US,en;q=0.9")
                setRequestProperty("Referer", "https://genius.com/")
            }
            val status = conn.responseCode
            val stream = if (status < 400) conn.inputStream else conn.errorStream
            val out = ByteArrayOutputStream()
            out.write((status shr 8) and 0xFF)
            out.write(status and 0xFF)
            if (stream != null) {
                stream.use { input ->
                    val buf = ByteArray(16_384)
                    var total = 0
                    while (true) {
                        val n = input.read(buf)
                        if (n <= 0) break
                        total += n
                        if (total > HTTP_MAX_BODY_BYTES) return null
                        out.write(buf, 0, n)
                    }
                }
            }
            out.toByteArray()
        } catch (_: Throwable) {
            null
        } finally {
            conn?.disconnect()
        }
    }

    @JvmStatic
    fun onFirstFrameDrawn() {
        mainHandler.post { activityRef.get()?.hideLaunchOverlay() }
    }

    @JvmStatic
    fun onMediaNotice(json: String) {
        lastNoticeJson = json
        mainHandler.post {
            val svc = serviceRef.get()
            if (svc != null) {
                svc.applyNoticeJson(json)
            } else {
                activityRef.get()?.ensurePlaybackServiceStarted()
            }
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
        // MainActivity keeps its OnBackPressedCallback always enabled so Back
        // at root moves the task to background instead of destroying Activity.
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

    internal fun currentActivity(): MainActivity? = activityRef.get()

    @JvmStatic
    fun installUpdate(payload: String) {
        val parts = payload.split('\n', limit = 2)
        val path = parts.getOrElse(0) { "" }.trim()
        val fallbackUrl = parts.getOrElse(1) { "" }.trim()
        mainHandler.post {
            val act = activityRef.get()
            if (act != null) {
                act.applyInstallUpdate(path, fallbackUrl)
            } else {
                android.util.Log.w("NikgobUpdater", "installUpdate dropped: MainActivity not attached")
            }
        }
    }

    // Called on the sign-in worker after Rust has bound the loopback listener.
    // Launches Spotify OAuth inside an Android Custom Tab (falling back to the
    // default browser) so the sign-in sheet stays in our task stack.
    @JvmStatic
    fun openUrl(url: String): Boolean {
        val act = activityRef.get() ?: return false
        val uri = Uri.parse(url)
        if (uri.scheme != "https" || uri.host != "accounts.spotify.com" || uri.path != "/authorize") return false
        return launchBrowserUri(act, uri)
    }

    /**
     * Opens an HTTPS URL from mobile UI (e.g. Spotify Developer Dashboard) in
     * an Android Custom Tab with automatic fallback to ACTION_VIEW.
     */
    @JvmStatic
    fun openExternalUrl(url: String) {
        val uri = runCatching { Uri.parse(url) }.getOrNull() ?: return
        if (uri.scheme != "https" && uri.scheme != "http") return
        mainHandler.post {
            val act = activityRef.get() ?: return@post
            launchBrowserUri(act, uri)
        }
    }

    private fun launchBrowserUri(act: MainActivity, uri: Uri): Boolean {
        return runCatching {
            val colors = CustomTabColorSchemeParams.Builder()
                .setToolbarColor(Color.parseColor("#141218"))
                .setNavigationBarColor(Color.parseColor("#141218"))
                .build()
            val tabs = CustomTabsIntent.Builder()
                .setDefaultColorSchemeParams(colors)
                .setShowTitle(true)
                .setShareState(CustomTabsIntent.SHARE_STATE_OFF)
                .build()
            tabs.launchUrl(act, uri)
            true
        }.recoverCatching {
            act.startActivity(Intent(Intent.ACTION_VIEW, uri).addCategory(Intent.CATEGORY_BROWSABLE))
            true
        }.getOrDefault(false)
    }

    fun attachSoundCloudLogin(attemptId: Long, activity: SoundCloudLoginActivity): Boolean {
        if (attemptId <= 0L || soundCloudActiveAttempt != attemptId) {
            return false
        }
        soundCloudLogin = WeakReference(activity)
        soundCloudAttachedAttempt = attemptId
        return true
    }

    fun detachSoundCloudLogin(attemptId: Long, activity: SoundCloudLoginActivity) {
        if (soundCloudAttachedAttempt == attemptId && soundCloudLogin.get() === activity) {
            soundCloudLogin = WeakReference(null)
            soundCloudAttachedAttempt = 0L
        }
    }

    fun shouldClearSoundCloudCookies(attemptId: Long): Boolean =
        soundCloudActiveAttempt == 0L || soundCloudActiveAttempt == attemptId

    @JvmStatic
    fun openSoundCloudLogin(attemptId: Long) {
        mainHandler.post {
            if (attemptId <= 0L || attemptId < soundCloudLatestAttempt) return@post
            soundCloudLatestAttempt = attemptId
            soundCloudActiveAttempt = attemptId
            if (soundCloudAttachedAttempt != attemptId) {
                soundCloudLogin.get()?.finish()
            }
            try {
                val act = checkNotNull(activityRef.get())
                val intent = Intent(act, SoundCloudLoginActivity::class.java)
                    .putExtra(SoundCloudLoginActivity.EXTRA_ATTEMPT_ID, attemptId)
                act.startActivity(intent)
            } catch (_: RuntimeException) {
                if (soundCloudActiveAttempt == attemptId) {
                    soundCloudActiveAttempt = 0L
                }
                onSoundCloudLoginResult(attemptId, LOGIN_ERROR, "")
            }
        }
    }

    @JvmStatic
    fun closeSoundCloudLogin(attemptId: Long) {
        mainHandler.post {
            if (soundCloudActiveAttempt == attemptId) {
                soundCloudActiveAttempt = 0L
            }
            if (soundCloudAttachedAttempt == attemptId) {
                soundCloudLogin.get()?.finish()
            }
        }
    }

    @JvmStatic
    fun clearSoundCloudCookies() {
        mainHandler.post { runCatching { SoundCloudLoginActivity.clearCookies() } }
    }

    @JvmStatic
    fun openYoutubeLogin(attemptId: Long) {
        mainHandler.post {
            if (attemptId <= 0L || attemptId < youtubeLatestAttempt) return@post
            youtubeLatestAttempt = attemptId
            youtubeActiveAttempt = attemptId
            if (youtubeAttachedAttempt != attemptId) {
                loginRef.get()?.finish()
            }
            try {
                val act = checkNotNull(activityRef.get())
                val intent = Intent(act, YoutubeLoginActivity::class.java)
                    .putExtra(YoutubeLoginActivity.EXTRA_ATTEMPT_ID, attemptId)
                act.startActivity(intent)
            } catch (_: RuntimeException) {
                if (youtubeActiveAttempt == attemptId) {
                    youtubeActiveAttempt = 0L
                }
                onYoutubeLoginResult(attemptId, LOGIN_ERROR, "")
            }
        }
    }

    @JvmStatic
    fun closeYoutubeLogin(attemptId: Long) {
        mainHandler.post {
            if (youtubeActiveAttempt == attemptId) {
                youtubeActiveAttempt = 0L
            }
            if (youtubeAttachedAttempt == attemptId) {
                loginRef.get()?.finish()
            }
        }
    }

    @JvmStatic
    fun clearYoutubeCookies() {
        mainHandler.post {
            try {
                val cm = CookieManager.getInstance()
                cm.removeAllCookies(null)
                cm.flush()
            } catch (_: Throwable) {
            }
        }
    }
}
