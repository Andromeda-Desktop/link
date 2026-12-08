package org.andromeda.link.presence

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.update

/** Serializes core presence updates from the settings, process lifecycle, and network callback. */
internal class PresencePolicy(
    stayConnected: Boolean,
) {
    private data class Target(
        val foreground: Boolean = false,
        val stayConnected: Boolean,
        val network: Long = 0,
    ) {
        val present get() = foreground || stayConnected
    }

    private val desired = MutableStateFlow(Target(stayConnected = stayConnected))

    fun setForeground(visible: Boolean) = desired.update { it.copy(foreground = visible) }

    fun setStayConnected(stay: Boolean) = desired.update { it.copy(stayConnected = stay) }

    fun networkChanged() = desired.update { it.copy(network = it.network + 1) }

    /** Run once for the lifetime of the process. A network change restarts only ongoing presence. */
    suspend fun follow(apply: suspend (Boolean) -> Result<Unit>) {
        var presentOn: Long? = null
        desired.collect { target ->
            if (presentOn != null && (!target.present || presentOn != target.network)) {
                if (apply(false).isFailure) return@collect
                presentOn = null
            }
            // Settings, lifecycle, or the network may have changed while the core stopped its old sessions.
            // Do not blindly turn presence back on for the network callback that requested the restart.
            val latest = desired.value
            if (presentOn == null && latest.present && apply(true).isSuccess) {
                presentOn = latest.network
            }
        }
    }
}
