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
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.PathEffect
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.DrawScope
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.TextLayoutResult
import androidx.compose.ui.text.drawText
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.rememberTextMeasurer
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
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
    texts: Texts,
    viewModel: RisukoViewModel,
) {
    val preset by viewModel.stats.preset.collectAsState()
    val stats by viewModel.stats.timeline.collectAsState()
    var selectedProtocol by remember { mutableStateOf("all") }

    WhileVisible(Unit) { viewModel.stats.watch() }

    val protocolTotals = stats?.protocols.orEmpty()
    val protocols = (listOf("all") + protocolTotals.map { it.protocol }.filter { it.isNotBlank() }).distinct()
    val effectiveProtocol = if (selectedProtocol in protocols) selectedProtocol else "all"

    val volumeBuckets = stats?.buckets.orEmpty().map { bucket ->
        val bytes = if (effectiveProtocol == "all") {
            bucket.total
        } else {
            bucket.protocols.filter { it.protocol == effectiveProtocol }.sumOf { it.receivedBytes }
        }
        VolumeBucketPoint(bucket.label, bytes)
    }

    val speedSeries = stats?.speeds.orEmpty().map { slot ->
        if (effectiveProtocol == "all") {
            SpeedSlotPoint(slot.label, slot.download, slot.upload)
        } else {
            val own = slot.protocols.filter { it.protocol == effectiveProtocol }
            SpeedSlotPoint(slot.label, own.sumOf { it.download }, own.sumOf { it.upload })
        }
    }

    val totalDownloaded = volumeBuckets.sumOf { it.bytes }
    val maxBucketBytes = volumeBuckets.maxOfOrNull { it.bytes } ?: 0L
    val peakDl = if (effectiveProtocol == "all") {
        maxOf(stats?.peakDownloadSpeed ?: 0L, speedSeries.maxOfOrNull { it.download } ?: 0L)
    } else {
        speedSeries.maxOfOrNull { it.download } ?: 0L
    }
    val avgDl = if (effectiveProtocol == "all") {
        stats?.averageDownloadSpeed ?: 0L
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
        TopAppBar(title = { Text(texts.t("app.nav-stats", "Stats")) })

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(Inset.Page),
            verticalArrangement = Arrangement.spacedBy(Gap.Section),
        ) {
            item {
                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                ) {
                    for (opt in statsRanges) {
                        FilterChip(
                            selected = preset == opt.preset,
                            onClick = { viewModel.stats.show(opt.preset) },
                            label = { Text(texts.t(opt.key, opt.fallback)) },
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
                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                    ) {
                        for (proto in protocols) {
                            FilterChip(
                                selected = effectiveProtocol == proto,
                                onClick = { selectedProtocol = proto },
                                label = {
                                    Text(
                                        if (proto == "all") {
                                            texts.t("app.mobile.all-protocols", "All protocols")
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
                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                ) {
                    KpiCard(
                        title = texts.t("stats.received", "Received"),
                        value = texts.size(totalDownloaded),
                        modifier = Modifier.weight(1f),
                    )
                    KpiCard(
                        title = texts.t("app.mobile.peak-speed", "Peak speed"),
                        value = texts.speed(peakDl),
                        modifier = Modifier.weight(1f),
                    )
                    KpiCard(
                        title = texts.t("app.mobile.avg-speed", "Average"),
                        value = texts.speed(avgDl),
                        modifier = Modifier.weight(1f),
                    )
                }
            }

            item {
                ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(Inset.Card),
                        verticalArrangement = Arrangement.spacedBy(Gap.Group),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                texts.t("stats.volume-chart-label", "Received volume"),
                                style = MaterialTheme.typography.titleMedium,
                            )
                            Text(
                                texts.size(maxBucketBytes),
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        if (volumeBuckets.isEmpty()) {
                            Text(
                                texts.t("stats.loading", "Loading..."),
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
                                val plotTop = Gap.Bound.toPx()
                                val plotH = drawChartGrid(gridColor, plotTop, Gap.Region.toPx())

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
                                val layouts = ArrayList<TextLayoutResult>(count)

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

                                drawChartXAxis(centers, widths, labels, layouts, plotTop + plotH + Gap.Bound.toPx(), Gap.Peer.toPx())
                            }
                        }
                    }
                }
            }

            item {
                ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                    Column(
                        modifier = Modifier.padding(Inset.Card),
                        verticalArrangement = Arrangement.spacedBy(Gap.Group),
                    ) {
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            horizontalArrangement = Arrangement.SpaceBetween,
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Text(
                                texts.t("app.mobile.speed-timeline", "Speed timeline"),
                                style = MaterialTheme.typography.titleMedium,
                            )
                            Text(
                                texts.speed(speedSeries.maxOfOrNull { maxOf(it.download, it.upload) } ?: 0L),
                                style = MaterialTheme.typography.labelSmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        if (speedSeries.size < 2) {
                            Text(
                                texts.t("stats.loading", "Loading..."),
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
                                val plotTop = Gap.Bound.toPx()
                                val plotH = drawChartGrid(gridColor, plotTop, Gap.Region.toPx())

                                val maxVal = (speedSeries.maxOfOrNull { maxOf(it.download, it.upload) } ?: 1L)
                                    .coerceAtLeast(1024L)
                                    .toFloat()
                                val denom = (speedSeries.size - 1).toFloat()
                                val dlPath = Path()
                                val ulPath = Path()
                                val centers = FloatArray(speedSeries.size)
                                val widths = FloatArray(speedSeries.size)
                                val labels = ArrayList<String>(speedSeries.size)
                                val layouts = ArrayList<TextLayoutResult>(speedSeries.size)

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

                                drawChartXAxis(centers, widths, labels, layouts, plotTop + plotH + Gap.Bound.toPx(), Gap.Peer.toPx())
                            }
                        }
                    }
                }
            }

            if (protocolTotals.isNotEmpty()) {
                item {
                    ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                        Column(
                            modifier = Modifier.padding(Inset.Card),
                            verticalArrangement = Arrangement.spacedBy(Gap.Peer),
                        ) {
                            Text(texts.t("app.mobile.by-protocol", "By protocol"), style = MaterialTheme.typography.titleMedium)
                            for (p in protocolTotals) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        p.protocol.uppercase(),
                                        style = MaterialTheme.typography.bodyMedium,
                                        fontWeight = FontWeight.Medium,
                                    )
                                    Text(
                                        texts.size(p.receivedBytes),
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

private fun DrawScope.drawChartGrid(
    gridColor: Color,
    plotTop: Float,
    labelAreaPx: Float,
): Float {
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
    return plotH
}

private fun DrawScope.drawChartXAxis(
    centers: FloatArray,
    widths: FloatArray,
    labels: List<String>,
    layouts: List<TextLayoutResult>,
    labelY: Float,
    minGap: Float,
) {
    val visible = selectAxisLabels(
        centers = centers,
        widths = widths,
        labels = labels,
        plotWidth = size.width,
        minGap = minGap,
    )
    for (p in visible) {
        drawText(
            textLayoutResult = layouts[p.index],
            topLeft = Offset(p.leftPx, labelY),
        )
    }
}

@Composable
private fun KpiCard(title: String, value: String, modifier: Modifier = Modifier) {
    ElevatedCard(modifier = modifier) {
        Column(
            modifier = Modifier.padding(Inset.Well),
            verticalArrangement = Arrangement.spacedBy(Gap.Bound),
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
