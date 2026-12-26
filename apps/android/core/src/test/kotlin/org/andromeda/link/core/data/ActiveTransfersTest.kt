package org.andromeda.link.core.data

import org.junit.Assert.assertEquals
import org.junit.Test

class ActiveTransfersTest {
    private val transfers = ActiveTransfers()

    @Test
    fun aTransferRunsFromItsStartToItsEnd() {
        transfers.started("a")
        transfers.started("b")
        assertEquals(setOf("a", "b"), transfers.ids.value)
        transfers.ended("a")
        assertEquals(setOf("b"), transfers.ids.value)
    }

    @Test
    fun aTransferThatEndedBeforeItsStartWasSeenDoesNotStay() {
        transfers.ended("a")
        transfers.started("a")
        assertEquals(emptySet<String>(), transfers.ids.value)
    }

    @Test
    fun manyEndsLeaveOthersRunning() {
        transfers.started("kept")
        repeat(200) { transfers.ended("$it") }
        transfers.started("199")
        assertEquals(setOf("kept"), transfers.ids.value)
    }
}
