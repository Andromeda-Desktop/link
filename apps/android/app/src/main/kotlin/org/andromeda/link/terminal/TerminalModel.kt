package org.andromeda.link.terminal

import org.andromeda.link.core.domain.TermChatItem
import org.andromeda.link.core.domain.TermCommand
import org.andromeda.link.core.domain.TermEnd
import org.andromeda.link.core.domain.TermEvent
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSend
import org.andromeda.link.core.domain.TermSession
import org.andromeda.link.core.domain.TermSizeOwner
import org.andromeda.link.core.domain.TermWorkspace
import org.andromeda.link.core.domain.TerminalStream

/** One desktop's ptyd connection as the phone sees it. */
sealed interface Link {
    /** The screen is not open. */
    data object Off : Link

    /** The phone link to the desktop is down; a link up connects again. */
    data object Offline : Link

    /** A `Hello` went out as try [attempt]; the desktop answers with a stream or a close. */
    data class Connecting(
        val attempt: Int,
    ) : Link

    /** Stream [conn] is open; ptyd's `Version` comes next. */
    data class Opening(
        val conn: Long,
        val attempt: Int,
    ) : Link

    data class Live(
        val conn: Long,
    ) : Link

    /** The desktop's ptyd speaks no version this app does; only leaving ends it. */
    data class Mismatch(
        val version: Int,
        val min: Int,
        val phone: Int,
    ) : Link

    /** It ended for [reason]; [TerminalInput.Retry] connects again. */
    data class Closed(
        val reason: TermEnd,
    ) : Link
}

/** The selected session's view. */
sealed interface View {
    data object None : View

    data object Waiting : View

    data object Live : View

    data object Failed : View

    data class Exited(
        val status: Int,
    ) : View
}

/** A grid in cells. */
data class Grid(
    val cols: Int,
    val rows: Int,
)

/** Phone layout: whether the selected session runs at the phone's grid. */
sealed interface PhoneSize {
    /** The desktop window sets the size. */
    data object Off : PhoneSize

    /** A `TakeSize` for [grid] went out; ptyd's `SizeChanged` (owner You) confirms it. */
    data class Asking(
        val grid: Grid,
    ) : PhoneSize

    data class Holding(
        val grid: Grid,
    ) : PhoneSize

    /** The desktop took the size back; the phone asks again only on [TerminalInput.Refit]. */
    data object Lost : PhoneSize
}

/** A Close the user asked for that has not gone out yet. */
sealed interface Closing {
    val sessionId: Long

    /** The undo window runs; [token] matches its timer. */
    data class Undoable(
        override val sessionId: Long,
        val token: Int,
    ) : Closing

    /** The window ended while the link was down; the Close goes out at the next Ready. */
    data class Due(
        override val sessionId: Long,
    ) : Closing
}

data class TerminalState(
    val link: Link = Link.Off,
    val workspaces: List<TermWorkspace> = emptyList(),
    val sessions: List<TermSession> = emptyList(),
    val seq: Long = -1,
    val selected: Long? = null,
    val view: View = View.None,
    /** The selected session's last screen; it stays (dimmed) while the link reconnects. */
    val screen: TermScreen? = null,
    /** The selected session's chat by item number. */
    val chat: Map<Long, TermChatItem> = emptyMap(),
    val commands: List<TermCommand> = emptyList(),
    /** The `SpawnView` request in flight. */
    val spawning: Int? = null,
    val nextReq: Int = 1,
    val spawnError: String? = null,
    /**
     * `Hello`s sent since a connection last proved it works (a table while nothing is selected, or the selected
     * session's view); the link gives up after [MAX_ATTEMPTS]. A holder that drops each connection after `Ready` so
     * ends at Closed, not in a reconnect loop.
     */
    val attempts: Int = 0,
    /** The newest connection number this link session showed; a `Hello`'s answer is newer. */
    val seen: Long = 0,
    /** The phone's grid while the grid shows in Phone layout; null otherwise. */
    val wanted: Grid? = null,
    val size: PhoneSize = PhoneSize.Off,
    /**
     * Input typed for the selected session while the link resyncs, oldest first; it goes out after the session's next
     * `Viewing`. Only for the selected session, and only while the link can still come back.
     */
    val held: List<TermSend.Input> = emptyList(),
    /** The session open when the user last left; the next visit opens it again while it exists. */
    val last: Long? = null,
    val closing: Closing? = null,
)

