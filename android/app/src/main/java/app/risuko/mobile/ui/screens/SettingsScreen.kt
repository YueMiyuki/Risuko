package app.risuko.mobile.ui.screens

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
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.Search
import androidx.compose.material3.Button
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
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

private enum class SettingsTab(val label: String) {
    Basic("Basic"),
    Network("Network"),
    BitTorrent("BitTorrent"),
    Usenet("Usenet"),
    Sync("Cloud"),
    Maintenance("System"),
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

    var downloadDir by remember(cfg) { mutableStateOf(cfg.optString("dir", "")) }
    var maxConcurrent by remember(cfg) { mutableStateOf(cfg.optString("max-concurrent-downloads", "5")) }
    var split by remember(cfg) { mutableStateOf(cfg.optString("split", "16")) }
    var dlLimit by remember(cfg) { mutableStateOf(cfg.optString("max-overall-download-limit", "0")) }
    var ulLimit by remember(cfg) { mutableStateOf(cfg.optString("max-overall-upload-limit", "0")) }
    var proxyServer by remember(cfg) { mutableStateOf(cfg.optJSONObject("proxy")?.optString("server", "") ?: "") }
    var proxyBypass by remember(cfg) { mutableStateOf(cfg.optJSONObject("proxy")?.optString("bypass", "") ?: "") }
    var btTracker by remember(cfg) { mutableStateOf(cfg.optString("bt-tracker", "")) }
    var listenPort by remember(cfg) { mutableStateOf(cfg.optString("listen-port", "21301")) }
    var rpcPort by remember(cfg) { mutableStateOf(cfg.optString("rpc-listen-port", "16800")) }
    var rpcSecret by remember(cfg) { mutableStateOf(cfg.optString("rpc-secret", "")) }
    var userAgent by remember(cfg) { mutableStateOf(cfg.optString("user-agent", "")) }
    var logLevel by remember(cfg) { mutableStateOf(cfg.optString("log-level", "warn")) }
    var archiveMaxFiles by remember(cfg) { mutableStateOf(cfg.optString("usenet-archive-max-files", "100000")) }
    var archiveMaxBytes by remember(cfg) { mutableStateOf(cfg.optString("usenet-archive-max-bytes", (256L * 1024L * 1024L * 1024L).toString())) }

    var usenetHost by remember { mutableStateOf("") }
    var usenetPort by remember { mutableStateOf("563") }
    var usenetTls by remember { mutableStateOf(true) }
    var usenetUser by remember { mutableStateOf("") }
    var usenetPass by remember { mutableStateOf("") }
    var usenetTestResult by remember { mutableStateOf<String?>(null) }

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
        TopAppBar(title = { Text(state.t("app.preferences", "Settings")) })

