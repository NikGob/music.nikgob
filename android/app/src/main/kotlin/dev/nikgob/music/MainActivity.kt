package dev.nikgob.music

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import java.net.Inet4Address
import java.net.Inet6Address
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.provider.Settings
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout
import android.widget.ImageView
import androidx.activity.OnBackPressedCallback
import androidx.core.app.ActivityCompat
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import com.google.androidgamesdk.GameActivity
import kotlin.system.exitProcess

/**
 * Minimal Activity host for the native Rust UI (eframe / egui / OpenGL ES).
 * Bridges Android window insets, IME, system bar contrast, clipboard, back
 * gesture (moving task to background at root instead of destroying Activity),
 * physical Wi-Fi tracking for LAN mesh over VPN, internet connectivity state,
 * startup surface overlay, and foreground lifecycle.
 */
class MainActivity : GameActivity() {

    companion object {
        private val LAUNCH_OVERLAY_BG = 0xFF141218.toInt()
        private const val LAUNCH_OVERLAY_FADE_MS = 180L
        private const val LAUNCH_OVERLAY_TIMEOUT_MS = 3500L
    }

    // Always enabled so pressing Back on root Главная asks Rust to move the
    // task to background instead of finishing MainActivity.
    private val backCallback = object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
            NativeBridge.onBackPressed()
        }
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var launchOverlay: View? = null
    private var overlayDismissed = false
    private val overlayTimeoutRunnable = Runnable { hideLaunchOverlay() }

    private var wifiCallback: ConnectivityManager.NetworkCallback? = null
    private var vpnCallback: ConnectivityManager.NetworkCallback? = null
    private var connectivityCallback: ConnectivityManager.NetworkCallback? = null
    @Volatile
    private var activeWifi: Network? = null
    @Volatile
    private var tailscaleActive: Boolean = false
    @Volatile
    private var lastOnlineState: Boolean? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        // winit's EventLoop can only be created once per Linux process. If
        // Android destroyed a previous MainActivity while the process stayed
        // alive, cleanly restart into a fresh process before GameActivity starts.
        if (NativeBridge.hasNativeExited()) {
            super.onCreate(null)
            NativeBridge.shutdownHost()
            val restart = Intent.makeRestartActivityTask(ComponentName(this, MainActivity::class.java))
            startActivity(restart)
            exitProcess(0)
        }

        WindowCompat.setDecorFitsSystemWindows(window, false)
        super.onCreate(savedInstanceState)
        installLaunchOverlay()

        NativeBridge.attachActivity(this)
        registerPhysicalWifiTracker()
        registerConnectivityTracker()
        syncConnectivityState(force = true)
        ensurePlaybackServiceStarted()
        requestNotificationPermissionIfNeeded()

        onBackPressedDispatcher.addCallback(this, backCallback)
        installInsetsListener()
        syncReducedMotion()
    }

    override fun onStart() {
        super.onStart()
        NativeBridge.attachActivity(this)
        ensurePlaybackServiceStarted()
        syncReducedMotion()
        NativeBridge.onAppForeground(true)
    }

    override fun onResume() {
        super.onResume()
        NativeBridge.attachActivity(this)
        ensurePlaybackServiceStarted()
        syncReducedMotion()
        syncConnectivityState(force = false)
    }

    internal fun ensurePlaybackServiceStarted() {
        if (NativeBridge.hasService()) return
        try {
            startService(Intent(this, MediaPlaybackService::class.java))
        } catch (_: Throwable) {
            // Android 12+ may disallow startService() if MainActivity is
            // created while the device is locked; onResume() will retry.
        }
    }

    override fun onStop() {
        NativeBridge.onAppForeground(false)
        super.onStop()
    }

    override fun onDestroy() {
        mainHandler.removeCallbacks(overlayTimeoutRunnable)
        launchOverlay = null
        unregisterConnectivityTracker()
        unregisterPhysicalWifiTracker()
        NativeBridge.attachActivity(null)
        super.onDestroy()
    }

    /**
     * Covers GameActivity's uninitialized black SurfaceView with a matching
     * `#FF141218` view until Rust completes its initial GLES frames.
     */
    private fun installLaunchOverlay() {
        val content = findViewById<ViewGroup>(android.R.id.content) ?: return
        val density = resources.displayMetrics.density.coerceAtLeast(1f)
        val iconPx = (96f * density).toInt()
        val overlay = FrameLayout(this).apply {
            setBackgroundColor(LAUNCH_OVERLAY_BG)
            isClickable = true
            isFocusable = false
            addView(
                ImageView(this@MainActivity).apply {
                    setImageResource(R.mipmap.ic_launcher)
                    scaleType = ImageView.ScaleType.FIT_CENTER
                },
                FrameLayout.LayoutParams(iconPx, iconPx, Gravity.CENTER),
            )
        }
        content.addView(
            overlay,
            ViewGroup.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )
        launchOverlay = overlay
        overlayDismissed = false
        mainHandler.postDelayed(overlayTimeoutRunnable, LAUNCH_OVERLAY_TIMEOUT_MS)
    }

    fun hideLaunchOverlay() {
        if (overlayDismissed) return
        overlayDismissed = true
        mainHandler.removeCallbacks(overlayTimeoutRunnable)
        val overlay = launchOverlay ?: return
        launchOverlay = null
        overlay.isClickable = false
        overlay.animate()
            .alpha(0f)
            .setDuration(LAUNCH_OVERLAY_FADE_MS)
            .withEndAction {
                (overlay.parent as? ViewGroup)?.removeView(overlay)
            }
            .start()
    }

    private fun registerConnectivityTracker() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                syncConnectivityState(force = false)
            }

            override fun onCapabilitiesChanged(network: Network, networkCapabilities: NetworkCapabilities) {
                val online = networkCapabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) &&
                    (networkCapabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) ||
                        networkCapabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN))
                pushConnectivityState(online, force = false)
            }

            override fun onLost(network: Network) {
                val online = if (cm.activeNetwork == network) false else isNetworkOnline(cm)
                pushConnectivityState(online, force = false)
            }

            override fun onUnavailable() {
                pushConnectivityState(false, force = false)
            }
        }
        try {
            cm.registerDefaultNetworkCallback(cb)
            connectivityCallback = cb
        } catch (_: Throwable) {
        }
    }

    private fun unregisterConnectivityTracker() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        connectivityCallback?.let { cb ->
            connectivityCallback = null
            try {
                cm.unregisterNetworkCallback(cb)
            } catch (_: Throwable) {
            }
        }
    }

    private fun syncConnectivityState(force: Boolean) {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        pushConnectivityState(isNetworkOnline(cm), force = force)
    }

    private fun isNetworkOnline(cm: ConnectivityManager): Boolean {
        val active = cm.activeNetwork ?: return false
        val caps = cm.getNetworkCapabilities(active) ?: return false
        return caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET) &&
            (caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_VALIDATED) ||
                caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN))
    }

    private fun pushConnectivityState(online: Boolean, force: Boolean) {
        if (!force && lastOnlineState == online) return
        lastOnlineState = online
        NativeBridge.onConnectivityChanged(online)
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // Do not wipe cover textures on routine app minimize (TRIM_MEMORY_UI_HIDDEN);
        // only release cached covers under severe OS memory pressure.
        if (level >= TRIM_MEMORY_COMPLETE) {
            NativeBridge.onLowMemory()
        }
    }

    /**
     * Tracks the physical Wi-Fi network (excluding VPN transports) AND any
     * active VPN network (detecting Tailscale 100.64.0.0/10 or
     * fd7a:115c:a1e0::/48) so Rust binds LAN mesh sockets to Wi-Fi when a
     * non-Tailscale VPN is on, while leaving iroh unbound when Tailscale is on
     * so both LAN and Tailscale peers are reachable.
     */
    private fun registerPhysicalWifiTracker() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        val wifiReq = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        val wcb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                activeWifi = network
                pushNetworkState()
            }

            override fun onLost(network: Network) {
                if (activeWifi == network) {
                    activeWifi = null
                    pushNetworkState()
                }
            }
        }
        val vpnReq = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_VPN)
            .removeCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        val vcb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                tailscaleActive = isTailscaleLink(cm.getLinkProperties(network))
                pushNetworkState()
            }

            override fun onLinkPropertiesChanged(network: Network, linkProperties: LinkProperties) {
                tailscaleActive = isTailscaleLink(linkProperties)
                pushNetworkState()
            }

            override fun onLost(network: Network) {
                tailscaleActive = false
                pushNetworkState()
            }
        }
        try {
            cm.registerNetworkCallback(wifiReq, wcb)
            wifiCallback = wcb
        } catch (_: Throwable) {
        }
        try {
            cm.registerNetworkCallback(vpnReq, vcb)
            vpnCallback = vcb
        } catch (_: Throwable) {
        }
    }

    private fun pushNetworkState() {
        val handle = activeWifi?.networkHandle ?: 0L
        NativeBridge.onWifiNetwork(handle, tailscaleActive)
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

    private fun unregisterPhysicalWifiTracker() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        wifiCallback?.let { cb ->
            wifiCallback = null
            try {
                cm.unregisterNetworkCallback(cb)
            } catch (_: Throwable) {
            }
        }
        vpnCallback?.let { cb ->
            vpnCallback = null
            try {
                cm.unregisterNetworkCallback(cb)
            } catch (_: Throwable) {
            }
        }
    }

    private fun installInsetsListener() {
        val root = window.decorView
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val density = resources.displayMetrics.density.coerceAtLeast(1f)
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
            NativeBridge.onInsetsChanged(
                bars.top / density,
                bars.bottom / density,
                ime.bottom / density,
            )
            insets
        }
        ViewCompat.requestApplyInsets(root)
    }

    private fun syncReducedMotion() {
        val scale = try {
            Settings.Global.getFloat(contentResolver, Settings.Global.ANIMATOR_DURATION_SCALE, 1f)
        } catch (_: Throwable) {
            1f
        }
        NativeBridge.onReducedMotion(scale == 0f)
    }

    private fun requestNotificationPermissionIfNeeded() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return
        val perm = Manifest.permission.POST_NOTIFICATIONS
        if (ContextCompat.checkSelfPermission(this, perm) != PackageManager.PERMISSION_GRANTED) {
            ActivityCompat.requestPermissions(this, arrayOf(perm), 1001)
        }
    }

    fun applyKeyboard(wants: Boolean) {
        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager ?: return
        val view = window.decorView
        if (wants) {
            view.requestFocus()
            imm.showSoftInput(view, InputMethodManager.SHOW_IMPLICIT)
        } else {
            imm.hideSoftInputFromWindow(view.windowToken, 0)
        }
    }

    fun applyStatusBarLight(light: Boolean) {
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.isAppearanceLightStatusBars = light
        controller.isAppearanceLightNavigationBars = light
    }

    fun applyKeepScreenOn(keep: Boolean) {
        if (keep) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }
    }

    @Suppress("UNUSED_PARAMETER")
    fun applyCanGoBack(can: Boolean) {
        // Kept enabled so root Back calls moveTaskToBack(true) via Rust.
        backCallback.isEnabled = true
    }

    fun applyCopyToClipboard(text: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        cm.setPrimaryClip(ClipData.newPlainText("music.nikgob", text))
    }
}
