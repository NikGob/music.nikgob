package dev.nikgob.music

import android.Manifest
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ImageFormat
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Path
import android.graphics.RectF
import android.graphics.SurfaceTexture
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.RippleDrawable
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.hardware.camera2.CaptureRequest
import android.media.ImageReader
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.provider.Settings
import android.util.Log
import android.util.Size
import android.util.TypedValue
import android.view.Gravity
import android.view.HapticFeedbackConstants
import android.view.Surface
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.ImageButton
import android.widget.LinearLayout
import android.widget.TextView
import androidx.activity.result.contract.ActivityResultContracts
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.ContextCompat
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import com.google.zxing.BinaryBitmap
import com.google.zxing.DecodeHintType
import com.google.zxing.PlanarYUVLuminanceSource
import com.google.zxing.ReaderException
import com.google.zxing.common.GlobalHistogramBinarizer
import com.google.zxing.common.HybridBinarizer
import com.google.zxing.qrcode.QRCodeReader
import java.nio.Buffer
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.abs
import kotlin.math.max
import kotlin.math.min

/**
 * Offline QR scanner for Mesh invitations, Join-Me codes and TV codes.
 *
 * Camera2 streams a preview into a [TextureView] and ~720p YUV frames into an
 * [ImageReader]; the luminance plane of each frame (throttled to ~12 fps) is
 * decoded on a background thread with ZXing restricted to QR codes. Rust
 * validates every payload, so unrelated codes only show a short hint. A valid
 * code is handed to the regular deep-link path and the scanner closes.
 */
class QrScannerActivity : AppCompatActivity() {

    companion object {
        const val EXTRA_STRINGS = "dev.nikgob.music.EXTRA_QR_STRINGS"
        private const val TAG = "nikgob"
        private const val DECODE_INTERVAL_MS = 80L
        private const val HINT_MS = 1800L
        private const val AF_RETRIGGER_MS = 3000L
        private const val DESTROY_OPEN_TIMEOUT_MS = 2000L
        private const val MAX_ANALYSIS_PIXELS = 1280 * 720
        private const val MAX_PREVIEW_PIXELS = 1920 * 1080
        private const val SCRIM = 0x99000000.toInt()
        private const val PRIMARY = 0xFFD0BCFF.toInt()
        private const val ON_PRIMARY = 0xFF381E72.toInt()
        private const val INVERSE_SURFACE = 0xFFE6E0E9.toInt()
        private const val INVERSE_ON_SURFACE = 0xFF322F35.toInt()
    }

    /** Labels in the app's own language, sent by Rust; English if missing. */
    private class Labels(raw: String?, fallbackRussian: Boolean) {
        private val lines = raw.orEmpty().split('\n').map { it.trim() }
        private fun at(i: Int, fallback: String) = lines.getOrNull(i)?.takeIf { it.isNotEmpty() } ?: fallback
        private val isRussian = lines.any { line -> line.any { ch -> ch in '\u0400'..'\u04FF' } } ||
            (lines.all { it.isEmpty() } && fallbackRussian)

        val aim = at(0, "Point the camera at a music.nikgob QR code")
        val notNikgob = at(1, "This isn\u2019t a music.nikgob QR code")
        val noPermission = at(2, "Allow camera access to scan QR codes")
        val allow = at(3, "Allow")
        val openSettings = at(4, "Open settings")
        val noCamera = at(5, "Camera unavailable")
        val torchOn = at(6, "Turn on flashlight")
        val torchOff = at(7, "Turn off flashlight")
        val close = at(8, "Close")
        val retry = at(9, if (isRussian) "Повторить" else "Retry")
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private lateinit var labels: Labels
    private lateinit var root: FrameLayout
    private lateinit var textureView: TextureView
    private lateinit var viewfinder: ViewfinderView
    private lateinit var hintColumn: LinearLayout
    private lateinit var notice: TextView
    private lateinit var closeButton: ImageButton
    private lateinit var torchButton: ImageButton
    private lateinit var blockedPanel: LinearLayout
    private lateinit var blockedText: TextView
    private lateinit var blockedAction: TextView

    // Dedicated lifetime threads: all Camera2 ownership runs sequentially on
    // cameraThread, and all ZXing frame decoding runs on decodeThread.
    private lateinit var cameraThread: HandlerThread
    private lateinit var cameraHandler: Handler
    private lateinit var decodeThread: HandlerThread
    private lateinit var decodeHandler: Handler

    // Monotonic session generation incremented on every open/teardown/pause.
    // Stale Camera2 callbacks, frames, and UI deliveries are discarded immediately.
    private val sessionGen = AtomicLong(0L)
    private val delivered = AtomicBoolean(false)
    @Volatile
    private var resumed = false
    @Volatile
    private var previewSize: Size? = null
    @Volatile
    private var sensorOrientation = 90

    // Main-thread-only UI state.
    private var activeSessionSurface: SurfaceTexture? = null
    private var hasFlash = false
    private var sessionReady = false
    private var torchOn = false
    private var torchSeq = 0L
    private var insetTop = 0
    private var insetBottom = 0
    private var insetLeft = 0
    private var insetRight = 0

    // Camera-thread-only state (never mutated off cameraThread).
    private var cameraDevice: CameraDevice? = null
    private var session: CameraCaptureSession? = null
    private var requestBuilder: CaptureRequest.Builder? = null
    private var previewSurface: Surface? = null
    private var boundSurfaceTexture: SurfaceTexture? = null
    private var imageReader: ImageReader? = null
    private var analysisSize: Size? = null
    private var focusMode: Int? = null
    private var cameraHasFlash = false
    private var pendingOpenGen: Long? = null
    private var destroyRequested = false
    private var threadsQuit = false
    private var afRetriggerRunnable: Runnable? = null
    private var destroyFallbackRunnable: Runnable? = null

