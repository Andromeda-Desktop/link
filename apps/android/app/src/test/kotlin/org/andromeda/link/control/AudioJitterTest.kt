package org.andromeda.link.control

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class AudioJitterTest {
    @Test
    fun startsTightGrowsOnUnderrunAndDecaysAfterCalm() {
        val jitter = AudioJitter()
        assertEquals(AudioJitter.MIN_CUSHION_MS, jitter.onPacket(underrunCount = 0, nowMs = 0))
        assertEquals(0, jitter.onPacket(underrunCount = 0, nowMs = 20))
        assertEquals(AudioJitter.MIN_CUSHION_MS + 20, jitter.onPacket(underrunCount = 1, nowMs = 40))
        assertEquals(AudioJitter.MIN_CUSHION_MS + 40, jitter.onPacket(underrunCount = 2, nowMs = 60))
        assertEquals(0, jitter.onPacket(underrunCount = 2, nowMs = 11_000))
        assertEquals(AudioJitter.MIN_CUSHION_MS + 30, jitter.targetMs)
    }

    @Test
    fun dropsOnlyWhenBufferedExceedsTargetPlusDrift() {
        val jitter = AudioJitter()
        assertFalse(jitter.shouldDrop(AudioJitter.MIN_CUSHION_MS + AudioJitter.MAX_DRIFT_MS))
        assertTrue(jitter.shouldDrop(AudioJitter.MIN_CUSHION_MS + AudioJitter.MAX_DRIFT_MS + 1))
    }
}
