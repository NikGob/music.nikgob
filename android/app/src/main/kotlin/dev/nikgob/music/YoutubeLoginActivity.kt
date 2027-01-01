package dev.nikgob.music

import android.annotation.SuppressLint
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebResourceError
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

/**
 * In-app Google sign-in WebView for YouTube Music.
 * Captures the real YouTube Music session cookies (SAPISID + LOGIN_INFO)
 * once Google redirects back to music.youtube.com and hands them to Rust.
 */
class YoutubeLoginActivity : AppCompatActivity() {

    companion object {
        const val EXTRA_ATTEMPT_ID = "dev.nikgob.music.EXTRA_ATTEMPT_ID"
        private const val START_URL =
            "https://accounts.google.com/ServiceLogin?service=youtube&continue=https%3A%2F%2Fmusic.youtube.com%2F"
        private const val COOKIE_POLL_MS = 500L

        private val YOUTUBE_AUTH_COOKIES = setOf(
            "SAPISID",
            "LOGIN_INFO",
            "SID",
            "HSID",
            "SSID",
            "APISID",
            "__Secure-1PSID",
            "__Secure-3PSID",
            "__Secure-1PAPISID",
            "__Secure-3PAPISID",
            "__Secure-1PSIDTS",
            "__Secure-3PSIDTS",
            "SIDCC",
            "__Secure-1PSIDCC",
            "__Secure-3PSIDCC",
        )

        private val YOUTUBE_ORIGINS = listOf(
            "https://music.youtube.com" to ".youtube.com",
            "https://www.youtube.com" to ".youtube.com",
            "https://youtube.com" to ".youtube.com",
            "https://accounts.google.com" to ".google.com",
            "https://www.google.com" to ".google.com",
            "https://google.com" to ".google.com",
        )

        // WebView shares its cookie jar with SoundCloud. Expire only YouTube
        // and Google auth cookies so other streaming sign-ins remain intact.
        fun clearCookies() {
            val cm = CookieManager.getInstance()
            for ((origin, parentDomain) in YOUTUBE_ORIGINS) {
                val names = cm.getCookie("$origin/").orEmpty().split(';')
                    .map { it.substringBefore('=').trim() }
                    .filter { it.isNotEmpty() }
                    .toSet() + YOUTUBE_AUTH_COOKIES
                for (name in names) {
                    val expired = "$name=; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=0; Path=/; Secure"
                    cm.setCookie("$origin/", expired)
                    if (!name.startsWith("__Host-")) {
                        cm.setCookie("$origin/", "$expired; Domain=$parentDomain")
                    }
                }
                WebStorage.getInstance().deleteOrigin(origin)
            }
            cm.flush()
        }
    }

    private var webView: WebView? = null
    private var attemptId: Long = 0L
    private var delivered = false

    // A single-page sign-in on music.youtube.com can finish without navigating or firing onPageFinished.
    private val poll = object : Runnable {
        override fun run() {
            val view = webView ?: return
            if (delivered || isFinishing || isDestroyed) return
            val currentUrl = view.url.orEmpty()
            if (currentUrl.isNotEmpty()) {
                checkUrl(currentUrl)
            }
            if (!delivered && !isFinishing && !isDestroyed) {
                view.postDelayed(this, COOKIE_POLL_MS)
            }
        }
    }

    @SuppressLint("SetJavaScriptEnabled")
    override fun onCreate(savedInstanceState: Bundle?) {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        super.onCreate(savedInstanceState)
        attemptId = intent.getLongExtra(EXTRA_ATTEMPT_ID, 0L)
        if (!NativeBridge.attachLoginActivity(attemptId, this)) {
            delivered = true
            finish()
            return
        }

        val density = resources.displayMetrics.density
        val dp = { v: Int -> (v * density).toInt() }

        val root = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#141218"))
        }

