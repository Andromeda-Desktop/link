package org.andromeda.link.core.data

import org.andromeda.link.core.domain.TermAskState
import org.andromeda.link.core.domain.TermChatBody
import org.andromeda.link.core.domain.TermChatItem
import org.andromeda.link.core.domain.TermColor
import org.andromeda.link.core.domain.TermCommand
import org.andromeda.link.core.domain.TermCursor
import org.andromeda.link.core.domain.TermEnd
import org.andromeda.link.core.domain.TermEvent
import org.andromeda.link.core.domain.TermLastCommand
import org.andromeda.link.core.domain.TermLine
import org.andromeda.link.core.domain.TermRowPrompt
import org.andromeda.link.core.domain.TermRun
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSemantic
import org.andromeda.link.core.domain.TermSend
import org.andromeda.link.core.domain.TermSession
import org.andromeda.link.core.domain.TermSizeOwner
import org.andromeda.link.core.domain.TermState
import org.andromeda.link.core.domain.TermStatus
import org.andromeda.link.core.domain.TermToolState
import org.andromeda.link.core.domain.TermWorkspace
import org.andromeda.link.core.domain.TerminalStream
import org.andromeda.link.ffi.Terminal
import org.andromeda.link.ffi.TermAskState as FfiAskState
import org.andromeda.link.ffi.TermChatBody as FfiChatBody
import org.andromeda.link.ffi.TermColor as FfiColor
import org.andromeda.link.ffi.TermEnd as FfiEnd
import org.andromeda.link.ffi.TermEvent as FfiEvent
import org.andromeda.link.ffi.TermLastCommand as FfiLastCommand
import org.andromeda.link.ffi.TermLine as FfiLine
import org.andromeda.link.ffi.TermRowPrompt as FfiRowPrompt
import org.andromeda.link.ffi.TermRunKind as FfiRunKind
import org.andromeda.link.ffi.TermScreen as FfiScreen
import org.andromeda.link.ffi.TermSemantic as FfiSemantic
import org.andromeda.link.ffi.TermSend as FfiSend
import org.andromeda.link.ffi.TermSession as FfiSession
import org.andromeda.link.ffi.TermSizeOwner as FfiSizeOwner
import org.andromeda.link.ffi.TermState as FfiState
import org.andromeda.link.ffi.TermToolState as FfiToolState

internal class FfiTerminal(
    private val terminal: Terminal,
) : TerminalStream {
    override suspend fun next(): List<TermEvent>? = terminal.next()?.mapNotNull { it.domain() }
}

internal fun FfiEnd.domain() =
    when (this) {
        FfiEnd.UNAVAILABLE -> TermEnd.Unavailable
        FfiEnd.ENDED -> TermEnd.Ended
        FfiEnd.REVOKED -> TermEnd.Revoked
    }

internal fun TermSend.ffi(): FfiSend =
    when (this) {
        TermSend.Hello -> FfiSend.Hello
        TermSend.Watch -> FfiSend.Watch
        is TermSend.View -> FfiSend.View(sessionId.toULong())
        is TermSend.Unview -> FfiSend.Unview(sessionId.toULong())
        is TermSend.Input -> FfiSend.Input(sessionId.toULong(), bytes)
        is TermSend.History -> FfiSend.History(sessionId.toULong(), from.toULong(), count.toUInt())
        is TermSend.Key -> FfiSend.Key(sessionId.toULong(), key.toUShort(), mods.toUShort(), action.toUByte(), text)
        is TermSend.Paste -> FfiSend.Paste(sessionId.toULong(), text, force)
        is TermSend.SpawnView ->
            FfiSend.SpawnView(req.toUInt(), cols.toUShort(), rows.toUShort(), cwd, argv, emptyList(), workspace.toULong())
        is TermSend.Close -> FfiSend.Close(sessionId.toULong())
        is TermSend.AnswerAsk -> FfiSend.AnswerAsk(sessionId.toULong(), n.toULong(), choice.toUInt())
        is TermSend.TakeSize -> FfiSend.TakeSize(sessionId.toULong(), cols.toUShort(), rows.toUShort())
        is TermSend.ReleaseSize -> FfiSend.ReleaseSize(sessionId.toULong())
    }

