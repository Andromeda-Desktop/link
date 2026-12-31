package org.andromeda.link.calls

import android.Manifest
import android.annotation.SuppressLint
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.media.AudioManager
import android.net.Uri
import android.provider.ContactsContract
import android.telecom.TelecomManager
import android.telephony.TelephonyManager
import android.util.Log
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.andromeda.link.LinkApplication
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.domain.CallAction
import org.andromeda.link.core.domain.CallLimits
import org.andromeda.link.core.domain.CallState
import org.andromeda.link.core.domain.truncateUtf8
import org.andromeda.link.notifications.AppCall

/**
 * The phone's calls for desktops: each state change from [CallStateReceiver], with the number when Android gives it
 * (`READ_CALL_LOG`) and the contact's name when the app may read contacts. A call without a number (Messenger) takes
 * the caller and app from its call notification. A desktop forgets the call with its session, so the state goes out
 * again on each connect. Desktops mute the ringer or decline.
 */
class Calls(
    private val context: Context,
    private val repository: LinkRepository,
    private val scope: CoroutineScope,
    private val appCall: () -> AppCall?,
) {
    private val audio = context.getSystemService(AudioManager::class.java)
    private var state = CallState.Idle
    private var number: String? = null
    private var muted = false

    /** Reports go out in the order they were made: an old state that arrived last would stay on the desktop. */
    private val reports = Mutex()

    fun start() {
        state = phoneState()
        scope.launch { repository.callActions.collect(::act) }
        // The call may have ended while no session was open. Desktops that know the state already change nothing.
        scope.launch { repository.connections.collect { report() } }
    }

    fun changed(
        next: CallState,
        number: String?,
    ) {
        state = next
        if (next == CallState.Idle && muted) {
            audio.adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_UNMUTE, 0)
            muted = false
        }
        this.number = number?.takeIf { it.isNotBlank() }?.truncateUtf8(CallLimits.NUMBER)
        report()
    }

    /** An app's call notification came up: a call without a number now has its caller and app. */
    fun appCallShown() {
        if (state != CallState.Idle && number == null) report()
    }

    private fun report() {
        val shownNumber = number
        val app = if (shownNumber == null && state != CallState.Idle) appCall() else null
        val name = (shownNumber?.let(::contactName) ?: app?.caller)?.truncateUtf8(CallLimits.NAME)
        val appName = app?.app?.truncateUtf8(CallLimits.NAME)
        val next = state
        scope.launch {
            reports.withLock {
                repository.reportCall(next, shownNumber, name, appName).onFailure { Log.w(TAG, "reporting a call: ${it.message}") }
            }
        }
    }

    /** The state as the app starts, which may be during a call; [CallStateReceiver] brings only changes. */
    @SuppressLint("MissingPermission") // granted() checks it; lint knows only checkSelfPermission itself
    @Suppress("DEPRECATION")
    private fun phoneState(): CallState {
        if (!granted(Manifest.permission.READ_PHONE_STATE)) return CallState.Idle
        return runCatching { callState(context.getSystemService(TelephonyManager::class.java).callState) }
            .getOrDefault(CallState.Idle)
    }

    private fun act(action: CallAction) {
        if (state == CallState.Idle) return
        when (action) {
            CallAction.Mute -> {
                if (state != CallState.Ringing) return
                audio.adjustStreamVolume(AudioManager.STREAM_RING, AudioManager.ADJUST_MUTE, 0)
                muted = true
            }
            CallAction.Decline -> decline()
        }
    }

    @Suppress("DEPRECATION")
    private fun decline() {
        if (!granted(Manifest.permission.ANSWER_PHONE_CALLS)) {
            Log.i(TAG, "declining needs ANSWER_PHONE_CALLS")
            return
        }
        runCatching { context.getSystemService(TelecomManager::class.java).endCall() }
            .onFailure { Log.w(TAG, "declining: ${it.message}") }
    }

    private fun contactName(number: String): String? {
        if (!granted(Manifest.permission.READ_CONTACTS)) return null
        val uri = Uri.withAppendedPath(ContactsContract.PhoneLookup.CONTENT_FILTER_URI, Uri.encode(number))
        return runCatching {
            context.contentResolver
                .query(uri, arrayOf(ContactsContract.PhoneLookup.DISPLAY_NAME), null, null, null)
                ?.use { cursor -> if (cursor.moveToFirst()) cursor.getString(0) else null }
        }.getOrNull()?.takeIf { it.isNotBlank() }
    }

    private fun granted(permission: String) = ContextCompat.checkSelfPermission(context, permission) == PackageManager.PERMISSION_GRANTED

    private companion object {
        const val TAG = "Calls"
    }
}

/** [state] is one of [TelephonyManager]'s `CALL_STATE_` values. */
internal fun callState(state: Int): CallState =
    when (state) {
        TelephonyManager.CALL_STATE_RINGING -> CallState.Ringing
        TelephonyManager.CALL_STATE_OFFHOOK -> CallState.Active
        else -> CallState.Idle
    }

/**
 * Android's call-state broadcast, which reaches a manifest receiver of an app holding `READ_PHONE_STATE`; it carries
 * the number only with `READ_CALL_LOG`, and then arrives a second time with it.
 */
class CallStateReceiver : BroadcastReceiver() {
    @Suppress("DEPRECATION")
    override fun onReceive(
        context: Context,
        intent: Intent,
    ) {
        if (intent.action != TelephonyManager.ACTION_PHONE_STATE_CHANGED) return
        val state =
            when (intent.getStringExtra(TelephonyManager.EXTRA_STATE)) {
                TelephonyManager.EXTRA_STATE_RINGING -> CallState.Ringing
                TelephonyManager.EXTRA_STATE_OFFHOOK -> CallState.Active
                else -> CallState.Idle
            }
        val number = intent.getStringExtra(TelephonyManager.EXTRA_INCOMING_NUMBER)
        (context.applicationContext as LinkApplication).container.calls.changed(state, number)
    }
}
