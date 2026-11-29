package org.andromeda.link.terminal

import org.andromeda.link.core.domain.TermColor
import org.andromeda.link.core.domain.TermCommand
import org.andromeda.link.core.domain.TermCursor
import org.andromeda.link.core.domain.TermLine
import org.andromeda.link.core.domain.TermRowPrompt
import org.andromeda.link.core.domain.TermRun
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSemantic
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
}
