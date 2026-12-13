package org.andromeda.link.core.data

import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

@OptIn(ExperimentalCoroutinesApi::class)
class MulticastReceptionTest {
    private class Lock {
        var held = false
        var acquisitions = 0
        var releases = 0
        var failures = 0
        var available = true

        fun acquire(): Boolean {
            if (!available) return false
            if (!held) acquisitions++
            held = true
            return true
        }

        fun release(): Boolean {
            releases++
            if (failures > 0) {
                failures--
                return false
            }
            held = false
            return true
        }
    }

    @Test
    fun lastDepartureRetriesWithoutWaitingForAnotherScan() =
        runTest {
            val lock = Lock()
            val reception = MulticastReception(this, lock::acquire, lock::release)

            assertTrue(reception.acquire())
            lock.failures = 1
            reception.release()
            assertTrue(lock.held)
            assertEquals(1, lock.releases)

            advanceUntilIdle()
            assertFalse(lock.held)
            assertEquals(2, lock.releases)
        }

    @Test
    fun newOverlappingScansCancelTheStaleRetry() =
        runTest {
            val lock = Lock()
            val reception = MulticastReception(this, lock::acquire, lock::release)

            assertTrue(reception.acquire())
            lock.failures = 1
            reception.release()
            runCurrent()
            advanceTimeBy(100)
            assertTrue(reception.acquire())
            assertTrue(reception.acquire())

            advanceTimeBy(10_000)
            assertTrue(lock.held)
            assertEquals(1, lock.acquisitions)
            assertEquals(1, lock.releases)
            reception.release()
            assertTrue(lock.held)
            reception.release()
            assertFalse(lock.held)
            assertEquals(2, lock.releases)
        }

    @Test
    fun persistentFailureDoesNotCreateBackgroundPolling() =
        runTest {
            val lock = Lock()
            val reception = MulticastReception(this, lock::acquire, lock::release)

            assertTrue(reception.acquire())
            lock.failures = 10
            reception.release()
            advanceUntilIdle()
            assertEquals(4, lock.releases)

            advanceTimeBy(60_000)
            reception.release()
            assertEquals(4, lock.releases)

            lock.failures = 0
            assertTrue(reception.acquire())
            reception.release()
            assertFalse(lock.held)
        }

    @Test
    fun unavailablePlatformDoesNotCreateAReference() =
        runTest {
            val lock = Lock().apply { available = false }
            val reception = MulticastReception(this, lock::acquire, lock::release)
            assertFalse(reception.acquire())
            reception.release()
            advanceUntilIdle()
            assertEquals(0, lock.releases)
        }
}
