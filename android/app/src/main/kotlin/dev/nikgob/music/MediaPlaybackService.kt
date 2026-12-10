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
        private const val CHANNEL_SYNC_ID = "nikgob_sync"
        private const val NOTIFICATION_ID = 4721
        private const val SYNC_NOTIFICATION_ID = 4722
        const val ACTION_MEDIA_CTRL = "dev.nikgob.music.MEDIA_CTRL"
        const val EXTRA_ACTION = "dev.nikgob.music.ACTION"
        private const val CUSTOM_ACTION_TOGGLE_LIKE = "dev.nikgob.music.TOGGLE_LIKE"
        // Safe upper bound well below Android's 1 MB Binder transaction limit.
        private const val ART_MAX_PX = 320
        private const val ART_PLACEHOLDER_PX = 128
        private const val ART_MAX_DOWNLOAD_BYTES = 8 * 1024 * 1024
        private const val ART_FAIL_RETRY_MS = 8_000L
        private const val ART_USER_AGENT = "nikgob-music/0.1.0"
        private const val MEDIA_BUTTON_IDLE_TIMEOUT_MS = 1_500L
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
    private var hasFocus = false
    private var inForeground = false
    private var foregroundId = 0
    private var foregroundType = 0
    private var dataSyncTimedOut = false
    private var noisyRegistered = false
    @Volatile
    private var artLoadGen: Long = 0L
    private var currentArtKey: String? = null
    private var inFlightArtKey: String? = null
    private var lastSnapshot: NoticeSnapshot? = null

    private val pendingFgsCleanup = Runnable {
        val snap = lastSnapshot
        val needsForeground = snap != null && (snap.playing || snap.buffering || (snap.syncActive && !dataSyncTimedOut))
        if (needsForeground) return@Runnable
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        if (inForeground) {
            val keepPaused = snap?.active == true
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
        if (snap?.active != true && !NativeBridge.hasActivity()) {
            stopSelf()
        }
    }

    private val focusListener = AudioManager.OnAudioFocusChangeListener { change ->
        when (change) {
            AudioManager.AUDIOFOCUS_GAIN -> {
                hasFocus = true
                NativeBridge.onAudioFocus(NativeBridge.FOCUS_GAIN)
            }
            AudioManager.AUDIOFOCUS_LOSS -> {
                hasFocus = false
                NativeBridge.onAudioFocus(NativeBridge.FOCUS_LOSS)
            }
            AudioManager.AUDIOFOCUS_LOSS_TRANSIENT -> {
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
        val mbrIntent = PendingIntent.getBroadcast(
            this,
            0,
            Intent(Intent.ACTION_MEDIA_BUTTON).setComponent(mbrComponent),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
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

                    if (event.action != KeyEvent.ACTION_DOWN || event.repeatCount > 0) return true
                    val code = when (event.keyCode) {
                        KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE,
                        KeyEvent.KEYCODE_HEADSETHOOK -> NativeBridge.ACTION_TOGGLE_PLAY
                        KeyEvent.KEYCODE_MEDIA_PLAY -> NativeBridge.ACTION_PLAY
                        KeyEvent.KEYCODE_MEDIA_PAUSE -> NativeBridge.ACTION_PAUSE
                        KeyEvent.KEYCODE_MEDIA_STOP -> NativeBridge.ACTION_STOP
                        KeyEvent.KEYCODE_MEDIA_NEXT -> NativeBridge.ACTION_NEXT
                        KeyEvent.KEYCODE_MEDIA_PREVIOUS -> NativeBridge.ACTION_PREVIOUS
                        else -> 0
                    }
                    if (code != 0) {
                        Log.i(TAG, "media-session: keyEvent=${event.keyCode} -> action=$code")
                        NativeBridge.onMediaAction(code)
                        return true
                    }
                    return super.onMediaButtonEvent(mediaButtonEvent)
                }

                override fun onPlay() {
                    Log.i(TAG, "media-session: onPlay")
                    NativeBridge.onMediaAction(NativeBridge.ACTION_PLAY)
                }

                override fun onPause() {
                    Log.i(TAG, "media-session: onPause")
                    NativeBridge.onMediaAction(NativeBridge.ACTION_PAUSE)
                }

                override fun onStop() {
                    Log.i(TAG, "media-session: onStop")
                    NativeBridge.onMediaAction(NativeBridge.ACTION_STOP)
                }

                override fun onSkipToNext() {
                    Log.i(TAG, "media-session: onSkipToNext")
                    NativeBridge.onMediaAction(NativeBridge.ACTION_NEXT)
                }

                override fun onSkipToPrevious() {
                    Log.i(TAG, "media-session: onSkipToPrevious")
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

        acquireMulticastLock()
        NativeBridge.attachService(this)
        NativeBridge.requestMediaNotice()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        if (intent != null) {
            // MediaButtonReceiver starts this service via startForegroundService()
            // on Android 8+. Satisfy the 5-second FGS contract immediately, then
            // drop foreground (and stopSelf if idle with no Activity) if playback
            // does not become active shortly afterward.
            if (intent.action == Intent.ACTION_MEDIA_BUTTON && !inForeground) {
                val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
                val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                } else {
                    0
                }
                safeStartForeground(NOTIFICATION_ID, buildProvisionalNotification(), type, nm)
                mainHandler.removeCallbacks(pendingFgsCleanup)
                mainHandler.postDelayed(pendingFgsCleanup, MEDIA_BUTTON_IDLE_TIMEOUT_MS)
            }
            MediaButtonReceiver.handleIntent(mediaSession, intent)
            val actionCode = intent.getIntExtra(EXTRA_ACTION, 0)
            if (actionCode != 0) {
                Log.i(TAG, "media-service: startCommand action=$actionCode")
                NativeBridge.onMediaAction(actionCode)
            }
        }
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 14/15 enforces a 6-hour limit on dataSync foreground services.
        // Drop dataSync cleanly so the OS never throws a crash exception, while
        // preserving mediaPlayback foreground if audio is still playing.
        Log.w(TAG, "media-service: foreground timeout (type=$fgsType) -> detaching dataSync")
        dataSyncTimedOut = true
        val snap = lastSnapshot
        if (snap != null && snap.active && (snap.playing || snap.buffering)) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            val art = snap.artKey?.let { artCache.get(it) } ?: placeholderBitmap
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
            } else {
                0
            }
            safeStartForeground(NOTIFICATION_ID, buildNotification(snap, true, art), type, nm)
            return
        }
        if (inForeground) {
            stopForegroundCompat(ServiceCompat.STOP_FOREGROUND_DETACH)
        }
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // User explicitly swiped the app away from Recents: stop playback
        // cleanly and exit the process so reopening always starts fresh.
        Log.i(TAG, "media-service: task removed -> stopping playback and exiting")
        mainHandler.removeCallbacks(pendingFgsCleanup)
        NativeBridge.onMediaAction(NativeBridge.ACTION_STOP)
        if (inForeground) {
            stopForegroundCompat(ServiceCompat.STOP_FOREGROUND_REMOVE)
        }
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.cancel(NOTIFICATION_ID)
        nm.cancel(SYNC_NOTIFICATION_ID)
        NativeBridge.shutdownHost()
        stopSelf()
        exitProcess(0)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        mainHandler.removeCallbacksAndMessages(null)
        NativeBridge.attachService(null)
        artExecutor.shutdownNow()
        setNoisyReceiver(false)
        abandonFocus()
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
        lastSnapshot = snap
        Log.i(TAG, "media-service: notice active=${snap.active} playing=${snap.playing} sync=${snap.syncActive} title=${snap.title}")

        if (snap.playing || snap.buffering) {
            requestFocus()
            setNoisyReceiver(true)
        } else {
            setNoisyReceiver(false)
            if (!snap.active) {
                abandonFocus()
            }
        }

        val art = requestArtAsync(snap)
        publishState(snap, art)
    }

    private fun publishState(snap: NoticeSnapshot, art: Bitmap?) {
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

        try {
            val meta = MediaMetadataCompat.Builder()
                .putString(MediaMetadataCompat.METADATA_KEY_MEDIA_ID, snap.trackId.ifEmpty { snap.title })
                .putString(MediaMetadataCompat.METADATA_KEY_TITLE, snap.title)
                .putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_TITLE, snap.title)
                .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, snap.artist)
                .putString(MediaMetadataCompat.METADATA_KEY_DISPLAY_SUBTITLE, snap.artist)
                .putString(MediaMetadataCompat.METADATA_KEY_ALBUM, snap.album)
                .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, snap.durationMs)
                .putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, displayArt)
                .build()
            mediaSession.setMetadata(meta)
        } catch (t: Throwable) {
            Log.w(TAG, "media-service: setMetadata failed: ${t.message}")
        }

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
        val likeLabel = getString(if (snap.liked) R.string.action_unlike else R.string.action_like)
        val likeIcon = if (snap.liked) R.drawable.ic_heart_filled else R.drawable.ic_heart_outline
        try {
            val stateBuilder = PlaybackStateCompat.Builder()
                .setActions(actions)
                .setState(
                    pbState,
                    snap.positionMs,
                    if (snap.playing) snap.speed else 0f,
                    SystemClock.elapsedRealtime(),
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
        } catch (t: Throwable) {
            Log.w(TAG, "media-service: setPlaybackState failed: ${t.message}")
        }

        mediaSession.isActive = snap.active

        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val isPlayingNow = snap.active && (snap.playing || snap.buffering)
        if (!snap.syncActive) {
            dataSyncTimedOut = false
        }
        val canSyncForeground = snap.syncActive && !dataSyncTimedOut
        val mediaNotification = if (snap.active) {
            buildNotification(snap, isPlayingNow, displayArt)
        } else {
            null
        }
        val syncNotification = if (snap.syncActive) {
            buildSyncNotification(snap.syncDone, snap.syncTotal, snap.syncSpeed)
        } else {
            null
        }

        if (isPlayingNow && mediaNotification != null) {
            mainHandler.removeCallbacks(pendingFgsCleanup)
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                var t = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                if (canSyncForeground) {
                    t = t or ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
                }
                t
            } else {
                0
            }
            safeStartForeground(NOTIFICATION_ID, mediaNotification, type, nm)
            if (syncNotification != null) {
                safeNotify(nm, SYNC_NOTIFICATION_ID, syncNotification)
            } else {
                nm.cancel(SYNC_NOTIFICATION_ID)
            }
        } else if (canSyncForeground && syncNotification != null) {
            mainHandler.removeCallbacks(pendingFgsCleanup)
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            } else {
                0
            }
            safeStartForeground(SYNC_NOTIFICATION_ID, syncNotification, type, nm)
            if (mediaNotification != null) {
                safeNotify(nm, NOTIFICATION_ID, mediaNotification)
            } else {
                nm.cancel(NOTIFICATION_ID)
            }
        } else {
            if (inForeground) {
                val flags = if (mediaNotification != null) {
                    ServiceCompat.STOP_FOREGROUND_DETACH
                } else {
                    ServiceCompat.STOP_FOREGROUND_REMOVE
                }
                stopForegroundCompat(flags)
            }
            if (syncNotification != null) {
                safeNotify(nm, SYNC_NOTIFICATION_ID, syncNotification)
            } else {
                nm.cancel(SYNC_NOTIFICATION_ID)
            }
            if (mediaNotification != null) {
                safeNotify(nm, NOTIFICATION_ID, mediaNotification)
            } else {
                nm.cancel(NOTIFICATION_ID)
            }
        }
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

    private fun safeStartForeground(id: Int, notification: Notification, type: Int, nm: NotificationManager) {
        if (inForeground && foregroundId == id && foregroundType == type) {
            safeNotify(nm, id, notification)
            return
        }
        try {
            ServiceCompat.startForeground(this, id, notification, type)
            inForeground = true
            foregroundId = id
            foregroundType = type
        } catch (t: Throwable) {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q &&
                (type and ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK) != 0 &&
                (type and ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC) != 0
            ) {
                val mediaOnly = ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                try {
                    ServiceCompat.startForeground(this, id, notification, mediaOnly)
                    inForeground = true
                    foregroundId = id
                    foregroundType = mediaOnly
                    return
                } catch (t2: Throwable) {
                    Log.w(TAG, "media-service: media-only startForeground fallback failed: ${t2.message}")
                }
            }
            Log.w(TAG, "media-service: startForeground failed (id=$id, type=$type): ${t.message}")
            safeNotify(nm, id, notification)
        }
    }

    private fun buildProvisionalNotification(): Notification {
        val snap = lastSnapshot
        if (snap != null && snap.active) {
            val art = snap.artKey?.let { artCache.get(it) } ?: placeholderBitmap
            return buildNotification(snap, false, art)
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
            .build()
    }

    private fun buildSyncNotification(done: Long, total: Long, speed: Long): Notification {
        val openIntent = PendingIntent.getActivity(
            this,
            1,
            Intent(this, MainActivity::class.java).apply {
                flags = Intent.FLAG_ACTIVITY_SINGLE_TOP or Intent.FLAG_ACTIVITY_CLEAR_TOP
            },
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
        val permille = if (total > 0L) ((done.coerceAtLeast(0L) * 1000L) / total).toInt().coerceIn(0, 1000) else 0
        val progressText = buildString {
            append(formatBytes(done))
            append(" / ")
            append(formatBytes(total))
            if (speed > 0L) {
                append(" • ")
                append(formatBytes(speed))
                append("/s")
            }
        }
        return NotificationCompat.Builder(this, CHANNEL_SYNC_ID)
            .setSmallIcon(R.drawable.ic_notification)
            .setContentTitle(getString(R.string.sync_title))
            .setContentText(progressText)
            .setContentIntent(openIntent)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setSilent(true)
            .setProgress(1000, permille, total <= 0L)
            .build()
    }

    private fun formatBytes(bytes: Long): String {
        val b = bytes.coerceAtLeast(0L).toDouble()
        return when {
            b >= 1_073_741_824.0 -> String.format("%.1f GB", b / 1_073_741_824.0)
            b >= 1_048_576.0 -> String.format("%.1f MB", b / 1_048_576.0)
            b >= 1_024.0 -> String.format("%.0f KB", b / 1_024.0)
            else -> "${bytes.coerceAtLeast(0L)} B"
        }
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
            .setShowWhen(false)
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

    private fun requestFocus() {
        if (!hasFocus) {
            val res = audioManager.requestAudioFocus(focusRequest)
            hasFocus = (res == AudioManager.AUDIOFOCUS_REQUEST_GRANTED)
        }
    }

    private fun abandonFocus() {
        if (hasFocus) {
            audioManager.abandonAudioFocusRequest(focusRequest)
            hasFocus = false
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

    private fun acquireMulticastLock() {
        try {
            val wifi = applicationContext.getSystemService(Context.WIFI_SERVICE) as? WifiManager ?: return
            val lock = wifi.createMulticastLock("nikgob-mesh-mdns")
            lock.setReferenceCounted(false)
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
            setShowBadge(false)
        }
        nm.createNotificationChannel(channel)
        val syncChannel = NotificationChannel(
            CHANNEL_SYNC_ID,
            getString(R.string.channel_sync_name),
            NotificationManager.IMPORTANCE_LOW,
        ).apply {
            description = getString(R.string.channel_sync_desc)
            setShowBadge(false)
            setSound(null, null)
        }
        nm.createNotificationChannel(syncChannel)
    }
}
