package dev.nikgob.music

import android.annotation.SuppressLint
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebResourceError
import android.webkit.WebResourceRequest
import android.webkit.WebStorage
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.OnBackPressedCallback
import androidx.appcompat.app.AppCompatActivity
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat

/** Sign in on SoundCloud's own site and return just its OAuth cookie. */
class SoundCloudLoginActivity : AppCompatActivity() {
    companion object {
        const val EXTRA_ATTEMPT_ID = "dev.nikgob.music.EXTRA_ATTEMPT_ID"
        private const val SITE = "https://soundcloud.com"
        private const val COOKIE = "oauth_token"

        // WebView shares its cookie jar with YouTube. Expire only SoundCloud cookies.
        fun clearCookies() {
            val cm = CookieManager.getInstance()
            for (origin in listOf(SITE, "https://secure.soundcloud.com", "https://m.soundcloud.com")) {
                val names = cm.getCookie("$origin/").orEmpty().split(';')
                    .map { it.substringBefore('=').trim() }
                    .filter { it.isNotEmpty() }
                    .toSet() + COOKIE
                for (name in names) {
                    val expired = "$name=; Max-Age=0; Path=/; Secure"
                    cm.setCookie("$origin/", expired)
                    cm.setCookie("$origin/", "$expired; Domain=.soundcloud.com")
                }
                WebStorage.getInstance().deleteOrigin(origin)
            }
            cm.flush()
        }
    }

    private var webView: WebView? = null
    private var attemptId: Long = 0L
    private var delivered = false

    // A single-page sign-in can finish without navigating or firing onPageFinished.
    private val poll = object : Runnable {
        override fun run() {
            val view = webView ?: return
            if (delivered || isFinishing || isDestroyed) return
            val uri = Uri.parse(view.url.orEmpty())
            val host = uri.host.orEmpty().lowercase()
            if (uri.scheme == "https" && (host == "soundcloud.com" || host.endsWith(".soundcloud.com"))) {
                val cookie = CookieManager.getInstance().getCookie("$SITE/").orEmpty()
                    .split(';').map { it.trim() }
                    .firstOrNull { it.startsWith("$COOKIE=") && it.substringAfter('=').isNotBlank() }
                if (cookie != null) {
                    deliver(NativeBridge.LOGIN_OK, cookie)
                    return
                }
            }
            view.postDelayed(this, 500)
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        super.onCreate(savedInstanceState)
        attemptId = intent.getLongExtra(EXTRA_ATTEMPT_ID, 0L)
        if (!NativeBridge.attachSoundCloudLogin(attemptId, this)) {
            delivered = true
            finish()
            return
        }
        val density = resources.displayMetrics.density
        fun dp(value: Int) = (value * density).toInt()
        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#141218"))
        }
        val header = LinearLayout(this).apply {
            gravity = Gravity.CENTER_VERTICAL
            setBackgroundColor(Color.parseColor("#1D1B20"))
        }
        header.addView(ImageButton(this).apply {
            setImageResource(android.R.drawable.ic_menu_close_clear_cancel)
            setBackgroundColor(Color.TRANSPARENT)
            setColorFilter(Color.WHITE)
            setPadding(dp(12), dp(12), dp(12), dp(12))
            contentDescription = getString(android.R.string.cancel)
            setOnClickListener { finish() }
        })
        header.addView(TextView(this).apply {
            text = "SoundCloud"
            setTextColor(Color.WHITE)
            textSize = 18f
            setPadding(dp(8), 0, 0, 0)
        })
        root.addView(header)
        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            val ime = insets.getInsets(WindowInsetsCompat.Type.ime())
            header.setPadding(dp(8), bars.top + dp(6), dp(16), dp(8))
            root.setPadding(bars.left, 0, bars.right, maxOf(bars.bottom, ime.bottom))
            insets
        }
        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                val view = webView
                if (view != null && view.canGoBack()) {
                    view.goBack()
                } else {
                    finish()
                }
            }
        })
        try {
            val view = WebView(this)
            webView = view
            view.settings.javaScriptEnabled = true
            view.settings.domStorageEnabled = true
            view.settings.allowFileAccess = false
            view.settings.allowContentAccess = false
            // Strip "; wv" marker so Google does not refuse embedded WebView sign-in.
            view.settings.userAgentString = view.settings.userAgentString.replace("; wv", "")
            CookieManager.getInstance().apply {
                setAcceptCookie(true)
                setAcceptThirdPartyCookies(view, true)
            }
            // A rejected or expired cookie must never be resubmitted on retry.
            if (savedInstanceState == null) {
                clearCookies()
            }
            view.webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView?,
                    request: WebResourceRequest?,
                ): Boolean {
                    val url = request?.url ?: return true
                    return url.scheme?.lowercase() != "https"
                }

                override fun onReceivedError(
                    view: WebView?,
                    request: WebResourceRequest?,
                    error: WebResourceError?,
                ) {
                    if (request?.isForMainFrame == true) deliver(NativeBridge.LOGIN_ERROR)
                }

                override fun onPageFinished(view: WebView?, url: String?) {
                    super.onPageFinished(view, url)
                    val safeUrl = url ?: return
                    val uri = try {
                        Uri.parse(safeUrl)
                    } catch (_: Throwable) {
                        return
                    }
                    val host = uri.host?.lowercase() ?: return
                    val path = uri.path?.lowercase().orEmpty()
                    if ((host == "accounts.google.com" || host.endsWith(".accounts.google.com")) &&
                        (path.contains("rejected") || path.contains("disallowed"))
                    ) {
                        deliver(NativeBridge.LOGIN_REFUSED)
                    }
                }
            }
            root.addView(view, LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f))
            setContentView(root)
            view.loadUrl("$SITE/signin")
            view.post(poll)
        } catch (_: RuntimeException) {
            deliver(NativeBridge.LOGIN_ERROR)
        }
    }

    override fun onResume() {
        super.onResume()
        val view = webView
        if (view != null && !delivered && !isFinishing) {
            view.removeCallbacks(poll)
            view.post(poll)
        }
    }

    override fun onPause() {
        webView?.removeCallbacks(poll)
        super.onPause()
    }

    private fun deliver(status: Int, cookie: String = "") {
        if (delivered) return
        delivered = true
        webView?.removeCallbacks(poll)
        NativeBridge.finishSoundCloudLogin(attemptId, status, cookie)
        finish()
    }

    override fun onDestroy() {
        NativeBridge.detachSoundCloudLogin(attemptId, this)
        webView?.apply {
            removeCallbacks(poll)
            stopLoading()
            (parent as? ViewGroup)?.removeView(this)
            destroy()
        }
        webView = null
        if (isFinishing) {
            if (!delivered && attemptId > 0L) {
                delivered = true
                NativeBridge.finishSoundCloudLogin(attemptId, NativeBridge.LOGIN_CLOSED, "")
            }
            if (NativeBridge.shouldClearSoundCloudCookies(attemptId)) {
                runCatching { clearCookies() }
            }
        }
        super.onDestroy()
    }
}
