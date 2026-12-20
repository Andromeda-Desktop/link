package org.andromeda.link.terminal

import android.content.ClipData
import android.content.ClipboardManager
import androidx.activity.compose.BackHandler
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.pluralStringResource
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.collectLatest
import org.andromeda.link.R
import org.andromeda.link.core.domain.TermEnd
import org.andromeda.link.core.domain.TermLastCommand
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.TermSend
import org.andromeda.link.core.domain.TermSession
import org.andromeda.link.ui.kit.Capsule
import org.andromeda.link.ui.kit.CapsuleKind
import org.andromeda.link.ui.kit.Icons
import org.andromeda.link.ui.kit.PageHeader
import org.andromeda.link.ui.kit.Screen
import org.andromeda.link.ui.kit.Separator
import org.andromeda.link.ui.kit.Sheet
import org.andromeda.link.ui.kit.Symbol
import org.andromeda.link.ui.kit.Text
import org.andromeda.link.ui.kit.ToastAction
import org.andromeda.link.ui.kit.ValueRow
import org.andromeda.link.ui.kit.hairline
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok

/** Rows the phone asks a new session for; the desktop window, when one attaches, sets the real size. */
private const val SPAWN_COLS = 120
private const val SPAWN_ROWS = 40

/** The screen row's live line takes a new frame at most this often (handoff perf: 4 per second). */
private const val ROW_FRAME_MS = 250L

