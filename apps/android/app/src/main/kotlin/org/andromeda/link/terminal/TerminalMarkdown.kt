package org.andromeda.link.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.remember
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.LinkAnnotation
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLinkStyles
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withLink
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import org.andromeda.link.ui.kit.Separator
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.MONO_FEATURES
import org.andromeda.link.ui.theme.Tok
import org.commonmark.ext.gfm.strikethrough.Strikethrough
import org.commonmark.ext.gfm.strikethrough.StrikethroughExtension
import org.commonmark.ext.gfm.tables.TableBlock
import org.commonmark.ext.gfm.tables.TableCell
import org.commonmark.ext.gfm.tables.TableRow
import org.commonmark.ext.gfm.tables.TablesExtension
import org.commonmark.node.BlockQuote
import org.commonmark.node.BulletList
import org.commonmark.node.Code
import org.commonmark.node.Emphasis
import org.commonmark.node.FencedCodeBlock
import org.commonmark.node.HardLineBreak
import org.commonmark.node.Heading
import org.commonmark.node.HtmlBlock
import org.commonmark.node.HtmlInline
import org.commonmark.node.IndentedCodeBlock
import org.commonmark.node.Link
import org.commonmark.node.ListItem
import org.commonmark.node.Node
import org.commonmark.node.OrderedList
import org.commonmark.node.Paragraph
import org.commonmark.node.SoftLineBreak
import org.commonmark.node.StrongEmphasis
import org.commonmark.node.ThematicBreak
import org.commonmark.parser.Parser
import org.commonmark.node.Text as MdText

/** One block of an agent's markdown answer as the phone shows it; find searches each block's [text]. */
sealed interface MdBlock {
    val text: AnnotatedString

    /** A paragraph; in a list, [depth] is its nesting and [marker] the bullet or number on the item's first block. */
    data class Para(
        override val text: AnnotatedString,
        val depth: Int,
        val marker: String?,
        val quote: Boolean,
    ) : MdBlock

    data class Heading(
        override val text: AnnotatedString,
        val level: Int,
    ) : MdBlock

    /** Code, wrapped at the well's edge; or a table laid out in columns, unwrapped and scrolled sideways. */
    data class Code(
        override val text: AnnotatedString,
        val depth: Int,
        val table: Boolean = false,
    ) : MdBlock

    data object Rule : MdBlock {
        override val text = AnnotatedString("")
    }
}

/** The colours and font inline spans take; find needs only the text, so [Plain] serves it. */
data class MdStyle(
    val mono: FontFamily,
    val codeBackground: Color,
    val link: Color,
) {
    companion object {
        val Plain = MdStyle(FontFamily.Monospace, Color.Unspecified, Color.Unspecified)
    }
}

private val parser: Parser =
    Parser
        .builder()
        .extensions(listOf(TablesExtension.create(), StrikethroughExtension.create()))
        .build()

fun markdown(
    text: String,
    style: MdStyle,
): List<MdBlock> = ArrayList<MdBlock>().also { blocks(parser.parse(text), 0, false, style, it) }

/** What find searches in an agent's answer: one part per shown block. */
fun markdownTexts(text: String): List<String> = markdown(text, MdStyle.Plain).map { it.text.text }

private fun blocks(
    parent: Node,
    depth: Int,
    quote: Boolean,
    style: MdStyle,
    out: MutableList<MdBlock>,
) {
    var node = parent.firstChild
    while (node != null) {
        when (node) {
            is Paragraph -> out += MdBlock.Para(inline(node, style), depth, null, quote)
            is Heading -> out += MdBlock.Heading(inline(node, style), node.level)
            is FencedCodeBlock -> out += MdBlock.Code(AnnotatedString(node.literal.trimEnd('\n')), depth)
            is IndentedCodeBlock -> out += MdBlock.Code(AnnotatedString(node.literal.trimEnd('\n')), depth)
            is HtmlBlock -> out += MdBlock.Code(AnnotatedString(node.literal.trimEnd('\n')), depth)
            is TableBlock -> out += MdBlock.Code(AnnotatedString(table(node, style)), depth, table = true)
            is ThematicBreak -> out += MdBlock.Rule
            is BlockQuote -> blocks(node, depth, true, style, out)
            is BulletList -> items(node, depth, quote, style, out) { if (depth == 0) "•" else "◦" }
            is OrderedList -> {
                val start = node.markerStartNumber ?: 1
                items(node, depth, quote, style, out) { "${start + it}." }
            }
            else -> blocks(node, depth, quote, style, out)
        }
        node = node.next
    }
}

private fun items(
    list: Node,
    depth: Int,
    quote: Boolean,
    style: MdStyle,
    out: MutableList<MdBlock>,
    marker: (Int) -> String,
) {
    var item = list.firstChild
    var n = 0
    while (item != null) {
        if (item is ListItem) {
            val first = out.size
            blocks(item, depth + 1, quote, style, out)
            val head = out.getOrNull(first)
            if (head is MdBlock.Para) {
                out[first] = head.copy(marker = marker(n))
            } else {
                out.add(first, MdBlock.Para(AnnotatedString(""), depth + 1, marker(n), quote))
            }
            n++
        }
        item = item.next
    }
}

private fun inline(
    parent: Node,
    style: MdStyle,
): AnnotatedString = buildAnnotatedString { inlines(parent, style) }

