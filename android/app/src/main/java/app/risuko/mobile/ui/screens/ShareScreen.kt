package app.risuko.mobile.ui.screens

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.animateContentSize
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Close
import androidx.compose.material.icons.filled.Delete
import androidx.compose.material.icons.filled.Share
import androidx.compose.material3.Button
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.SegmentedButton
import androidx.compose.material3.SegmentedButtonDefaults
import androidx.compose.material3.SingleChoiceSegmentedButtonRow
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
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
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.bridge.optNullableString
import app.risuko.mobile.ui.RisukoIcons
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
    onRequestStorageAccess: () -> Boolean,
    onOpenQrScanner: () -> Unit,
    onOpenLogin: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val clipboard = LocalClipboardManager.current
    var mode by remember { mutableIntStateOf(0) }
    var receiveCode by remember { mutableStateOf("") }
    var sendBusy by remember { mutableStateOf(false) }
    var lookupBusy by remember { mutableStateOf(false) }
    var receiveBusy by remember { mutableStateOf(false) }
    var resolvedSession by remember { mutableStateOf<JSONObject?>(null) }
    var receiveDir by remember(state.config) { mutableStateOf(state.config.optCleanString("dir", "")) }
    var qrCache by remember { mutableStateOf<Map<String, QrData>>(emptyMap()) }

    fun performLookup(raw: String) {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return
        lookupBusy = true
        resolvedSession = null
        scope.launch {
            val deepLinkId = RisukoViewModel.extractShareIdFromLink(trimmed)
            val res = if (deepLinkId != null) {
                val byId = RisukoBridge.call("share_resolve_id", JSONObject().put("shareId", deepLinkId))
                if (byId.isSuccess) byId else RisukoBridge.call("share_lookup_code", JSONObject().put("input", trimmed))
            } else {
                RisukoBridge.call("share_lookup_code", JSONObject().put("input", trimmed))
            }
            lookupBusy = false
            val obj = res.getOrNull() as? JSONObject
            if (obj != null) {
                resolvedSession = obj
            } else {
                viewModel.showToast(res.exceptionOrNull()?.message ?: state.t("share.scan-failed", "Share code not found"))
            }
        }
    }

    LaunchedEffect(initialCode, state.isLoggedIn) {
        if (state.isLoggedIn && !initialCode.isNullOrBlank()) {
            mode = 1
            receiveCode = initialCode
            onConsumeCode()
            performLookup(initialCode)
        }
    }

    LaunchedEffect(state.shareTransfers) {
        for (item in state.shareTransfers) {
            val url = item.optNullableString("url") ?: continue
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
            title = { Text(state.t("share.title", "Share")) },
        )

        if (!state.isLoggedIn) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(24.dp),
                contentAlignment = Alignment.Center,
            ) {
                ElevatedCard(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(20.dp),
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(24.dp),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(12.dp),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(56.dp)
                                .clip(CircleShape)
                                .background(MaterialTheme.colorScheme.primaryContainer),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                Icons.Default.Share,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onPrimaryContainer,
                                modifier = Modifier.size(26.dp),
                            )
                        }
                        Text(
                            text = state.t("share.login-required-title", "Sign in to share files"),
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.SemiBold,
                            textAlign = TextAlign.Center,
                        )
                        Text(
                            text = state.t("share.login-required-description", "P2P file sharing requires an account. Sign in to send and receive files securely."),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                        Button(
                            onClick = onOpenLogin,
                            modifier = Modifier.padding(top = 4.dp),
                        ) {
                            Text(state.t("sync.login", "Login"))
                        }
                    }
                }
            }
            return
        }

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
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            item {
                AnimatedContent(
                    targetState = mode,
                    transitionSpec = { fadeIn() togetherWith fadeOut() },
                    label = "share-mode-panel",
                ) { currentMode ->
                    if (currentMode == 0) {
                        ElevatedCard(
                            modifier = Modifier.fillMaxWidth(),
                            shape = RoundedCornerShape(18.dp),
                        ) {
                            Column(
                                modifier = Modifier.padding(18.dp),
                                verticalArrangement = Arrangement.spacedBy(14.dp),
                            ) {
                                Text(
                                    text = state.t("share.send-title", "Send files"),
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                Text(
                                    text = state.t("share.send-description", "Pick files to share. The recipient enters the code or opens the link."),
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.spacedBy(10.dp),
                                ) {
                                    Button(
                                        enabled = !sendBusy,
                                        onClick = {
                                            onPickFiles { paths ->
                                                if (paths.isNotEmpty()) {
                                                    sendBusy = true
                                                    scope.launch {
                                                        val res = RisukoBridge.call(
                                                            "share_start_send",
                                                            JSONObject().put("paths", JSONArray(paths)),
                                                        )
                                                        sendBusy = false
                                                        if (res.isFailure) {
                                                            viewModel.showToast(res.exceptionOrNull()?.message ?: state.t("share.status-error", "Failed"))
                                                        }
                                                        viewModel.refreshShares()
                                                    }
                                                }
                                            }
                                        },
                                        modifier = Modifier
                                            .weight(1f)
                                            .height(44.dp),
                                    ) {
                                        if (sendBusy) {
                                            CircularProgressIndicator(
                                                modifier = Modifier.size(16.dp),
                                                strokeWidth = 2.dp,
                                                color = MaterialTheme.colorScheme.onPrimary,
                                            )
                                        } else {
                                            Icon(RisukoIcons.UploadFile, contentDescription = null, modifier = Modifier.size(18.dp))
                                        }
                                        Spacer(Modifier.width(6.dp))
                                        Text(state.t("share.add-files", "Add files"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                    FilledTonalButton(
                                        enabled = !sendBusy,
                                        onClick = {
                                            if (!onRequestStorageAccess()) {
                                                viewModel.showToast(
                                                    state.t("app.mobile.storage-access-required", "Please grant storage access to share a folder"),
                                                )
                                                return@FilledTonalButton
                                            }
                                            onPickDirectory { dir ->
                                                if (!dir.isNullOrBlank()) {
                                                    if (dir.startsWith("content://")) {
                                                        viewModel.showToast(
                                                            state.t("app.mobile.folder-unmapped", "Selected folder cannot be mapped to a local storage path"),
                                                        )
                                                        return@onPickDirectory
                                                    }
                                                    sendBusy = true
                                                    scope.launch {
                                                        val res = RisukoBridge.call(
                                                            "share_start_send",
                                                            JSONObject().put("paths", JSONArray(listOf(dir))),
                                                        )
                                                        sendBusy = false
                                                        if (res.isFailure) {
                                                            viewModel.showToast(res.exceptionOrNull()?.message ?: state.t("share.status-error", "Failed"))
                                                        }
                                                        viewModel.refreshShares()
                                                    }
                                                }
                                            }
                                        },
                                        modifier = Modifier
                                            .weight(1f)
                                            .height(44.dp),
                                    ) {
                                        Icon(RisukoIcons.FolderOpen, contentDescription = null, modifier = Modifier.size(18.dp))
                                        Spacer(Modifier.width(6.dp))
                                        Text(state.t("share.add-folder", "Add folder"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                }
                            }
                        }
                    } else {
                        ElevatedCard(
                            modifier = Modifier
                                .fillMaxWidth()
                                .animateContentSize(),
                            shape = RoundedCornerShape(18.dp),
                        ) {
                            Column(
                                modifier = Modifier.padding(18.dp),
                                verticalArrangement = Arrangement.spacedBy(12.dp),
                            ) {
                                Text(
                                    text = state.t("share.receive-title", "Receive files"),
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                OutlinedTextField(
                                    value = receiveCode,
                                    onValueChange = { receiveCode = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    label = { Text(state.t("share.code-placeholder", "Enter code")) },
                                    trailingIcon = {
                                        IconButton(onClick = onOpenQrScanner) {
                                            Icon(
                                                RisukoIcons.QrCodeScanner,
                                                contentDescription = state.t("share.scan-qr", "Scan QR code"),
                                            )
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
                                        modifier = Modifier
                                            .weight(1f)
                                            .height(44.dp),
                                    ) {
                                        if (lookupBusy) {
                                            CircularProgressIndicator(
                                                modifier = Modifier.size(16.dp),
                                                strokeWidth = 2.dp,
                                                color = MaterialTheme.colorScheme.onPrimary,
                                            )
                                            Spacer(Modifier.width(8.dp))
                                        }
                                        Text(state.t("share.look-up", "Look up"))
                                    }
                                    OutlinedButton(
                                        onClick = onOpenQrScanner,
                                        modifier = Modifier.height(44.dp),
                                    ) {
                                        Icon(RisukoIcons.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                                        Spacer(Modifier.width(6.dp))
                                        Text(state.t("share.scan-qr", "Scan QR code"))
                                    }
                                }

                                AnimatedVisibility(
                                    visible = resolvedSession != null,
                                    enter = expandVertically() + fadeIn(),
                                    exit = shrinkVertically() + fadeOut(),
                                ) {
                                    resolvedSession?.let { sess ->
                                        val filesArr = sess.optJSONArray("files") ?: JSONArray()
                                        val totalBytes = (0 until filesArr.length()).sumOf { i ->
                                            filesArr.optJSONObject(i)?.optLong("size", 0L) ?: 0L
                                        }
                                        Column(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .clip(RoundedCornerShape(14.dp))
                                                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                                                .padding(14.dp),
                                            verticalArrangement = Arrangement.spacedBy(10.dp),
                                        ) {
                                            Text(
                                                text = "${sess.optCleanString("deviceCode")} · ${state.tArgs("share.n-files", "{{count}} files", "count" to filesArr.length())} · ${RisukoViewModel.formatBytes(totalBytes)}",
                                                style = MaterialTheme.typography.titleSmall,
                                                fontWeight = FontWeight.SemiBold,
                                            )
                                            for (i in 0 until minOf(filesArr.length(), 5)) {
                                                val f = filesArr.optJSONObject(i) ?: continue
                                                val fname = f.optNullableString("relPath") ?: f.optCleanString("name")
                                                Text(
                                                    text = "$fname (${RisukoViewModel.formatBytes(f.optLong("size", 0L))})",
                                                    style = MaterialTheme.typography.bodySmall,
                                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                                    maxLines = 1,
                                                    overflow = TextOverflow.Ellipsis,
                                                )
                                            }
                                            OutlinedTextField(
                                                value = receiveDir,
                                                onValueChange = { receiveDir = it },
                                                modifier = Modifier.fillMaxWidth(),
                                                singleLine = true,
                                                label = { Text(state.t("task.task-dir", "Save to")) },
                                                trailingIcon = {
                                                    IconButton(onClick = {
                                                        onPickDirectory { d ->
                                                            if (!d.isNullOrBlank()) {
                                                                if (d.startsWith("content://")) {
                                                                    viewModel.showToast(
                                                                        state.t("app.mobile.folder-unmapped", "Selected folder cannot be mapped to a local storage path"),
                                                                    )
                                                                } else {
                                                                    receiveDir = d
                                                                }
                                                            }
                                                        }
                                                    }) {
                                                        Icon(RisukoIcons.FolderOpen, contentDescription = state.t("app.browse", "Browse"))
                                                    }
                                                },
                                            )
                                            Button(
                                                onClick = {
                                                    if (!onRequestStorageAccess()) {
                                                        viewModel.showToast(
                                                            state.t("app.mobile.storage-access-required", "Please grant storage access to save received files"),
                                                        )
                                                        return@Button
                                                    }
                                                    if (receiveDir.startsWith("content://")) {
                                                        viewModel.showToast(
                                                            state.t("app.mobile.folder-unmapped", "Selected folder cannot be mapped to a local storage path"),
                                                        )
                                                        return@Button
                                                    }
                                                    receiveBusy = true
                                                    scope.launch {
                                                        val res = RisukoBridge.call(
                                                            "share_start_receive",
                                                            JSONObject()
                                                                .put("session", sess)
                                                                .put("destDir", receiveDir),
                                                        )
                                                        receiveBusy = false
                                                        if (res.isFailure) {
                                                            viewModel.showToast(
                                                                res.exceptionOrNull()?.message ?: state.t("share.status-error", "Failed"),
                                                            )
                                                        } else {
                                                            resolvedSession = null
                                                            receiveCode = ""
                                                            viewModel.refreshShares()
                                                        }
                                                    }
                                                },
                                                enabled = receiveDir.isNotBlank() && !receiveBusy,
                                                modifier = Modifier
                                                    .fillMaxWidth()
                                                    .height(44.dp),
                                            ) {
                                                if (receiveBusy) {
                                                    CircularProgressIndicator(
                                                        modifier = Modifier.size(16.dp),
                                                        strokeWidth = 2.dp,
                                                        color = MaterialTheme.colorScheme.onPrimary,
                                                    )
                                                    Spacer(Modifier.width(8.dp))
                                                } else {
                                                    Icon(RisukoIcons.Download, contentDescription = null, modifier = Modifier.size(18.dp))
                                                    Spacer(Modifier.width(6.dp))
                                                }
                                                Text(state.t("share.choose-folder-receive", "Receive Files"))
                                            }
                                        }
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
                            .padding(vertical = 36.dp),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = state.t("share.empty-hint", "Add files or a folder to start sharing."),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                    }
                }
            } else {
                items(state.shareTransfers, key = { it.optCleanString("id") }) { transfer ->
                    ShareTransferCard(
                        state = state,
                        transfer = transfer,
                        qrData = transfer.optNullableString("url")?.let { qrCache[it] },
                        onCopy = { text ->
                            clipboard.setText(AnnotatedString(text))
                            viewModel.showToast(state.t("share.copied", "Copied to clipboard"))
                        },
                        onCancel = { viewModel.cancelShare(transfer.optCleanString("id")) },
                        onRemove = { viewModel.removeShare(transfer.optCleanString("id")) },
                    )
                }
            }
        }
    }
}

@Composable
private fun ShareTransferCard(
    state: RisukoUiState,
    transfer: JSONObject,
    qrData: QrData?,
    onCopy: (String) -> Unit,
    onCancel: () -> Unit,
    onRemove: () -> Unit,
) {
    val direction = transfer.optCleanString("direction", "send")
    val status = transfer.optCleanString("status", "")
    val code = transfer.optNullableString("deviceCode")
    val url = transfer.optNullableString("url")
    val path = transfer.optCleanString("path", "").lowercase()
    val transferred = transfer.optLong("transferred", 0L)
    val total = transfer.optLong("total", 0L)
    val speed = transfer.optDouble("speedBps", 0.0).toLong()
    val error = transfer.optNullableString("error")
    val files = transfer.optJSONArray("files")
    val fileCount = files?.length() ?: 0
    val firstName = files?.optJSONObject(0)?.optNullableString("name")
        ?: if (direction == "send") state.t("share.send-title", "Send files") else state.t("share.receive-title", "Receive files")
    val rawProgress = if (total > 0L) (transferred.toDouble() / total.toDouble()).toFloat().coerceIn(0f, 1f) else 0f
    val animatedProgress by animateFloatAsState(targetValue = rawProgress, label = "share-progress")
    val active = status in setOf("preparing", "waiting", "connecting", "transferring")
    val directionLabel = if (direction == "send") state.t("share.send", "Send") else state.t("share.receive", "Receive")
    val statusLabel = state.t("share.status-${status.lowercase()}", status.replaceFirstChar { it.uppercase() })
    val pathBadge: Pair<String, Color>? = when (path) {
        "direct" -> state.t("share.path-direct-short", "P2P") to MaterialTheme.colorScheme.primary
        "relay" -> state.t("share.path-relay-short", "Relay") to MaterialTheme.colorScheme.secondary
        "mixed" -> state.t("share.path-mixed-short", "Mixed") to MaterialTheme.colorScheme.tertiary
        else -> null
    }

    ElevatedCard(
        modifier = Modifier
            .fillMaxWidth()
            .animateContentSize(),
        shape = RoundedCornerShape(18.dp),
        colors = CardDefaults.elevatedCardColors(),
    ) {
        Column(
            modifier = Modifier.padding(18.dp),
            verticalArrangement = Arrangement.spacedBy(14.dp),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(12.dp),
            ) {
                Box(
                    modifier = Modifier
                        .size(40.dp)
                        .clip(CircleShape)
                        .background(MaterialTheme.colorScheme.primaryContainer),
                    contentAlignment = Alignment.Center,
                ) {
                    Icon(
                        imageVector = if (direction == "send") RisukoIcons.UploadFile else RisukoIcons.Download,
                        contentDescription = null,
                        tint = MaterialTheme.colorScheme.onPrimaryContainer,
                        modifier = Modifier.size(20.dp),
                    )
                }
                Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(
                        text = if (fileCount > 1) "$firstName (+${fileCount - 1})" else firstName,
                        style = MaterialTheme.typography.titleMedium,
                        fontWeight = FontWeight.SemiBold,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                    )
                    Text(
                        text = "$directionLabel · $statusLabel",
                        style = MaterialTheme.typography.labelMedium,
                        color = if (status == "error") MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary,
                    )
                }
                IconButton(onClick = if (active) onCancel else onRemove) {
                    Icon(
                        imageVector = if (active) Icons.Default.Close else Icons.Default.Delete,
                        contentDescription = if (active) state.t("share.cancel", "Cancel") else state.t("share.remove", "Remove"),
                    )
                }
            }

            if (code != null && direction == "send" && active) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .background(MaterialTheme.colorScheme.surfaceContainerLow)
                        .padding(16.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(12.dp),
                ) {
                    if (qrData != null) {
                        QrCanvas(
                            qr = qrData,
                            modifier = Modifier
                                .size(180.dp)
                                .aspectRatio(1f),
                        )
                        Text(
                            text = state.t("share.qr-hint", "Scan to open on another device"),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                    }

                    Surface(
                        shape = RoundedCornerShape(12.dp),
                        color = MaterialTheme.colorScheme.surfaceContainerHigh,
                    ) {
                        Text(
                            text = code,
                            style = MaterialTheme.typography.headlineMedium,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            letterSpacing = 3.sp,
                            modifier = Modifier.padding(horizontal = 20.dp, vertical = 8.dp),
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(10.dp),
                    ) {
                        FilledTonalButton(
                            onClick = { onCopy(code) },
                            modifier = Modifier
                                .weight(1f)
                                .height(42.dp),
                        ) {
                            Icon(RisukoIcons.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(6.dp))
                            Text(state.t("share.copy-code", "Copy code"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        if (url != null) {
                            OutlinedButton(
                                onClick = { onCopy(url) },
                                modifier = Modifier
                                    .weight(1f)
                                    .height(42.dp),
                            ) {
                                Icon(RisukoIcons.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(6.dp))
                                Text(state.t("share.copy-url", "Copy link"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                }
            }

            if (total > 0L || status in setOf("preparing", "connecting")) {
                Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                    if (status in setOf("preparing", "connecting") && transferred == 0L) {
                        LinearProgressIndicator(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp)
                                .clip(RoundedCornerShape(3.dp)),
                            strokeCap = StrokeCap.Round,
                        )
                    } else {
                        LinearProgressIndicator(
                            progress = { animatedProgress },
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp)
                                .clip(RoundedCornerShape(3.dp)),
                            strokeCap = StrokeCap.Round,
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(8.dp),
                        ) {
                            if (pathBadge != null) {
                                val (badgeLabel, badgeTint) = pathBadge
                                Surface(
                                    shape = RoundedCornerShape(6.dp),
                                    color = badgeTint.copy(alpha = 0.14f),
                                ) {
                                    Text(
                                        text = badgeLabel,
                                        style = MaterialTheme.typography.labelSmall,
                                        fontWeight = FontWeight.SemiBold,
                                        color = badgeTint,
                                        modifier = Modifier.padding(horizontal = 8.dp, vertical = 3.dp),
                                    )
                                }
                            }
                            if (total > 0L) {
                                val pct = (rawProgress * 100f).toInt()
                                Text(
                                    text = "$pct% · ${RisukoViewModel.formatBytes(transferred)} / ${RisukoViewModel.formatBytes(total)}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        if (speed > 0L && status == "transferring") {
                            Text(
                                text = "${RisukoViewModel.formatBytes(speed)}/s",
                                style = MaterialTheme.typography.labelMedium,
                                fontWeight = FontWeight.Medium,
                                color = MaterialTheme.colorScheme.primary,
                            )
                        }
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
            .aspectRatio(1f)
            .clip(RoundedCornerShape(14.dp))
            .background(Color.White)
            .padding(10.dp),
    ) {
        Canvas(modifier = Modifier.fillMaxSize()) {
            val side = minOf(size.width, size.height)
            val cell = side / qr.width
            val ox = (size.width - side) / 2f
            val oy = (size.height - side) / 2f
            for (y in 0 until qr.width) {
                val row = y * qr.width
                for (x in 0 until qr.width) {
                    if (qr.modules[row + x]) {
                        drawRect(
                            color = Color.Black,
                            topLeft = Offset(ox + x * cell, oy + y * cell),
                            size = Size(cell + 0.5f, cell + 0.5f),
                        )
                    }
                }
            }
        }
    }
}
