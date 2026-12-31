package org.andromeda.link.control

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.util.Log
import androidx.core.app.NotificationCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.coroutineScope
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import org.andromeda.link.MainActivity
import org.andromeda.link.R
import org.andromeda.link.capture.desktopName
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.domain.RemoteUnit
import org.andromeda.link.core.domain.SpeakerStream
import org.andromeda.link.notifications.Channels
import org.andromeda.link.notifications.NotificationId

/** Plays desktops' sound on this phone's speaker, once [maySound]; a desktop's new stream replaces its last. */
class PhoneSpeaker(
    private val context: Context,
    private val repository: LinkRepository,
    private val maySound: StateFlow<Boolean>,
    private val scope: CoroutineScope,
) {
    /** Touched only by the collector, one stream at a time. */
    private val playing = mutableMapOf<String, Job>()

    fun start() {
        scope.launch { repository.speaker.collect(::play) }
    }

    private fun play(stream: SpeakerStream) {
        playing.remove(stream.desktopId)?.cancel()
        playing[stream.desktopId] =
            scope.launch(Dispatchers.IO) {
                Log.i(TAG, "${stream.desktopId} plays its sound here")
                // A full queue drops the oldest packets, so the sound never falls further behind than QUEUE.
                val packets = Channel<RemoteUnit>(QUEUE, BufferOverflow.DROP_OLDEST)
                try {
                    coroutineScope {
                        launch {
                            if (!maySound.value) waitForSound(stream.desktopId)
                            playSound(packets)
                        }
                        while (true) {
                            val unit = stream.sound.next() ?: break
                            if (unit.audio) packets.trySend(unit)
                        }
                        packets.close()
                    }
                } finally {
                    withContext(NonCancellable) { stream.sound.stop() }
                    Log.i(TAG, "${stream.desktopId}'s sound ended")
                }
            }
    }

    /** Asks the user to open Link, until they do or the stream ends. */
    private suspend fun waitForSound(desktopId: String) {
        val open = PendingIntent.getActivity(context, 0, Intent(context, MainActivity::class.java), PendingIntent.FLAG_IMMUTABLE)
        val notification =
            NotificationCompat
                .Builder(context, Channels.SETUP)
                .setSmallIcon(R.drawable.ic_stat_link)
                .setContentTitle(context.getString(R.string.speaker_waits_title, desktopName(repository, desktopId)))
                .setContentText(context.getString(R.string.speaker_waits_text))
                .setContentIntent(open)
                .build()
        val notifications = context.getSystemService(NotificationManager::class.java)
        notifications.notify(desktopId, NOTIFICATION_ID, notification)
        try {
            maySound.first { it }
        } finally {
            notifications.cancel(desktopId, NOTIFICATION_ID)
        }
    }

    private companion object {
        val NOTIFICATION_ID = NotificationId.Speaker.id
    }
}

private const val TAG = "PhoneSpeaker"

/** 10 ms packets: 60 ms of sound at most waits for the decoder. */
private const val QUEUE = 6
