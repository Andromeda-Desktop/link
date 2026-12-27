package org.andromeda.link.clipboard

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class MayClearTest {
    @Test
    fun aVisibleClipIsClearedOnlyWithTheDesktopsLabel() {
        for (watched in listOf(false, true)) {
            assertTrue(mayClear(shown = true, label = ClipboardSync.LABEL, watched = watched))
            assertFalse(mayClear(shown = true, label = "Another app", watched = watched))
            assertFalse(mayClear(shown = true, label = null, watched = watched))
        }
    }

    @Test
    fun aHiddenClipIsClearedOnlyWhenEveryCopyWasWatched() {
        assertTrue(mayClear(shown = false, label = null, watched = true))
        assertFalse(mayClear(shown = false, label = null, watched = false))
    }
}