/** One desktop's Andromeda Terminal: the selected session as chat, command blocks or the grid, and the drawer. */
@Composable
fun TerminalScreen(
    viewModel: TerminalViewModel,
    desktopName: String,
    onBack: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val state by viewModel.state.collectAsStateWithLifecycle()
    DisposableEffect(viewModel) {
        viewModel.open()
        onDispose { viewModel.leave() }
    }
    var drawer by rememberSaveable { mutableStateOf(false) }
    var screenPage by rememberSaveable { mutableStateOf(false) }
    var gridMode by rememberSaveable { mutableStateOf(GridMode.Fit) }
    var find by rememberSaveable { mutableStateOf<String?>(null) }
    var findAt by rememberSaveable { mutableIntStateOf(0) }
    var menu by rememberSaveable { mutableStateOf(false) }
    var newTab by rememberSaveable { mutableStateOf(false) }
    var confirmClose by rememberSaveable { mutableStateOf<Long?>(null) }
    var toast by remember { mutableStateOf<String?>(null) }
    var workspace by rememberSaveable { mutableStateOf<Long?>(null) }
    val session = state.sessions.firstOrNull { it.id == state.selected }
    val kind = kind(session, state.screen, state.chat)
    val findRows =
        remember(find != null, kind, screenPage, state.chat, state.screen, state.commands) {
            if (find == null) emptyList() else findTexts(state, kind, screenPage)
        }
    val hits = remember(findRows, find) { findHits(findRows, find.orEmpty()) }
    val hit = hits.getOrNull(findAt.coerceAtMost(hits.lastIndex))
    val context = LocalContext.current
    val copied = stringResource(R.string.term_copied)
    val copy: (String) -> Unit = { text ->
        context.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("terminal", text))
        toast = copied
    }

    // A first table with no session chosen opens firstPick; with none, the drawer.
    LaunchedEffect(state.seq) {
        if (state.selected == null && state.seq >= 0) {
            val pick = firstPick(state.sessions, state.last)
            if (pick != null) viewModel.select(pick.id) else drawer = true
        }
    }
    // A New tab opens in the open session's workspace.
    LaunchedEffect(session?.workspace, state.workspaces) {
        val ids = state.workspaces.map { it.id }
        workspace = session?.workspace?.takeIf { it in ids } ?: workspace?.takeIf { it in ids } ?: ids.firstOrNull()
    }
    if (screenPage || find != null) BackHandler { if (find != null) find = null else screenPage = false }

    Screen(
        modifier,
        toast = if (state.closing is Closing.Undoable) stringResource(R.string.term_session_closed) else toast,
        onToastEnd = { toast = null },
        toastAction = if (state.closing is Closing.Undoable) ToastAction(stringResource(R.string.term_undo), viewModel::undo) else null,
        overlay = {
            Sheet(menu, { menu = false }, stringResource(R.string.term_more)) {
                ValueRow(stringResource(R.string.term_find), icon = Icons.Search, onClick = {
                    menu = false
                    find = ""
                })
                state.screen?.let { screen ->
                    ValueRow(stringResource(R.string.term_copy_screen), icon = Icons.Log, onClick = {
                        menu = false
                        copy(paragraphs(screen.lines).joinToString("\n") { it.text })
                    })
                }
                session?.let { s ->
                    ValueRow(stringResource(R.string.term_close_session), icon = Icons.X, onClick = {
                        menu = false
                        // FLOW.md: a running program asks first; every Close can be undone for UNDO_MS.
                        if (s.command is TermLastCommand.Running) confirmClose = s.id else viewModel.close(s.id)
                    })
                }
            }
            val running = state.sessions.firstOrNull { it.id == confirmClose }
            Sheet(
                running != null,
                { confirmClose = null },
                stringResource(R.string.term_close_running_title),
                subtitle = running?.let { stringResource(R.string.term_close_running, title(it)) },
            ) {
                Capsule(
                    stringResource(R.string.term_close_session),
                    {
                        running?.let { viewModel.close(it.id) }
                        confirmClose = null
                    },
                    Modifier.fillMaxWidth(),
                    kind = CapsuleKind.Danger,
                    large = true,
                )
            }
            NewTabSheet(newTab, state, workspace, { newTab = false }) { cwd, argv, space ->
                viewModel.spawn(SPAWN_COLS, SPAWN_ROWS, cwd, argv, space)
            }
            LaunchedEffect(state.spawning, state.spawnError) {
                if (newTab && state.spawning == null && state.spawnError == null && state.selected != null) newTab = false
            }
            SessionDrawer(drawer, { drawer = it }) {
                DrawerContent(
                    desktopName,
                    linkLine(state.link, desktopName),
                    state,
                    {
                        viewModel.select(it)
                        screenPage = false
                        drawer = false
                    },
                    {
                        drawer = false
                        newTab = true
                    },
                )
            }
        },
    ) {
        Column(Modifier.weight(1f).fillMaxWidth().imePadding()) {
            when {
                find != null ->
                    FindBar(
                        find.orEmpty(),
                        {
                            find = it
                            // A new query starts at the newest match, at the bottom of the stream.
                            findAt = findHits(findRows, it).lastIndex.coerceAtLeast(0)
                        },
                        hits.size,
                        hits.indexOf(hit),
                        { if (hits.isNotEmpty()) findAt = (hits.indexOf(hit) - 1 + hits.size) % hits.size },
                        { if (hits.isNotEmpty()) findAt = (hits.indexOf(hit) + 1) % hits.size },
                    ) { find = null }
                screenPage ->
                    PageHeader(
                        state.screen?.title?.ifBlank { null } ?: session?.let(::title).orEmpty(),
                        { screenPage = false },
                        subtitle = { Subtitle(state, session, desktopName) },
                    )
                else ->
                    PageHeader(
                        session?.let(::title) ?: stringResource(R.string.terminal_title),
                        onBack,
                        subtitle = { Subtitle(state, session, desktopName) },
                        leading = { HeaderKey(Icons.Term, stringResource(R.string.term_sessions_menu)) { drawer = true } },
                        actions = { HeaderKey(Icons.More, stringResource(R.string.term_more)) { menu = true } },
                    )
            }
            Body(
                state,
                session,
                kind,
                desktopName,
                screenPage,
                gridMode,
                { gridMode = it },
                viewModel::phoneGrid,
                viewModel::refit,
                find.orEmpty(),
                hit,
                viewModel::send,
                viewModel::retry,
                copy,
                onScreen = { screenPage = true },
                onNewTab = { newTab = true },
                modifier = Modifier.weight(1f).fillMaxWidth(),
            )
            val view = state.view
            when {
                state.link is Link.Mismatch || state.link is Link.Closed || session == null -> {}
                view is View.Exited -> EndedPanel(session, view.status, { viewModel.send(TermSend.Close(session.id)) }) { newTab = true }
                else ->
                    Composer(
                        session,
                        if (screenPage) Kind.App else kind,
                        desktopName,
                        live = state.link is Link.Live,
                        // Typed input waits while the link resyncs and goes out once the session is viewed again.
                        enabled =
                            when (state.link) {
                                Link.Offline, is Link.Connecting, is Link.Opening, is Link.Live -> true
                                Link.Off, is Link.Mismatch, is Link.Closed -> false
                            },
                        onSend = { viewModel.send(TermSend.Input(session.id, it)) },
                        onNewTab = { newTab = true },
                    )
            }
        }
    }
}

