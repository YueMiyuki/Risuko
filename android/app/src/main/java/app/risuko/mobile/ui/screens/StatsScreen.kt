package app.risuko.mobile.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.StatsTimeline
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.theme.Chips
import app.risuko.mobile.ui.theme.EmptyState
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.LocalAccents
import app.risuko.mobile.ui.theme.Panel
import app.risuko.mobile.ui.theme.ScreenBar
import app.risuko.mobile.ui.theme.Segmented

private val Presets = listOf("1d", "7d", "30d", "6mo", "1yr")
private const val ALL = "all"

// The chosen range, for one protocol or for all of them
internal class Traffic(
    val bucketLabels: List<String>,
    val volume: List<Long>,
    val slotLabels: List<String>,
    val down: List<Long>,
    val up: List<Long>,
    val received: Long,
    val peakDown: Long,
    val peakUp: Long,
    val averageDown: Long,
) {
    val isEmpty get() = received == 0L && down.all { it == 0L } && up.all { it == 0L }
}

internal fun trafficOf(timeline: StatsTimeline, protocol: String): Traffic {
    val isAll = protocol == ALL
    val volume = timeline.buckets.map { bucket ->
        if (isAll) bucket.total else bucket.protocols.filter { it.protocol == protocol }.sumOf { it.receivedBytes }
    }
    val down = timeline.speeds.map { slot ->
        if (isAll) slot.download else slot.protocols.filter { it.protocol == protocol }.sumOf { it.download }
    }
    val up = timeline.speeds.map { slot ->
        if (isAll) slot.upload else slot.protocols.filter { it.protocol == protocol }.sumOf { it.upload }
    }
    // The core's figures cover every protocol, so one protocol is worked out from its slots
    val busy = down.filter { it > 0 }
    val average = when {
        isAll -> timeline.averageDownloadSpeed
        busy.isEmpty() -> 0
        else -> busy.sum() / busy.size
    }
    val peak = down.maxOrNull() ?: 0
    return Traffic(
        bucketLabels = timeline.buckets.map { it.label },
        volume = volume,
        slotLabels = timeline.speeds.map { it.label },
        down = down,
        up = up,
        received = volume.sum(),
        peakDown = if (isAll) maxOf(peak, timeline.peakDownloadSpeed) else peak,
        peakUp = up.maxOrNull() ?: 0,
        averageDown = average,
    )
}

private fun protocolName(texts: Texts, protocol: String) = when (protocol) {
    "media", "unknown", "other" -> texts.t("stats.protocol-$protocol")
    else -> protocol.uppercase()
}

@Composable
fun StatsScreen(texts: Texts, viewModel: RisukoViewModel) {
    val preset by viewModel.stats.preset.collectAsState()
    val timeline by viewModel.stats.timeline.collectAsState()
    var chosen by rememberSaveable { mutableStateOf(ALL) }
    WhileVisible(Unit) { viewModel.stats.watch() }

    ScreenBar(texts.t("app.nav-stats"))
    Segmented(
        Presets.map { it to texts.t("stats.preset-$it") },
        preset,
        Modifier.padding(horizontal = Inset.Page, vertical = Gap.Peer),
    ) { viewModel.stats.show(it) }

    val answer = timeline
    if (answer == null) {
        LinearProgressIndicator(Modifier.fillMaxWidth().padding(Inset.Page))
        return
    }
    val shown = answer.getOrNull()
    if (shown == null) {
        EmptyState(RisukoIcons.BarChart, texts.t("stats.load-failed"))
        return
    }
    val protocols = shown.protocols.map { it.protocol }.filter { it.isNotBlank() }
    val protocol = chosen.takeIf { it in protocols } ?: ALL
    val traffic = remember(shown, protocol) { trafficOf(shown, protocol) }
    Column(
        Modifier
            .fillMaxSize()
            .verticalScroll(rememberScrollState())
            .padding(horizontal = Inset.Page, vertical = Gap.Peer),
        verticalArrangement = Arrangement.spacedBy(Gap.Group),
    ) {
        if (protocols.size > 1) {
            Chips(
                listOf(ALL to texts.t("app.mobile.all-protocols")) + protocols.map { it to protocolName(texts, it) },
                protocol,
            ) { chosen = it }
        }
        Summary(texts, traffic)
        if (traffic.isEmpty) {
            // The page scrolls, so the empty state needs a height of its own
            EmptyState(RisukoIcons.BarChart, texts.t("stats.empty"), Modifier.height(280.dp))
            return@Column
        }
        SpeedCard(texts, traffic)
        VolumeCard(texts, traffic)
        if (protocols.isNotEmpty()) ProtocolCard(texts, shown)
    }
}

// One line each, so that a number never breaks however large the text is
@Composable
private fun Summary(texts: Texts, traffic: Traffic) {
    Panel {
        Column(Modifier.padding(vertical = Inset.Control)) {
            Figure(texts.t("stats.received"), texts.size(traffic.received))
            Figure(
                texts.t("app.mobile.peak-speed"),
                "↓ ${texts.speed(traffic.peakDown)}\n↑ ${texts.speed(traffic.peakUp)}",
            )
            Figure(texts.t("app.mobile.avg-speed"), texts.speed(traffic.averageDown))
        }
    }
}

@Composable
private fun Figure(title: String, value: String) {
    Row(
        Modifier.fillMaxWidth().padding(horizontal = Inset.Card, vertical = Inset.Control),
        horizontalArrangement = Arrangement.spacedBy(Gap.Section),
    ) {
        Text(
            title,
            modifier = Modifier.weight(1f),
            style = MaterialTheme.typography.bodyLarge,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Text(value, style = MaterialTheme.typography.titleMedium, textAlign = TextAlign.End)
    }
}

@Composable
private fun SpeedCard(texts: Texts, traffic: Traffic) {
    val accents = LocalAccents.current
    Chart(
        title = texts.t("app.mobile.speed-timeline"),
        labels = traffic.slotLabels,
        series = listOf(
            Series("↓ ${texts.t("stats.down")}", traffic.down, accents.download),
            Series("↑ ${texts.t("stats.up")}", traffic.up, accents.upload, isDashed = true),
        ),
        format = texts::speed,
        kind = ChartKind.Lines,
    )
}

@Composable
private fun VolumeCard(texts: Texts, traffic: Traffic) {
    Chart(
        title = texts.t("stats.volume-chart-label"),
        labels = traffic.bucketLabels,
        series = listOf(Series(texts.t("stats.received"), traffic.volume, LocalAccents.current.download)),
        format = texts::size,
        kind = ChartKind.Bars,
    )
}

@Composable
private fun ProtocolCard(texts: Texts, timeline: StatsTimeline) {
    val largest = timeline.protocols.maxOf { it.receivedBytes }.coerceAtLeast(1)
    Panel {
        Column(Modifier.padding(Inset.Card), verticalArrangement = Arrangement.spacedBy(Gap.Group)) {
            Text(texts.t("app.mobile.by-protocol"), style = MaterialTheme.typography.titleMedium)
            for (entry in timeline.protocols) {
                Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                        Text(protocolName(texts, entry.protocol), style = MaterialTheme.typography.bodyMedium)
                        Text(
                            texts.size(entry.receivedBytes),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                    LinearProgressIndicator(
                        progress = { (entry.receivedBytes.toDouble() / largest).toFloat() },
                        modifier = Modifier.fillMaxWidth(),
                        color = LocalAccents.current.download,
                        drawStopIndicator = {},
                    )
                }
            }
        }
    }
}
