package dev.nikgob.music

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.content.ContextCompat

/**
 * Explicit manifest-registered receiver for media notification buttons.
 * Unlike a dynamically registered RECEIVER_NOT_EXPORTED receiver, this always
 * delivers SystemUI PendingIntents across Android 13-16 and HyperOS even after
 * the service detaches on pause, and re-promotes [MediaPlaybackService] into
 * foreground using the notification click's background-FGS exemption.
 */
class MediaActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context?, intent: Intent?) {
        val code = intent?.getIntExtra(MediaPlaybackService.EXTRA_ACTION, 0) ?: 0
        if (code == 0) return
        if (context != null) {
            NativeBridge.initContext(context)
        }
        val hasService = NativeBridge.hasService()
        val inFg = NativeBridge.isServiceInForeground()
        Log.i("nikgob", "media-receiver: action=$code hasService=$hasService inFg=$inFg")

        if (code == NativeBridge.ACTION_STOP) {
            NativeBridge.onExplicitStop()
            NativeBridge.onMediaAction(code)
            return
        }

        val resumesPlayback = code == NativeBridge.ACTION_PLAY ||
            code == NativeBridge.ACTION_TOGGLE_PLAY ||
            code == NativeBridge.ACTION_NEXT ||
            code == NativeBridge.ACTION_PREVIOUS
        if (resumesPlayback) {
            NativeBridge.clearExplicitStop()
        }
        if (context != null && resumesPlayback && (!hasService || !inFg)) {
            val svcIntent = Intent(context, MediaPlaybackService::class.java)
                .setAction(MediaPlaybackService.ACTION_MEDIA_CTRL)
                .putExtra(MediaPlaybackService.EXTRA_ACTION, code)
                .putExtra(MediaPlaybackService.EXTRA_ENSURE_FOREGROUND, true)
            try {
                ContextCompat.startForegroundService(context, svcIntent)
                return
            } catch (t: Throwable) {
                Log.w("nikgob", "media-receiver: startForegroundService failed for action=$code: ${t.message}")
            }
        }
        if (context != null && !NativeBridge.hasActivity() && !NativeBridge.isHostReady()) {
            NativeBridge.ensureHostStarted(context)
        }
        NativeBridge.onMediaAction(code)
    }
}
