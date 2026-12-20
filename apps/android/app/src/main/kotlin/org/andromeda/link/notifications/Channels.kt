package org.andromeda.link.notifications

import android.app.NotificationChannel
import android.app.NotificationManager
import android.content.Context
import org.andromeda.link.R

object Channels {
    /** A new id: Android keeps the importance of a channel it already made. */
    const val PRESENCE = "presence-min"
    private const val OLD_PRESENCE = "presence"
    const val SHARES = "shares"
    const val TRANSFERS = "transfers"
    const val RING = "ring"
    const val SCREEN = "screen"
    const val MIC = "mic"
    const val WEBCAM = "webcam"
    const val DESKTOP_MEDIA = "desktop-media"
    const val UPDATES = "updates"
    const val SETUP = "setup"

    fun create(context: Context) {
        val manager = context.getSystemService(NotificationManager::class.java)
        manager.deleteNotificationChannel(OLD_PRESENCE)
        manager.createNotificationChannel(
            NotificationChannel(PRESENCE, context.getString(R.string.channel_presence), NotificationManager.IMPORTANCE_MIN),
        )
        manager.createNotificationChannel(
            NotificationChannel(SHARES, context.getString(R.string.channel_shares), NotificationManager.IMPORTANCE_HIGH),
        )
        manager.createNotificationChannel(
            NotificationChannel(TRANSFERS, context.getString(R.string.channel_transfers), NotificationManager.IMPORTANCE_HIGH),
        )
        manager.createNotificationChannel(
            NotificationChannel(SCREEN, context.getString(R.string.channel_screen), NotificationManager.IMPORTANCE_HIGH),
        )
        manager.createNotificationChannel(
            NotificationChannel(MIC, context.getString(R.string.channel_mic), NotificationManager.IMPORTANCE_HIGH),
        )
        manager.createNotificationChannel(
            NotificationChannel(WEBCAM, context.getString(R.string.channel_webcam), NotificationManager.IMPORTANCE_HIGH),
        )
        manager.createNotificationChannel(
            NotificationChannel(DESKTOP_MEDIA, context.getString(R.string.channel_desktop_media), NotificationManager.IMPORTANCE_LOW),
        )
        manager.createNotificationChannel(
            NotificationChannel(UPDATES, context.getString(R.string.channel_updates), NotificationManager.IMPORTANCE_DEFAULT),
        )
        manager.createNotificationChannel(
            NotificationChannel(SETUP, context.getString(R.string.channel_setup), NotificationManager.IMPORTANCE_DEFAULT),
        )
        // Silent itself: the ring plays on the alarm stream, and the channel only carries Stop.
        manager.createNotificationChannel(
            NotificationChannel(RING, context.getString(R.string.channel_ring), NotificationManager.IMPORTANCE_HIGH)
                .apply { setSound(null, null) },
        )
    }
}