sealed interface TerminalInput {
    data object Open : TerminalInput

    data object Leave : TerminalInput

    data object LinkUp : TerminalInput

    data object LinkDown : TerminalInput

    data object Retry : TerminalInput

    data class TimedOut(
        val attempt: Int,
    ) : TerminalInput

    class Opened(
        val conn: Long,
        val stream: TerminalStream,
    ) : TerminalInput

    data class Closed(
        val conn: Long,
        val reason: TermEnd,
    ) : TerminalInput

    data class Events(
        val conn: Long,
        val events: List<TermEvent>,
    ) : TerminalInput

    data class Select(
        val sessionId: Long,
    ) : TerminalInput

    data class PhoneGrid(
        val grid: Grid?,
    ) : TerminalInput

    data object Refit : TerminalInput

    data class Send(
        val send: TermSend,
    ) : TerminalInput

    /** Close a session after the undo window. */
    data class Close(
        val sessionId: Long,
    ) : TerminalInput

    data object Undo : TerminalInput

    data class CloseDue(
        val token: Int,
    ) : TerminalInput

    data class Spawn(
        val cols: Int,
        val rows: Int,
        val cwd: String,
        val argv: List<String>,
        val workspace: Long,
    ) : TerminalInput
}

sealed interface Effect {
    data class Send(
        val send: TermSend,
    ) : Effect

    /** Read [stream] and feed its events back as [TerminalInput.Events] for [conn]. */
    class Collect(
        val conn: Long,
        val stream: TerminalStream,
    ) : Effect

    /** Feed [TerminalInput.CloseDue] for [token] after [UNDO_MS]. */
    data class UndoTimer(
        val token: Int,
    ) : Effect

    /** Feed [TerminalInput.TimedOut] for [attempt] after [CONNECT_TIMEOUT_MS]. */
    data class Timer(
        val attempt: Int,
    ) : Effect
}

const val MAX_ATTEMPTS = 3

/** Typed input the phone holds while the link resyncs; more is refused, as the composer is a line, not a paste. */
const val MAX_HELD_BYTES = 4096
const val CONNECT_TIMEOUT_MS = 10_000L

/** How long a Close can be undone (FLOW.md: undo snackbar 5 s). */
const val UNDO_MS = 5_000L

/** The one place the terminal state changes: the next state and what to do. No I/O. */
fun reduce(
    state: TerminalState,
    input: TerminalInput,
): Pair<TerminalState, List<Effect>> {
    val (next, effects) = step(state, input)
    val (synced, more) = syncSize(syncHeld(next))
    return synced to effects + more
}

/** Held input survives only for the selected session, on a link that can come back to a view that still works. */
private fun syncHeld(state: TerminalState): TerminalState {
    if (state.held.isEmpty()) return state
    val linkKeeps =
        when (state.link) {
            Link.Offline, is Link.Connecting, is Link.Opening, is Link.Live -> true
            Link.Off, is Link.Mismatch, is Link.Closed -> false
        }
    val viewKeeps =
        when (state.view) {
            View.None, View.Waiting, View.Live -> true
            View.Failed, is View.Exited -> false
        }
    val keep = if (linkKeeps && viewKeeps) state.held.filter { it.sessionId == state.selected } else emptyList()
    return state.copy(held = keep)
}

/**
 * Phone layout's one rule: a selected, viewed session on a live link runs at [TerminalState.wanted] unless the
 * desktop took the size back. ptyd returns the size itself when the phone stops viewing.
 */
private fun syncSize(state: TerminalState): Pair<TerminalState, List<Effect>> {
    val id = state.selected
    val viewed = state.link is Link.Live && (state.view == View.Waiting || state.view == View.Live)
    val wanted = state.wanted
    return when (val size = state.size) {
        PhoneSize.Off ->
            if (id != null && viewed && wanted != null) {
                state.copy(size = PhoneSize.Asking(wanted)) to listOf(Effect.Send(TermSend.TakeSize(id, wanted.cols, wanted.rows)))
            } else {
                state to emptyList()
            }
        is PhoneSize.Asking -> follow(state, id.takeIf { viewed }, size.grid, wanted) { PhoneSize.Asking(it) }
        is PhoneSize.Holding -> follow(state, id.takeIf { viewed }, size.grid, wanted) { PhoneSize.Holding(it) }
        PhoneSize.Lost -> (if (wanted == null) state.copy(size = PhoneSize.Off) else state) to emptyList()
    }
}

