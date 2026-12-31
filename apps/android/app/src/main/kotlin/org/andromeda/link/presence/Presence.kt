package org.andromeda.link.presence

import android.Manifest
import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.net.ConnectivityManager
import android.net.Network
import android.os.Build
import android.os.PowerManager
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.lifecycle.DefaultLifecycleObserver
import androidx.lifecycle.LifecycleOwner
import androidx.lifecycle.ProcessLifecycleOwner
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.launch
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.devices.CAN_CONTROL

/**
 * Decides when the phone is present: while any of its screens is in the foreground, and while "Stay connected" is on,
 * which also keeps [PresenceService] running so Android lets the connection live in the background. "Stay connected"
 * turns on with the first pairing, and the service comes back after a reboot ([BootReceiver]).
 */
class Presence(
    private val application: Application,
    private val repository: LinkRepository,
    private val scope: CoroutineScope,
) {
    private val prefs = application.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val _stayConnected = MutableStateFlow(isStayConnected(application))
    private val policy = PresencePolicy(_stayConnected.value)
    private var network: Network? = null

    val stayConnected: StateFlow<Boolean> = _stayConnected.asStateFlow()

    private val _maySound = MutableStateFlow(Build.VERSION.SDK_INT < Build.VERSION_CODES.CINNAMON_BUN)

    /**
     * Whether media Link plays is heard. From Android 17 it is silent, without an error, while the service that keeps
     * Link running was started in the background, as after a reboot; starting it again from a screen ends that.
     */
    val maySound: StateFlow<Boolean> = _maySound.asStateFlow()

    fun start() {
        ProcessLifecycleOwner.get().lifecycle.addObserver(
            object : DefaultLifecycleObserver {
                override fun onStart(owner: LifecycleOwner) {
                    policy.setForeground(true)
                    // The service may start only from the foreground, so a process restarted in the background waits here.
                    syncService()
                    _maySound.value = true
                }

                override fun onStop(owner: LifecycleOwner) {
                    policy.setForeground(false)
                }
            },
        )
        watchScreen()
        scope.launch { policy.follow(repository::setPresent) }
        scope.launch {
            combine(repository.desktops, repository.capabilities) { desktops, can ->
                desktops.map { Triple(it.name, it.connected, can[it.id]?.contains(CAN_CONTROL)) }
            }.distinctUntilChanged().collect {
                DesktopTileService.refresh(application)
                val allowed =
                    Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU ||
                        ContextCompat.checkSelfPermission(application, Manifest.permission.POST_NOTIFICATIONS) ==
                        PackageManager.PERMISSION_GRANTED
                if (!_stayConnected.value || !allowed) return@collect
                val notification = PresenceService.notification(application, repository)
                runCatching { NotificationManagerCompat.from(application).notify(PresenceService.NOTIFICATION_ID, notification) }
            }
        }
        // A session on the old network looks alive until it times out; going absent and back redials at once.
        application.getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(
            object : ConnectivityManager.NetworkCallback() {
                override fun onAvailable(available: Network) {
                    val changed = network != null && network != available
                    network = available
                    if (changed) policy.networkChanged()
                }
            },
        )
    }

    private fun watchScreen() {
        val screenOn = MutableStateFlow(application.getSystemService(PowerManager::class.java).isInteractive)
        val filter = IntentFilter(Intent.ACTION_SCREEN_ON).apply { addAction(Intent.ACTION_SCREEN_OFF) }
        // Protected system broadcasts: only Android sends them, so the receiver needs no export flag.
        application.registerReceiver(
            object : BroadcastReceiver() {
                override fun onReceive(
                    context: Context,
                    intent: Intent,
                ) {
                    screenOn.value = intent.action == Intent.ACTION_SCREEN_ON
                }
            },
            filter,
        )
        scope.launch { screenOn.collect { repository.setScreenOn(it) } }
    }

    /** Called after a pairing: the first one turns "Stay connected" on unless the user already chose. */
    fun paired() {
        if (!prefs.contains(KEY_STAY_CONNECTED)) setStayConnected(true)
    }

    fun setStayConnected(stay: Boolean) {
        prefs.edit { putBoolean(KEY_STAY_CONNECTED, stay) }
        _stayConnected.value = stay
        policy.setStayConnected(stay)
        syncService()
    }

    /** A service notification posted before the grant stays hidden; starting the service again posts it. */
    fun notificationsAllowed() = syncService()

    /** Dials again at once: what kept the desktops out of reach is gone. */
    fun redial() = policy.networkChanged()

    private fun syncService() {
        val intent = Intent(application, PresenceService::class.java)
        if (_stayConnected.value) ContextCompat.startForegroundService(application, intent) else application.stopService(intent)
    }

    companion object {
        private const val PREFS = "presence"
        private const val KEY_STAY_CONNECTED = "stay_connected"

        fun isStayConnected(context: Context): Boolean =
            context.getSharedPreferences(PREFS, Context.MODE_PRIVATE).getBoolean(KEY_STAY_CONNECTED, false)
    }
}
