package app.risuko.mobile.ui

import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp

@Composable
fun ProgressBar(progress: () -> Float, modifier: Modifier = Modifier) {
    LinearProgressIndicator(
        progress = progress,
        modifier = modifier,
        // Shows on every card, also on a chosen one
        trackColor = MaterialTheme.colorScheme.onSurface.copy(alpha = 0.12f),
        // A gap and an end dot make an empty bar read as a full one
        gapSize = 0.dp,
        drawStopIndicator = {},
    )
}