/** An asked or held size follows [wanted]: a new grid asks again, none gives the size back. [id] is null when not viewed. */
private fun follow(
    state: TerminalState,
    id: Long?,
    asked: Grid,
    wanted: Grid?,
    same: (Grid) -> PhoneSize,
): Pair<TerminalState, List<Effect>> =
    when {
        id == null -> state.copy(size = PhoneSize.Off) to emptyList()
        wanted == null -> state.copy(size = PhoneSize.Off) to listOf(Effect.Send(TermSend.ReleaseSize(id)))
        wanted != asked -> state.copy(size = same(wanted)) to listOf(Effect.Send(TermSend.TakeSize(id, wanted.cols, wanted.rows)))
        else -> state to emptyList()
    }

/** A size owner the phone heard for its selected session. */
private fun onOwner(
    state: TerminalState,
    owner: TermSizeOwner,
): TerminalState =
    when (val size = state.size) {
        is PhoneSize.Asking -> if (owner == TermSizeOwner.You) state.copy(size = PhoneSize.Holding(size.grid)) else state
        is PhoneSize.Holding -> if (owner == TermSizeOwner.You) state else state.copy(size = PhoneSize.Lost)
        PhoneSize.Off, PhoneSize.Lost -> state
    }

private fun step(
    state: TerminalState,
    input: TerminalInput,
): Pair<TerminalState, List<Effect>> =
    when (input) {
        TerminalInput.Open -> if (state.link == Link.Off) connect(state.copy(attempts = 0)) else state to emptyList()
        TerminalInput.Leave -> {
            val unview = state.selected?.takeIf { state.link is Link.Live }?.let { listOf(Effect.Send(TermSend.Unview(it))) }
            // Leaving ends the undo window: the Close goes out now, or at the next visit's Ready.
            val (closed, close) = state.closing?.let { closeNow(state, it.sessionId) } ?: (state to emptyList())
            TerminalState(seen = state.seen, wanted = state.wanted, last = state.selected ?: state.last, closing = closed.closing) to
                unview.orEmpty() + close
        }
        TerminalInput.LinkUp -> if (state.link == Link.Offline) connect(state.copy(attempts = 0)) else state to emptyList()
        // A new link session numbers connections from 1 again, so the newest number seen resets in every state.
        TerminalInput.LinkDown ->
            when (state.link) {
                Link.Off, is Link.Mismatch -> state.copy(seen = 0) to emptyList()
                Link.Offline, is Link.Connecting, is Link.Opening, is Link.Live, is Link.Closed ->
                    state.copy(link = Link.Offline, seen = 0) to emptyList()
            }
        TerminalInput.Retry -> if (state.link is Link.Closed) connect(state.copy(attempts = 0)) else state to emptyList()
        is TerminalInput.TimedOut ->
            when (val link = state.link) {
                is Link.Connecting -> if (link.attempt == input.attempt) retry(state, TermEnd.Unavailable) else state to emptyList()
                is Link.Opening -> if (link.attempt == input.attempt) retry(state, TermEnd.Ended) else state to emptyList()
                Link.Off, Link.Offline, is Link.Live, is Link.Mismatch, is Link.Closed -> state to emptyList()
            }
        is TerminalInput.Opened ->
            when (val link = state.link) {
                is Link.Connecting ->
                    if (input.conn > state.seen) {
                        state.copy(link = Link.Opening(input.conn, link.attempt), seq = -1, seen = input.conn) to
                            listOf(Effect.Collect(input.conn, input.stream), Effect.Timer(link.attempt))
                    } else {
                        state to emptyList()
                    }
                Link.Off, Link.Offline, is Link.Opening, is Link.Live, is Link.Mismatch, is Link.Closed ->
                    state.copy(seen = maxOf(state.seen, input.conn)) to emptyList()
            }
        is TerminalInput.Closed -> {
            val answer = state.link is Link.Connecting && input.conn > state.seen
            val next = state.copy(seen = maxOf(state.seen, input.conn))
            if (answer || conn(state) == input.conn) {
                when (input.reason) {
                    TermEnd.Ended -> retry(next, TermEnd.Ended)
                    TermEnd.Unavailable, TermEnd.Revoked -> next.copy(link = Link.Closed(input.reason), spawning = null) to emptyList()
                }
            } else {
                next to emptyList()
            }
        }
        is TerminalInput.Events ->
            if (conn(state) == input.conn) {
                input.events.fold(state to emptyList()) { (s, effects), event ->
                    val (next, more) = onEvent(s, event)
                    next to effects + more
                }
            } else {
                state to emptyList()
            }
        is TerminalInput.Select -> select(state, input.sessionId)
        is TerminalInput.PhoneGrid -> state.copy(wanted = input.grid) to emptyList()
        TerminalInput.Refit -> (if (state.size == PhoneSize.Lost) state.copy(size = PhoneSize.Off) else state) to emptyList()
        is TerminalInput.Send -> send(state, input.send)
        is TerminalInput.Close -> {
            // A second Close ends the first one's window.
            val (s, close) = state.closing?.let { closeNow(state, it.sessionId) } ?: (state to emptyList())
            val token = s.nextReq
            s.copy(closing = Closing.Undoable(input.sessionId, token), nextReq = token + 1) to close + Effect.UndoTimer(token)
        }
        TerminalInput.Undo ->
            when (state.closing) {
                is Closing.Undoable -> state.copy(closing = null) to emptyList()
                is Closing.Due, null -> state to emptyList()
            }
        is TerminalInput.CloseDue ->
            when (val closing = state.closing) {
                is Closing.Undoable -> if (closing.token == input.token) closeNow(state, closing.sessionId) else state to emptyList()
                is Closing.Due, null -> state to emptyList()
            }
        is TerminalInput.Spawn ->
            if (state.link is Link.Live && state.spawning == null) {
                val req = state.nextReq
                state.copy(spawning = req, nextReq = req + 1, spawnError = null) to
                    listOf(Effect.Send(TermSend.SpawnView(req, input.cols, input.rows, input.cwd, input.argv, input.workspace)))
            } else {
                state to emptyList()
            }
    }