@Composable
private fun HeaderKey(
    icon: androidx.compose.ui.graphics.vector.ImageVector,
    label: String,
    onClick: () -> Unit,
) {
    Box(
        Modifier
            .size(Tok.Phone.hit.dp)
            .clip(CircleShape)
            .clickable(role = Role.Button, onClick = onClick)
            .semantics { contentDescription = label },
        contentAlignment = Alignment.Center,
    ) { Symbol(icon, LinkTheme.scheme.label1) }
}

@Composable
private fun Subtitle(
    state: TerminalState,
    session: TermSession?,
    desktopName: String,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val line =
        when (state.link) {
            is Link.Live ->
                session?.let {
                    listOfNotNull(
                        stateLine(it),
                        it.status?.app,
                        folderName(it.cwd),
                    ).joinToString(" · ")
                }
            else -> linkLine(state.link, desktopName)
        }.orEmpty()
    val warn = session?.let(::needsYou) == true && state.link is Link.Live
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Tok.Space.p4.dp)) {
        if (warn) Box(Modifier.size(6.dp).background(s.warning, CircleShape))
        Text(line, t.footnote, color = if (warn) s.warning else s.label2, maxLines = 1)
    }
}

@Composable
private fun linkLine(
    link: Link,
    desktopName: String,
): String =
    when (link) {
        Link.Off, is Link.Connecting, is Link.Opening -> stringResource(R.string.term_state_connecting, desktopName)
        Link.Offline -> stringResource(R.string.term_offline, desktopName)
        is Link.Live -> desktopName
        is Link.Mismatch -> stringResource(R.string.term_mismatch_title, desktopName)
        is Link.Closed -> closedTitle(link.reason, desktopName)
    }

@Composable
private fun closedTitle(
    reason: TermEnd,
    desktopName: String,
) = when (reason) {
    TermEnd.Unavailable -> stringResource(R.string.term_closed_unavailable, desktopName)
    TermEnd.Ended -> stringResource(R.string.term_closed_ended, desktopName)
    TermEnd.Revoked -> stringResource(R.string.term_closed_revoked, desktopName)
}

/** What find searches, row by row as [Body] shows it: the grid's paragraphs, the chat, or the command blocks. */
private fun findTexts(
    state: TerminalState,
    kind: Kind,
    screenPage: Boolean,
): List<List<String>> {
    val screen = state.screen
    return when {
        screen != null && (screenPage || kind == Kind.App) -> paragraphs(screen.lines).map { listOf(it.text) }
        kind == Kind.Agent -> chatTexts(state.chat.values.sortedBy { it.n })
        screen != null -> blockTexts(blocks(screen, state.commands))
        else -> emptyList()
    }
}

