package org.andromeda.link.terminal

import org.andromeda.link.core.domain.TermChatBody
import org.andromeda.link.core.domain.TermChatItem
import org.andromeda.link.core.domain.TermColor
import org.andromeda.link.core.domain.TermCommand
import org.andromeda.link.core.domain.TermCursor
import org.andromeda.link.core.domain.TermLastCommand
import org.andromeda.link.core.domain.TermLine
import org.andromeda.link.core.domain.TermRowPrompt
import org.andromeda.link.core.domain.TermRun
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSemantic
import org.andromeda.link.core.domain.TermSession
import org.andromeda.link.core.domain.TermState
import org.andromeda.link.core.domain.TermStatus
import org.andromeda.link.core.domain.TermToolState
import org.andromeda.link.core.domain.TermWorkspace
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

private fun run(
    text: String,
    semantic: TermSemantic = TermSemantic.Output,
) = TermRun(TermColor.Default, TermColor.Default, 0, false, semantic, text)

private fun row(
    vararg runs: TermRun,
    wrap: Boolean = false,
    prompt: TermRowPrompt = TermRowPrompt.None,
    command: Long? = null,
) = TermLine(wrap, prompt, runs.toList(), command)

private fun prompt(
    command: String,
    id: Long,
    wrap: Boolean = false,
) = row(run("~ $ ", TermSemantic.Prompt), run(command, TermSemantic.Input), wrap = wrap, prompt = TermRowPrompt.Prompt, command = id)

class TerminalTextTest {
    @Test
    fun a_wrapped_desktop_row_reflows_as_one_line_and_padding_is_dropped() {
        val lines = listOf(row(run("abcd"), wrap = true), row(run("ef"), run("    ")), row(run("next   ")))
        assertEquals(listOf("abcdef", "next"), paragraphs(lines).map { it.text })
    }

    @Test
    fun each_command_gets_its_own_output_and_exit_by_prompt_id() {
        // Two runs of the same command differ only in their prompt id; each keeps its own exit.
        val screen =
            TermScreen(
                10,
                8,
                TermCursor(0, 7, true),
                "zsh",
                false,
                listOf(
                    row(run("motd")),
                    prompt("make tes", 7, wrap = true),
                    row(run("t", TermSemantic.Input)),
                    row(run("FAIL")),
                    prompt("make test", 9),
                    row(run("ok")),
                    prompt("", 11),
                ),
            )
        val commands = listOf(TermCommand(1, 7, 2, 1500), TermCommand(2, 9, 0, 900))
        val blocks = blocks(screen, commands)
        assertEquals(listOf(null, "make test", "make test", ""), blocks.map { it.command })
        assertEquals(listOf(listOf("motd"), listOf("FAIL"), listOf("ok"), emptyList()), blocks.map { b -> b.output.map { it.text } })
        assertEquals(listOf(null, 2, 0, null), blocks.map { it.done?.exit })
        assertEquals(listOf(false, false, false, true), blocks.map { it.current })
    }

    @Test
    fun ctrl_applies_to_the_first_letter_only_and_enter_is_a_carriage_return() {
        assertArrayEquals(byteArrayOf(0x03, 'x'.code.toByte()), typed("cx", ctrl = true))
        assertArrayEquals("a\rb".toByteArray(), typed("a\nb", ctrl = false))
    }

    @Test
    fun the_drawer_lists_every_session_once_under_its_own_workspace_even_when_names_repeat() {
        fun session(
            id: Long,
            workspace: Long,
            state: TermState? = null,
        ) = TermSession(id, workspace, true, "fish", "/", TermLastCommand.None, state?.let { TermStatus(it, null, null, null) })
        val workspaces = listOf(TermWorkspace(1, "~/src", "/", ""), TermWorkspace(4, "~/src", "/", ""))
        val sessions = listOf(session(1, 1), session(8, 4), session(9, 4, TermState.Blocked), session(5, 0))
        val groups = drawerGroups(sessions, workspaces)
        val shown =
            groups.map { g ->
                val name =
                    when (g) {
                        is DrawerGroup.NeedsYou -> "needs"
                        is DrawerGroup.Workspace -> "ws${g.workspace.id}"
                        is DrawerGroup.Loose -> "loose"
                    }
                name to g.sessions.map { it.id }
            }
        assertEquals(listOf("needs" to listOf(9L), "ws1" to listOf(1L), "ws4" to listOf(8L), "loose" to listOf(5L)), shown)
    }

    @Test
    fun find_walks_chat_rows_in_display_order_and_a_step_run_keeps_one_row() {
        fun tool(n: Long) = TermChatItem(n, TermChatBody.Tool("Bash", "frame.sh", TermToolState.Ok, 1))
        val items =
            listOf(
                TermChatItem(1, TermChatBody.User("frame it")),
                tool(2),
                tool(3),
                TermChatItem(4, TermChatBody.Text("Frame x FRAMEframe", done = true)),
            )
        // The two steps collapse to one row (index 1) and are not searched; the text row is index 2.
        assertEquals(
            listOf(FindHit(0, 0, 0), FindHit(2, 0, 0), FindHit(2, 0, 8), FindHit(2, 0, 13)),
            findHits(chatTexts(items), "frame"),
        )
        // Matches do not overlap.
        assertEquals(listOf(FindHit(0, 0, 0)), findHits(listOf(listOf("aaa")), "aa"))
    }

    @Test
    fun a_visit_reopens_the_session_left_last_and_falls_back_when_it_is_gone() {
        fun session(
            id: Long,
            state: TermState? = null,
        ) = TermSession(id, 1, true, "fish", "/", TermLastCommand.None, state?.let { TermStatus(it, null, null, null) })
        val sessions = listOf(session(1), session(2, TermState.Blocked), session(3))
        assertEquals(3L, firstPick(sessions, last = 3)?.id)
        assertEquals(2L, firstPick(sessions, last = 7)?.id)
        assertEquals(1L, firstPick(listOf(session(1), session(3)), last = null)?.id)
    }
}
