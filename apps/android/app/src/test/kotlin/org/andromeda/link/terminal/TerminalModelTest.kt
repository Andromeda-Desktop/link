package org.andromeda.link.terminal

import org.andromeda.link.core.domain.TermCursor
import org.andromeda.link.core.domain.TermEnd
import org.andromeda.link.core.domain.TermEvent
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSend
import org.andromeda.link.core.domain.TermSizeOwner
import org.andromeda.link.core.domain.TerminalStream
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import kotlin.random.Random

private object NoStream : TerminalStream {
    override suspend fun next(): List<TermEvent>? = null
}

private fun screen(text: String) = TermScreen(1, 1, TermCursor(0, 0, true), text, false, emptyList())

class TerminalModelTest {
    @Test
    fun a_refused_hello_closes_the_link_before_any_stream() {
        val (connecting, _) = reduce(TerminalState(), TerminalInput.Open)
        val (closed, effects) = reduce(connecting, TerminalInput.Closed(1, TermEnd.Unavailable))
        assertEquals(Link.Closed(TermEnd.Unavailable), closed.link)
        assertEquals(emptyList<Effect>(), effects)
    }

    /**
     * A simulated desktop answers each Hello late, out of order, or not at all, and replays events of connections
     * the phone gave up; the user opens, leaves, selects and spawns at random. After every step the invariants hold.
     */
    @Test
    fun random_runs_keep_the_invariants() {
        repeat(300) { seed -> run(Random(seed)) }
    }

