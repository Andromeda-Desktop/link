package org.andromeda.link.transfer

import android.app.Service
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.app.ServiceCompat
import org.andromeda.link.R
import org.andromeda.link.notifications.Channels
import org.andromeda.link.notifications.NotificationId

/**
 * Runs while a file transfer is open, since Android freezes a cached process and its sockets with it. It holds no
 * state; the per-transfer notifications carry the progress.
 */
class TransferService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(
        intent: Intent?,
        flags: Int,
        startId: Int,
    ): Int {
        val notification =
            NotificationCompat
                .Builder(this, Channels.TRANSFERS)
                .setSmallIcon(android.R.drawable.stat_sys_upload)
                .setContentTitle(getString(R.string.transfer_progress))
                .setSilent(true)
                .setOngoing(true)
                .build()
        try {
            ServiceCompat.startForeground(this, NOTIFICATION_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } catch (error: IllegalStateException) {
            // The day's time is used up and the app is in the background.
            Log.w("link", "a transfer runs without its service: ${error.message}")
            stopSelf()
        }
        return START_NOT_STICKY
    }

    /**
     * Android 15 and later give data sync services 6 hours a day in the background, and end an app whose service is
     * still there a few seconds after this. The transfer goes on while Android leaves the process running.
     */
    override fun onTimeout(
        startId: Int,
        fgsType: Int,
    ) {
        Log.w("link", "a transfer goes on without its service: the time limit is reached")
        stopSelf()
    }

    private companion object {
        val NOTIFICATION_ID = NotificationId.Transfer.id
    }
}
