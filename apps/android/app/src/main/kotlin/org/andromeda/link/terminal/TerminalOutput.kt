package org.andromeda.link.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import org.andromeda.link.R
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.Icons
import org.andromeda.link.ui.kit.Separator
import org.andromeda.link.ui.kit.Symbol
import org.andromeda.link.ui.kit.Text
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok

/** A shell session as command blocks, reflowed at phone width; the newest block at the bottom. */
@Composable
fun OutputStream(
    blocks: List<Block>,
    find: String,
    hit: FindHit?,
    onCopy: (String) -> Unit,
    onRunAgain: (String) -> Unit,
    modifier: Modifier = Modifier,
    header: @Composable () -> Unit = {},
) {
    val list = rememberLazyListState()
    LaunchedEffect(blocks.size, blocks.lastOrNull()) {
        if (blocks.isNotEmpty() && (!list.canScrollForward || list.firstVisibleItemIndex >= blocks.size - 1)) list.scrollToItem(blocks.size)
    }
    // The header is item 0.
    LaunchedEffect(hit) { hit?.let { list.animateScrollToItem(it.row + 1) } }
    LazyColumn(
        modifier,
        state = list,
        contentPadding = PaddingValues(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p8.dp),
    ) {
        item(key = "header") { header() }
        itemsIndexed(blocks) { i, block ->
            if (i > 0) Separator(Modifier.padding(vertical = Tok.Space.p12.dp))
            CommandBlock(block, find, hit?.takeIf { it.row == i }, onCopy, onRunAgain)
        }
    }
}

@Composable
private fun CommandBlock(
    block: Block,
    find: String,
    hit: FindHit?,
    onCopy: (String) -> Unit,
    onRunAgain: (String) -> Unit,
) {
    // Parts as in blockTexts: the command line first when there is one, then each output paragraph.
    val first = if (block.command != null) 1 else 0

    fun current(part: Int) = hit?.takeIf { it.part == part }?.at

    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val palette = rememberPalette()
    val failed = (block.done?.exit ?: 0) != 0
    Column(verticalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
        block.command?.let { command ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Found("$ $command", t.mono.copy(fontSize = 15.sp), find, Modifier.weight(1f), current = current(0))
                block.done?.let { done ->
                    Text(
                        if (failed) {
                            stringResource(R.string.term_exit_time, done.exit, duration(done.durationMs))
                        } else {
                            "✓ 0 · ${duration(done.durationMs)}"
                        },
                        t.footnote,
                        color = if (failed) s.dangerText else s.success,
                        maxLines = 1,
                    )
                }
            }
        }
        if (block.output.isNotEmpty()) {
            val text =
                remember(block.output, palette, find, hit) {
                    block.output.mapIndexed { i, p ->
                        marked(styled(p.runs, palette), find, s.termFindHit, current(first + i), s.termFindHitCurrent)
                    }
                }
            val body = @Composable {
                Column { for (line in text) BasicText(line, style = t.mono.copy(color = s.label1)) }
            }
            if (failed) {
                Column(
                    Modifier
                        .fillMaxWidth()
                        .background(s.view, RoundedCornerShape(18.dp))
                        .padding(Tok.Space.p12.dp),
                ) { body() }
                Row(horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
                    Capsule(
                        stringResource(R.string.term_copy_output),
                        { onCopy(block.output.joinToString("\n") { it.text }) },
                        kind = CapsuleKind.Outline,
                    )
                    block.command?.let { Capsule(stringResource(R.string.term_run_again), { onRunAgain(it) }, kind = CapsuleKind.Outline) }
                }
            } else {
                body()
            }
        }
    }
}

/** The screen row under the header: the session's live last line; it opens Screen. */
@Composable
fun ScreenRow(
    screen: TermScreen,
    onOpen: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val last = remember(screen) { paragraphs(screen.lines).lastOrNull { it.text.isNotBlank() }?.text.orEmpty() }
    Row(
        modifier
            .fillMaxWidth()
            .heightIn(min = Tok.Phone.hit.dp)
            .clickable(role = Role.Button, onClick = onOpen)
            .padding(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p4.dp),
        horizontalArrangement = Arrangement.spacedBy(Tok.Space.p12.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Symbol(Icons.Term, s.label2, size = Tok.Size.symbolL.dp)
        Column(Modifier.weight(1f)) {
            Text(screen.title.ifBlank { stringResource(R.string.term_screen) }, t.body, maxLines = 1)
            Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Tok.Space.p4.dp)) {
                Box(Modifier.size(6.dp).background(s.success, CircleShape))
                Text(last, t.mono, color = s.label2, maxLines = 1)
            }
        }
        Symbol(Icons.Chev, s.label3, size = Tok.Size.symbol.dp)
    }
}
