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
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Path
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import org.json.JSONArray

private data class StatsRangeOption(val label: String, val minutes: Long)

private val statsRanges = listOf(
    StatsRangeOption("24h", 24L * 60L),
    StatsRangeOption("7d", 7L * 24L * 60L),
    StatsRangeOption("30d", 30L * 24L * 60L),
    StatsRangeOption("90d", 90L * 24L * 60L),
    StatsRangeOption("All", 365L * 24L * 60L),
)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun StatsScreen(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
) {
    var selectedRange by remember { mutableStateOf(statsRanges[2]) }
    var selectedProtocol by remember { mutableStateOf("all") }

    LaunchedEffect(selectedRange) {
        viewModel.refreshStats(selectedRange.minutes)
    }

    val stats = state.statsView
    val monthlyArr = stats?.optJSONArray("monthly") ?: JSONArray()
    val speedArr = stats?.optJSONArray("speed") ?: JSONArray()
    val protoArr = stats?.optJSONArray("protocolTotals") ?: JSONArray()

    val protocols = buildList {
        add("all")
        for (i in 0 until protoArr.length()) {
            protoArr.optJSONObject(i)?.optString("protocol")?.takeIf { it.isNotBlank() }?.let { add(it) }
        }
    }.distinct()

    val monthlyPoints = buildList {
        for (i in 0 until monthlyArr.length()) {
            val m = monthlyArr.optJSONObject(i) ?: continue
            val label = m.optString("month")
            val bytes = if (selectedProtocol == "all") {
                m.optLong("total", 0L)
            } else {
                val ps = m.optJSONArray("protocols") ?: JSONArray()
                (0 until ps.length()).sumOf { idx ->
                    val p = ps.optJSONObject(idx)
                    if (p?.optString("protocol") == selectedProtocol) p.optLong("receivedBytes", 0L) else 0L
                }
            }
            add(label to bytes)
        }
    }

    val speedSeries = buildList {
        for (i in 0 until speedArr.length()) {
            val pt = speedArr.optJSONObject(i) ?: continue
            val ps = pt.optJSONArray("protocols") ?: JSONArray()
            var dl = 0L
            var ul = 0L
            for (j in 0 until ps.length()) {
                val p = ps.optJSONObject(j) ?: continue
                if (selectedProtocol == "all" || p.optString("protocol") == selectedProtocol) {
                    dl += p.optLong("downloadSpeed", 0L)
                    ul += p.optLong("uploadSpeed", 0L)
                }
            }
            add(dl to ul)
        }
    }

    val totalDownloaded = monthlyPoints.sumOf { it.second }
    val peakDl = speedSeries.maxOfOrNull { it.first } ?: 0L
    val avgDl = if (speedSeries.isNotEmpty()) speedSeries.sumOf { it.first } / speedSeries.size else 0L

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(title = { Text(state.t("subnav.stats", "Download Stats")) })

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
                            label = { Text(opt.label) },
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
                                selected = selectedProtocol == proto,
                                onClick = { selectedProtocol = proto },
                                label = { Text(if (proto == "all") "All Protocols" else proto.uppercase()) },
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
                        title = "Total Downloaded",
                        value = RisukoViewModel.formatBytes(totalDownloaded),
                        modifier = Modifier.weight(1f),
                    )
                    KpiCard(
                        title = "Peak Speed",
                        value = "${RisukoViewModel.formatBytes(peakDl)}/s",
                        modifier = Modifier.weight(1f),
                    )
                    KpiCard(
                        title = "Average",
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
                        Text("Speed Timeline", style = MaterialTheme.typography.titleMedium)
                        if (speedSeries.isEmpty()) {
                            Text(
                                "No speed samples recorded in this period.",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        } else {
                            val dlColor = MaterialTheme.colorScheme.primary
                            val ulColor = MaterialTheme.colorScheme.tertiary
                            Canvas(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(140.dp),
                            ) {
                                val maxVal = (speedSeries.maxOfOrNull { maxOf(it.first, it.second) } ?: 1L)
                                    .coerceAtLeast(1L)
                                    .toFloat()
                                val stepX = if (speedSeries.size > 1) size.width / (speedSeries.size - 1) else size.width
                                val dlPath = Path()
                                val ulPath = Path()
                                speedSeries.forEachIndexed { idx, (dl, ul) ->
                                    val x = idx * stepX
                                    val dlY = size.height - (dl / maxVal) * size.height
                                    val ulY = size.height - (ul / maxVal) * size.height
                                    if (idx == 0) {
                                        dlPath.moveTo(x, dlY)
                                        ulPath.moveTo(x, ulY)
                                    } else {
                                        dlPath.lineTo(x, dlY)
                                        ulPath.lineTo(x, ulY)
                                    }
                                }
                                drawPath(dlPath, color = dlColor, style = Stroke(width = 4f, cap = StrokeCap.Round))
                                drawPath(ulPath, color = ulColor, style = Stroke(width = 3f, cap = StrokeCap.Round))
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
                        Text("Monthly Volume", style = MaterialTheme.typography.titleMedium)
                        val recent = monthlyPoints.takeLast(12)
                        if (recent.isEmpty()) {
                            Text(
                                "No monthly download history yet.",
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        } else {
                            val barColor = MaterialTheme.colorScheme.primary
                            Canvas(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .height(140.dp),
                            ) {
                                val maxVal = (recent.maxOfOrNull { it.second } ?: 1L).coerceAtLeast(1L).toFloat()
                                val slot = size.width / recent.size
                                val barW = (slot * 0.65f).coerceAtLeast(6f)
                                recent.forEachIndexed { idx, (_, bytes) ->
                                    val barH = ((bytes / maxVal) * size.height).coerceAtLeast(4f)
                                    val left = idx * slot + (slot - barW) / 2f
                                    drawRoundRect(
                                        color = barColor,
                                        topLeft = Offset(left, size.height - barH),
                                        size = Size(barW, barH),
                                        cornerRadius = CornerRadius(6f, 6f),
                                    )
                                }
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                            ) {
                                Text(recent.first().first, style = MaterialTheme.typography.labelSmall)
                                Text(recent.last().first, style = MaterialTheme.typography.labelSmall)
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
                            Text("By Protocol", style = MaterialTheme.typography.titleMedium)
                            for (i in 0 until protoArr.length()) {
                                val p = protoArr.optJSONObject(i) ?: continue
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        p.optString("protocol").uppercase(),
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