@Composable
private fun FindBar(
    query: String,
    onQuery: (String) -> Unit,
    count: Int,
    position: Int,
    onPrev: () -> Unit,
    onNext: () -> Unit,
    onClose: () -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    Row(
        Modifier.fillMaxWidth().heightIn(min = Tok.Phone.hit.dp).padding(horizontal = Tok.Space.p4.dp),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        HeaderKey(Icons.Back, stringResource(R.string.term_close), onClose)
        Row(
            Modifier
                .weight(1f)
                .height(Tok.Size.controlL.dp)
                .border(hairline(), s.fill3, CircleShape)
                .padding(horizontal = Tok.Space.p12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
        ) {
            Symbol(Icons.Search, s.label2, size = Tok.Size.symbol.dp)
            BasicTextField(
                query,
                onQuery,
                Modifier.weight(1f),
                textStyle = t.body.copy(color = s.label1),
                cursorBrush = SolidColor(s.accent),
                singleLine = true,
                decorationBox = { field ->
                    Box {
                        if (query.isEmpty()) Text(stringResource(R.string.term_find_hint), t.body, color = s.label3, maxLines = 1)
                        field()
                    }
                },
            )
            if (query.isNotEmpty()) {
                Text(
                    if (count > 0) {
                        stringResource(R.string.term_find_position, position + 1, count)
                    } else {
                        pluralStringResource(R.plurals.term_find_count, count, count)
                    },
                    t.footnote,
                    color = s.label2,
                    maxLines = 1,
                )
            }
        }
        HeaderKey(Icons.Up, stringResource(R.string.term_find_prev), onPrev)
        HeaderKey(Icons.Down, stringResource(R.string.term_find_next), onNext)
    }
}

@Composable
private fun Body(
    state: TerminalState,
    session: TermSession?,
    kind: Kind,
    desktopName: String,
    screenPage: Boolean,
    gridMode: GridMode,
    onGridMode: (GridMode) -> Unit,
    onPhoneGrid: (Grid?) -> Unit,
    onRefit: () -> Unit,
    find: String,
    hit: FindHit?,
    send: (TermSend) -> Unit,
    onRetry: () -> Unit,
    copy: (String) -> Unit,
    onScreen: () -> Unit,
    onNewTab: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    when (val link = state.link) {
        is Link.Mismatch -> return MismatchBody(link, desktopName, copy, modifier)
        is Link.Closed -> return ClosedBody(link.reason, desktopName, onRetry, modifier)
        Link.Off, Link.Offline, is Link.Connecting, is Link.Opening, is Link.Live -> {}
    }
    val screen = state.screen
    val live = state.link is Link.Live
    Box(modifier) {
        Box(Modifier.fillMaxSize().alpha(if (live) 1f else 0.4f)) {
            when {
                session == null && state.seq >= 0 && state.sessions.isEmpty() ->
                    EmptyBody(state, desktopName, onNewTab)
                state.view == View.Failed ->
                    Text(stringResource(R.string.term_view_failed), t.paragraph, Modifier.padding(Tok.Space.p16.dp), color = s.label2)
                screen != null && (screenPage || kind == Kind.App) ->
                    GridView(screen, gridMode, onGridMode, state.size, onPhoneGrid, onRefit, Modifier.fillMaxSize())
                kind == Kind.Agent ->
                    key(session?.id) {
                        ChatStream(
                            state.chat.values.sortedBy { it.n },
                            session?.status?.app ?: session?.program.orEmpty(),
                            desktopName,
                            find,
                            hit,
                            { n, choice -> session?.let { send(TermSend.AnswerAsk(it.id, n, choice)) } },
                            Modifier.fillMaxSize(),
                            header = { screen?.let { LiveRow(it, onScreen) } },
                        )
                    }
                screen != null -> {
                    val blocks = remember(screen, state.commands) { blocks(screen, state.commands) }
                    OutputStream(
                        blocks,
                        find,
                        hit,
                        copy,
                        { command -> session?.let { send(TermSend.Input(it.id, (command + "\r").toByteArray())) } },
                        Modifier.fillMaxSize(),
                        header = { LiveRow(screen, onScreen) },
                    )
                }
            }
        }
        if (!live) {
            val connecting = state.link is Link.Connecting || state.link is Link.Opening
            Text(
                // A cached screen means this is a resync, not a first connect.
                if (screen != null &&
                    connecting
                ) {
                    stringResource(R.string.term_state_reconnecting, desktopName)
                } else {
                    linkLine(state.link, desktopName)
                },
                t.footnote,
                Modifier
                    .align(Alignment.TopCenter)
                    .padding(Tok.Space.p12.dp)
                    .background(s.solidThick, CircleShape)
                    .padding(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p8.dp),
                maxLines = 1,
            )
        }
    }
}

/** The screen row, fed at most [ROW_FRAME_MS] apart so a busy session does not relayout the page per frame. */
@Composable
private fun LiveRow(
    screen: TermScreen,
    onOpen: () -> Unit,
) {
    var shown by remember { mutableStateOf(screen) }
    val latest by androidx.compose.runtime.rememberUpdatedState(screen)
    LaunchedEffect(Unit) {
        snapshotFlow { latest }.collectLatest {
            shown = it
            delay(ROW_FRAME_MS)
        }
    }
    Column {
        ScreenRow(shown, onOpen)
        Separator(Modifier.padding(bottom = Tok.Space.p8.dp))
    }
}

@Composable
private fun EmptyBody(
    state: TerminalState,
    desktopName: String,
    onNewTab: () -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val (title, body) = emptyText(state, desktopName)
    Column(Modifier.padding(Tok.Space.p24.dp), verticalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
        Text(title, t.title2)
        Text(body, t.paragraph, color = s.label2)
        Capsule(stringResource(R.string.term_new_tab), onNewTab, icon = Icons.Plus, kind = CapsuleKind.Primary)
    }
}

/** The title and body for a desktop with no sessions; a desktop with no workspace (macOS) names none. */
@Composable
internal fun emptyText(
    state: TerminalState,
    desktopName: String,
): Pair<String, String> {
    val name =
        state.workspaces
            .firstOrNull()
            ?.name
            .orEmpty()
    return if (name.isEmpty()) {
        stringResource(R.string.term_empty_title_none) to stringResource(R.string.term_empty_body_none, desktopName)
    } else {
        stringResource(R.string.term_empty_title, name) to stringResource(R.string.term_empty_body, desktopName)
    }
}

@Composable
private fun MismatchBody(
    link: Link.Mismatch,
    desktopName: String,
    copy: (String) -> Unit,
    modifier: Modifier = Modifier,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val command = stringResource(R.string.term_mismatch_command)
    Column(modifier.padding(Tok.Space.p24.dp), verticalArrangement = Arrangement.spacedBy(Tok.Space.p16.dp)) {
        Symbol(Icons.Alert, s.label1)
        Text(stringResource(R.string.term_mismatch_title, desktopName), t.title1)
        Text(stringResource(R.string.term_mismatch_body, link.phone, desktopName, link.version), t.paragraph, color = s.label2)
        Row(
            Modifier
                .fillMaxWidth()
                .background(s.fill1, RoundedCornerShape(Tok.Radius.r20.dp))
                .padding(start = Tok.Space.p16.dp, end = Tok.Space.p4.dp, top = Tok.Space.p4.dp, bottom = Tok.Space.p4.dp),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Text(command, t.mono, Modifier.weight(1f), maxLines = 1)
            Capsule(stringResource(R.string.term_copy), { copy(command) }, kind = CapsuleKind.Outline)
        }
    }
}

@Composable
private fun ClosedBody(
    reason: TermEnd,
    desktopName: String,
    onRetry: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    Column(modifier.padding(Tok.Space.p24.dp), verticalArrangement = Arrangement.spacedBy(Tok.Space.p12.dp)) {
        Text(closedTitle(reason, desktopName), t.title2)
        if (reason != TermEnd.Revoked) {
            Text(stringResource(R.string.term_closed_hint, desktopName), t.paragraph, color = s.label2)
            Capsule(stringResource(R.string.term_retry), onRetry, icon = Icons.Refresh)
        }
    }
}

/** The raw wait status as the exit code, or the signal that stopped the program. */
private fun exitOf(status: Int): Pair<Boolean, Int> {
    val signal = status and 0x7f
    return if (signal == 0) false to ((status shr 8) and 0xff) else true to signal
}

@Composable
private fun EndedPanel(
    session: TermSession,
    status: Int,
    onClose: () -> Unit,
    onNewTab: () -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val (signal, code) = exitOf(status)
    val name = session.program.ifBlank { title(session) }
    Column(
        Modifier
            .navigationBarsPadding()
            .padding(Tok.Space.p12.dp)
            .fillMaxWidth()
            .background(s.card, RoundedCornerShape(Tok.Radius.r28.dp))
            .border(hairline(), s.separator, RoundedCornerShape(Tok.Radius.r28.dp))
            .padding(Tok.Space.p16.dp),
        verticalArrangement = Arrangement.spacedBy(Tok.Space.p12.dp),
    ) {
        Text(stringResource(R.string.term_ended_title), t.headline)
        Text(
            stringResource(if (signal) R.string.term_ended_signal else R.string.term_ended_body, name, code),
            t.paragraph,
            color = s.label2,
        )
        Row(horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp)) {
            Capsule(stringResource(R.string.term_close), onClose, Modifier.weight(1f), kind = CapsuleKind.Outline)
            Capsule(stringResource(R.string.term_new_tab_here), onNewTab, Modifier.weight(1f), kind = CapsuleKind.Primary)
        }
    }
}