/** A send goes out on a live link with nothing held before it; typed input waits while the link resyncs. */
private fun send(
    state: TerminalState,
    send: TermSend,
): Pair<TerminalState, List<Effect>> {
    val resyncing =
        when (state.link) {
            Link.Offline, is Link.Connecting, is Link.Opening -> true
            is Link.Live -> state.held.isNotEmpty()
            Link.Off, is Link.Mismatch, is Link.Closed -> false
        }
    return when {
        state.link is Link.Live && !resyncing -> state to listOf(Effect.Send(send))
        resyncing &&
            send is TermSend.Input &&
            send.sessionId == state.selected &&
            state.held.sumOf { it.bytes.size } + send.bytes.size <= MAX_HELD_BYTES ->
            state.copy(held = state.held + send) to emptyList()
        else -> state to emptyList()
    }
}

/** The Close goes out on a live link; otherwise it waits for the next Ready. */
private fun closeNow(
    state: TerminalState,
    sessionId: Long,
): Pair<TerminalState, List<Effect>> =
    if (state.link is Link.Live) {
        state.copy(closing = null) to listOf(Effect.Send(TermSend.Close(sessionId)))
    } else {
        state.copy(closing = Closing.Due(sessionId)) to emptyList()
    }

private fun conn(state: TerminalState) =
    when (val link = state.link) {
        is Link.Opening -> link.conn
        is Link.Live -> link.conn
        Link.Off, Link.Offline, is Link.Connecting, is Link.Mismatch, is Link.Closed -> null
    }

private fun connect(state: TerminalState): Pair<TerminalState, List<Effect>> {
    val attempt = state.attempts + 1
    return state.copy(link = Link.Connecting(attempt), attempts = attempt, spawning = null) to
        listOf(Effect.Send(TermSend.Hello), Effect.Timer(attempt))
}

private fun retry(
    state: TerminalState,
    reason: TermEnd,
) = if (state.attempts < MAX_ATTEMPTS) connect(state) else state.copy(link = Link.Closed(reason), spawning = null) to emptyList()

