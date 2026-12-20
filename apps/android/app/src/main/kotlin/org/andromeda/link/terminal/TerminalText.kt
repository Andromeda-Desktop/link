package org.andromeda.link.terminal

import org.andromeda.link.core.domain.TermChatItem
import org.andromeda.link.core.domain.TermCommand
import org.andromeda.link.core.domain.TermLastCommand
import org.andromeda.link.core.domain.TermLine
import org.andromeda.link.core.domain.TermRowPrompt
import org.andromeda.link.core.domain.TermRun
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSemantic
import org.andromeda.link.core.domain.TermSession
import org.andromeda.link.core.domain.TermState
import org.andromeda.link.core.domain.TermWorkspace

/** How the phone shows a session: agents as a chat, full-screen programs as the grid, the rest as command blocks. */
enum class Kind { Agent, Shell, App }

fun kind(
    session: TermSession?,
    screen: TermScreen?,
    chat: Map<Long, TermChatItem>,
): Kind =
    when {
        chat.isNotEmpty() || session?.status?.app != null -> Kind.Agent
        screen?.alt == true -> Kind.App
        else -> Kind.Shell
    }

/** One logical line: the desktop rows it wrapped over, joined, so it reflows at phone width. */
data class Para(
    val runs: List<TermRun>,
    val prompt: TermRowPrompt,
    val command: Long?,
) {
    val text: String get() = runs.joinToString("") { it.text }.trimEnd()
}

fun paragraphs(lines: List<TermLine>): List<Para> {
    val out = mutableListOf<Para>()
    var runs = mutableListOf<TermRun>()
    var first: TermLine? = null
    for (line in lines) {
        if (first == null) first = line
        // A wrapped row fills its width, so its trailing cells are text, not padding.
        runs += if (line.wrap) line.runs else trimTrailing(line.runs)
        if (!line.wrap) {
            out += Para(runs, first.prompt, first.command)
            runs = mutableListOf()
            first = null
        }
    }
    first?.let { out += Para(runs, it.prompt, it.command) }
    return out
}

private fun trimTrailing(runs: List<TermRun>): List<TermRun> {
    val last = runs.indexOfLast { it.text.isNotBlank() }
    if (last < 0) return emptyList()
    return runs.subList(0, last) + runs[last].let { it.copy(text = it.text.trimEnd()) }
}

/** A command and what it printed; [done] is null while it runs or for output before the first prompt. */
data class Block(
    val command: String?,
    val output: List<Para>,
    val done: TermCommand?,
    /** The block that holds the shell's current prompt: the input line, not a finished command. */
    val current: Boolean,
)

/** Splits the screen at each prompt row; a prompt's typed text is the command, its exit comes from [commands]. */
fun blocks(
    screen: TermScreen,
    commands: List<TermCommand>,
): List<Block> {
    val byPrompt = commands.filter { it.prompt != null }.associateBy { it.prompt }
    val out = mutableListOf<Block>()
    var command: String? = null
    var id: Long? = null
    var output = mutableListOf<Para>()
    var started = false
    for (para in paragraphs(screen.lines)) {
        when (para.prompt) {
            TermRowPrompt.Prompt -> {
                if (started || output.isNotEmpty()) out += Block(command, output, id?.let(byPrompt::get), current = false)
                command =
                    para.runs
                        .filter { it.semantic == TermSemantic.Input }
                        .joinToString("") { it.text }
                        .trim()
                id = para.command
                output = mutableListOf()
                started = true
            }
            TermRowPrompt.Continuation -> command = listOfNotNull(command, para.text.trim()).joinToString("\n")
            TermRowPrompt.None -> output += para
        }
    }
    if (started || output.isNotEmpty()) {
        val done = id?.let(byPrompt::get)
        out += Block(command, output, done, current = started && done == null && output.isEmpty())
    }
    return out
}

/** A session needs the user when its program waits on them or its last command failed. */
fun needsYou(session: TermSession): Boolean =
    session.status?.state == TermState.Blocked || (session.command as? TermLastCommand.Done)?.let { it.exit != 0 } == true

/** The session a first table opens: the one left last while it exists, else one that needs the user, else the first. */
fun firstPick(
    sessions: List<TermSession>,
    last: Long?,
): TermSession? = sessions.firstOrNull { it.id == last } ?: sessions.firstOrNull(::needsYou) ?: sessions.firstOrNull()

/** A drawer section: sessions that need the user, one workspace, or sessions of no known workspace. */
sealed interface DrawerGroup {
    val sessions: List<TermSession>

