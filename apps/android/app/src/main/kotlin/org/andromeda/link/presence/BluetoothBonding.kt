package org.andromeda.link.presence

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothAdapter
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.os.Build
import android.util.Log
import androidx.core.content.ContextCompat
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.domain.Desktop

enum class BondState { NONE, BONDING, BONDED, OFF }

/**
 * Pairs Bluetooth with a desktop on demand so Bluetooth can carry a session later: the desktop accepts connections
 * only from devices it is paired with. Android asks the user once ("Pair with Arch?"); the code it shows goes to the
 * desktop over the Link session, which confirms it there without asking.
 */
class BluetoothBonding(
    private val context: Context,
    private val repository: LinkRepository,
    private val scope: CoroutineScope,
) {
    private val adapter = context.getSystemService(BluetoothManager::class.java)?.adapter
    private val _states = MutableStateFlow<Map<String, BondState>>(emptyMap())
    private val inFlight = mutableSetOf<String>()

    val states: StateFlow<Map<String, BondState>> = _states.asStateFlow()

    fun start() {
        registerBondWatcher()
        scope.launch {
            repository.desktops.collect { desktops -> refresh(desktops) }
        }
    }

    /** Re-reads bond state for every desktop that offers Bluetooth pairing, e.g. after permission is granted. */
    fun refresh(desktops: List<Desktop> = repository.desktops.value) {
        _states.value =
            buildMap {
                for (desktop in desktops) {
                    val address = desktop.bluetoothAddress ?: continue
                    if (!desktop.btPairing) continue
                    put(desktop.id, bondStateOf(address))
                }
            }
    }

    @SuppressLint("MissingPermission")
    suspend fun pair(desktopId: String): Result<Unit> {
        val desktop =
            repository.desktops.value.firstOrNull { it.id == desktopId }
                ?: return Result.failure(IllegalStateException("Unknown desktop"))
        val address = desktop.bluetoothAddress
        val adapter = adapter
        val error =
            when {
                !desktop.connected -> "Desktop is not connected"
                address == null || !desktop.btPairing -> "${desktop.id} offers no Bluetooth pairing"
                adapter == null -> "Bluetooth is unavailable"
                !allowed() -> "Nearby devices permission is off"
                !adapter.isEnabled -> "Bluetooth is off"
                else -> null
            }
        if (error != null) {
            Log.i(TAG, "not pairing Bluetooth with ${desktop.id}: $error")
            return Result.failure(IllegalStateException(error))
        }
        val device = adapter!!.getRemoteDevice(address!!)
        when (device.bondState) {
            BluetoothDevice.BOND_BONDED, BluetoothDevice.BOND_BONDING -> {
                refresh()
                return Result.success(Unit)
            }
        }
        synchronized(inFlight) {
            if (!inFlight.add(desktopId)) return Result.success(Unit)
        }
        try {
            // The desktop refuses unpaired devices until told; the pairing would fail before Android asks the user.
            repository.reportBtPairing(desktop.id, null).onFailure { return Result.failure(it) }
            delay(OPEN_MS)
            val receiver = listen(desktop.id, address)
            if (!device.createBond()) {
                Log.i(TAG, "Android did not start pairing with $address")
                runCatching { context.unregisterReceiver(receiver) }
                refresh()
                return Result.failure(IllegalStateException("Could not start Bluetooth pairing"))
            }
            _states.update { it + (desktop.id to BondState.BONDING) }
            return Result.success(Unit)
        } finally {
            synchronized(inFlight) { inFlight -= desktopId }
        }
    }

    private fun registerBondWatcher() {
        val receiver =
            object : BroadcastReceiver() {
                override fun onReceive(
                    context: Context,
                    intent: Intent,
                ) {
                    if (intent.action == BluetoothAdapter.ACTION_STATE_CHANGED) {
                        refresh()
                        return
                    }
                    val device = intent.device() ?: return
                    val state =
                        if (adapter?.isEnabled == true) {
                            intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.BOND_NONE).toBondState()
                        } else {
                            BondState.OFF
                        }
                    val matching =
                        repository.desktops.value
                            .filter { it.btPairing && it.bluetoothAddress.equals(device.address, ignoreCase = true) }
                            .map { it.id }
                    if (matching.isEmpty()) return
                    _states.update { current ->
                        current + matching.associateWith { state }
                    }
                }
            }
        val filter =
            IntentFilter(BluetoothDevice.ACTION_BOND_STATE_CHANGED).apply {
                addAction(BluetoothAdapter.ACTION_STATE_CHANGED)
            }
        ContextCompat.registerReceiver(context, receiver, filter, ContextCompat.RECEIVER_EXPORTED)
    }

    @SuppressLint("MissingPermission")
    private fun bondStateOf(address: String): BondState {
        val adapter = adapter ?: return BondState.OFF
        if (!adapter.isEnabled) return BondState.OFF
        if (!allowed()) return BondState.NONE
        return try {
            adapter.getRemoteDevice(address).bondState.toBondState()
        } catch (_: SecurityException) {
            BondState.NONE
        } catch (_: IllegalArgumentException) {
            BondState.NONE
        }
    }

    /** Reports the code of the pairing request for [address], then stops listening once the pairing settles. */
    private fun listen(
        desktopId: String,
        address: String,
    ): BroadcastReceiver {
        val receiver =
            object : BroadcastReceiver() {
                override fun onReceive(
                    context: Context,
                    intent: Intent,
                ) {
                    val device = intent.device() ?: return
                    if (!device.address.equals(address, ignoreCase = true)) return
                    when (intent.action) {
                        BluetoothDevice.ACTION_PAIRING_REQUEST -> {
                            val passkey = intent.getIntExtra(BluetoothDevice.EXTRA_PAIRING_KEY, -1)
                            if (passkey >= 0) scope.launch { repository.reportBtPairing(desktopId, passkey) }
                        }
                        BluetoothDevice.ACTION_BOND_STATE_CHANGED -> {
                            val state = intent.getIntExtra(BluetoothDevice.EXTRA_BOND_STATE, BluetoothDevice.BOND_NONE)
                            if (state != BluetoothDevice.BOND_BONDING) {
                                val result = if (state == BluetoothDevice.BOND_BONDED) "paired" else "not paired"
                                Log.i(TAG, "pairing with $address: $result")
                                context.unregisterReceiver(this)
                            }
                        }
                    }
                }
            }
        val filter =
            IntentFilter(BluetoothDevice.ACTION_PAIRING_REQUEST).apply {
                addAction(BluetoothDevice.ACTION_BOND_STATE_CHANGED)
                // Ahead of Settings, which shows the dialog: this receiver only reads the code and lets it through.
                priority = IntentFilter.SYSTEM_HIGH_PRIORITY - 1
            }
        ContextCompat.registerReceiver(context, receiver, filter, ContextCompat.RECEIVER_EXPORTED)
        return receiver
    }

    private fun Int.toBondState(): BondState =
        when (this) {
            BluetoothDevice.BOND_BONDED -> BondState.BONDED
            BluetoothDevice.BOND_BONDING -> BondState.BONDING
            else -> BondState.NONE
        }

    private fun allowed(): Boolean =
        Build.VERSION.SDK_INT < Build.VERSION_CODES.S ||
            context.checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED

    private fun Intent.device(): BluetoothDevice? =
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            getParcelableExtra(BluetoothDevice.EXTRA_DEVICE, BluetoothDevice::class.java)
        } else {
            @Suppress("DEPRECATION")
            getParcelableExtra(BluetoothDevice.EXTRA_DEVICE)
        }

    private companion object {
        const val TAG = "BluetoothBonding"

        /** Time for the desktop's adapter to start accepting connections. */
        const val OPEN_MS = 1_500L
    }
}
