package org.andromeda.link.terminal

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.scaleOut
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyItemScope
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.shadow
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.launch
import org.andromeda.link.R
import org.andromeda.link.ui.kit.Icons
import org.andromeda.link.ui.kit.Symbol
import org.andromeda.link.ui.kit.hairline
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok

/**
 * A stream of [count] rows anchored at its newest row: it opens at the bottom, keeps the bottom in view while rows
 * arrive or the last one grows, and leaves the reader in place once they scroll up, with a key back to the latest.
 * [row] gets each row's index in data order (0 is the oldest); [latest] changes whenever the newest row changes, and
 * [header] sits above the oldest row.
 */
@Composable
fun BottomStream(
    count: Int,
    key: (Int) -> Any,
    latest: Any?,
    hitRow: Int?,
    modifier: Modifier = Modifier,
    spacing: androidx.compose.ui.unit.Dp = 0.dp,
    header: @Composable () -> Unit = {},
    row: @Composable LazyItemScope.(Int) -> Unit,
) {
    val list = rememberLazyListState()
    val scope = rememberCoroutineScope()
    // The list is reversed: index 0 is the newest row, at the bottom.
    val atBottom by remember { derivedStateOf { list.firstVisibleItemIndex == 0 && list.firstVisibleItemScrollOffset == 0 } }
    var follow by remember { mutableStateOf(true) }
    LaunchedEffect(list) {
        snapshotFlow { atBottom }.collect { if (list.isScrollInProgress || it) follow = it }
    }
    LaunchedEffect(count, latest) { if (follow && !atBottom) list.scrollToItem(0) }
    // Composes the hit's row; its HitText then scrolls the match itself into view.
    LaunchedEffect(hitRow) {
        val target = hitRow?.let { count - 1 - it } ?: return@LaunchedEffect
        if (list.layoutInfo.visibleItemsInfo.none { it.index == target }) list.scrollToItem(target)
    }
    Box(modifier) {
        LazyColumn(
            Modifier.fillMaxSize(),
            state = list,
            reverseLayout = true,
            contentPadding = PaddingValues(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p8.dp),
            // Short content packs under the header instead of sinking to the bottom.
            verticalArrangement = Arrangement.spacedBy(spacing, Alignment.Top),
        ) {
            items(count, key = { key(count - 1 - it) }) { row(count - 1 - it) }
            item(key = "header") { header() }
        }
        AnimatedVisibility(
            !follow && count > 0,
            Modifier.align(Alignment.BottomEnd).padding(Tok.Space.p16.dp),
            enter = fadeIn() + scaleIn(initialScale = 0.8f),
            exit = fadeOut() + scaleOut(targetScale = 0.8f),
        ) {
            val s = LinkTheme.scheme
            val label = stringResource(R.string.term_jump_latest)
            Box(
                Modifier
                    .size(Tok.Size.controlL.dp)
                    .shadow(Tok.Space.p8.dp, CircleShape)
                    .background(s.card, CircleShape)
                    .border(hairline(), s.fill3, CircleShape)
                    .clickable(role = Role.Button) {
                        follow = true
                        scope.launch { list.animateScrollToItem(0) }
                    }.semantics { contentDescription = label },
                contentAlignment = Alignment.Center,
            ) { Symbol(Icons.Down, s.label1, size = Tok.Size.symbolL.dp) }
        }
    }
}