    private fun run(random: Random) {
        var state = TerminalState()
        var nextConn = 1L
        var lastHello: Long? = null
        var hellosSinceProof = 0
        val old = mutableListOf<Long>()
        val pending = ArrayDeque<TerminalInput>()
        var timers = mutableListOf<Int>()
        // What ptyd knows for the selected session on the connection in use: the session the phone asked a size for,
        // and the newest size owner it told the phone.
        var askedFor: Long? = null
        var owner: TermSizeOwner? = null
        // Typed input carries a counter: what goes out must keep the order it was typed in.
        var typed = 0
        val undoTokens = mutableListOf<Int>()
        var lastSent = -1
        repeat(200) {
            val input =
                when (random.nextInt(22)) {
                    18 -> TerminalInput.Close(random.nextLong(1, 4))
                    19 -> TerminalInput.Undo
                    20 -> TerminalInput.CloseDue(undoTokens.randomOrNull(random) ?: random.nextInt(1, 4))
                    16, 17 ->
                        TerminalInput.Send(
                            TermSend.Input(state.selected ?: random.nextLong(1, 4), (typed++).toString().toByteArray()),
                        )
                    14 ->
                        TerminalInput.PhoneGrid(
                            if (random.nextInt(3) ==
                                0
                            ) {
                                null
                            } else {
                                Grid(random.nextInt(40, 42), random.nextInt(20, 22))
                            },
                        )
                    15 -> TerminalInput.Refit
                    0 -> TerminalInput.Open
                    1 -> TerminalInput.Leave
                    2 -> TerminalInput.LinkDown
                    3 -> TerminalInput.LinkUp
                    4 -> TerminalInput.Retry
                    5 -> TerminalInput.Select(random.nextLong(1, 4))
                    6 -> TerminalInput.Spawn(80, 24, "/", listOf("sh"), 0)
                    7 -> if (timers.isEmpty()) TerminalInput.Open else TerminalInput.TimedOut(timers.removeAt(random.nextInt(timers.size)))
                    8, 9, 10 -> pending.removeFirstOrNull() ?: TerminalInput.Open
                    11 ->
                        old.randomOrNull(random)?.let { TerminalInput.Events(it, listOf(TermEvent.Screen(1, screen("stale")))) }
                            ?: TerminalInput.LinkUp
                    12 -> old.randomOrNull(random)?.let { TerminalInput.Closed(it, TermEnd.Ended) } ?: TerminalInput.Retry
                    else -> live(state, random) ?: TerminalInput.Open
                }
            val before = state
            val (next, effects) = reduce(state, input)
            check(before, input, next, effects, old)
            effects.filterIsInstance<Effect.UndoTimer>().forEach { undoTokens.add(it.token) }
            val closes = effects.mapNotNull { ((it as? Effect.Send)?.send as? TermSend.Close)?.sessionId }
            // Only a pending Close sends one, and a pending Close ends only by going out or by Undo in its window.
            for (id in closes) assertEquals("a Close nobody asked for: $input on $before", before.closing?.sessionId, id)
            val wasClosing = before.closing
            if (wasClosing != null && next.closing != wasClosing && !(input is TerminalInput.Close && next.closing is Closing.Undoable)) {
                val undone = input == TerminalInput.Undo && wasClosing is Closing.Undoable
                val kept = undone || wasClosing.sessionId in closes || next.closing is Closing.Due
                assertTrue("a pending Close was lost: $input on $before", kept)
            }
            if (input == TerminalInput.Undo && wasClosing is Closing.Undoable) assertTrue("Undo still closed: $before", closes.isEmpty())
            val sent = effects.mapNotNull { (it as? Effect.Send)?.send as? TermSend.Input }
            for (send in sent) {
                val n = String(send.bytes).toInt()
                assertTrue("input $n went out after $lastSent: $input on $before", n > lastSent)
                lastSent = n
            }
            assertTrue("held input for another session: $next", next.held.all { it.sessionId == next.selected })
            if (next.link == Link.Off || next.link is Link.Closed || next.link is Link.Mismatch) {
                assertTrue("held input on a link that cannot come back: $next", next.held.isEmpty())
            }
            val viewedAgain =
                input is TerminalInput.Events &&
                    input.conn == inUse(before) &&
                    before.link is Link.Live &&
                    input.events.any { it is TermEvent.Viewing && it.sessionId == before.selected }
            if (viewedAgain) assertEquals("a view sends what was held: $input on $before", before.held, sent)
            if (input is TerminalInput.Send && before.link is Link.Live && before.held.isEmpty()) {
                assertEquals("a live send goes out at once: $before", listOf(input.send), effects.map { (it as? Effect.Send)?.send })
            }
            // Reconnects are bounded: a connection that never proves it works counts as a try.
            val proof =
                input is TerminalInput.Events &&
                    input.conn == inUse(before) &&
                    input.events.any {
                        (it is TermEvent.Workspaces && before.selected == null) ||
                            (it is TermEvent.Screen && it.sessionId == before.selected) ||
                            (it is TermEvent.Viewing && it.sessionId == before.selected)
                    }
            val fresh =
                (input == TerminalInput.Open && before.link == Link.Off) ||
                    (input == TerminalInput.Retry && before.link is Link.Closed) ||
                    (input == TerminalInput.LinkUp && before.link == Link.Offline)
            if (proof || fresh) hellosSinceProof = 0
            hellosSinceProof += effects.count { it == Effect.Send(TermSend.Hello) }
            assertTrue("$hellosSinceProof Hellos without a working connection: $input on $before", hellosSinceProof <= MAX_ATTEMPTS)
            // The answer to the newest Hello always opens, whatever the link did before (a desktop restart numbers
            // connections from 1 again).
            if (input is TerminalInput.Opened && input.conn == lastHello && before.link is Link.Connecting) {
                assertEquals("$input on $before", input.conn, (next.link as? Link.Opening)?.conn)
            }
            if (next.selected != before.selected ||
                inUse(next) != inUse(before) ||
                (input is TerminalInput.Events && input.events.any { it is TermEvent.Ready })
            ) {
                askedFor = null
                owner = null
            }
            if (input is TerminalInput.Events && input.conn == inUse(before)) {
                for (e in input.events) {
                    if (e is TermEvent.Viewing && e.sessionId == next.selected) owner = e.owner
                    if (e is TermEvent.SizeChanged && e.sessionId == next.selected) owner = e.owner
                }
            }
            for (send in effects.filterIsInstance<Effect.Send>().map { it.send }) {
                if (send is TermSend.TakeSize) askedFor = send.sessionId
                if (send is TermSend.ReleaseSize) askedFor = null
            }
            val size = next.size
            if (size is PhoneSize.Asking || size is PhoneSize.Holding) {
                assertEquals("no TakeSize for the session it holds: $input on $before", next.selected, askedFor)
            }
            if (size is PhoneSize.Holding) assertEquals("holds a size ptyd gave away: $input on $before", TermSizeOwner.You, owner)
            state = next
            for (effect in effects) {
                when (effect) {
                    is Effect.Send -> {
                        val send = effect.send
                        // ptyd answers a take with the new size, owner You.
                        if (send is TermSend.TakeSize) {
                            inUse(next)?.let {
                                pending.addLast(
                                    TerminalInput.Events(
                                        it,
                                        listOf(TermEvent.SizeChanged(send.sessionId, send.cols, send.rows, TermSizeOwner.You)),
                                    ),
                                )
                            }
                        }
                        if (effect.send == TermSend.Hello) {
                            val conn = nextConn++
                            lastHello = conn
                            when (random.nextInt(4)) {
                                0 -> pending.addLast(TerminalInput.Closed(conn, TermEnd.entries.random(random)))
                                1 -> {}
                                else -> pending.addLast(TerminalInput.Opened(conn, NoStream))
                            }
                        }
                    }
                    is Effect.Collect -> {}
                    is Effect.Timer -> timers.add(effect.attempt)
                    is Effect.UndoTimer -> {}
                }
            }
            inUse(before)?.takeIf { it != inUse(next) }?.let { old.add(it) }
            if (input == TerminalInput.LinkDown) {
                old.clear()
                nextConn = 1
                lastHello = null
                pending.clear()
            }
            if (timers.size > 8) timers = timers.takeLast(8).toMutableList()
        }
    }

    private fun inUse(state: TerminalState) = (state.link as? Link.Opening)?.conn ?: (state.link as? Link.Live)?.conn

