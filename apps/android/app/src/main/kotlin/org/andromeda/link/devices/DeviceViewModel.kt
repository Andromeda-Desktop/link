package org.andromeda.link.devices

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharingStarted
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.stateIn
import kotlinx.coroutines.launch
import org.andromeda.link.core.data.LinkRepository
import org.andromeda.link.core.domain.Desktop
import org.andromeda.link.core.domain.DesktopCommand
import org.andromeda.link.core.domain.Feature
import org.andromeda.link.core.domain.LinkFailure
import org.andromeda.link.core.domain.linkFailure
import org.andromeda.link.presence.BluetoothBonding
import org.andromeda.link.presence.BondState

const val CAN_CLIPBOARD = "clipboard"
const val CAN_INPUT = "input"
const val CAN_SCREEN = "screen"
const val CAN_NOTIFICATIONS = "notifications"

/** The desktop granted this phone Control system: volume, brightness, lock, sleep, screen off, DND. */
const val CAN_CONTROL = "control"

/** The desktop runs Andromeda Terminal and granted this phone the terminal permission. */
const val CAN_TERMINAL = "terminal"

data class DeviceState(
    val desktop: Desktop? = null,
    val busy: Boolean = false,
    val failure: LinkFailure? = null,
    val commands: List<DesktopCommand> = emptyList(),
    /** What the desktop's session can do now; null when it does not say, so nothing is hidden. */
    val capabilities: Set<String>? = null,
    /** Bluetooth bond state when the desktop offers Bluetooth pairing, else null. */
    val bondState: BondState? = null,
) {
    fun desktopCan(capability: String): Boolean = capabilities?.contains(capability) ?: true
}

/** One desktop: this phone's switches for it, reconnecting, and unpairing. */
class DeviceViewModel(
    private val repository: LinkRepository,
    private val bonding: BluetoothBonding,
    private val desktopId: String,
) : ViewModel() {
    private val busy = MutableStateFlow(false)
    private val failure = MutableStateFlow<LinkFailure?>(null)
    private val _unpaired = MutableStateFlow(false)

    val state: StateFlow<DeviceState> =
        combine(
            repository.desktops,
            busy,
            failure,
            repository.commands,
            repository.capabilities,
        ) { desktops, working, failed, commands, capabilities ->
            DeviceState(
                desktops.firstOrNull { it.id == desktopId },
                working,
                failed,
                commands[desktopId].orEmpty(),
                capabilities[desktopId],
            )
        }.combine(bonding.states) { state, bonds ->
            state.copy(bondState = bonds[desktopId])
        }.stateIn(viewModelScope, SharingStarted.WhileSubscribed(STOP_TIMEOUT_MS), DeviceState())

    /** True once the desktop is unpaired, from here or from the desktop, so the screen leaves. */
    val unpaired: StateFlow<Boolean> =
        combine(_unpaired, repository.desktops, repository.desktopsLoaded) { here, desktops, loaded ->
            here || (loaded && desktops.none { it.id == desktopId })
        }.stateIn(viewModelScope, SharingStarted.Eagerly, false)

    fun setSharing(
        feature: Feature,
        on: Boolean,
    ) = act { repository.setSharing(desktopId, feature, on) }

    /** Dials now instead of waiting for the next redial. */
    fun connect() = act { repository.connect(desktopId) }

    fun pairBluetooth() = act { bonding.pair(desktopId) }

    fun refreshBond() = bonding.refresh()

    fun ping() = act { repository.ping(desktopId) }

    fun run(command: DesktopCommand) = act { repository.runCommand(desktopId, command.id) }

    fun unpair() = act { repository.unpair(desktopId).onSuccess { _unpaired.value = true } }

    fun failureShown() {
        failure.value = null
    }

    private fun act(block: suspend () -> Result<*>) {
        viewModelScope.launch {
            busy.value = true
            block().exceptionOrNull()?.let { failure.value = it.linkFailure() }
            busy.value = false
        }
    }

    private companion object {
        const val STOP_TIMEOUT_MS = 5_000L
    }
}
