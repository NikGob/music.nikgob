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
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.media.app.NotificationCompat.MediaStyle
import org.json.JSONObject

/**
 * Background playback anchor required by Android:
 * - Keeps the Rust AAudio engine and Mesh alive with the screen off
 * - Publishes lock-screen / Bluetooth AVRCP controls via MediaSessionCompat
 * - Coordinates AudioFocus (ducking/pausing on calls & prompts) and headphone unplug
 * - Holds a Wi-Fi MulticastLock so mDNS discovers the PC & Raspberry Pi on LAN
 */
class MediaPlaybackService : Service() {

    companion object {
        private const val CHANNEL_ID = "nikgob_playback"
        private const val NOTIFICATION_ID = 4721
        private const val EXTRA_ACTION = "dev.nikgob.music.ACTION"
    }

    private lateinit var mediaSession: MediaSessionCompat
    private lateinit var audioManager: AudioManager
    private lateinit var focusRequest: AudioFocusRequest
    private var multicastLock: WifiManager.MulticastLock? = null
    private var hasFocus = false
    private var inForeground = false
    private var noisyRegistered = false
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
            setCallback(object : MediaSessionCompat.Callback() {
                override fun onPlay() = NativeBridge.onMediaAction(NativeBridge.ACTION_PLAY)
                override fun onPause() = NativeBridge.onMediaAction(NativeBridge.ACTION_PAUSE)
                override fun onStop() = NativeBridge.onMediaAction(NativeBridge.ACTION_STOP)
                override fun onSkipToNext() = NativeBridge.onMediaAction(NativeBridge.ACTION_NEXT)
                override fun onSkipToPrevious() = NativeBridge.onMediaAction(NativeBridge.ACTION_PREVIOUS)
                override fun onSeekTo(pos: Long) = NativeBridge.onSeekTo(pos)
            })
        }

        acquireMulticastLock()
        NativeBridge.attachService(this)
        NativeBridge.requestMediaNotice()
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        val actionCode = intent?.getIntExtra(EXTRA_ACTION, 0) ?: 0
        if (actionCode != 0) {
            NativeBridge.onMediaAction(actionCode)
        }
        return START_STICKY
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        NativeBridge.attachService(null)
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

        var actions = PlaybackStateCompat.ACTION_PLAY or
            PlaybackStateCompat.ACTION_PAUSE or
            PlaybackStateCompat.ACTION_PLAY_PAUSE or
            PlaybackStateCompat.ACTION_STOP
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

        val notification = buildNotification(title, artist, album, playing, canPrev, canNext, art)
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

        var compactIndices = mutableListOf<Int>()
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
            actionIntent(NativeBridge.ACTION_TOGGLE_PLAY, 102),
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
        val intent = Intent(this, MediaPlaybackService::class.java).putExtra(EXTRA_ACTION, code)
        return PendingIntent.getService(
            this,
            reqCode,
            intent,
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )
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
            unregisterReceiver(noisyReceiver)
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
            // Mesh still works over direct iroh addresses if multicast is unavailable.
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
