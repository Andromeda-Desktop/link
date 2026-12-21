package org.andromeda.link.core.data

import android.Manifest
import android.annotation.SuppressLint
import android.bluetooth.BluetoothDevice
import android.bluetooth.BluetoothGatt
import android.bluetooth.BluetoothGattCallback
import android.bluetooth.BluetoothManager
import android.bluetooth.BluetoothProfile
import android.bluetooth.BluetoothSocket
import android.bluetooth.le.ScanCallback
import android.bluetooth.le.ScanFilter
import android.bluetooth.le.ScanResult
import android.bluetooth.le.ScanSettings
import android.content.Context
import android.content.pm.PackageManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.os.ParcelUuid
import android.os.SystemClock
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.util.Log
import org.andromeda.link.ffi.BluetoothLink
import java.io.Closeable
import java.io.FileDescriptor
import java.io.FileInputStream
import java.io.FileOutputStream
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong
import java.util.concurrent.locks.ReentrantLock
import kotlin.concurrent.thread
import kotlin.concurrent.withLock

/** Coordinates RFCOMM opens per Bluetooth address: waits while connecting, refuses when a link is live. */
class LinkGate {
    private enum class State { CONNECTING, LIVE }

    private val lock = ReentrantLock()
    private val changed = lock.newCondition()
    private val states = HashMap<String, State>()

    /**
     * Waits up to [timeoutNanos] while another open to [address] is connecting, then claims connecting when idle;
     * returns false when a link already runs there or the wait expires.
     */
    fun beginConnect(
        address: String,
        timeoutNanos: Long = CONNECT_WAIT_NANOS,
    ): Boolean =
        lock.withLock {
            var remaining = timeoutNanos
            while (states[address] == State.CONNECTING) {
                if (remaining <= 0L) return false
                remaining =
                    try {
                        changed.awaitNanos(remaining)
                    } catch (_: InterruptedException) {
                        Thread.currentThread().interrupt()
                        return false
                    }
            }
            if (states[address] == State.LIVE) {
                false
            } else {
                states[address] = State.CONNECTING
                true
            }
        }

    fun markLive(address: String) =
        lock.withLock {
            states[address] = State.LIVE
            changed.signalAll()
        }

    fun release(address: String) =
        lock.withLock {
            states.remove(address)
            changed.signalAll()
        }

    private companion object {
        val CONNECT_WAIT_NANOS: Long = TimeUnit.SECONDS.toNanos(15)
    }
}

/**
 * A GATT connection to the desktop for as long as an L2CAP link to it lives. OEM app freezers (ColorOS's Hans) freeze a
 * screen-off app even while its L2CAP socket receives data, but never one with a GATT connection; it reconnects when
 * the GATT link drops while the L2CAP link stays. Both share one LE connection, whose interval it sets: balanced while
 * the link idles, high while data flows. Not low power: Linux refuses intervals over its 50 ms default (0x1E), and the
 * refused link stays at the last high one.
 */
@SuppressLint("MissingPermission")
private class GattHold(
    context: Context,
    device: BluetoothDevice,
) : BluetoothGattCallback() {
    private val closed = AtomicBoolean(false)
    private val busy = AtomicBoolean(false)
    private val lastTraffic = AtomicLong(0)
    private val handler = Handler(Looper.getMainLooper())
    private val settle = Runnable { settle() }
    private val gatt: BluetoothGatt? =
        runCatching { device.connectGatt(context, false, this, BluetoothDevice.TRANSPORT_LE) }
            .onFailure { Log.w(TAG, "GATT hold to ${device.address}: ${it.message}") }
            .getOrNull()

    override fun onConnectionStateChange(
        gatt: BluetoothGatt,
        status: Int,
        newState: Int,
    ) {
        Log.i(TAG, "GATT hold to ${gatt.device.address}: state $newState status $status")
        when {
            newState == BluetoothProfile.STATE_CONNECTED -> prioritize(busy.get())
            newState == BluetoothProfile.STATE_DISCONNECTED && !closed.get() ->
                runCatching { gatt.connect() }.onFailure { Log.w(TAG, "GATT hold reconnect: ${it.message}") }
        }
    }

    /** Called for each packet either way; raises the connection to high priority on the first after an idle spell. */
    fun traffic() {
        lastTraffic.set(SystemClock.elapsedRealtime())
        if (busy.compareAndSet(false, true)) {
            prioritize(true)
            handler.postDelayed(settle, IDLE_MS)
        }
    }

    private fun settle() {
        val idle = SystemClock.elapsedRealtime() - lastTraffic.get()
        if (idle < IDLE_MS) {
            handler.postDelayed(settle, IDLE_MS - idle)
        } else if (busy.compareAndSet(true, false)) {
            prioritize(false)
        }
    }

    private fun prioritize(high: Boolean) {
        if (closed.get()) return
        val priority = if (high) BluetoothGatt.CONNECTION_PRIORITY_HIGH else BluetoothGatt.CONNECTION_PRIORITY_BALANCED
        runCatching { gatt?.requestConnectionPriority(priority) }
            .onFailure { Log.w(TAG, "GATT hold priority: ${it.message}") }
    }

    fun close() {
        if (closed.compareAndSet(false, true)) {
            handler.removeCallbacks(settle)
            runCatching { gatt?.close() }
        }
    }

    private companion object {
        const val TAG = "RfcommLink"
        const val IDLE_MS = 5_000L
    }
}

