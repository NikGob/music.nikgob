package dev.nikgob.music

import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.util.Log

/**
 * Explicit manifest-registered receiver for media notification buttons.
 * Unlike a dynamically registered RECEIVER_NOT_EXPORTED receiver, this always
 * delivers SystemUI PendingIntents across Android 13-16 and HyperOS even after
 * the service detaches on pause.
 */
class MediaActionReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context?, intent: Intent?) {
        val code = intent?.getIntExtra(MediaPlaybackService.EXTRA_ACTION, 0) ?: 0
        if (code != 0) {
            Log.i("nikgob", "media-receiver: action=$code")
            NativeBridge.onMediaAction(code)
        }
    }
}