    data class NeedsYou(
        override val sessions: List<TermSession>,
    ) : DrawerGroup

    data class Workspace(
        val workspace: TermWorkspace,
        override val sessions: List<TermSession>,
    ) : DrawerGroup

    data class Loose(
        override val sessions: List<TermSession>,
    ) : DrawerGroup
}

/** Every session in exactly one section, in table order; sections with no session are left out. */
fun drawerGroups(
    sessions: List<TermSession>,
    workspaces: List<TermWorkspace>,
): List<DrawerGroup> {
    val (needs, rest) = sessions.partition(::needsYou)
    val known = workspaces.map { it.id }.toSet()
    return buildList {
        add(DrawerGroup.NeedsYou(needs))
        workspaces.forEach { w -> add(DrawerGroup.Workspace(w, rest.filter { it.workspace == w.id })) }
        add(DrawerGroup.Loose(rest.filter { it.workspace !in known }))
    }.filter { it.sessions.isNotEmpty() }
}

/** The session's name: its program's own title, else the program, else the folder. */
fun title(session: TermSession): String =
    session.status
        ?.title
        ?.takeIf { it.isNotBlank() }
        ?: session.program.takeIf { it.isNotBlank() }
        ?: folderName(session.cwd).orEmpty()

/** The last part of a folder path, "/" for the root; null when the path is unknown. */
fun folderName(cwd: String): String? = cwd.trimEnd('/').substringAfterLast('/').ifEmpty { if (cwd.startsWith('/')) "/" else null }

/** Bytes a key chip types; Ctrl applies to the next typed letter only. */
enum class TermKey(
    val bytes: ByteArray,
) {
    Esc(byteArrayOf(0x1b)),
    Tab(byteArrayOf(0x09)),
    BackTab("\u001b[Z".toByteArray()),
    Up("\u001b[A".toByteArray()),
    Down("\u001b[B".toByteArray()),
    Right("\u001b[C".toByteArray()),
    Left("\u001b[D".toByteArray()),
    CtrlC(byteArrayOf(0x03)),
    CtrlR(byteArrayOf(0x12)),
    Colon(":".toByteArray()),
    Q("q".toByteArray()),
}

/** The chips per session kind (handoff ContextKeys); a null entry is the sticky Ctrl. */
fun keys(kind: Kind): List<TermKey?> =
    when (kind) {
        Kind.Agent -> listOf(TermKey.Esc, TermKey.BackTab, TermKey.Up, TermKey.Down, TermKey.Tab, TermKey.CtrlC)
        Kind.Shell -> listOf(TermKey.Tab, TermKey.Up, TermKey.CtrlC, TermKey.CtrlR, null, TermKey.Esc, TermKey.Left, TermKey.Right)
        Kind.App -> listOf(TermKey.Left, TermKey.Up, TermKey.Down, TermKey.Right, TermKey.Esc, TermKey.Colon, null, TermKey.Q)
    }

/** The bytes typing [text] sends, with Ctrl held for its first letter when [ctrl]; Enter is a carriage return. */
fun typed(
    text: String,
    ctrl: Boolean,
): ByteArray {
    if (!ctrl || text.isEmpty()) return text.replace('\n', '\r').toByteArray()
    val c = text[0].uppercaseChar()
    val head = if (c in '@'..'_') byteArrayOf((c.code - 0x40).toByte()) else text.substring(0, 1).toByteArray()
    return head + text.substring(1).replace('\n', '\r').toByteArray()
}

/** One find match: the list row, the text part in that row, and the match's first character in that part. */
data class FindHit(
    val row: Int,
    val part: Int,
    val at: Int,
)

/** Every match of [query] in [rows] (each row a list of text parts), in display order; no overlaps, case ignored. */
fun findHits(
    rows: List<List<String>>,
    query: String,
): List<FindHit> {
    if (query.isEmpty()) return emptyList()
    val out = mutableListOf<FindHit>()
    rows.forEachIndexed { row, parts ->
        parts.forEachIndexed { part, text ->
            var at = text.indexOf(query, ignoreCase = true)
            while (at >= 0) {
                out += FindHit(row, part, at)
                at = text.indexOf(query, at + query.length, ignoreCase = true)
            }
        }
    }
    return out
}

/** What find searches in each command block: the command line ("$ cmd"), then each output paragraph. */
fun blockTexts(blocks: List<Block>): List<List<String>> =
    blocks.map { b -> listOfNotNull(b.command?.let { "$ $it" }) + b.output.map { p -> p.runs.joinToString("") { it.text } } }
