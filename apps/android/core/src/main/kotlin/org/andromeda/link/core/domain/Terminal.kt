package org.andromeda.link.core.domain

import kotlinx.coroutines.flow.SharedFlow

/** Desktops' Andromeda Terminal for this phone: what a terminal screen needs of the repository. */
interface Terminals {
    /** Each desktop's ptyd connections opening and ending. */
    val terminal: SharedFlow<TerminalEvent>

    /** Sends one message to the desktop's andromeda-ptyd; [TermSend.Hello] opens a new connection. */
    suspend fun termSend(
        desktopId: String,
        send: TermSend,
    ): Result<Unit>
}

sealed interface TerminalEvent {
    val desktopId: String

    /** The desktop opened ptyd connection [conn] after a [TermSend.Hello]; it replaces any older one. */
    class Opened(
        override val desktopId: String,
        val conn: Long,
        val stream: TerminalStream,
    ) : TerminalEvent

    /** Connection [conn] ended. */
    data class Closed(
        override val desktopId: String,
        val conn: Long,
        val reason: TermEnd,
    ) : TerminalEvent
}

interface TerminalStream {
    /** The next events, at least one; null once the stream ended, after which [TerminalEvent.Closed] follows. */
    suspend fun next(): List<TermEvent>?
}

enum class TermEnd {
    /** The desktop has no Andromeda Terminal running. */
    Unavailable,
    Ended,

    /** The desktop took back the terminal permission. */
    Revoked,
}

/** What the phone sends to ptyd (desktop apps/terminal/ptyd/PROTOCOL.md has each meaning). */
sealed interface TermSend {
    data object Hello : TermSend

    data object Watch : TermSend

    data class View(
        val sessionId: Long,
    ) : TermSend

    data class Unview(
        val sessionId: Long,
    ) : TermSend

    class Input(
        val sessionId: Long,
        val bytes: ByteArray,
    ) : TermSend

    data class History(
        val sessionId: Long,
        val from: Long,
        val count: Int,
    ) : TermSend

    /** [key] is a libghostty `GhosttyKey` (W3C code numbering), [mods] its mods bits; [action] 0 release, 1 press, 2 repeat. */
    data class Key(
        val sessionId: Long,
        val key: Int,
        val mods: Int,
        val action: Int,
        val text: String,
    ) : TermSend

    class Paste(
        val sessionId: Long,
        val text: ByteArray,
        val force: Boolean,
    ) : TermSend

    data class SpawnView(
        val req: Int,
        val cols: Int,
        val rows: Int,
        val cwd: String,
        val argv: List<String>,
        /** 0: none. */
        val workspace: Long,
    ) : TermSend

    data class Close(
        val sessionId: Long,
    ) : TermSend

    data class AnswerAsk(
        val sessionId: Long,
        val n: Long,
        val choice: Int,
    ) : TermSend

    /** Phone layout: the session takes this grid until the desktop window acts or [ReleaseSize]. */
    data class TakeSize(
        val sessionId: Long,
        val cols: Int,
        val rows: Int,
    ) : TermSend

    data class ReleaseSize(
        val sessionId: Long,
    ) : TermSend
}

/** Who sets a session's size, as this phone sees it; [Viewer] is another phone. */
enum class TermSizeOwner { Window, You, Viewer }

sealed interface TermColor {
    data object Default : TermColor

    data class Palette(
        val index: Int,
    ) : TermColor

    data class Rgb(
        val argb: Int,
    ) : TermColor
}

enum class TermSemantic { Output, Input, Prompt }

enum class TermRowPrompt { None, Prompt, Continuation }

/** Cells that share a style; with [wide] each character takes two cells. [flags] holds the TERM_* bits. */
data class TermRun(
    val fg: TermColor,
    val bg: TermColor,
    val flags: Int,
    val wide: Boolean,
    val semantic: TermSemantic,
    val text: String,
)

/** One row: runs from column 0; [wrap] when its text goes on in the next row; [command] names a [TermCommand.prompt]. */
data class TermLine(
    val wrap: Boolean,
    val prompt: TermRowPrompt,
    val runs: List<TermRun>,
    val command: Long?,
)

data class TermCursor(
    val x: Int,
    val y: Int,
    val visible: Boolean,
)

/** A session's whole screen; [alt] when a full-screen program draws it. */
data class TermScreen(
    val cols: Int,
    val rows: Int,
    val cursor: TermCursor,
    val title: String,
    val alt: Boolean,
    val lines: List<TermLine>,
)

