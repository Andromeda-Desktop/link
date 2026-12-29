package org.andromeda.link.presence

import android.app.Activity
import android.companion.AssociationInfo
import android.companion.AssociationRequest
import android.companion.BluetoothDeviceFilter
import android.companion.CompanionDeviceManager
import android.companion.DeviceNotAssociatedException
import android.companion.ObservingDevicePresenceRequest
import android.content.Context
import android.content.IntentSender
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import androidx.activity.ComponentActivity
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.IntentSenderRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.annotation.RequiresApi
import androidx.core.content.ContextCompat
import androidx.core.content.edit
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.lifecycleScope
import androidx.lifecycle.repeatOnLifecycle
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch
import org.andromeda.link.core.data.LinkRepository
import java.util.concurrent.ConcurrentHashMap

/**
 * Owns this app's Companion Device associations, one per Bluetooth-paired desktop. With an association Android wakes
 * [LinkCompanionService] when that desktop's LE advertisement appears, so a sleeping phone redials it at once. The
 * association dialog opens only from an activity that [watch]es and is resumed; a desktop the user declined is not
 * offered again.
 */
class CompanionLink(
    private val context: Context,
    private val repository: LinkRepository,
    private val bonding: BluetoothBonding,
    private val scope: CoroutineScope,
) {
    private class Owned(
        val id: Int?,
        val address: String,
    )

    private val prefs = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)
    private val observed: MutableSet<String> = ConcurrentHashMap.newKeySet()
    private val attempted = mutableSetOf<String>()
    private var asking: String? = null
    private var prompt: Prompt? = null
    private val _associated = MutableStateFlow<Set<String>>(emptySet())

    /** The Bluetooth addresses, upper case, of the desktops this app holds an association with. */
    val associated: StateFlow<Set<String>> = _associated.asStateFlow()

    /** Android has companion associations that wake this app: Android 12 and later. */
    val supported: Boolean get() = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S && manager() != null

    /** Offers the association dialog for [address] again, even after the user declined it once. */
    fun ask(address: String) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val upper = address.uppercase()
        attempted -= upper
        if (upper in declined()) prefs.edit { putStringSet(KEY_DECLINED, declined() - upper) }
        prompt?.ensure(upper)
    }

    /** The desktop whose association dialog is on screen; its result, not the callback, settles the request. */
    private var shown: String? = null

    /** Observes every existing association, and drops the ones whose desktop is no longer paired. */
    fun start() {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val manager = manager() ?: return
        observeAll(manager)
        scope.launch {
            repository.desktopsLoaded.collectLatest { loaded ->
                if (!loaded) return@collectLatest
                repository.desktops.collect { desktops ->
                    sync(manager, desktops.mapNotNull { it.bluetoothAddress?.uppercase() }.toSet())
                }
            }
        }
    }

    /** Offers the association dialog to [activity] whenever it is resumed and a bonded desktop still lacks one. */
    fun watch(activity: ComponentActivity) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return
        val prompt = Prompt(activity)
        this.prompt = prompt
        activity.lifecycle.addObserver(
            LifecycleEventObserver { _, event -> if (event == Lifecycle.Event.ON_DESTROY && this.prompt === prompt) this.prompt = null },
        )
        activity.lifecycleScope.launch {
            activity.repeatOnLifecycle(Lifecycle.State.RESUMED) {
                attempted.clear()
                manager()?.let(::observeAll)
                val candidates = repository.desktops.map { list -> list.map { Triple(it.id, it.name, it.bluetoothAddress) } }
                combine(candidates, bonding.states) { desktops, bonds -> desktops to bonds }
                    .distinctUntilChanged()
                    .collect { prompt.ensure() }
            }
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private inner class Prompt(
        private val activity: ComponentActivity,
    ) {
        private val launcher: ActivityResultLauncher<IntentSenderRequest> =
            activity.registerForActivityResult(ActivityResultContracts.StartIntentSenderForResult()) { result ->
                ended(result.resultCode)
                ensure()
            }

        /** Asks for [target] if given, else for the first bonded desktop that lacks an association. */
        fun ensure(target: String? = null) {
            if (asking != null || !resumed()) return
            // Android 12 casts the context the manager came from to the activity that asks.
            val manager = activity.getSystemService(CompanionDeviceManager::class.java) ?: return
            val owned = owned(manager).map { it.address }.toSet()
            val bonds = bonding.states.value
            val declined = declined()
            val desktop =
                repository.desktops.value.firstOrNull { desktop ->
                    val address = desktop.bluetoothAddress?.uppercase() ?: return@firstOrNull false
                    (target == null || address == target) &&
                        bonds[desktop.id] == BondState.BONDED &&
                        address !in owned &&
                        address !in declined &&
                        address !in attempted
                } ?: return
            val address = desktop.bluetoothAddress!!.uppercase()
            attempted += address
            asking = address
            val callback = Asked(address)
            val started =
                guarded("asking to associate $address") {
                    val builder =
                        AssociationRequest
                            .Builder()
                            .addDeviceFilter(BluetoothDeviceFilter.Builder().setAddress(address).build())
                            .setSingleDevice(true)
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) builder.setDisplayName(desktop.name)
                    val request = builder.build()
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                        manager.associate(request, ContextCompat.getMainExecutor(context), callback)
                    } else {
                        @Suppress("DEPRECATION")
                        manager.associate(request, callback, Handler(Looper.getMainLooper()))
                    }
                }
            if (started.isFailure) asking = null
        }

        private fun resumed() = activity.lifecycle.currentState.isAtLeast(Lifecycle.State.RESUMED)

        private fun pending(
            address: String,
            intentSender: IntentSender,
        ) {
            if (!resumed()) {
                Log.i(TAG, "not showing the association dialog: the app is not in the foreground")
                asking = null
                return
            }
            val launched = guarded("showing the association dialog") { launcher.launch(IntentSenderRequest.Builder(intentSender).build()) }
            if (launched.isFailure) asking = null else shown = address
        }

        private inner class Asked(
            private val address: String,
        ) : CompanionDeviceManager.Callback() {
            @RequiresApi(Build.VERSION_CODES.TIRAMISU)
            override fun onAssociationPending(intentSender: IntentSender) = pending(address, intentSender)

            @Suppress("OVERRIDE_DEPRECATION", "DEPRECATION")
            override fun onDeviceFound(intentSender: IntentSender) = pending(address, intentSender)

            @RequiresApi(Build.VERSION_CODES.TIRAMISU)
            override fun onAssociationCreated(associationInfo: AssociationInfo) {
                manager()?.let(::observeAll)
            }

            @Suppress("OVERRIDE_DEPRECATION")
            override fun onFailure(error: CharSequence?) {
                Log.i(TAG, "association with $address failed: $error")
                if (shown == address) return
                asking = null
                ensure()
            }
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun ended(resultCode: Int) {
        val address = shown ?: return
        shown = null
        asking = null
        when (resultCode) {
            Activity.RESULT_OK -> manager()?.let(::observeAll)
            CompanionDeviceManager.RESULT_CANCELED, CompanionDeviceManager.RESULT_USER_REJECTED -> {
                Log.i(TAG, "association with $address declined")
                prefs.edit { putStringSet(KEY_DECLINED, declined() + address) }
            }
            else -> Log.i(TAG, "association with $address ended: $resultCode")
        }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun sync(
        manager: CompanionDeviceManager,
        desktops: Set<String>,
    ) {
        for (association in owned(manager)) {
            if (association.address in desktops) observe(manager, association) else forget(manager, association)
        }
        _associated.value = owned(manager).map { it.address }.toSet()
        val declined = declined()
        val kept = declined.filterTo(mutableSetOf()) { it in desktops }
        if (kept.size != declined.size) prefs.edit { putStringSet(KEY_DECLINED, kept) }
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun observeAll(manager: CompanionDeviceManager) {
        val owned = owned(manager)
        owned.forEach { observe(manager, it) }
        _associated.value = owned.map { it.address }.toSet()
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun observe(
        manager: CompanionDeviceManager,
        association: Owned,
    ) {
        if (!observed.add(association.address)) return
        val started =
            guarded("observing ${association.address}") {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) {
                    association.id?.let { manager.startObservingDevicePresence(observing(it)) }
                } else {
                    @Suppress("DEPRECATION")
                    manager.startObservingDevicePresence(association.address)
                }
            }
        if (started.isFailure) observed -= association.address
    }

    @RequiresApi(Build.VERSION_CODES.S)
    private fun forget(
        manager: CompanionDeviceManager,
        association: Owned,
    ) {
        observed -= association.address
        guarded("no longer observing ${association.address}") {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.BAKLAVA) {
                association.id?.let { manager.stopObservingDevicePresence(observing(it)) }
            } else {
                @Suppress("DEPRECATION")
                manager.stopObservingDevicePresence(association.address)
            }
        }
        guarded("removing the association with ${association.address}") {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                association.id?.let { manager.disassociate(it) }
            } else {
                @Suppress("DEPRECATION")
                manager.disassociate(association.address)
            }
        }
    }

    @RequiresApi(Build.VERSION_CODES.BAKLAVA)
    private fun observing(associationId: Int) = ObservingDevicePresenceRequest.Builder().setAssociationId(associationId).build()

    @RequiresApi(Build.VERSION_CODES.S)
    private fun owned(manager: CompanionDeviceManager): List<Owned> =
        guarded("reading associations") {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                manager.myAssociations.mapNotNull { info -> info.deviceMacAddress?.let { Owned(info.id, it.toString().uppercase()) } }
            } else {
                @Suppress("DEPRECATION")
                manager.associations.map { Owned(null, it.uppercase()) }
            }
        }.getOrDefault(emptyList())

    private fun manager(): CompanionDeviceManager? = context.getSystemService(CompanionDeviceManager::class.java)

    private fun declined(): Set<String> = prefs.getStringSet(KEY_DECLINED, null).orEmpty().toSet()

    @RequiresApi(Build.VERSION_CODES.S)
    private inline fun <T> guarded(
        what: String,
        block: () -> T,
    ): Result<T> =
        try {
            Result.success(block())
        } catch (error: SecurityException) {
            Log.i(TAG, "$what: $error")
            Result.failure(error)
        } catch (error: IllegalStateException) {
            Log.i(TAG, "$what: $error")
            Result.failure(error)
        } catch (error: IllegalArgumentException) {
            Log.i(TAG, "$what: $error")
            Result.failure(error)
        } catch (error: DeviceNotAssociatedException) {
            Log.i(TAG, "$what: $error")
            Result.failure(error)
        }

    private companion object {
        const val TAG = "CompanionLink"
        const val PREFS = "companion"
        const val KEY_DECLINED = "declined"
    }
}
