package org.andromeda.link.presence

import android.app.NotificationManager
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import androidx.core.app.NotificationCompat
import androidx.core.content.edit
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.launch
import org.andromeda.link.MainActivity
import org.andromeda.link.R
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.domain.Desktop
import org.andromeda.link.notifications.Channels
import org.andromeda.link.notifications.NotificationId

/**
 * Whether each desktop reaches this phone while it is locked: paired over Bluetooth, and, where Android has them, a
 * companion association that wakes Link. While a connected desktop lacks either and the user has not chosen Wi-Fi only
 * for it, a notification offers the setup, at most once per [REMIND_MS].
 */
class StayConnected(
    private val context: Context,
    private val repository: LinkRepository,
    private val bonding: BluetoothBonding,
    private val companion: CompanionLink,
    private val scope: CoroutineScope,
) {
    private val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val _wifiOnly = MutableStateFlow(prefs.getStringSet(KEY_WIFI_ONLY, null).orEmpty().toSet())

    /** The desktops the user chose to reach over Wi-Fi only; they are not reminded. */
    val wifiOnly: StateFlow<Set<String>> = _wifiOnly.asStateFlow()

    /** The desktop whose setup page is on screen; it needs no reminder. */
    private val showing = MutableStateFlow<String?>(null)

    fun start() {
        scope.launch {
            repository.desktopsLoaded.collectLatest { loaded ->
                if (!loaded) return@collectLatest
                combine(repository.desktops, bonding.states, companion.associated, wifiOnly, showing) {
                    desktops,
                    bonds,
                    associated,
                    wifiOnly,
                    showing,
                    ->
                    desktops.map { it to (missing(it, bonds, associated) && it.id !in wifiOnly && it.id != showing) }
                }.collect { desktops ->
                    forgetRemoved(desktops.map { it.first.id }.toSet())
                    for ((desktop, missing) in desktops) {
                        if (!missing) {
                            cancel(desktop.id)
                        } else if (desktop.connected) {
                            remind(desktop)
                        }
                    }
                }
            }
        }
    }

    /** The setup page for [desktopId] opened, or closed when null. */
    fun shown(desktopId: String?) {
        showing.value = desktopId
    }

    /** True when [desktop] offers Bluetooth but this phone is not yet set up to stay on it while locked. */
    fun missing(
        desktop: Desktop,
        bonds: Map<String, BondState>,
        associated: Set<String>,
    ): Boolean {
        val address = desktop.bluetoothAddress?.uppercase() ?: return false
        if (!desktop.btPairing) return false
        // No bond state yet, or Bluetooth off, hides whether this phone is bonded; it is not known to be missing.
        val bond = bonds[desktop.id] ?: return false
        if (bond == BondState.OFF) return false
        return bond != BondState.BONDED || (companion.supported && address !in associated)
    }

    /** Drops the reminder and the choices of desktops that are no longer paired. */
    private fun forgetRemoved(desktops: Set<String>) {
        for (posted in manager().activeNotifications) {
            val tag = posted.tag ?: continue
            if (posted.id == NOTIFICATION && tag !in desktops) cancel(tag)
        }
        val stale = prefs.all.keys.filter { it.startsWith(KEY_REMINDED) && it.removePrefix(KEY_REMINDED) !in desktops }
        val kept = _wifiOnly.value.filterTo(mutableSetOf()) { it in desktops }
        if (stale.isEmpty() && kept.size == _wifiOnly.value.size) return
        _wifiOnly.value = kept
        prefs.edit {
            stale.forEach(::remove)
            putStringSet(KEY_WIFI_ONLY, kept)
        }
    }

    fun chooseWifiOnly(desktopId: String) = setWifiOnly(desktopId, true)

    fun chooseBluetooth(desktopId: String) = setWifiOnly(desktopId, false)

    private fun setWifiOnly(
        desktopId: String,
        on: Boolean,
    ) {
        val next = if (on) _wifiOnly.value + desktopId else _wifiOnly.value - desktopId
        if (next == _wifiOnly.value) return
        _wifiOnly.value = next
        prefs.edit { putStringSet(KEY_WIFI_ONLY, next) }
    }

    private fun remind(desktop: Desktop) {
        val key = KEY_REMINDED + desktop.id
        val now = System.currentTimeMillis()
        if (now - prefs.getLong(key, 0) < REMIND_MS) return
        prefs.edit { putLong(key, now) }
        val open =
            PendingIntent.getActivity(
                context,
                desktop.id.hashCode(),
                Intent(context, MainActivity::class.java)
                    .setAction(ACTION)
                    .putExtra(EXTRA_DESKTOP, desktop.id)
                    // Without CLEAR_TOP, a task Android kept after Link's process died comes to the front without this intent.
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK or Intent.FLAG_ACTIVITY_CLEAR_TOP or Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_UPDATE_CURRENT or PendingIntent.FLAG_IMMUTABLE,
            )
        val notification =
            NotificationCompat
                .Builder(context, Channels.SETUP)
                .setSmallIcon(R.drawable.ic_stat_link)
                .setContentTitle(context.getString(R.string.stay_connected_remind_title, desktop.name))
                .setContentText(context.getString(R.string.stay_connected_remind_text))
                .setContentIntent(open)
                .setAutoCancel(true)
                .build()
        manager().notify(desktop.id, NOTIFICATION, notification)
    }

    private fun cancel(desktopId: String) = manager().cancel(desktopId, NOTIFICATION)

    private fun manager() = context.getSystemService(NotificationManager::class.java)

    companion object {
        /** Opens the Stay connected page for [EXTRA_DESKTOP]. */
        const val ACTION = "org.andromeda.link.STAY_CONNECTED"
        const val EXTRA_DESKTOP = "desktop"
        private const val PREFS = "stay-connected"
        private const val KEY_WIFI_ONLY = "wifi-only"
        private const val KEY_REMINDED = "reminded-"
        private val NOTIFICATION = NotificationId.StayConnected.id
        private const val REMIND_MS = 3 * 24 * 60 * 60 * 1000L
    }
}
