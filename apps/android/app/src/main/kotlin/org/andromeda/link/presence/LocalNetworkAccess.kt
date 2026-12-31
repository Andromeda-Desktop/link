package org.andromeda.link.presence

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import org.andromeda.link.MainActivity
import org.andromeda.link.R
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.data.LocalNetwork
import org.andromeda.link.notifications.Channels
import org.andromeda.link.notifications.NotificationId

/**
 * Whether Android lets Link use the network the phone is on. An update to a Link made for Android 17 takes that away
 * without a word, often while Link runs in the background, so a notification says it; Home then asks Android.
 */
class LocalNetworkAccess(
    private val context: Context,
    private val repository: LinkRepository,
    private val scope: CoroutineScope,
    private val onAllowed: () -> Unit,
) {
    private val allowed = MutableStateFlow(LocalNetwork.allowed(context))
    private val notifications = context.getSystemService(NotificationManager::class.java)

    fun start() {
        scope.launch {
            repository.desktopsLoaded.filter { it }.first()
            combine(repository.desktops, allowed) { desktops, allowed -> desktops.isNotEmpty() && !allowed }
                .distinctUntilChanged()
                .collect { blocked -> if (blocked) notifyBlocked() else notifications.cancel(NOTIFICATION_ID) }
        }
    }

    /** Called when the user may have answered. Android ends the process when it takes the permission back. */
    fun refresh() {
        val now = LocalNetwork.allowed(context)
        val given = now && !allowed.value
        allowed.value = now
        if (given) onAllowed()
    }

    private fun notifyBlocked() {
        val open = PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val notification =
            NotificationCompat
                .Builder(context, Channels.SETUP)
                .setSmallIcon(R.drawable.ic_stat_link)
                .setContentTitle(context.getString(R.string.local_network_blocked_title))
                .setContentText(context.getString(R.string.local_network_blocked_text))
                .setStyle(NotificationCompat.BigTextStyle())
                .setContentIntent(open)
                .build()
        notifications.notify(NOTIFICATION_ID, notification)
    }

    private companion object {
        val NOTIFICATION_ID = NotificationId.LocalNetwork.id
    }
}
