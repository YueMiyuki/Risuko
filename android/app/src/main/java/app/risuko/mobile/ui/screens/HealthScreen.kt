package app.risuko.mobile.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.TextStyle
import app.risuko.mobile.bridge.HealthCategory
import app.risuko.mobile.bridge.HealthCheck
import app.risuko.mobile.bridge.HealthReport
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.BackPage
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.LocalAccents
import app.risuko.mobile.ui.theme.Panel
import app.risuko.mobile.ui.theme.ScreenBar
import app.risuko.mobile.ui.theme.Segmented
import app.risuko.mobile.ui.theme.rememberTick
import kotlinx.coroutines.launch

private enum class HealthPage { Checks, Logs }

private const val RESTART = "restart-engine"
private const val LOGS = "open-log-dir"

// The row of the settings that a fix points at, by the check where the core names only a tab
internal fun settingFor(target: String?, check: String): String? = when {
    target != null && target != "basic" && target != "advanced" -> target
    check == "rpc-secret" -> "rpc-secret"
    check == "ed2k-kad" -> "ed2k-enable-kad"
    check == "listen-port" || check == "dht-listen-port" -> check
    check.endsWith("proxy") -> "proxy"
    check == "download-dir" || check.startsWith("recent-dir-") -> "dir"
    else -> null
}

@Composable
fun HealthScreen(texts: Texts, viewModel: RisukoViewModel, onBack: () -> Unit, onOpenSetting: (String) -> Unit) {
    var page by rememberSaveable { mutableStateOf(HealthPage.Checks) }
    val report by viewModel.health.report.collectAsState()
    val clipboard = LocalClipboardManager.current
    val tick = rememberTick()

    BackPage(onBack) {
        ScreenBar(texts.t("app.mobile.diagnostics-logs"), texts.t("sync.login-back"), onBack) {
            val shown = report
            if (page == HealthPage.Checks && shown != null) {
                IconButton(
                    onClick = {
                        clipboard.setText(AnnotatedString(shown.json))
                        tick()
                        viewModel.showToast(texts.t("about.copied"))
                    },
                ) {
                    Icon(RisukoIcons.ContentCopy, contentDescription = texts.t("app.mobile.copy-json"))
                }
            }
        }
        Segmented(
            listOf(HealthPage.Checks to texts.t("health.title"), HealthPage.Logs to texts.t("health.inspect-logs")),
            page,
            Modifier.padding(horizontal = Inset.Page, vertical = Gap.Peer),
        ) { page = it }
        when (page) {
            HealthPage.Checks -> Checks(texts, viewModel, report, onOpenSetting) { page = HealthPage.Logs }
            HealthPage.Logs -> Logs(texts, viewModel)
        }
    }
}

@Composable
private fun Checks(
    texts: Texts,
    viewModel: RisukoViewModel,
    report: HealthReport?,
    onOpenSetting: (String) -> Unit,
    onOpenLogs: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val isChecking by viewModel.health.isChecking.collectAsState()

    fun fix(check: HealthCheck) {
        when (check.fix) {
            RESTART -> scope.launch {
                val failure = viewModel.settings.restartEngine().exceptionOrNull()?.message
                viewModel.showToast(failure ?: texts.t("app.mobile.engine-restarted"))
                viewModel.health.run(false)
            }
            LOGS -> onOpenLogs()
            else -> settingFor(check.fixTarget, check.id)?.let(onOpenSetting)
        }
    }

    Column(Modifier.fillMaxSize()) {
        if (isChecking) LinearProgressIndicator(Modifier.fillMaxWidth())
        LazyColumn(
            modifier = Modifier.weight(1f).fillMaxWidth(),
            contentPadding = PaddingValues(horizontal = Inset.Page, vertical = Gap.Peer),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            if (report != null) {
                item(key = "overall") {
                    val engine = texts.t(if (report.isEngineRunning) "app.yes" else "app.no")
                    Column(Modifier.padding(horizontal = Inset.Card)) {
                        Status(texts, report.status, MaterialTheme.typography.headlineSmall)
                        Text(
                            "${texts.t("app.mobile.engine-running")}: $engine",
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                items(report.categories, key = { it.id }, contentType = { "category" }) { category ->
                    Category(texts, category, ::fix)
                }
            }
        }
        Row(
            Modifier.fillMaxWidth().padding(horizontal = Inset.Page, vertical = Gap.Group),
            horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
        ) {
            BusyButton(
                texts.t("health.run-all"),
                onClick = { viewModel.health.run(true) },
                modifier = Modifier.weight(1f),
                enabled = !isChecking,
                isTonal = true,
            )
            BusyButton(
                texts.t("app.mobile.quick-check"),
                onClick = { viewModel.health.run(false) },
                modifier = Modifier.weight(1f),
                enabled = !isChecking,
                icon = RisukoIcons.Refresh,
            )
        }
    }
}

@Composable
private fun statusColor(status: String): Color = when (status) {
    "ok" -> LocalAccents.current.success
    "warn" -> LocalAccents.current.warning
    "fail" -> MaterialTheme.colorScheme.error
    else -> MaterialTheme.colorScheme.outline
}

@Composable
private fun Status(texts: Texts, status: String, style: TextStyle) {
    Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
        Box(Modifier.size(Gap.Group).background(statusColor(status), CircleShape))
        Text(texts.t("health.statuses.$status"), style = style)
    }
}

@Composable
private fun Category(texts: Texts, category: HealthCategory, onFix: (HealthCheck) -> Unit) {
    Panel {
        Column(Modifier.padding(Inset.Card), verticalArrangement = Arrangement.spacedBy(Gap.Group)) {
            Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween) {
                Text(
                    texts.t("health.categories.${category.id}"),
                    modifier = Modifier.weight(1f),
                    style = MaterialTheme.typography.titleMedium,
                )
                Status(texts, category.status, MaterialTheme.typography.labelLarge)
            }
            for (check in category.checks) {
                Column {
                    Row(horizontalArrangement = Arrangement.spacedBy(Gap.Group)) {
                        val color = statusColor(check.status)
                        Box(
                            Modifier
                                .padding(top = Gap.Peer)
                                .size(Gap.Peer)
                                .background(color, CircleShape),
                        )
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                            Text(texts.isolate(check.message), style = MaterialTheme.typography.bodyMedium)
                            Text(
                                texts.isolate("${check.id} · ${texts.t("health.statuses.${check.status}")}"),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                    val canFix = check.fix == RESTART || check.fix == LOGS ||
                        (check.fix != null && settingFor(check.fixTarget, check.id) != null)
                    if (canFix) {
                        TextButton(onClick = { onFix(check) }, modifier = Modifier.align(Alignment.End)) {
                            Text(texts.t("health.fixes.${check.fix}"))
                        }
                    }
                }
            }
        }
    }
}