    private val hideNotice = Runnable {
        notice.animate().alpha(0f).setDuration(200L).start()
    }

    private val permissionRequest =
        registerForActivityResult(ActivityResultContracts.RequestPermission()) { granted ->
            if (granted) {
                showScanner()
                startCameraIfReady()
            } else {
                showPermissionBlocked()
            }
        }

    override fun onCreate(savedInstanceState: Bundle?) {
        WindowCompat.setDecorFitsSystemWindows(window, false)
        super.onCreate(savedInstanceState)
        val fallbackRussian = resources.configuration.locales
            .get(0)
            ?.language
            ?.equals("ru", ignoreCase = true) == true
        labels = Labels(intent.getStringExtra(EXTRA_STRINGS), fallbackRussian)
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        WindowCompat.getInsetsController(window, window.decorView).apply {
            isAppearanceLightStatusBars = false
            isAppearanceLightNavigationBars = false
        }

        cameraThread = HandlerThread("nikgob-camera").also { it.start() }
        cameraHandler = Handler(cameraThread.looper)
        decodeThread = HandlerThread("nikgob-qr-decode").also { it.start() }
        decodeHandler = Handler(decodeThread.looper)

        buildViews()
        setContentView(root)
        if (!hasCameraPermission() && savedInstanceState == null) {
            permissionRequest.launch(Manifest.permission.CAMERA)
        } else if (!hasCameraPermission()) {
            showPermissionBlocked()
        }
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        if (hasCameraPermission()) {
            showScanner()
            startCameraIfReady()
        } else if (blockedPanel.visibility != View.VISIBLE) {
            showPermissionBlocked()
        }
    }

    override fun onPause() {
        resumed = false
        activeSessionSurface = null
        sessionReady = false
        torchOn = false
        torchSeq++
        sessionGen.incrementAndGet()
        mainHandler.removeCallbacks(hideNotice)
        notice.animate().cancel()
        notice.alpha = 0f
        torchButton.isEnabled = false
        torchButton.visibility = View.GONE
        updateTorchButton()
        cameraHandler.post { closeCameraOnThread() }
        super.onPause()
    }

    override fun onDestroy() {
        resumed = false
        activeSessionSurface = null
        sessionGen.incrementAndGet()
        mainHandler.removeCallbacksAndMessages(null)
        cameraHandler.post { destroyCameraOnThread() }
        super.onDestroy()
    }

    private fun hasCameraPermission(): Boolean =
        ContextCompat.checkSelfPermission(this, Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    private fun dp(value: Float): Int =
        TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_DIP, value, resources.displayMetrics).toInt()

    // ------------------------------------------------------------------ views

    private fun roundButton(icon: Int, description: String, fill: Int): ImageButton =
        ImageButton(this).apply {
            setImageResource(icon)
            imageTintList = ColorStateList.valueOf(Color.WHITE)
            scaleType = android.widget.ImageView.ScaleType.CENTER
            contentDescription = description
            val fillShape = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(fill)
            }
            val maskShape = GradientDrawable().apply {
                shape = GradientDrawable.OVAL
                setColor(Color.WHITE)
            }
            background = RippleDrawable(ColorStateList.valueOf(0x33FFFFFF), fillShape, maskShape)
        }

