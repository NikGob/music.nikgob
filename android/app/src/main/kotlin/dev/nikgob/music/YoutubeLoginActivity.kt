package dev.nikgob.music

import android.annotation.SuppressLint
import android.graphics.Color
import android.net.Uri
import android.os.Bundle
import android.view.Gravity
import android.view.ViewGroup
import android.webkit.CookieManager
import android.webkit.WebResourceRequest
import android.webkit.WebView
import android.webkit.WebViewClient
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.TextView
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
    }

    private var webView: WebView? = null
    private var attemptId: Long = 0L
    private var delivered = false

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
            header.setPadding(dp(8), bars.top + dp(6), dp(16), dp(8))
            root.setPadding(0, 0, 0, bars.bottom)
            insets
        }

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
            // Strip "; wv" marker so Google does not refuse embedded WebView sign-in.
            settings.userAgentString = settings.userAgentString.replace("; wv", "")
            cm.setAcceptThirdPartyCookies(this, true)
            webViewClient = object : WebViewClient() {
                override fun shouldOverrideUrlLoading(
                    view: WebView?,
                    request: WebResourceRequest?,
                ): Boolean {
                    request?.url?.toString()?.let { checkUrl(it) }
                    return false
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
        wv.loadUrl(START_URL)
    }

    private fun checkUrl(url: String) {
        if (delivered) return
        val uri = try {
            Uri.parse(url)
        } catch (_: Throwable) {
            return
        }
        val host = uri.host?.lowercase() ?: return
        val path = uri.path?.lowercase() ?: ""
        if (host.contains("accounts.google.") && (path.contains("rejected") || path.contains("disallowed"))) {
            deliver(NativeBridge.LOGIN_REFUSED, "")
            return
        }
        if (host == "music.youtube.com") {
            val cm = CookieManager.getInstance()
            val cookies = cm.getCookie("https://music.youtube.com/") ?: ""
            if (cookies.contains("SAPISID=") && cookies.contains("LOGIN_INFO=")) {
                cm.flush()
                deliver(NativeBridge.LOGIN_OK, cookies)
            }
        }
    }

    private fun deliver(status: Int, cookies: String) {
        if (delivered) return
        delivered = true
        NativeBridge.onYoutubeLoginResult(attemptId, status, cookies)
        finish()
    }

    override fun onDestroy() {
        NativeBridge.detachLoginActivity(attemptId, this)
        if (!delivered && attemptId > 0L) {
            delivered = true
            NativeBridge.onYoutubeLoginResult(attemptId, NativeBridge.LOGIN_CLOSED, "")
        }
        webView?.destroy()
        webView = null
        super.onDestroy()
    }
}
