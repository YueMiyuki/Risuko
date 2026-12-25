package app.risuko.mobile.ui.screens

import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.WhileVisible
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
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
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextDirection
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HealthScreen(
    texts: Texts,
    viewModel: RisukoViewModel,
    onBack: () -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    var section by remember { mutableStateOf(0) }
    val report by viewModel.health.report.collectAsState()
    val query by viewModel.health.query.collectAsState()
    val logFiles by viewModel.health.files.collectAsState()
    val logEntries by viewModel.health.entries.collectAsState()

    if (section == 1) {
        WhileVisible(Unit) { viewModel.health.watchLogs() }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(
            title = { Text(texts.t("app.mobile.diagnostics-logs", "Diagnostics & logs")) },
            navigationIcon = {
                IconButton(onClick = onBack) {
                    Icon(
                        RisukoIcons.ArrowBack,
                        contentDescription = texts.t("sync.login-back", "Back"),
                    )
                }
            },
            actions = {
                val shown = report
                if (section == 0 && shown != null) {
                    IconButton(onClick = {
                        clipboard.setText(AnnotatedString(shown.json))
                        viewModel.showToast(texts.t("about.copied", "Copied"))
                    }) {
                        Icon(RisukoIcons.ContentCopy, contentDescription = texts.t("app.mobile.copy-json", "Copy JSON"))
                    }
                }
            },
        )

        SingleChoiceSegmentedButtonRow(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = Inset.Page, vertical = Gap.Bound),
        ) {
            SegmentedButton(
                selected = section == 0,
                onClick = { section = 0 },
                shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2),
                label = { Text(texts.t("health.title", "Health Checks")) },
            )
            SegmentedButton(
                selected = section == 1,
                onClick = { section = 1 },
                shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2),
                label = { Text(texts.t("health.inspect-logs", "Inspect logs")) },
            )
        }

        if (section == 0) {
            val shown = report
            val categories = shown?.categories.orEmpty()

            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(Inset.Page),
                verticalArrangement = Arrangement.spacedBy(Gap.Group),
            ) {
                item {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                    ) {
                        Button(
                            onClick = { viewModel.health.run(false) },
                            modifier = Modifier.weight(1f),
                        ) {
                            Icon(RisukoIcons.Refresh, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(Gap.Peer))
                            Text(texts.t("app.mobile.quick-check", "Quick check"))
                        }
                        OutlinedButton(
                            onClick = { viewModel.health.run(true) },
                            modifier = Modifier.weight(1f),
                        ) {
                            Text(texts.t("health.run-all", "Run all checks"))
                        }
                    }
                }

                if (shown != null) {
                    val overall = shown.status.ifBlank { "ok" }
                    val overallLabel = texts.t("health.statuses.$overall", overall.uppercase())
                    val engineRunningText = if (shown.isEngineRunning) {
                        texts.t("app.yes", "Yes")
                    } else {
                        texts.t("app.no", "No")
                    }
                    item {
                        ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(Inset.Card),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column {
                                    Text(
                                        text = "${texts.t("stats.overall", "Overall")}: $overallLabel",
                                        style = MaterialTheme.typography.titleMedium,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = "${texts.t("app.mobile.engine-running", "Engine running")}: $engineRunningText",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                AssistChip(
                                    onClick = {
                                        clipboard.setText(AnnotatedString(shown.json))
                                        viewModel.showToast(texts.t("about.copied", "Copied"))
                                    },
                                    label = { Text(texts.t("app.mobile.copy-json", "Copy JSON")) },
                                )
                            }
                        }
                    }

                    items(categories) { category ->
                        val catId = category.id
                        val catStatus = category.status
                        ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                            Column(
                                modifier = Modifier.padding(Inset.Card),
                                verticalArrangement = Arrangement.spacedBy(Gap.Peer),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        text = texts.t(
                                            "health.categories.$catId",
                                            catId.replace('-', ' ').replaceFirstChar { it.uppercase() },
                                        ),
                                        style = MaterialTheme.typography.titleSmall,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = texts.t("health.statuses.$catStatus", catStatus.uppercase()),
                                        style = MaterialTheme.typography.labelMedium,
                                        color = statusColor(catStatus),
                                    )
                                }
                                for (check in category.checks) {
                                    val st = check.status
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                                    ) {
                                        Text(
                                            text = "[${texts.t("health.statuses.$st", st.uppercase())}]",
                                            style = MaterialTheme.typography.labelSmall,
                                            fontFamily = FontFamily.Monospace,
                                            color = statusColor(st),
                                        )
                                        Text(
                                            text = texts.isolate("${check.id}: ${check.message}"),
                                            style = MaterialTheme.typography.bodySmall,
                                            modifier = Modifier.weight(1f),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        } else {
            Column(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(horizontal = Inset.Page, vertical = Gap.Peer),
                verticalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                if (logFiles.isNotEmpty()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                    ) {
                        for (file in logFiles) {
                            FilterChip(
                                selected = (query.file ?: logFiles.first().name) == file.name,
                                onClick = { viewModel.health.show(query.copy(file = file.name)) },
                                label = { Text(file.name) },
                            )
                        }
                    }
                }

                Row(
                    modifier = Modifier
                        .fillMaxWidth()
                        .horizontalScroll(rememberScrollState()),
                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                ) {
                    for (lvl in listOf(null, "error", "warn", "info", "debug")) {
                        FilterChip(
                            selected = query.level == lvl,
                            onClick = { viewModel.health.show(query.copy(level = lvl)) },
                            label = {
                                Text(
                                    if (lvl == null) {
                                        texts.t("health.logs-all-levels", "All levels")
                                    } else {
                                        texts.t("health.log-levels.$lvl", lvl.uppercase())
                                    },
                                )
                            },
                        )
                    }
                }

                OutlinedTextField(
                    value = query.search,
                    onValueChange = { viewModel.health.show(query.copy(search = it)) },
                    modifier = Modifier.fillMaxWidth(),
                    singleLine = true,
                    label = { Text(texts.t("health.logs-search-placeholder", "Filter messages...")) },
                )

                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    verticalArrangement = Arrangement.spacedBy(Gap.Bound),
                ) {
                    if (logEntries.isEmpty()) {
                        item {
                            Text(
                                texts.t("health.logs-empty", "No log entries match the current filters"),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                    items(logEntries) { entry ->
                        val lvl = entry.level
                        val ts = entry.timestamp
                        val msg = entry.message
                        Text(
                            text = "${if (ts.isNotBlank()) "$ts " else ""}[${lvl.uppercase()}] $msg",
                            modifier = Modifier.fillMaxWidth(),
                            style = MaterialTheme.typography.bodySmall.copy(textDirection = TextDirection.Ltr),
                            fontFamily = FontFamily.Monospace,
                            color = when (lvl.lowercase()) {
                                "error" -> MaterialTheme.colorScheme.error
                                "warn" -> MaterialTheme.colorScheme.tertiary
                                else -> MaterialTheme.colorScheme.onSurface
                            },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun statusColor(status: String) = when (status.lowercase()) {
    "fail" -> MaterialTheme.colorScheme.error
    "warn" -> MaterialTheme.colorScheme.tertiary
    "ok" -> MaterialTheme.colorScheme.primary
    else -> MaterialTheme.colorScheme.onSurfaceVariant
}
