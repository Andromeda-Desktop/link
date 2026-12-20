package org.andromeda.link.terminal

import androidx.compose.ui.text.LinkAnnotation
import org.junit.Assert.assertEquals
import org.junit.Test

class TerminalMarkdownTest {
    private val answer =
        """
        ## Plan

        Run `cargo test` first, then **check** the [docs](https://example.org).

        1. Build
           - debug only
        2. Install

        ```
        ./gradlew assembleDebug
        ```

        | Name | Size |
        |------|------|
        | app  | 12 MB |
        """.trimIndent()

    @Test
    fun an_answer_shows_as_blocks_without_markdown_syntax() {
        val blocks = markdown(answer, MdStyle.Plain)
        assertEquals(
            listOf(
                "Plan",
                "Run cargo test first, then check the docs.",
                "Build",
                "debug only",
                "Install",
                "./gradlew assembleDebug",
                "Name  Size\n────  ─────\napp   12 MB",
            ),
            blocks.map { it.text.text },
        )
        val items = blocks.filterIsInstance<MdBlock.Para>().filter { it.marker != null }
        assertEquals(listOf("1." to 1, "◦" to 2, "2." to 1), items.map { it.marker to it.depth })
    }

    @Test
    fun find_parts_are_the_shown_blocks_in_order() {
        val hits = findHits(listOf(markdownTexts(answer)), "debug")
        assertEquals(listOf(FindHit(0, 3, 0), FindHit(0, 5, 18)), hits)
    }

    @Test
    fun only_web_and_mail_links_open() {
        val text = markdown("[a](https://x.org) [b](javascript:alert(1)) [c](mailto:me@x.org)", MdStyle.Plain).single().text
        val urls = text.getLinkAnnotations(0, text.length).map { (it.item as LinkAnnotation.Url).url }
        assertEquals(listOf("https://x.org", "mailto:me@x.org"), urls)
        assertEquals("a b c", text.text)
    }
}
