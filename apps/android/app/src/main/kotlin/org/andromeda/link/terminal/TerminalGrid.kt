package org.andromeda.link.terminal

import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTransformGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.requiredSize
import androidx.compose.foundation.layout.wrapContentSize
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.res.stringResource
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.SpanStyle
import androidx.compose.ui.text.buildAnnotatedString
import androidx.compose.ui.text.font.FontStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.text.style.TextDecoration
import androidx.compose.ui.text.withStyle
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.delay
import org.andromeda.link.R
import org.andromeda.link.control.Camera
import org.andromeda.link.control.Lens
import org.andromeda.link.core.domain.TERM_BOLD
import org.andromeda.link.core.domain.TERM_FAINT
import org.andromeda.link.core.domain.TERM_INVERSE
import org.andromeda.link.core.domain.TERM_INVISIBLE
import org.andromeda.link.core.domain.TERM_ITALIC
import org.andromeda.link.core.domain.TERM_STRIKETHROUGH
import org.andromeda.link.core.domain.TermColor
import org.andromeda.link.core.domain.TermRun
import org.andromeda.link.core.domain.TermScreen
import org.andromeda.link.core.domain.termUnderline
import org.andromeda.link.ui.kit.Pill
import org.andromeda.link.ui.kit.Segmented
import org.andromeda.link.ui.kit.Text
import org.andromeda.link.ui.theme.LinkTheme
import org.andromeda.link.ui.theme.Tok

/** The terminal's 16 colours from the scheme's terminal tokens; 16-255 follow the xterm cube and grey ramp. */
class Palette(
    val fg: Color,
    val bg: Color,
    private val base: List<Color>,
) {
    fun color(
        c: TermColor,
        default: Color,
    ): Color =
        when (c) {
            TermColor.Default -> default
            is TermColor.Rgb -> Color(c.argb).copy(alpha = 1f)
            is TermColor.Palette -> indexed(c.index)
        }

    private fun indexed(i: Int): Color =
        when {
            i < 16 -> base[i]
            i < 232 -> {
                val n = i - 16

                fun level(v: Int) = if (v == 0) 0 else 55 + v * 40
                Color(level(n / 36), level(n / 6 % 6), level(n % 6))
            }
            else -> (8 + (i - 232) * 10).let { Color(it, it, it) }
        }
}

@Composable
fun rememberPalette(): Palette {
    val s = LinkTheme.scheme
    return remember(s) {
        val normal = listOf(TERM_BLACK, s.termRed, s.termGreen, s.termYellow, s.termBlue, s.termMagenta, s.termCyan, s.label1)
        Palette(s.label1, s.view, normal + normal.map { it.copy(alpha = 1f) })
    }
}

private val TERM_BLACK = Color(0xFF3A3A40)

/** One logical line or row as styled text; [inverse] cells swap colours, the default background stays clear. */
fun styled(
    runs: List<TermRun>,
    palette: Palette,
): AnnotatedString =
    buildAnnotatedString {
        for (run in runs) {
            val inverse = run.flags and TERM_INVERSE != 0
            var fg = palette.color(run.fg, palette.fg)
            var bg = palette.color(run.bg, Color.Unspecified)
            if (inverse) {
                val swap = fg
                fg = if (bg == Color.Unspecified) palette.bg else bg
                bg = swap
            }
            if (run.flags and TERM_FAINT != 0) fg = fg.copy(alpha = fg.alpha * 0.6f)
            if (run.flags and TERM_INVISIBLE != 0) fg = Color.Transparent
            val decoration =
                listOfNotNull(
                    TextDecoration.Underline.takeIf { termUnderline(run.flags) != 0 },
                    TextDecoration.LineThrough.takeIf { run.flags and TERM_STRIKETHROUGH != 0 },
                )
            withStyle(
                SpanStyle(
                    color = fg,
                    background = bg,
                    fontWeight = if (run.flags and TERM_BOLD != 0) FontWeight.Bold else null,
                    fontStyle = if (run.flags and TERM_ITALIC != 0) FontStyle.Italic else null,
                    textDecoration = if (decoration.isEmpty()) null else TextDecoration.combine(decoration),
                ),
            ) { append(run.text) }
        }
    }

enum class GridMode { Fit, Follow, Phone }

/** The IME slides the view over about this long; the phone asks for one size after it settles. */
private const val PHONE_GRID_SETTLE_MS = 150L

/**
 * The live grid. Fit shows it whole and Follow zooms around the cursor, both with pinch and pan. Phone reports the
 * grid that fills the view through [onPhoneGrid] (null in other modes and after this view leaves) and draws at scale 1
 * once the session runs at that grid.
 */