/** The reply box: a text field over a tool row of new tab, context keys and send. Ctrl holds for the next letter. */
@Composable
private fun Composer(
    session: TermSession,
    kind: Kind,
    desktopName: String,
    live: Boolean,
    enabled: Boolean,
    onSend: (ByteArray) -> Unit,
    onNewTab: () -> Unit,
) {
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    var draft by rememberSaveable(session.id) { mutableStateOf("") }
    var ctrl by remember(session.id) { mutableStateOf(false) }
    val hint =
        when {
            !live -> stringResource(R.string.term_reply_offline, desktopName)
            kind == Kind.Agent -> stringResource(R.string.term_reply_to, session.status?.app ?: session.program)
            kind == Kind.App -> stringResource(R.string.term_type_into, title(session))
            else -> stringResource(R.string.term_type_command)
        }
    val newTabLabel = stringResource(R.string.term_new_tab)
    val sendLabel = stringResource(R.string.term_send)
    // Enter goes on its own: an agent TUI reads text and Return in one read as a paste with a newline.
    val send = {
        if (draft.isNotEmpty()) onSend(typed(draft, ctrl))
        onSend(byteArrayOf(0x0d))
        draft = ""
        ctrl = false
    }
    Column(
        Modifier
            .navigationBarsPadding()
            .padding(horizontal = Tok.Space.p8.dp, vertical = Tok.Space.p8.dp)
            .fillMaxWidth()
            .background(s.card, RoundedCornerShape(30.dp))
            .border(hairline(), s.separator, RoundedCornerShape(30.dp))
            .padding(Tok.Space.p8.dp),
    ) {
        BasicTextField(
            draft,
            { draft = it },
            Modifier.fillMaxWidth().padding(horizontal = Tok.Space.p8.dp, vertical = Tok.Space.p8.dp),
            textStyle = t.title3.copy(color = s.label1, fontWeight = null),
            cursorBrush = SolidColor(s.accent),
            maxLines = 6,
            decorationBox = { field ->
                Box {
                    if (draft.isEmpty()) Text(hint, t.title3.copy(fontWeight = null), color = s.label3, maxLines = 1)
                    field()
                }
            },
        )
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Tok.Space.p4.dp)) {
            Box(
                Modifier
                    .size(Tok.Phone.hit.dp)
                    .clickable(role = Role.Button, onClick = onNewTab)
                    .semantics { contentDescription = newTabLabel },
                contentAlignment = Alignment.Center,
            ) {
                Box(Modifier.size(Tok.Size.controlL.dp).border(hairline(), s.fill3, CircleShape), contentAlignment = Alignment.Center) {
                    Symbol(Icons.Plus, s.label1, size = Tok.Size.symbolL.dp)
                }
            }
            Row(
                Modifier.weight(1f).horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(Tok.Space.p4.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                for (key in keys(kind)) {
                    if (key == null) {
                        Chip(stringResource(R.string.term_ctrl), on = ctrl, enabled = enabled) { ctrl = !ctrl }
                    } else {
                        Chip(keyLabel(key, kind), on = false, enabled = enabled) {
                            onSend(key.bytes)
                            ctrl = false
                        }
                    }
                }
            }
            Box(
                Modifier
                    .size(Tok.Size.controlL.dp)
                    .alpha(if (enabled) 1f else Tok.Phone.offAlpha)
                    .background(s.accent, CircleShape)
                    .clickable(enabled = enabled, role = Role.Button, onClick = send)
                    .semantics { contentDescription = sendLabel },
                contentAlignment = Alignment.Center,
            ) { Symbol(Icons.Send, s.onAccent, size = Tok.Size.symbolL.dp) }
        }
    }
}

