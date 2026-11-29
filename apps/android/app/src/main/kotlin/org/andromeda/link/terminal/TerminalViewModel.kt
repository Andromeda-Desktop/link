package org.andromeda.link.terminal

import androidx.lifecycle.ViewModel
import androidx.lifecycle.viewModelScope
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.launch
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import org.andromeda.link.core.domain.TermSend
import org.andromeda.link.core.domain.TerminalEvent
import org.andromeda.link.core.domain.Terminals

/**
 * One desktop's Andromeda Terminal on this phone. [reduce] decides every change; this class only feeds it inputs and
 * runs its effects: sends, one reader per stream, and connect timers.
 */
class TerminalViewModel(
    private val terminals: Terminals,
    private val desktopId: String,
    /** Whether a session to the desktop is open; late heartbeats keep it open, and its ptyd connection with it. */
    connected: Flow<Boolean>,
) : ViewModel() {
    private val _state = MutableStateFlow(TerminalState())
    val state: StateFlow<TerminalState> = _state

    /** Inputs apply one at a time, in arrival order. */
    private val lock = Mutex()
    private val readers = mutableMapOf<Long, Job>()

    /** ptyd needs messages in order (Unview before View, text before Enter), so one coroutine sends them all. */
    private val outbox = Channel<TermSend>(Channel.UNLIMITED)

    init {
        viewModelScope.launch { for (send in outbox) terminals.termSend(desktopId, send) }
        viewModelScope.launch {
            terminals.terminal.filter { it.desktopId == desktopId }.collect { event ->
                when (event) {
                    is TerminalEvent.Opened -> input(TerminalInput.Opened(event.conn, event.stream))
                    is TerminalEvent.Closed -> input(TerminalInput.Closed(event.conn, event.reason))
                }
            }
        }
        viewModelScope.launch {
            connected.distinctUntilChanged().collect { up -> input(if (up) TerminalInput.LinkUp else TerminalInput.LinkDown) }
        }
    }

    fun open() = post(TerminalInput.Open)

    fun leave() = post(TerminalInput.Leave)

    fun retry() = post(TerminalInput.Retry)

    fun select(sessionId: Long) = post(TerminalInput.Select(sessionId))

    fun phoneGrid(grid: Grid?) = post(TerminalInput.PhoneGrid(grid))

    fun refit() = post(TerminalInput.Refit)

    fun close(sessionId: Long) = post(TerminalInput.Close(sessionId))

    fun undo() = post(TerminalInput.Undo)

    fun spawn(
        cols: Int,
        rows: Int,
        cwd: String,
        argv: List<String>,
        workspace: Long,
    ) = post(TerminalInput.Spawn(cols, rows, cwd, argv, workspace))

    /** Sends [send] on the live connection; typed input waits while the link resyncs (see [reduce]). */
    fun send(send: TermSend) = post(TerminalInput.Send(send))

    private fun post(input: TerminalInput) {
        viewModelScope.launch { input(input) }
    }

    private suspend fun input(input: TerminalInput) {
        val effects =
            lock.withLock {
                val (next, effects) = reduce(_state.value, input)
                _state.value = next
                effects
            }
        // A reader of a connection no longer in use stops; its late events would be ignored anyway.
        val live = (state.value.link as? Link.Opening)?.conn ?: (state.value.link as? Link.Live)?.conn
        readers.keys.filter { it != live }.forEach { readers.remove(it)?.cancel() }
        for (effect in effects) run(effect)
    }

    private fun run(effect: Effect) {
        when (effect) {
            is Effect.Send -> outbox.trySend(effect.send)
            is Effect.Collect ->
                readers[effect.conn] =
                    viewModelScope.launch {
                        while (true) {
                            val events = effect.stream.next() ?: break
                            input(TerminalInput.Events(effect.conn, events))
                        }
                    }
            is Effect.UndoTimer ->
                viewModelScope.launch {
                    delay(UNDO_MS)
                    input(TerminalInput.CloseDue(effect.token))
                }
            is Effect.Timer ->
                viewModelScope.launch {
                    delay(CONNECT_TIMEOUT_MS)
                    input(TerminalInput.TimedOut(effect.attempt))
                }
        }
    }

    override fun onCleared() {
        // Not the view model's scope, which is gone: the Unview must still reach the desktop.
        val (_, effects) = reduce(_state.value, TerminalInput.Leave)
        val sends = effects.filterIsInstance<Effect.Send>()
        if (sends.isNotEmpty()) {
            CoroutineScope(SupervisorJob() + Dispatchers.IO).launch { sends.forEach { terminals.termSend(desktopId, it.send) } }
        }
    }
}
