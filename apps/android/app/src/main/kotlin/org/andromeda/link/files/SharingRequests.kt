package org.andromeda.link.files

import android.app.ActivityManager
import android.app.NotificationManager
import android.app.PendingIntent
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import org.andromeda.link.R
import org.andromeda.link.capture.desktopName
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.domain.SharingAsk
import org.andromeda.link.notifications.Channels
import org.andromeda.link.notifications.NotificationId

/**
 * Desktops' requests to turn on Files (`browse`) on this phone. Always posts/refreshes a notification (until answered)
 * and opens [SharingAskActivity] directly when Link is in the foreground.
 */
class SharingRequests(
    private val context: Context,
    private val repository: LinkRepository,
    private val updateBrowseRoots: suspend () -> Unit,
    private val scope: CoroutineScope,
) {
    private val notifications = context.getSystemService(NotificationManager::class.java)

    fun start() {
        val receiver =
            object : BroadcastReceiver() {
                override fun onReceive(
                    context: Context,
                    intent: Intent,
                ) {
                    val desktopId = intent.getStringExtra(EXTRA_DESKTOP) ?: return
                    answer(desktopId, allowed = false)
                }
            }
        ContextCompat.registerReceiver(context, receiver, IntentFilter(ACTION_DENY), ContextCompat.RECEIVER_NOT_EXPORTED)
        scope.launch { repository.sharingAsks.collect(::onAsk) }
    }

    fun answer(
        desktopId: String,
        allowed: Boolean,
    ) {
        notifications.cancel(desktopId, NOTIFICATION_ID)
        scope.launch {
            if (allowed) updateBrowseRoots()
            repository
                .answerSharing(desktopId, FEATURE_BROWSE, allowed)
                .onFailure { Log.i(TAG, "answering sharing for $desktopId: ${it.message}") }
        }
    }

    private fun onAsk(ask: SharingAsk) {
        if (ask.feature != FEATURE_BROWSE) {
            scope.launch {
                repository
                    .answerSharing(ask.desktopId, ask.feature, false)
                    .onFailure { Log.i(TAG, "refusing ${ask.feature} for ${ask.desktopId}: ${it.message}") }
            }
            return
        }
        val foreground = visible()
        val posted = notify(ask.desktopId, refuseIfOff = !foreground)
        if (foreground) {
            val started =
                runCatching {
                    context.startActivity(SharingAskActivity.intent(context, ask.desktopId, asked = false))
                }.isSuccess
            if (!started && !posted) answer(ask.desktopId, allowed = false)
        }
    }

    private fun notify(
        desktopId: String,
        refuseIfOff: Boolean,
    ): Boolean {
        val channel = notifications.getNotificationChannel(Channels.TRANSFERS)
        if (!notifications.areNotificationsEnabled() || channel?.importance == NotificationManager.IMPORTANCE_NONE) {
            if (refuseIfOff) answer(desktopId, allowed = false)
            return false
        }
        val name = desktopName(repository, desktopId)
        val open = activityIntent(desktopId, asked = false, code = 0)
        val allow = activityIntent(desktopId, asked = true, code = 1)
        val deny =
            PendingIntent.getBroadcast(
                context,
                requestCode(desktopId, 2),
                Intent(ACTION_DENY).setPackage(context.packageName).putExtra(EXTRA_DESKTOP, desktopId),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        val notification =
            NotificationCompat
                .Builder(context, Channels.TRANSFERS)
                .setSmallIcon(R.drawable.ic_stat_link)
                .setContentTitle(context.getString(R.string.sharing_ask_photos_title, name))
                .setContentText(context.getString(R.string.sharing_ask_photos_body, name))
                .setPriority(NotificationCompat.PRIORITY_HIGH)
                .setCategory(NotificationCompat.CATEGORY_CALL)
                .setContentIntent(open)
                .setDeleteIntent(deny)
                .addAction(0, context.getString(R.string.sharing_ask_allow), allow)
                .addAction(0, context.getString(R.string.sharing_ask_deny), deny)
                .build()
        notifications.notify(desktopId, NOTIFICATION_ID, notification)
        return true
    }

    private fun activityIntent(
        desktopId: String,
        asked: Boolean,
        code: Int,
    ): PendingIntent =
        PendingIntent.getActivity(
            context,
            requestCode(desktopId, code),
            SharingAskActivity.intent(context, desktopId, asked),
            PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
        )

    private fun requestCode(
        desktopId: String,
        slot: Int,
    ): Int = desktopId.hashCode() * 31 + slot

    private fun visible() =
        ActivityManager.RunningAppProcessInfo().let {
            ActivityManager.getMyMemoryState(it)
            it.importance <= ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
        }

    companion object {
        const val EXTRA_DESKTOP = "desktop"
        private const val TAG = "SharingRequests"
        private const val FEATURE_BROWSE = "browse"
        private const val ACTION_DENY = "org.andromeda.link.SHARING_DENY"
        private val NOTIFICATION_ID = NotificationId.SharingAsk.id
    }
}
