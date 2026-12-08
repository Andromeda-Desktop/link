package org.andromeda.link.presence

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class PresencePolicyTest {
    @Test
    fun networkChangeWhileAbsentDoesNotStartPresence() =
        runTest {
            val calls = mutableListOf<Boolean>()
            val policy = PresencePolicy(stayConnected = false)
            backgroundScope.launch {
                policy.follow {
                    calls += it
                    Result.success(Unit)
                }
            }
            runCurrent()
            policy.networkChanged()
            runCurrent()
            assertEquals(emptyList<Boolean>(), calls)

            policy.setForeground(true)
            runCurrent()
            policy.networkChanged()
            runCurrent()
            policy.setForeground(false)
            runCurrent()
            assertEquals(listOf(true, false, true, false), calls)
        }

    @Test
    fun turningStayConnectedOffDuringNetworkRestartDoesNotReconnect() =
        runTest {
            val calls = mutableListOf<Boolean>()
            val stopping = CompletableDeferred<Unit>()
            val policy = PresencePolicy(stayConnected = true)
            backgroundScope.launch {
                policy.follow {
                    calls += it
                    if (!it) stopping.await()
                    Result.success(Unit)
                }
            }
            runCurrent()
            policy.networkChanged()
            runCurrent()
            assertEquals(listOf(true, false), calls)

            policy.setStayConnected(false)
            policy.networkChanged()
            stopping.complete(Unit)
            runCurrent()
            assertEquals(listOf(true, false), calls)
        }

    @Test
    fun multipleNetworkChangesWhileStoppingCauseOnlyOneRestart() =
        runTest {
            val calls = mutableListOf<Boolean>()
            val stopping = CompletableDeferred<Unit>()
            val policy = PresencePolicy(stayConnected = true)
            backgroundScope.launch {
                policy.follow {
                    calls += it
                    if (!it) stopping.await()
                    Result.success(Unit)
                }
            }
            runCurrent()
            policy.networkChanged()
            runCurrent()
            policy.networkChanged()
            policy.networkChanged()
            stopping.complete(Unit)
            runCurrent()
            assertEquals(listOf(true, false, true), calls)
        }
}
