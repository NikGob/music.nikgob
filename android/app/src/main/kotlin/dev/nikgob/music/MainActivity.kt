package dev.nikgob.music

import android.Manifest
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.res.Configuration
import android.content.Intent
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.net.Uri
import java.net.Inet4Address
import java.net.Inet6Address
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.provider.Settings
import android.text.Editable
import android.text.InputType
import android.view.Gravity
import android.view.KeyCharacterMap
import android.view.KeyEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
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
import com.google.androidgamesdk.gametextinput.InputConnection as GameTextInputConnection
import com.google.androidgamesdk.gametextinput.Settings as GameTextInputSettings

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
    private var imeSurfaceView: ImeSurfaceView? = null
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
    private val connectivityLock = Any()
    @Volatile
    private var lastOnlineState: Boolean? = null
    @Volatile
    private var lastMeteredState: Boolean? = null

    protected override fun createSurfaceView(): InputEnabledSurfaceView {
        return ImeSurfaceView().also { view ->
            imeSurfaceView = view
            view.holder.addCallback(object : SurfaceHolder.Callback {
                override fun surfaceCreated(holder: SurfaceHolder) {
                    applyHighRefreshRateHint(holder.surface)
                }

                override fun surfaceChanged(
                    holder: SurfaceHolder,
                    format: Int,
                    width: Int,
                    height: Int,
                ) {
                }

                override fun surfaceDestroyed(holder: SurfaceHolder) {
                }
            })
        }
    }

    /**
     * Subclass of GameActivity's SurfaceView that preserves `super`'s internal
     * `mInputConnection` for GameActivity JNI calls while exposing a dedicated
     * IME bridge to Android's InputMethodManager that forwards preedit, commit,
     * surrounding-text deletion, editor actions, and soft key events to Rust.
     */
    private inner class ImeSurfaceView : InputEnabledSurfaceView(this@MainActivity) {
        private val bridgeConnection = BridgeInputConnection(this)

        fun resetComposing() {
            bridgeConnection.resetComposing()
        }

        override fun onCheckIsTextEditor(): Boolean = true

        override fun onCreateInputConnection(outAttrs: EditorInfo?): GameTextInputConnection {
            outAttrs?.apply {
                inputType = InputType.TYPE_CLASS_TEXT
                imeOptions = EditorInfo.IME_ACTION_SEARCH or EditorInfo.IME_FLAG_NO_EXTRACT_UI
            }
            bridgeConnection.resetComposing()
            return bridgeConnection
        }
    }

    private inner class BridgeInputConnection(
        targetView: View,
    ) : GameTextInputConnection(
        this@MainActivity,
        targetView,
        GameTextInputSettings(
            EditorInfo().apply { inputType = InputType.TYPE_NULL },
            false,
        ),
    ) {
        private val hostTargetView: View = targetView
        private var composingText: String = ""

        fun resetComposing() {
            composingText = ""
        }

        private fun dispatchKeyToHost(ev: KeyEvent): Boolean {
            val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
            imm?.dispatchKeyEventFromInputMethod(hostTargetView, ev)
            return false
        }

        override fun onKey(v: View?, keyCode: Int, event: KeyEvent?): Boolean = false

        override fun getEditable(): Editable? = null

        override fun getTextBeforeCursor(n: Int, flags: Int): CharSequence? = null

        override fun getTextAfterCursor(n: Int, flags: Int): CharSequence? = null

        override fun getSelectedText(flags: Int): CharSequence? = null

        override fun setSelection(start: Int, end: Int): Boolean = false

        override fun setComposingRegion(start: Int, end: Int): Boolean = false

        override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
            val next = text?.toString() ?: ""
            composingText = next
            NativeBridge.onImePreedit(next)
            return true
        }

        override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
            composingText = ""
            NativeBridge.onImeCommit(text?.toString() ?: "")
            return true
        }

        override fun finishComposingText(): Boolean {
            if (composingText.isNotEmpty()) {
                val committed = composingText
                composingText = ""
                NativeBridge.onImeCommit(committed)
            }
            return true
        }

        override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
            if (beforeLength > 0 || afterLength > 0) {
                NativeBridge.onImeDeleteSurrounding(
                    beforeLength.coerceAtLeast(0),
                    afterLength.coerceAtLeast(0),
                )
            }
            return true
        }

        override fun deleteSurroundingTextInCodePoints(beforeLength: Int, afterLength: Int): Boolean {
            if (beforeLength > 0 || afterLength > 0) {
                NativeBridge.onImeDeleteSurrounding(
                    beforeLength.coerceAtLeast(0),
                    afterLength.coerceAtLeast(0),
                )
            }
            return true
        }

        override fun sendKeyEvent(event: KeyEvent?): Boolean {
            val ev = event ?: return false
            // Never swallow hardware keyboard Ctrl/Meta shortcuts (Ctrl+A/C/V/X/Z,
            // Ctrl+Backspace, Ctrl+Arrows, etc.): forward them to GameActivity/winit.
            if (ev.isCtrlPressed || ev.isMetaPressed) {
                return dispatchKeyToHost(ev)
            }
            val action = ev.action
            if (action != KeyEvent.ACTION_DOWN && action != KeyEvent.ACTION_UP) {
                return dispatchKeyToHost(ev)
            }
            val pressed = action == KeyEvent.ACTION_DOWN
            when (val keyCode = ev.keyCode) {
                KeyEvent.KEYCODE_DPAD_LEFT,
                KeyEvent.KEYCODE_DPAD_RIGHT,
                KeyEvent.KEYCODE_DPAD_UP,
                KeyEvent.KEYCODE_DPAD_DOWN -> {
                    if (ev.isShiftPressed) {
                        return dispatchKeyToHost(ev)
                    }
                    NativeBridge.onImeKey(keyCode, pressed)
                    return true
                }
                KeyEvent.KEYCODE_DEL,
                KeyEvent.KEYCODE_FORWARD_DEL,
                KeyEvent.KEYCODE_ENTER,
                KeyEvent.KEYCODE_NUMPAD_ENTER,
                KeyEvent.KEYCODE_ESCAPE -> {
                    if (pressed &&
                        (keyCode == KeyEvent.KEYCODE_ENTER || keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER) &&
                        composingText.isNotEmpty()
                    ) {
                        val committed = composingText
                        composingText = ""
                        NativeBridge.onImeCommit(committed)
                    }
                    NativeBridge.onImeKey(keyCode, pressed)
                    return true
                }
            }
            val ch = ev.unicodeChar
            if (ch != 0 && (ch and KeyCharacterMap.COMBINING_ACCENT) == 0 && ch >= 0x20) {
                if (pressed) {
                    composingText = ""
                    NativeBridge.onImeCommit(String(Character.toChars(ch)))
                }
                return true
            }
            return dispatchKeyToHost(ev)
        }

        override fun performEditorAction(editorAction: Int): Boolean {
            if (composingText.isNotEmpty()) {
                val committed = composingText
                composingText = ""
                NativeBridge.onImeCommit(committed)
            }
            NativeBridge.onImeKey(KeyEvent.KEYCODE_ENTER, true)
            NativeBridge.onImeKey(KeyEvent.KEYCODE_ENTER, false)
            return true
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        NativeBridge.initContext(this)
        NativeBridge.pushSystemLocaleAndCacheDir(this)
        NativeBridge.ensureSslCertDir()
        // Push initial connectivity before super.onCreate() spawns android_main
        // so PhoneConfig.network_offline sees the OS state on cold offline launch.
        syncConnectivityState(force = true)
        super.onCreate(savedInstanceState)
        installLaunchOverlay()

        NativeBridge.initContext(this)
        NativeBridge.attachActivity(this)
        registerPhysicalWifiTracker()
        registerConnectivityTracker()
        syncConnectivityState(force = false)
        ensurePlaybackServiceStarted()
        requestNotificationPermissionIfNeeded()

        onBackPressedDispatcher.addCallback(this, backCallback)
        installInsetsListener()
        syncReducedMotion()
        applyHighRefreshRateHint()
        val launchIntent = intent
        val launchedFromHistory =
            ((launchIntent?.flags ?: 0) and Intent.FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) != 0
        if (savedInstanceState == null && !launchedFromHistory) {
            dispatchIntentUrl(launchIntent)
        } else if (launchIntent?.action == Intent.ACTION_VIEW) {
            scrubConsumedIntent(launchIntent)
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        if (intent.action == Intent.ACTION_VIEW) {
            dispatchIntentUrl(intent)
        } else {
            setIntent(intent)
        }
    }

    private fun scrubConsumedIntent(intent: Intent?) {
        intent?.apply {
            action = null
            data = null
            clipData = null
            replaceExtras(null as Bundle?)
        }
        setIntent(Intent(Intent.ACTION_MAIN))
    }

    private fun dispatchIntentUrl(intent: Intent?) {
        if (intent?.action != Intent.ACTION_VIEW) return
        val url = intent.dataString?.trim().orEmpty()
        scrubConsumedIntent(intent)
        if (url.isEmpty()) return
        // OAuth browser/Custom Tab return link (`nikgob://auth/done`): bringing
        // MainActivity (singleTask) to the front is all that is needed.
        val uri = runCatching { Uri.parse(url) }.getOrNull()
        if (uri?.scheme == "nikgob" && uri.host == "auth") {
            return
        }
        NativeBridge.onOpenUrl(url)
    }

    override fun onStart() {
        super.onStart()
        NativeBridge.setActivityForeground(true)
        NativeBridge.attachActivity(this)
        NativeBridge.onActivityForeground(this)
        syncReducedMotion()
        NativeBridge.onAppForeground(true)
    }

    override fun onResume() {
        super.onResume()
        NativeBridge.attachActivity(this)
        NativeBridge.onActivityForeground(this)
        syncReducedMotion()
        syncConnectivityState(force = false)
        applyHighRefreshRateHint()
        UpdateInstaller.onActivityResumed(this)
    }

    internal fun ensurePlaybackServiceStarted() {
        NativeBridge.onActivityForeground(this)
    }

    override fun onStop() {
        NativeBridge.onAppForeground(false)
        NativeBridge.setActivityForeground(false)
        super.onStop()
    }

    override fun onDestroy() {
        NativeBridge.setActivityForeground(false)
        mainHandler.removeCallbacksAndMessages(null)
        launchOverlay = null
        ViewCompat.setOnApplyWindowInsetsListener(window.decorView, null)
        unregisterConnectivityTracker()
        unregisterPhysicalWifiTracker()
        NativeBridge.detachActivity(this)
        super.onDestroy()
        imeSurfaceView = null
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
                val online = isCapsOnline(cm, networkCapabilities)
                val metered = online && isCapsMetered(cm, networkCapabilities)
                pushConnectivityState(online, metered, force = false)
            }

            override fun onLost(network: Network) {
                val online = if (cm.activeNetwork == network) false else isNetworkOnline(cm)
                val metered = if (online) isNetworkMetered(cm) else false
                pushConnectivityState(online, metered, force = false)
            }

            override fun onUnavailable() {
                pushConnectivityState(online = false, metered = false, force = false)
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
        val online = isNetworkOnline(cm)
        val metered = online && isNetworkMetered(cm)
        pushConnectivityState(online, metered, force = force)
    }

    private fun isNetworkOnline(cm: ConnectivityManager): Boolean =
        NativeBridge.isNetworkOnline(cm)

    private fun isNetworkMetered(cm: ConnectivityManager): Boolean =
        NativeBridge.isNetworkMetered(cm)

    private fun isCapsOnline(cm: ConnectivityManager, caps: NetworkCapabilities): Boolean =
        NativeBridge.isCapsOnline(cm, caps)

    private fun isCapsMetered(cm: ConnectivityManager, caps: NetworkCapabilities): Boolean =
        NativeBridge.isCapsMetered(cm, caps)

    private fun pushConnectivityState(online: Boolean, metered: Boolean, force: Boolean) {
        val effectiveMetered = online && metered
        synchronized(connectivityLock) {
            if (!force && lastOnlineState == online && lastMeteredState == effectiveMetered) return
            lastOnlineState = online
            lastMeteredState = effectiveMetered
            NativeBridge.markConnectivityReported()
            NativeBridge.onConnectivityChanged(online, effectiveMetered)
        }
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        // Do not wipe cover textures on routine app minimize (TRIM_MEMORY_UI_HIDDEN).
        if (level >= TRIM_MEMORY_BACKGROUND ||
            level == TRIM_MEMORY_RUNNING_LOW ||
            level == TRIM_MEMORY_RUNNING_CRITICAL
        ) {
            NativeBridge.onLowMemory()
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        NativeBridge.onSystemLocaleChanged(java.util.Locale.getDefault().toLanguageTag())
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
        syncConnectivityState(force = false)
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

    /**
     * Requests the highest seamless refresh rate matching the display's active
     * physical resolution on API 30+ so LTPO 90/120 Hz panels do not step down
     * to 60 Hz during UI animations.
     */
    private fun applyHighRefreshRateHint(surface: Surface? = imeSurfaceView?.holder?.surface) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) return
        try {
            val currentDisplay = display ?: window?.decorView?.display ?: return
            val activeMode = currentDisplay.mode
            val bestMode = currentDisplay.supportedModes
                .filter {
                    it.physicalWidth == activeMode.physicalWidth &&
                        it.physicalHeight == activeMode.physicalHeight
                }
                .maxByOrNull { it.refreshRate }
                ?: activeMode
            if (bestMode.refreshRate <= 60.5f) return

            val lp = window.attributes
            if (lp.preferredDisplayModeId != bestMode.modeId) {
                lp.preferredDisplayModeId = bestMode.modeId
                window.attributes = lp
            }

            if (surface != null && surface.isValid) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                    surface.setFrameRate(
                        bestMode.refreshRate,
                        Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
                        Surface.CHANGE_FRAME_RATE_ONLY_IF_SEAMLESS,
                    )
                } else {
                    surface.setFrameRate(
                        bestMode.refreshRate,
                        Surface.FRAME_RATE_COMPATIBILITY_DEFAULT,
                    )
                }
            }
        } catch (_: Throwable) {
        }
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
        val surface = imeSurfaceView ?: mSurfaceView ?: return
        imeSurfaceView?.resetComposing()
        if (wants) {
            surface.isFocusable = true
            surface.isFocusableInTouchMode = true
            surface.requestFocus()
            imm.restartInput(surface)
            imm.showSoftInput(surface, InputMethodManager.SHOW_IMPLICIT)
        } else {
            imm.hideSoftInputFromWindow(surface.windowToken, 0)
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

    private fun isSensitiveClipboardText(text: String): Boolean {
        val lower = text.lowercase()
        return lower.contains("nkm1") ||
            lower.contains("nkj1") ||
            lower.contains("/pair#") ||
            lower.contains("nikgob://pair") ||
            lower.contains("tv-pair")
    }

    fun applyCopyToClipboard(text: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        val clip = ClipData.newPlainText("music.nikgob", text)
        if (isSensitiveClipboardText(text)) {
            val key = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                ClipDescription.EXTRA_IS_SENSITIVE
            } else {
                "android.content.extra.IS_SENSITIVE"
            }
            clip.description.extras = PersistableBundle().apply {
                putBoolean(key, true)
            }
        }
        cm.setPrimaryClip(clip)
    }

    fun applyInstallUpdate(path: String, fallbackUrl: String) {
        UpdateInstaller.installOrOpen(this, path, fallbackUrl)
    }
}
