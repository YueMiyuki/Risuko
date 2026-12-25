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
import androidx.compose.runtime.collectAsState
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
import app.risuko.mobile.bridge.Setting
import app.risuko.mobile.bridge.SettingsSection
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.WhileVisible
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
    texts: Texts,
    viewModel: RisukoViewModel,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onOpenLogin: () -> Unit,
    onOpenHealth: () -> Unit,
    onOpenAbout: () -> Unit,
    onRequestStorageAccess: () -> Boolean,
) {
    val scope = rememberCoroutineScope()
    val config by viewModel.config.collectAsState()
    val cfg = config.json
    val dynamicColor by viewModel.dynamicColor.collectAsState()
    val account by viewModel.account.account.collectAsState()
    WhileVisible(Unit) { viewModel.settings.watch() }
    var activeTab by remember { mutableStateOf(SettingsTab.Basic) }
    var searchQuery by remember { mutableStateOf("") }
    var searchHits by remember { mutableStateOf<List<Pair<SettingsSection, Setting>>>(emptyList()) }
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
        searchHits = viewModel.settings.search(searchQuery)
    }

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(title = { Text(texts.t("subnav.preferences", "Preferences").trimEnd('.', '…')) })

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
                            contentDescription = texts.t("preferences.search-clear", "Clear search"),
                        )
                    }
                }
            },
            placeholder = { Text(texts.t("preferences.search-placeholder", "Search all preferences")) },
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
                            texts.t("preferences.search-no-results", "No matching settings found"),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
                items(searchHits.size) { idx ->
                    val (section, hit) = searchHits[idx]
                    val targetTab = when (hit.key) {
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
                        else -> when (section.tab) {
                            "p2p" -> SettingsTab.BitTorrent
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
                            Text(hit.label, style = MaterialTheme.typography.titleSmall)
                            Text(
                                texts.t(targetTab.key, targetTab.fallback),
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
                    label = { Text(texts.t(tab.key, tab.fallback)) },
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
                        SectionCard(texts.t("preferences.appearance", "Appearance")) {
                            val themeOptions = listOf(
                                "auto" to texts.t("preferences.theme-auto", "Auto"),
                                "light" to texts.t("preferences.theme-light", "Light"),
                                "dark" to texts.t("preferences.theme-dark", "Dark"),
                            )
                            SingleChoiceSegmentedButtonRow(modifier = Modifier.fillMaxWidth()) {
                                themeOptions.forEachIndexed { idx, (key, label) ->
                                    SegmentedButton(
                                        selected = config.theme == key,
                                        onClick = { viewModel.settings.save(JSONObject().put("theme", key)) },
                                        shape = SegmentedButtonDefaults.itemShape(idx, themeOptions.size),
                                        label = { Text(label) },
                                    )
                                }
                            }
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                ToggleRow(
                                    label = texts.t("app.mobile.dynamic-color", "Material You dynamic color"),
                                    checked = dynamicColor,
                                    onCheckedChange = { viewModel.setDynamicColor(it) },
                                )
                            }
                            val autoLabel = texts.t("preferences.theme-auto", "Auto")
                            val currentLocaleLabel = texts.languages.find { it.tag == texts.locale }?.label ?: texts.locale
                            val currentLabel = if (config.locale.equals("auto", ignoreCase = true)) {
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
                                    label = { Text(texts.t("preferences.language", "Language")) },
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
                                            viewModel.settings.save(JSONObject().put("locale", "auto"))
                                        },
                                    )
                                    for (loc in texts.languages) {
                                        DropdownMenuItem(
                                            text = { Text("${loc.label} (${loc.tag})") },
                                            onClick = {
                                                localeMenuExpanded = false
                                                viewModel.settings.save(JSONObject().put("locale", loc.tag))
                                            },
                                        )
                                    }
                                }
                            }
                        }
                    }

                    item {
                        SectionCard(texts.t("preferences.storage", "Storage")) {
                            OutlinedTextField(
                                value = downloadDir,
                                onValueChange = { downloadDir = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.default-dir", "Default Path")) },
                                trailingIcon = {
                                    IconButton(onClick = {
                                        onPickDirectory { d ->
                                            if (!d.isNullOrBlank()) {
                                                downloadDir = d
                                                viewModel.settings.save(JSONObject().put("dir", d))
                                            }
                                        }
                                    }) {
                                        Icon(
                                            RisukoIcons.FolderOpen,
                                            contentDescription = texts.t("app.browse", "Browse"),
                                        )
                                    }
                                },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = {
                                    viewModel.settings.save(JSONObject().put("dir", downloadDir)) {
                                        viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                    }
                                }) {
                                    Text(texts.t("app.save", "Save"))
                                }
                                OutlinedButton(onClick = {
                                    val granted = onRequestStorageAccess()
                                    if (granted) {
                                        viewModel.showToast(
                                            texts.t("app.mobile.storage-access-granted", "All-files access already granted"),
                                        )
                                    }
                                }) {
                                    Text(texts.t("app.mobile.storage-access", "Storage access"))
                                }
                            }
                            ToggleRow(
                                label = texts.t("preferences.auto-resume-all", "Automatically resume all unfinished tasks"),
                                checked = cfg.optBoolean("resume-all-when-app-launched", false),
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("resume-all-when-app-launched", it)) },
                            )
                            ToggleRow(
                                label = texts.t("preferences.auto-retry", "Auto-retry failed tasks"),
                                checked = cfg.optBoolean("auto-retry", true),
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("auto-retry", it)) },
                            )
                            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                                ToggleRow(
                                    label = texts.t("app.mobile.exact-alarm-setting", "Start scheduled downloads on time"),
                                    checked = startsOnTime,
                                    hint = texts.t(
                                        "app.mobile.exact-alarm-hint",
                                        "Opens \"Alarms & reminders\" in the system settings. When off, scheduled downloads may start late or be missed.",
                                    ),
                                    onCheckedChange = {
                                        if (!ScheduleAlarm.openSettings(context)) {
                                            viewModel.showToast(
                                                texts.t("app.mobile.exact-alarm-open-failed", "Couldn't open the settings"),
                                            )
                                        }
                                    },
                                )
                            }
                            ToggleRow(
                                label = texts.t(
                                    "preferences.prevent-sleep-while-downloading",
                                    "Prevent system sleep while downloading",
                                ),
                                checked = cfg.optBoolean("prevent-sleep-while-downloading", true),
                                hint = texts.t(
                                    "app.mobile.prevent-sleep-hint",
                                    "Downloads go on while the screen is off. This uses more battery.",
                                ),
                                onCheckedChange = {
                                    viewModel.settings.save(JSONObject().put("prevent-sleep-while-downloading", it))
                                },
                            )
                            ToggleRow(
                                label = texts.t("preferences.task-completed-notify", "Notify after download is complete"),
                                checked = cfg.optBoolean("task-notification", true),
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("task-notification", it)) },
                            )
                        }
                    }
                }

                SettingsTab.Network -> {
                    item {
                        SectionCard(texts.t("preferences.transfer-settings", "Transmission")) {
                            OutlinedTextField(
                                value = maxConcurrent,
                                onValueChange = { maxConcurrent = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.max-concurrent-downloads", "Maximum active tasks")) },
                            )
                            OutlinedTextField(
                                value = split,
                                onValueChange = { split = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.connections-per-task", "Connections per task")) },
                            )
                            OutlinedTextField(
                                value = dlLimit,
                                onValueChange = { dlLimit = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.transfer-speed-download", "Download limit")) },
                            )
                            OutlinedTextField(
                                value = ulLimit,
                                onValueChange = { ulLimit = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.transfer-speed-upload", "Upload limit")) },
                            )
                            OutlinedTextField(
                                value = userAgent,
                                onValueChange = { userAgent = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.user-agent", "User-Agent")) },
                            )
                            Button(onClick = {
                                viewModel.settings.save(
                                    JSONObject()
                                        .put("max-concurrent-downloads", maxConcurrent.toIntOrNull() ?: 5)
                                        .put("split", split.toIntOrNull() ?: 16)
                                        .put("max-overall-download-limit", dlLimit)
                                        .put("max-overall-upload-limit", ulLimit)
                                        .put("user-agent", userAgent),
                                ) {
                                    viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                }
                            }) {
                                Text(texts.t("preferences.save", "Save & Apply"))
                            }
                        }
                    }

                    item {
                        SectionCard(texts.t("preferences.proxy", "Proxy")) {
                            ToggleRow(
                                label = texts.t("preferences.enable-proxy", "Enable Proxy"),
                                checked = httpProxy?.optBoolean("enable", false) ?: false,
                                onCheckedChange = { enabled ->
                                    val p = buildProxyPatch(enabled, proxyServer, proxyBypass)
                                    viewModel.settings.save(JSONObject().put("proxy", p))
                                },
                            )
                            OutlinedTextField(
                                value = proxyServer,
                                onValueChange = { proxyServer = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.proxy-http-profile", "HTTP / FTP / Usenet proxy")) },
                            )
                            OutlinedTextField(
                                value = proxyBypass,
                                onValueChange = { proxyBypass = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.proxy-bypass-input-tips", "Bypass proxy settings")) },
                            )
                            ToggleRow(
                                label = texts.t("preferences.doh-enable", "Enable DNS over HTTPS"),
                                checked = cfg.optBoolean("doh-enable", false),
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("doh-enable", it)) },
                            )
                            OutlinedTextField(
                                value = rpcPort,
                                onValueChange = { rpcPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.rpc-listen-port", "RPC Listen Port")) },
                            )
                            OutlinedTextField(
                                value = rpcSecret,
                                onValueChange = { rpcSecret = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                visualTransformation = PasswordVisualTransformation(),
                                label = { Text(texts.t("preferences.rpc-secret", "RPC Secret")) },
                            )
                            ToggleRow(
                                label = texts.t("preferences.rpc-allow-origin-all"),
                                checked = rpcAllowOriginAll,
                                onCheckedChange = { rpcAllowOriginAll = it },
                            )
                            Text(
                                texts.t("preferences.rpc-allow-origin-all-tips"),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Button(onClick = {
                                val p = buildProxyPatch(
                                    httpProxy?.optBoolean("enable", false) ?: false,
                                    proxyServer,
                                    proxyBypass,
                                )
                                viewModel.settings.save(
                                    JSONObject()
                                        .put("proxy", p)
                                        .put("rpc-listen-port", rpcPort.toIntOrNull() ?: 16800)
                                        .put("rpc-secret", rpcSecret)
                                        .put("rpc-allow-origin-all", rpcAllowOriginAll),
                                ) {
                                    viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                }
                            }) {
                                Text(texts.t("preferences.save", "Save & Apply"))
                            }
                        }
                    }
                }

                SettingsTab.BitTorrent -> {
                    item {
                        SectionCard(texts.t("preferences.bt-settings", "BitTorrent")) {
                            val seedingEnabled = cfg.optBoolean("enable-seeding", false)
                            val keepSeeding = cfg.optBoolean("keep-seeding", false)
                            val useLimits = seedingEnabled && !keepSeeding
                            ToggleRow(
                                label = texts.t("preferences.enable-seeding", "Seed after downloading"),
                                checked = seedingEnabled,
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("enable-seeding", it)) },
                            )
                            if (seedingEnabled) {
                                ToggleRow(
                                    label = texts.t("preferences.keep-seeding", "Keep seeding until manually stopped"),
                                    checked = keepSeeding,
                                    onCheckedChange = { viewModel.settings.save(JSONObject().put("keep-seeding", it)) },
                                )
                            }
                            if (useLimits) {
                                OutlinedTextField(
                                    value = seedRatio,
                                    onValueChange = { seedRatio = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Decimal),
                                    label = { Text(texts.t("preferences.seed-ratio", "Seed Ratio")) },
                                )
                                OutlinedTextField(
                                    value = seedTime,
                                    onValueChange = { seedTime = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
                                    label = {
                                        val label = texts.t("preferences.seed-time", "Seed Time")
                                        val unit = texts.t("preferences.seed-time-unit", "minutes")
                                        Text("$label ($unit)")
                                    },
                                )
                                Text(
                                    texts.t("preferences.seeding-limits-hint", "Seeding stops at the first limit reached. Set a limit to 0 to ignore it. If both are 0, seeding stops at a 1:1 ratio."),
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            ToggleRow(
                                label = texts.t("preferences.auto-sync-tracker", "Update tracker list every day automatically"),
                                checked = cfg.optBoolean("auto-sync-tracker", true),
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("auto-sync-tracker", it)) },
                            )
                            OutlinedTextField(
                                value = listenPort,
                                onValueChange = { listenPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.bt-port", "BT Listen Port")) },
                            )
                            OutlinedTextField(
                                value = btTracker,
                                onValueChange = { btTracker = it },
                                modifier = Modifier.fillMaxWidth(),
                                minLines = 3,
                                maxLines = 6,
                                label = { Text(texts.t("preferences.bt-tracker", "Tracker Servers")) },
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
                                    viewModel.settings.save(patch) {
                                        if (patch.has("seed-ratio") && seedRatio == submittedRatio) seedRatio = patch.optCleanString("seed-ratio")
                                        if (patch.has("seed-time") && seedTime == submittedTime) seedTime = patch.optCleanString("seed-time")
                                        viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                    }
                                }) {
                                    Text(texts.t("app.save", "Save"))
                                }
                                OutlinedButton(
                                    enabled = !trackerSyncBusy,
                                    onClick = {
                                        trackerSyncBusy = true
                                        scope.launch {
                                            val result = viewModel.settings.syncTrackers()
                                            trackerSyncBusy = false
                                            result.onSuccess { merged ->
                                                if (merged.isNotBlank()) btTracker = merged
                                                viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                            }.onFailure { viewModel.showToast(it.message.orEmpty()) }
                                        }
                                    },
                                ) {
                                    if (trackerSyncBusy) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(texts.t("preferences.sync-tracker-tips", "Sync"))
                                }
                            }
                        }
                    }
                }

                SettingsTab.Usenet -> {
                    item {
                        SectionCard(texts.t("preferences.usenet-archive-safety", "Archive safety")) {
                            OutlinedTextField(
                                value = archiveMaxEntries,
                                onValueChange = { archiveMaxEntries = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-max-entries", "Maximum entries")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxExpandedBytes,
                                onValueChange = { archiveMaxExpandedBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-max-expanded", "Total expanded size")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxEntryBytes,
                                onValueChange = { archiveMaxEntryBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-max-entry", "Single-entry size")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxCompressionRatio,
                                onValueChange = { archiveMaxCompressionRatio = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-max-ratio", "Compression ratio")) },
                            )
                            OutlinedTextField(
                                value = archiveFreeSpaceReserveBytes,
                                onValueChange = { archiveFreeSpaceReserveBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-free-space-reserve", "Free-space reserve")) },
                            )
                            OutlinedTextField(
                                value = archiveMaxActiveSeconds,
                                onValueChange = { archiveMaxActiveSeconds = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-max-active-time", "Active processing time")) },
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
                                viewModel.settings.save(
                                    JSONObject().put("usenet-archive-limits", limits),
                                ) {
                                    viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                }
                            }) {
                                Text(texts.t("preferences.save", "Save & Apply"))
                            }
                        }
                    }

                    item {
                        SectionCard(texts.t("app.mobile.usenet-test-provider", "Test NNTP provider")) {
                            OutlinedTextField(
                                value = usenetHost,
                                onValueChange = { usenetHost = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-profile-host", "NNTP host")) },
                            )
                            OutlinedTextField(
                                value = usenetPort,
                                onValueChange = { usenetPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-profile-port", "Port")) },
                            )
                            ToggleRow(
                                label = texts.t("preferences.usenet-tls", "Implicit TLS"),
                                checked = usenetTls,
                                onCheckedChange = { usenetTls = it },
                            )
                            OutlinedTextField(
                                value = usenetUser,
                                onValueChange = { usenetUser = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(texts.t("preferences.usenet-username", "Username")) },
                            )
                            OutlinedTextField(
                                value = usenetPass,
                                onValueChange = { usenetPass = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                visualTransformation = PasswordVisualTransformation(),
                                label = { Text(texts.t("preferences.usenet-password", "Password")) },
                            )
                            Button(
                                enabled = usenetHost.isNotBlank() && !usenetTestBusy,
                                onClick = {
                                    usenetTestBusy = true
                                    scope.launch {
                                        val result = viewModel.settings.testUsenetServer(
                                            usenetHost,
                                            usenetPort.toIntOrNull() ?: 563,
                                            usenetTls,
                                            usenetUser,
                                            usenetPass,
                                        )
                                        usenetTestBusy = false
                                        usenetTestResult = result.fold(
                                            onSuccess = {
                                                texts.tArgs("preferences.usenet-test-success", "Connected to {{name}}.", "name" to usenetHost.trim())
                                            },
                                            onFailure = {
                                                texts.tArgs(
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
                                Text(texts.t("preferences.usenet-test", "Test"))
                            }
                            usenetTestResult?.let {
                                Text(texts.isolate(it), style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                            }
                        }
                    }
                }

                SettingsTab.Sync -> {
                    item {
                        SectionCard(texts.t("sync.cloud-sync", "Cloud Sync")) {
                            Text(
                                text = if (account.isLoggedIn) {
                                    texts.tArgs(
                                        "sync.login-logged-in-as",
                                        "Logged in as {{email}}",
                                        "email" to account.label.orEmpty(),
                                    )
                                } else {
                                    texts.t("sync.cloud-sync-login-required", "Please log in to enable cloud sync")
                                },
                                style = MaterialTheme.typography.bodyMedium,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = onOpenLogin) {
                                    Text(if (account.isLoggedIn) texts.t("sync.logout", "Logout") else texts.t("sync.login", "Login"))
                                }
                                if (account.isLoggedIn) {
                                    OutlinedButton(
                                        enabled = !cloudSyncBusy,
                                        onClick = {
                                            cloudSyncBusy = true
                                            viewModel.account.syncNow { cloudSyncBusy = false }
                                        },
                                    ) {
                                        if (cloudSyncBusy) {
                                            CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                            Spacer(Modifier.width(Gap.Peer))
                                        }
                                        Text(texts.t("subnav.sync", "Sync"))
                                    }
                                }
                            }
                            ToggleRow(
                                label = texts.t("sync.cloud-sync-auto", "Auto-sync"),
                                checked = cfg.optBoolean("cloud-sync-auto", false),
                                onCheckedChange = { viewModel.settings.save(JSONObject().put("cloud-sync-auto", it)) },
                            )
                        }
                    }
                }

                SettingsTab.Maintenance -> {
                    item {
                        SectionCard(texts.t("app.mobile.diagnostics-logs", "Diagnostics & logs")) {
                            OutlinedTextField(
                                value = logLevel,
                                onValueChange = { logLevel = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("${texts.t("app.mobile.log-level", "Log level")} (error, warn, info, debug)") },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                Button(onClick = onOpenHealth) {
                                    Text(texts.t("health.title", "Health Checks"))
                                }
                                OutlinedButton(onClick = {
                                    viewModel.settings.save(JSONObject().put("log-level", logLevel)) {
                                        viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                                    }
                                }) {
                                    Text(texts.t("app.save", "Save"))
                                }
                            }
                        }
                    }

                    item {
                        SectionCard(texts.t("app.mobile.engine-app", "Engine & app")) {
                            Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                                OutlinedButton(
                                    enabled = !engineRestartBusy,
                                    onClick = {
                                        engineRestartBusy = true
                                        scope.launch {
                                            val res = viewModel.settings.restartEngine()
                                            engineRestartBusy = false
                                            if (res.isFailure) {
                                                viewModel.showToast(
                                                    res.exceptionOrNull()?.message
                                                        ?: texts.t("preferences.save-fail-message", "Preferences failed to save"),
                                                )
                                            } else {
                                                viewModel.showToast(texts.t("app.mobile.engine-restarted", "Engine restarted"))
                                            }
                                        }
                                    },
                                ) {
                                    if (engineRestartBusy) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(texts.t("health.fixes.restart-engine", "Restart engine"))
                                }
                                OutlinedButton(
                                    enabled = !resetSessionBusy,
                                    onClick = { confirmResetSession = true },
                                ) {
                                    if (resetSessionBusy) {
                                        CircularProgressIndicator(modifier = Modifier.size(16.dp), strokeWidth = 2.dp)
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(texts.t("preferences.session-reset", "Reset download session"))
                                }
                            }
                            Spacer(Modifier.height(Gap.Bound))
                            OutlinedButton(onClick = onOpenAbout, modifier = Modifier.fillMaxWidth()) {
                                Text(texts.t("app.about", "About Risuko"))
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
            title = { Text(texts.t("preferences.session-reset", "Reset download session")) },
            text = { Text(texts.t("preferences.session-reset-confirm", "Are you sure you want to reset download session?")) },
            confirmButton = {
                TextButton(
                    enabled = !resetSessionBusy,
                    onClick = {
                        confirmResetSession = false
                        resetSessionBusy = true
                        scope.launch {
                            val res = viewModel.settings.resetSession()
                            resetSessionBusy = false
                            if (res.isFailure) {
                                viewModel.showToast(
                                    res.exceptionOrNull()?.message
                                        ?: texts.t("preferences.save-fail-message", "Preferences failed to save"),
                                )
                            } else {
                                viewModel.showToast(texts.t("preferences.save-success-message", "Preferences saved successfully"))
                            }
                        }
                    },
                ) {
                    Text(texts.t("app.yes", "Yes"), color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmResetSession = false }) {
                    Text(texts.t("app.cancel", "Cancel"))
                }
            },
        )
    }
}

private fun JSONObject.optCleanString(key: String, fallback: String = ""): String =
    if (isNull(key)) fallback else optString(key, fallback)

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
