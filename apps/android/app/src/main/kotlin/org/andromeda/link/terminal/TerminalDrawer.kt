package org.andromeda.link.terminal

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.Animatable
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.Orientation
import androidx.compose.foundation.gestures.draggable
import androidx.compose.foundation.gestures.rememberDraggableState
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxScope
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import org.andromeda.link.R
import org.andromeda.link.core.domain.TermLastCommand
import org.andromeda.link.core.domain.TermSession
import org.andromeda.link.core.domain.TermState
import org.andromeda.link.core.domain.TermWorkspace
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.Icons
import org.andromeda.link.ui.kit.SectionTitle
import org.andromeda.link.ui.kit.Sheet
import org.andromeda.link.ui.kit.Symbol
import org.andromeda.link.ui.kit.Text
import org.andromeda.link.ui.kit.ValueRow
import org.andromeda.link.ui.kit.hairline
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok
import org.andromeda.link.ui.theme.spring

/** The session's state line, as in the drawer rows and the page subtitle. */
@Composable
fun stateLine(session: TermSession): String {
    val status = session.status
    return when {
        status?.state == TermState.Blocked -> status.msg?.takeIf { it.isNotBlank() } ?: stringResource(R.string.term_state_waiting)
        status?.state == TermState.Working -> stringResource(R.string.term_state_working)
        status?.state == TermState.Error -> status.msg?.takeIf { it.isNotBlank() } ?: stringResource(R.string.term_failed)
        else ->
            when (val c = session.command) {
                TermLastCommand.Running -> stringResource(R.string.term_state_running)
                is TermLastCommand.Done ->
                    if (c.exit == 0) stringResource(R.string.term_state_done) else stringResource(R.string.term_state_exit, c.exit)
                TermLastCommand.None -> stringResource(R.string.term_state_idle)
            }
    }
}

private const val DRAWER_WIDTH = 344f
private const val EDGE = 24f

/** The left session drawer over the page: edge swipe opens it and tracks the finger, back or the scrim closes it. */
@Composable
internal fun BoxScope.SessionDrawer(
    open: Boolean,
    onOpen: (Boolean) -> Unit,
    content: @Composable () -> Unit,
) {
    val density = LocalDensity.current
    val width = with(density) { DRAWER_WIDTH.dp.toPx() }
    val shown = remember { Animatable(if (open) 1f else 0f) }
    val scope = rememberCoroutineScope()
    LaunchedEffect(open) { shown.animateTo(if (open) 1f else 0f, spring(if (open) Tok.Spring.open else Tok.Spring.close)) }
    val drag =
        rememberDraggableState { delta -> scope.launch { shown.snapTo((shown.value + delta / width).coerceIn(0f, 1f)) } }
    val settle: (Float) -> Unit = { velocity ->
        val next =
            when {
                velocity > 0f -> true
                velocity < 0f -> false
                else -> shown.value > 0.5f
            }
        scope.launch { shown.animateTo(if (next) 1f else 0f, spring(if (next) Tok.Spring.open else Tok.Spring.close)) }
        onOpen(next)
    }
    if (!open) {
        Box(
            Modifier
                .fillMaxHeight()
                .width(EDGE.dp)
                .align(Alignment.CenterStart)
                .draggable(drag, Orientation.Horizontal, onDragStopped = { settle(it) }),
        )
    }
    if (shown.value > 0f) {
        BackHandler { onOpen(false) }
        Box(
            Modifier
                .fillMaxSize()
                .background(LinkTheme.scheme.scrim.copy(alpha = 0.6f * shown.value))
                .clickable(interactionSource = null, indication = null) { onOpen(false) }
                .draggable(drag, Orientation.Horizontal, onDragStopped = { settle(it) }),
        )
        Box(
            Modifier
                .offset { IntOffset(((shown.value - 1f) * width).toInt(), 0) }
                .width(DRAWER_WIDTH.dp)
                .fillMaxHeight()
                .background(LinkTheme.scheme.solidRegular, RoundedCornerShape(topEnd = 32.dp, bottomEnd = 32.dp))
                .draggable(drag, Orientation.Horizontal, onDragStopped = { settle(it) })
                .statusBarsPadding()
                .navigationBarsPadding(),
        ) { content() }
    }
}

