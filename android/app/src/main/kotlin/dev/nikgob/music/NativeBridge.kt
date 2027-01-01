package dev.nikgob.music

import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.Color
import android.hardware.camera2.CameraManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.browser.customtabs.CustomTabColorSchemeParams
import androidx.browser.customtabs.CustomTabsIntent
import androidx.core.content.ContextCompat
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.io.File
import java.lang.ref.WeakReference
import java.net.HttpURLConnection
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.URL
import java.util.concurrent.atomic.AtomicLong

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
    private val noticeSeq = AtomicLong(0L)
    @Volatile
    private var appContext: Context? = null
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
    private val hostBootLock = Any()
    @Volatile
    private var hostBootInFlight = false
    @Volatile
    private var sslCertDirPrepared = false
    private val connectivityLock = Any()
    private var connectivityCallback: ConnectivityManager.NetworkCallback? = null
    private var underlyingNetworkCallback: ConnectivityManager.NetworkCallback? = null
    private var connectivityReported = false
    private var lastOnlineState = false
    private var lastMeteredState = false
    private val wifiTrackerLock = Any()
    private var wifiCallback: ConnectivityManager.NetworkCallback? = null
    private var vpnCallback: ConnectivityManager.NetworkCallback? = null
    private var activeWifi: Network? = null
    private var activeVpn: Network? = null
    private val vpnTailscaleByNet = HashMap<Network, Boolean>()
    private var tailscaleActive = false
    @Volatile
    private var activityForeground = false
    @Volatile
    private var explicitStopActive = false

    init {
        System.loadLibrary("nikgob_android")
    }

    fun initContext(context: Context) {
        appContext = context.applicationContext
    }

    fun setActivityForeground(fg: Boolean) {
        activityForeground = fg
    }

    fun isActivityForeground(): Boolean = activityForeground

    fun ensureSslCertDir() {
        if (sslCertDirPrepared) return
        // librespot uses rustls-native-certs. Its Unix discovery misses Android's CA store.
        runCatching {
            val roots = listOf("/apex/com.android.conscrypt/cacerts", "/system/etc/security/cacerts")
                .firstOrNull { File(it).canRead() }
            if (roots != null) android.system.Os.setenv("SSL_CERT_DIR", roots, false)
        }
        sslCertDirPrepared = true
    }

    /** Keeps internet state current for the whole process, including headless playback. */
    fun ensureConnectivityTracker(context: Context) {
        val appCtx = context.applicationContext
        synchronized(connectivityLock) {
            if (connectivityCallback != null && underlyingNetworkCallback != null) return
            val cm = appCtx.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                ?: return
            // Coalesce bursty RSSI / handover callbacks onto a single main-thread refresh.
            val refresh = Runnable { syncConnectivityState(appCtx) }
            val scheduleRefresh = {
                mainHandler.removeCallbacks(refresh)
                mainHandler.post(refresh)
            }
            if (connectivityCallback == null) {
                val callback = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        scheduleRefresh()
                    }

                    override fun onCapabilitiesChanged(
                        network: Network,
                        networkCapabilities: NetworkCapabilities,
                    ) {
                        scheduleRefresh()
                    }

                    override fun onLost(network: Network) {
                        scheduleRefresh()
                    }

                    override fun onUnavailable() {
                        scheduleRefresh()
                    }
                }
                try {
                    cm.registerDefaultNetworkCallback(callback)
                    connectivityCallback = callback
                } catch (e: RuntimeException) {
                    Log.w("nikgob", "Unable to register default network callback", e)
                }
            }
            // Also watch underlying physical internet networks so Wi-Fi <-> LTE
            // or connectivity loss beneath a persistent VPN still triggers a
            // refresh even when MainActivity is closed.
            if (underlyingNetworkCallback == null) {
                val physicalCallback = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        scheduleRefresh()
                    }

                    override fun onCapabilitiesChanged(
                        network: Network,
                        networkCapabilities: NetworkCapabilities,
                    ) {
                        scheduleRefresh()
                    }

                    override fun onLost(network: Network) {
                        scheduleRefresh()
                    }
                }
                val request = NetworkRequest.Builder()
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build()
                try {
                    cm.registerNetworkCallback(request, physicalCallback)
                    underlyingNetworkCallback = physicalCallback
                } catch (e: RuntimeException) {
                    Log.w("nikgob", "Unable to register underlying network callback", e)
                }
            }
        }
    }

    /** Reads and publishes the current default-network state, with duplicate suppression. */
    fun syncConnectivityState(context: Context, force: Boolean = false) {
        val appCtx = context.applicationContext
        val cm = appCtx.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        // Serialize the snapshot and JNI delivery with service and headless startup.
        synchronized(connectivityLock) {
            val caps = cm.activeNetwork?.let { cm.getNetworkCapabilities(it) }
            val (online, effectiveMetered) = if (caps != null && isCapsOnline(cm, caps)) {
                true to isCapsMetered(cm, caps)
            } else {
                false to false
            }
            if (!force && connectivityReported &&
                lastOnlineState == online && lastMeteredState == effectiveMetered
            ) return
            lastOnlineState = online
            lastMeteredState = effectiveMetered
            connectivityReported = true
            onConnectivityChanged(online, effectiveMetered)
        }
    }

    private fun isCapsOnline(cm: ConnectivityManager, caps: NetworkCapabilities): Boolean {
        if (!caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)) return false
        if (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL)) return false
        if (!caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) return true
        // Some local TUN / DPI-bypass VPNs retain NET_CAPABILITY_VALIDATED
        // after Wi-Fi/LTE drops or omit it while online; verify that an
        // underlying non-VPN internet network is actually present.
        return hasUnderlyingInternetNetwork(cm)
    }

    private fun isCapsMetered(cm: ConnectivityManager, caps: NetworkCapabilities): Boolean {
        // Some VPN / local TUN apps clear or set NET_CAPABILITY_NOT_METERED
        // regardless of the actual radio beneath them; inspect underlying
        // non-VPN internet networks so VPN-over-LTE stays metered and
        // VPN-over-Wi-Fi stays unmetered.
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)) {
            return isUnderlyingNetworkMetered(cm, caps)
        }
        if (isCapsExplicitlyUnmetered(caps)) return false
        if (caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR)) return true
        return safeIsActiveNetworkMetered(cm, defaultValue = true)
    }

    private fun isCapsExplicitlyUnmetered(caps: NetworkCapabilities): Boolean =
        caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_METERED) ||
            (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R &&
                caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_TEMPORARILY_NOT_METERED))

    private fun safeIsActiveNetworkMetered(cm: ConnectivityManager, defaultValue: Boolean): Boolean =
        try {
            cm.isActiveNetworkMetered
        } catch (_: Throwable) {
            defaultValue
        }

    private fun isUnderlyingNetworkMetered(cm: ConnectivityManager, vpnCaps: NetworkCapabilities): Boolean {
        @Suppress("DEPRECATION")
        val networks = try {
            cm.allNetworks
        } catch (_: Throwable) {
            return !isCapsExplicitlyUnmetered(vpnCaps) && safeIsActiveNetworkMetered(cm, defaultValue = true)
        }
        var foundUnderlying = false
        for (net in networks) {
            val c = cm.getNetworkCapabilities(net) ?: continue
            if (c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN) &&
                c.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) &&
                !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL)
            ) {
                foundUnderlying = true
                if (isCapsExplicitlyUnmetered(c)) {
                    return false
                }
            }
        }
        return if (foundUnderlying) {
            true
        } else {
            !isCapsExplicitlyUnmetered(vpnCaps) && safeIsActiveNetworkMetered(cm, defaultValue = true)
        }
    }

    private fun hasUnderlyingInternetNetwork(cm: ConnectivityManager): Boolean {
        @Suppress("DEPRECATION")
        val networks = try {
            cm.allNetworks
        } catch (_: Throwable) {
            return false
        }
        for (net in networks) {
            val c = cm.getNetworkCapabilities(net) ?: continue
            if (c.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN) &&
                c.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) &&
                !c.hasCapability(NetworkCapabilities.NET_CAPABILITY_CAPTIVE_PORTAL)
            ) {
                return true
            }
        }
        return false
    }

    /**
     * Tracks the physical Wi-Fi network (excluding VPN transports) AND any
     * active VPN network (detecting Tailscale 100.64.0.0/10 or
     * fd7a:115c:a1e0::/48) process-wide so Rust binds LAN mesh sockets to Wi-Fi
     * when a non-Tailscale VPN is on (even in headless/background service mode),
     * while leaving iroh unbound when Tailscale is on so both LAN and Tailscale
     * peers are reachable.
     */
    fun ensurePhysicalWifiTracker(context: Context) {
        val appCtx = context.applicationContext
        synchronized(wifiTrackerLock) {
            if (wifiCallback != null && vpnCallback != null) return
            val cm = appCtx.getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager
                ?: return
            if (wifiCallback == null) {
                val wifiReq = NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
                    .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build()
                val wcb = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        synchronized(wifiTrackerLock) {
                            activeWifi = network
                            pushNetworkStateLocked()
                        }
                        syncConnectivityState(appCtx, force = false)
                    }

                    override fun onLost(network: Network) {
                        var changed = false
                        synchronized(wifiTrackerLock) {
                            if (activeWifi == network) {
                                activeWifi = null
                                changed = true
                                pushNetworkStateLocked()
                            }
                        }
                        if (changed) {
                            syncConnectivityState(appCtx, force = false)
                        }
                    }
                }
                try {
                    cm.registerNetworkCallback(wifiReq, wcb)
                    wifiCallback = wcb
                } catch (e: RuntimeException) {
                    Log.w("nikgob", "Unable to register physical Wi-Fi callback", e)
                }
            }
            if (vpnCallback == null) {
                val vpnReq = NetworkRequest.Builder()
                    .addTransportType(NetworkCapabilities.TRANSPORT_VPN)
                    .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                    .build()
                val vcb = object : ConnectivityManager.NetworkCallback() {
                    override fun onAvailable(network: Network) {
                        val isTs = isTailscaleLink(runCatching { cm.getLinkProperties(network) }.getOrNull())
                        synchronized(wifiTrackerLock) {
                            vpnTailscaleByNet[network] = isTs
                            activeVpn = network
                            tailscaleActive = vpnTailscaleByNet.values.any { it }
                            pushNetworkStateLocked()
                        }
                        syncConnectivityState(appCtx, force = false)
                    }

                    override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                        val isTs = isTailscaleLink(linkProperties)
                        synchronized(wifiTrackerLock) {
                            vpnTailscaleByNet[network] = isTs
                            activeVpn = network
                            tailscaleActive = vpnTailscaleByNet.values.any { it }
                            pushNetworkStateLocked()
                        }
                        syncConnectivityState(appCtx, force = false)
                    }

                    override fun onLost(network: Network) {
                        synchronized(wifiTrackerLock) {
                            vpnTailscaleByNet.remove(network)
                            if (activeVpn == network) {
                                activeVpn = vpnTailscaleByNet.keys.lastOrNull()
                            }
                            tailscaleActive = vpnTailscaleByNet.values.any { it }
                            pushNetworkStateLocked()
                        }
                        syncConnectivityState(appCtx, force = false)
                    }
                }
                try {
                    cm.registerNetworkCallback(vpnReq, vcb)
                    vpnCallback = vcb
                } catch (e: RuntimeException) {
                    Log.w("nikgob", "Unable to register VPN callback", e)
                }
            }
        }
    }

    private fun pushNetworkStateLocked() {
        val handle = activeWifi?.networkHandle ?: 0L
        onWifiNetwork(handle, tailscaleActive)
    }

    private fun isTailscaleLink(lp: LinkProperties?): Boolean {
        if (lp == null) return false
        for (la in lp.linkAddresses) {
            val addr = la.address
            if (addr is Inet4Address) {
                val b = addr.address
                if (b.size == 4 && (b[0].toInt() and 0xFF) == 100 && (b[1].toInt() and 0xC0) == 64) {
                    return true
                }
            } else if (addr is Inet6Address) {
                val b = addr.address
                if (b.size == 16 &&
                    (b[0].toInt() and 0xFF) == 0xFD &&
                    (b[1].toInt() and 0xFF) == 0x7A &&
                    (b[2].toInt() and 0xFF) == 0x11 &&
                    (b[3].toInt() and 0xFF) == 0x5C &&
                    (b[4].toInt() and 0xFF) == 0xA1 &&
                    (b[5].toInt() and 0xFF) == 0xE0
                ) {
                    return true
                }
            }
        }
        return false
    }

    private fun prepareProcessEnvironment(appCtx: Context) {
        ensureSslCertDir()
        pushSystemLocaleAndCacheDir(appCtx)
        ensureConnectivityTracker(appCtx)
        ensurePhysicalWifiTracker(appCtx)
        syncConnectivityState(appCtx, force = false)
    }

    /**
     * Ensures the Rust `PhoneHost` is booted when a background media button or
     * notification action wakes the process after process death without
     * [MainActivity]. Safe to call concurrently with `android_main`.
     */
    fun ensureHostStarted(context: Context) {
        val appCtx = context.applicationContext
        appContext = appCtx
        prepareProcessEnvironment(appCtx)
        if (isHostReady()) return
        synchronized(hostBootLock) {
            if (hostBootInFlight || isHostReady()) return
            hostBootInFlight = true
        }
        val dataDir = appCtx.filesDir?.absolutePath
        if (dataDir.isNullOrEmpty()) {
            synchronized(hostBootLock) {
                hostBootInFlight = false
            }
            Log.e("nikgob", "media-bridge: filesDir unavailable for headless host boot")
            return
        }
        Thread({
            try {
                val ok = startHostHeadless(appCtx, dataDir, appCtx.cacheDir?.absolutePath ?: "")
                Log.i("nikgob", "media-bridge: headless host boot finished ok=$ok")
                if (ok) {
                    requestMediaNotice()
                }
            } catch (t: Throwable) {
                Log.e("nikgob", "media-bridge: headless host boot failed: ${t.message}")
            } finally {
                synchronized(hostBootLock) {
                    hostBootInFlight = false
                }
            }
        }, "nikgob-host-boot").apply {
            isDaemon = true
            start()
        }
    }

    fun onExplicitStop() {
        markExplicitStop()
        if (Looper.myLooper() == Looper.getMainLooper()) {
            serviceRef.get()?.handleExplicitStop()
        } else {
            mainHandler.post { serviceRef.get()?.handleExplicitStop() }
        }
    }

    fun markExplicitStop() {
        explicitStopActive = true
        lastNoticeJson = null
        noticeSeq.incrementAndGet()
    }

    fun clearExplicitStop() {
        explicitStopActive = false
    }

    fun attachActivity(activity: MainActivity?) {
        if (activity != null) {
            appContext = activity.applicationContext
        }
        activityRef = WeakReference(activity)
    }

    fun onActivityForeground(activity: MainActivity) {
        appContext = activity.applicationContext
        val cached = lastNoticeJson
        val svc = serviceRef.get()
        if (svc != null) {
            svc.onAppEnteredForeground()
        } else {
            val needsFgs = cached != null && shouldUseMediaForegroundStart(cached)
            ensurePlaybackServiceRunning(allowForeground = needsFgs)
        }
        if (cached != null) {
            applySyncFromNotice(activity, cached, mediaHoldingForeground = isServiceInForeground())
        }
    }

    fun onActivityBackground() {
        serviceRef.get()?.onAppEnteredBackground()
    }

    fun onDataSyncForegroundChanged() {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            serviceRef.get()?.onDataSyncForegroundChanged()
        } else {
            mainHandler.post { serviceRef.get()?.onDataSyncForegroundChanged() }
        }
    }

    fun trimMediaArtCache() {
        serviceRef.get()?.trimArtCache()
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

    fun isServiceInForeground(): Boolean = serviceRef.get()?.isInForeground() == true

    fun attachService(service: MediaPlaybackService) {
        appContext = service.applicationContext
        serviceRef = WeakReference(service)
        val cached = lastNoticeJson
        if (cached != null) {
            if (Looper.myLooper() == Looper.getMainLooper()) {
                service.applyNoticeJson(cached)
            } else {
                mainHandler.post {
                    if (serviceRef.get() === service) {
                        val latest = lastNoticeJson ?: cached
                        service.applyNoticeJson(latest)
                    }
                }
            }
        }
    }

    fun detachService(service: MediaPlaybackService) {
        if (serviceRef.get() === service) {
            serviceRef = WeakReference(null)
        }
    }

    internal fun ensurePlaybackServiceRunning(allowForeground: Boolean) {
        if (hasService()) return
        val ctx = activityRef.get() ?: appContext ?: return
        val intent = Intent(ctx, MediaPlaybackService::class.java)
        if (allowForeground) {
            intent.putExtra(MediaPlaybackService.EXTRA_ENSURE_FOREGROUND, true)
        }
        try {
            if (allowForeground) {
                ContextCompat.startForegroundService(ctx, intent)
            } else {
                ctx.startService(intent)
            }
        } catch (t: Throwable) {
            if (allowForeground) {
                try {
                    ctx.startService(Intent(ctx, MediaPlaybackService::class.java))
                } catch (t2: Throwable) {
                    Log.w("nikgob", "media-bridge: failed to start MediaPlaybackService: ${t.message} / ${t2.message}")
                }
            }
        }
    }

    private fun shouldUseMediaForegroundStart(json: String): Boolean {
        return try {
            val obj = JSONObject(json)
            val active = obj.optBoolean("active", false)
            val playing = obj.optBoolean("playing", false)
            val buffering = obj.optBoolean("buffering", false)
            active && (playing || buffering)
        } catch (_: Throwable) {
            false
        }
    }

    private fun isMediaActive(json: String): Boolean {
        return try {
            JSONObject(json).optBoolean("active", false)
        } catch (_: Throwable) {
            false
        }
    }

    private fun applySyncFromNotice(context: Context, json: String, mediaHoldingForeground: Boolean) {
        try {
            val obj = JSONObject(json)
            DataSyncService.updateSyncState(
                context = context,
                syncActive = obj.optBoolean("sync_active", false),
                done = obj.optLong("sync_done", 0L),
                total = obj.optLong("sync_total", 0L),
                speed = obj.optLong("sync_speed", 0L),
                mediaHoldingForeground = mediaHoldingForeground,
            )
        } catch (_: Throwable) {
        }
    }

    // --- Kotlin -> Rust ---
    @JvmStatic external fun isHostReady(): Boolean
    @JvmStatic external fun startHostHeadless(context: Context, dataDir: String, cacheDir: String): Boolean
    @JvmStatic external fun onSystemLocaleChanged(tag: String)
    @JvmStatic external fun onCacheDir(cacheDir: String)
    @JvmStatic external fun appLocaleCode(): String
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
    @JvmStatic external fun onConnectivityChanged(online: Boolean, metered: Boolean)
    @JvmStatic external fun onImePreedit(text: String)
    @JvmStatic external fun onImeCommit(text: String)
    @JvmStatic external fun onImeDeleteSurrounding(before: Int, after: Int)
    @JvmStatic external fun onImeKey(keyCode: Int, pressed: Boolean)
    @JvmStatic external fun onOpenUrl(url: String)
    @JvmStatic external fun acceptScannedQr(text: String): String?

    // --- Rust -> Kotlin ---
    @JvmStatic
    fun deviceModel(): String = Build.MODEL ?: "Android"

    @JvmStatic
    fun systemLocaleTag(): String = java.util.Locale.getDefault().toLanguageTag()

    @JvmStatic
    fun cacheDir(): String = (activityRef.get() ?: appContext)?.cacheDir?.absolutePath ?: ""

    fun safeAppLocaleCode(): String? =
        runCatching { if (isHostReady()) appLocaleCode().takeIf { it.isNotBlank() } else null }.getOrNull()

    fun pushSystemLocaleAndCacheDir(context: Context) {
        runCatching { onSystemLocaleChanged(java.util.Locale.getDefault().toLanguageTag()) }
        context.cacheDir?.absolutePath?.takeIf { it.isNotEmpty() }?.let {
            runCatching { onCacheDir(it) }
        }
    }

    /**
     * Reports whether this device has at least one accessible camera suitable
     * for the built-in QR scanner.
     */
    @JvmStatic
    fun hasCameraHardware(): Boolean {
        val ctx = activityRef.get() ?: appContext ?: return false
        return try {
            if (!ctx.packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)) {
                return false
            }
            val manager = ctx.getSystemService(Context.CAMERA_SERVICE) as? CameraManager ?: return false
            manager.cameraIdList.isNotEmpty()
        } catch (_: Throwable) {
            false
        }
    }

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
        if (explicitStopActive) {
            if (shouldUseMediaForegroundStart(json)) {
                explicitStopActive = false
            } else {
                val ctx = activityRef.get() ?: appContext
                if (ctx != null) {
                    applySyncFromNotice(ctx, json, mediaHoldingForeground = isServiceInForeground())
                }
                return
            }
        }
        lastNoticeJson = json
        val seq = noticeSeq.incrementAndGet()
        mainHandler.post {
            if (noticeSeq.get() != seq) return@post
            val latest = lastNoticeJson ?: json
            val svc = serviceRef.get()
            if (svc != null) {
                svc.applyNoticeJson(latest)
            } else {
                val ctx = activityRef.get() ?: appContext
                if (ctx != null) {
                    applySyncFromNotice(ctx, latest, mediaHoldingForeground = false)
                }
                val mediaFgs = shouldUseMediaForegroundStart(latest)
                if (mediaFgs || isMediaActive(latest) || hasActivity()) {
                    ensurePlaybackServiceRunning(allowForeground = mediaFgs)
                }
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

    /**
     * Opens the built-in QR scanner above MainActivity. `strings` carries the
     * scanner labels in the app's language, one per line.
     */
    @JvmStatic
    fun openQrScanner(strings: String) {
        mainHandler.post {
            val act = activityRef.get() ?: return@post
            try {
                act.startActivity(
                    Intent(act, QrScannerActivity::class.java)
                        .putExtra(QrScannerActivity.EXTRA_STRINGS, strings)
                        .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP)
                )
            } catch (t: RuntimeException) {
                Log.w("nikgob", "qr-scanner: failed to open: ${t.message}")
            }
        }
    }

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

    fun shouldClearYoutubeCookies(attemptId: Long): Boolean =
        youtubeActiveAttempt == 0L || youtubeActiveAttempt == attemptId

    fun finishSoundCloudLogin(attemptId: Long, status: Int, cookie: String) {
        if (soundCloudActiveAttempt == attemptId) {
            soundCloudActiveAttempt = 0L
        }
        onSoundCloudLoginResult(attemptId, status, cookie)
    }

    fun finishYoutubeLogin(attemptId: Long, status: Int, cookies: String) {
        if (youtubeActiveAttempt == attemptId) {
            youtubeActiveAttempt = 0L
        }
        onYoutubeLoginResult(attemptId, status, cookies)
    }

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
                finishSoundCloudLogin(attemptId, LOGIN_ERROR, "")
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
                finishYoutubeLogin(attemptId, LOGIN_ERROR, "")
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
        mainHandler.post { runCatching { YoutubeLoginActivity.clearCookies() } }
    }
}
