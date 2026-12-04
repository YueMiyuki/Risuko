package app.risuko.mobile.ui.screens

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.ContentCopy
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Download
import androidx.compose.material.icons.filled.FolderOpen
import androidx.compose.material.icons.filled.QrCodeScanner
import androidx.compose.material.icons.filled.UploadFile
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Button
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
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
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject

private data class QrData(val width: Int, val modules: BooleanArray)

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ShareScreen(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
    initialCode: String?,
    onConsumeCode: () -> Unit,
    onPickFiles: ((List<String>) -> Unit) -> Unit,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onOpenQrScanner: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val clipboard = LocalClipboardManager.current
    var mode by remember { mutableStateOf(0) }
    var receiveCode by remember { mutableStateOf("") }
    var lookupBusy by remember { mutableStateOf(false) }
    var resolvedSession by remember { mutableStateOf<JSONObject?>(null) }
    var receiveDir by remember(state.config) { mutableStateOf(state.config.optString("dir", "")) }
    var qrCache by remember { mutableStateOf<Map<String, QrData>>(emptyMap()) }

    fun performLookup(raw: String) {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return
        lookupBusy = true
        resolvedSession = null
        scope.launch {
            val res = RisukoBridge.call("share_lookup_code", JSONObject().put("input", trimmed))
            lookupBusy = false
            val obj = res.getOrNull() as? JSONObject
            if (obj != null) {
                resolvedSession = obj
            } else {
                viewModel.showToast(res.exceptionOrNull()?.message ?: "Share code not found")
            }
        }
    }

    LaunchedEffect(initialCode) {
        if (!initialCode.isNullOrBlank()) {
            mode = 1
            receiveCode = initialCode
            onConsumeCode()
            performLookup(initialCode)
        }
    }

    LaunchedEffect(state.shareTransfers) {
        for (item in state.shareTransfers) {
            val url = item.optString("url").takeIf { it.isNotBlank() } ?: continue
            if (!qrCache.containsKey(url)) {
                val res = RisukoBridge.call("generate_qr", JSONObject().put("content", url))
                val obj = res.getOrNull() as? JSONObject ?: continue
                val width = obj.optInt("width", 0)
                val arr = obj.optJSONArray("modules") ?: continue
                if (width > 0 && arr.length() == width * width) {
                    val mods = BooleanArray(arr.length()) { idx -> arr.optBoolean(idx) }
                    qrCache = qrCache + (url to QrData(width, mods))
                }
            }
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(
            title = { Text(state.t("share.title", "P2P Share")) },
        )

        SingleChoiceSegmentedButtonRow(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp, vertical = 4.dp),
        ) {
            SegmentedButton(
                selected = mode == 0,
                onClick = { mode = 0 },
                shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2),
                label = { Text(state.t("share.send", "Send")) },
            )
            SegmentedButton(
                selected = mode == 1,
                onClick = { mode = 1 },
                shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2),
                label = { Text(state.t("share.receive", "Receive")) },
            )
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(16.dp),
            verticalArrangement = Arrangement.spacedBy(12.dp),
        ) {
            if (mode == 0) {
                item {
                    ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                        Column(
                            modifier = Modifier.padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            Text(
                                text = state.t("share.send-description", "Share files or a folder directly peer-to-peer with a one-time code or QR."),
                                style = MaterialTheme.typography.bodyMedium,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Button(
                                    onClick = {
                                        onPickFiles { paths ->
                                            if (paths.isNotEmpty()) viewModel.startShareSend(paths)
                                        }
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Icon(Icons.Default.UploadFile, contentDescription = null, modifier = Modifier.size(18.dp))
                                    Spacer(Modifier.width(6.dp))
                                    Text(state.t("share.select-files", "Files"))
                                }
                                FilledTonalButton(
                                    onClick = {
                                        onPickDirectory { dir ->
                                            if (!dir.isNullOrBlank()) viewModel.startShareSend(listOf(dir))
                                        }
                                    },
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Icon(Icons.Default.FolderOpen, contentDescription = null, modifier = Modifier.size(18.dp))
                                    Spacer(Modifier.width(6.dp))
                                    Text(state.t("share.select-folder", "Folder"))
                                }
                            }
                        }
                    }
                }
            } else {
                item {
                    ElevatedCard(modifier = Modifier.fillMaxWidth()) {
                        Column(
                            modifier = Modifier.padding(16.dp),
                            verticalArrangement = Arrangement.spacedBy(12.dp),
                        ) {
                            OutlinedTextField(
                                value = receiveCode,
                                onValueChange = { receiveCode = it },
                                modifier = Modifier.fillMaxWidth(),
                                singleLine = true,
                                label = { Text(state.t("share.enter-code", "Share code or link")) },
                                trailingIcon = {
                                    IconButton(onClick = onOpenQrScanner) {
                                        Icon(Icons.Default.QrCodeScanner, contentDescription = "Scan QR")
                                    }
                                },
                            )
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(10.dp),
                            ) {
                                Button(
                                    onClick = { performLookup(receiveCode) },
                                    enabled = receiveCode.isNotBlank() && !lookupBusy,
                                    modifier = Modifier.weight(1f),
                                ) {
                                    Text(if (lookupBusy) "Looking up..." else state.t("share.lookup", "Lookup"))
                                }
                                OutlinedButton(onClick = onOpenQrScanner) {
                                    Icon(Icons.Default.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                                    Spacer(Modifier.width(6.dp))
                                    Text("Scan QR")
                                }
                            }

                            resolvedSession?.let { sess ->
                                val filesArr = sess.optJSONArray("files") ?: JSONArray()
                                val totalBytes = (0 until filesArr.length()).sumOf { i ->
                                    filesArr.optJSONObject(i)?.optLong("size", 0L) ?: 0L
                                }
                                Column(
                                    modifier = Modifier
                                        .fillMaxWidth()
                                        .clip(RoundedCornerShape(12.dp))
                                        .background(MaterialTheme.colorScheme.surfaceVariant.copy(alpha = 0.5f))
                                        .padding(12.dp),
                                    verticalArrangement = Arrangement.spacedBy(6.dp),
                                ) {
                                    Text(
                                        text = "Code: ${sess.optString("deviceCode")} · ${filesArr.length()} file(s) · ${RisukoViewModel.formatBytes(totalBytes)}",
                                        style = MaterialTheme.typography.titleSmall,
                                    )
                                    for (i in 0 until minOf(filesArr.length(), 5)) {
                                        val f = filesArr.optJSONObject(i) ?: continue
                                        Text(
                                            text = "${f.optString("relPath", f.optString("name"))} (${RisukoViewModel.formatBytes(f.optLong("size", 0L))})",
                                            style = MaterialTheme.typography.bodySmall,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                    Row(
                                        modifier = Modifier.fillMaxWidth(),
                                        verticalAlignment = Alignment.CenterVertically,
                                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                                    ) {
                                        OutlinedTextField(
                                            value = receiveDir,
                                            onValueChange = { receiveDir = it },
                                            modifier = Modifier.weight(1f),
                                            singleLine = true,
                                            label = { Text("Save to") },
                                        )
                                        IconButton(onClick = { onPickDirectory { d -> if (!d.isNullOrBlank()) receiveDir = d } }) {
                                            Icon(Icons.Default.FolderOpen, contentDescription = "Pick folder")
                                        }
                                    }
                                    Button(
                                        onClick = {
                                            scope.launch {
                                                val res = RisukoBridge.call(
                                                    "share_start_receive",
                                                    JSONObject()
                                                        .put("session", sess)
                                                        .put("destDir", receiveDir),
                                                )
                                                if (res.isFailure) {
                                                    viewModel.showToast(res.exceptionOrNull()?.message ?: "Receive failed")
                                                } else {
                                                    resolvedSession = null
                                                    receiveCode = ""
                                                    viewModel.refreshShares()
                                                }
                                            }
                                        },
                                        enabled = receiveDir.isNotBlank(),
                                        modifier = Modifier.fillMaxWidth(),
                                    ) {
                                        Icon(Icons.Default.Download, contentDescription = null, modifier = Modifier.size(18.dp))
                                        Spacer(Modifier.width(6.dp))
                                        Text(state.t("share.accept", "Receive Files"))
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if (state.shareTransfers.isEmpty()) {
                item {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = 32.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = state.t("share.no-transfers", "No active share transfers"),
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }
            } else {
                items(state.shareTransfers, key = { it.optString("id") }) { transfer ->
                    ShareTransferCard(
                        transfer = transfer,
                        qrData = transfer.optString("url").takeIf { it.isNotBlank() }?.let { qrCache[it] },
                        onCopy = { text ->
                            clipboard.setText(AnnotatedString(text))
                            viewModel.showToast("Copied")
                        },
                        onCancel = { viewModel.cancelShare(transfer.optString("id")) },
                        onRemove = { viewModel.removeShare(transfer.optString("id")) },
                    )
                }
            }
        }
    }
}

@Composable
private fun ShareTransferCard(
    transfer: JSONObject,
    qrData: QrData?,
    onCopy: (String) -> Unit,
    onCancel: () -> Unit,
    onRemove: () -> Unit,
) {
    val direction = transfer.optString("direction", "send")
    val status = transfer.optString("status", "")
    val code = transfer.optString("deviceCode")
    val url = transfer.optString("url")
    val path = transfer.optString("path", "")
    val transferred = transfer.optLong("transferred", 0L)
    val total = transfer.optLong("total", 0L)
    val speed = transfer.optDouble("speedBps", 0.0).toLong()
    val error = transfer.optString("error").takeIf { it.isNotBlank() }
    val files = transfer.optJSONArray("files")
    val fileCount = files?.length() ?: 0
    val firstName = files?.optJSONObject(0)?.optString("name")?.takeIf { it.isNotBlank() }
        ?: if (direction == "send") "Outgoing Share" else "Incoming Share"
    val progress = if (total > 0L) (transferred.toDouble() / total.toDouble()).toFloat().coerceIn(0f, 1f) else 0f
    val active = status in setOf("preparing", "waiting", "connecting", "transferring")

    ElevatedCard(
        modifier = Modifier.fillMaxWidth(),
        colors = CardDefaults.elevatedCardColors(),
    ) {
        Column(
            modifier = Modifier.padding(14.dp),
            verticalArrangement = Arrangement.spacedBy(8.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(
                        text = if (fileCount > 1) "$firstName (+${fileCount - 1})" else firstName,
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "${direction.uppercase()} · ${status.uppercase()}",
                        style = MaterialTheme.typography.labelMedium,
                        color = MaterialTheme.colorScheme.primary,
                    )
                }
                if (path.isNotBlank() && path != "unknown") {
                    AssistChip(
                        onClick = {},
                        label = { Text(path.replaceFirstChar { it.uppercase() }) },
                    )
                }
                IconButton(onClick = if (active) onCancel else onRemove) {
                    Icon(
                        imageVector = if (active) Icons.Default.Close else Icons.Default.Delete,
                        contentDescription = if (active) "Cancel" else "Remove",
                    )
                }
            }

            if (code.isNotBlank() && direction == "send" && active) {
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    verticalAlignment = Alignment.CenterVertically,
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                        Text(
                            text = code,
                            style = MaterialTheme.typography.headlineSmall,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                        )
                        Row(horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                            OutlinedButton(onClick = { onCopy(code) }) {
                                Icon(Icons.Default.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(4.dp))
                                Text("Code")
                            }
                            if (url.isNotBlank()) {
                                OutlinedButton(onClick = { onCopy(url) }) {
                                    Icon(Icons.Default.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                                    Spacer(Modifier.width(4.dp))
                                    Text("Link")
                                }
                            }
                        }
                    }
                    if (qrData != null) {
                        QrCanvas(qr = qrData, modifier = Modifier.size(108.dp))
                    }
                }
            }

            if (total > 0L) {
                LinearProgressIndicator(
                    progress = { progress },
                    modifier = Modifier.fillMaxWidth(),
                )
                Row(
                    modifier = Modifier.fillMaxWidth(),
                    horizontalArrangement = Arrangement.SpaceBetween,
                ) {
                    Text(
                        text = "${RisukoViewModel.formatBytes(transferred)} / ${RisukoViewModel.formatBytes(total)}",
                        style = MaterialTheme.typography.bodySmall,
                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                    )
                    if (speed > 0L) {
                        Text(
                            text = "${RisukoViewModel.formatBytes(speed)}/s",
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.primary,
                        )
                    }
                }
            }

            if (error != null) {
                Text(
                    text = error,
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}

@Composable
private fun QrCanvas(qr: QrData, modifier: Modifier = Modifier) {
    Box(
        modifier = modifier
            .clip(RoundedCornerShape(10.dp))
            .background(Color.White)
            .padding(6.dp),
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val cellW = size.width / qr.width
            val cellH = size.height / qr.width
            for (y in 0 until qr.width) {
                val row = y * qr.width
                for (x in 0 until qr.width) {
                    if (qr.modules[row + x]) {
                        drawRect(
                            color = Color.Black,
                            topLeft = Offset(x * cellW, y * cellH),
                            size = Size(cellW + 0.5f, cellH + 0.5f),
                        )
                    }
                }
            }
        }
    }
}
