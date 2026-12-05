package app.risuko.mobile.ui.screens

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.optCleanString
import org.json.JSONArray
import kotlin.math.ceil
import kotlin.math.floor

private data class StatsRangeOption(val key: String, val fallback: String, val preset: String)

private val statsRanges = listOf(
    StatsRangeOption("stats.preset-1d", "1d", "1d"),
    StatsRangeOption("stats.preset-7d", "7d", "7d"),
    StatsRangeOption("stats.preset-30d", "30d", "30d"),
    StatsRangeOption("stats.preset-6mo", "6mo", "6mo"),
    StatsRangeOption("stats.preset-1yr", "1yr", "1yr"),
)

internal data class AxisLabelPlacement(val index: Int, val leftPx: Float)

internal fun selectAxisLabels(
    centers: FloatArray,
    widths: FloatArray,
    labels: List<String>,
    plotWidth: Float,
    minGap: Float,
): List<AxisLabelPlacement> {
    val n = minOf(centers.size, widths.size, labels.size)
    if (n == 0 || plotWidth <= 0f) return emptyList()

    val candidates = mutableListOf<Int>()
    var runStart = 0
    while (runStart < n) {
        val lbl = labels[runStart]
        var runEnd = runStart
        while (runEnd + 1 < n && labels[runEnd + 1] == lbl) {
            runEnd += 1
        }
        val rep = if (runEnd + 1 == n) runEnd else (runStart + runEnd) / 2
        candidates.add(rep)
        runStart = runEnd + 1
    }

    val m = candidates.size
    var maxW = 1f
    for (idx in candidates) {
        if (widths[idx] > maxW) maxW = widths[idx]
    }
    val gap = minGap.coerceAtLeast(4f)
    val maxLabels = floor(((plotWidth + gap) / (maxW + gap)).toDouble()).toInt().coerceAtLeast(1)
    val stride = ceil(m.toDouble() / maxLabels.toDouble()).toInt().coerceAtLeast(1)

    val picked = mutableListOf<AxisLabelPlacement>()
    var allowedRight = Float.POSITIVE_INFINITY
    for (k in (m - 1) downTo 0) {
        if ((m - 1 - k) % stride != 0) continue
        val idx = candidates[k]
        val w = widths[idx]
        val left = (centers[idx] - w * 0.5f).coerceIn(0f, (plotWidth - w).coerceAtLeast(0f))
        if (left + w <= allowedRight) {
            picked.add(AxisLabelPlacement(idx, left))
            allowedRight = left - gap
        }
    }
    picked.reverse()
    return picked
}

