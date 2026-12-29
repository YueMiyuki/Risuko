package app.risuko.mobile.ui.tasks

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp

private const val SECONDS = 60

// The newest sample sits at the end of a minute, and earlier ones count back from it
private fun DrawScope.trace(samples: List<Long>, peak: Long, color: Color, isFilled: Boolean) {
    if (samples.isEmpty()) return
    val step = size.width / (SECONDS - 1)
    val first = size.width - (samples.size - 1) * step
    val points = samples.mapIndexed { index, value ->
        Offset(first + index * step, size.height - value.toFloat() / peak * (size.height - 2.dp.toPx()))
    }
    val line = Path().apply {
        moveTo(points.first().x, points.first().y)
        points.drop(1).forEach { lineTo(it.x, it.y) }
    }
    if (isFilled) {
        val area = Path().apply {
            addPath(line)
            lineTo(size.width, size.height)
            lineTo(first, size.height)
            close()
        }
        drawPath(area, color.copy(alpha = 0.12f))
    }
    drawPath(line, color, style = Stroke(width = 2.dp.toPx()))
}

// Time runs left to right in every language
@Composable
internal fun SpeedChart(download: List<Long>, upload: List<Long>, description: String) {
    val primary = MaterialTheme.colorScheme.primary
    val secondary = MaterialTheme.colorScheme.outline
    val axis = MaterialTheme.colorScheme.outlineVariant
    Canvas(modifier = Modifier.fillMaxWidth().height(96.dp).semantics { contentDescription = description }) {
        val peak = (download + upload).maxOrNull()?.coerceAtLeast(1) ?: 1
        drawLine(axis, Offset(0f, size.height), Offset(size.width, size.height))
        trace(upload, peak, secondary, isFilled = false)
        trace(download, peak, primary, isFilled = true)
    }
}

@Composable
internal fun PieceMap(percents: List<Int>, description: String) {
    val empty = MaterialTheme.colorScheme.surfaceContainerHighest
    val full = MaterialTheme.colorScheme.primary
    val columns = 32
    val rows = (percents.size + columns - 1) / columns
    Canvas(
        modifier = Modifier
            .fillMaxWidth()
            .height((rows * 12).dp)
            .semantics { contentDescription = description },
    ) {
        val across = size.width / columns
        val down = size.height / rows
        val gap = 2.dp.toPx()
        for ((index, percent) in percents.withIndex()) {
            val column = index % columns
            val x = if (layoutDirection == LayoutDirection.Rtl) {
                size.width - (column + 1) * across
            } else {
                column * across
            }
            drawRoundRect(
                color = lerp(empty, full, percent.coerceIn(0, 100) / 100f),
                topLeft = Offset(x, index / columns * down),
                size = Size(across - gap, down - gap),
                cornerRadius = CornerRadius(2.dp.toPx()),
            )
        }
    }
}
