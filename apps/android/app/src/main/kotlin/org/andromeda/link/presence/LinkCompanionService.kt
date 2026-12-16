package org.andromeda.link.presence

import android.companion.AssociationInfo
import android.companion.CompanionDeviceManager
import android.companion.CompanionDeviceService
import android.companion.DevicePresenceEvent
import android.content.Intent
import android.os.Build
import android.util.Log
import androidx.annotation.RequiresApi
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.launch
import org.andromeda.link.LinkApplication

/**
 * Android wakes this when a Bluetooth-paired desktop's LE advertisement appears, even with the phone locked and the app
 * asleep. It starts [PresenceService] where "Stay connected" is on and tells the session to redial that desktop now.
 */
@RequiresApi(Build.VERSION_CODES.S)
class LinkCompanionService : CompanionDeviceService() {
    @RequiresApi(Build.VERSION_CODES.BAKLAVA)
    override fun onDevicePresenceEvent(event: DevicePresenceEvent) {
        if (event.event != DevicePresenceEvent.EVENT_BLE_APPEARED && event.event != DevicePresenceEvent.EVENT_BT_CONNECTED) return
        val address =
            getSystemService(CompanionDeviceManager::class.java)
                .myAssociations
                .firstOrNull { it.id == event.associationId }
                ?.deviceMacAddress
                ?.toString()
        if (address == null) {
            Log.i(TAG, "presence event ${event.event} for unknown association ${event.associationId}")
            return
        }
        appeared(address)
    }

    @RequiresApi(Build.VERSION_CODES.TIRAMISU)
    @Suppress("OVERRIDE_DEPRECATION", "DEPRECATION")
    override fun onDeviceAppeared(associationInfo: AssociationInfo) {
        val address = associationInfo.deviceMacAddress?.toString()
        if (address == null) {
            Log.i(TAG, "desktop appeared without an address for association ${associationInfo.id}")
            return
        }
        appeared(address)
    }

    @Suppress("OVERRIDE_DEPRECATION", "DEPRECATION")
    override fun onDeviceAppeared(address: String) = appeared(address)

    private fun appeared(address: String) {
        Log.i(TAG, "desktop appeared: $address")
        if (Presence.isStayConnected(this)) {
            try {
                ContextCompat.startForegroundService(this, Intent(this, PresenceService::class.java))
            } catch (error: IllegalStateException) {
                Log.i(TAG, "could not start the presence service: $error")
            }
        }
        val repository = (application as LinkApplication).container.repository
        CoroutineScope(SupervisorJob() + Dispatchers.Default).launch {
            repository.desktopAppeared(address.uppercase()).onFailure { Log.i(TAG, "desktop $address: $it") }
        }
    }

    private companion object {
        const val TAG = "LinkCompanionService"
    }
}
