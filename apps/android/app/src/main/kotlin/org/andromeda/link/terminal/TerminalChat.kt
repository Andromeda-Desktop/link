package org.andromeda.link.terminal

import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.relocation.BringIntoViewRequester
import androidx.compose.foundation.relocation.bringIntoViewRequester
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateMapOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.TextLayoutResult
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
    hit: FindHit?,
    onAnswer: (n: Long, choice: Int) -> Unit,
    modifier: Modifier = Modifier,
    header: @Composable () -> Unit = {},
) {
    val rows = remember(items) { chatRows(items) }
    val open = remember { mutableStateMapOf<String, Boolean>() }
    val toggle = { key: String -> open[key] = open[key] != true }
    BottomStream(rows.size, { rows[it].key }, items.lastOrNull(), hit?.row, modifier, Tok.Space.p8.dp, header) { i ->
        val row = rows[i]
        val rowHit = hit?.takeIf { it.row == i }
        when (row) {
            is ChatRow.Steps ->
                if (row.steps.size == 1) {
                    StepRow(row.steps[0], open[stepKey(row.steps[0])] == true) { toggle(stepKey(row.steps[0])) }
                } else {
                    StepGroup(row, { open[it] == true }, toggle)
                }
            is ChatRow.One ->
                when (val body = row.item.body) {
                    is TermChatBody.User -> UserBubble(body.text, find, rowHit?.at)
                    is TermChatBody.Text -> Markdown(body.text, find, rowHit?.part, rowHit?.at)
                    is TermChatBody.Tool -> StepRow(row.item, open[stepKey(row.item)] == true) { toggle(stepKey(row.item)) }
                    is TermChatBody.Ask -> AskCard(body, agent, desktopName) { onAnswer(row.item.n, it) }
                    TermChatBody.TurnEnd -> Separator(Modifier.padding(vertical = Tok.Space.p4.dp))
                }
        }
    }
}

/** A list row: one chat item, or a run of adjacent tool steps that collapses to one row. */
private sealed interface ChatRow {
    val key: String

    data class One(
        val item: TermChatItem,
    ) : ChatRow {
        override val key get() = stepKey(item)
    }

    /** Keyed by its first step, so the key stays while later steps join the run. */
    data class Steps(
        val steps: List<TermChatItem>,
    ) : ChatRow {
        override val key get() = "s${steps[0].n}"
    }
}

private fun stepKey(item: TermChatItem) = "i${item.n}"

/** What find searches in each chat row, in [ChatStream]'s row order: user and agent text; steps and cards are not searched. */
fun chatTexts(items: List<TermChatItem>): List<List<String>> =
    chatRows(items).map { row ->
        when (row) {
            is ChatRow.Steps -> emptyList()
            is ChatRow.One ->
                when (val body = row.item.body) {
                    is TermChatBody.User -> listOf(body.text)
                    is TermChatBody.Text -> markdownTexts(body.text)
                    is TermChatBody.Tool, is TermChatBody.Ask, TermChatBody.TurnEnd -> emptyList()
                }
        }
    }

private fun chatRows(items: List<TermChatItem>): List<ChatRow> {
    val rows = ArrayList<ChatRow>()
    var run = ArrayList<TermChatItem>()
    for (item in items) {
        if (item.body is TermChatBody.Tool) {
            run.add(item)
            continue
        }
        if (run.isNotEmpty()) rows.add(ChatRow.Steps(run)).also { run = ArrayList() }
        rows.add(ChatRow.One(item))
    }
    if (run.isNotEmpty()) rows.add(ChatRow.Steps(run))
    return rows
}

/** A run of steps: one summary row; open, it lists each step. */
@Composable
private fun StepGroup(
    row: ChatRow.Steps,
    isOpen: (String) -> Boolean,
    onToggle: (String) -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val expanded = isOpen(row.key)
    val tools = row.steps.map { it.body as TermChatBody.Tool }
    val failed = tools.count { it.state == TermToolState.Failed }
    val running = tools.any { it.state == TermToolState.Running }
    Column(Modifier.fillMaxWidth().animateContentSize()) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 36.dp)
                .clickable(role = Role.Button) { onToggle(row.key) },
            horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(
                pluralStringResource(R.plurals.term_steps, tools.size, tools.size),
                t.body.copy(fontWeight = t.headline.fontWeight),
                Modifier.weight(1f),
                color = s.label1,
                maxLines = 1,
            )
            val (meta, color) =
                when {
                    running -> stringResource(R.string.term_state_running) to s.label3
                    failed > 0 -> pluralStringResource(R.plurals.term_steps_failed, failed, failed) to s.dangerText
                    else -> duration(tools.sumOf { it.durationMs }) to s.label3
                }
            Text(meta, t.footnote, color = color, maxLines = 1)
            Chevron(expanded)
        }
        if (expanded) {
            Column(Modifier.padding(start = Tok.Space.p12.dp)) {
                row.steps.forEach { StepRow(it, isOpen(stepKey(it))) { onToggle(stepKey(it)) } }
            }
        }
    }
}