private fun select(
    state: TerminalState,
    id: Long,
): Pair<TerminalState, List<Effect>> {
    if (state.selected == id) return state to emptyList()
    // The Unview gives the old session's size back; the new one starts at the desktop's size.
    val next =
        state.copy(selected = id, view = View.Waiting, screen = null, chat = emptyMap(), commands = emptyList(), size = PhoneSize.Off)
    if (state.link !is Link.Live) return next to emptyList()
    val unview = state.selected?.let { Effect.Send(TermSend.Unview(it)) }
    return next to listOfNotNull(unview, Effect.Send(TermSend.View(id)))
}

private fun onEvent(
    state: TerminalState,
    event: TermEvent,
): Pair<TerminalState, List<Effect>> =
    when (event) {
        is TermEvent.Ready -> {
            val view = state.selected?.let { Effect.Send(TermSend.View(it)) }
            // A new connection views afresh: the old one's size went back with it.
            val size = if (state.size == PhoneSize.Lost) PhoneSize.Lost else PhoneSize.Off
            val due = (state.closing as? Closing.Due)?.let { Effect.Send(TermSend.Close(it.sessionId)) }
            val closing = if (due != null) null else state.closing
            state.copy(
                link = Link.Live(conn(state) ?: 0),
                view = if (view != null) View.Waiting else View.None,
                size = size,
                closing = closing,
            ) to listOfNotNull(Effect.Send(TermSend.Watch), view, due)
        }
        is TermEvent.Mismatch -> state.copy(link = Link.Mismatch(event.version, event.min, event.phone)) to emptyList()
        is TermEvent.Workspaces ->
            if (event.seq > state.seq) {
                val attempts = if (state.selected == null) 0 else state.attempts
                state.copy(seq = event.seq, workspaces = event.workspaces, sessions = event.sessions, attempts = attempts) to emptyList()
            } else {
                state to emptyList()
            }
        is TermEvent.Viewing ->
            if (event.sessionId == state.selected && state.link is Link.Live) {
                onOwner(state.copy(view = View.Waiting, attempts = 0, held = emptyList()), event.owner) to
                    state.held.map { Effect.Send(it) }
            } else if (event.sessionId == state.selected) {
                // Before Ready: Ready views the session again, and that Viewing sends what is held.
                onOwner(state.copy(view = View.Waiting, attempts = 0), event.owner) to emptyList()
            } else {
                state to emptyList()
            }
        is TermEvent.SizeChanged -> mine(state, event.sessionId) { onOwner(it, event.owner) }
        is TermEvent.ViewFailed -> mine(state, event.sessionId) { it.copy(view = View.Failed) }
        is TermEvent.Screen -> mine(state, event.sessionId) { it.copy(view = View.Live, screen = event.screen, attempts = 0) }
        is TermEvent.Exited -> mine(state, event.sessionId) { it.copy(view = View.Exited(event.status)) }
        is TermEvent.Chat ->
            mine(state, event.sessionId) { s -> s.copy(chat = s.chat + event.items.associateBy { it.n }) }
        is TermEvent.Commands -> mine(state, event.sessionId) { it.copy(commands = (it.commands + event.list).takeLast(MAX_COMMANDS)) }
        is TermEvent.SpawnedView ->
            if (event.req == state.spawning) {
                val (next, effects) = select(state.copy(spawning = null), event.sessionId)
                // SpawnView already views the new session; only the old one needs an Unview.
                next to effects.filterNot { it == Effect.Send(TermSend.View(event.sessionId)) }
            } else {
                state to emptyList()
            }
        is TermEvent.SpawnFailed ->
            if (event.req ==
                state.spawning
            ) {
                state.copy(spawning = null, spawnError = event.message) to emptyList()
            } else {
                state to emptyList()
            }
        is TermEvent.History, is TermEvent.InputDropped, is TermEvent.PasteUnsafe, is TermEvent.CommandDone -> state to emptyList()
    }

private inline fun mine(
    state: TerminalState,
    id: Long,
    change: (TerminalState) -> TerminalState,
): Pair<TerminalState, List<Effect>> = (if (state.selected == id) change(state) else state) to emptyList()

/** Ended commands the phone keeps for the selected session. */
const val MAX_COMMANDS = 100
