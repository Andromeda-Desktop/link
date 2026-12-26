package org.andromeda.link.control

import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock

/**
 * The desktops this phone's presenter is open for, which stay awake meanwhile. A desktop forgets that with its session,
 * so [connected] tells it again on each new one, also that the presenter closed while no session was open.
 */
class Presenting(
    private val tell: suspend (desktopId: String, on: Boolean) -> Result<Unit>,
) {
    /** One message at a time, so the last one a desktop gets is the state now. */
    private val order = Mutex()
    private val desktops = mutableSetOf<String>()

    suspend fun set(
        desktopId: String,
        on: Boolean,
    ): Result<Unit> =
        order.withLock {
            if (on) desktops += desktopId else desktops -= desktopId
            tell(desktopId, on)
        }

    suspend fun connected(desktopId: String): Result<Unit> = order.withLock { tell(desktopId, desktopId in desktops) }
}
