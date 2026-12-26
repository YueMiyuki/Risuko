package app.risuko.mobile.ui.screens

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.StrokeJoin
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.Panel
import kotlin.math.ceil
import kotlin.math.floor

internal data class AxisLabelPlacement(val index: Int, val leftPx: Float)

internal fun selectAxisLabels(
    centers: FloatArray,
    widths: FloatArray,
    labels: List<String>,
    plotWidth: Float,
    minGap: Float,
): List<AxisLabelPlacement> {
    val count = minOf(centers.size, widths.size, labels.size)
    if (count == 0 || plotWidth <= 0f) return emptyList()

    // One place for each run of the same text, the last run at its end
    val candidates = mutableListOf<Int>()
    var start = 0
    while (start < count) {
        var end = start
        while (end + 1 < count && labels[end + 1] == labels[start]) end += 1
        candidates.add(if (end + 1 == count) end else (start + end) / 2)
        start = end + 1
    }

    val gap = minGap.coerceAtLeast(4f)
    val widest = candidates.maxOf { widths[it] }.coerceAtLeast(1f)
    val room = floor((plotWidth + gap) / (widest + gap)).toInt().coerceAtLeast(1)
    val stride = ceil(candidates.size.toDouble() / room).toInt().coerceAtLeast(1)

    val picked = mutableListOf<AxisLabelPlacement>()
    var allowedRight = Float.POSITIVE_INFINITY
    for (k in candidates.indices.reversed()) {
        if ((candidates.lastIndex - k) % stride != 0) continue
        val index = candidates[k]
        val width = widths[index]
        val left = (centers[index] - width * 0.5f).coerceIn(0f, (plotWidth - width).coerceAtLeast(0f))
        if (left + width <= allowedRight) {
            picked.add(AxisLabelPlacement(index, left))
            allowedRight = left - gap
        }
    }
    return picked.asReversed()
}

internal enum class ChartKind { Lines, Bars }

internal class Series(val name: String, val values: List<Long>, val color: Color, val isDashed: Boolean = false)

private class Axis(val layouts: List<TextLayoutResult>, val widths: FloatArray)

// Time runs to the left where the language does
@Composable
internal fun Chart(
    title: String,
    labels: List<String>,
    series: List<Series>,
    format: (Long) -> String,
    kind: ChartKind,
) {
    var touched by remember(labels) { mutableStateOf<Int?>(null) }
    val isRtl = LocalLayoutDirection.current == LayoutDirection.Rtl
    val measurer = rememberTextMeasurer()
    val muted = MaterialTheme.colorScheme.onSurfaceVariant
    val grid = MaterialTheme.colorScheme.outlineVariant
    val style = MaterialTheme.typography.labelSmall.copy(color = muted)
    val axis = remember(labels, style, measurer) {
        val layouts = labels.map { measurer.measure(it, style) }
        Axis(layouts, FloatArray(layouts.size) { layouts[it].size.width.toFloat() })
    }
    val at = touched?.takeIf { it in labels.indices }
    val top = series.maxOf { one -> one.values.maxOrNull() ?: 0 }
    // What is touched, or else the scale
    val reading = if (at == null) {
        format(top)
    } else {
        series.joinToString("  ") { "${it.name} ${format(it.values[at])}" }
    }

    Panel {
        Column(Modifier.padding(Inset.Card), verticalArrangement = Arrangement.spacedBy(Gap.Group)) {
            Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                    Text(title, style = MaterialTheme.typography.titleMedium)
                    if (at != null) Text(labels[at], style = MaterialTheme.typography.labelLarge, color = muted)
                }
                Text(reading, style = MaterialTheme.typography.bodySmall, color = muted)
            }
            Canvas(
                Modifier
                    .fillMaxWidth()
                    .height(160.dp)
                    .semantics { contentDescription = "$title, ${format(top)}" }
                    .pointerInput(labels.size, isRtl) {
                        detectTapGestures { touched = slotAt(it.x, size.width, labels.size, isRtl) }
                    }
                    .pointerInput(labels.size, isRtl) {
                        detectHorizontalDragGestures { change, _ ->
                            touched = slotAt(change.position.x, size.width, labels.size, isRtl)
                        }
                    },
            ) {
                if (labels.isEmpty()) return@Canvas
                val slot = size.width / labels.size
                val centers = FloatArray(labels.size) { (it + 0.5f) * slot }
                val height = size.height - (axis.layouts.maxOfOrNull { it.size.height } ?: 0) - Gap.Peer.toPx()
                drawGrid(grid, height)
                fun x(index: Int) = if (isRtl) size.width - centers[index] else centers[index]
                if (at != null) {
                    drawLine(muted, Offset(x(at), 0f), Offset(x(at), height), 1.dp.toPx())
                }
                val scale = height / top.coerceAtLeast(1)
                for (one in series) {
                    when (kind) {
                        ChartKind.Lines -> drawCurve(one, ::x, height, scale)
                        ChartKind.Bars -> drawBars(one, ::x, height, scale, slot)
                    }
                }
                for (label in selectAxisLabels(centers, axis.widths, labels, size.width, Gap.Peer.toPx())) {
                    val width = axis.widths[label.index]
                    val left = if (isRtl) size.width - label.leftPx - width else label.leftPx
                    drawText(axis.layouts[label.index], topLeft = Offset(left, height + Gap.Peer.toPx()))
                }
            }
        }
    }
}

private fun slotAt(x: Float, width: Int, count: Int, isRtl: Boolean): Int? {
    if (count == 0 || width == 0) return null
    val from = if (isRtl) width - x else x
    return (from / width * count).toInt().coerceIn(0, count - 1)
}

private fun DrawScope.drawGrid(color: Color, height: Float) {
    for (step in floatArrayOf(0f, 0.5f, 1f)) {
        val y = height * step
        drawLine(color, Offset(0f, y), Offset(size.width, y), 1.dp.toPx())
    }
}

private fun DrawScope.drawCurve(series: Series, x: (Int) -> Float, height: Float, scale: Float) {
    val path = Path()
    series.values.forEachIndexed { index, value ->
        val y = height - value * scale
        if (index == 0) path.moveTo(x(index), y) else path.lineTo(x(index), y)
    }
    val dashes = if (series.isDashed) {
        PathEffect.dashPathEffect(floatArrayOf(6.dp.toPx(), 4.dp.toPx()))
    } else {
        null
    }
    drawPath(
        path,
        series.color,
        style = Stroke(2.dp.toPx(), cap = StrokeCap.Round, join = StrokeJoin.Round, pathEffect = dashes),
    )
}

private fun DrawScope.drawBars(series: Series, x: (Int) -> Float, height: Float, scale: Float, slot: Float) {
    val width = (slot * 0.62f).coerceAtMost(28.dp.toPx())
    val corner = CornerRadius(width / 4)
    series.values.forEachIndexed { index, value ->
        if (value > 0) {
            val bar = (value * scale).coerceAtLeast(2.dp.toPx())
            drawRoundRect(series.color, Offset(x(index) - width / 2, height - bar), Size(width, bar), corner)
        }
    }
}