private data class VolumeBucketPoint(val label: String, val bytes: Long)
private data class SpeedSlotPoint(val label: String, val download: Long, val upload: Long)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun StatsScreen(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
) {
    var selectedRange by remember { mutableStateOf(statsRanges[2]) }
    var selectedProtocol by remember { mutableStateOf("all") }

    LaunchedEffect(selectedRange) {
        viewModel.refreshStats(selectedRange.preset)
    }

    val stats = state.statsView
    val bucketsArr = stats?.optJSONArray("buckets") ?: JSONArray()
    val speedArr = stats?.optJSONArray("speedSlots") ?: JSONArray()
    val protoArr = stats?.optJSONArray("protocolTotals") ?: JSONArray()

    val protocols = buildList {
        add("all")
        for (i in 0 until protoArr.length()) {
            protoArr.optJSONObject(i)?.optCleanString("protocol")?.takeIf { it.isNotBlank() }?.let { add(it) }
        }
    }.distinct()

    val effectiveProtocol = if (selectedProtocol in protocols) selectedProtocol else "all"

    val volumeBuckets = buildList {
        for (i in 0 until bucketsArr.length()) {
            val b = bucketsArr.optJSONObject(i) ?: continue
            val label = b.optCleanString("label")
            val bytes = if (effectiveProtocol == "all") {
                b.optLong("total", 0L)
            } else {
                val ps = b.optJSONArray("protocols") ?: JSONArray()
                (0 until ps.length()).sumOf { idx ->
                    val p = ps.optJSONObject(idx)
                    if (p?.optCleanString("protocol") == effectiveProtocol) p.optLong("receivedBytes", 0L) else 0L
                }
            }
            add(VolumeBucketPoint(label, bytes))
        }
    }

    val speedSeries = buildList {
        for (i in 0 until speedArr.length()) {
            val pt = speedArr.optJSONObject(i) ?: continue
            val label = pt.optCleanString("label")
            if (effectiveProtocol == "all") {
                add(SpeedSlotPoint(label, pt.optLong("downloadSpeed", 0L), pt.optLong("uploadSpeed", 0L)))
            } else {
                val ps = pt.optJSONArray("protocols") ?: JSONArray()
                var dl = 0L
                var ul = 0L
                for (j in 0 until ps.length()) {
                    val p = ps.optJSONObject(j) ?: continue
                    if (p.optCleanString("protocol") == effectiveProtocol) {
                        dl += p.optLong("downloadSpeed", 0L)
                        ul += p.optLong("uploadSpeed", 0L)
                    }
                }
                add(SpeedSlotPoint(label, dl, ul))
            }
        }
    }

    val totalDownloaded = volumeBuckets.sumOf { it.bytes }
    val maxBucketBytes = volumeBuckets.maxOfOrNull { it.bytes } ?: 0L
    val peakDl = if (effectiveProtocol == "all") {
        maxOf(stats?.optLong("peakDownloadSpeed", 0L) ?: 0L, speedSeries.maxOfOrNull { it.download } ?: 0L)
    } else {
        speedSeries.maxOfOrNull { it.download } ?: 0L
    }
    val avgDl = if (effectiveProtocol == "all") {
        stats?.optLong("avgDownloadSpeed", 0L) ?: 0L
    } else {
        val active = speedSeries.filter { it.download > 0L }
        if (active.isNotEmpty()) active.sumOf { it.download } / active.size else 0L
    }

    val textMeasurer = rememberTextMeasurer()
    val axisLabelStyle = MaterialTheme.typography.labelSmall.copy(
        fontSize = 10.sp,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
    )

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(title = { Text(state.t("app.nav-stats", "Stats")) })

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            item {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (opt in statsRanges) {
                        FilterChip(
                            selected = selectedRange == opt,
                            onClick = { selectedRange = opt },
                            label = { Text(state.t(opt.key, opt.fallback)) },
                        )
                    }
                }
            }

            if (protocols.size > 1) {
                item {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                    ) {
                        for (proto in protocols) {
                            FilterChip(
                                selected = effectiveProtocol == proto,
                                onClick = { selectedProtocol = proto },
                                label = {
                                    Text(
                                        if (proto == "all") {
                                            state.t("app.mobile.all-protocols", "All protocols")
                                        } else {
                                            proto.uppercase()
                                        },
                                    )
                                },
                            )
                        }
                    }
                }
            }

            item {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                ) {
                    KpiCard(
                        title = state.t("stats.received", "Received"),
                        value = RisukoViewModel.formatBytes(totalDownloaded),
                        modifier = Modifier.weight(1f),
                    )
                    KpiCard(
                        title = state.t("app.mobile.peak-speed", "Peak speed"),
                        value = "${RisukoViewModel.formatBytes(peakDl)}/s",
                        modifier = Modifier.weight(1f),
                    )
                    KpiCard(
                        title = state.t("app.mobile.avg-speed", "Average"),
                        value = "${RisukoViewModel.formatBytes(avgDl)}/s",
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            item {
                ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                state.t("stats.volume-chart-label", "Received volume"),
                                style = MaterialTheme.typography.titleMedium,
                            )
                            Text(
                                RisukoViewModel.formatBytes(maxBucketBytes),
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        if (volumeBuckets.isEmpty()) {
                            Text(
                                state.t("stats.loading", "Loading..."),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        } else {
                            val barColor = MaterialTheme.colorScheme.primary
                            val emptyBarColor = MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.45f)
                            val emptyBorderColor = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.55f)
                            val gridColor = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.35f)
                            Canvas(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(176.dp),
                            ) {
                                val labelAreaPx = 22.dp.toPx()
                                val plotTop = 4.dp.toPx()
                                val plotH = (size.height - labelAreaPx - plotTop).coerceAtLeast(1f)
                                val dash = PathEffect.dashPathEffect(floatArrayOf(8f, 6f), 0f)
                                for (step in floatArrayOf(0f, 0.5f, 1f)) {
                                    val y = plotTop + plotH * step
                                    drawLine(
                                        color = gridColor,
                                        start = Offset(0f, y),
                                        end = Offset(size.width, y),
                                        strokeWidth = 1.dp.toPx(),
                                        pathEffect = dash,
                                    )
                                }

                                val maxVal = maxBucketBytes.coerceAtLeast(1L).toFloat()
                                val count = volumeBuckets.size
                                val slotW = size.width / count
                                val barW = (slotW * 0.62f).coerceIn(4.dp.toPx(), 32.dp.toPx())
                                val cornerPx = (barW * 0.28f).coerceIn(2.dp.toPx(), 6.dp.toPx())
                                val corner = CornerRadius(cornerPx, cornerPx)
                                val strokeW = 1.dp.toPx()

                                val centers = FloatArray(count)
                                val widths = FloatArray(count)
                                val labels = ArrayList<String>(count)
                                val layouts = ArrayList<androidx.compose.ui.text.TextLayoutResult>(count)

                                volumeBuckets.forEachIndexed { idx, bucket ->
                                    val center = (idx + 0.5f) * slotW
                                    val left = center - barW * 0.5f
                                    drawRoundRect(
                                        color = emptyBarColor,
                                        topLeft = Offset(left, plotTop),
                                        size = Size(barW, plotH),
                                        cornerRadius = corner,
                                    )
                                    drawRoundRect(
                                        color = emptyBorderColor,
                                        topLeft = Offset(left, plotTop),
                                        size = Size(barW, plotH),
                                        cornerRadius = corner,
                                        style = Stroke(width = strokeW),
                                    )
                                    if (bucket.bytes > 0L) {
                                        val barH = ((bucket.bytes / maxVal) * plotH)
                                            .coerceIn(4.dp.toPx(), plotH)
                                        drawRoundRect(
                                            color = barColor,
                                            topLeft = Offset(left, plotTop + plotH - barH),
                                            size = Size(barW, barH),
                                            cornerRadius = corner,
                                        )
                                    }
                                    val measured = textMeasurer.measure(bucket.label, axisLabelStyle)
                                    centers[idx] = center
                                    widths[idx] = measured.size.width.toFloat()
                                    labels.add(bucket.label)
                                    layouts.add(measured)
                                }

                                val visible = selectAxisLabels(
                                    centers = centers,
                                    widths = widths,
                                    labels = labels,
                                    plotWidth = size.width,
                                    minGap = 6.dp.toPx(),
                                )
                                val labelY = plotTop + plotH + 5.dp.toPx()
                                for (p in visible) {
                                    drawText(
                                        textLayoutResult = layouts[p.index],
                                        topLeft = Offset(p.leftPx, labelY),
                                    )
                                }
                            }
                        }
                    }
                }
            }

            item {
                ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(16.dp),
                        verticalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                state.t("app.mobile.speed-timeline", "Speed timeline"),
                                style = MaterialTheme.typography.titleMedium,
                            )
                            Text(
                                "${RisukoViewModel.formatBytes(speedSeries.maxOfOrNull { maxOf(it.download, it.upload) } ?: 0L)}/s",
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        if (speedSeries.size < 2) {
                            Text(
                                state.t("stats.loading", "Loading..."),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        } else {
                            val dlColor = MaterialTheme.colorScheme.primary
                            val ulColor = MaterialTheme.colorScheme.tertiary
                            val gridColor = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.35f)
                            Canvas(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(168.dp),
                            ) {
                                val labelAreaPx = 22.dp.toPx()
                                val plotTop = 4.dp.toPx()
                                val plotH = (size.height - labelAreaPx - plotTop).coerceAtLeast(1f)
                                val dash = PathEffect.dashPathEffect(floatArrayOf(8f, 6f), 0f)
                                for (step in floatArrayOf(0f, 0.5f, 1f)) {
                                    val y = plotTop + plotH * step
                                    drawLine(
                                        color = gridColor,
                                        start = Offset(0f, y),
                                        end = Offset(size.width, y),
                                        strokeWidth = 1.dp.toPx(),
                                        pathEffect = dash,
                                    )
                                }

                                val maxVal = (speedSeries.maxOfOrNull { maxOf(it.download, it.upload) } ?: 1L)
                                    .coerceAtLeast(1024L)
                                    .toFloat()
                                val denom = (speedSeries.size - 1).toFloat()
                                val dlPath = Path()
                                val ulPath = Path()
                                val centers = FloatArray(speedSeries.size)
                                val widths = FloatArray(speedSeries.size)
                                val labels = ArrayList<String>(speedSeries.size)
                                val layouts = ArrayList<androidx.compose.ui.text.TextLayoutResult>(speedSeries.size)

                                speedSeries.forEachIndexed { idx, pt ->
                                    val x = size.width * (idx / denom)
                                    val dlY = plotTop + plotH - (pt.download / maxVal).coerceIn(0f, 1f) * (plotH - 4f) - 2f
                                    val ulY = plotTop + plotH - (pt.upload / maxVal).coerceIn(0f, 1f) * (plotH - 4f) - 2f
                                    if (idx == 0) {
                                        dlPath.moveTo(x, dlY)
                                        ulPath.moveTo(x, ulY)
                                    } else {
                                        dlPath.lineTo(x, dlY)
                                        ulPath.lineTo(x, ulY)
                                    }
                                    val measured = textMeasurer.measure(pt.label, axisLabelStyle)
                                    centers[idx] = x
                                    widths[idx] = measured.size.width.toFloat()
                                    labels.add(pt.label)
                                    layouts.add(measured)
                                }
                                drawPath(dlPath, color = dlColor, style = Stroke(width = 4f, cap = StrokeCap.Round))
                                drawPath(ulPath, color = ulColor, style = Stroke(width = 3f, cap = StrokeCap.Round))

                                val visible = selectAxisLabels(
                                    centers = centers,
                                    widths = widths,
                                    labels = labels,
                                    plotWidth = size.width,
                                    minGap = 8.dp.toPx(),
                                )
                                val labelY = plotTop + plotH + 5.dp.toPx()
                                for (p in visible) {
                                    drawText(
                                        textLayoutResult = layouts[p.index],
                                        topLeft = Offset(p.leftPx, labelY),
                                    )
                                }
                            }
                        }
                    }
                }
            }

            if (protoArr.length() > 0) {
                item {
                    ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                        Column(
                            modifier = Modifier.padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            Text(state.t("app.mobile.by-protocol", "By protocol"), style = MaterialTheme.typography.titleMedium)
                            for (i in 0 until protoArr.length()) {
                                val p = protoArr.optJSONObject(i) ?: continue
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        p.optCleanString("protocol").uppercase(),
                                        style = MaterialTheme.typography.bodyMedium,
                                        fontWeight = FontWeight.Medium,
                                    )
                                    Text(
                                        RisukoViewModel.formatBytes(p.optLong("receivedBytes", 0L)),
                                        style = MaterialTheme.typography.bodyMedium,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun KpiCard(title: String, value: String, modifier: Modifier = Modifier) {
    ElevatedCard(modifier = modifier) {
        Column(
            modifier = Modifier.padding(12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp),
        ) {
            Text(
                text = title,
                style = MaterialTheme.typography.labelSmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
                maxLines = 1,
            )
            Text(
                text = value,
                style = MaterialTheme.typography.titleSmall,
                fontWeight = FontWeight.SemiBold,
                maxLines = 1,
            )
        }
    }
}
