package dev.nikgob.music

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.media.AudioAttributes
import android.media.AudioFocusRequest
import android.media.AudioManager
import android.net.wifi.WifiManager
import android.os.Build
import android.os.IBinder
import android.support.v4.media.MediaMetadataCompat
import android.support.v4.media.session.MediaSessionCompat
import android.support.v4.media.session.PlaybackStateCompat
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.media.app.NotificationCompat.MediaStyle
import org.json.JSONObject
import kotlin.system.exitProcess

/**
 * Background playback anchor required by Android:
 * - Keeps the Rust AAudio engine and Mesh alive with the screen off
 * - Publishes lock-screen / Bluetooth AVRCP controls via MediaSessionCompat
 * - Coordinates AudioFocus (ducking/pausing on calls & prompts) and headphone unplug
 * - Holds a Wi-Fi MulticastLock so mDNS discovers the PC & Raspberry Pi on LAN
 * - Cleanly shuts down when the user explicitly swipes the app away from Recents
 */
class MediaPlaybackService : Service() {

    companion object {
        private const val TAG = "nikgob"
        private const val CHANNEL_ID = "nikgob_playback"
        private const val NOTIFICATION_ID = 4721
        private const val ACTION_MEDIA_CTRL = "dev.nikgob.music.MEDIA_CTRL"
        private const val EXTRA_ACTION = "dev.nikgob.music.ACTION"
    }

    private lateinit var mediaSession: MediaSessionCompat
    private lateinit var audioManager: AudioManager
    private lateinit var focusRequest: AudioFocusRequest
    private var multicastLock: WifiManager.MulticastLock? = null
    private var hasFocus = false
    private var inForeground = false
    private var noisyRegistered = false
    private var ctrlRegistered = false
    private var cachedArtPath: String? = null
    private var cachedArtBitmap: Bitmap? = null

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

