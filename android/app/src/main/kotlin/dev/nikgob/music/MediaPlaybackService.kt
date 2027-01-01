package dev.nikgob.music

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Canvas
import android.graphics.Paint
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import android.util.Log
import android.util.LruCache
import android.view.KeyEvent
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import androidx.media.app.NotificationCompat.MediaStyle
import androidx.media.session.MediaButtonReceiver
import org.json.JSONObject
import java.io.ByteArrayOutputStream
import java.net.HttpURLConnection
import java.net.URL
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.system.exitProcess

/**
 * Background playback anchor required by Android:
 * - Keeps the Rust AAudio engine and Mesh alive with the screen off
 * - Publishes lock-screen / shade / Bluetooth AVRCP controls via MediaSessionCompat
 * - Downscales album art off the main thread to avoid Binder TransactionTooLargeException
 * - Coordinates AudioFocus (ducking/pausing on calls & prompts) and headphone unplug
 * - Holds a Wi-Fi MulticastLock so mDNS discovers the PC & Raspberry Pi on LAN
 * - Cleanly shuts down when the user explicitly swipes the app away from Recents
 */
class MediaPlaybackService : Service() {

    companion object {
        private const val TAG = "nikgob"
        private const val CHANNEL_ID = "nikgob_playback"
        private const val NOTIFICATION_ID = 4721
        const val ACTION_MEDIA_CTRL = "dev.nikgob.music.MEDIA_CTRL"
        const val EXTRA_ACTION = "dev.nikgob.music.ACTION"
        const val EXTRA_ENSURE_FOREGROUND = "dev.nikgob.music.ENSURE_FOREGROUND"
        private const val CUSTOM_ACTION_TOGGLE_LIKE = "dev.nikgob.music.TOGGLE_LIKE"
        // Safe upper bound well below Android's 1 MB Binder transaction limit.
        private const val ART_MAX_PX = 320
        private const val ART_PLACEHOLDER_PX = 128
        private const val ART_MAX_DOWNLOAD_BYTES = 8 * 1024 * 1024
        private const val ART_FAIL_RETRY_MS = 8_000L
        private const val ART_USER_AGENT = "nikgob-music/0.1.0"
        // Allow slow mobile stream opens after Bluetooth / notification wakes
        // before dropping provisional foreground status.
        private const val MEDIA_BUTTON_IDLE_TIMEOUT_MS = 15_000L
        // Keep MEDIA_PLAYBACK foreground alive across brief pauses (earbud tap,
        // transient audio focus loss, rate-limit pause) so resuming in the
        // background never triggers ForegroundServiceStartNotAllowedException.
        private const val PAUSED_FGS_GRACE_MS = 10 * 60 * 1000L
        // Hold active MediaSession + foreground briefly across transient stop
        // gaps (e.g. radio/queue refill between tracks) before cancelling.
        private const val STOP_DEBOUNCE_MS = 8_000L
        // Periodic self-healing watchdog while actively playing: verifies the
        // playback notification was not evicted by HyperOS / Android 14+,
        // refreshes the WakeLock lease, and keeps PlaybackState fresh.
        private const val HEALTH_CHECK_INTERVAL_MS = 30_000L
        private const val PLAYBACK_STATE_HEARTBEAT_MS = 120_000L
        private const val WAKE_LOCK_TIMEOUT_MS = 10 * 60 * 1000L
        // Grace delay before stopping an idle service after the Activity moves
        // to the background (avoids churn across brief transitions like QR scan
        // or in-app OAuth activities).
        private const val IDLE_BACKGROUND_STOP_MS = 10_000L
        private val taskShutdownStarted = AtomicBoolean(false)
    }

    private fun JSONObject.optNonEmpty(key: String): String? =
        if (isNull(key)) null else optString(key, "").ifEmpty { null }

    private data class NoticeSnapshot(
        val active: Boolean,
        val playing: Boolean,
        val buffering: Boolean,
        val trackId: String,
        val title: String,
        val artist: String,
        val album: String,
        val durationMs: Long,
        val positionMs: Long,
        val speed: Float,
        val canPrev: Boolean,
        val canNext: Boolean,
        val canSeek: Boolean,
        val liked: Boolean,
        val artPath: String?,
        val artUrl: String?,
        val artVersion: Long,
        val syncActive: Boolean,
        val syncDone: Long,
        val syncTotal: Long,
        val syncSpeed: Long,
    ) {
        val artKey: String?
            get() {
                val parts = listOfNotNull(artPath, artUrl)
                return if (parts.isEmpty()) null else "${parts.joinToString("|")}#$artVersion"
            }
    }

    private lateinit var mediaSession: MediaSessionCompat
    private lateinit var audioManager: AudioManager
    private lateinit var focusRequest: AudioFocusRequest
    private val mainHandler = Handler(Looper.getMainLooper())
    private val artThreadSeq = AtomicInteger(0)
    private val artExecutor: ExecutorService = Executors.newFixedThreadPool(2) { r ->
        Thread(r, "nikgob-art-${artThreadSeq.incrementAndGet()}").apply { isDaemon = true }
    }
    private val artCache = LruCache<String, Bitmap>(8)
    private val artFailedAt = ConcurrentHashMap<String, Long>()
    private val placeholderBitmap: Bitmap by lazy { buildPlaceholderBitmap() }
    private var multicastLock: WifiManager.MulticastLock? = null
    private var wakeLock: PowerManager.WakeLock? = null
    private var hasFocus = false
    private var focusLostTransient = false
    private var focusLostPermanent = false
    private var focusRegistered = false
    @Volatile
    private var inForeground = false
    private var foregroundId = 0
    private var foregroundType = 0
    private var explicitStopRequested = false
    private var noisyRegistered = false
    private var pausedDetachScheduled = false
    private var stopTeardownScheduled = false
    private var healthCheckScheduled = false
    private var idleBackgroundStopScheduled = false
    @Volatile
    private var artLoadGen: Long = 0L
    private var currentArtKey: String? = null
    private var inFlightArtKey: String? = null
    private var lastSnapshot: NoticeSnapshot? = null
    private var lastActiveSnapshot: NoticeSnapshot? = null
    private var lastSnapshotAtMs: Long = 0L
    private var lastPlaybackStateAtMs: Long = 0L

    fun isInForeground(): Boolean = inForeground

    private fun emptyStoppedSnapshot(): NoticeSnapshot = NoticeSnapshot(
        active = false,
        playing = false,
        buffering = false,
        trackId = "",
        title = "",
        artist = "",
        album = "",
        durationMs = 0L,
        positionMs = 0L,
        speed = 1.0f,
        canPrev = false,
        canNext = false,
        canSeek = false,
        liked = false,
        artPath = null,
        artUrl = null,
        artVersion = 0L,
        syncActive = false,
        syncDone = 0L,
        syncTotal = 0L,
        syncSpeed = 0L,
    )