    private fun buildViews() {
        root = FrameLayout(this).apply { setBackgroundColor(Color.BLACK) }
        textureView = TextureView(this).apply {
            surfaceTextureListener = object : TextureView.SurfaceTextureListener {
                override fun onSurfaceTextureAvailable(surface: SurfaceTexture, width: Int, height: Int) {
                    applyTransform()
                    startCameraIfReady()
                }

                override fun onSurfaceTextureSizeChanged(surface: SurfaceTexture, width: Int, height: Int) {
                    applyTransform()
                }

                override fun onSurfaceTextureDestroyed(surface: SurfaceTexture): Boolean {
                    if (activeSessionSurface === surface) {
                        activeSessionSurface = null
                    }
                    sessionReady = false
                    torchOn = false
                    torchSeq++
                    sessionGen.incrementAndGet()
                    torchButton.isEnabled = false
                    torchButton.visibility = View.GONE
                    updateTorchButton()
                    val posted = cameraHandler.post { teardownSessionAndReleaseSurfaceOnThread(surface) }
                    // When posted to cameraThread, we release the SurfaceTexture there right after
                    // closing the capture session and preview Surface.
                    return !posted
                }

                override fun onSurfaceTextureUpdated(surface: SurfaceTexture) {}
            }
            setOnClickListener {
                if (!sessionReady) return@setOnClickListener
                val gen = sessionGen.get()
                cameraHandler.post { retriggerAutofocusIfAutoOnThread(gen) }
            }
        }
        root.addView(textureView, FrameLayout.LayoutParams(MATCH, MATCH))

        viewfinder = ViewfinderView(this)
        root.addView(viewfinder, FrameLayout.LayoutParams(MATCH, MATCH))

        hintColumn = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(dp(32f), 0, dp(32f), 0)
        }
        hintColumn.addView(TextView(this).apply {
            text = labels.aim
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            gravity = Gravity.CENTER
            setShadowLayer(dp(4f).toFloat(), 0f, 0f, 0x80000000.toInt())
        }, LinearLayout.LayoutParams(WRAP, WRAP))
        notice = TextView(this).apply {
            text = labels.notNikgob
            setTextColor(INVERSE_ON_SURFACE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            gravity = Gravity.CENTER
            setPadding(dp(16f), dp(10f), dp(16f), dp(10f))
            background = GradientDrawable().apply {
                cornerRadius = dp(8f).toFloat()
                setColor(INVERSE_SURFACE)
            }
            alpha = 0f
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_YES
            accessibilityLiveRegion = View.ACCESSIBILITY_LIVE_REGION_POLITE
        }
        hintColumn.addView(notice, LinearLayout.LayoutParams(WRAP, WRAP).apply { topMargin = dp(16f) })
        root.addView(hintColumn, FrameLayout.LayoutParams(MATCH, WRAP, Gravity.TOP))

        closeButton = roundButton(R.drawable.ic_scan_close, labels.close, 0x66000000).apply {
            setOnClickListener { finish() }
        }
        root.addView(closeButton, FrameLayout.LayoutParams(dp(48f), dp(48f), Gravity.TOP or Gravity.START))

        torchButton = roundButton(R.drawable.ic_scan_flash_on, labels.torchOn, 0x33FFFFFF).apply {
            isEnabled = false
            visibility = View.GONE
            setOnClickListener { toggleTorch() }
        }
        root.addView(torchButton, FrameLayout.LayoutParams(dp(56f), dp(56f), Gravity.BOTTOM or Gravity.CENTER_HORIZONTAL))

        blockedPanel = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            setPadding(dp(32f), 0, dp(32f), 0)
            visibility = View.GONE
        }
        blockedText = TextView(this).apply {
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 16f)
            gravity = Gravity.CENTER
        }
        blockedPanel.addView(blockedText, LinearLayout.LayoutParams(WRAP, WRAP))
        blockedAction = TextView(this).apply {
            setTextColor(ON_PRIMARY)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            typeface = Typeface.create("sans-serif-medium", Typeface.NORMAL)
            gravity = Gravity.CENTER
            minHeight = dp(40f)
            minWidth = dp(120f)
            setPadding(dp(24f), dp(10f), dp(24f), dp(10f))
            isClickable = true
            isFocusable = true
            val pill = GradientDrawable().apply {
                cornerRadius = dp(20f).toFloat()
                setColor(PRIMARY)
            }
            background = RippleDrawable(ColorStateList.valueOf(0x1F381E72), pill, null)
        }
        blockedPanel.addView(blockedAction, LinearLayout.LayoutParams(WRAP, WRAP).apply { topMargin = dp(24f) })
        root.addView(blockedPanel, FrameLayout.LayoutParams(MATCH, MATCH))

        root.addOnLayoutChangeListener { _, left, top, right, bottom, oldLeft, oldTop, oldRight, oldBottom ->
            if (right - left != oldRight - oldLeft || bottom - top != oldBottom - oldTop) {
                updateScannerLayout()
            }
        }

        ViewCompat.setOnApplyWindowInsetsListener(root) { _, insets ->
            val bars = insets.getInsets(
                WindowInsetsCompat.Type.systemBars() or WindowInsetsCompat.Type.displayCutout()
            )
            insetTop = bars.top
            insetBottom = bars.bottom
            insetLeft = bars.left
            insetRight = bars.right
            (closeButton.layoutParams as FrameLayout.LayoutParams).apply {
                topMargin = bars.top + dp(8f)
                marginStart = bars.left + dp(8f)
            }
            blockedPanel.setPadding(
                max(dp(32f), bars.left + dp(16f)),
                bars.top + dp(64f),
                max(dp(32f), bars.right + dp(16f)),
                bars.bottom + dp(24f),
            )
            closeButton.requestLayout()
            updateScannerLayout()
            insets
        }
    }

    /**
     * Dynamically measures the hint + rejection notice block and clamps the
     * viewfinder square and vertical offsets so nothing overlaps on compact
     * viewports (e.g. 360x568 dp with 48 dp bottom insets) or tall displays.
     */
    private fun updateScannerLayout() {
        val w = root.width
        val h = root.height
        if (w <= 0 || h <= 0) return

        val density = resources.displayMetrics.density
        val closeBottom = insetTop + dp(8f) + dp(48f)
        val topBound = closeBottom + dp(12f)
        val compactHeight = h < dp(640f)

        val torchVisible = torchButton.visibility == View.VISIBLE
        val torchBottomMargin = insetBottom + dp(if (compactHeight) 16f else 32f)
        val torchLp = torchButton.layoutParams as FrameLayout.LayoutParams
        if (torchLp.bottomMargin != torchBottomMargin) {
            torchLp.bottomMargin = torchBottomMargin
            torchButton.layoutParams = torchLp
        }

        val torchHeight = dp(56f)
        val bottomBound = if (torchVisible) {
            h - torchBottomMargin - torchHeight - dp(if (compactHeight) 10f else 16f)
        } else {
            h - insetBottom - dp(16f)
        }

        val noticeTopMargin = dp(if (compactHeight) 10f else 16f)
        val noticeLp = notice.layoutParams as LinearLayout.LayoutParams
        if (noticeLp.topMargin != noticeTopMargin) {
            noticeLp.topMargin = noticeTopMargin
            notice.layoutParams = noticeLp
        }

        val horizPad = dp(if (compactHeight) 24f else 32f)
        hintColumn.setPadding(
            max(horizPad, insetLeft + dp(16f)),
            0,
            max(horizPad, insetRight + dp(16f)),
            0,
        )

        val widthSpec = View.MeasureSpec.makeMeasureSpec(w, View.MeasureSpec.EXACTLY)
        val heightSpec = View.MeasureSpec.makeMeasureSpec(max(0, h - topBound), View.MeasureSpec.AT_MOST)
        hintColumn.measure(widthSpec, heightSpec)
        val hintHeight = hintColumn.measuredHeight

        val desiredHintGap = dp(if (compactHeight) 14f else 24f)
        val minHintGap = dp(8f)
        val availableSpan = max(0, bottomBound - topBound)
        val hintGap = if (availableSpan - hintHeight - desiredHintGap >= dp(140f)) {
            desiredHintGap
        } else {
            minHintGap
        }

        val availForFrame = (availableSpan - hintHeight - hintGap).toFloat().coerceAtLeast(0f)
        val maxSide = min(min(w, h) * 0.68f, 300f * density)
        val side = min(maxSide, availForFrame)

        val idealTop = h * 0.44f - side / 2f
        val minTop = topBound.toFloat()
        val maxTop = (bottomBound - hintGap - hintHeight - side).coerceAtLeast(minTop)
        val frameTop = idealTop.coerceIn(minTop, maxTop)
        val cx = w / 2f
        val frame = RectF(cx - side / 2f, frameTop, cx + side / 2f, frameTop + side)

        viewfinder.setFrame(frame)
        val maxHintY = (bottomBound - hintHeight).toFloat().coerceAtLeast(frame.bottom)
        hintColumn.translationY = (frame.bottom + hintGap).coerceAtMost(maxHintY)
    }

    private fun showScanner() {
        blockedPanel.visibility = View.GONE
        viewfinder.visibility = View.VISIBLE
        hintColumn.visibility = View.VISIBLE
        val showTorch = sessionReady && hasFlash
        torchButton.isEnabled = showTorch
        torchButton.visibility = if (showTorch) View.VISIBLE else View.GONE
        updateScannerLayout()
    }

    private fun showBlocked(message: String, action: String?, onAction: (() -> Unit)?) {
        blockedText.text = message
        if (action != null && onAction != null) {
            blockedAction.text = action
            blockedAction.setOnClickListener { onAction() }
            blockedAction.visibility = View.VISIBLE
        } else {
            blockedAction.visibility = View.GONE
        }
        viewfinder.visibility = View.GONE
        hintColumn.visibility = View.GONE
        torchButton.isEnabled = false
        torchButton.visibility = View.GONE
        blockedPanel.visibility = View.VISIBLE
    }

    private fun showPermissionBlocked() {
        activeSessionSurface = null
        sessionReady = false
        torchOn = false
        updateTorchButton()
        if (shouldShowRequestPermissionRationale(Manifest.permission.CAMERA)) {
            showBlocked(labels.noPermission, labels.allow) {
                permissionRequest.launch(Manifest.permission.CAMERA)
            }
        } else {
            showBlocked(labels.noPermission, labels.openSettings) {
                runCatching {
                    startActivity(
                        Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS)
                            .setData(Uri.fromParts("package", packageName, null))
                    )
                }
            }
        }
    }

    private fun showCameraError(gen: Long) {
        mainHandler.post {
            if (gen != sessionGen.get() || !resumed || isFinishing || isDestroyed) return@post
            activeSessionSurface = null
            sessionReady = false
            torchOn = false
            torchSeq++
            torchButton.isEnabled = false
            torchButton.visibility = View.GONE
            updateTorchButton()
            showBlocked(labels.noCamera, labels.retry) {
                if (!hasCameraPermission()) {
                    showPermissionBlocked()
                    return@showBlocked
                }
                showScanner()
                startCameraIfReady(forceRestart = true)
            }
        }
    }

    private fun showNotice() {
        if (isFinishing || isDestroyed) return
        mainHandler.removeCallbacks(hideNotice)
        notice.animate().cancel()
        notice.animate().alpha(1f).setDuration(150L).start()
        notice.announceForAccessibility(labels.notNikgob)
        mainHandler.postDelayed(hideNotice, HINT_MS)
    }

    private fun updateTorchButton() {
        val on = torchOn
        torchButton.setImageResource(if (on) R.drawable.ic_scan_flash_off else R.drawable.ic_scan_flash_on)
        torchButton.contentDescription = if (on) labels.torchOff else labels.torchOn
        (torchButton.background as? RippleDrawable)?.getDrawable(0)?.let { layer ->
            (layer as? GradientDrawable)?.setColor(if (on) PRIMARY else 0x33FFFFFF)
        }
        torchButton.imageTintList = ColorStateList.valueOf(if (on) ON_PRIMARY else Color.WHITE)
    }

    // ----------------------------------------------------------------- camera

    private fun startCameraIfReady(forceRestart: Boolean = false) {
        if (!resumed || delivered.get() || isFinishing || isDestroyed) return
        if (!hasCameraPermission() || !textureView.isAvailable) return
        val surface = textureView.surfaceTexture ?: return
        if (!forceRestart && activeSessionSurface === surface) return
        activeSessionSurface = surface
        sessionReady = false
        torchOn = false
        torchSeq++
        torchButton.isEnabled = false
        torchButton.visibility = View.GONE
        updateTorchButton()
        updateScannerLayout()
        val gen = sessionGen.incrementAndGet()
        cameraHandler.post {
            ensureCameraAndSessionOnThread(gen, surface, forceRestart)
        }
    }

    private fun pickCamera(manager: CameraManager): String? {
        val ids = manager.cameraIdList
        return ids.firstOrNull { id ->
            manager.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING) ==
                CameraCharacteristics.LENS_FACING_BACK
        } ?: ids.firstOrNull()
    }

    private fun chooseAnalysisSize(sizes: Array<Size>): Size {
        val fitting = sizes.filter { it.width * it.height <= MAX_ANALYSIS_PIXELS && min(it.width, it.height) >= 480 }
        return fitting.maxByOrNull { it.width * it.height }
            ?: sizes.minByOrNull { abs(it.width * it.height - MAX_ANALYSIS_PIXELS) }
            ?: Size(1280, 720)
    }

    private fun choosePreviewSize(sizes: Array<Size>, aspect: Float): Size {
        val small = sizes.filter { it.width * it.height <= MAX_PREVIEW_PIXELS }
        return small.filter { abs(it.width.toFloat() / it.height - aspect) < 0.02f }.maxByOrNull { it.width * it.height }
            ?: small.maxByOrNull { it.width * it.height }
            ?: sizes.first()
    }

    private fun createImageReaderOnThread(gen: Long, size: Size): ImageReader {
        val decodeSession = DecodeSession(gen)
        return ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2).apply {
            setOnImageAvailableListener({ reader -> decodeSession.onFrame(reader) }, decodeHandler)
        }
    }

    private fun ensureCameraAndSessionOnThread(gen: Long, surface: SurfaceTexture, forceRestart: Boolean) {
        if (gen != sessionGen.get() || destroyRequested || !resumed || delivered.get()) return
        val existingDevice = cameraDevice
        val existingAnalysis = analysisSize
        val existingPreview = previewSize
        if (!forceRestart && existingDevice != null && existingAnalysis != null && existingPreview != null) {
            closeSessionOnlyOnThread()
            imageReader = createImageReaderOnThread(gen, existingAnalysis)
            applyTransform()
            startSessionOnThread(gen, existingDevice, surface)
            return
        }
        closeCameraOnThread()
        openCameraOnThread(gen, surface)
    }

    @SuppressLint("MissingPermission")
    private fun openCameraOnThread(gen: Long, surface: SurfaceTexture) {
        if (gen != sessionGen.get() || destroyRequested || !resumed || delivered.get()) return
        val manager = getSystemService(Context.CAMERA_SERVICE) as? CameraManager
        if (manager == null) {
            showCameraError(gen)
            return
        }
        try {
            val id = pickCamera(manager)
            if (id == null) {
                showCameraError(gen)
                return
            }
            val chars = manager.getCameraCharacteristics(id)
            val map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP)
            val yuvSizes = map?.getOutputSizes(ImageFormat.YUV_420_888)
            val previewSizes = map?.getOutputSizes(SurfaceTexture::class.java)
            if (yuvSizes.isNullOrEmpty() || previewSizes.isNullOrEmpty()) {
                showCameraError(gen)
                return
            }
            val analysis = chooseAnalysisSize(yuvSizes)
            val preview = choosePreviewSize(previewSizes, analysis.width.toFloat() / analysis.height)
            analysisSize = analysis
            previewSize = preview
            sensorOrientation = chars.get(CameraCharacteristics.SENSOR_ORIENTATION) ?: 90
            val afModes = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES) ?: IntArray(0)
            focusMode = when {
                CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE in afModes ->
                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE
                CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO in afModes ->
                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO
                CaptureRequest.CONTROL_AF_MODE_AUTO in afModes ->
                    CaptureRequest.CONTROL_AF_MODE_AUTO
                else -> null
            }
            cameraHasFlash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE) == true
            imageReader = createImageReaderOnThread(gen, analysis)
            applyTransform()
            pendingOpenGen = gen
            manager.openCamera(id, createDeviceCallback(gen, surface), cameraHandler)
        } catch (e: CameraAccessException) {
            if (pendingOpenGen == gen) pendingOpenGen = null
            Log.w(TAG, "qr-scanner: camera access failed: ${e.message}")
            closeCameraOnThread()
            showCameraError(gen)
        } catch (_: SecurityException) {
            if (pendingOpenGen == gen) pendingOpenGen = null
            closeCameraOnThread()
            mainHandler.post {
                if (gen == sessionGen.get() && resumed && !isFinishing && !isDestroyed) {
                    showPermissionBlocked()
                }
            }
        } catch (e: RuntimeException) {
            if (pendingOpenGen == gen) pendingOpenGen = null
            Log.w(TAG, "qr-scanner: camera failed: ${e.message}")
            closeCameraOnThread()
            showCameraError(gen)
        }
    }

    private fun createDeviceCallback(gen: Long, surface: SurfaceTexture): CameraDevice.StateCallback =
        object : CameraDevice.StateCallback() {
            override fun onOpened(device: CameraDevice) {
                if (pendingOpenGen == gen) pendingOpenGen = null
                if (gen != sessionGen.get() || destroyRequested || !resumed || delivered.get()) {
                    runCatching { device.close() }
                    maybeFinishThreadsOnCameraThread()
                    return
                }
                if (cameraDevice != null && cameraDevice !== device) {
                    runCatching { cameraDevice?.close() }
                }
                cameraDevice = device
                startSessionOnThread(gen, device, surface)
            }

            override fun onDisconnected(device: CameraDevice) {
                if (pendingOpenGen == gen) pendingOpenGen = null
                runCatching { device.close() }
                if (cameraDevice === device) {
                    cameraDevice = null
                    closeSessionOnlyOnThread()
                }
                if (gen == sessionGen.get() && !destroyRequested) {
                    Log.w(TAG, "qr-scanner: camera disconnected")
                    showCameraError(gen)
                }
                maybeFinishThreadsOnCameraThread()
            }

            override fun onError(device: CameraDevice, error: Int) {
                if (pendingOpenGen == gen) pendingOpenGen = null
                runCatching { device.close() }
                if (cameraDevice === device) {
                    cameraDevice = null
                    closeSessionOnlyOnThread()
                }
                if (gen == sessionGen.get() && !destroyRequested) {
                    Log.w(TAG, "qr-scanner: camera error $error")
                    showCameraError(gen)
                }
                maybeFinishThreadsOnCameraThread()
            }
        }

    @Suppress("DEPRECATION")
    private fun startSessionOnThread(gen: Long, device: CameraDevice, texture: SurfaceTexture) {
        if (gen != sessionGen.get() || destroyRequested || !resumed || delivered.get() || cameraDevice !== device) {
            return
        }
        val size = previewSize
        val reader = imageReader
        if (size == null || reader == null) {
            closeCameraOnThread()
            showCameraError(gen)
            return
        }
        try {
            texture.setDefaultBufferSize(size.width, size.height)
            previewSurface?.let { runCatching { it.release() } }
            val surface = Surface(texture).also {
                previewSurface = it
                boundSurfaceTexture = texture
            }
            val builder = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                addTarget(surface)
                addTarget(reader.surface)
                focusMode?.let { mode ->
                    set(CaptureRequest.CONTROL_AF_MODE, mode)
                    if (mode == CaptureRequest.CONTROL_AF_MODE_AUTO) {
                        set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_IDLE)
                    }
                }
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                set(CaptureRequest.FLASH_MODE, CaptureRequest.FLASH_MODE_OFF)
            }
            requestBuilder = builder
            device.createCaptureSession(
                listOf(surface, reader.surface),
                object : CameraCaptureSession.StateCallback() {
                    override fun onConfigured(configured: CameraCaptureSession) {
                        if (gen != sessionGen.get() || destroyRequested || !resumed || delivered.get() || cameraDevice !== device) {
                            runCatching { configured.close() }
                            return
                        }
                        session = configured
                        try {
                            configured.setRepeatingRequest(builder.build(), null, cameraHandler)
                        } catch (e: Exception) {
                            Log.w(TAG, "qr-scanner: preview failed: ${e.message}")
                            closeCameraOnThread()
                            showCameraError(gen)
                            return
                        }
                        if (focusMode == CaptureRequest.CONTROL_AF_MODE_AUTO) {
                            triggerAutofocusOnThread(gen, device, configured, surface, cancelPrevious = false)
                            scheduleAfRetriggerOnThread(gen)
                        }
                        val flashAvailable = cameraHasFlash
                        mainHandler.post {
                            if (gen != sessionGen.get() || !resumed || isFinishing || isDestroyed) return@post
                            hasFlash = flashAvailable
                            sessionReady = true
                            torchOn = false
                            torchButton.isEnabled = flashAvailable
                            torchButton.visibility = if (flashAvailable) View.VISIBLE else View.GONE
                            updateTorchButton()
                            updateScannerLayout()
                        }
                    }

                    override fun onConfigureFailed(failed: CameraCaptureSession) {
                        runCatching { failed.close() }
                        if (gen == sessionGen.get() && !destroyRequested) {
                            Log.w(TAG, "qr-scanner: session configuration failed")
                            closeCameraOnThread()
                            showCameraError(gen)
                        }
                    }
                },
                cameraHandler,
            )
        } catch (e: CameraAccessException) {
            Log.w(TAG, "qr-scanner: session failed: ${e.message}")
            closeCameraOnThread()
            showCameraError(gen)
        } catch (e: RuntimeException) {
            Log.w(TAG, "qr-scanner: session failed: ${e.message}")
            closeCameraOnThread()
            showCameraError(gen)
        }
    }

    private fun triggerAutofocusOnThread(
        gen: Long,
        device: CameraDevice,
        activeSession: CameraCaptureSession,
        targetSurface: Surface,
        cancelPrevious: Boolean,
    ) {
        if (gen != sessionGen.get() || destroyRequested || session !== activeSession || !targetSurface.isValid) {
            return
        }
        val flashMode = requestBuilder?.get(CaptureRequest.FLASH_MODE) ?: CaptureRequest.FLASH_MODE_OFF
        runCatching {
            if (cancelPrevious) {
                val cancelBuilder = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                    addTarget(targetSurface)
                    set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_AUTO)
                    set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                    set(CaptureRequest.FLASH_MODE, flashMode)
                    set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_CANCEL)
                }
                activeSession.capture(cancelBuilder.build(), null, cameraHandler)
            }
            val startBuilder = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW).apply {
                addTarget(targetSurface)
                set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_AUTO)
                set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON)
                set(CaptureRequest.FLASH_MODE, flashMode)
                set(CaptureRequest.CONTROL_AF_TRIGGER, CaptureRequest.CONTROL_AF_TRIGGER_START)
            }
            activeSession.capture(startBuilder.build(), null, cameraHandler)
        }.onFailure {
            Log.w(TAG, "qr-scanner: autofocus trigger failed: ${it.message}")
        }
    }

    private fun scheduleAfRetriggerOnThread(gen: Long) {
        cancelAfRetriggerOnThread()
        val runnable = object : Runnable {
            override fun run() {
                if (gen != sessionGen.get() || destroyRequested || focusMode != CaptureRequest.CONTROL_AF_MODE_AUTO) {
                    return
                }
                val device = cameraDevice ?: return
                val activeSession = session ?: return
                val surface = previewSurface ?: return
                triggerAutofocusOnThread(gen, device, activeSession, surface, cancelPrevious = true)
                cameraHandler.postDelayed(this, AF_RETRIGGER_MS)
            }
        }
        afRetriggerRunnable = runnable
        cameraHandler.postDelayed(runnable, AF_RETRIGGER_MS)
    }

    private fun retriggerAutofocusIfAutoOnThread(gen: Long) {
        if (gen != sessionGen.get() || destroyRequested || focusMode != CaptureRequest.CONTROL_AF_MODE_AUTO) {
            return
        }
        val device = cameraDevice ?: return
        val activeSession = session ?: return
        val surface = previewSurface ?: return
        triggerAutofocusOnThread(gen, device, activeSession, surface, cancelPrevious = true)
        scheduleAfRetriggerOnThread(gen)
    }

    private fun cancelAfRetriggerOnThread() {
        afRetriggerRunnable?.let { cameraHandler.removeCallbacks(it) }
        afRetriggerRunnable = null
    }

    private fun toggleTorch() {
        if (!sessionReady || !hasFlash) return
        val gen = sessionGen.get()
        val desired = !torchOn
        val seq = ++torchSeq
        torchOn = desired
        updateTorchButton()
        cameraHandler.post {
            if (gen != sessionGen.get() || destroyRequested) return@post
            val builder = requestBuilder
            val active = session
            if (builder == null || active == null) {
                revertTorchUi(gen, seq, !desired)
                return@post
            }
            val prevFlash = if (desired) CaptureRequest.FLASH_MODE_OFF else CaptureRequest.FLASH_MODE_TORCH
            builder.set(
                CaptureRequest.FLASH_MODE,
                if (desired) CaptureRequest.FLASH_MODE_TORCH else CaptureRequest.FLASH_MODE_OFF,
            )
            try {
                active.setRepeatingRequest(builder.build(), null, cameraHandler)
            } catch (e: Exception) {
                Log.w(TAG, "qr-scanner: torch toggle failed: ${e.message}")
                builder.set(CaptureRequest.FLASH_MODE, prevFlash)
                revertTorchUi(gen, seq, !desired)
            }
        }
    }

    private fun revertTorchUi(gen: Long, seq: Long, reverted: Boolean) {
        mainHandler.post {
            if (gen != sessionGen.get() || seq != torchSeq || isFinishing || isDestroyed) return@post
            torchOn = reverted
            updateTorchButton()
        }
    }

    private fun closeSessionOnlyOnThread() {
        cancelAfRetriggerOnThread()
        session?.let { runCatching { it.close() } }
        session = null
        requestBuilder = null
        previewSurface?.let { runCatching { it.release() } }
        previewSurface = null
        boundSurfaceTexture = null
        val oldReader = imageReader
        imageReader = null
        if (oldReader != null) {
            if (!decodeHandler.post { runCatching { oldReader.close() } }) {
                runCatching { oldReader.close() }
            }
        }
    }

    private fun closeCameraOnThread() {
        closeSessionOnlyOnThread()
        cameraDevice?.let { runCatching { it.close() } }
        cameraDevice = null
        analysisSize = null
        focusMode = null
        cameraHasFlash = false
    }

    private fun teardownSessionAndReleaseSurfaceOnThread(surface: SurfaceTexture) {
        if (boundSurfaceTexture === surface || boundSurfaceTexture == null) {
            closeSessionOnlyOnThread()
        }
        runCatching { surface.release() }
        if (!resumed || destroyRequested) {
            closeCameraOnThread()
        }
    }

    private fun destroyCameraOnThread() {
        destroyRequested = true
        closeCameraOnThread()
        if (pendingOpenGen == null) {
            maybeFinishThreadsOnCameraThread()
        } else {
            val fallback = Runnable {
                pendingOpenGen = null
                maybeFinishThreadsOnCameraThread()
            }
            destroyFallbackRunnable = fallback
            cameraHandler.postDelayed(fallback, DESTROY_OPEN_TIMEOUT_MS)
        }
    }

    private fun maybeFinishThreadsOnCameraThread() {
        if (!destroyRequested || pendingOpenGen != null || threadsQuit) return
        threadsQuit = true
        destroyFallbackRunnable?.let { cameraHandler.removeCallbacks(it) }
        destroyFallbackRunnable = null
        closeCameraOnThread()
        decodeThread.quitSafely()
        cameraThread.quitSafely()
    }

    /** Center-crops the camera preview into the view in any display rotation. */
    private fun applyTransform() {
        val size = previewSize ?: return
        mainHandler.post {
            if (isFinishing || isDestroyed) return@post
            val vw = textureView.width.toFloat()
            val vh = textureView.height.toFloat()
            if (vw <= 0f || vh <= 0f) return@post
            @Suppress("DEPRECATION")
            val rotation = (if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) display else windowManager.defaultDisplay)
                ?.rotation ?: Surface.ROTATION_0
            val pw = max(size.width, size.height).toFloat()
            val ph = min(size.width, size.height).toFloat()
            val sensorSwaps = (sensorOrientation % 180) != 0
            val naturalW = if (sensorSwaps) ph else pw
            val naturalH = if (sensorSwaps) pw else ph
            val cx = vw / 2f
            val cy = vh / 2f
            val matrix = Matrix()
            if (rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270) {
                val viewRect = RectF(0f, 0f, vw, vh)
                val bufferRect = RectF(0f, 0f, naturalW, naturalH)
                bufferRect.offset(cx - bufferRect.centerX(), cy - bufferRect.centerY())
                matrix.setRectToRect(viewRect, bufferRect, Matrix.ScaleToFit.FILL)
                val scale = max(vh / naturalW, vw / naturalH)
                matrix.postScale(scale, scale, cx, cy)
                matrix.postRotate(90f * (rotation - 2), cx, cy)
            } else {
                // Undo TextureView's aspect stretch, then centre-crop to fill.
                val scale = max(vw / naturalW, vh / naturalH)
                matrix.setScale(naturalW * scale / vw, naturalH * scale / vh, cx, cy)
                if (rotation == Surface.ROTATION_180) matrix.postRotate(180f, cx, cy)
            }
            textureView.setTransform(matrix)
        }
    }

    // ----------------------------------------------------------------- decode

    /**
     * Per-session-generation decoder state and buffers, touched only on
     * [decodeThread], so pausing/restarting never shares mutable ZXing buffers
     * or leaks stale decode results across sessions.
     */
    private inner class DecodeSession(private val gen: Long) {
        private val qrReader = QRCodeReader()
        private val decodeHints = mapOf(
            DecodeHintType.CHARACTER_SET to "UTF-8",
            DecodeHintType.TRY_HARDER to true,
        )
        private val claimed = AtomicBoolean(false)
        private var lumaBuffer = ByteArray(0)
        private var lastDecodeAt = 0L
        private var lastRejected: String? = null
        private var lastRejectedAt = 0L

        fun onFrame(reader: ImageReader) {
            val image = try {
                reader.acquireLatestImage()
            } catch (_: IllegalStateException) {
                null
            } ?: return
            var text: String? = null
            try {
                if (gen != sessionGen.get() || delivered.get() || claimed.get()) return
                val now = SystemClock.elapsedRealtime()
                if (now - lastDecodeAt < DECODE_INTERVAL_MS) return
                lastDecodeAt = now
                val plane = image.planes[0]
                val width = image.width
                val height = image.height
                // A centred square covers the viewfinder; QR decoding is rotation-free.
                val side = min(width, height)
                val left = (width - side) / 2
                val top = (height - side) / 2
                val needed = side * side
                if (lumaBuffer.size != needed) lumaBuffer = ByteArray(needed)
                val buffer = plane.buffer
                val rowStride = plane.rowStride
                val pixelStride = plane.pixelStride
                if (pixelStride == 1) {
                    for (row in 0 until side) {
                        (buffer as Buffer).position((top + row) * rowStride + left)
                        buffer.get(lumaBuffer, row * side, side)
                    }
                } else {
                    var out = 0
                    for (row in 0 until side) {
                        val base = (top + row) * rowStride + left * pixelStride
                        for (col in 0 until side) {
                            lumaBuffer[out++] = buffer.get(base + col * pixelStride)
                        }
                    }
                }
                val source = PlanarYUVLuminanceSource(lumaBuffer, side, side, 0, 0, side, side, false)
                text = decodeQr(source)
            } catch (e: RuntimeException) {
                Log.w(TAG, "qr-scanner: frame skipped: ${e.message}")
            } finally {
                runCatching { image.close() }
            }
            text?.let { onDecoded(it) }
        }

        private fun decodeQr(source: PlanarYUVLuminanceSource): String? {
            try {
                return qrReader.decode(BinaryBitmap(HybridBinarizer(source)), decodeHints).text
            } catch (_: ReaderException) {
            } finally {
                qrReader.reset()
            }
            // Dark-themed screens with a bright white QR plate can trip local
            // HybridBinarizer blocks; a global histogram pass catches them quickly.
            return try {
                qrReader.decode(BinaryBitmap(GlobalHistogramBinarizer(source)), decodeHints).text
            } catch (_: ReaderException) {
                null
            } finally {
                qrReader.reset()
            }
        }

        private fun onDecoded(text: String) {
            if (gen != sessionGen.get() || delivered.get() || claimed.get()) return
            val now = SystemClock.elapsedRealtime()
            if (text == lastRejected && now - lastRejectedAt < HINT_MS) return
            val link = runCatching { NativeBridge.acceptScannedQr(text) }.getOrNull()
            if (link.isNullOrEmpty()) {
                lastRejected = text
                lastRejectedAt = now
                mainHandler.post {
                    if (gen == sessionGen.get() && resumed && !isFinishing && !isDestroyed) {
                        showNotice()
                    }
                }
                return
            }
            if (gen != sessionGen.get()) return
            if (!claimed.compareAndSet(false, true)) return
            mainHandler.post { deliver(gen, link) }
        }
    }

    private fun deliver(gen: Long, link: String) {
        if (gen != sessionGen.get() || !resumed || isFinishing || isDestroyed) return
        if (!delivered.compareAndSet(false, true)) return
        val feedback = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            HapticFeedbackConstants.CONFIRM
        } else {
            HapticFeedbackConstants.VIRTUAL_KEY
        }
        root.performHapticFeedback(feedback)
        NativeBridge.onOpenUrl(link)
        finish()
    }

    /**
     * Dims everything except a centred rounded square and draws Material-style
     * corner brackets around it.
     */
    private class ViewfinderView(context: Context) : View(context) {
        private val density = context.resources.displayMetrics.density
        private val frame = RectF()
        private val scrim = Path()
        private val brackets = Path()
        private val scrimPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = SCRIM }
        private val bracketPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = Color.WHITE
            style = Paint.Style.STROKE
            strokeWidth = 4f * density
            strokeCap = Paint.Cap.ROUND
            strokeJoin = Paint.Join.ROUND
        }

        init {
            importantForAccessibility = IMPORTANT_FOR_ACCESSIBILITY_NO
        }

        fun setFrame(newFrame: RectF) {
            frame.set(newFrame)
            rebuildPaths(width, height)
            invalidate()
        }

        override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
            super.onSizeChanged(w, h, oldw, oldh)
            rebuildPaths(w, h)
        }

        private fun rebuildPaths(w: Int, h: Int) {
            scrim.reset()
            brackets.reset()
            if (w <= 0 || h <= 0) return
            scrim.fillType = Path.FillType.EVEN_ODD
            scrim.addRect(0f, 0f, w.toFloat(), h.toFloat(), Path.Direction.CW)
            val side = min(frame.width(), frame.height())
            if (side <= 0f) return
            val radius = min(28f * density, side / 4f)
            val len = min(22f * density, max(0f, side / 2f - radius))
            scrim.addRoundRect(frame, radius, radius, Path.Direction.CW)
            buildBrackets(radius, len)
        }

        private fun buildBrackets(r: Float, len: Float) {
            val l = frame.left
            val t = frame.top
            val rt = frame.right
            val b = frame.bottom
            brackets.moveTo(l, t + r + len)
            brackets.lineTo(l, t + r)
            brackets.arcTo(RectF(l, t, l + 2 * r, t + 2 * r), 180f, 90f, false)
            brackets.lineTo(l + r + len, t)
            brackets.moveTo(rt - r - len, t)
            brackets.lineTo(rt - r, t)
            brackets.arcTo(RectF(rt - 2 * r, t, rt, t + 2 * r), 270f, 90f, false)
            brackets.lineTo(rt, t + r + len)
            brackets.moveTo(rt, b - r - len)
            brackets.lineTo(rt, b - r)
            brackets.arcTo(RectF(rt - 2 * r, b - 2 * r, rt, b), 0f, 90f, false)
            brackets.lineTo(rt - r - len, b)
            brackets.moveTo(l + r + len, b)
            brackets.lineTo(l + r, b)
            brackets.arcTo(RectF(l, b - 2 * r, l + 2 * r, b), 90f, 90f, false)
            brackets.lineTo(l, b - r - len)
        }

        override fun onDraw(canvas: Canvas) {
            super.onDraw(canvas)
            canvas.drawPath(scrim, scrimPaint)
            canvas.drawPath(brackets, bracketPaint)
        }
    }
}

private const val MATCH = ViewGroup.LayoutParams.MATCH_PARENT
private const val WRAP = ViewGroup.LayoutParams.WRAP_CONTENT