@Composable
private fun Chevron(expanded: Boolean) {
    val turn by animateFloatAsState(if (expanded) 90f else 0f, label = "chevron")
    Symbol(Icons.Chev, LinkTheme.scheme.label3, Modifier.rotate(turn), size = Tok.Size.symbol.dp)
}

@Composable
private fun UserBubble(
    text: String,
    find: String,
    current: Int?,
) {
    Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.CenterEnd) {
        Box(
            Modifier
                .widthIn(max = 300.dp)
                .background(LinkTheme.scheme.solidThick, RoundedCornerShape(Tok.Radius.r24.dp))
                .padding(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p12.dp),
        ) { Found(text, LinkTheme.phoneType.paragraph, find, current = current) }
    }
}

/** Text with every [find] match marked; the match that starts at [current] is the current one. */
@Composable
fun Found(
    text: String,
    style: TextStyle,
    find: String,
    modifier: Modifier = Modifier,
    color: Color = LinkTheme.scheme.label1,
    current: Int? = null,
) {
    val s = LinkTheme.scheme
    val shown = marked(AnnotatedString(text), find, s.termFindHit, current, s.termFindHitCurrent)
    HitText(shown, current, find.length, modifier, style.copy(color = color))
}

/** [text] as BasicText; whenever the current find match moves to [current] (its start, [length] long), it scrolls into view. */
@Composable
fun HitText(
    text: AnnotatedString,
    current: Int?,
    length: Int,
    modifier: Modifier = Modifier,
    style: TextStyle = TextStyle.Default,
    softWrap: Boolean = true,
) {
    val reveal = remember { BringIntoViewRequester() }
    var layout by remember { mutableStateOf<TextLayoutResult?>(null) }
    LaunchedEffect(current, length, layout == null) {
        val shown = layout ?: return@LaunchedEffect
        val at = current ?: return@LaunchedEffect
        if (length <= 0 || at + length > shown.layoutInput.text.length) return@LaunchedEffect
        val first = shown.getBoundingBox(at)
        val last = shown.getBoundingBox(at + length - 1)
        reveal.bringIntoView(Rect(minOf(first.left, last.left), first.top, maxOf(first.right, last.right), last.bottom))
    }
    BasicText(text, modifier.bringIntoViewRequester(reveal), style, onTextLayout = { layout = it }, softWrap = softWrap)
}

fun marked(
    text: AnnotatedString,
    find: String,
    hit: Color,
    current: Int? = null,
    currentHit: Color = hit,
): AnnotatedString {
    if (find.isEmpty()) return text
    return buildAnnotatedString {
        append(text)
        var at = text.text.indexOf(find, ignoreCase = true)
        while (at >= 0) {
            addStyle(SpanStyle(background = if (at == current) currentHit else hit), at, at + find.length)
            at = text.text.indexOf(find, at + find.length, ignoreCase = true)
        }
    }
}

/** One tool step: verb, object, meta, chevron; 36 tall. Open, the full object shows in a well below. */
@Composable
private fun StepRow(
    item: TermChatItem,
    expanded: Boolean,
    onToggle: () -> Unit,
) {
    val tool = item.body as TermChatBody.Tool
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    Column(Modifier.fillMaxWidth().animateContentSize()) {
        Row(
            Modifier
                .fillMaxWidth()
                .heightIn(min = 36.dp)
                .clickable(role = Role.Button, onClick = onToggle),
            horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(tool.tool, t.body.copy(fontWeight = t.headline.fontWeight), color = s.label1, maxLines = 1)
            Text(if (expanded) "" else tool.obj, t.mono, Modifier.weight(1f), color = s.label2, maxLines = 1)
            val (meta, color) =
                when (tool.state) {
                    TermToolState.Running -> stringResource(R.string.term_state_running) to s.label3
                    TermToolState.Ok -> duration(tool.durationMs) to s.label3
                    TermToolState.Failed -> stringResource(R.string.term_failed) to s.dangerText
                }
            Text(meta, t.footnote, color = color, maxLines = 1)
            Chevron(expanded)
        }
        if (expanded) {
            Text(
                tool.obj,
                t.mono,
                Modifier
                    .fillMaxWidth()
                    .background(s.fill1, RoundedCornerShape(Tok.Radius.r20.dp))
                    .padding(Tok.Space.p16.dp),
                color = s.label2,
            )
        }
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
                        .background(s.fill1, RoundedCornerShape(Tok.Radius.r20.dp))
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