@Composable
private fun keyLabel(
    key: TermKey,
    kind: Kind,
): String =
    when (key) {
        TermKey.Esc -> stringResource(if (kind == Kind.Agent) R.string.term_key_esc_stop else R.string.term_key_esc)
        TermKey.Tab -> stringResource(R.string.term_key_tab)
        TermKey.BackTab -> stringResource(R.string.term_key_backtab)
        TermKey.Up -> "↑"
        TermKey.Down -> "↓"
        TermKey.Left -> "←"
        TermKey.Right -> "→"
        TermKey.CtrlC -> stringResource(R.string.term_key_ctrl_c)
        TermKey.CtrlR -> stringResource(R.string.term_key_ctrl_r)
        TermKey.Colon -> ":"
        TermKey.Q -> "q"
    }

/** A context key: 34 tall in a 48 hit, outlined; [on] fills it (a held Ctrl). */
@Composable
private fun Chip(
    label: String,
    on: Boolean,
    enabled: Boolean,
    onClick: () -> Unit,
) {
    val s = LinkTheme.scheme
    Box(
        Modifier
            .height(Tok.Phone.hit.dp)
            .alpha(if (enabled) 1f else Tok.Phone.offAlpha)
            .clickable(enabled = enabled, role = Role.Button, onClick = onClick),
        contentAlignment = Alignment.Center,
    ) {
        Text(
            label,
            LinkTheme.phoneType.footnote,
            Modifier
                .height(34.dp)
                .background(if (on) s.label1 else s.card, CircleShape)
                .border(hairline(), s.fill3, CircleShape)
                .padding(horizontal = Tok.Space.p12.dp, vertical = Tok.Space.p8.dp),
            color = if (on) s.view else s.label1,
            maxLines = 1,
        )
    }
}
