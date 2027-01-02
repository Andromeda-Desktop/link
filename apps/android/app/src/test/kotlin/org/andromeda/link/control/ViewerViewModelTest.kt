package org.andromeda.link.control

import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.resetMain
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.test.setMain
import org.andromeda.link.core.domain.RemoteEvent
import org.andromeda.link.core.domain.RemoteScreens
import org.andromeda.link.core.domain.RemoteSource
import org.andromeda.link.core.domain.RemoteUnit
import org.andromeda.link.core.domain.RemoteVideo
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import kotlin.random.Random

private const val DESKTOP = "desk"

private class Video : RemoteVideo {
    var stopped = false

    override suspend fun next(): RemoteUnit? = null

    override suspend fun stop() {
        stopped = true
    }
}

private class Screens : RemoteScreens {
    override val remote = MutableSharedFlow<RemoteEvent>(extraBufferCapacity = 64)
    var failNextStart = false
    var stops = 0
    val asked = mutableListOf<Int?>()

    override suspend fun startRemote(
        desktopId: String,
        source: Int?,
    ): Result<Unit> {
        asked += source
        if (!failNextStart) return Result.success(Unit)
        failNextStart = false
        return Result.failure(IllegalStateException("refused"))
    }

    override suspend fun stopRemote(desktopId: String): Result<Unit> {
        stops++
        return Result.success(Unit)
    }
}

/** Random open, leave and desktop event sequences; after each step the viewer's phase and streams keep the invariants. */
@OptIn(ExperimentalCoroutinesApi::class)
class ViewerViewModelTest {
    private val dispatcher = StandardTestDispatcher()

    @Before
    fun setUp() = Dispatchers.setMain(dispatcher)

    @After
    fun tearDown() = Dispatchers.resetMain()

    @Test
    fun randomSequencesKeepThePhaseInvariants() =
        runTest(dispatcher) {
            repeat(200) { seed -> sequence(Random(seed), seed) }
        }

    @Test
    fun aHiddenScreenStreamsNothingAndComesBackToItsSource() =
        runTest(dispatcher) {
            val screens = Screens()
            val viewer = ViewerViewModel(screens, DESKTOP, dispatcher)
            val sources = listOf(RemoteSource("left", false), RemoteSource("right", false))
            val first = Video()
            viewer.open()
            advanceUntilIdle()
            screens.remote.tryEmit(RemoteEvent.Started(DESKTOP, sources, 1))
            screens.remote.tryEmit(RemoteEvent.Stream(DESKTOP, 1, 1, first))
            viewer.toggleMute()
            runCurrent()

            viewer.hidden()
            advanceTimeBy(1_000)
            viewer.shown()
            advanceUntilIdle()
            assertFalse("a short look away ends nothing", first.stopped)
            assertEquals(0, screens.stops)

            viewer.hidden()
            advanceUntilIdle()
            assertTrue(first.stopped)
            assertEquals(1, screens.stops)
            val late = Video()
            screens.remote.tryEmit(RemoteEvent.Stream(DESKTOP, 1, 1, late))
            advanceUntilIdle()
            assertTrue("a stream that comes while hidden ends", late.stopped)

            viewer.shown()
            advanceUntilIdle()
            assertEquals(listOf(null, 1), screens.asked)
            val second = Video()
            screens.remote.tryEmit(RemoteEvent.Stream(DESKTOP, 1, 1, second))
            advanceUntilIdle()
            assertFalse(second.stopped)
            assertTrue(viewer.state.value.stream != null && viewer.state.value.muted)
        }

    private fun TestScope.sequence(
        random: Random,
        seed: Int,
    ) {
        val screens = Screens()
        val viewer = ViewerViewModel(screens, DESKTOP, dispatcher)
        val streams = mutableListOf<Video>()
        var open = false
        var ends = 0
        var hidden = false
        var refused = false
        var failed: RemoteEvent.Stream? = null
        var before = viewer.state.value
        val shownStreams = mutableListOf<RemoteEvent.Stream>()
        advanceUntilIdle()
        repeat(40) { step ->
            val action = random.nextInt(9)
            when (action) {
                0 -> {
                    if (!open) refused = random.nextInt(4) == 0
                    screens.failNextStart = !open && refused
                    viewer.open()
                    open = true
                }
                1 -> {
                    if (open) ends++
                    viewer.leave()
                    open = false
                    hidden = false
                }
                2 -> {
                    val video = Video().also(streams::add)
                    screens.remote.tryEmit(RemoteEvent.Stream(DESKTOP, 1, 1, video))
                }
                3 -> screens.remote.tryEmit(RemoteEvent.Stopped(DESKTOP, "ended"))
                4 -> screens.remote.tryEmit(RemoteEvent.Started(DESKTOP, listOf(RemoteSource("screen", false)), 0))
                7 -> {
                    if (open && !hidden && viewer.state.value.phase !is ViewerPhase.Ended) {
                        ends++
                        hidden = true
                    }
                    viewer.hidden()
                }
                8 -> {
                    viewer.shown()
                    hidden = false
                }
                5 -> screens.remote.tryEmit(RemoteEvent.Stream("other", 1, 1, Video()))
                else -> {
                    before = viewer.state.value
                    failed = if (random.nextBoolean()) before.stream else shownStreams.randomOrNull(random)
                    failed?.let(viewer::playFailed)
                }
            }
            advanceUntilIdle()
            val at = "seed $seed step $step action $action"
            val state = viewer.state.value
            if (action == 6 && failed != null) {
                val ended = failed === before.stream
                assertEquals(at, if (ended) ViewerPhase.Ended(null, playFailed = true) else before.phase, state.phase)
            }
            state.stream?.let(shownStreams::add)
            val shown = state.stream?.video
            if (!open || hidden) assertEquals(at, ViewerPhase.Waiting, state.phase)
            if (shown != null) assertFalse(at, (shown as Video).stopped)
            streams.filter { it !== shown }.forEach { assertTrue("$at: a stream not shown runs", it.stopped) }
            assertEquals(at, ends, screens.stops)
        }
    }
}