data class TermWorkspace(
    val id: Long,
    val name: String,
    val root: String,
    val symbol: String,
)

sealed interface TermLastCommand {
    data object None : TermLastCommand

    data object Running : TermLastCommand

    data class Done(
        val exit: Int,
    ) : TermLastCommand
}

/** A program's OSC 7501 state. */
enum class TermState { Idle, Working, Blocked, Done, Error }

data class TermStatus(
    val state: TermState,
    val app: String?,
    val title: String?,
    val msg: String?,
)

/** [program] is the foreground process name, empty until seen; [attached] when a desktop window shows the session. */
data class TermSession(
    val id: Long,
    val workspace: Long,
    val attached: Boolean,
    val program: String,
    val cwd: String,
    val command: TermLastCommand,
    val status: TermStatus?,
)

data class TermCommand(
    val n: Long,
    val prompt: Long?,
    val exit: Int,
    val durationMs: Long,
)

enum class TermToolState { Running, Ok, Failed }

sealed interface TermAskState {
    data object Open : TermAskState

    data class Answered(
        val choice: Int,
    ) : TermAskState

    /** Answered in the terminal, cancelled, timed out, or the session ended. */
    data object Elsewhere : TermAskState
}

sealed interface TermChatBody {
    data class User(
        val text: String,
    ) : TermChatBody

    data class Text(
        val text: String,
        val done: Boolean,
    ) : TermChatBody

    data class Tool(
        val tool: String,
        val obj: String,
        val state: TermToolState,
        val durationMs: Long,
    ) : TermChatBody

    data class Ask(
        val tool: String,
        val obj: String,
        val detail: String,
        val choices: List<String>,
        val state: TermAskState,
    ) : TermChatBody

    data object TurnEnd : TermChatBody
}

/** A chat item; one with a number the app has replaces it. */
data class TermChatItem(
    val n: Long,
    val body: TermChatBody,
)

/** One event of a ptyd connection. */
sealed interface TermEvent {
    data class Ready(
        val version: Int,
    ) : TermEvent

    /** The desktop's ptyd speaks [min] to [version]; this app speaks [phone]. */
    data class Mismatch(
        val version: Int,
        val min: Int,
        val phone: Int,
    ) : TermEvent

    /** The whole table; drop one with an older [seq]. */
    data class Workspaces(
        val seq: Long,
        val workspaces: List<TermWorkspace>,
        val sessions: List<TermSession>,
    ) : TermEvent

    data class Viewing(
        val sessionId: Long,
        val owner: TermSizeOwner,
    ) : TermEvent

    data class SizeChanged(
        val sessionId: Long,
        val cols: Int,
        val rows: Int,
        val owner: TermSizeOwner,
    ) : TermEvent

    data class ViewFailed(
        val sessionId: Long,
    ) : TermEvent

    data class Screen(
        val sessionId: Long,
        val screen: TermScreen,
    ) : TermEvent

    data class InputDropped(
        val sessionId: Long,
    ) : TermEvent

    /** [status] is the raw wait status. */
    data class Exited(
        val sessionId: Long,
        val status: Int,
    ) : TermEvent

    data class SpawnedView(
        val req: Int,
        val sessionId: Long,
    ) : TermEvent

    data class SpawnFailed(
        val req: Int,
        val message: String,
    ) : TermEvent

    data class History(
        val sessionId: Long,
        val from: Long,
        val total: Long,
        val lines: List<TermLine>,
    ) : TermEvent

    data class PasteUnsafe(
        val sessionId: Long,
    ) : TermEvent

    data class CommandDone(
        val sessionId: Long,
        val exit: Int,
        val durationMs: Long,
    ) : TermEvent

    data class Commands(
        val sessionId: Long,
        val list: List<TermCommand>,
    ) : TermEvent

    data class Chat(
        val sessionId: Long,
        val items: List<TermChatItem>,
    ) : TermEvent
}

const val TERM_BOLD = 1
const val TERM_ITALIC = 2
const val TERM_FAINT = 4
const val TERM_INVERSE = 16
const val TERM_INVISIBLE = 32
const val TERM_STRIKETHROUGH = 64

/** The underline style in a run's flags: 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed. */
fun termUnderline(flags: Int) = (flags shr 8) and 7
