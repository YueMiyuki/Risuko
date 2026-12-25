package app.risuko.mobile.ui.tasks

import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.Mirror
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskDetail
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.TorrentInfo
import app.risuko.mobile.bridge.formatBytes
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import java.text.DateFormat
import java.util.Date
import java.util.Locale

private class Fact(val label: String, val value: String, val run: (() -> Unit)? = null)

private fun TorrentInfo.pieceCount() = if (pieces > 0) "$pieces × ${formatBytes(pieceLength)}" else null

private fun facts(detail: TaskDetail, texts: Texts, copy: (String) -> Unit, openFolder: () -> Unit): List<Fact> {
    val task = detail.task
    fun fact(key: String, fallback: String, value: String) = Fact(texts.t(key, fallback), texts.isolate(value))
    fun copyable(key: String, fallback: String, value: String) =
        Fact(texts.t(key, fallback), texts.isolate(value)) { copy(value) }

    val torrent = detail.torrent
    val ratio = task.uploaded.toDouble() / task.completed.coerceAtLeast(1)
    return listOfNotNull(
        task.dir.takeIf { it.isNotBlank() }?.let {
            Fact(texts.t("task.task-dir", "Save to"), texts.isolate(it), openFolder)
        },
        task.connections.takeIf { task.state.isRunning }?.let {
            fact("task.task-connections", "Connections", it.toString())
        },
        task.seeders.takeIf { task.canShare && task.state.isRunning }?.let {
            fact("task.task-num-seeders", "Seeders", it.toString())
        },
        if (task.canShare) {
            Fact(
                "${texts.t("task.task-upload-length", "Uploaded")} · ${texts.t("task.task-ratio", "Ratio")}",
                "${texts.size(task.uploaded)} · ${texts.isolate(String.format(Locale.US, "%.2f", ratio))}",
            )
        } else {
            null
        },
        torrent?.hash?.let { copyable("task.task-info-hash", "Hash", it) },
        torrent?.hashV2?.let { copyable("task.task-info-hash-v2", "Hash v2", it) },
        torrent?.version?.let { fact("task.task-meta-version", "Meta version", it) },
        // The piece map says it above itself
        torrent?.pieceCount()?.takeIf { detail.pieces.isEmpty() }?.let {
            fact("task.task-num-pieces", "Pieces", it)
        },
        torrent?.createdAt?.let {
            val locale = Locale.forLanguageTag(texts.locale)
            val date = DateFormat.getDateTimeInstance(DateFormat.MEDIUM, DateFormat.SHORT, locale)
            fact("task.task-bittorrent-creation-date", "Creation date", date.format(Date(it * 1000)))
        },
        torrent?.comment?.let { copyable("task.task-bittorrent-comment", "Comment", it) },
        copyable("task.task-gid", "GID", task.gid),
    )
}

@Composable
internal fun GeneralTab(task: TaskView, detail: TaskDetail?, texts: Texts, viewModel: RisukoViewModel) {
    val context = LocalContext.current
    val rows = detail?.let {
        facts(
            it,
            texts,
            copy = { value ->
                context.copyText(value)
                viewModel.showToast(texts.t("share.copied", "Copied"))
            },
            openFolder = { showFolder(context, task.dir, viewModel, texts) },
        )
    }.orEmpty()
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(Inset.Page),
        verticalArrangement = Arrangement.spacedBy(Gap.Section),
    ) {
        val problem = task.error?.message?.takeIf { it.isNotBlank() }
        if (problem != null) item { Problem(texts.isolate(problem)) }
        if (detail != null && (detail.downloadHistory + detail.uploadHistory).any { it > 0 }) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    val label = texts.t("app.mobile.speed-history-60s", "60s speed history")
                    Text(label, style = MaterialTheme.typography.labelLarge)
                    SpeedChart(detail.downloadHistory, if (task.canShare) detail.uploadHistory else emptyList(), label)
                }
            }
        }
        if (detail != null && detail.pieces.isNotEmpty()) {
            item {
                Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    val label = texts.t("app.mobile.piece-grid", "Pieces")
                    val count = detail.torrent?.pieceCount()
                    Text(
                        listOfNotNull(label, count?.let(texts::isolate)).joinToString(" · "),
                        style = MaterialTheme.typography.labelLarge,
                    )
                    PieceMap(detail.pieces, label)
                }
            }
        }
        if (detail != null && detail.mirrors.size > 1) {
            item { Text(texts.t("task.edit-mirrors", "Mirrors"), style = MaterialTheme.typography.labelLarge) }
            items(detail.mirrors) { mirror ->
                MirrorRow(mirror, texts) {
                    context.copyText(mirror.uri)
                    viewModel.showToast(texts.t("task.copy-link-success", "Successfully copied link"))
                }
            }
        }
        items(rows) { fact ->
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .then(fact.run?.let { Modifier.clickable(onClick = it).heightIn(min = 48.dp) } ?: Modifier),
                verticalArrangement = Arrangement.spacedBy(Gap.Bound, Alignment.CenterVertically),
            ) {
                Text(
                    fact.label,
                    style = MaterialTheme.typography.labelMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
                Text(fact.value, style = MaterialTheme.typography.bodyMedium)
            }
        }
    }
}

@Composable
private fun Problem(text: String) {
    Surface(
        color = MaterialTheme.colorScheme.errorContainer,
        contentColor = MaterialTheme.colorScheme.onErrorContainer,
        shape = MaterialTheme.shapes.small,
    ) {
        Text(text, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.fillMaxWidth().padding(Inset.Well))
    }
}

@Composable
private fun MirrorRow(mirror: Mirror, texts: Texts, onCopy: () -> Unit) {
    val state = when (mirror.state) {
        "active" -> texts.speed(mirror.speed)
        "failing" -> texts.t("task.mirror-failing", "Failing")
        else -> texts.t("task.mirror-idle", "Not in use")
    }
    Row(
        modifier = Modifier.fillMaxWidth().clickable(onClick = onCopy).heightIn(min = 48.dp),
        horizontalArrangement = Arrangement.spacedBy(Gap.Group),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Text(
            texts.isolate(mirror.label),
            style = MaterialTheme.typography.bodyMedium,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.weight(1f),
        )
        Text(
            listOfNotNull(
                mirror.completed.takeIf { it > 0 }?.let(texts::size),
                state,
                mirror.connections.takeIf { it > 0 }?.let { texts.isolate("× $it") },
            ).joinToString(" · "),
            style = MaterialTheme.typography.bodySmall,
            color = if (mirror.state == "failing") {
                MaterialTheme.colorScheme.error
            } else {
                MaterialTheme.colorScheme.onSurfaceVariant
            },
        )
    }
}