    private fun syncDataService(snap: NoticeSnapshot?) {
        if (snap != null) {
            DataSyncService.updateSyncState(
                context = this,
                syncActive = snap.syncActive,
                done = snap.syncDone,
                total = snap.syncTotal,
                speed = snap.syncSpeed,
                mediaHoldingForeground = inForeground,
            )
        } else {
            DataSyncService.updateSyncState(
                context = this,
                syncActive = false,
                done = 0L,
                total = 0L,
                speed = 0L,
                mediaHoldingForeground = false,
            )
        }
        updateMulticastLock(snap)
        if (!NativeBridge.isActivityForeground() && !shouldKeepServiceAliveInBackground(snap)) {
            scheduleIdleBackgroundStop()
        } else {
            cancelIdleBackgroundStop()
        }
    }

    private fun hasForegroundExecution(): Boolean =
        inForeground || DataSyncService.isHoldingForeground() || NativeBridge.isActivityForeground()

    private fun shouldKeepServiceAliveInBackground(snap: NoticeSnapshot? = lastSnapshot): Boolean {
        return inForeground ||
            pausedDetachScheduled ||
            stopTeardownScheduled ||
            (snap != null && (snap.active || (snap.syncActive && hasForegroundExecution())))
    }

    private val pendingIdleBackgroundStop = Runnable {
        idleBackgroundStopScheduled = false
        if (NativeBridge.isActivityForeground()) return@Runnable
        if (!shouldKeepServiceAliveInBackground()) {
            Log.i(TAG, "media-service: idle in background -> releasing multicast lock and stopping service")
            releaseMulticastLock()
            stopSelf()
        }
    }

    private val pendingFgsCleanup = Runnable {
        val snap = lastSnapshot
        val needsMediaForeground = snap != null && snap.active && (snap.playing || snap.buffering)
        if (needsMediaForeground) return@Runnable
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val keepPaused = snap?.active == true && !explicitStopRequested
        if (inForeground) {
            val flags = if (keepPaused) {
                ServiceCompat.STOP_FOREGROUND_DETACH
            } else {
                ServiceCompat.STOP_FOREGROUND_REMOVE
            }
            stopForegroundCompat(flags)
            if (!keepPaused) {
                nm.cancel(NOTIFICATION_ID)
            }
        }
        syncDataService(snap)
        if (!keepPaused && !NativeBridge.hasActivity()) {
            stopSelf()
        }
    }

    private val pendingPausedDetach = Runnable {
        pausedDetachScheduled = false
        val snap = lastSnapshot
        if (snap != null && snap.active && (snap.playing || snap.buffering)) {
            return@Runnable
        }
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val keepPaused = snap?.active == true && !explicitStopRequested
        if (inForeground) {
            Log.i(TAG, "media-service: paused grace expired -> detaching foreground")
            val flags = if (keepPaused) {
                ServiceCompat.STOP_FOREGROUND_DETACH
            } else {
                ServiceCompat.STOP_FOREGROUND_REMOVE
            }
            stopForegroundCompat(flags)
            if (!keepPaused) {
                nm.cancel(NOTIFICATION_ID)
            }
        }
        syncDataService(snap)
    }

    private val pendingStopTeardown = Runnable {
        stopTeardownScheduled = false
        val snap = lastSnapshot
        if (snap != null && snap.active) {
            return@Runnable
        }
        Log.i(TAG, "media-service: stop debounce expired -> clearing media session")
        lastActiveSnapshot = null
        releaseWakeLock()
        setNoisyReceiver(false)
        abandonFocus()
        publishState(snap ?: emptyStoppedSnapshot(), null)
    }

