package app.risuko.mobile.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AddTaskSheet(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
    initialUri: String?,
    initialFiles: List<String>,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onPickMetadataFiles: ((List<String>) -> Unit) -> Unit,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var tabIndex by remember { mutableIntStateOf(if (initialFiles.isNotEmpty()) 1 else 0) }
    var urlsText by remember { mutableStateOf(initialUri.orEmpty()) }
    var curlText by remember { mutableStateOf("") }
    var selectedFiles by remember { mutableStateOf(initialFiles) }
    var dir by remember { mutableStateOf(state.config.optString("dir")) }
    var outName by remember { mutableStateOf("") }
    var renamePattern by remember { mutableStateOf("") }
    var split by remember { mutableStateOf(state.config.optString("split", "16")) }
    var userAgent by remember { mutableStateOf("") }
    var referer by remember { mutableStateOf("") }
    var cookie by remember { mutableStateOf("") }
    var mirrorMode by remember { mutableStateOf(false) }
    var showAdvanced by remember { mutableStateOf(false) }
    var magnetFiles by remember { mutableStateOf<List<String>>(emptyList()) }
    var statusMsg by remember { mutableStateOf<String?>(null) }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .verticalScroll(rememberScrollState())
                .padding(horizontal = 16.dp)
                .padding(bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            Text(state.t("task.new-task", "New Task"), style = MaterialTheme.typography.titleLarge)

            TabRow(selectedTabIndex = tabIndex) {
                Tab(selected = tabIndex == 0, onClick = { tabIndex = 0 }, text = { Text("Links") })
                Tab(selected = tabIndex == 1, onClick = { tabIndex = 1 }, text = { Text("Torrent / NZB") })
                Tab(selected = tabIndex == 2, onClick = { tabIndex = 2 }, text = { Text("cURL") })
            }

            when (tabIndex) {
                0 -> {
                    OutlinedTextField(
                        value = urlsText,
                        onValueChange = { urlsText = it },
                        label = { Text("HTTP(S), Magnet, eD2K, FTP, HLS URLs") },
                        minLines = 4,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Row(verticalAlignment = Alignment.CenterVertically) {
                            Checkbox(checked = mirrorMode, onCheckedChange = { mirrorMode = it })
                            Text("Mirrors of 1 file", style = MaterialTheme.typography.bodySmall)
                        }
                        TextButton(onClick = {
                            val mag = urlsText.lines().map { it.trim() }.firstOrNull { it.lowercase().startsWith("magnet:") }
                            if (mag == null) {
                                statusMsg = "Enter a magnet: link first"
                            } else {
                                statusMsg = "Resolving magnet metadata..."
                                scope.launch {
                                    val res = RisukoBridge.call("resolve_magnet", JSONObject().put("uri", mag))
                                    val obj = res.getOrNull() as? JSONObject
                                    val arr = obj?.optJSONArray("files")
                                    magnetFiles = buildList {
                                        if (arr != null) {
                                            for (i in 0 until arr.length()) {
                                                val f = arr.optJSONObject(i) ?: continue
                                                add("${f.optString("path")} (${RisukoViewModel.formatBytes(f.optLong("length"))})")
                                            }
                                        }
                                    }
                                    statusMsg = if (res.isFailure) res.exceptionOrNull()?.message else "Resolved ${magnetFiles.size} file(s)"
                                }
                            }
                        }) { Text("Preview Magnet") }
                    }
                    if (magnetFiles.isNotEmpty()) {
                        Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            magnetFiles.take(10).forEach { Text(it, style = MaterialTheme.typography.labelSmall) }
                        }
                    }
                }
                1 -> {
                    OutlinedButton(
                        onClick = { onPickMetadataFiles { picked -> selectedFiles = picked } },
                        modifier = Modifier.fillMaxWidth(),
                    ) {
                        Text("Choose .torrent / .nzb / .meta4 files")
                    }
                    Text(
                        if (selectedFiles.isEmpty()) "No files selected" else selectedFiles.joinToString("\n"),
                        style = MaterialTheme.typography.bodySmall,
                    )
                }
                2 -> {
                    OutlinedTextField(
                        value = curlText,
                        onValueChange = { curlText = it },
                        label = { Text("Paste cURL command") },
                        minLines = 4,
                        modifier = Modifier.fillMaxWidth(),
                    )
                    Button(onClick = {
                        scope.launch {
                            val parsed = RisukoBridge.call("parse_curl", JSONObject().put("raw", curlText))
                                .getOrNull() as? JSONObject
                            if (parsed == null) {
                                statusMsg = "Could not parse cURL"
                            } else {
                                urlsText = parsed.optString("uri")
                                outName = parsed.optString("out")
                                val hdr = parsed.optJSONObject("headers")
                                userAgent = hdr?.optString("userAgent").orEmpty()
                                referer = hdr?.optString("referer").orEmpty()
                                cookie = hdr?.optString("cookie").orEmpty()
                                showAdvanced = true
                                tabIndex = 0
                                statusMsg = "Parsed cURL command"
                            }
                        }
                    }) { Text("Parse cURL") }
                }
            }

            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(8.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                OutlinedTextField(
                    value = dir,
                    onValueChange = { dir = it },
                    label = { Text("Save folder") },
                    singleLine = true,
                    modifier = Modifier.weight(1f),
                )
                OutlinedButton(onClick = { onPickDirectory { picked -> if (!picked.isNullOrBlank()) dir = picked } }) {
                    Text("Browse")
                }
            }

            TextButton(onClick = { showAdvanced = !showAdvanced }) {
                Text(if (showAdvanced) "Hide Advanced" else "Show Advanced")
            }

            if (showAdvanced) {
                OutlinedTextField(value = outName, onValueChange = { outName = it }, label = { Text("Output filename") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = renamePattern, onValueChange = { renamePattern = it }, label = { Text("Batch rename pattern e.g. ep_(01,+1).mp4") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = split, onValueChange = { split = it }, label = { Text("Connections") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = userAgent, onValueChange = { userAgent = it }, label = { Text("User-Agent") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = referer, onValueChange = { referer = it }, label = { Text("Referer") }, singleLine = true, modifier = Modifier.fillMaxWidth())
                OutlinedTextField(value = cookie, onValueChange = { cookie = it }, label = { Text("Cookie") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            }

            statusMsg?.let { Text(it, color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.bodySmall) }

            Spacer(Modifier.height(4.dp))
            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TextButton(onClick = onDismiss) { Text("Cancel") }
                Button(onClick = {
                    val opts = JSONObject()
                    if (dir.isNotBlank()) opts.put("dir", dir.trim())
                    if (outName.isNotBlank()) opts.put("out", outName.trim())
                    if (split.isNotBlank()) opts.put("split", split.trim())
                    if (userAgent.isNotBlank()) opts.put("user-agent", userAgent.trim())
                    if (referer.isNotBlank()) opts.put("referer", referer.trim())
                    if (cookie.isNotBlank()) opts.put("header", JSONArray(listOf("Cookie: ${cookie.trim()}")))

                    if (tabIndex == 1) {
                        if (selectedFiles.isEmpty()) {
                            statusMsg = "Select a file first"
                        } else {
                            viewModel.addLocalMetadataFiles(selectedFiles, opts, onDismiss)
                        }
                    } else {
                        scope.launch {
                            val parsedArr = RisukoBridge.call("parse_links", JSONObject().put("raw", urlsText))
                                .getOrNull() as? JSONArray
                            val uris = mutableListOf<String>()
                            val inlineOuts = mutableListOf<String>()
                            if (parsedArr != null) {
                                for (i in 0 until parsedArr.length()) {
                                    val item = parsedArr.optJSONObject(i) ?: continue
                                    uris.add(item.optString("uri"))
                                    inlineOuts.add(item.optString("out"))
                                }
                            }
                            if (uris.isEmpty()) {
                                statusMsg = "Enter at least one URL"
                                return@launch
                            }
                            val finalOuts = if (renamePattern.isNotBlank() && !mirrorMode) {
                                val built = RisukoBridge.call(
                                    "build_rename_outs",
                                    JSONObject().put("count", uris.size).put("pattern", renamePattern.trim()),
                                ).getOrNull() as? JSONArray
                                buildList {
                                    if (built != null) {
                                        for (i in 0 until built.length()) add(built.optString(i))
                                    }
                                }.takeIf { it.isNotEmpty() }
                            } else {
                                inlineOuts.takeIf { list -> list.any { it.isNotBlank() } }
                            }
                            viewModel.addUris(uris, finalOuts, opts, onDismiss)
                        }
                    }
                }) { Text(state.t("app.submit", "Download")) }
            }
        }
    }
}
