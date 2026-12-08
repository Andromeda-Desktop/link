package org.andromeda.link.clipboard

import org.junit.Assert.assertEquals
import org.junit.Test

class HelperConnectionsTest {
    @Test
    fun livePipesNeverLookUpPid() {
        repeat(200) {
            assertEquals(HelperConnections.Healthy, helperConnections("123", true, "123", true) { error("needless lookup") })
        }
    }

    @Test
    fun aBrokenClipboardPipeDoesNotRestartLiveInputForSameProcess() {
        assertEquals(
            HelperConnections.Repair("123", clipboard = true, startInput = false, stopOldInput = false),
            helperConnections("123", false, "123", true) { "123" },
        )
    }

    @Test
    fun noProviderOpensAfterProcessStops() {
        var lookups = 0
        assertEquals(
            HelperConnections.Absent,
            helperConnections("123", false, "123", false) {
                lookups++
                null
            },
        )
        assertEquals(1, lookups)
    }

    @Test
    fun newProcessRepairsBothPipesWithoutStartingTwoInputReaders() {
        assertEquals(
            HelperConnections.Repair("456", clipboard = true, startInput = false, stopOldInput = true),
            helperConnections("123", false, "123", true) { "456" },
        )
        assertEquals(
            HelperConnections.Repair("456", clipboard = false, startInput = false, stopOldInput = true),
            helperConnections("456", true, "123", true) { "456" },
        )
        assertEquals(
            HelperConnections.Repair("456", clipboard = false, startInput = true, stopOldInput = false),
            helperConnections("456", true, "123", false) { "456" },
        )
    }
}
