package dev.nikgob.music

import android.Manifest
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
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

/**
 * Minimal Activity host for the native Rust UI (eframe / egui / OpenGL ES).
 * Only bridges Android window insets, IME, system bar icon contrast, clipboard,
 * predictive back and foreground lifecycle to Rust.
 */
class MainActivity : GameActivity() {

    private val backCallback = object : OnBackPressedCallback(false) {
        override fun handleOnBackPressed() {
            NativeBridge.onBackPressed()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        super.onCreate(savedInstanceState)

        NativeBridge.attachActivity(this)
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

    override fun onDestroy() {
        NativeBridge.attachActivity(null)
        super.onDestroy()
    }

    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        if (level >= TRIM_MEMORY_UI_HIDDEN) {
            NativeBridge.onLowMemory()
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

    fun applyCanGoBack(can: Boolean) {
        backCallback.isEnabled = can
    }

    fun applyCopyToClipboard(text: String) {
        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager ?: return
        cm.setPrimaryClip(ClipData.newPlainText("music.nikgob", text))
    }
}