private fun AnnotatedString.Builder.inlines(
    parent: Node,
    style: MdStyle,
) {
    var node = parent.firstChild
    while (node != null) {
        when (node) {
            is MdText -> append(node.literal)
            is Code ->
                withStyle(SpanStyle(fontFamily = style.mono, fontFeatureSettings = MONO_FEATURES, background = style.codeBackground)) {
                    append(node.literal)
                }
            is Emphasis -> withStyle(SpanStyle(fontStyle = FontStyle.Italic)) { inlines(node, style) }
            is StrongEmphasis -> withStyle(SpanStyle(fontWeight = FontWeight.SemiBold)) { inlines(node, style) }
            is Strikethrough -> withStyle(SpanStyle(textDecoration = TextDecoration.LineThrough)) { inlines(node, style) }
            is Link -> link(node, style)
            is SoftLineBreak -> append(' ')
            is HardLineBreak -> append('\n')
            is HtmlInline -> append(node.literal)
            else -> inlines(node, style)
        }
        node = node.next
    }
}

/** Web and mail links open; any other scheme shows as plain text. */
private fun AnnotatedString.Builder.link(
    node: Link,
    style: MdStyle,
) {
    val url = node.destination
    if (url.startsWith("https://") || url.startsWith("http://") || url.startsWith("mailto:")) {
        val styles = TextLinkStyles(SpanStyle(color = style.link, textDecoration = TextDecoration.Underline))
        withLink(LinkAnnotation.Url(url, styles)) { inlines(node, style) }
    } else {
        inlines(node, style)
    }
}

/** A table as columns padded to their widest cell, the header row underlined with dashes. */
private fun table(
    node: TableBlock,
    style: MdStyle,
): String {
    val rows = ArrayList<List<String>>()

    fun walk(parent: Node) {
        var child = parent.firstChild
        while (child != null) {
            if (child is TableRow) {
                val cells = ArrayList<String>()
                var cell = child.firstChild
                while (cell != null) {
                    if (cell is TableCell) cells += inline(cell, style).text
                    cell = cell.next
                }
                rows += cells
            } else {
                walk(child)
            }
            child = child.next
        }
    }
    walk(node)
    val columns = rows.maxOfOrNull { it.size } ?: 0
    val widths = (0 until columns).map { c -> rows.maxOf { it.getOrNull(c)?.length ?: 0 } }
    val lines = rows.map { cells -> widths.indices.joinToString("  ") { c -> cells.getOrElse(c) { "" }.padEnd(widths[c]) }.trimEnd() }
    val rule = widths.joinToString("  ") { "─".repeat(it) }
    return (lines.take(1) + listOfNotNull(rule.takeIf { rows.size > 1 }) + lines.drop(1)).joinToString("\n")
}

/** An agent's answer: paragraphs at reading size, lists with hanging markers, code and tables in a deep well. */
@Composable
fun Markdown(
    text: String,
    find: String,
    currentPart: Int?,
    currentAt: Int?,
    modifier: Modifier = Modifier,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val style = MdStyle(t.mono.fontFamily ?: FontFamily.Monospace, s.fill2, s.accentText)
    val blocks = remember(text, style) { markdown(text, style) }
    val body = t.title3.copy(fontWeight = null, color = s.label1)
    Column(modifier, verticalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
        blocks.forEachIndexed { i, block ->
            val current = currentAt.takeIf { currentPart == i }
            val shown = marked(block.text, find, s.termFindHit, current, s.termFindHitCurrent)
            when (block) {
                is MdBlock.Para -> {
                    val indent = (Tok.Space.p16 * (block.depth - 1).coerceAtLeast(0)).dp
                    Row(Modifier.padding(start = indent).height(IntrinsicSize.Min)) {
                        if (block.quote) {
                            Box(Modifier.width(3.dp).fillMaxHeight().background(s.separator, RoundedCornerShape(2.dp)))
                            Box(Modifier.width(Tok.Space.p12.dp))
                        }
                        if (block.depth > 0) {
                            BasicText(block.marker.orEmpty(), Modifier.widthIn(min = Tok.Space.p24.dp), body.copy(color = s.label2))
                        }
                        HitText(shown, current, find.length, Modifier.weight(1f), if (block.quote) body.copy(color = s.label2) else body)
                    }
                }
                is MdBlock.Heading ->
                    HitText(
                        shown,
                        current,
                        find.length,
                        Modifier.padding(top = Tok.Space.p4.dp),
                        (if (block.level <= 2) t.title2 else t.headline).copy(color = s.label1),
                    )
                is MdBlock.Code ->
                    Box(
                        Modifier
                            .padding(start = (Tok.Space.p16 * (block.depth - 1).coerceAtLeast(0)).dp)
                            .fillMaxWidth()
                            .background(s.fill1, RoundedCornerShape(Tok.Radius.r20.dp))
                            .then(if (block.table) Modifier.horizontalScroll(rememberScrollState()) else Modifier)
                            .padding(Tok.Space.p16.dp),
                    ) { HitText(shown, current, find.length, style = t.mono.copy(color = s.label1), softWrap = !block.table) }
                MdBlock.Rule -> Separator(Modifier.padding(vertical = Tok.Space.p4.dp))
            }
        }
    }
}