@Composable
fun GridView(
    screen: TermScreen,
    mode: GridMode,
    onMode: (GridMode) -> Unit,
    size: PhoneSize,
    onPhoneGrid: (Grid?) -> Unit,
    onRefit: () -> Unit,
    modifier: Modifier = Modifier,
) {
    val report by rememberUpdatedState(onPhoneGrid)
    DisposableEffect(Unit) { onDispose { report(null) } }
    val s = LinkTheme.scheme
    val t = LinkTheme.phoneType
    val palette = rememberPalette()
    val measurer = rememberTextMeasurer()
    val density = LocalDensity.current
    val cell = remember(measurer, t.mono) { measurer.measure("M", t.mono).size }
    val grid = Size(cell.width.toFloat() * screen.cols, cell.height.toFloat() * screen.rows)
    var camera by remember { mutableStateOf<Camera?>(null) }
    Column(modifier) {
        Box(Modifier.fillMaxWidth().padding(horizontal = Tok.Space.p16.dp, vertical = Tok.Space.p8.dp)) {
            Segmented(
                listOf(
                    GridMode.Fit to stringResource(R.string.term_fit),
                    GridMode.Follow to stringResource(R.string.term_follow),
                    GridMode.Phone to stringResource(R.string.term_phone),
                ),
                mode,
                {
                    camera = null
                    onMode(it)
                },
            )
            camera?.let {
                Text(
                    "${(it.scale * 100).toInt()} %",
                    t.footnote,
                    Modifier.align(Alignment.CenterEnd),
                    color = s.label2,
                )
            }
        }
        BoxWithConstraints(
            Modifier
                .weight(1f)
                .fillMaxWidth()
                .background(s.view, RoundedCornerShape(topStart = Tok.Radius.r28.dp, topEnd = Tok.Radius.r28.dp))
                .clipToBounds(),
        ) {
            val view = with(density) { Size(maxWidth.toPx(), maxHeight.toPx()) }
            val lens = remember(view, grid) { Lens(view, grid, Tok.Phone.followZoom) }
            val cursor = Offset((screen.cursor.x + 0.5f) / screen.cols, (screen.cursor.y + 0.5f) / screen.rows)
            val phone =
                if (mode == GridMode.Phone) {
                    Grid((view.width / cell.width).toInt().coerceAtLeast(1), (view.height / cell.height).toInt().coerceAtLeast(1))
                } else {
                    null
                }
            LaunchedEffect(phone) {
                if (phone != null) delay(PHONE_GRID_SETTLE_MS)
                report(phone)
            }
            val current =
                when (mode) {
                    GridMode.Phone ->
                        if (phone == Grid(screen.cols, screen.rows)) Camera(1f, Offset.Zero) else lens.whole()
                    GridMode.Follow -> camera?.let { lens.keep(it, cursor) } ?: lens.follow(cursor)
                    GridMode.Fit -> camera ?: lens.whole()
                }
            Box(
                Modifier.fillMaxSize().then(
                    if (mode == GridMode.Phone) {
                        Modifier
                    } else {
                        Modifier.pointerInput(lens, mode) {
                            detectTransformGestures { centroid, pan, zoom, _ ->
                                val base = camera ?: if (mode == GridMode.Follow) lens.follow(cursor) else lens.whole()
                                camera = lens.pinch(base, centroid, zoom, pan)
                            }
                        }
                    },
                ),
            ) {
                val lines = remember(screen, palette) { screen.lines.map { styled(it.runs, palette) } }
                Column(
                    Modifier
                        .wrapContentSize(Alignment.TopStart, unbounded = true)
                        .requiredSize(with(density) { grid.width.toDp() }, with(density) { grid.height.toDp() })
                        .graphicsLayer {
                            transformOrigin = TransformOrigin(0f, 0f)
                            scaleX = current.scale
                            scaleY = current.scale
                            translationX = current.offset.x
                            translationY = current.offset.y
                        },
                ) {
                    for (line in lines) BasicText(line, style = t.mono, softWrap = false, maxLines = 1)
                }
            }
            if (mode == GridMode.Fit) {
                Text(
                    stringResource(R.string.term_fit_hint),
                    t.footnote,
                    Modifier.align(Alignment.BottomCenter).padding(Tok.Space.p16.dp),
                    color = s.label3,
                )
            }
            if (mode == GridMode.Phone && size == PhoneSize.Lost) {
                Row(
                    Modifier
                        .align(Alignment.TopCenter)
                        .padding(Tok.Space.p12.dp)
                        .background(s.solidThick, CircleShape)
                        .padding(start = Tok.Space.p16.dp, end = Tok.Space.p4.dp),
                    horizontalArrangement = Arrangement.spacedBy(Tok.Space.p8.dp),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    Text(stringResource(R.string.term_size_lost), t.footnote, maxLines = 1)
                    Pill(stringResource(R.string.term_fit_again), onRefit)
                }
            }
        }
    }
}