    private val healthCheckRunnable: Runnable = object : Runnable {
        override fun run() {
            healthCheckScheduled = false
            val snap = lastSnapshot
            if (snap == null || !snap.active || (!snap.playing && !snap.buffering)) {
                return
            }
            acquireWakeLock()
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val notifPresent = isPlaybackNotificationActive(nm)
            val now = SystemClock.elapsedRealtime()
            if (!inForeground || foregroundId != NOTIFICATION_ID || !notifPresent) {
                Log.w(
                    TAG,
                    "media-service: health check restoring playback notification (inFg=$inForeground, fgId=$foregroundId, notifPresent=$notifPresent)",
                )
                val art = snap.artKey?.let { artCache.get(it) } ?: requestArtAsync(snap)
                publishState(snap, art, forceStartForeground = true)
            } else if (!mediaSession.isActive || now - lastPlaybackStateAtMs >= PLAYBACK_STATE_HEARTBEAT_MS) {
                mediaSession.isActive = true
                updatePlaybackState(snap, now)
            }
            scheduleHealthCheck()
        }
    }

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> {
                hasFocus = true
                focusLostTransient = false
                focusLostPermanent = false
                focusRegistered = true
                NativeBridge.onAudioFocus(NativeBridge.FOCUS_GAIN)
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                hasFocus = false
                focusLostTransient = false
                focusLostPermanent = true
                focusRegistered = false
                NativeBridge.onAudioFocus(NativeBridge.FOCUS_LOSS)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
                hasFocus = false
                focusLostTransient = true
                focusLostPermanent = false
                NativeBridge.onAudioFocus(NativeBridge.FOCUS_LOSS_TRANSIENT)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK -> {
                NativeBridge.onAudioFocus(NativeBridge.FOCUS_LOSS_TRANSIENT_CAN_DUCK)
            }
        }
    }

    private val noisyReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action == AudioManager.ACTION_AUDIO_BECOMING_NOISY) {
                NativeBridge.onAudioBecomingNoisy()
            }
        }
    }

    @Suppress("DEPRECATION")
    override fun onCreate() {
        super.onCreate()
        NativeBridge.initContext(this)
        NativeBridge.ensureConnectivityTracker(applicationContext)
        NativeBridge.ensurePhysicalWifiTracker(applicationContext)
        NativeBridge.syncConnectivityState(applicationContext, force = false)
        if (!NativeBridge.hasActivity()) {
            NativeBridge.ensureHostStarted(this)
        }
        createNotificationChannel()
        audioManager = getSystemService(Context.AUDIO_SERVICE) as AudioManager
        focusRequest = AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(
                AudioAttributes.Builder()
                    .setUsage(AudioAttributes.USAGE_MEDIA)
                    .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                    .build()
            )
            .setWillPauseWhenDucked(false)
            .setOnAudioFocusChangeListener(focusListener)
            .build()

        val mbrComponent = ComponentName(this, MediaButtonReceiver::class.java)
        // Explicit component intent + FLAG_MUTABLE on API 31+ is required so
        // system_server can attach Intent.EXTRA_KEY_EVENT for Bluetooth buttons.
        val mbrFlags = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_MUTABLE
        } else {
            PendingIntent.FLAG_UPDATE_CURRENT
        }
        val mbrIntent = PendingIntent.getBroadcast(
            this,
            0,
            Intent(Intent.ACTION_MEDIA_BUTTON).setComponent(mbrComponent),
            mbrFlags,
        )

        mediaSession = MediaSessionCompat(this, "music.nikgob", mbrComponent, mbrIntent).apply {
            setFlags(
                MediaSessionCompat.FLAG_HANDLES_MEDIA_BUTTONS or
                    MediaSessionCompat.FLAG_HANDLES_TRANSPORT_CONTROLS
            )
            setCallback(object : MediaSessionCompat.Callback() {
                override fun onMediaButtonEvent(mediaButtonEvent: Intent?): Boolean {
                    val event = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        mediaButtonEvent?.getParcelableExtra(Intent.EXTRA_KEY_EVENT, KeyEvent::class.java)
                    } else {
                        @Suppress("DEPRECATION")
                        mediaButtonEvent?.getParcelableExtra(Intent.EXTRA_KEY_EVENT)
                    } ?: return super.onMediaButtonEvent(mediaButtonEvent)

                    if (event.keyCode == KeyEvent.KEYCODE_HEADSETHOOK) {
                        return super.onMediaButtonEvent(mediaButtonEvent)
                    }
                    if (event.action != KeyEvent.ACTION_DOWN || event.repeatCount > 0) return true
                    val code = when (event.keyCode) {
                        KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> NativeBridge.ACTION_TOGGLE_PLAY
                        KeyEvent.KEYCODE_MEDIA_PLAY -> NativeBridge.ACTION_PLAY
                        KeyEvent.KEYCODE_MEDIA_PAUSE -> NativeBridge.ACTION_PAUSE
                        KeyEvent.KEYCODE_MEDIA_STOP -> NativeBridge.ACTION_STOP
                        KeyEvent.KEYCODE_MEDIA_NEXT -> NativeBridge.ACTION_NEXT
                        KeyEvent.KEYCODE_MEDIA_PREVIOUS -> NativeBridge.ACTION_PREVIOUS
                        else -> 0
                    }
                    if (code != 0) {
                        Log.i(TAG, "media-session: keyEvent=${event.keyCode} -> action=$code")
                        if (code == NativeBridge.ACTION_STOP) {
                            handleExplicitStop()
                        } else if (code == NativeBridge.ACTION_PLAY ||
                            code == NativeBridge.ACTION_TOGGLE_PLAY ||
                            code == NativeBridge.ACTION_NEXT ||
                            code == NativeBridge.ACTION_PREVIOUS
                        ) {
                            explicitStopRequested = false
                            focusLostTransient = false
                            focusLostPermanent = false
                            NativeBridge.clearExplicitStop()
                            promoteForegroundForPendingAction()
                        }
                        NativeBridge.onMediaAction(code)
                        return true
                    }
                    return super.onMediaButtonEvent(mediaButtonEvent)
                }

                override fun onPlay() {
                    Log.i(TAG, "media-session: onPlay")
                    explicitStopRequested = false
                    focusLostTransient = false
                    focusLostPermanent = false
                    NativeBridge.clearExplicitStop()
                    promoteForegroundForPendingAction()
                    NativeBridge.onMediaAction(NativeBridge.ACTION_PLAY)
                }

                override fun onPause() {
                    Log.i(TAG, "media-session: onPause")
                    NativeBridge.onMediaAction(NativeBridge.ACTION_PAUSE)
                }

                override fun onStop() {
                    Log.i(TAG, "media-session: onStop")
                    handleExplicitStop()
                    NativeBridge.onMediaAction(NativeBridge.ACTION_STOP)
                }

                override fun onSkipToNext() {
                    Log.i(TAG, "media-session: onSkipToNext")
                    explicitStopRequested = false
                    focusLostTransient = false
                    focusLostPermanent = false
                    NativeBridge.clearExplicitStop()
                    promoteForegroundForPendingAction()
                    NativeBridge.onMediaAction(NativeBridge.ACTION_NEXT)
                }

                override fun onSkipToPrevious() {
                    Log.i(TAG, "media-session: onSkipToPrevious")
                    explicitStopRequested = false
                    focusLostTransient = false
                    focusLostPermanent = false
                    NativeBridge.clearExplicitStop()
                    promoteForegroundForPendingAction()
                    NativeBridge.onMediaAction(NativeBridge.ACTION_PREVIOUS)
                }

                override fun onSeekTo(pos: Long) {
                    NativeBridge.onSeekTo(pos)
                }

                override fun onCustomAction(action: String?, extras: Bundle?) {
                    if (action == CUSTOM_ACTION_TOGGLE_LIKE) {
                        Log.i(TAG, "media-session: toggle like")
                        NativeBridge.onMediaAction(NativeBridge.ACTION_TOGGLE_LIKE)
                    }
                }
            })
        }

        updateMulticastLock()
        NativeBridge.attachService(this)
        NativeBridge.requestMediaNotice()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        cancelIdleBackgroundStop()
        updateMulticastLock()
        NativeBridge.ensureConnectivityTracker(applicationContext)
        NativeBridge.syncConnectivityState(applicationContext, force = false)
        if (intent != null) {
            val actionCode = intent.getIntExtra(EXTRA_ACTION, 0)
            if (!NativeBridge.hasActivity() && actionCode != NativeBridge.ACTION_STOP) {
                NativeBridge.ensureHostStarted(this)
            }
            // MediaButtonReceiver and MediaActionReceiver start this service via
            // startForegroundService() on Android 8+. Satisfy the 5-second FGS
            // contract immediately, then drop foreground if playback does not
            // become active within MEDIA_BUTTON_IDLE_TIMEOUT_MS.
            val ensureForeground = intent.action == Intent.ACTION_MEDIA_BUTTON ||
                intent.getBooleanExtra(EXTRA_ENSURE_FOREGROUND, false)
            if (ensureForeground) {
                cancelPausedDetach()
                cancelStopTeardown()
                val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                safeStartForeground(
                    NOTIFICATION_ID,
                    buildProvisionalNotification(),
                    mediaPlaybackFgsType(),
                    nm,
                    forceStartForeground = true,
                )
                val snap = lastSnapshot
                val alreadyActive = snap != null && snap.active && (snap.playing || snap.buffering)
                if (!alreadyActive) {
                    mainHandler.removeCallbacks(pendingFgsCleanup)
                    mainHandler.postDelayed(pendingFgsCleanup, MEDIA_BUTTON_IDLE_TIMEOUT_MS)
                }
            }
            MediaButtonReceiver.handleIntent(mediaSession, intent)
            if (actionCode != 0) {
                Log.i(TAG, "media-service: startCommand action=$actionCode")
                if (actionCode == NativeBridge.ACTION_STOP) {
                    handleExplicitStop()
                } else if (actionCode == NativeBridge.ACTION_PLAY ||
                    actionCode == NativeBridge.ACTION_TOGGLE_PLAY ||
                    actionCode == NativeBridge.ACTION_NEXT ||
                    actionCode == NativeBridge.ACTION_PREVIOUS
                ) {
                    explicitStopRequested = false
                    focusLostTransient = false
                    focusLostPermanent = false
                    NativeBridge.clearExplicitStop()
                }
                NativeBridge.onMediaAction(actionCode)
            }
        }
        return START_NOT_STICKY
    }

    fun handleExplicitStop() {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { handleExplicitStop() }
            return
        }
        Log.i(TAG, "media-service: explicit stop -> immediate teardown")
        NativeBridge.markExplicitStop()
        explicitStopRequested = true
        mainHandler.removeCallbacks(pendingFgsCleanup)
        cancelHealthCheck()
        cancelPausedDetach()
        cancelStopTeardown()
        cancelIdleBackgroundStop()
        lastActiveSnapshot = null
        releaseWakeLock()
        setNoisyReceiver(false)
        abandonFocus()
        val stopped = (lastSnapshot ?: emptyStoppedSnapshot()).copy(
            active = false,
            playing = false,
            buffering = false,
        )
        lastSnapshot = stopped
        lastSnapshotAtMs = SystemClock.elapsedRealtime()
        publishState(stopped, null)
        if (!NativeBridge.isActivityForeground()) {
            stopSelf()
        }
    }

    fun onAppEnteredForeground() {
        cancelIdleBackgroundStop()
        updateMulticastLock()
        val snap = lastSnapshot ?: return
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val isPlayingNow = snap.active && (snap.playing || snap.buffering)
        if (isPlayingNow) {
            val notifPresent = isPlaybackNotificationActive(nm)
            if (!inForeground || foregroundId != NOTIFICATION_ID || !notifPresent) {
                Log.i(TAG, "media-service: app foreground -> restoring playback FGS (inFg=$inForeground, notifPresent=$notifPresent)")
                val art = snap.artKey?.let { artCache.get(it) } ?: requestArtAsync(snap)
                publishState(snap, art, forceStartForeground = true)
            }
            if (!focusLostTransient && !focusLostPermanent) {
                if (!hasFocus) {
                    if (requestFocus()) {
                        setNoisyReceiver(true)
                        acquireWakeLock()
                    } else {
                        Log.w(TAG, "media-service: app foreground focus denied -> pausing playback")
                        cancelHealthCheck()
                        releaseWakeLock()
                        setNoisyReceiver(false)
                        NativeBridge.onMediaAction(NativeBridge.ACTION_PAUSE)
                        return
                    }
                }
                scheduleHealthCheck()
            }
        } else if (snap.active && !explicitStopRequested) {
            val notifPresent = isPlaybackNotificationActive(nm)
            if (!notifPresent) {
                Log.i(TAG, "media-service: app foreground -> restoring paused notification")
                val art = snap.artKey?.let { artCache.get(it) } ?: requestArtAsync(snap)
                publishState(snap, art)
            }
        }
    }

    fun onAppEnteredBackground() {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { onAppEnteredBackground() }
            return
        }
        updateMulticastLock()
        if (!shouldKeepServiceAliveInBackground()) {
            scheduleIdleBackgroundStop()
        }
    }

    fun onDataSyncForegroundChanged() {
        if (Looper.myLooper() != Looper.getMainLooper()) {
            mainHandler.post { onDataSyncForegroundChanged() }
            return
        }
        updateMulticastLock()
        if (!NativeBridge.isActivityForeground() && !shouldKeepServiceAliveInBackground()) {
            scheduleIdleBackgroundStop()
        } else {
            cancelIdleBackgroundStop()
        }
    }

    fun trimArtCache() {
        artCache.evictAll()
    }

    private fun promoteForegroundForPendingAction() {
        cancelPausedDetach()
        cancelStopTeardown()
        cancelIdleBackgroundStop()
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (!inForeground || foregroundId != NOTIFICATION_ID || !isPlaybackNotificationActive(nm)) {
            safeStartForeground(
                NOTIFICATION_ID,
                buildProvisionalNotification(),
                mediaPlaybackFgsType(),
                nm,
                forceStartForeground = true,
            )
            val snap = lastSnapshot
            val alreadyPlaying = snap != null && snap.active && (snap.playing || snap.buffering)
            if (!alreadyPlaying) {
                mainHandler.removeCallbacks(pendingFgsCleanup)
                mainHandler.postDelayed(pendingFgsCleanup, MEDIA_BUTTON_IDLE_TIMEOUT_MS)
            }
        }
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 15 requires stopping any timed-out foreground service promptly
        // via stopSelf(). dataSync runs in dedicated DataSyncService, so this is
        // a defensive fallback for mediaPlayback.
        Log.w(TAG, "media-service: foreground timeout (startId=$startId, type=$fgsType) -> stopping service")
        mainHandler.removeCallbacksAndMessages(null)
        pausedDetachScheduled = false
        stopTeardownScheduled = false
        healthCheckScheduled = false
        idleBackgroundStopScheduled = false
        releaseWakeLock()
        setNoisyReceiver(false)
        abandonFocus()
        if (inForeground) {
            stopForegroundCompat(ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        syncDataService(lastSnapshot)
        stopSelf()
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // User explicitly swiped the app away from Recents: stop playback
        // cleanly and exit the process so reopening always starts fresh.
        if (!taskShutdownStarted.compareAndSet(false, true)) return
        Log.i(TAG, "media-service: task removed -> stopping playback and exiting")
        mainHandler.removeCallbacksAndMessages(null)
        pausedDetachScheduled = false
        stopTeardownScheduled = false
        healthCheckScheduled = false
        idleBackgroundStopScheduled = false
        releaseWakeLock()
        NativeBridge.onExplicitStop()
        NativeBridge.onMediaAction(NativeBridge.ACTION_STOP)
        if (inForeground) {
            stopForegroundCompat(ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.cancel(NOTIFICATION_ID)
        DataSyncService.stopNow(this, removeNotification = true)
        releaseMulticastLock()
        stopSelf()
        val worker = Thread({ runCatching { NativeBridge.shutdownHost() } }, "nikgob-shutdown-worker").apply {
            isDaemon = true
            start()
        }
        runCatching { worker.join(900L) }
        exitProcess(0)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        mainHandler.removeCallbacksAndMessages(null)
        pausedDetachScheduled = false
        stopTeardownScheduled = false
        healthCheckScheduled = false
        idleBackgroundStopScheduled = false
        NativeBridge.detachService(this)
        artExecutor.shutdownNow()
        setNoisyReceiver(false)
        abandonFocus()
        releaseWakeLock()
        releaseMulticastLock()
        mediaSession.isActive = false
        mediaSession.release()
        super.onDestroy()
    }

    fun applyNoticeJson(json: String) {
        val obj = try {
            JSONObject(json)
        } catch (_: Throwable) {
            return
        }
        val snap = NoticeSnapshot(
            active = obj.optBoolean("active", false),
            playing = obj.optBoolean("playing", false),
            buffering = obj.optBoolean("buffering", false),
            trackId = obj.optNonEmpty("track_id") ?: "",
            title = obj.optNonEmpty("title") ?: "",
            artist = obj.optNonEmpty("artist") ?: "",
            album = obj.optNonEmpty("album") ?: "",
            durationMs = obj.optLong("duration_ms", 0L),
            positionMs = obj.optLong("position_ms", 0L),
            speed = obj.optDouble("speed", 1.0).toFloat(),
            canPrev = obj.optBoolean("can_prev", false),
            canNext = obj.optBoolean("can_next", false),
            canSeek = obj.optBoolean("can_seek", false),
            liked = obj.optBoolean("liked", false),
            artPath = obj.optNonEmpty("art_path"),
            artUrl = obj.optNonEmpty("art_url"),
            artVersion = obj.optLong("art_version", 0L),
            syncActive = obj.optBoolean("sync_active", false),
            syncDone = obj.optLong("sync_done", 0L),
            syncTotal = obj.optLong("sync_total", 0L),
            syncSpeed = obj.optLong("sync_speed", 0L),
        )
        val prevSnap = lastSnapshot
        val wasPlayingOrBuffering = prevSnap != null && prevSnap.active && (prevSnap.playing || prevSnap.buffering)
        lastSnapshot = snap
        lastSnapshotAtMs = SystemClock.elapsedRealtime()
        if (snap.active && !(explicitStopRequested && !snap.playing && !snap.buffering)) {
            lastActiveSnapshot = snap
        }
        Log.i(TAG, "media-service: notice active=${snap.active} playing=${snap.playing} buffering=${snap.buffering} sync=${snap.syncActive} title=${snap.title}")

        if (!snap.active) {
            focusLostPermanent = false
            val kept = lastActiveSnapshot
            if (!explicitStopRequested && kept != null && (wasPlayingOrBuffering || stopTeardownScheduled)) {
                // Hold the active MediaSession + foreground briefly across
                // transient stop gaps (e.g. radio/queue refill between tracks)
                // so the next track never loses FGS privileges in the background.
                cancelHealthCheck()
                cancelPausedDetach()
                mainHandler.removeCallbacks(pendingFgsCleanup)
                if (wasPlayingOrBuffering) {
                    acquireWakeLock()
                }
                if (!stopTeardownScheduled) {
                    updatePlaybackState(kept.copy(playing = false, buffering = true), lastSnapshotAtMs)
                    mediaSession.isActive = true
                    scheduleStopTeardown()
                }
                syncDataService(snap)
                return
            }
            explicitStopRequested = false
            cancelHealthCheck()
            cancelPausedDetach()
            cancelStopTeardown()
            releaseWakeLock()
            setNoisyReceiver(false)
            abandonFocus()
            lastActiveSnapshot = null
            publishState(snap, null)
            return
        }

        if (snap.active) {
            cancelIdleBackgroundStop()
        }
        if (snap.playing || snap.buffering) {
            // Only suppress focus re-acquisition for a stale in-flight notice of
            // the same track after a transient or permanent audio-focus loss.
            // Any fresh transition into playing/buffering (or switching to a new
            // track) is an explicit resume and must re-request focus, noisy
            // receiver, and WakeLock.
            val isStaleFocusLossEcho = (focusLostTransient || focusLostPermanent) &&
                wasPlayingOrBuffering &&
                (snap.trackId.isEmpty() || snap.trackId == prevSnap?.trackId)
            if (isStaleFocusLossEcho) {
                Log.i(
                    TAG,
                    "media-service: preserving audio-focus pause (transient=$focusLostTransient, permanent=$focusLostPermanent)",
                )
                return
            }
            focusLostTransient = false
            focusLostPermanent = false
            explicitStopRequested = false
            NativeBridge.clearExplicitStop()
            cancelStopTeardown()
            cancelPausedDetach()
            val art = requestArtAsync(snap)
            // Android 15 requires foreground promotion BEFORE requesting AudioFocus
            // when starting playback outside a visible foreground Activity.
            val fgsOk = publishState(snap, art)
            if (!fgsOk && !NativeBridge.isActivityForeground()) {
                Log.w(TAG, "media-service: unable to enter foreground; pausing background playback")
                cancelHealthCheck()
                releaseWakeLock()
                setNoisyReceiver(false)
                NativeBridge.onMediaAction(NativeBridge.ACTION_PAUSE)
                return
            }
            if (requestFocus()) {
                setNoisyReceiver(true)
                acquireWakeLock()
                scheduleHealthCheck()
            } else {
                Log.w(TAG, "media-service: audio focus denied -> pausing playback")
                cancelHealthCheck()
                releaseWakeLock()
                setNoisyReceiver(false)
                NativeBridge.onMediaAction(NativeBridge.ACTION_PAUSE)
            }
        } else {
            if (focusLostPermanent) {
                abandonFocus()
            }
            if (explicitStopRequested) {
                // Ignore the paused echo immediately after an explicit ACTION_STOP
                // so the cleared notification and session do not resurrect.
                syncDataService(snap)
                return
            }
            cancelStopTeardown()
            cancelHealthCheck()
            releaseWakeLock()
            setNoisyReceiver(false)
            val art = requestArtAsync(snap)
            publishState(snap, art)
        }
    }

    private fun publishState(snap: NoticeSnapshot, art: Bitmap?, forceStartForeground: Boolean = false): Boolean {
        val openActivityIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        mediaSession.setSessionActivity(openActivityIntent)

        // Always supply a concrete bitmap (decoded cover or dark placeholder)
        // so Android 13+ / HyperOS SystemUI immediately overwrites the prior
        // track's artwork instead of retaining stale art when `art == null`.
        val displayArt = art ?: placeholderBitmap

        if (snap.active) {
            try {
                val metaDuration = if (snap.durationMs > 0L) snap.durationMs else -1L
                val meta = MediaMetadataCompat.Builder()
                    .putString(MediaMetadataCompat.METADATA_KEY_MEDIA_ID, snap.trackId.ifEmpty { snap.title })
                    .putString(MediaMetadataCompat.METADATA_KEY_TITLE, snap.title)
                    .putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_TITLE, snap.title)
                    .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, snap.artist)
                    .putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_SUBTITLE, snap.artist)
                    .putString(MediaMetadataCompat.METADATA_KEY_ALBUM, snap.album)
                    .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, metaDuration)
                    .putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, displayArt)
                    .build()
                mediaSession.setMetadata(meta)
            } catch (t: Throwable) {
                Log.w(TAG, "media-service: setMetadata failed: ${t.message}")
            }
        }

        updatePlaybackState(snap, SystemClock.elapsedRealtime())
        mediaSession.isActive = snap.active

        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val isPlayingNow = snap.active && (snap.playing || snap.buffering)
        val mediaNotification = if (snap.active) {
            buildNotification(snap, isPlayingNow, displayArt)
        } else {
            null
        }

        var fgsOk = true
        if (isPlayingNow && mediaNotification != null) {
            mainHandler.removeCallbacks(pendingFgsCleanup)
            cancelPausedDetach()
            fgsOk = safeStartForeground(
                NOTIFICATION_ID,
                mediaNotification,
                mediaPlaybackFgsType(),
                nm,
                forceStartForeground = forceStartForeground,
            )
        } else if (snap.active && mediaNotification != null && inForeground && foregroundId == NOTIFICATION_ID) {
            // Stay in MEDIA_PLAYBACK foreground during a pause grace window so
            // brief earbud/focus/rate-limit pauses resume seamlessly from the
            // background without ForegroundServiceStartNotAllowedException.
            mainHandler.removeCallbacks(pendingFgsCleanup)
            safeNotify(nm, NOTIFICATION_ID, mediaNotification)
            schedulePausedDetach()
        } else {
            cancelPausedDetach()
            if (inForeground) {
                val flags = if (mediaNotification != null) {
                    ServiceCompat.STOP_FOREGROUND_DETACH
                } else {
                    ServiceCompat.STOP_FOREGROUND_REMOVE
                }
                stopForegroundCompat(flags)
            }
            if (mediaNotification != null) {
                safeNotify(nm, NOTIFICATION_ID, mediaNotification)
            } else {
                nm.cancel(NOTIFICATION_ID)
            }
        }
        syncDataService(snap)
        return fgsOk
    }

    private fun updatePlaybackState(snap: NoticeSnapshot, nowElapsedMs: Long) {
        var actions = PlaybackStateCompat.ACTION_PLAY_PAUSE or
            PlaybackStateCompat.ACTION_PLAY or
            PlaybackStateCompat.ACTION_PAUSE or
            PlaybackStateCompat.ACTION_STOP
        if (snap.canPrev) actions = actions or PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS
        if (snap.canNext) actions = actions or PlaybackStateCompat.ACTION_SKIP_TO_NEXT
        if (snap.canSeek) actions = actions or PlaybackStateCompat.ACTION_SEEK_TO

        val pbState = when {
            snap.buffering -> PlaybackStateCompat.STATE_BUFFERING
            snap.playing -> PlaybackStateCompat.STATE_PLAYING
            snap.active -> PlaybackStateCompat.STATE_PAUSED
            else -> PlaybackStateCompat.STATE_STOPPED
        }
        val posMs = estimatedPositionMs(snap, nowElapsedMs)
        val likeLabel = getString(if (snap.liked) R.string.action_unlike else R.string.action_like)
        val likeIcon = if (snap.liked) R.drawable.ic_heart_filled else R.drawable.ic_heart_outline
        try {
            val stateBuilder = PlaybackStateCompat.Builder()
                .setActions(actions)
                .setState(
                    pbState,
                    posMs,
                    if (snap.playing) snap.speed else 0f,
                    nowElapsedMs,
                )
            if (snap.active) {
                stateBuilder.addCustomAction(
                    PlaybackStateCompat.CustomAction.Builder(
                        CUSTOM_ACTION_TOGGLE_LIKE,
                        likeLabel,
                        likeIcon,
                    ).build()
                )
            }
            mediaSession.setPlaybackState(stateBuilder.build())
            lastPlaybackStateAtMs = nowElapsedMs
        } catch (t: Throwable) {
            Log.w(TAG, "media-service: setPlaybackState failed: ${t.message}")
        }
    }

    private fun estimatedPositionMs(snap: NoticeSnapshot, nowElapsedMs: Long): Long {
        val base = snap.positionMs.coerceAtLeast(0L)
        if (!snap.playing) return base
        val dtMs = (nowElapsedMs - lastSnapshotAtMs).coerceAtLeast(0L)
        val pos = base + (dtMs.toDouble() * snap.speed.toDouble()).toLong()
        return if (snap.durationMs > 0L) pos.coerceAtMost(snap.durationMs) else pos
    }

    private fun mediaPlaybackFgsType(): Int =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
        } else {
            0
        }

    private fun isPlaybackNotificationActive(nm: NotificationManager): Boolean {
        return try {
            nm.activeNotifications.any { it.id == NOTIFICATION_ID }
        } catch (_: Throwable) {
            true
        }
    }

    private fun schedulePausedDetach() {
        if (pausedDetachScheduled) return
        pausedDetachScheduled = true
        mainHandler.postDelayed(pendingPausedDetach, PAUSED_FGS_GRACE_MS)
    }

    private fun cancelPausedDetach() {
        if (!pausedDetachScheduled) return
        pausedDetachScheduled = false
        mainHandler.removeCallbacks(pendingPausedDetach)
    }

    private fun scheduleStopTeardown() {
        if (stopTeardownScheduled) return
        stopTeardownScheduled = true
        mainHandler.postDelayed(pendingStopTeardown, STOP_DEBOUNCE_MS)
    }

    private fun cancelStopTeardown() {
        if (!stopTeardownScheduled) return
        stopTeardownScheduled = false
        mainHandler.removeCallbacks(pendingStopTeardown)
    }

    private fun scheduleHealthCheck() {
        if (healthCheckScheduled) return
        healthCheckScheduled = true
        mainHandler.postDelayed(healthCheckRunnable, HEALTH_CHECK_INTERVAL_MS)
    }

    private fun cancelHealthCheck() {
        if (!healthCheckScheduled) return
        healthCheckScheduled = false
        mainHandler.removeCallbacks(healthCheckRunnable)
    }

    private fun scheduleIdleBackgroundStop() {
        if (idleBackgroundStopScheduled) return
        idleBackgroundStopScheduled = true
        mainHandler.postDelayed(pendingIdleBackgroundStop, IDLE_BACKGROUND_STOP_MS)
    }

    private fun cancelIdleBackgroundStop() {
        if (!idleBackgroundStopScheduled) return
        idleBackgroundStopScheduled = false
        mainHandler.removeCallbacks(pendingIdleBackgroundStop)
    }

    private fun stopForegroundCompat(flags: Int) {
        try {
            ServiceCompat.stopForeground(this, flags)
        } catch (_: Throwable) {
        }
        inForeground = false
        foregroundId = 0
        foregroundType = 0
    }

    private fun safeNotify(nm: NotificationManager, id: Int, notification: Notification) {
        try {
            nm.notify(id, notification)
        } catch (t: Throwable) {
            Log.w(TAG, "media-service: notify failed (id=$id): ${t.message}")
        }
    }

    private fun safeStartForeground(
        id: Int,
        notification: Notification,
        type: Int,
        nm: NotificationManager,
        forceStartForeground: Boolean = false,
    ): Boolean {
        if (!forceStartForeground && inForeground && foregroundId == id && foregroundType == type) {
            safeNotify(nm, id, notification)
            return true
        }
        try {
            ServiceCompat.startForeground(this, id, notification, type)
            inForeground = true
            foregroundId = id
            foregroundType = type
            return true
        } catch (t: Throwable) {
            Log.w(TAG, "media-service: startForeground failed (id=$id, type=$type)", t)
            return false
        }
    }

    private fun buildProvisionalNotification(): Notification {
        val snap = lastSnapshot?.takeIf { it.active } ?: lastActiveSnapshot
        if (snap != null && snap.active) {
            val art = snap.artKey?.let { artCache.get(it) } ?: placeholderBitmap
            return buildNotification(snap, snap.playing || snap.buffering, art)
        }
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        return NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.app_name))
            .setContentIntent(openIntent)
            .setCategory(NotificationCompat.CATEGORY_TRANSPORT)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setShowWhen(false)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setStyle(MediaStyle().setMediaSession(mediaSession.sessionToken))
            .build()
    }

    private fun buildNotification(
        snap: NoticeSnapshot,
        playing: Boolean,
        art: Bitmap?,
    ): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            0,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

        val builder = NotificationCompat.Builder(this, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(snap.title.ifEmpty { getString(R.string.app_name) })
            .setContentText(snap.artist)
            .setSubText(snap.album.ifEmpty { null })
            .setContentIntent(openIntent)
            .setCategory(NotificationCompat.CATEGORY_TRANSPORT)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(playing)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setShowWhen(false)
            .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
            .setLargeIcon(art)

        val compactIndices = mutableListOf<Int>()
        var idx = 0
        if (snap.canPrev) {
            builder.addAction(
                android.R.drawable.ic_media_previous,
                getString(R.string.action_prev),
                actionIntent(NativeBridge.ACTION_PREVIOUS, 101),
            )
            compactIndices.add(idx++)
        }
        builder.addAction(
            if (playing) android.R.drawable.ic_media_pause else android.R.drawable.ic_media_play,
            getString(if (playing) R.string.action_pause else R.string.action_play),
            actionIntent(
                if (playing) NativeBridge.ACTION_PAUSE else NativeBridge.ACTION_PLAY,
                if (playing) 103 else 102,
            ),
        )
        compactIndices.add(idx++)
        if (snap.canNext) {
            builder.addAction(
                android.R.drawable.ic_media_next,
                getString(R.string.action_next),
                actionIntent(NativeBridge.ACTION_NEXT, 104),
            )
            compactIndices.add(idx++)
        }
        builder.addAction(
            if (snap.liked) R.drawable.ic_heart_filled else R.drawable.ic_heart_outline,
            getString(if (snap.liked) R.string.action_unlike else R.string.action_like),
            actionIntent(NativeBridge.ACTION_TOGGLE_LIKE, 105),
        )

        builder.setStyle(
            MediaStyle()
                .setMediaSession(mediaSession.sessionToken)
                .setShowActionsInCompactView(*compactIndices.toIntArray())
        )
        return builder.build()
    }

    private fun actionIntent(code: Int, reqCode: Int): PendingIntent {
        val intent = Intent(this, MediaActionReceiver::class.java)
            .setAction(ACTION_MEDIA_CTRL)
            .putExtra(EXTRA_ACTION, code)
        return PendingIntent.getBroadcast(
            this,
            reqCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun buildPlaceholderBitmap(): Bitmap {
        val size = ART_PLACEHOLDER_PX
        val bmp = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
        val canvas = Canvas(bmp)
        canvas.drawColor(0xFF141218.toInt())
        val circlePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply {
            color = 0xFF211F26.toInt()
            style = Paint.Style.FILL
        }
        canvas.drawCircle(size * 0.5f, size * 0.5f, size * 0.34f, circlePaint)
        val icon = ContextCompat.getDrawable(this, R.drawable.ic_notification)?.mutate()
        if (icon != null) {
            icon.setTint(0xFFCAC4D0.toInt())
            val pad = (size * 0.28f).toInt()
            icon.setBounds(pad, pad, size - pad, size - pad)
            icon.draw(canvas)
        }
        return bmp
    }

    /**
     * Returns the cached downscaled cover immediately if available, or kicks
     * off background decode/download and re-publishes metadata once ready.
     */
    private fun requestArtAsync(snap: NoticeSnapshot): Bitmap? {
        val key = snap.artKey
        if (key != currentArtKey) {
            currentArtKey = key
            inFlightArtKey = null
            artLoadGen += 1L
        }
        if (key == null) {
            return null
        }
        artCache.get(key)?.let { cached ->
            inFlightArtKey = null
            return cached
        }
        // If WebImages just saved this track's artUrl to the local disk cache
        // under the same artVersion, reuse the already-decoded bitmap directly.
        val urlOnlyKey = snap.artUrl?.let { "$it#${snap.artVersion}" }
        if (snap.artPath != null && urlOnlyKey != null) {
            artCache.get(urlOnlyKey)?.let { cached ->
                artCache.put(key, cached)
                inFlightArtKey = null
                return cached
            }
        }
        if (inFlightArtKey == key) {
            return null
        }
        val now = SystemClock.elapsedRealtime()
        val failedAt = artFailedAt[key]
        if (failedAt != null) {
            if (now - failedAt < ART_FAIL_RETRY_MS) {
                return null
            }
            artFailedAt.remove(key)
        }
        if (artFailedAt.size > 64) {
            artFailedAt.entries.removeIf { now - it.value >= ART_FAIL_RETRY_MS }
        }
        val gen = artLoadGen
        inFlightArtKey = key
        val path = snap.artPath
        val url = snap.artUrl
        try {
            artExecutor.execute {
                if (artLoadGen != gen) return@execute
                val bmp = decodeScaledArt(path, url, gen)
                if (artLoadGen != gen) return@execute
                if (bmp == null) {
                    artFailedAt[key] = SystemClock.elapsedRealtime()
                    mainHandler.post {
                        if (inFlightArtKey == key && artLoadGen == gen) {
                            inFlightArtKey = null
                        }
                    }
                    return@execute
                }
                artFailedAt.remove(key)
                mainHandler.post {
                    artCache.put(key, bmp)
                    if (artLoadGen == gen) {
                        inFlightArtKey = null
                        val current = lastSnapshot
                        if (current != null && current.artKey == key) {
                            publishState(current, bmp)
                        }
                    }
                }
            }
        } catch (_: Throwable) {
            if (inFlightArtKey == key && artLoadGen == gen) {
                inFlightArtKey = null
            }
        }
        return null
    }

    private fun decodeScaledArt(path: String?, url: String?, gen: Long): Bitmap? {
        if (artLoadGen != gen) return null
        if (path != null) {
            decodeScaledFile(path)?.let { return it }
        }
        if (artLoadGen != gen) return null
        if (url != null && (url.startsWith("http://") || url.startsWith("https://"))) {
            decodeScaledUrl(url, gen)?.let { return it }
        }
        return null
    }

    private fun decodeScaledFile(path: String): Bitmap? {
        return try {
            val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
            BitmapFactory.decodeFile(path, bounds)
            if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
            val opts = BitmapFactory.Options().apply {
                inSampleSize = computeSampleSize(bounds.outWidth, bounds.outHeight, ART_MAX_PX)
                inPreferredConfig = Bitmap.Config.ARGB_8888
            }
            val raw = BitmapFactory.decodeFile(path, opts) ?: return null
            clampBitmap(raw, ART_MAX_PX)
        } catch (_: Throwable) {
            null
        }
    }

    private fun decodeScaledUrl(urlStr: String, gen: Long): Bitmap? {
        if (artLoadGen != gen) return null
        return try {
            val conn = (URL(urlStr).openConnection() as HttpURLConnection).apply {
                connectTimeout = 5000
                readTimeout = 5000
                instanceFollowRedirects = true
                setRequestProperty("User-Agent", ART_USER_AGENT)
            }
            try {
                if (artLoadGen != gen) return null
                if (conn.responseCode !in 200..299) return null
                val bytes = conn.inputStream.use { input ->
                    val out = ByteArrayOutputStream()
                    val buf = ByteArray(16384)
                    var total = 0
                    while (true) {
                        if (artLoadGen != gen) return null
                        val n = input.read(buf)
                        if (n <= 0) break
                        total += n
                        if (total > ART_MAX_DOWNLOAD_BYTES) return null
                        out.write(buf, 0, n)
                    }
                    out.toByteArray()
                }
                if (artLoadGen != gen) return null
                val bounds = BitmapFactory.Options().apply { inJustDecodeBounds = true }
                BitmapFactory.decodeByteArray(bytes, 0, bytes.size, bounds)
                if (bounds.outWidth <= 0 || bounds.outHeight <= 0) return null
                val opts = BitmapFactory.Options().apply {
                    inSampleSize = computeSampleSize(bounds.outWidth, bounds.outHeight, ART_MAX_PX)
                    inPreferredConfig = Bitmap.Config.ARGB_8888
                }
                val raw = BitmapFactory.decodeByteArray(bytes, 0, bytes.size, opts) ?: return null
                clampBitmap(raw, ART_MAX_PX)
            } finally {
                conn.disconnect()
            }
        } catch (_: Throwable) {
            null
        }
    }

    private fun computeSampleSize(w: Int, h: Int, maxPx: Int): Int {
        var sample = 1
        val maxDim = maxOf(w, h)
        while (maxDim / (sample * 2) >= maxPx) {
            sample *= 2
        }
        return sample
    }

    private fun clampBitmap(src: Bitmap, maxPx: Int): Bitmap {
        val maxDim = maxOf(src.width, src.height)
        if (maxDim <= maxPx) return src
        val scale = maxPx.toFloat() / maxDim.toFloat()
        val nw = (src.width * scale).toInt().coerceAtLeast(1)
        val nh = (src.height * scale).toInt().coerceAtLeast(1)
        val scaled = Bitmap.createScaledBitmap(src, nw, nh, true)
        if (scaled !== src) src.recycle()
        return scaled
    }

    private fun requestFocus(): Boolean {
        if (hasFocus && !focusLostTransient && !focusLostPermanent) {
            return true
        }
        val res = audioManager.requestAudioFocus(focusRequest)
        hasFocus = (res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        if (hasFocus) {
            focusLostTransient = false
            focusLostPermanent = false
            focusRegistered = true
            return true
        }
        if (res == AudioManager.AUDIOFOCUS_REQUEST_DELAYED) {
            focusRegistered = true
        }
        Log.w(
            TAG,
            "media-service: requestAudioFocus denied (res=$res, inFg=$inForeground, hasActivity=${NativeBridge.hasActivity()})",
        )
        return false
    }

    private fun abandonFocus() {
        if (focusRegistered || hasFocus || focusLostTransient || focusLostPermanent) {
            audioManager.abandonAudioFocusRequest(focusRequest)
            focusRegistered = false
            hasFocus = false
            focusLostTransient = false
            focusLostPermanent = false
        }
    }

    private fun acquireWakeLock() {
        try {
            val lock = wakeLock ?: run {
                val pm = applicationContext.getSystemService(Context.POWER_SERVICE) as? PowerManager ?: return
                pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "music.nikgob:playback").apply {
                    setReferenceCounted(false)
                }.also { wakeLock = it }
            }
            lock.acquire(WAKE_LOCK_TIMEOUT_MS)
        } catch (t: Throwable) {
            Log.w(TAG, "media-service: acquireWakeLock failed: ${t.message}")
        }
    }

    private fun releaseWakeLock() {
        try {
            wakeLock?.let { if (it.isHeld) it.release() }
        } catch (_: Throwable) {
        }
    }

    private fun setNoisyReceiver(register: Boolean) {
        if (register && !noisyRegistered) {
            val filter = IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(noisyReceiver, filter, RECEIVER_NOT_EXPORTED)
            } else {
                registerReceiver(noisyReceiver, filter)
            }
            noisyRegistered = true
        } else if (!register && noisyRegistered) {
            try {
                unregisterReceiver(noisyReceiver)
            } catch (_: Throwable) {
            }
            noisyRegistered = false
        }
    }

    private fun updateMulticastLock(snap: NoticeSnapshot? = lastSnapshot) {
        val needed = NativeBridge.isActivityForeground() ||
            (snap?.syncActive == true && hasForegroundExecution())
        if (needed) {
            acquireMulticastLock()
        } else {
            releaseMulticastLock()
        }
    }

    private fun acquireMulticastLock() {
        if (multicastLock?.isHeld == true) return
        try {
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager ?: return
            val lock = multicastLock ?: wifi.createMulticastLock("nikgob-mesh-mdns").apply {
                setReferenceCounted(false)
            }
            lock.acquire()
            multicastLock = lock
        } catch (_: Throwable) {
        }
    }

    private fun releaseMulticastLock() {
        try {
            multicastLock?.let { if (it.isHeld) it.release() }
        } catch (_: Throwable) {
        }
        multicastLock = null
    }

    private fun createNotificationChannel() {
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val channel = NotificationChannel(
            CHANNEL_ID,
            getString(R.string.channel_playback_name),
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = getString(R.string.channel_playback_desc)
            lockscreenVisibility = Notification.VISIBILITY_PUBLIC
            setShowBadge(false)
            setSound(null, null)
        }
        nm.createNotificationChannel(channel)
        DataSyncService.ensureChannel(this)
    }
}
