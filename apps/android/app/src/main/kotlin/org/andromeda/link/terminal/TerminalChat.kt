package org.andromeda.link.terminal

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.unit.dp
import org.andromeda.link.R
import org.andromeda.link.core.domain.TermAskState
import org.andromeda.link.core.domain.TermChatBody
import org.andromeda.link.core.domain.TermChatItem
import org.andromeda.link.core.domain.TermToolState
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.Icons
import org.andromeda.link.ui.kit.Separator
import org.andromeda.link.ui.kit.Symbol
import org.andromeda.link.ui.kit.Text
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok

/** An agent session as a chat at phone width, newest at the bottom. */
@Composable
fun ChatStream(
    items: List<TermChatItem>,
    agent: String,
    desktopName: String,
    find: String,
    onAnswer: (n: Long, choice: Int) -> Unit,
    modifier: Modifier = Modifier,
    header: @Composable () -> Unit = {},
) {
    val list = rememberLazyListState()
    val last = items.lastOrNull()
    // The stream follows new items only while the user reads the bottom.
    LaunchedEffect(items.size, last) {
        if (items.isNotEmpty() && (!list.canScrollForward || list.firstVisibleItemIndex >= items.size - 2)) {
            list.scrollToItem(items.size)
        }
    }
    LazyColumn(
        modifier,
        state = list,
        contentPadding = PaddingValues(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p8.dp),
        verticalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
    ) {
        item(key = "header") { header() }
        items(items, key = { it.n }) { item ->
            when (val body = item.body) {
                is TermChatBody.User -> UserBubble(body.text, find)
                is TermChatBody.Text -> Found(body.text, LinkTheme.phoneType.title3.copy(fontWeight = null), find)
                is TermChatBody.Tool -> StepRow(body)
                is TermChatBody.Ask -> AskCard(body, agent, desktopName) { onAnswer(item.n, it) }
                TermChatBody.TurnEnd -> Separator(Modifier.padding(vertical = Tok.Space.p4.dp))
            }
        }
    }
}

@Composable
private fun UserBubble(
    text: String,
    find: String,
) {
    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
        Box(
            Modifier
                .widthIn(max = 300.dp)
                .background(LinkTheme.scheme.solidThick, RoundedCornerShape(Tok.Radius.r24.dp))
                .padding(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p12.dp),
        ) { Found(text, LinkTheme.phoneType.paragraph, find) }
    }
}

/** Text with every [find] match marked. */
@Composable
fun Found(
    text: String,
    style: TextStyle,
    find: String,
    modifier: Modifier = Modifier,
    color: Color = LinkTheme.scheme.label1,
) {
    BasicText(marked(AnnotatedString(text), find, LinkTheme.scheme.termFindHit), modifier, style.copy(color = color))
}

fun marked(
    text: AnnotatedString,
    find: String,
    hit: Color,
): AnnotatedString {
    if (find.isEmpty()) return text
    return buildAnnotatedString {
        append(text)
        var at = text.text.indexOf(find, ignoreCase = true)
        while (at >= 0) {
            addStyle(SpanStyle(background = hit), at, at + find.length)
            at = text.text.indexOf(find, at + find.length, ignoreCase = true)
        }
    }
}

fun matches(
    text: String,
    find: String,
): Int {
    if (find.isEmpty()) return 0
    var n = 0
    var at = text.indexOf(find, ignoreCase = true)
    while (at >= 0) {
        n++
        at = text.indexOf(find, at + find.length, ignoreCase = true)
    }
    return n
}

/** One tool step: verb, object, meta; 36 tall. */
@Composable
private fun StepRow(tool: TermChatBody.Tool) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    Row(
        Modifier.fillMaxWidth().heightIn(min = 36.dp),
        horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(tool.tool, t.body.copy(fontWeight = t.headline.fontWeight), color = s.label1, maxLines = 1)
        Text(tool.obj, t.mono, Modifier.weight(1f), color = s.label2, maxLines = 1)
        val (meta, color) =
            when (tool.state) {
                TermToolState.Running -> stringResource(R.string.term_state_running) to s.label3
                TermToolState.Ok -> duration(tool.durationMs) to s.label3
                TermToolState.Failed -> stringResource(R.string.term_failed) to s.dangerText
            }
        Text(meta, t.footnote, color = color, maxLines = 1)
    }
}

fun duration(ms: Long): String =
    when {
        ms < 1000 -> "$ms ms"
        ms < 60_000 -> "%.1f s".format(ms / 1000.0)
        else -> "${ms / 60_000} min"
    }

/** The agent's permission request: the full command in a well, the first choice as the primary capsule. */
@Composable
private fun AskCard(
    ask: TermChatBody.Ask,
    agent: String,
    desktopName: String,
    onChoice: (Int) -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val shape = RoundedCornerShape(Tok.Radius.r28.dp)
    when (val state = ask.state) {
        TermAskState.Open ->
            Column(
                Modifier
                    .fillMaxWidth()
                    .animateContentSize()
                    .background(s.card, shape)
                    .border(1.dp, s.separator, shape)
                    .padding(Tok.Space.p16.dp),
                verticalArrangement = Arrangement.spacedBy(Tok.Space.p12.dp),
            ) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
                    Box(Modifier.size(Tok.Space.p8.dp).background(s.warning, CircleShape))
                    Text(stringResource(R.string.term_wants_to_run, agent), t.headline, Modifier.weight(1f), maxLines = 1)
                    Text(ask.tool, t.footnote, color = s.label2, maxLines = 1)
                }
                Text(
                    ask.detail.ifBlank { ask.obj },
                    t.mono,
                    Modifier
                        .fillMaxWidth()
                        .background(s.view, RoundedCornerShape(Tok.Radius.r20.dp))
                        .padding(Tok.Space.p16.dp),
                )
                ask.choices.forEachIndexed { i, choice ->
                    if (i == 0) {
                        Capsule(choice, { onChoice(i) }, Modifier.fillMaxWidth(), kind = CapsuleKind.Primary, large = true)
                    } else {
                        if (i > 1) Separator()
                        Text(
                            choice,
                            t.paragraph,
                            Modifier
                                .fillMaxWidth()
                                .heightIn(min = Tok.Phone.hit.dp)
                                .clickable(role = Role.Button) { onChoice(i) }
                                .padding(horizontal = Tok.Space.p8.dp, vertical = Tok.Space.p12.dp),
                        )
                    }
                }
            }
        is TermAskState.Answered ->
            Row(Modifier.fillMaxWidth().heightIn(min = 36.dp), verticalAlignment = Alignment.CenterVertically) {
                Symbol(Icons.Check, s.success, Modifier.padding(end = Tok.Space.p8.dp), size = Tok.Size.symbol.dp)
                Text(
                    stringResource(R.string.term_answered, ask.choices.getOrElse(state.choice) { "" }, ask.obj),
                    t.body,
                    color = s.label2,
                    maxLines = 1,
                )
            }
        TermAskState.Elsewhere ->
            Text(
                stringResource(R.string.term_answered_elsewhere, desktopName) + " · " + ask.obj,
                t.body,
                Modifier.heightIn(min = 36.dp).padding(vertical = Tok.Space.p8.dp),
                color = s.label3,
                maxLines = 1,
            )
    }
}
