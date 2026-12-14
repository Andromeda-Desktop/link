package org.andromeda.link.core

import org.andromeda.link.core.data.LinkGate
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread

class LinkGateTest {
    @Test
    fun waiterProceedsAfterConnectingAttemptFails() {
        val gate = LinkGate()
        val addr = "AA:BB:CC:DD:EE:FF"
        assertTrue(gate.beginConnect(addr))

        val started = CountDownLatch(1)
        val finished = CountDownLatch(1)
        val secondClaimed = AtomicBoolean(false)
        thread {
            started.countDown()
            secondClaimed.set(gate.beginConnect(addr))
            finished.countDown()
        }
        assertTrue(started.await(2, TimeUnit.SECONDS))
        assertEquals(1L, finished.count)

        gate.release(addr)
        assertTrue(finished.await(2, TimeUnit.SECONDS))
        assertTrue(secondClaimed.get())
        gate.release(addr)
    }

    @Test
    fun waiterSeesLiveAndReturnsFalseWithoutBlockingDifferentAddresses() {
        val gate = LinkGate()
        val addrA = "AA:BB:CC:DD:EE:01"
        val addrB = "AA:BB:CC:DD:EE:02"
        assertTrue(gate.beginConnect(addrA))
        assertTrue(gate.beginConnect(addrB))
        gate.release(addrB)

        val started = CountDownLatch(1)
        val finished = CountDownLatch(1)
        val secondClaimed = AtomicBoolean(true)
        thread {
            started.countDown()
            secondClaimed.set(gate.beginConnect(addrA))
            finished.countDown()
        }
        assertTrue(started.await(2, TimeUnit.SECONDS))

        gate.markLive(addrA)
        assertTrue(finished.await(2, TimeUnit.SECONDS))
        assertFalse(secondClaimed.get())
        assertFalse(gate.beginConnect(addrA))

        gate.release(addrA)
        assertTrue(gate.beginConnect(addrA))
        gate.release(addrA)
    }

    @Test
    fun waiterTimesOutWhileStillConnecting() {
        val gate = LinkGate()
        val addr = "AA:BB:CC:DD:EE:03"
        assertTrue(gate.beginConnect(addr))

        assertFalse(gate.beginConnect(addr, TimeUnit.MILLISECONDS.toNanos(50)))

        gate.release(addr)
        assertTrue(gate.beginConnect(addr))
        gate.release(addr)
    }
}
