package app.risuko.mobile.ui

import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.ProgressIndicatorDefaults
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.drawscope.scale
import androidx.compose.ui.unit.LayoutDirection

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ProgressBar(progress: () -> Float, modifier: Modifier = Modifier) {
    val color = ProgressIndicatorDefaults.linearColor
    LinearProgressIndicator(
        progress = progress,
        modifier = modifier,
        color = color,
        drawStopIndicator = {
            // Material draws the end dot on the right also when the bar runs to the left
            scale(scaleX = if (layoutDirection == LayoutDirection.Rtl) -1f else 1f, scaleY = 1f) {
                ProgressIndicatorDefaults.drawStopIndicator(
                    drawScope = this,
                    stopSize = ProgressIndicatorDefaults.LinearTrackStopIndicatorSize,
                    color = color,
                    strokeCap = ProgressIndicatorDefaults.LinearStrokeCap,
                )
            }
        },
    )
}
