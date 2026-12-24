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
import androidx.compose.runtime.LaunchedEffect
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
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import org.json.JSONArray

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun HealthScreen(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
    onBack: () -> Unit,
) {
    val clipboard = LocalClipboardManager.current
    var section by remember { mutableStateOf(0) }
    var selectedLogFile by remember { mutableStateOf<String?>(null) }
    var logLevel by remember { mutableStateOf<String?>(null) }
    var logSearch by remember { mutableStateOf("") }

    LaunchedEffect(section, selectedLogFile, logLevel, logSearch) {
        if (section == 1) {
            viewModel.loadLogs(selectedLogFile, logLevel, logSearch.takeIf { it.isNotBlank() })
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(
            title = { Text(state.t("app.mobile.diagnostics-logs", "Diagnostics & logs")) },
            navigationIcon = {
                IconButton(onClick = onBack) {
                    Icon(
                        RisukoIcons.ArrowBack,
                        contentDescription = state.t("sync.login-back", "Back"),
                    )
                }
            },
            actions = {
                if (section == 0 && state.healthReport != null) {
                    IconButton(onClick = {
                        clipboard.setText(AnnotatedString(state.healthReport.toString(2)))
                        viewModel.showToast(state.t("about.copied", "Copied"))
                    }) {
                        Icon(RisukoIcons.ContentCopy, contentDescription = state.t("app.mobile.copy-json", "Copy JSON"))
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
                label = { Text(state.t("health.title", "Health Checks")) },
            )
            SegmentedButton(
                selected = section == 1,
                onClick = { section = 1 },
                shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2),
                label = { Text(state.t("health.inspect-logs", "Inspect logs")) },
            )
        }

        if (section == 0) {
            val report = state.healthReport
            val categories = report?.optJSONArray("categories") ?: JSONArray()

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
                            onClick = { viewModel.runHealthChecks(false) },
                            modifier = Modifier.weight(1f),
                        ) {
                            Icon(RisukoIcons.Refresh, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(Gap.Peer))
                            Text(state.t("app.mobile.quick-check", "Quick check"))
                        }
                        OutlinedButton(
                            onClick = { viewModel.runHealthChecks(true) },
                            modifier = Modifier.weight(1f),
                        ) {
                            Text(state.t("health.run-all", "Run all checks"))
                        }
                    }
                }

                if (report != null) {
                    val overall = report.optString("overallStatus", "ok").lowercase()
                    val overallLabel = state.t("health.statuses.$overall", overall.uppercase())
                    val engineRunningText = if (report.optBoolean("engineRunning")) {
                        state.t("app.yes", "Yes")
                    } else {
                        state.t("app.no", "No")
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
                                        text = "${state.t("stats.overall", "Overall")}: $overallLabel",
                                        style = MaterialTheme.typography.titleMedium,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = "${state.t("app.mobile.engine-running", "Engine running")}: $engineRunningText",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                AssistChip(
                                    onClick = {
                                        clipboard.setText(AnnotatedString(report.toString(2)))
                                        viewModel.showToast(state.t("about.copied", "Copied"))
                                    },
                                    label = { Text(state.t("app.mobile.copy-json", "Copy JSON")) },
                                )
                            }
                        }
                    }

                    items(categories.length()) { idx ->
                        val cat = categories.optJSONObject(idx) ?: return@items
                        val checks = cat.optJSONArray("checks") ?: JSONArray()
                        val catId = cat.optString("id")
                        val catStatus = cat.optString("status").lowercase()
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
                                        text = state.t(
                                            "health.categories.$catId",
                                            catId.replace('-', ' ').replaceFirstChar { it.uppercase() },
                                        ),
                                        style = MaterialTheme.typography.titleSmall,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = state.t("health.statuses.$catStatus", catStatus.uppercase()),
                                        style = MaterialTheme.typography.labelMedium,
                                        color = statusColor(catStatus),
                                    )
                                }
                                for (cIdx in 0 until checks.length()) {
                                    val c = checks.optJSONObject(cIdx) ?: continue
                                    val st = c.optString("status").lowercase()
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                                    ) {
                                        Text(
                                            text = "[${state.t("health.statuses.$st", st.uppercase())}]",
                                            style = MaterialTheme.typography.labelSmall,
                                            fontFamily = FontFamily.Monospace,
                                            color = statusColor(st),
                                        )
                                        Text(
                                            text = state.isolate("${c.optString("id")}: ${c.optString("message")}"),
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
                if (state.logFiles.isNotEmpty()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                    ) {
                        for (file in state.logFiles) {
                            val name = file.optString("name")
                            FilterChip(
                                selected = (selectedLogFile ?: state.logFiles.first().optString("name")) == name,
                                onClick = { selectedLogFile = name },
                                label = { Text(name) },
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
                            selected = logLevel == lvl,
                            onClick = { logLevel = lvl },
                            label = {
                                Text(
                                    if (lvl == null) {
                                        state.t("health.logs-all-levels", "All levels")
                                    } else {
                                        state.t("health.log-levels.$lvl", lvl.uppercase())
                                    },
                                )
                            },
                        )
                    }
                }

                OutlinedTextField(
                    value = logSearch,
                    onValueChange = { logSearch = it },
                    modifier = Modifier.fillMaxWidth(),
                    singleLine = true,
                    label = { Text(state.t("health.logs-search-placeholder", "Filter messages...")) },
                )

                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    verticalArrangement = Arrangement.spacedBy(Gap.Bound),
                ) {
                    if (state.logEntries.isEmpty()) {
                        item {
                            Text(
                                state.t("health.logs-empty", "No log entries match the current filters"),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                    items(state.logEntries) { entry ->
                        val lvl = entry.optCleanString("level", "info")
                        val ts = entry.optCleanString("timestamp", "")
                        val msg = entry.optCleanString("message", "")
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