/**
 * One [GattHold] per desktop, shared by every L2CAP link to it. ColorOS counts the hold per app and address, so closing
 * any one of several GATT clients to a desktop ends the app's hold for all of them.
 */
private class GattHolds {
    private val holds = HashMap<String, Pair<GattHold, Int>>()

    @Synchronized
    fun acquire(
        context: Context,
        device: BluetoothDevice,
    ): GattHold {
        val (hold, count) = holds[device.address] ?: (GattHold(context, device) to 0)
        holds[device.address] = hold to count + 1
        return hold
    }

    @Synchronized
    fun release(address: String) {
        val (hold, count) = holds[address] ?: return
        if (count > 1) {
            holds[address] = hold to count - 1
        } else {
            holds.remove(address)
            hold.close()
        }
    }
}

/**
 * Reaches a desktop's Link service over RFCOMM or an LE L2CAP channel for the core, which needs a descriptor:
 * `BluetoothSocket` exposes only streams, so two threads pump it through a socket pair and the core gets the other end.
 */
class RfcommLink(
    private val context: Context,
) : BluetoothLink {
    private val holds = GattHolds()

    override fun open(
        address: String,
        pair: Boolean,
    ): Int {
        if (!allowed()) return NO_PERMISSION.also { Log.i(TAG, "RFCOMM to $address: no BLUETOOTH_CONNECT permission") }
        val adapter = context.getSystemService(BluetoothManager::class.java)?.adapter
        if (adapter == null || !adapter.isEnabled) return BLUETOOTH_OFF.also { Log.i(TAG, "RFCOMM to $address: Bluetooth is off") }
        val device = adapter.getRemoteDevice(address)
        try {
            if (!pair && device.bondState != BluetoothDevice.BOND_BONDED) {
                Log.i(TAG, "RFCOMM to $address: not paired over Bluetooth")
                return NOT_BONDED
            }
        } catch (error: SecurityException) {
            Log.w(TAG, "RFCOMM to $address: ${error.message}")
            return NOT_CONNECTED
        }
        // Android's RFCOMM connect to a device and channel that already carry a link disconnects that link.
        if (!rfcommGate.beginConnect(address)) {
            return IN_USE.also { Log.i(TAG, "RFCOMM to $address: a link already runs there") }
        }
        var live = false
        try {
            val socket =
                try {
                    if (pair) {
                        if (!bonded(device)) return NOT_BONDED
                    } else if (device.bondState != BluetoothDevice.BOND_BONDED) {
                        Log.i(TAG, "RFCOMM to $address: not paired over Bluetooth")
                        return NOT_BONDED
                    }
                    connect(device) ?: return NOT_CONNECTED
                } catch (error: SecurityException) {
                    Log.w(TAG, "RFCOMM to $address: ${error.message}")
                    return NOT_CONNECTED
                }
            val (ours, theirs) =
                try {
                    ParcelFileDescriptor.createSocketPair()
                } catch (error: IOException) {
                    runCatching { socket.close() }
                    throw error
                }
            val writer = ours.dup()
            val closed = AtomicBoolean(false)
            val closeAll = {
                if (closed.compareAndSet(false, true)) {
                    listOf<Closeable>(socket, ours, writer).forEach { runCatching { it.close() } }
                    rfcommGate.release(address)
                }
            }
            rfcommGate.markLive(address)
            live = true
            try {
                pump("rfcomm-in", socket.inputStream, FileOutputStream(writer.fileDescriptor)) {
                    // The core reads end-of-stream only once no end can write, so shut down ours before closing.
                    runCatching { Os.shutdown(writer.fileDescriptor, OsConstants.SHUT_WR) }
                    closeAll()
                }
                pump("rfcomm-out", FileInputStream(ours.fileDescriptor), socket.outputStream, closeAll)
                return theirs.detachFd()
            } catch (error: Throwable) {
                closeAll()
                runCatching { theirs.close() }
                throw error
            }
        } finally {
            if (!live) rfcommGate.release(address)
        }
    }

    /**
     * An LE L2CAP channel to [psm] at the desktop's public address, pumped through a `SOCK_SEQPACKET` pair so each
     * QUIC packet stays one SDU. Unencrypted: QUIC's TLS authenticates both ends. Needs API 33 for the LE address.
     */
    override fun openL2cap(
        address: String,
        psm: UShort,
    ): Int {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) return NOT_CONNECTED
        if (!allowed()) return NO_PERMISSION
        val adapter = context.getSystemService(BluetoothManager::class.java)?.adapter
        if (adapter == null || !adapter.isEnabled) return BLUETOOTH_OFF
        val socket =
            try {
                adapter.getRemoteLeDevice(address, BluetoothDevice.ADDRESS_TYPE_PUBLIC).createInsecureL2capChannel(psm.toInt())
            } catch (error: SecurityException) {
                Log.w(TAG, "L2CAP to $address: ${error.message}")
                return NOT_CONNECTED
            }
        val connected = AtomicBoolean(false)
        // An LE connect to a desktop that does not listen waits for Android's own 30 s timeout; closing ends it.
        thread(name = "l2cap-connect", isDaemon = true) {
            SystemClock.sleep(L2CAP_CONNECT_MS)
            if (!connected.get()) runCatching { socket.close() }
        }
        try {
            socket.connect()
            connected.set(true)
        } catch (error: IOException) {
            Log.i(TAG, "L2CAP to $address: ${error.message}")
            runCatching { socket.close() }
            return NOT_CONNECTED
        }
        val ours = FileDescriptor()
        val theirs = FileDescriptor()
        try {
            Os.socketpair(OsConstants.AF_UNIX, OsConstants.SOCK_SEQPACKET, 0, ours, theirs)
        } catch (error: ErrnoException) {
            Log.w(TAG, "L2CAP to $address: ${error.message}")
            runCatching { socket.close() }
            return NOT_CONNECTED
        }
        val hold = holds.acquire(context, socket.remoteDevice)
        val released = AtomicBoolean(false)
        val running = AtomicInteger(2)
        // Shuts both ends at once, so the core and the other pump see the end; closes ours after the last pump.
        val ended = {
            if (released.compareAndSet(false, true)) holds.release(socket.remoteDevice.address)
            runCatching { socket.close() }
            runCatching { Os.shutdown(ours, OsConstants.SHUT_RDWR) }
            if (running.decrementAndGet() == 0) runCatching { Os.close(ours) }
        }
        thread(name = "l2cap-in", isDaemon = true) {
            val buffer = ByteArray(maxOf(socket.maxReceivePacketSize, BUFFER))
            try {
                val input = socket.inputStream
                while (true) {
                    val read = input.read(buffer)
                    if (read < 0) break
                    hold.traffic()
                    Os.write(ours, buffer, 0, read)
                }
            } catch (_: Exception) {
                // Either side closing ends the link; the core sees it as the connection lost.
            } finally {
                ended()
            }
        }
        thread(name = "l2cap-out", isDaemon = true) {
            val buffer = ByteArray(maxOf(socket.maxTransmitPacketSize, BUFFER))
            try {
                val output = socket.outputStream
                while (true) {
                    val read = Os.read(ours, buffer, 0, buffer.size)
                    if (read <= 0) break
                    hold.traffic()
                    output.write(buffer, 0, read)
                }
            } catch (_: Exception) {
                // As above.
            } finally {
                ended()
            }
        }
        Log.i(TAG, "L2CAP to $address: up, tx ${socket.maxTransmitPacketSize} rx ${socket.maxReceivePacketSize}")
        val fd = ParcelFileDescriptor.dup(theirs).detachFd()
        Os.close(theirs)
        return fd
    }

    /**
     * The encrypted socket first when the phone and desktop are already paired, since Android may refuse an
     * unencrypted one to a bonded device; else the unencrypted one, which needs no pairing because Link's TLS
     * authenticates both ends. A failure refreshes the desktop's service list, which Android caches from pairing and
     * which predates Link's profile.
     */
    private fun connect(device: BluetoothDevice): BluetoothSocket? {
        val bonded = device.bondState == BluetoothDevice.BOND_BONDED
        val attempts = if (bonded) listOf(true, false) else listOf(false)
        for (secure in attempts) {
            val socket =
                if (secure) {
                    device.createRfcommSocketToServiceRecord(SERVICE)
                } else {
                    device.createInsecureRfcommSocketToServiceRecord(SERVICE)
                }
            try {
                socket.connect()
                return socket
            } catch (error: IOException) {
                Log.i(TAG, "RFCOMM to ${device.address} (${if (secure) "encrypted" else "unencrypted"}): ${error.message}")
                runCatching { socket.close() }
            }
        }
        device.fetchUuidsWithSdp()
        return null
    }

    /**
     * Pairs with [device] unless already paired, and waits for the user to confirm it on both screens: the desktop
     * accepts connections only from devices it is paired with.
     */
    @SuppressLint("MissingPermission")
    private fun bonded(device: BluetoothDevice): Boolean {
        if (device.bondState == BluetoothDevice.BOND_BONDED) return true
        if (device.bondState == BluetoothDevice.BOND_NONE && !device.createBond()) {
            Log.i(TAG, "Android did not start pairing with ${device.address}")
            return false
        }
        val deadline = SystemClock.elapsedRealtime() + BOND_TIMEOUT_MS
        // Android reports BONDING only after createBond returns, and drops to NONE for a moment when the desktop
        // starts pairing too, so only NONE that lasts ends the wait.
        var bonding = SystemClock.elapsedRealtime()
        while (SystemClock.elapsedRealtime() < deadline) {
            val state = device.bondState
            if (state == BluetoothDevice.BOND_BONDED) break
            if (state == BluetoothDevice.BOND_BONDING) {
                bonding = SystemClock.elapsedRealtime()
            } else if (SystemClock.elapsedRealtime() - bonding > BOND_NONE_GRACE_MS) {
                break
            }
            SystemClock.sleep(POLL_MS)
        }
        Log.i(TAG, "pairing with ${device.address}: ${if (device.bondState == BluetoothDevice.BOND_BONDED) "paired" else "not paired"}")
        return device.bondState == BluetoothDevice.BOND_BONDED
    }

    /** Desktops advertising an open pairing window: their adapter address is the service data under [service]. */
    override fun scanPairing(
        service: String,
        millis: UInt,
    ): List<String> {
        if (!scanAllowed()) return emptyList<String>().also { Log.i(TAG, "pairing scan: no permission") }
        val adapter = context.getSystemService(BluetoothManager::class.java)?.adapter
        val scanner = adapter?.takeIf { it.isEnabled }?.bluetoothLeScanner ?: return emptyList()
        val uuid = ParcelUuid(UUID.fromString(service))
        val found = ConcurrentHashMap.newKeySet<String>()
        val callback =
            object : ScanCallback() {
                override fun onScanResult(
                    callbackType: Int,
                    result: ScanResult,
                ) {
                    val data = result.scanRecord?.getServiceData(uuid)
                    if (data?.size == ADDRESS_BYTES) found += data.joinToString(":") { "%02X".format(it) }
                }
            }
        val filter = ScanFilter.Builder().setServiceData(uuid, ByteArray(0)).build()
        val settings = ScanSettings.Builder().setScanMode(ScanSettings.SCAN_MODE_LOW_LATENCY).build()
        try {
            scanner.startScan(listOf(filter), settings, callback)
            SystemClock.sleep(millis.toLong())
            scanner.stopScan(callback)
        } catch (error: SecurityException) {
            Log.w(TAG, "pairing scan: ${error.message}")
        }
        Log.i(TAG, "pairing scan: ${found.size} desktop(s)")
        return found.toList()
    }

    private fun scanAllowed(): Boolean =
        context.checkSelfPermission(
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                Manifest.permission.BLUETOOTH_SCAN
            } else {
                Manifest.permission.ACCESS_FINE_LOCATION
            },
        ) == PackageManager.PERMISSION_GRANTED

    private fun allowed(): Boolean =
        Build.VERSION.SDK_INT < Build.VERSION_CODES.S ||
            context.checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) == PackageManager.PERMISSION_GRANTED

    private fun pump(
        name: String,
        from: InputStream,
        to: OutputStream,
        done: () -> Unit,
    ) {
        thread(name = name, isDaemon = true) {
            val buffer = ByteArray(BUFFER)
            try {
                while (true) {
                    val read = from.read(buffer)
                    if (read < 0) break
                    to.write(buffer, 0, read)
                    to.flush()
                }
            } catch (_: IOException) {
                // Either side closing ends the link; the core sees it as the connection lost.
            } finally {
                done()
            }
        }
    }

    private companion object {
        const val TAG = "RfcommLink"

        /** Long enough for the user to read the code on both screens and confirm. */
        const val BOND_TIMEOUT_MS = 60_000L
        const val POLL_MS = 250L
        const val BOND_NONE_GRACE_MS = 5_000L
        const val NOT_CONNECTED = -1
        const val NO_PERMISSION = -2
        const val BLUETOOTH_OFF = -3
        const val NOT_BONDED = -4
        const val IN_USE = -5
        const val BUFFER = 16 * 1024
        const val L2CAP_CONNECT_MS = 5_000L
        const val ADDRESS_BYTES = 6

        /** The desktop's `bluetooth::SERVICE_UUID`. */
        val SERVICE: UUID = UUID.fromString("5c3b1e5a-7d2f-4a8e-9b61-3f0c2d4e8a17")

        /** Addresses with an open or connecting RFCOMM link, process-wide since every link shares one per device. */
        val rfcommGate = LinkGate()
    }
}