private fun FfiEvent.domain(): TermEvent? =
    when (this) {
        is FfiEvent.Ready -> TermEvent.Ready(version.toInt())
        is FfiEvent.Mismatch -> TermEvent.Mismatch(version.toInt(), min.toInt(), phone.toInt())
        is FfiEvent.Workspaces ->
            TermEvent.Workspaces(
                seq.toLong(),
                workspaces.map { TermWorkspace(it.id.toLong(), it.name, it.root, it.symbol) },
                sessions.map { it.domain() },
            )
        is FfiEvent.Viewing -> TermEvent.Viewing(sessionId.toLong(), owner.domain())
        is FfiEvent.ViewFailed -> TermEvent.ViewFailed(sessionId.toLong())
        is FfiEvent.Screen -> TermEvent.Screen(sessionId.toLong(), screen.domain())
        is FfiEvent.SizeChanged -> TermEvent.SizeChanged(sessionId.toLong(), cols.toInt(), rows.toInt(), owner.domain())
        is FfiEvent.InputDropped -> TermEvent.InputDropped(sessionId.toLong())
        is FfiEvent.Exited -> TermEvent.Exited(sessionId.toLong(), status)
        is FfiEvent.SpawnedView -> TermEvent.SpawnedView(req.toInt(), sessionId.toLong())
        is FfiEvent.SpawnFailed -> TermEvent.SpawnFailed(req.toInt(), message)
        is FfiEvent.History -> TermEvent.History(sessionId.toLong(), from.toLong(), total.toLong(), lines.map { it.domain() })
        is FfiEvent.PasteUnsafe -> TermEvent.PasteUnsafe(sessionId.toLong())
        is FfiEvent.CommandDone -> TermEvent.CommandDone(sessionId.toLong(), exit, durationMs.toLong())
        is FfiEvent.Commands ->
            TermEvent.Commands(
                sessionId.toLong(),
                list.map { TermCommand(it.n.toLong(), it.prompt?.toLong(), it.exit, it.durationMs.toLong()) },
            )
        is FfiEvent.Chat -> TermEvent.Chat(sessionId.toLong(), items.map { TermChatItem(it.n.toLong(), it.body.domain()) })
    }

private fun FfiSession.domain() =
    TermSession(
        id = id.toLong(),
        workspace = workspace.toLong(),
        attached = attached,
        program = program,
        cwd = cwd,
        command =
            when (val last = command) {
                FfiLastCommand.None -> TermLastCommand.None
                FfiLastCommand.Running -> TermLastCommand.Running
                is FfiLastCommand.Done -> TermLastCommand.Done(last.exit)
            },
        status =
            status?.let {
                TermStatus(
                    state =
                        when (it.state) {
                            FfiState.Idle -> TermState.Idle
                            is FfiState.Working -> TermState.Working
                            is FfiState.Blocked -> TermState.Blocked
                            FfiState.Done -> TermState.Done
                            FfiState.Error -> TermState.Error
                        },
                    app = it.app,
                    title = it.title,
                    msg = it.msg,
                )
            },
    )

private fun FfiScreen.domain() =
    TermScreen(
        cols = cols.toInt(),
        rows = rows.toInt(),
        cursor = TermCursor(cursor.x.toInt(), cursor.y.toInt(), cursor.visible),
        title = title,
        alt = alt,
        lines = lines.map { it.domain() },
    )

private fun FfiLine.domain() =
    TermLine(
        wrap = wrap,
        prompt =
            when (prompt) {
                FfiRowPrompt.NONE -> TermRowPrompt.None
                FfiRowPrompt.PROMPT -> TermRowPrompt.Prompt
                FfiRowPrompt.CONTINUATION -> TermRowPrompt.Continuation
            },
        runs =
            runs.map { run ->
                TermRun(
                    fg = run.fg.domain(),
                    bg = run.bg.domain(),
                    flags = run.flags.toInt(),
                    wide = run.kind == FfiRunKind.WIDE || run.kind == FfiRunKind.WIDE_CLUSTER,
                    semantic =
                        when (run.semantic) {
                            FfiSemantic.OUTPUT -> TermSemantic.Output
                            FfiSemantic.INPUT -> TermSemantic.Input
                            FfiSemantic.PROMPT -> TermSemantic.Prompt
                        },
                    text = run.text,
                )
            },
        command = command?.toLong(),
    )

private fun FfiColor.domain() =
    when (this) {
        FfiColor.Default -> TermColor.Default
        is FfiColor.Palette -> TermColor.Palette(index.toInt())
        is FfiColor.Rgb -> TermColor.Rgb((0xFF shl 24) or (r.toInt() shl 16) or (g.toInt() shl 8) or b.toInt())
    }

private fun FfiChatBody.domain(): TermChatBody =
    when (this) {
        is FfiChatBody.User -> TermChatBody.User(text)
        is FfiChatBody.Text -> TermChatBody.Text(text, done)
        is FfiChatBody.Tool ->
            TermChatBody.Tool(
                tool,
                `object`,
                when (state) {
                    FfiToolState.RUNNING -> TermToolState.Running
                    FfiToolState.OK -> TermToolState.Ok
                    FfiToolState.FAILED -> TermToolState.Failed
                },
                durationMs.toLong(),
            )
        is FfiChatBody.Ask ->
            TermChatBody.Ask(
                tool,
                `object`,
                detail,
                choices,
                when (val ask = state) {
                    FfiAskState.Open -> TermAskState.Open
                    is FfiAskState.Answered -> TermAskState.Answered(ask.choice.toInt())
                    FfiAskState.Elsewhere -> TermAskState.Elsewhere
                },
            )
        FfiChatBody.TurnEnd -> TermChatBody.TurnEnd
    }

private fun FfiSizeOwner.domain(): TermSizeOwner =
    when (this) {
        FfiSizeOwner.WINDOW -> TermSizeOwner.Window
        FfiSizeOwner.YOU -> TermSizeOwner.You
        FfiSizeOwner.VIEWER -> TermSizeOwner.Viewer
    }