@Composable
internal fun DrawerContent(
    desktopName: String,
    linkLine: String,
    state: TerminalState,
    workspace: Long?,
    onWorkspace: (Long) -> Unit,
    onSession: (Long) -> Unit,
    onNewTab: () -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    var query by rememberSaveable { mutableStateOf("") }
    val found = state.sessions.filter { query.isBlank() || listOf(title(it), it.cwd, it.program).any { f -> f.contains(query, true) } }
    val needs = found.filter(::needsYou)
    val here = found.filter { it.workspace == workspace && !needsYou(it) }
    val loose = found.filter { session -> !needsYou(session) && state.workspaces.none { it.id == session.workspace } }
    Column(Modifier.fillMaxSize()) {
        Column(Modifier.padding(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p12.dp)) {
            Text(desktopName, t.title1, maxLines = 1)
            Text(linkLine, t.footnote, color = s.label2, maxLines = 1)
        }
        Row(
            Modifier
                .padding(horizontal = Tok.Space.p16.dp)
                .fillMaxWidth()
                .height(Tok.Phone.hit.dp)
                .border(hairline(), s.fill3, CircleShape)
                .padding(horizontal = Tok.Space.p16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
        ) {
            Symbol(Icons.Search, s.label2, size = Tok.Size.symbolL.dp)
            BasicTextField(
                query,
                { query = it },
                Modifier.weight(1f),
                textStyle = t.body.copy(color = s.label1),
                cursorBrush = SolidColor(s.accent),
                singleLine = true,
                decorationBox = { field ->
                    Box {
                        if (query.isEmpty()) Text(stringResource(R.string.term_search), t.body, color = s.label3, maxLines = 1)
                        field()
                    }
                },
            )
        }
        WorkspaceBar(state.workspaces, workspace, onWorkspace, Modifier.padding(Tok.Space.p16.dp))
        LazyColumn(Modifier.weight(1f)) {
            if (needs.isNotEmpty()) {
                item { SectionTitle(stringResource(R.string.term_needs_you)) }
                items(needs, key = { "n${it.id}" }) { SessionRow(it, it.id == state.selected, onSession) }
            }
            if (here.isNotEmpty()) {
                item { SectionTitle(stringResource(R.string.term_sessions)) }
                items(here, key = { "s${it.id}" }) { SessionRow(it, it.id == state.selected, onSession) }
            }
            if (loose.isNotEmpty()) {
                item { SectionTitle(stringResource(R.string.term_no_workspace)) }
                items(loose, key = { "l${it.id}" }) { SessionRow(it, it.id == state.selected, onSession) }
            }
            if (needs.isEmpty() && here.isEmpty() && loose.isEmpty()) {
                item {
                    val name =
                        state.workspaces
                            .firstOrNull { it.id == workspace }
                            ?.name
                            .orEmpty()
                    Column(Modifier.padding(Tok.Space.p16.dp), verticalArrangement = Arrangement.spacedBy(Tok.Space.p4.dp)) {
                        Text(stringResource(R.string.term_empty_title, name), t.title3)
                        Text(stringResource(R.string.term_empty_body, desktopName), t.paragraph, color = s.label2)
                    }
                }
            }
        }
        Capsule(
            stringResource(R.string.term_new_tab),
            onNewTab,
            Modifier.fillMaxWidth().padding(Tok.Space.p16.dp),
            icon = Icons.Plus,
            kind = CapsuleKind.Primary,
            large = true,
            enabled = state.link is Link.Live,
        )
    }
}

@Composable
private fun SessionRow(
    session: TermSession,
    current: Boolean,
    onSession: (Long) -> Unit,
) {
    val s = LinkTheme.scheme
    ValueRow(
        title(session),
        Modifier
            .padding(horizontal = Tok.Space.p8.dp)
            .background(if (current) s.solidThick else s.solidRegular, RoundedCornerShape(Tok.Radius.r16.dp)),
        icon = Icons.Term,
        subtitle = stateLine(session),
        onClick = { onSession(session.id) },
    )
}

@Composable
internal fun WorkspaceBar(
    workspaces: List<TermWorkspace>,
    current: Long?,
    onWorkspace: (Long) -> Unit,
    modifier: Modifier = Modifier,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    Row(modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
        for (w in workspaces) {
            val on = w.id == current
            Text(
                w.name,
                t.body,
                Modifier
                    .height(Tok.Phone.chip.dp)
                    .background(if (on) s.solidThick else s.solidRegular, CircleShape)
                    .border(hairline(), if (on) s.fill3 else s.separator, CircleShape)
                    .clickable(role = Role.Button) { onWorkspace(w.id) }
                    .padding(horizontal = Tok.Space.p12.dp, vertical = Tok.Space.p8.dp),
                maxLines = 1,
            )
        }
    }
}

/** What a New tab starts: the user's shell, or an agent CLI. */
enum class NewKind(
    val argv: List<String>,
) {
    Shell(emptyList()),
    Claude(listOf("claude")),
    Codex(listOf("codex")),
}

@Composable
internal fun BoxScope.NewTabSheet(
    open: Boolean,
    state: TerminalState,
    workspace: Long?,
    onDismiss: () -> Unit,
    onOpen: (cwd: String, argv: List<String>, workspace: Long) -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    var space by remember(open, workspace) { mutableStateOf(workspace) }
    var kind by rememberSaveable { mutableStateOf(NewKind.Shell) }
    val root =
        state.workspaces
            .firstOrNull { it.id == space }
            ?.root
            .orEmpty()
    Sheet(open, onDismiss, stringResource(R.string.term_new_tab)) {
        Text(stringResource(R.string.term_workspace), t.footnote, color = s.label2)
        WorkspaceBar(state.workspaces, space, { space = it })
        Text(stringResource(R.string.term_start), t.footnote, color = s.label2)
        Row(horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
            for (k in NewKind.entries) {
                val on = k == kind
                val shape = RoundedCornerShape(Tok.Radius.r24.dp)
                Column(
                    Modifier
                        .weight(1f)
                        .background(if (on) s.solidThick else s.solidRegular, shape)
                        .border(if (on) 1.5.dp else hairline(), if (on) s.label1 else s.fill3, shape)
                        .clickable(role = Role.Button) { kind = k }
                        .padding(Tok.Space.p12.dp),
                    verticalArrangement = Arrangement.spacedBy(Tok.Space.p4.dp),
                ) {
                    Symbol(Icons.Term, s.label1, size = Tok.Size.symbolL.dp)
                    Text(if (k == NewKind.Shell) stringResource(R.string.term_shell) else k.argv.first(), t.headline, maxLines = 1)
                }
            }
        }
        Text(stringResource(R.string.term_folder), t.footnote, color = s.label2)
        Text(
            root.ifEmpty { "~" },
            t.mono,
            Modifier
                .fillMaxWidth()
                .background(s.solidThick, RoundedCornerShape(Tok.Radius.r16.dp))
                .padding(Tok.Space.p16.dp),
            maxLines = 1,
        )
        state.spawnError?.let { Text(stringResource(R.string.term_spawn_failed, it), t.footnote, color = s.dangerText) }
        Capsule(
            stringResource(R.string.term_open),
            { onOpen(root, kind.argv, space ?: 0) },
            Modifier.fillMaxWidth().alpha(if (state.spawning != null) Tok.Phone.offAlpha else 1f),
            kind = CapsuleKind.Primary,
            large = true,
            enabled = state.link is Link.Live && state.spawning == null,
        )
    }
}
