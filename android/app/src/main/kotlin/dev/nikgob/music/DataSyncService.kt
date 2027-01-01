package dev.nikgob.music

import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat
import java.lang.ref.WeakReference

/**
 * Dedicated Android 15-compliant `dataSync` foreground service for background
 * mesh library downloads when [MediaPlaybackService] is not already holding
 * foreground execution.
 *
 * Isolating `dataSync` into its own service ensures [onTimeout] can cleanly
 * call [stopSelf] within Android 15's timeout deadline without interrupting
 * active [MediaPlaybackService] audio playback.
 */
class DataSyncService : Service() {

    companion object {
        private const val TAG = "nikgob"
        private const val CHANNEL_SYNC_ID = "nikgob_sync"
        private const val SYNC_NOTIFICATION_ID = 4722

        private val mainHandler = Handler(Looper.getMainLooper())
        @Volatile
        private var activeInstance: WeakReference<DataSyncService> = WeakReference(null)
        @Volatile
        private var desiredForeground = false
        @Volatile
        private var timedOut = false
        @Volatile
        private var latestSyncActive = false
        @Volatile
        private var latestDone = 0L
        @Volatile
        private var latestTotal = 0L
        @Volatile
        private var latestSpeed = 0L

        fun isTimedOut(): Boolean = timedOut

        fun isHoldingForeground(): Boolean = activeInstance.get()?.inForeground == true

        fun ensureChannel(context: Context) {
            val nm = context.applicationContext.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                ?: return
            val syncChannel = NotificationChannel(
                CHANNEL_SYNC_ID,
                context.getString(R.string.channel_sync_name),
                NotificationManager.IMPORTANCE_LOW,
            ).apply {
                description = context.getString(R.string.channel_sync_desc)
                setShowBadge(false)
                setSound(null, null)
            }
            nm.createNotificationChannel(syncChannel)
        }

        fun updateSyncState(
            context: Context,
            syncActive: Boolean,
            done: Long,
            total: Long,
            speed: Long,
            mediaHoldingForeground: Boolean,
        ) {
            val appCtx = context.applicationContext
            if (Looper.myLooper() == Looper.getMainLooper()) {
                applySyncStateOnMain(appCtx, syncActive, done, total, speed, mediaHoldingForeground)
            } else {
                mainHandler.post {
                    applySyncStateOnMain(appCtx, syncActive, done, total, speed, mediaHoldingForeground)
                }
            }
        }

        fun stopNow(context: Context, removeNotification: Boolean = true) {
            val appCtx = context.applicationContext
            desiredForeground = false
            latestSyncActive = false
            timedOut = false
            activeInstance.get()?.stopSync(keepNotification = !removeNotification)
            if (removeNotification) {
                val nm = appCtx.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
                nm?.cancel(SYNC_NOTIFICATION_ID)
            }
        }

        private fun applySyncStateOnMain(
            appCtx: Context,
            syncActive: Boolean,
            done: Long,
            total: Long,
            speed: Long,
            mediaHoldingForeground: Boolean,
        ) {
            val nm = appCtx.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager ?: return
            if (!syncActive) {
                latestSyncActive = false
                latestDone = 0L
                latestTotal = 0L
                latestSpeed = 0L
                desiredForeground = false
                timedOut = false
                activeInstance.get()?.stopSync(keepNotification = false)
                nm.cancel(SYNC_NOTIFICATION_ID)
                return
            }

            latestSyncActive = true
            latestDone = done
            latestTotal = total
            latestSpeed = speed
            ensureChannel(appCtx)
            val notif = buildSyncNotification(appCtx, done, total, speed)

            if (mediaHoldingForeground) {
                // MediaPlaybackService already holds foreground execution; do not
                // consume Android 15's 6-hour dataSync FGS quota while playing.
                desiredForeground = false
                activeInstance.get()?.stopSync(keepNotification = true)
                safeNotify(nm, SYNC_NOTIFICATION_ID, notif)
                return
            }

            if (timedOut) {
                desiredForeground = false
                activeInstance.get()?.stopSync(keepNotification = false)
                safeNotify(nm, SYNC_NOTIFICATION_ID, notif)
                return
            }

            desiredForeground = true
            val svc = activeInstance.get()
            if (svc != null && svc.inForeground) {
                safeNotify(nm, SYNC_NOTIFICATION_ID, notif)
                return
            }

            try {
                ContextCompat.startForegroundService(appCtx, Intent(appCtx, DataSyncService::class.java))
            } catch (t: Throwable) {
                desiredForeground = false
                Log.w(TAG, "data-sync-service: startForegroundService failed: ${t.message}")
                safeNotify(nm, SYNC_NOTIFICATION_ID, notif)
                NativeBridge.onDataSyncForegroundChanged()
            }
        }

        private fun buildSyncNotification(context: Context, done: Long, total: Long, speed: Long): Notification {
            val openIntent = PendingIntent.getActivity(
                context,
                1,
                Intent(context, MainActivity::class.java).apply {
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
            return NotificationCompat.Builder(context, CHANNEL_SYNC_ID)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(context.getString(R.string.sync_title))
                .setContentText(progressText)
                .setContentIntent(openIntent)
                .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setSilent(true)
                .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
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

        private fun dataSyncFgsType(): Int =
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC
            } else {
                0
            }

        private fun safeNotify(nm: NotificationManager, id: Int, notification: Notification) {
            try {
                nm.notify(id, notification)
            } catch (t: Throwable) {
                Log.w(TAG, "data-sync-service: notify failed (id=$id): ${t.message}")
            }
        }
    }

    @Volatile
    private var inForeground = false

    override fun onCreate() {
        super.onCreate()
        NativeBridge.initContext(this)
        ensureChannel(this)
        activeInstance = WeakReference(this)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        activeInstance = WeakReference(this)
        val nm = getSystemService(Context.NOTIFICATION_SERVICE) as NotificationManager
        val notif = buildSyncNotification(this, latestDone, latestTotal, latestSpeed)
        // Always satisfy Android's startForegroundService() 5-second contract
        // before deciding whether sync still needs foreground execution.
        if (!safeStartForeground(notif, nm)) {
            desiredForeground = false
            if (latestSyncActive) {
                safeNotify(nm, SYNC_NOTIFICATION_ID, notif)
            }
            clearActiveInstance()
            stopSelf()
            return START_NOT_STICKY
        }

        if (!desiredForeground || !latestSyncActive || timedOut) {
            val keepNotif = latestSyncActive
            stopSync(keepNotification = keepNotif)
            if (keepNotif) {
                safeNotify(nm, SYNC_NOTIFICATION_ID, notif)
            }
        }
        return START_NOT_STICKY
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        // Android 15 requires stopping a timed-out dataSync service promptly
        // via stopSelf() to avoid RemoteServiceException / ANR.
        Log.w(TAG, "data-sync-service: foreground timeout (startId=$startId, type=$fgsType) -> stopping service")
        timedOut = true
        desiredForeground = false
        stopForegroundCompat(ServiceCompat.STOP_FOREGROUND_REMOVE)
        clearActiveInstance()
        stopSelf()
    }

    override fun onTaskRemoved(rootIntent: Intent?) {
        desiredForeground = false
        latestSyncActive = false
        stopSync(keepNotification = false)
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onDestroy() {
        val wasForeground = inForeground
        clearActiveInstance()
        inForeground = false
        if (wasForeground) {
            NativeBridge.onDataSyncForegroundChanged()
        }
        super.onDestroy()
    }

    private fun stopSync(keepNotification: Boolean) {
        clearActiveInstance()
        if (inForeground) {
            val fgFlags = if (keepNotification) {
                ServiceCompat.STOP_FOREGROUND_DETACH
            } else {
                ServiceCompat.STOP_FOREGROUND_REMOVE
            }
            stopForegroundCompat(fgFlags)
        }
        if (!keepNotification) {
            val nm = getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            nm?.cancel(SYNC_NOTIFICATION_ID)
        }
        stopSelf()
    }

    private fun safeStartForeground(notification: Notification, nm: NotificationManager): Boolean {
        if (inForeground) {
            safeNotify(nm, SYNC_NOTIFICATION_ID, notification)
            return true
        }
        return try {
            ServiceCompat.startForeground(this, SYNC_NOTIFICATION_ID, notification, dataSyncFgsType())
            inForeground = true
            NativeBridge.onDataSyncForegroundChanged()
            true
        } catch (t: Throwable) {
            Log.w(TAG, "data-sync-service: startForeground failed: ${t.message}")
            false
        }
    }

    private fun stopForegroundCompat(flags: Int) {
        val wasForeground = inForeground
        try {
            ServiceCompat.stopForeground(this, flags)
        } catch (_: Throwable) {
        }
        inForeground = false
        if (wasForeground) {
            NativeBridge.onDataSyncForegroundChanged()
        }
    }

    private fun clearActiveInstance() {
        if (activeInstance.get() === this) {
            activeInstance = WeakReference(null)
        }
    }
}
