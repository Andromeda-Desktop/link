package org.andromeda.link.screen

import org.junit.Assert.assertEquals
import org.junit.Test

class CaptureStartTest {
    private val mirror = Capture("desk", CaptureMode.Mirror)

    @Test
    fun aFreeProjectionStarts() {
        assertEquals(CaptureStart.Start, captureStart(null, mirror))
    }

    @Test
    fun anotherDesktopOrModeIsRefusedWhileOneRuns() {
        assertEquals(CaptureStart.Refuse, captureStart(mirror, Capture("laptop", CaptureMode.Mirror)))
        assertEquals(CaptureStart.Refuse, captureStart(mirror, Capture("desk", CaptureMode.Sound)))
    }

    @Test
    fun theRunningCaptureAllowedTwiceIsNotRefused() {
        assertEquals(CaptureStart.Ignore, captureStart(mirror, Capture("desk", CaptureMode.Mirror)))
    }
}