        OutlinedTextField(
            value = searchQuery,
            onValueChange = { searchQuery = it },
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 4.dp),
            singleLine = true,
            leadingIcon = { Icon(Icons.Default.Search, contentDescription = null) },
            trailingIcon = {
                if (searchQuery.isNotEmpty()) {
                    IconButton(onClick = { searchQuery = "" }) {
                        Icon(Icons.Default.Close, contentDescription = "Clear")
                    }
                }
            },
            placeholder = { Text("Search settings") },
        )

        if (searchQuery.isNotBlank()) {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(16.dp),
                verticalArrangement = Arrangement.spacedBy(8.dp),
            ) {
                items(searchHits.size) { idx ->
                    val hit = searchHits[idx]
                    ElevatedCard(
                        modifier = Modifier
                            .fillMaxWidth()
                            .clickable {
                                activeTab = when (hit.optString("tab")) {
                                    "usenet" -> SettingsTab.Usenet
                                    "sync", "cloud-sinks" -> SettingsTab.Sync
                                    "advanced" -> {
                                        if (hit.optString("id").contains("bt") || hit.optString("id").contains("port")) {
                                            SettingsTab.BitTorrent
                                        } else {
                                            SettingsTab.Network
                                        }
                                    }
                                    else -> SettingsTab.Basic
                                }
                                searchQuery = ""
                            },
                    ) {
                        Column(modifier = Modifier.padding(14.dp)) {
                            Text(hit.optString("label"), style = MaterialTheme.typography.titleSmall)
                            Text(
                                "${hit.optString("tab")} · ${hit.optString("section")}",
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
                .padding(horizontal = 16.dp, vertical = 6.dp),
            horizontalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            for (tab in SettingsTab.entries) {
                FilterChip(
                    selected = activeTab == tab,
                    onClick = { activeTab = tab },
                    label = { Text(tab.label) },
                )
            }
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            when (activeTab) {
                SettingsTab.Basic -> {
                    item {
                        SectionCard("Appearance") {
                            val themeOptions = listOf("auto" to "Auto", "light" to "Light", "dark" to "Dark")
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
                            ToggleRow(
                                label = "Material You Dynamic Color",
                                checked = state.dynamicColor,
                                onCheckedChange = { viewModel.setDynamicColor(it) },
                            )
                            val currentLabel = state.availableLocales.find { it.tag == state.locale }?.label ?: state.locale
                            ExposedDropdownMenuBox(
                                expanded = localeMenuExpanded,
                                onExpandedChange = { localeMenuExpanded = it },
                            ) {
                                OutlinedTextField(
                                    value = currentLabel,
                                    onValueChange = {},
                                    readOnly = true,
                                    label = { Text("Language") },
                                    trailingIcon = { ExposedDropdownMenuDefaults.TrailingIcon(localeMenuExpanded) },
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .menuAnchor(MenuAnchorType.PrimaryNotEditable),
                                )
                                ExposedDropdownMenu(
                                    expanded = localeMenuExpanded,
                                    onDismissRequest = { localeMenuExpanded = false },
                                ) {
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
                        SectionCard("Storage & Downloads") {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                                horizontalArrangement = Arrangement.spacedBy(8.dp),
                            ) {
                                OutlinedTextField(
                                    value = downloadDir,
                                    onValueChange = { downloadDir = it },
                                    modifier = Modifier.weight(1f),
                                    singleLine = true,
                                    label = { Text("Default download folder") },
                                )
                                IconButton(onClick = {
                                    onPickDirectory { d ->
                                        if (!d.isNullOrBlank()) {
                                            downloadDir = d
                                            viewModel.savePreference(JSONObject().put("dir", d))
                                        }
                                    }
                                }) {
                                    Icon(Icons.Default.FolderOpen, contentDescription = "Pick folder")
                                }
                            }
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(onClick = { viewModel.savePreference(JSONObject().put("dir", downloadDir)) }) {
                                    Text("Save Folder")
                                }
                                OutlinedButton(onClick = {
                                    val granted = onRequestStorageAccess()
                                    if (granted) viewModel.showToast("All-files access already granted")
                                }) {
                                    Text("Storage Access")
                                }
                            }
                            ToggleRow(
                                label = "Resume all on launch",
                                checked = cfg.optBoolean("resume-all-when-app-launched", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("resume-all-when-app-launched", it)) },
                            )
                            ToggleRow(
                                label = "Auto-retry failed downloads",
                                checked = cfg.optBoolean("auto-retry", true),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("auto-retry", it)) },
                            )
                            ToggleRow(
                                label = "Download complete notifications",
                                checked = cfg.optBoolean("task-notification", true),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("task-notification", it)) },
                            )
                        }
                    }
                }

                SettingsTab.Network -> {
                    item {
                        SectionCard("Transfer & Limits") {
                            OutlinedTextField(
                                value = maxConcurrent,
                                onValueChange = { maxConcurrent = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Max concurrent downloads") },
                            )
                            OutlinedTextField(
                                value = split,
                                onValueChange = { split = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Connections per server (split)") },
                            )
                            OutlinedTextField(
                                value = dlLimit,
                                onValueChange = { dlLimit = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Max overall download limit (e.g. 0, 5M)") },
                            )
                            OutlinedTextField(
                                value = ulLimit,
                                onValueChange = { ulLimit = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Max overall upload limit") },
                            )
                            OutlinedTextField(
                                value = userAgent,
                                onValueChange = { userAgent = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("User-Agent") },
                            )
                            Button(onClick = {
                                viewModel.savePreference(
                                    JSONObject()
                                        .put("max-concurrent-downloads", maxConcurrent.toIntOrNull() ?: 5)
                                        .put("split", split.toIntOrNull() ?: 16)
                                        .put("max-overall-download-limit", dlLimit)
                                        .put("max-overall-upload-limit", ulLimit)
                                        .put("user-agent", userAgent),
                                )
                                viewModel.showToast("Transfer settings saved")
                            }) {
                                Text("Save Transfer Settings")
                            }
                        }
                    }

                    item {
                        SectionCard("Proxy, DNS & RPC") {
                            ToggleRow(
                                label = "Enable Proxy",
                                checked = cfg.optJSONObject("proxy")?.optBoolean("enable", false) ?: false,
                                onCheckedChange = { enabled ->
                                    val p = JSONObject()
                                        .put("enable", enabled)
                                        .put("server", proxyServer)
                                        .put("bypass", proxyBypass)
                                    viewModel.savePreference(JSONObject().put("proxy", p))
                                },
                            )
                            OutlinedTextField(
                                value = proxyServer,
                                onValueChange = { proxyServer = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Proxy server (http:// or socks5://)") },
                            )
                            OutlinedTextField(
                                value = proxyBypass,
                                onValueChange = { proxyBypass = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Proxy bypass list") },
                            )
                            ToggleRow(
                                label = "DNS-over-HTTPS (DoH)",
                                checked = cfg.optBoolean("doh-enable", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("doh-enable", it)) },
                            )
                            OutlinedTextField(
                                value = rpcPort,
                                onValueChange = { rpcPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("RPC listen port") },
                            )
                            OutlinedTextField(
                                value = rpcSecret,
                                onValueChange = { rpcSecret = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("RPC secret") },
                            )
                            Button(onClick = {
                                val p = JSONObject()
                                    .put("enable", cfg.optJSONObject("proxy")?.optBoolean("enable", false) ?: false)
                                    .put("server", proxyServer)
                                    .put("bypass", proxyBypass)
                                viewModel.savePreference(
                                    JSONObject()
                                        .put("proxy", p)
                                        .put("rpc-listen-port", rpcPort.toIntOrNull() ?: 16800)
                                        .put("rpc-secret", rpcSecret),
                                )
                                viewModel.showToast("Network settings saved")
                            }) {
                                Text("Save Network Settings")
                            }
                        }
                    }
                }

                SettingsTab.BitTorrent -> {
                    item {
                        SectionCard("BitTorrent & Trackers") {
                            ToggleRow(
                                label = "Keep seeding after completion",
                                checked = cfg.optBoolean("keep-seeding", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("keep-seeding", it)) },
                            )
                            ToggleRow(
                                label = "Auto-sync trackers",
                                checked = cfg.optBoolean("auto-sync-tracker", true),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("auto-sync-tracker", it)) },
                            )
                            OutlinedTextField(
                                value = listenPort,
                                onValueChange = { listenPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("BT listen port") },
                            )
                            OutlinedTextField(
                                value = btTracker,
                                onValueChange = { btTracker = it },
                                modifier = Modifier.fillMaxWidth(),
                                minLines = 3,
                                maxLines = 6,
                                label = { Text("Trackers (comma separated)") },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(onClick = {
                                    viewModel.savePreference(
                                        JSONObject()
                                            .put("listen-port", listenPort.toIntOrNull() ?: 21301)
                                            .put("bt-tracker", btTracker),
                                    )
                                    viewModel.showToast("BitTorrent settings saved")
                                }) {
                                    Text("Save")
                                }
                                OutlinedButton(onClick = {
                                    scope.launch {
                                        val res = RisukoBridge.call("sync_trackers")
                                        if (res.isFailure) {
                                            viewModel.showToast(res.exceptionOrNull()?.message ?: "Tracker sync failed")
                                        } else {
                                            val merged = (res.getOrNull() as? JSONObject)?.optString("trackers").orEmpty()
                                            if (merged.isNotBlank()) btTracker = merged
                                            viewModel.loadConfigAndI18n()
                                            viewModel.showToast("Trackers synced")
                                        }
                                    }
                                }) {
                                    Text("Sync Trackers")
                                }
                            }
                        }
                    }
                }

                SettingsTab.Usenet -> {
                    item {
                        SectionCard("Usenet & Archive Extraction") {
                            OutlinedTextField(
                                value = archiveMaxFiles,
                                onValueChange = { archiveMaxFiles = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Max extracted files per archive (default 100000)") },
                            )
                            OutlinedTextField(
                                value = archiveMaxBytes,
                                onValueChange = { archiveMaxBytes = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Max extracted bytes (default 256 GiB)") },
                            )
                            Button(onClick = {
                                viewModel.savePreference(
                                    JSONObject()
                                        .put("usenet-archive-max-files", archiveMaxFiles.toLongOrNull() ?: 100000L)
                                        .put("usenet-archive-max-bytes", archiveMaxBytes.toLongOrNull() ?: (256L * 1024L * 1024L * 1024L)),
                                )
                                viewModel.showToast("Archive limits saved")
                            }) {
                                Text("Save Archive Limits")
                            }
                        }
                    }

                    item {
                        SectionCard("Test NNTP Provider") {
                            OutlinedTextField(
                                value = usenetHost,
                                onValueChange = { usenetHost = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Server host") },
                            )
                            OutlinedTextField(
                                value = usenetPort,
                                onValueChange = { usenetPort = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Port (563 TLS / 119 Plain)") },
                            )
                            ToggleRow(label = "Use TLS", checked = usenetTls, onCheckedChange = { usenetTls = it })
                            OutlinedTextField(
                                value = usenetUser,
                                onValueChange = { usenetUser = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Username") },
                            )
                            OutlinedTextField(
                                value = usenetPass,
                                onValueChange = { usenetPass = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Password") },
                            )
                            Button(
                                enabled = usenetHost.isNotBlank(),
                                onClick = {
                                    scope.launch {
                                        val profile = JSONObject()
                                            .put("id", "mobile-test-profile")
                                            .put("name", usenetHost)
                                            .put("host", usenetHost.trim())
                                            .put("port", usenetPort.toIntOrNull() ?: 563)
                                            .put("tls", usenetTls)
                                            .put("connections", 4)
                                            .put("priority", 0)
                                            .put("enabled", true)
                                        val res = RisukoBridge.call(
                                            "usenet_test_profile",
                                            JSONObject()
                                                .put("profile", profile)
                                                .put("username", usenetUser.ifBlank { JSONObject.NULL })
                                                .put("password", usenetPass.ifBlank { JSONObject.NULL }),
                                        )
                                        usenetTestResult = res.fold(
                                            onSuccess = { (it as? JSONObject)?.optString("message") ?: "Connected" },
                                            onFailure = { it.message ?: "Connection failed" },
                                        )
                                    }
                                },
                            ) {
                                Text("Test Connection")
                            }
                            usenetTestResult?.let {
                                Text(it, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.primary)
                            }
                        }
                    }
                }

                SettingsTab.Sync -> {
                    item {
                        SectionCard("Cloud Account & Sync") {
                            Text(
                                text = if (state.isLoggedIn) {
                                    "Signed in as ${state.userLabel ?: "Account"}"
                                } else {
                                    "Not signed in"
                                },
                                style = MaterialTheme.typography.bodyMedium,
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(onClick = onOpenLogin) {
                                    Text(if (state.isLoggedIn) "Manage Account" else "Sign In")
                                }
                                if (state.isLoggedIn) {
                                    OutlinedButton(onClick = { viewModel.syncNow() }) {
                                        Text("Sync Now")
                                    }
                                }
                            }
                            ToggleRow(
                                label = "Enable Cloud Sync",
                                checked = cfg.optBoolean("cloud-sync-enabled", false),
                                onCheckedChange = { viewModel.savePreference(JSONObject().put("cloud-sync-enabled", it)) },
                            )
                        }
                    }
                }

                SettingsTab.Maintenance -> {
                    item {
                        SectionCard("Diagnostics & Logs") {
                            OutlinedTextField(
                                value = logLevel,
                                onValueChange = { logLevel = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text("Log level (error, warn, info, debug)") },
                            )
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                Button(onClick = onOpenHealth) {
                                    Text("Health & Logs")
                                }
                                OutlinedButton(onClick = {
                                    viewModel.savePreference(JSONObject().put("log-level", logLevel))
                                    viewModel.showToast("Log level saved")
                                }) {
                                    Text("Save Level")
                                }
                            }
                        }
                    }

                    item {
                        SectionCard("Engine & App") {
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                OutlinedButton(onClick = {
                                    scope.launch {
                                        RisukoBridge.call("restart_engine")
                                        viewModel.showToast("Engine restarted")
                                    }
                                }) {
                                    Text("Restart Engine")
                                }
                                OutlinedButton(onClick = {
                                    scope.launch {
                                        RisukoBridge.call("reset_session")
                                        viewModel.refreshTasks()
                                        viewModel.showToast("Session reset")
                                    }
                                }) {
                                    Text("Reset Session")
                                }
                            }
                            Spacer(Modifier.height(4.dp))
                            OutlinedButton(onClick = onOpenAbout, modifier = Modifier.fillMaxWidth()) {
                                Text("About Risuko")
                            }
                        }
                    }
                }
            }
        }
    }
}

@Composable
private fun SectionCard(title: String, content: @Composable () -> Unit) {
    ElevatedCard(modifier = Modifier.fillMaxWidth()) {
        Column(
            modifier = Modifier.padding(16.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(title, style = MaterialTheme.typography.titleMedium, fontWeight = FontWeight.SemiBold)
            content()
        }
    }
}

@Composable
private fun ToggleRow(label: String, checked: Boolean, onCheckedChange: (Boolean) -> Unit) {
    Row(
        modifier = Modifier.fillMaxWidth(),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.SpaceBetween,
    ) {
        Text(label, style = MaterialTheme.typography.bodyMedium, modifier = Modifier.weight(1f))
        Spacer(Modifier.width(8.dp))
        Switch(checked = checked, onCheckedChange = onCheckedChange)
    }
}
