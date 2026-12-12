package org.andromeda.link.devices

import org.andromeda.link.devices.galaxy.COAST_MIN_PER_S
import org.andromeda.link.devices.galaxy.coastSpeed
import org.andromeda.link.devices.galaxy.coastTurn
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class GalaxyCoastTest {
    private class Coast(
        val speed: Double,
        val turn: Double,
    )

    private fun coast(
        release: Double,
        frameS: Double,
        totalS: Double,
    ): Coast {
        var speed = release
        var turn = 0.0
        repeat(Math.round(totalS / frameS).toInt()) {
            turn += coastTurn(speed, frameS)
            speed = coastSpeed(speed, frameS)
        }
        return Coast(speed, turn)
    }

    @Test
    fun theCoastIsTheSameAt60And120Hz() {
        for (total in listOf(.5, 2.0, 4.0)) {
            val at60 = coast(5.5, 1.0 / 60, total)
            val at120 = coast(5.5, 1.0 / 120, total)
            assertEquals(at60.speed, at120.speed, .01 * at60.speed)
            assertEquals(at60.turn, at120.turn, .01 * at60.turn)
        }
    }

    @Test
    fun aFastSwingStillMovesAfterFourSecondsAndHasStoppedByEight() {
        assertTrue(coastSpeed(5.5, 4.0) > .04)
        assertTrue(coastSpeed(5.5, 8.0) < COAST_MIN_PER_S)
    }

    @Test
    fun theCoastEndsAtTheOldStopSpeed() {
        assertEquals(1.2e-3, COAST_MIN_PER_S, 1e-9)
    }
}
