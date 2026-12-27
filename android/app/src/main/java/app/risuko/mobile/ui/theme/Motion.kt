package app.risuko.mobile.ui.theme

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.MotionDurationScale
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import kotlin.time.TimeSource
import kotlinx.coroutines.currentCoroutineContext

private const val PAGE_OUT_MILLIS = 100
private const val PAGE_IN_MILLIS = 220
private val PageEasing = CubicBezierEasing(0f, 0f, 0.2f, 1f)
private val PageOut = tween<Float>(PAGE_OUT_MILLIS, easing = LinearEasing)
private val PageIn = tween<Float>(PAGE_IN_MILLIS, easing = PageEasing)
private val PageStep = 48.dp

// For what belongs to a page and lies outside of its slot
val EnterWithPage = fadeIn(tween(PAGE_IN_MILLIS, PAGE_OUT_MILLIS, PageEasing))
val ExitWithPage = fadeOut(PageOut)

private class Slot<T>(var page: T, place: Int) {
    // The place of the page that is drawn
    var place by mutableIntStateOf(place)

    // From -1 to 1, the page is fully there at 0
    val away = Animatable(0f)
    private val since = TimeSource.Monotonic.markNow()

    private fun show(next: T, at: Int) {
        page = next
        place = at
    }

    suspend fun turnTo(next: T, at: Int) {
        val isOff = currentCoroutineContext()[MotionDurationScale]?.scaleFactor == 0f
        // A slot that is new itself still comes in with the page around it
        val isNew = since.elapsedNow().inWholeMilliseconds < PAGE_IN_MILLIS
        val side = at.compareTo(place).toFloat()
        if (isOff || isNew) {
            show(next, at)
            away.snapTo(0f)
            return
        }
        if (side != 0f) {
            away.animateTo(-side, PageOut)
            show(next, at)
            away.snapTo(side)
        }
        away.animateTo(0f, PageIn)
    }
}

// Holds one page out of a list of them: the old one until it has faded out, then the next one,
// which comes in from its side of that list
@Composable
fun <T> PageSlot(
    next: T,
    placeOf: (T) -> Int,
    modifier: Modifier = Modifier,
    isVertical: Boolean = false,
    content: @Composable ColumnScope.(T) -> Unit,
) {
    val place = placeOf(next)
    val slot = remember { Slot(next, place) }
    if (slot.place == place) slot.page = next
    LaunchedEffect(place) { slot.turnTo(next, place) }
    val isRtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    Column(
        modifier.graphicsLayer {
            val away = slot.away.value
            val by = away * PageStep.toPx()
            alpha = 1f - away * away
            if (isVertical) translationY = by else translationX = if (isRtl) -by else by
        },
    ) {
        key(slot.place) { content(slot.page) }
    }
}
