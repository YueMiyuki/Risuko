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
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.ArrowBack
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Refresh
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
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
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
            title = { Text("Diagnostics & Logs") },
            navigationIcon = {
                IconButton(onClick = onBack) {
                    Icon(Icons.AutoMirrored.Filled.ArrowBack, contentDescription = "Back")
                }
            },
            actions = {
                if (section == 0 && state.healthReport != null) {
                    IconButton(onClick = {
                        clipboard.setText(AnnotatedString(state.healthReport.toString(2)))
                        viewModel.showToast("Health report copied")
                    }) {
                        Icon(Icons.Default.ContentCopy, contentDescription = "Copy report")
                    }
                }
            },
        )

        SingleChoiceSegmentedButtonRow(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 4.dp),
        ) {
            SegmentedButton(
                selected = section == 0,
                onClick = { section = 0 },
                shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2),
                label = { Text("Health Checks") },
            )
            SegmentedButton(
                selected = section == 1,
                onClick = { section = 1 },
                shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2),
                label = { Text("Log Inspector") },
            )
        }

        if (section == 0) {
            val report = state.healthReport
            val categories = report?.optJSONArray("categories") ?: JSONArray()

            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(16.dp),
                verticalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                item {
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        Button(
                            onClick = { viewModel.runHealthChecks(false) },
                            modifier = Modifier.weight(1f),
                        ) {
                            Icon(Icons.Default.Refresh, contentDescription = null, modifier = Modifier.size(18.dp))
                            Spacer(Modifier.width(6.dp))
                            Text("Quick Check")
                        }
                        OutlinedButton(
                            onClick = { viewModel.runHealthChecks(true) },
                            modifier = Modifier.weight(1f),
                        ) {
                            Text("Full Check")
                        }
                    }
                }

                if (report != null) {
                    item {
                        ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                            Row(
                                modifier = Modifier
                                    .fillMaxWidth()
                                    .padding(14.dp),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column {
                                    Text(
                                        text = "Overall: ${report.optString("overallStatus", "ok").uppercase()}",
                                        style = MaterialTheme.typography.titleMedium,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = "Engine running: ${report.optBoolean("engineRunning")}",
                                        style = MaterialTheme.typography.bodySmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                    )
                                }
                                AssistChip(
                                    onClick = {
                                        clipboard.setText(AnnotatedString(report.toString(2)))
                                        viewModel.showToast("JSON report copied")
                                    },
                                    label = { Text("Copy JSON") },
                                )
                            }
                        }
                    }

                    items(categories.length()) { idx ->
                        val cat = categories.optJSONObject(idx) ?: return@items
                        val checks = cat.optJSONArray("checks") ?: JSONArray()
                        ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                            Column(
                                modifier = Modifier.padding(14.dp),
                                verticalArrangement = Arrangement.spacedBy(6.dp),
                            ) {
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Text(
                                        text = cat.optString("id").replace('-', ' ').replaceFirstChar { it.uppercase() },
                                        style = MaterialTheme.typography.titleSmall,
                                        fontWeight = FontWeight.SemiBold,
                                    )
                                    Text(
                                        text = cat.optString("status").uppercase(),
                                        style = MaterialTheme.typography.labelMedium,
                                        color = statusColor(cat.optString("status")),
                                    )
                                }
                                for (cIdx in 0 until checks.length()) {
                                    val c = checks.optJSONObject(cIdx) ?: continue
                                    val st = c.optString("status")
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        Text(
                                            text = "[${st.uppercase()}]",
                                            style = MaterialTheme.typography.labelSmall,
                                            fontFamily = FontFamily.Monospace,
                                            color = statusColor(st),
                                        )
                                        Text(
                                            text = "${c.optString("id")}: ${c.optString("message")}",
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
                    .padding(horizontal = 16.dp, vertical = 8.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                if (state.logFiles.isNotEmpty()) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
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
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                ) {
                    for (lvl in listOf(null, "error", "warn", "info", "debug")) {
                        FilterChip(
                            selected = logLevel == lvl,
                            onClick = { logLevel = lvl },
                            label = { Text(lvl?.uppercase() ?: "ALL") },
                        )
                    }
                }

                OutlinedTextField(
                    value = logSearch,
                    onValueChange = { logSearch = it },
                    modifier = Modifier.fillMaxWidth(),
                    singleLine = true,
                    label = { Text("Filter log entries") },
                )

                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    verticalArrangement = Arrangement.spacedBy(4.dp),
                ) {
                    items(state.logEntries) { entry ->
                        val lvl = entry.optString("level", "info")
                        val ts = entry.optString("timestamp", "")
                        val msg = entry.optString("message", "")
                        Text(
                            text = "${if (ts.isNotBlank()) "$ts " else ""}[${lvl.uppercase()}] $msg",
                            style = MaterialTheme.typography.bodySmall,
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
