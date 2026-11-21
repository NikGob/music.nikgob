package dev.nikgob.music

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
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
 * physical Wi-Fi tracking for LAN mesh over VPN, and foreground lifecycle.
 */
class MainActivity : GameActivity() {

    // Always enabled so pressing Back on root Главная asks Rust to move the
    // task to background instead of finishing MainActivity.
    private val backCallback = object : OnBackPressedCallback(true) {
        override fun handleOnBackPressed() {
            NativeBridge.onBackPressed()
        }
    }

    private var wifiCallback: ConnectivityManager.NetworkCallback? = null
    private var activeWifi: Network? = null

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

        NativeBridge.attachActivity(this)
        registerPhysicalWifiTracker()
        startService(Intent(this, MediaPlaybackService::class.java))
        requestNotificationPermissionIfNeeded()

        onBackPressedDispatcher.addCallback(this, backCallback)
        installInsetsListener()
        syncReducedMotion()
    }

    override fun onResume() {
        super.onResume()
        NativeBridge.attachActivity(this)
        syncReducedMotion()
        NativeBridge.onAppForeground(true)
    }

    override fun onPause() {
        NativeBridge.onAppForeground(false)
        super.onPause()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        NativeBridge.onAppForeground(hasFocus)
    }

    override fun onDestroy() {
        unregisterPhysicalWifiTracker()
        NativeBridge.attachActivity(null)
        super.onDestroy()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level >= TRIM_MEMORY_UI_HIDDEN) {
            NativeBridge.onLowMemory()
        }
    }

    /**
     * Tracks the physical Wi-Fi network (explicitly excluding VPN transports)
     * so Rust can bind only local LAN mesh UDP sockets to Wi-Fi while leaving
     * YouTube Music / Deezer / web traffic inside an active VPN tunnel.
     */
    private fun registerPhysicalWifiTracker() {
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        val req = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
            .build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                activeWifi = network
                NativeBridge.onWifiNetwork(network.networkHandle)
            }

            override fun onLost(network: Network) {
                if (activeWifi == network) {
                    activeWifi = null
                    NativeBridge.onWifiNetwork(0L)
                }
            }
        }
        try {
            cm.registerNetworkCallback(req, cb)
            wifiCallback = cb
        } catch (_: Throwable) {
        }
    }

    private fun unregisterPhysicalWifiTracker() {
        val cb = wifiCallback ?: return
        wifiCallback = null
        val cm = getSystemService(Context.CONNECTIVITY_SERVICE) as? ConnectivityManager ?: return
        try {
            cm.unregisterNetworkCallback(cb)
        } catch (_: Throwable) {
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
