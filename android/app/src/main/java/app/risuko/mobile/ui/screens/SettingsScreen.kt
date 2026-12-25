package app.risuko.mobile.ui.screens

import android.os.Build
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.text.KeyboardOptions
import app.risuko.mobile.ui.RisukoIcons
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.ExposedDropdownMenuBox
import androidx.compose.material3.ExposedDropdownMenuDefaults
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.MenuAnchorType
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import app.risuko.mobile.ScheduleAlarm
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.bridge.optNullableString
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

private enum class SettingsTab(val key: String, val fallback: String) {
    Basic("preferences.basic", "Basic"),
    Network("app.mobile.tab-network", "Network"),
    BitTorrent("preferences.bt-settings", "BitTorrent"),
    Usenet("preferences.usenet", "Usenet"),
    Sync("sync.cloud-sync", "Cloud Sync"),
    Maintenance("app.mobile.tab-system", "System"),
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun SettingsScreen(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onOpenLogin: () -> Unit,
    onOpenHealth: () -> Unit,
    onOpenAbout: () -> Unit,
    onRequestStorageAccess: () -> Boolean,
) {
    val scope = rememberCoroutineScope()
    val cfg = state.config
    var activeTab by remember { mutableStateOf(SettingsTab.Basic) }
    var searchQuery by remember { mutableStateOf("") }
    var searchHits by remember { mutableStateOf<List<JSONObject>>(emptyList()) }
    var localeMenuExpanded by remember { mutableStateOf(false) }
    val context = LocalContext.current
    var startsOnTime by remember { mutableStateOf(ScheduleAlarm.canSchedule(context)) }
    LifecycleResumeEffect(Unit) {
        startsOnTime = ScheduleAlarm.canSchedule(context)
        onPauseOrDispose {}
    }

    val httpProxy = cfg.optJSONObject("proxy")?.optJSONObject("http")
    val archiveLimitsObj = cfg.optJSONObject("usenet-archive-limits")
    var downloadDir by remember(cfg) { mutableStateOf(cfg.optCleanString("dir", "")) }
    var maxConcurrent by remember(cfg) { mutableStateOf(cfg.optCleanString("max-concurrent-downloads", "5")) }
    var split by remember(cfg) { mutableStateOf(cfg.optCleanString("split", "16")) }
    var dlLimit by remember(cfg) { mutableStateOf(cfg.optCleanString("max-overall-download-limit", "0")) }
    var ulLimit by remember(cfg) { mutableStateOf(cfg.optCleanString("max-overall-upload-limit", "0")) }
    var proxyServer by remember(cfg) { mutableStateOf(httpProxy?.optCleanString("server", "") ?: "") }
    var proxyBypass by remember(cfg) { mutableStateOf(httpProxy?.optCleanString("bypass", "") ?: "") }
    val savedTracker = cfg.optCleanString("bt-tracker", "")
    val savedListenPort = cfg.optCleanString("listen-port", "21301")
    var btTracker by remember(savedTracker) { mutableStateOf(savedTracker) }
    var listenPort by remember(savedListenPort) { mutableStateOf(savedListenPort) }
    val savedSeedRatio = cfg.optCleanString("seed-ratio", "1")
    val savedSeedTime = cfg.optCleanString("seed-time", "0")
    var seedRatio by remember(savedSeedRatio) { mutableStateOf(savedSeedRatio) }
    var seedTime by remember(savedSeedTime) { mutableStateOf(savedSeedTime) }
    var rpcPort by remember(cfg) { mutableStateOf(cfg.optCleanString("rpc-listen-port", "16800")) }
    var rpcSecret by remember(cfg) { mutableStateOf(cfg.optCleanString("rpc-secret", "")) }
    var rpcAllowOriginAll by remember(cfg) { mutableStateOf(cfg.optBoolean("rpc-allow-origin-all", false)) }
    var userAgent by remember(cfg) { mutableStateOf(cfg.optCleanString("user-agent", "")) }
    var logLevel by remember(cfg) { mutableStateOf(cfg.optCleanString("log-level", "warn")) }
    var archiveMaxEntries by remember(cfg) {
        mutableStateOf(
            archiveLimitsObj?.optCleanString("maxEntries", "100000")?.ifBlank { "100000" }
                ?: "100000",
        )
    }
    var archiveMaxExpandedBytes by remember(cfg) {
        val defaultVal = (256L * 1024L * 1024L * 1024L).toString()
        mutableStateOf(
            archiveLimitsObj?.optCleanString("maxExpandedBytes")
                ?.ifBlank { archiveLimitsObj.optCleanString("maxTotalBytes", defaultVal) }
                ?.ifBlank { defaultVal }
                ?: defaultVal,
        )
    }
    var archiveMaxEntryBytes by remember(cfg) {
        val defaultVal = (64L * 1024L * 1024L * 1024L).toString()
        mutableStateOf(
            archiveLimitsObj?.optCleanString("maxEntryBytes", defaultVal)?.ifBlank { defaultVal }
                ?: defaultVal,
        )
    }
    var archiveMaxCompressionRatio by remember(cfg) {
        mutableStateOf(
            archiveLimitsObj?.optCleanString("maxCompressionRatio")
                ?.ifBlank { archiveLimitsObj.optCleanString("maxRatio", "1000") }
                ?.ifBlank { "1000" }
                ?: "1000",
        )
    }
    var archiveFreeSpaceReserveBytes by remember(cfg) {
        val defaultVal = (2L * 1024L * 1024L * 1024L).toString()
        mutableStateOf(
            archiveLimitsObj?.optCleanString("freeSpaceReserveBytes")
                ?.ifBlank { archiveLimitsObj.optCleanString("minFreeBytes", defaultVal) }
                ?.ifBlank { defaultVal }
                ?: defaultVal,
        )
    }
    var archiveMaxActiveSeconds by remember(cfg) {
        mutableStateOf(
            archiveLimitsObj?.optCleanString("maxActiveSeconds")
                ?.ifBlank { archiveLimitsObj.optCleanString("maxActiveSecs", "7200") }
                ?.ifBlank { "7200" }
                ?: "7200",
        )
    }

    var usenetHost by remember { mutableStateOf("") }
    var usenetPort by remember { mutableStateOf("563") }
    var usenetTls by remember { mutableStateOf(true) }
    var usenetUser by remember { mutableStateOf("") }
    var usenetPass by remember { mutableStateOf("") }
    var usenetTestResult by remember { mutableStateOf<String?>(null) }
    var trackerSyncBusy by remember { mutableStateOf(false) }
    var usenetTestBusy by remember { mutableStateOf(false) }
    var cloudSyncBusy by remember { mutableStateOf(false) }
    var engineRestartBusy by remember { mutableStateOf(false) }
    var resetSessionBusy by remember { mutableStateOf(false) }
    var confirmResetSession by remember { mutableStateOf(false) }

    fun buildProxyPatch(enable: Boolean, server: String, bypass: String): JSONObject {
        val existingProxy = cfg.optJSONObject("proxy")
        val proxy = if (existingProxy != null) JSONObject(existingProxy.toString()) else JSONObject()
        val existingHttp = proxy.optJSONObject("http")
        val http = if (existingHttp != null) JSONObject(existingHttp.toString()) else JSONObject()
        http.put("enable", enable)
        http.put("server", server)
        http.put("bypass", bypass)
        proxy.put("http", http)
        return proxy
    }

    LaunchedEffect(searchQuery) {
        if (searchQuery.isBlank()) {
            searchHits = emptyList()
        } else {
            val arr = RisukoBridge.call("search_preferences", JSONObject().put("query", searchQuery))
                .getOrNull() as? JSONArray
            searchHits = buildList {
                if (arr != null) {
                    for (i in 0 until arr.length()) arr.optJSONObject(i)?.let { add(it) }
                }
            }
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(title = { Text(state.t("subnav.preferences", "Preferences").trimEnd('.', '…')) })

        OutlinedTextField(
            value = searchQuery,
            onValueChange = { searchQuery = it },
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = Inset.Page, vertical = Gap.Bound),
            singleLine = true,
            leadingIcon = { Icon(RisukoIcons.Search, contentDescription = null) },
            trailingIcon = {
                if (searchQuery.isNotEmpty()) {
                    IconButton(onClick = { searchQuery = "" }) {
                        Icon(
                            RisukoIcons.Close,
                            contentDescription = state.t("preferences.search-clear", "Clear search"),
                        )
                    }
                }
            },
            placeholder = { Text(state.t("preferences.search-placeholder", "Search all preferences")) },
        )

        if (searchQuery.isNotBlank()) {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(Inset.Page),
                verticalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                if (searchHits.isEmpty()) {
                    item {
                        Text(
                            state.t("preferences.search-no-results", "No matching settings found"),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                items(searchHits.size) { idx ->
                    val hit = searchHits[idx]
                    val hitId = hit.optString("id")
                    val targetTab = when (hitId) {
                        "enable-seeding", "keep-seeding", "seed-ratio", "seed-time", "bt-tracker", "listen-port" -> SettingsTab.BitTorrent
                        "app-log-path" -> SettingsTab.Maintenance
                        "rpc-listen-port",
                        "rpc-allow-origin-all",
                        "rpc-allow-any-dir",
                        "proxy",
                        "doh-enable",
                        "user-agent",
                        "max-concurrent-downloads",
                        "split",
                        "max-overall-download-limit",
                        "max-overall-upload-limit",
                        -> SettingsTab.Network
                        else -> when (hit.optString("tab")) {
                            "usenet" -> SettingsTab.Usenet
                            "sync", "cloud-sinks" -> SettingsTab.Sync
                            "advanced" -> SettingsTab.Network
                            else -> SettingsTab.Basic
                        }
                    }
                    ElevatedCard(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                activeTab = targetTab
                                searchQuery = ""
                            },
                    ) {
                        Column(modifier = Modifier.padding(Inset.Card)) {
                            Text(hit.optString("label"), style = MaterialTheme.typography.titleSmall)
                            Text(
                                state.t(targetTab.key, targetTab.fallback),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                    }
                }
            }
            return
        }

        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = Inset.Page, vertical = Gap.Peer),
            horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
        ) {
            for (tab in SettingsTab.entries) {
                FilterChip(
                    selected = activeTab == tab,
                    onClick = { activeTab = tab },
                    label = { Text(state.t(tab.key, tab.fallback)) },
                )
            }
        }

        AnimatedContent(
            targetState = activeTab,
            transitionSpec = { fadeIn(tween(160)) togetherWith fadeOut(tween(120)) },
            label = "settings-tab-content",
        ) { currentTab ->
        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(Inset.Page),
            verticalArrangement = Arrangement.spacedBy(Gap.Section),
        ) {
            when (currentTab) {
                SettingsTab.Basic -> {
                    item {
                        SectionCard(state.t("preferences.appearance", "Appearance")) {
                            val themeOptions = listOf(
                                "auto" to state.t("preferences.theme-auto", "Auto"),
                                "light" to state.t("preferences.theme-light", "Light"),
                                "dark" to state.t("preferences.theme-dark", "Dark"),
                            )
                            SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                                themeOptions.forEachIndexed { idx, (key, label) ->
                                    SegmentedButton(
                                        selected = state.themePref == key,
                                        onClick = { viewModel.savePreference(JSONObject().put("theme", key)) },
                                        shape = SegmentedButtonDefaults.itemShape(idx, themeOptions.size),
                                        label = { Text(label) },
                                    )
                                }
                            }
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                ToggleRow(
                                    label = state.t("app.mobile.dynamic-color", "Material You dynamic color"),
                                    checked = state.dynamicColor,
                                    onCheckedChange = { viewModel.setDynamicColor(it) },
                                )
                            }
                            val autoLabel = state.t("preferences.theme-auto", "Auto")
                            val currentLocaleLabel = state.availableLocales.find { it.tag == state.locale }?.label ?: state.locale
                            val currentLabel = if (state.localePref.equals("auto", ignoreCase = true)) {
                                "$autoLabel ($currentLocaleLabel)"
                            } else {
                                currentLocaleLabel
                            }
                            ExposedDropdownMenuBox(
                                expanded = localeMenuExpanded,
                                onExpandedChange = { localeMenuExpanded = it },
                            ) {
                                OutlinedTextField(
                                    value = currentLabel,
                                    onValueChange = {},
                                    readOnly = true,
                                    label = { Text(state.t("preferences.language", "Language")) },
                                    trailingIcon = { ExposedDropdownMenuDefaults.TrailingIcon(localeMenuExpanded) },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .menuAnchor(MenuAnchorType.PrimaryNotEditable),
                                )
                                ExposedDropdownMenu(
                                    expanded = localeMenuExpanded,
                                    onDismissRequest = { localeMenuExpanded = false },
                                ) {
                                    DropdownMenuItem(
                                        text = { Text(autoLabel) },
                                        onClick = {
                                            localeMenuExpanded = false
                                            viewModel.savePreference(JSONObject().put("locale", "auto"))
                                        },
                                    )
                                    for (loc in state.availableLocales) {
                                        DropdownMenuItem(
                                            text = { Text("${loc.label} (${loc.tag})") },
                                            onClick = {
                                                localeMenuExpanded = false
                                                viewModel.savePreference(JSONObject().put("locale", loc.tag))
                                            },
                                        )
                                    }
                                }
                            }
                        }
                    }

                    item {
                        SectionCard(state.t("preferences.storage", "Storage")) {
                            OutlinedTextField(
                                value = downloadDir,
                                onValueChange = { downloadDir = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.default-dir", "Default Path")) },
                                trailingIcon = {
                                    IconButton(onClick = {
                                        onPickDirectory { d ->
                                            if (!d.isNullOrBlank()) {
                                                downloadDir = d
                                                viewModel.savePreference(JSONObject().put("dir", d))
                                            }
                                        }
                                    }) {
                                        Icon(
                                            RisukoIcons.FolderOpen,
                                            contentDescription = state.t("app.browse", "Browse"),
                                        )
                                    }
                                },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = {
                                    viewModel.savePreference(JSONObject().put("dir", downloadDir)) {
                                        viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                    }
                                }) {
                                    Text(state.t("app.save", "Save"))
                                }
                                OutlinedButton(onClick = {
                                    val granted = onRequestStorageAccess()
                                    if (granted) {
                                        viewModel.showToast(
                                            state.t("app.mobile.storage-access-granted", "All-files access already granted"),
                                        )
                                    }
                                }) {
                                    Text(state.t("app.mobile.storage-access", "Storage access"))
                                }
                            }
                            ToggleRow(
                                label = state.t("preferences.auto-resume-all", "Automatically resume all unfinished tasks"),
                                checked = cfg.optBoolean("resume-all-when-app-launched", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("resume-all-when-app-launched", it)) },
                            )
                            ToggleRow(
                                label = state.t("preferences.auto-retry", "Auto-retry failed tasks"),
                                checked = cfg.optBoolean("auto-retry", true),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("auto-retry", it)) },
                            )
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                ToggleRow(
                                    label = state.t("app.mobile.exact-alarm-setting", "Start scheduled downloads on time"),
                                    checked = startsOnTime,
                                    hint = state.t(
                                        "app.mobile.exact-alarm-hint",
                                        "Opens \"Alarms & reminders\" in the system settings. When off, scheduled downloads may start late or be missed.",
                                    ),
                                    onCheckedChange = {
                                        if (!ScheduleAlarm.openSettings(context)) {
                                            viewModel.showToast(
                                                state.t("app.mobile.exact-alarm-open-failed", "Couldn't open the settings"),
                                            )
                                        }
                                    },
                                )
                            }
                            ToggleRow(
                                label = state.t(
                                    "preferences.prevent-sleep-while-downloading",
                                    "Prevent system sleep while downloading",
                                ),
                                checked = cfg.optBoolean("prevent-sleep-while-downloading", true),
                                hint = state.t(
                                    "app.mobile.prevent-sleep-hint",
                                    "Downloads go on while the screen is off. This uses more battery.",
                                ),
                                onCheckedChange = {
                                    viewModel.savePreference(JSONObject().put("prevent-sleep-while-downloading", it))
                                },
                            )
                            ToggleRow(
                                label = state.t("preferences.task-completed-notify", "Notify after download is complete"),
                                checked = cfg.optBoolean("task-notification", true),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("task-notification", it)) },
                            )
                        }
                    }
                }

                SettingsTab.Network -> {
                    item {
                        SectionCard(state.t("preferences.transfer-settings", "Transmission")) {
                            OutlinedTextField(
                                value = maxConcurrent,
                                onValueChange = { maxConcurrent = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.max-concurrent-downloads", "Maximum active tasks")) },
                            )
                            OutlinedTextField(
                                value = split,
                                onValueChange = { split = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.connections-per-task", "Connections per task")) },
                            )
                            OutlinedTextField(
                                value = dlLimit,
                                onValueChange = { dlLimit = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.transfer-speed-download", "Download limit")) },
                            )
                            OutlinedTextField(
                                value = ulLimit,
                                onValueChange = { ulLimit = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.transfer-speed-upload", "Upload limit")) },
                            )
                            OutlinedTextField(
                                value = userAgent,
                                onValueChange = { userAgent = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.user-agent", "User-Agent")) },
                            )
                            Button(onClick = {
                                viewModel.savePreference(
                                    JSONObject()
                                        .put("max-concurrent-downloads", maxConcurrent.toIntOrNull() ?: 5)
                                        .put("split", split.toIntOrNull() ?: 16)
                                        .put("max-overall-download-limit", dlLimit)
                                        .put("max-overall-upload-limit", ulLimit)
                                        .put("user-agent", userAgent),
                                ) {
                                    viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                }
                            }) {
                                Text(state.t("preferences.save", "Save & Apply"))
                            }
                        }
                    }

                    item {
                        SectionCard(state.t("preferences.proxy", "Proxy")) {
                            ToggleRow(
                                label = state.t("preferences.enable-proxy", "Enable Proxy"),
                                checked = httpProxy?.optBoolean("enable", false) ?: false,
                                onCheckedChange = { enabled ->
                                    val p = buildProxyPatch(enabled, proxyServer, proxyBypass)
                                    viewModel.savePreference(JSONObject().put("proxy", p))
                                },
                            )
                            OutlinedTextField(
                                value = proxyServer,
                                onValueChange = { proxyServer = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.proxy-http-profile", "HTTP / FTP / Usenet proxy")) },
                            )
                            OutlinedTextField(
                                value = proxyBypass,
                                onValueChange = { proxyBypass = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.proxy-bypass-input-tips", "Bypass proxy settings")) },
                            )
                            ToggleRow(
                                label = state.t("preferences.doh-enable", "Enable DNS over HTTPS"),
                                checked = cfg.optBoolean("doh-enable", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("doh-enable", it)) },
                            )
                            OutlinedTextField(
                                value = rpcPort,
                                onValueChange = { rpcPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.rpc-listen-port", "RPC Listen Port")) },
                            )
                            OutlinedTextField(
                                value = rpcSecret,
                                onValueChange = { rpcSecret = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                visualTransformation = PasswordVisualTransformation(),
                                label = { Text(state.t("preferences.rpc-secret", "RPC Secret")) },
                            )
                            ToggleRow(
                                label = state.t("preferences.rpc-allow-origin-all"),
                                checked = rpcAllowOriginAll,
                                onCheckedChange = { rpcAllowOriginAll = it },
                            )
                            Text(
                                state.t("preferences.rpc-allow-origin-all-tips"),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Button(onClick = {
                                val p = buildProxyPatch(
                                    httpProxy?.optBoolean("enable", false) ?: false,
                                    proxyServer,
                                    proxyBypass,
                                )
                                viewModel.savePreference(
                                    JSONObject()
                                        .put("proxy", p)
                                        .put("rpc-listen-port", rpcPort.toIntOrNull() ?: 16800)
                                        .put("rpc-secret", rpcSecret)
                                        .put("rpc-allow-origin-all", rpcAllowOriginAll),
                                ) {
                                    viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                }
                            }) {
                                Text(state.t("preferences.save", "Save & Apply"))
                            }
                        }
                    }
                }

                SettingsTab.BitTorrent -> {
                    item {
                        SectionCard(state.t("preferences.bt-settings", "BitTorrent")) {
                            val seedingEnabled = cfg.optBoolean("enable-seeding", false)
                            val keepSeeding = cfg.optBoolean("keep-seeding", false)
                            val useLimits = seedingEnabled && !keepSeeding
                            ToggleRow(
                                label = state.t("preferences.enable-seeding", "Seed after downloading"),
                                checked = seedingEnabled,
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("enable-seeding", it)) },
                            )
                            if (seedingEnabled) {
                                ToggleRow(
                                    label = state.t("preferences.keep-seeding", "Keep seeding until manually stopped"),
                                    checked = keepSeeding,
                                    onCheckedChange = { viewModel.savePreference(JSONObject().put("keep-seeding", it)) },
                                )
                            }
                            if (useLimits) {
                                OutlinedTextField(
                                    value = seedRatio,
                                    onValueChange = { seedRatio = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                                    label = { Text(state.t("preferences.seed-ratio", "Seed Ratio")) },
                                )
                                OutlinedTextField(
                                    value = seedTime,
                                    onValueChange = { seedTime = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                    label = {
                                        val label = state.t("preferences.seed-time", "Seed Time")
                                        val unit = state.t("preferences.seed-time-unit", "minutes")
                                        Text("$label ($unit)")
                                    },
                                )
                                Text(
                                    state.t("preferences.seeding-limits-hint", "Seeding stops at the first limit reached. Set a limit to 0 to ignore it. If both are 0, seeding stops at a 1:1 ratio."),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            ToggleRow(
                                label = state.t("preferences.auto-sync-tracker", "Update tracker list every day automatically"),
                                checked = cfg.optBoolean("auto-sync-tracker", true),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("auto-sync-tracker", it)) },
                            )
                            OutlinedTextField(
                                value = listenPort,
                                onValueChange = { listenPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.bt-port", "BT Listen Port")) },
                            )
                            OutlinedTextField(
                                value = btTracker,
                                onValueChange = { btTracker = it },
                                modifier = Modifier.fillMaxWidth(),
                                minLines = 3,
                                maxLines = 6,
                                label = { Text(state.t("preferences.bt-tracker", "Tracker Servers")) },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = {
                                    val patch = JSONObject()
                                        .put("listen-port", listenPort.toIntOrNull() ?: 21301)
                                        .put("bt-tracker", btTracker)
                                    if (useLimits && seedRatio != savedSeedRatio) {
                                        val ratio = seedRatio.trim().replace(',', '.').toDoubleOrNull()?.takeIf { it.isFinite() } ?: 0.0
                                        patch.put("seed-ratio", ratio.coerceIn(0.0, 100.0))
                                    }
                                    if (useLimits && seedTime != savedSeedTime) {
                                        val minutes = seedTime.trim().toLongOrNull() ?: 0L
                                        patch.put("seed-time", minutes.coerceIn(0L, 525600L))
                                    }
                                    val submittedRatio = seedRatio
                                    val submittedTime = seedTime
                                    viewModel.savePreference(patch) {
                                        if (patch.has("seed-ratio") && seedRatio == submittedRatio) seedRatio = patch.optCleanString("seed-ratio")
                                        if (patch.has("seed-time") && seedTime == submittedTime) seedTime = patch.optCleanString("seed-time")
                                        viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                    }
                                }) {
                                    Text(state.t("app.save", "Save"))
                                }
                                OutlinedButton(
                                    enabled = !trackerSyncBusy,
                                    onClick = {
                                        trackerSyncBusy = true
                                        scope.launch {
                                            val res = RisukoBridge.call("sync_trackers")
                                            trackerSyncBusy = false
                                            if (res.isFailure) {
                                                viewModel.showToast(
                                                    res.exceptionOrNull()?.message ?: state.t("sync.cloud-sync-fail", "Sync failed"),
                                                )
                                            } else {
                                                val merged = (res.getOrNull() as? JSONObject)?.optCleanString("trackers").orEmpty()
                                                if (merged.isNotBlank()) btTracker = merged
                                                viewModel.loadConfigAndI18n()
                                                viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                            }
                                        }
                                    },
                                ) {
                                    if (trackerSyncBusy) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(state.t("preferences.sync-tracker-tips", "Sync"))
                                }
                            }
                        }
                    }
                }

                SettingsTab.Usenet -> {
                    item {
                        SectionCard(state.t("preferences.usenet-archive-safety", "Archive safety")) {
                            OutlinedTextField(
                                value = archiveMaxEntries,
                                onValueChange = { archiveMaxEntries = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-max-entries", "Maximum entries")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxExpandedBytes,
                                onValueChange = { archiveMaxExpandedBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-max-expanded", "Total expanded size")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxEntryBytes,
                                onValueChange = { archiveMaxEntryBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-max-entry", "Single-entry size")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxCompressionRatio,
                                onValueChange = { archiveMaxCompressionRatio = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-max-ratio", "Compression ratio")) },
                            )
                            OutlinedTextField(
                                value = archiveFreeSpaceReserveBytes,
                                onValueChange = { archiveFreeSpaceReserveBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-free-space-reserve", "Free-space reserve")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxActiveSeconds,
                                onValueChange = { archiveMaxActiveSeconds = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-max-active-time", "Active processing time")) },
                            )
                            Button(onClick = {
                                val existingLimits = cfg.optJSONObject("usenet-archive-limits")
                                val limits = if (existingLimits != null) {
                                    JSONObject(existingLimits.toString())
                                } else {
                                    JSONObject()
                                }
                                limits.remove("maxTotalBytes")
                                limits.remove("maxRatio")
                                limits.remove("minFreeBytes")
                                limits.remove("maxActiveSecs")
                                limits
                                    .put("maxEntries", archiveMaxEntries.toLongOrNull() ?: 100000L)
                                    .put("maxExpandedBytes", archiveMaxExpandedBytes.toLongOrNull() ?: (256L * 1024L * 1024L * 1024L))
                                    .put("maxEntryBytes", archiveMaxEntryBytes.toLongOrNull() ?: (64L * 1024L * 1024L * 1024L))
                                    .put("maxCompressionRatio", archiveMaxCompressionRatio.toLongOrNull() ?: 1000L)
                                    .put("freeSpaceReserveBytes", archiveFreeSpaceReserveBytes.toLongOrNull() ?: (2L * 1024L * 1024L * 1024L))
                                    .put("maxActiveSeconds", archiveMaxActiveSeconds.toLongOrNull() ?: 7200L)
                                viewModel.savePreference(
                                    JSONObject().put("usenet-archive-limits", limits),
                                ) {
                                    viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                }
                            }) {
                                Text(state.t("preferences.save", "Save & Apply"))
                            }
                        }
                    }

                    item {
                        SectionCard(state.t("app.mobile.usenet-test-provider", "Test NNTP provider")) {
                            OutlinedTextField(
                                value = usenetHost,
                                onValueChange = { usenetHost = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-profile-host", "NNTP host")) },
                            )
                            OutlinedTextField(
                                value = usenetPort,
                                onValueChange = { usenetPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-profile-port", "Port")) },
                            )
                            ToggleRow(
                                label = state.t("preferences.usenet-tls", "Implicit TLS"),
                                checked = usenetTls,
                                onCheckedChange = { usenetTls = it },
                            )
                            OutlinedTextField(
                                value = usenetUser,
                                onValueChange = { usenetUser = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("preferences.usenet-username", "Username")) },
                            )
                            OutlinedTextField(
                                value = usenetPass,
                                onValueChange = { usenetPass = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                visualTransformation = PasswordVisualTransformation(),
                                label = { Text(state.t("preferences.usenet-password", "Password")) },
                            )
                            Button(
                                enabled = usenetHost.isNotBlank() && !usenetTestBusy,
                                onClick = {
                                    usenetTestBusy = true
                                    scope.launch {
                                        val profile = JSONObject()
                                            .put("id", "mobile-test-profile")
                                            .put("name", usenetHost)
                                            .put("host", usenetHost.trim())
                                            .put("port", usenetPort.toIntOrNull() ?: 563)
                                            .put("securityMode", if (usenetTls) "implicit-tls" else "plain")
                                            .put("enabled", true)
                                            .put("priority", 0)
                                            .put("maxConnections", 4)
                                            .put("allowPlain", !usenetTls)
                                        val res = RisukoBridge.call(
                                            "usenet_test_profile",
                                            JSONObject()
                                                .put("profile", profile)
                                                .put("username", usenetUser.ifBlank { JSONObject.NULL })
                                                .put("password", usenetPass.ifBlank { JSONObject.NULL }),
                                        )
                                        usenetTestBusy = false
                                        usenetTestResult = res.fold(
                                            onSuccess = {
                                                (it as? JSONObject)?.optNullableString("message")
                                                    ?: state.tArgs("preferences.usenet-test-success", "Connected to {{name}}.", "name" to usenetHost.trim())
                                            },
                                            onFailure = {
                                                state.tArgs(
                                                    "preferences.usenet-test-failed",
                                                    "Connection failed: {{message}}",
                                                    "message" to (it.message.orEmpty()),
                                                )
                                            },
                                        )
                                    }
                                },
                            ) {
                                if (usenetTestBusy) {
                                    CircularProgressIndicator(
                                        modifier = Modifier.size(16.dp),
                                        strokeWidth = 2.dp,
                                        color = MaterialTheme.colorScheme.onPrimary,
                                    )
                                    Spacer(Modifier.width(Gap.Peer))
                                }
                                Text(state.t("preferences.usenet-test", "Test"))
                            }
                            usenetTestResult?.let {
                                Text(state.isolate(it), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                            }
                        }
                    }
                }

                SettingsTab.Sync -> {
                    item {
                        SectionCard(state.t("sync.cloud-sync", "Cloud Sync")) {
                            Text(
                                text = if (state.isLoggedIn) {
                                    state.tArgs(
                                        "sync.login-logged-in-as",
                                        "Logged in as {{email}}",
                                        "email" to state.userLabel.orEmpty(),
                                    )
                                } else {
                                    state.t("sync.cloud-sync-login-required", "Please log in to enable cloud sync")
                                },
                                style = MaterialTheme.typography.bodyMedium,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = onOpenLogin) {
                                    Text(if (state.isLoggedIn) state.t("sync.logout", "Logout") else state.t("sync.login", "Login"))
                                }
                                if (state.isLoggedIn) {
                                    OutlinedButton(
                                        enabled = !cloudSyncBusy,
                                        onClick = {
                                            cloudSyncBusy = true
                                            viewModel.syncNow { cloudSyncBusy = false }
                                        },
                                    ) {
                                        if (cloudSyncBusy) {
                                            CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                            Spacer(Modifier.width(Gap.Peer))
                                        }
                                        Text(state.t("subnav.sync", "Sync"))
                                    }
                                }
                            }
                            ToggleRow(
                                label = state.t("sync.cloud-sync-auto", "Auto-sync"),
                                checked = cfg.optBoolean("cloud-sync-auto", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("cloud-sync-auto", it)) },
                            )
                        }
                    }
                }

                SettingsTab.Maintenance -> {
                    item {
                        SectionCard(state.t("app.mobile.diagnostics-logs", "Diagnostics & logs")) {
                            OutlinedTextField(
                                value = logLevel,
                                onValueChange = { logLevel = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("${state.t("app.mobile.log-level", "Log level")} (error, warn, info, debug)") },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = onOpenHealth) {
                                    Text(state.t("health.title", "Health Checks"))
                                }
                                OutlinedButton(onClick = {
                                    viewModel.savePreference(JSONObject().put("log-level", logLevel)) {
                                        viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                                    }
                                }) {
                                    Text(state.t("app.save", "Save"))
                                }
                            }
                        }
                    }

                    item {
                        SectionCard(state.t("app.mobile.engine-app", "Engine & app")) {
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                OutlinedButton(
                                    enabled = !engineRestartBusy,
                                    onClick = {
                                        engineRestartBusy = true
                                        scope.launch {
                                            val res = RisukoBridge.call("restart_engine")
                                            engineRestartBusy = false
                                            if (res.isFailure) {
                                                viewModel.showToast(
                                                    res.exceptionOrNull()?.message
                                                        ?: state.t("preferences.save-fail-message", "Preferences failed to save"),
                                                )
                                            } else {
                                                viewModel.showToast(state.t("app.mobile.engine-restarted", "Engine restarted"))
                                            }
                                        }
                                    },
                                ) {
                                    if (engineRestartBusy) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(state.t("health.fixes.restart-engine", "Restart engine"))
                                }
                                OutlinedButton(
                                    enabled = !resetSessionBusy,
                                    onClick = { confirmResetSession = true },
                                ) {
                                    if (resetSessionBusy) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(state.t("preferences.session-reset", "Reset download session"))
                                }
                            }
                            Spacer(Modifier.height(Gap.Bound))
                            OutlinedButton(onClick = onOpenAbout, modifier = Modifier.fillMaxWidth()) {
                                Text(state.t("app.about", "About Risuko"))
                            }
                        }
                    }
                }
            }
        }
        }
    }

    if (confirmResetSession) {
        AlertDialog(
            onDismissRequest = { confirmResetSession = false },
            title = { Text(state.t("preferences.session-reset", "Reset download session")) },
            text = { Text(state.t("preferences.session-reset-confirm", "Are you sure you want to reset download session?")) },
            confirmButton = {
                TextButton(
                    enabled = !resetSessionBusy,
                    onClick = {
                        confirmResetSession = false
                        resetSessionBusy = true
                        scope.launch {
                            val res = RisukoBridge.call("reset_session")
                            resetSessionBusy = false
                            if (res.isFailure) {
                                viewModel.showToast(
                                    res.exceptionOrNull()?.message
                                        ?: state.t("preferences.save-fail-message", "Preferences failed to save"),
                                )
                            } else {
                                viewModel.refreshTasks()
                                viewModel.showToast(state.t("preferences.save-success-message", "Preferences saved successfully"))
                            }
                        }
                    },
                ) {
                    Text(state.t("app.yes", "Yes"), color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmResetSession = false }) {
                    Text(state.t("app.cancel", "Cancel"))
                }
            },
        )
    }
}

@Composable
private fun SectionCard(title: String, content: @Composable () -> Unit) {
    ElevatedCard(modifier = Modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier.padding(Inset.Card),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            content()
        }
    }
}

@Composable
private fun ToggleRow(
    label: String,
    checked: Boolean,
    hint: String? = null,
    onCheckedChange: (Boolean) -> Unit,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .toggleable(value = checked, role = Role.Switch, onValueChange = onCheckedChange),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
            Text(label, style = MaterialTheme.typography.bodyMedium)
            if (hint != null) {
                Text(
                    hint,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        }
        Spacer(Modifier.width(Gap.Peer))
        Switch(checked = checked, onCheckedChange = null)
    }
}