    // Broadcast-based notification buttons work reliably in the background and
    // on Android 12-16 even when the service is paused (not foreground).
    private val mediaCtrlReceiver = object : BroadcastReceiver() {
        override fun onReceive(context: Context?, intent: Intent?) {
            if (intent?.action != ACTION_MEDIA_CTRL) return
            val code = intent.getIntExtra(EXTRA_ACTION, 0)
            if (code != 0) {
                Log.i(TAG, "media-service: notification action=$code")
                NativeBridge.onMediaAction(code)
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

        mediaSession = MediaSessionCompat(this, "music.nikgob").apply {
            setFlags(
                MediaSessionCompat.FLAG_HANDLES_MEDIA_BUTTONS or
                    MediaSessionCompat.FLAG_HANDLES_TRANSPORT_CONTROLS
            )
            setCallback(object : MediaSessionCompat.Callback() {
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
            })
        }

        registerCtrlReceiver()
        acquireMulticastLock()
        NativeBridge.attachService(this)
        NativeBridge.requestMediaNotice()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val actionCode = intent?.getIntExtra(EXTRA_ACTION, 0) ?: 0
        if (actionCode != 0) {
            NativeBridge.onMediaAction(actionCode)
        }
        return START_NOT_STICKY
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        // User explicitly swiped the app away from Recents: stop playback
        // cleanly and exit the process so reopening always starts fresh.
        Log.i(TAG, "media-service: task removed -> stopping playback and exiting")
        NativeBridge.onMediaAction(NativeBridge.ACTION_STOP)
        if (inForeground) {
            ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
            inForeground = false
        }
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        nm.cancel(NOTIFICATION_ID)
        NativeBridge.shutdownHost()
        stopSelf()
        exitProcess(0)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        NativeBridge.attachService(null)
        unregisterCtrlReceiver()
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
        val active = obj.optBoolean("active", false)
        val playing = obj.optBoolean("playing", false)
        val buffering = obj.optBoolean("buffering", false)
        val title = obj.optString("title", "")
        val artist = obj.optString("artist", "")
        val album = obj.optString("album", "")
        val durationMs = obj.optLong("duration_ms", 0L)
        val positionMs = obj.optLong("position_ms", 0L)
        val speed = obj.optDouble("speed", 1.0).toFloat()
        val canPrev = obj.optBoolean("can_prev", false)
        val canNext = obj.optBoolean("can_next", false)
        val canSeek = obj.optBoolean("can_seek", false)
        val artPath = obj.optString("art_path", "").ifEmpty { null }

        Log.i(TAG, "media-service: notice active=$active playing=$playing title=$title")

        if (playing || buffering) {
            requestFocus()
            setNoisyReceiver(true)
        } else {
            setNoisyReceiver(false)
            if (!active) {
                abandonFocus()
            }
        }

        mediaSession.isActive = active
        val art = loadArtBitmap(artPath)

        mediaSession.setMetadata(
            MediaMetadataCompat.Builder()
                .putString(MediaMetadataCompat.METADATA_KEY_TITLE, title)
                .putString(MediaMetadataCompat.METADATA_KEY_ARTIST, artist)
                .putString(MediaMetadataCompat.METADATA_KEY_ALBUM, album)
                .putLong(MediaMetadataCompat.METADATA_KEY_DURATION, durationMs)
                .apply { if (art != null) putBitmap(MediaMetadataCompat.METADATA_KEY_ALBUM_ART, art) }
                .build()
        )

        var actions = PlaybackStateCompat.ACTION_PLAY_PAUSE or PlaybackStateCompat.ACTION_STOP
        actions = actions or if (playing || buffering) {
            PlaybackStateCompat.ACTION_PAUSE
        } else {
            PlaybackStateCompat.ACTION_PLAY
        }
        if (canPrev) actions = actions or PlaybackStateCompat.ACTION_SKIP_TO_PREVIOUS
        if (canNext) actions = actions or PlaybackStateCompat.ACTION_SKIP_TO_NEXT
        if (canSeek) actions = actions or PlaybackStateCompat.ACTION_SEEK_TO

        val pbState = when {
            buffering -> PlaybackStateCompat.STATE_BUFFERING
            playing -> PlaybackStateCompat.STATE_PLAYING
            active -> PlaybackStateCompat.STATE_PAUSED
            else -> PlaybackStateCompat.STATE_STOPPED
        }
        mediaSession.setPlaybackState(
            PlaybackStateCompat.Builder()
                .setActions(actions)
                .setState(pbState, positionMs, if (playing) speed else 0f)
                .build()
        )

        if (!active) {
            if (inForeground) {
                ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_REMOVE)
                inForeground = false
            }
            return
        }

        val notification = buildNotification(title, artist, album, playing || buffering, canPrev, canNext, art)
        if (playing || buffering) {
            val type = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
            } else {
                0
            }
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, type)
            inForeground = true
        } else {
            if (inForeground) {
                ServiceCompat.stopForeground(this, ServiceCompat.STOP_FOREGROUND_DETACH)
                inForeground = false
            }
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
            nm.notify(NOTIFICATION_ID, notification)
        }
    }

    private fun buildNotification(
        title: String,
        artist: String,
        album: String,
        playing: Boolean,
        canPrev: Boolean,
        canNext: Boolean,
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
            .setContentTitle(title.ifEmpty { getString(R.string.app_name) })
            .setContentText(artist)
            .setSubText(album.ifEmpty { null })
            .setContentIntent(openIntent)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .setOngoing(playing)
            .setOnlyAlertOnce(true)
            .setLargeIcon(art)

        val compactIndices = mutableListOf<Int>()
        var idx = 0
        if (canPrev) {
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
            actionIntent(if (playing) NativeBridge.ACTION_PAUSE else NativeBridge.ACTION_PLAY, 102),
        )
        compactIndices.add(idx++)
        if (canNext) {
            builder.addAction(
                android.R.drawable.ic_media_next,
                getString(R.string.action_next),
                actionIntent(NativeBridge.ACTION_NEXT, 103),
            )
            compactIndices.add(idx)
        }

        builder.setStyle(
            MediaStyle()
                .setMediaSession(mediaSession.sessionToken)
                .setShowActionsInCompactView(*compactIndices.toIntArray())
        )
        return builder.build()
    }

    private fun actionIntent(code: Int, reqCode: Int): PendingIntent {
        val intent = Intent(ACTION_MEDIA_CTRL)
            .setPackage(packageName)
            .putExtra(EXTRA_ACTION, code)
        return PendingIntent.getBroadcast(
            this,
            reqCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
    }

    private fun registerCtrlReceiver() {
        if (ctrlRegistered) return
        val filter = IntentFilter(ACTION_MEDIA_CTRL)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            registerReceiver(mediaCtrlReceiver, filter, RECEIVER_NOT_EXPORTED)
        } else {
            registerReceiver(mediaCtrlReceiver, filter)
        }
        ctrlRegistered = true
    }

    private fun unregisterCtrlReceiver() {
        if (!ctrlRegistered) return
        try {
            unregisterReceiver(mediaCtrlReceiver)
        } catch (_: Throwable) {
        }
        ctrlRegistered = false
    }

    private fun loadArtBitmap(path: String?): Bitmap? {
        if (path == cachedArtPath) return cachedArtBitmap
        cachedArtPath = path
        cachedArtBitmap = path?.let {
            try {
                BitmapFactory.decodeFile(it)
            } catch (_: Throwable) {
                null
            }
        }
        return cachedArtBitmap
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
    }
}