    /** What the desktop sends on the connection in use. */
    private fun live(
        state: TerminalState,
        random: Random,
    ): TerminalInput? {
        val conn = (state.link as? Link.Opening)?.conn ?: (state.link as? Link.Live)?.conn ?: return null
        val event =
            when (random.nextInt(9)) {
                7 -> TermEvent.Viewing(random.nextLong(1, 4), TermSizeOwner.entries.random(random))
                8 -> TermEvent.SizeChanged(random.nextLong(1, 4), 40, 20, TermSizeOwner.entries.random(random))
                0 -> TermEvent.Ready(3)
                5 -> TermEvent.Workspaces(random.nextLong(0, 1000), emptyList(), emptyList())
                1 -> TermEvent.Mismatch(9, 5, 3)
                2 -> TermEvent.Screen(random.nextLong(1, 4), screen("live"))
                3 -> TermEvent.Exited(random.nextLong(1, 4), 0)
                4 -> state.spawning?.let { TermEvent.SpawnedView(it, random.nextLong(1, 4)) } ?: TermEvent.Ready(3)
                else -> return TerminalInput.Closed(conn, TermEnd.entries.random(random))
            }
        return TerminalInput.Events(conn, listOf(event))
    }

    private fun check(
        before: TerminalState,
        input: TerminalInput,
        next: TerminalState,
        effects: List<Effect>,
        old: List<Long>,
    ) {
        val where = "$input on $before"
        // Session messages go out only on a live connection (a Leave's Unview and Close on the one it leaves).
        for (effect in effects.filterIsInstance<Effect.Send>()) {
            when (effect.send) {
                TermSend.Hello -> assertTrue(where, next.link is Link.Connecting)
                is TermSend.Unview -> assertTrue(where, before.link is Link.Live)
                is TermSend.Close -> assertTrue(where, (if (input == TerminalInput.Leave) before else next).link is Link.Live)
                else -> assertTrue("$effect: $where", next.link is Link.Live)
            }
        }
        // Each wait has an exit: entering Connecting or Opening starts its timer.
        val waits = { s: TerminalState -> s.link is Link.Connecting || s.link is Link.Opening }
        if (waits(next) && next.link != before.link) {
            assertTrue(where, effects.any { it is Effect.Timer })
        }
        assertTrue(where, next.attempts <= MAX_ATTEMPTS)
        // A connection the phone gave up changes nothing but the newest number seen.
        val stale =
            (input is TerminalInput.Events && input.conn in old) ||
                (input is TerminalInput.Closed && input.conn in old)
        if (stale) assertEquals(where, before, next.copy(seen = before.seen))
        // The screen shown is the selected session's.
        if (next.screen != null) assertTrue(where, next.selected != null)
        if (input == TerminalInput.Leave) {
            assertEquals(where, Link.Off, next.link)
            assertEquals("a Leave keeps the session it leaves: $where", before.selected ?: before.last, next.last)
        }
        checkSize(before, input, next, effects, where)
    }

    /** Phone layout: the phone asks for its grid on every viewed session, never fights the desktop, and gives back. */
    private fun checkSize(
        before: TerminalState,
        input: TerminalInput,
        next: TerminalState,
        effects: List<Effect>,
        where: String,
    ) {
        val viewed = next.link is Link.Live && (next.view == View.Waiting || next.view == View.Live) && next.selected != null
        val wanted = next.wanted
        when {
            wanted == null -> assertEquals(where, PhoneSize.Off, next.size)
            !viewed -> assertTrue(where, next.size == PhoneSize.Off || next.size == PhoneSize.Lost)
            else -> assertTrue(where, next.size in setOf(PhoneSize.Asking(wanted), PhoneSize.Holding(wanted), PhoneSize.Lost))
        }
        val sends = effects.filterIsInstance<Effect.Send>().map { it.send }
        for (send in sends) {
            when (send) {
                is TermSend.TakeSize -> {
                    assertEquals(where, next.selected, send.sessionId)
                    assertEquals(where, wanted, Grid(send.cols, send.rows))
                    // After the desktop took the size back, only the user asks again (Refit or another session).
                    if (before.size == PhoneSize.Lost) assertTrue(where, input == TerminalInput.Refit || next.selected != before.selected)
                }
                is TermSend.ReleaseSize -> {
                    assertEquals(where, before.selected, send.sessionId)
                    assertTrue(where, before.size is PhoneSize.Asking || before.size is PhoneSize.Holding)
                }
                else -> {}
            }
        }
        // Holding only on ptyd's word that this phone owns the size.
        if (next.size is PhoneSize.Holding && before.size !is PhoneSize.Holding) {
            val events = (input as? TerminalInput.Events)?.events.orEmpty()
            assertTrue(
                where,
                events.any {
                    (it is TermEvent.Viewing && it.owner == TermSizeOwner.You) ||
                        (it is TermEvent.SizeChanged && it.owner == TermSizeOwner.You)
                },
            )
        }
    }
}
