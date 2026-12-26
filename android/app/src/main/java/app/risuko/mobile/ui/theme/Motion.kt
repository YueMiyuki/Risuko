package app.risuko.mobile.ui.theme

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.tween
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.LayoutDirection
import kotlin.time.TimeSource

private const val PAGE_MILLIS = 260
private val PageEasing = CubicBezierEasing(0.25f, 1f, 0.5f, 1f)

private class Turn(val from: Int) {
    val progress = Animatable(if (from == 0) 1f else 0f)
}

// Holds one page out of a list of them. The next one comes in from its side of that list
@Composable
fun Modifier.pageSlot(place: Int, isVertical: Boolean = false): Modifier {
    val isOff = rememberCoroutineScope().coroutineContext[MotionDurationScale]?.scaleFactor == 0f
    val since = remember { TimeSource.Monotonic.markNow() }
    val shown = remember { intArrayOf(place) }
    val turn = remember(place) {
        // A slot that is new itself still comes in with the page around it
        val isNew = since.elapsedNow().inWholeMilliseconds < PAGE_MILLIS
        val from = if (isNew || isOff) 0 else place.compareTo(shown[0])
        shown[0] = place
        Turn(from)
    }
    LaunchedEffect(turn) { turn.progress.animateTo(1f, tween(PAGE_MILLIS, easing = PageEasing)) }
    val isRtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    return graphicsLayer {
        val t = turn.progress.value
        val away = turn.from * Inset.Page.toPx() * (1f - t)
        // Never empty, not even in the first frame
        alpha = 0.3f + 0.7f * t
        if (isVertical) translationY = away else translationX = if (isRtl) -away else away
    }
}
