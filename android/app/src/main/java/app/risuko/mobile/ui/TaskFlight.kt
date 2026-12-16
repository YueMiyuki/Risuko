package app.risuko.mobile.ui

import androidx.compose.animation.AnimatedContentTransitionScope
import androidx.compose.animation.AnimatedVisibilityScope
import androidx.compose.animation.ContentTransform
import androidx.compose.animation.EnterExitState
import androidx.compose.animation.EnterTransition
import androidx.compose.animation.ExitTransition
import androidx.compose.animation.ExperimentalSharedTransitionApi
import androidx.compose.animation.SharedTransitionScope
import androidx.compose.animation.SizeTransform
import androidx.compose.animation.core.CubicBezierEasing
import androidx.compose.animation.core.FiniteAnimationSpec
import androidx.compose.animation.core.animateDp
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import app.risuko.mobile.ui.theme.CardRadius

const val TASK_FLIGHT_MILLIS = 400
private const val FADE_MILLIS = 120
private const val FADE_DELAY_MILLIS = 40
private val FlightEasing = CubicBezierEasing(0.2f, 0f, 0f, 1f)

private fun <T> flightSpec(): FiniteAnimationSpec<T> = tween(TASK_FLIGHT_MILLIS, easing = FlightEasing)

private fun fadeSpec(): FiniteAnimationSpec<Float> = tween(FADE_MILLIS, FADE_DELAY_MILLIS)

@OptIn(ExperimentalSharedTransitionApi::class)
class TaskFlight(
    val shared: SharedTransitionScope,
    val visibility: AnimatedVisibilityScope,
)

enum class TaskFlightEnd(val radius: Dp) {
    Card(CardRadius),
    Page(0.dp),
}

fun AnimatedContentTransitionScope<String?>.taskFlightTransform(): ContentTransform =
    ContentTransform(
        targetContentEnter = EnterTransition.None,
        initialContentExit = ExitTransition.KeepUntilTransitionsFinished,
        targetContentZIndex = if (targetState == null) 0f else 1f,
        sizeTransform = SizeTransform(clip = false),
    )

@OptIn(ExperimentalSharedTransitionApi::class)
@Composable
fun Modifier.taskSurface(gid: String, flight: TaskFlight, end: TaskFlightEnd): Modifier {
    val isPage = end == TaskFlightEnd.Page
    val away = if (isPage) TaskFlightEnd.Card else TaskFlightEnd.Page
    val radius by flight.visibility.transition.animateDp(
        transitionSpec = { flightSpec() },
        label = "task-flight-radius",
    ) { if (it == EnterExitState.Visible) end.radius else away.radius }
    val presence by flight.visibility.transition.animateFloat(
        transitionSpec = { fadeSpec() },
        label = "task-flight-presence",
    ) { if (it == EnterExitState.Visible) 1f else 0f }
    // Reaches the screen only when no card is there to land on
    val base = if (isPage) graphicsLayer { alpha = presence } else this
    return with(flight.shared) {
        base.sharedBounds(
            sharedContentState = rememberSharedContentState("task-surface-$gid"),
            animatedVisibilityScope = flight.visibility,
            enter = if (isPage) fadeIn(fadeSpec()) else EnterTransition.None,
            exit = if (isPage) fadeOut(fadeSpec()) else ExitTransition.None,
            boundsTransform = { _, _ -> flightSpec() },
            resizeMode = SharedTransitionScope.ResizeMode.RemeasureToBounds,
            zIndexInOverlay = if (isPage) 1f else 0f,
            clipInOverlayDuringTransition = OverlayClip(RoundedCornerShape(radius)),
        )
    }
}

@OptIn(ExperimentalSharedTransitionApi::class)
@Composable
fun Modifier.taskTitle(gid: String, flight: TaskFlight): Modifier {
    val base = this
    return with(flight.shared) {
        base.sharedBounds(
            sharedContentState = rememberSharedContentState("task-title-$gid"),
            animatedVisibilityScope = flight.visibility,
            enter = fadeIn(fadeSpec()),
            exit = fadeOut(fadeSpec()),
            boundsTransform = { _, _ -> flightSpec() },
            resizeMode = SharedTransitionScope.ResizeMode.ScaleToBounds(
                ContentScale.FillHeight,
                Alignment.CenterStart,
            ),
            zIndexInOverlay = 2f,
        )
    }
}
