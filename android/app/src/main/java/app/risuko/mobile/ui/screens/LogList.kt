package app.risuko.mobile.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextDirection
import app.risuko.mobile.bridge.LogEntry
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.theme.Chips
import app.risuko.mobile.ui.theme.EmptyState
import app.risuko.mobile.ui.theme.Field
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.LocalAccents

private val Levels = listOf(null, "error", "warn", "info", "debug")

@Composable
internal fun Logs(texts: Texts, viewModel: RisukoViewModel) {
    val query by viewModel.health.query.collectAsState()
    val files by viewModel.health.files.collectAsState()
    val entries by viewModel.health.entries.collectAsState()
    WhileVisible(Unit) { viewModel.health.watchLogs() }

    Column(Modifier.fillMaxSize()) {
        Column(Modifier.padding(horizontal = Inset.Page), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
            if (files.size > 1) {
                Chips(files.map { it.name to it.name }, query.file ?: files.first().name) {
                    viewModel.health.show(query.copy(file = it))
                }
            }
            Chips(
                Levels.map { level ->
                    level to texts.t(if (level == null) "health.logs-all-levels" else "health.log-levels.$level")
                },
                query.level,
            ) { viewModel.health.show(query.copy(level = it)) }
        }
        if (entries.isEmpty()) {
            EmptyState(
                RisukoIcons.Search,
                texts.t(if (files.isEmpty()) "health.logs-no-files" else "health.logs-empty"),
                Modifier.weight(1f),
            )
        } else {
            LazyColumn(
                modifier = Modifier.weight(1f).fillMaxWidth(),
                contentPadding = PaddingValues(horizontal = Inset.Page, vertical = Gap.Peer),
                verticalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                items(entries, key = { it.line }, contentType = { "entry" }) { LogLine(it) }
            }
        }
        Field(
            query.search,
            { viewModel.health.show(query.copy(search = it)) },
            label = "",
            placeholder = texts.t("health.logs-search-placeholder"),
            modifier = Modifier.padding(horizontal = Inset.Page, vertical = Gap.Group),
            trailing = {
                IconButton(onClick = { viewModel.health.refreshLogs() }) {
                    Icon(RisukoIcons.Refresh, contentDescription = texts.t("health.logs-refresh"))
                }
            },
        )
    }
}

@Composable
private fun LogLine(entry: LogEntry) {
    val color = when (entry.level.lowercase()) {
        "error" -> MaterialTheme.colorScheme.error
        "warn" -> LocalAccents.current.warning
        "debug", "trace" -> MaterialTheme.colorScheme.onSurfaceVariant
        else -> MaterialTheme.colorScheme.onSurface
    }
    Text(
        "${entry.timestamp} [${entry.level.uppercase()}] ${entry.message}".trim(),
        modifier = Modifier.fillMaxWidth(),
        style = MaterialTheme.typography.bodySmall.copy(
            fontFamily = FontFamily.Monospace,
            textDirection = TextDirection.Ltr,
        ),
        color = color,
    )
}