        val header = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(8), dp(8), dp(16), dp(8))
            setBackgroundColor(Color.parseColor("#1D1B20"))
        }

        val closeBtn = ImageButton(this).apply {
            setImageResource(android.R.drawable.ic_menu_close_clear_cancel)
            setBackgroundColor(Color.TRANSPARENT)
            setColorFilter(Color.WHITE)
            setPadding(dp(12), dp(12), dp(12), dp(12))
            contentDescription = getString(android.R.string.cancel)
            setOnClickListener { finish() }
        }
        val title = TextView(this).apply {
            text = "YouTube Music"
            setTextColor(Color.WHITE)
            textSize = 18f
            setPadding(dp(8), 0, 0, 0)
        }
        header.addView(closeBtn)
        header.addView(title)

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
            val cm = CookieManager.getInstance()
            cm.setAcceptCookie(true)

            val wv = WebView(this).apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    0,
                    1f,
                )
                settings.javaScriptEnabled = true
                settings.domStorageEnabled = true
                settings.allowFileAccess = false
                settings.allowContentAccess = false
                // Strip "; wv" marker so Google does not refuse embedded WebView sign-in.
                settings.userAgentString = settings.userAgentString.replace("; wv", "")
                cm.setAcceptThirdPartyCookies(this, true)
                webViewClient = object : WebViewClient() {
                    override fun shouldOverrideUrlLoading(
                        view: WebView?,
                        request: WebResourceRequest?,
                    ): Boolean {
                        val url = request?.url ?: return true
                        if (url.scheme?.lowercase() != "https") return true
                        checkUrl(url.toString())
                        return false
                    }

                    override fun onReceivedError(
                        view: WebView?,
                        request: WebResourceRequest?,
                        error: WebResourceError?,
                    ) {
                        if (request?.isForMainFrame == true) deliver(NativeBridge.LOGIN_ERROR, "")
                    }

                    override fun onPageFinished(view: WebView?, url: String?) {
                        super.onPageFinished(view, url)
                        if (url != null) checkUrl(url)
                    }
                }
            }
            webView = wv

            root.addView(header)
            root.addView(wv)
            setContentView(root)
            if (savedInstanceState == null) {
                clearCookies()
            }
            wv.loadUrl(START_URL)
            wv.postDelayed(poll, COOKIE_POLL_MS)
        } catch (_: RuntimeException) {
            deliver(NativeBridge.LOGIN_ERROR, "")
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

    private fun checkUrl(url: String) {
        if (delivered) return
        val uri = try {
            Uri.parse(url)
        } catch (_: Throwable) {
            return
        }
        val scheme = uri.scheme?.lowercase() ?: return
        val host = uri.host?.lowercase() ?: return
        val path = uri.path?.lowercase() ?: ""
        if (scheme == "https" &&
            (host == "accounts.google.com" || host.endsWith(".accounts.google.com")) &&
            (path.contains("rejected") || path.contains("disallowed"))
        ) {
            deliver(NativeBridge.LOGIN_REFUSED, "")
            return
        }
        if (scheme == "https" && host == "music.youtube.com") {
            val cm = CookieManager.getInstance()
            val cookies = cm.getCookie("https://music.youtube.com/") ?: ""
            if (hasRequiredCookies(cookies)) {
                cm.flush()
                deliver(NativeBridge.LOGIN_OK, cookies)
            }
        }
    }

    private fun hasRequiredCookies(cookieHeader: String): Boolean {
        var hasSapisid = false
        var hasLoginInfo = false
        for (part in cookieHeader.split(';')) {
            val trimmed = part.trim()
            val eq = trimmed.indexOf('=')
            if (eq <= 0) continue
            val name = trimmed.substring(0, eq).trim()
            val value = trimmed.substring(eq + 1).trim()
            if (value.isEmpty()) continue
            if (name == "SAPISID") {
                hasSapisid = true
            } else if (name == "LOGIN_INFO") {
                hasLoginInfo = true
            }
        }
        return hasSapisid && hasLoginInfo
    }

    private fun deliver(status: Int, cookies: String) {
        if (delivered) return
        delivered = true
        webView?.removeCallbacks(poll)
        NativeBridge.finishYoutubeLogin(attemptId, status, cookies)
        finish()
    }

    override fun onDestroy() {
        NativeBridge.detachLoginActivity(attemptId, this)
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
                NativeBridge.finishYoutubeLogin(attemptId, NativeBridge.LOGIN_CLOSED, "")
            }
            if (NativeBridge.shouldClearYoutubeCookies(attemptId)) {
                runCatching { clearCookies() }
            }
        }
        super.onDestroy()
    }
}
