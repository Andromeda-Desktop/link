package org.andromeda.link.control

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PresentingTest {
    private val told = mutableListOf<Pair<String, Boolean>>()

    @Test
    fun aNewSessionHearsThatThePresenterIsStillOpen() =
        runTest {
            val presenting = presenting()
            presenting.set("desk", true)
            presenting.connected("desk")
            presenting.connected("laptop")
            assertEquals(listOf("desk" to true, "desk" to true, "laptop" to false), told)
        }

    @Test
    fun aNewSessionHearsThatThePresenterClosedWhileTheDesktopWasAway() =
        runTest {
            var reachable = true
            val presenting =
                Presenting { desktopId, on ->
                    if (reachable) {
                        told += desktopId to on
                        Result.success(Unit)
                    } else {
                        Result.failure(IllegalStateException("unreachable"))
                    }
                }
            presenting.set("desk", true)
            reachable = false
            presenting.set("desk", false)
            reachable = true
            presenting.connected("desk")
            assertEquals(listOf("desk" to true, "desk" to false), told)
        }

    @Test
    fun aCloseWaitsForTheMessageOnItsWay() =
        runTest {
            val sending = CompletableDeferred<Unit>()
            val presenting =
                Presenting { desktopId, on ->
                    if (on) sending.await()
                    told += desktopId to on
                    Result.success(Unit)
                }
            launch { presenting.set("desk", true) }
            runCurrent()
            launch { presenting.set("desk", false) }
            launch { presenting.connected("desk") }
            runCurrent()
            sending.complete(Unit)
            runCurrent()
            assertEquals(listOf("desk" to true, "desk" to false, "desk" to false), told)
        }

    private fun presenting() =
        Presenting { desktopId, on ->
            told += desktopId to on
            Result.success(Unit)
        }
}
