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
import androidx.compose.runtime.collectAsState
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
import app.risuko.mobile.bridge.QrMatrix
import app.risuko.mobile.bridge.ShareSession
import app.risuko.mobile.bridge.ShareTransfer
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.ProgressBar
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ShareScreen(
    texts: Texts,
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
    var resolvedSession by remember { mutableStateOf<ShareSession?>(null) }
    val config by viewModel.config.collectAsState()
    var receiveDir by remember(config.dir) { mutableStateOf(config.dir) }
    var qrCache by remember { mutableStateOf<Map<String, QrMatrix>>(emptyMap()) }
    val transfers by viewModel.share.transfers.collectAsState()
    val account by viewModel.account.account.collectAsState()

    fun performLookup(raw: String) {
        val trimmed = raw.trim()
        if (trimmed.isEmpty()) return
        lookupBusy = true
        resolvedSession = null
        scope.launch {
            val result = viewModel.share.lookUp(trimmed)
            lookupBusy = false
            resolvedSession = result.getOrNull()
            result.onFailure {
                viewModel.showToast(it.message ?: texts.t("share.scan-failed", "Share code not found"))
            }
        }
    }

    LaunchedEffect(initialCode, account.isLoggedIn) {
        if (account.isLoggedIn && !initialCode.isNullOrBlank()) {
            mode = 1
            receiveCode = initialCode
            onConsumeCode()
            performLookup(initialCode)
        }
    }

    LaunchedEffect(transfers) {
        for (url in transfers.mapNotNull { it.url }) {
            if (url !in qrCache) {
                val qr = viewModel.share.qrCode(url).getOrNull() ?: continue
                qrCache = qrCache + (url to qr)
            }
        }
    }

    Column(modifier = Modifier.fillMaxSize()) {
        TopAppBar(
            title = { Text(texts.t("share.title", "Share")) },
        )

        if (!account.isLoggedIn) {
            Box(
                modifier = Modifier
                    .fillMaxSize()
                    .padding(Inset.Page),
                contentAlignment = Alignment.Center,
            ) {
                ElevatedCard(
                    modifier = Modifier.fillMaxWidth(),
                    shape = RoundedCornerShape(20.dp),
                ) {
                    Column(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(Inset.Dialog),
                        horizontalAlignment = Alignment.CenterHorizontally,
                        verticalArrangement = Arrangement.spacedBy(Gap.Group),
                    ) {
                        Box(
                            modifier = Modifier
                                .size(56.dp)
                                .clip(CircleShape)
                                .background(MaterialTheme.colorScheme.primaryContainer),
                            contentAlignment = Alignment.Center,
                        ) {
                            Icon(
                                RisukoIcons.Share,
                                contentDescription = null,
                                tint = MaterialTheme.colorScheme.onPrimaryContainer,
                                modifier = Modifier.size(26.dp),
                            )
                        }
                        Text(
                            text = texts.t("share.login-required-title", "Sign in to share files"),
                            style = MaterialTheme.typography.titleMedium,
                            fontWeight = FontWeight.SemiBold,
                            textAlign = TextAlign.Center,
                        )
                        Text(
                            text = texts.t("share.login-required-description", "P2P file sharing requires an account. Sign in to send and receive files securely."),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                        Button(
                            onClick = onOpenLogin,
                            modifier = Modifier.padding(top = Gap.Bound),
                        ) {
                            Text(texts.t("sync.login", "Login"))
                        }
                    }
                }
            }
            return
        }

        SingleChoiceSegmentedButtonRow(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = Inset.Page, vertical = Gap.Bound),
        ) {
            SegmentedButton(
                selected = mode == 0,
                onClick = { mode = 0 },
                shape = SegmentedButtonDefaults.itemShape(index = 0, count = 2),
                label = { Text(texts.t("share.send", "Send")) },
            )
            SegmentedButton(
                selected = mode == 1,
                onClick = { mode = 1 },
                shape = SegmentedButtonDefaults.itemShape(index = 1, count = 2),
                label = { Text(texts.t("share.receive", "Receive")) },
            )
        }

        LazyColumn(
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(Inset.Page),
            verticalArrangement = Arrangement.spacedBy(Gap.Section),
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
                                modifier = Modifier.padding(Inset.Card),
                                verticalArrangement = Arrangement.spacedBy(Gap.Group),
                            ) {
                                Text(
                                    text = texts.t("share.send-title", "Send files"),
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                Text(
                                    text = texts.t("share.send-description", "Pick files to share. The recipient enters the code or opens the link."),
                                    style = MaterialTheme.typography.bodyMedium,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                                ) {
                                    Button(
                                        enabled = !sendBusy,
                                        onClick = {
                                            onPickFiles { paths ->
                                                if (paths.isNotEmpty()) {
                                                    sendBusy = true
                                                    viewModel.share.send(paths, viewModel.stagingDir) { sendBusy = false }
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
                                        Spacer(Modifier.width(Gap.Peer))
                                        Text(texts.t("share.add-files", "Add files"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                                    }
                                    FilledTonalButton(
                                        enabled = !sendBusy,
                                        onClick = {
                                            if (!onRequestStorageAccess()) {
                                                viewModel.showToast(
                                                    texts.t("app.mobile.storage-access-required", "Please grant storage access to share a folder"),
                                                )
                                                return@FilledTonalButton
                                            }
                                            onPickDirectory { dir ->
                                                if (!dir.isNullOrBlank()) {
                                                    if (dir.startsWith("content://")) {
                                                        viewModel.showToast(
                                                            texts.t("app.mobile.folder-unmapped", "Selected folder cannot be mapped to a local storage path"),
                                                        )
                                                        return@onPickDirectory
                                                    }
                                                    sendBusy = true
                                                    viewModel.share.send(listOf(dir), viewModel.stagingDir) { sendBusy = false }
                                                }
                                            }
                                        },
                                        modifier = Modifier
                                            .weight(1f)
                                            .height(44.dp),
                                    ) {
                                        Icon(RisukoIcons.FolderOpen, contentDescription = null, modifier = Modifier.size(18.dp))
                                        Spacer(Modifier.width(Gap.Peer))
                                        Text(texts.t("share.add-folder", "Add folder"), maxLines = 1, overflow = TextOverflow.Ellipsis)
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
                                modifier = Modifier.padding(Inset.Card),
                                verticalArrangement = Arrangement.spacedBy(Gap.Group),
                            ) {
                                Text(
                                    text = texts.t("share.receive-title", "Receive files"),
                                    style = MaterialTheme.typography.titleMedium,
                                    fontWeight = FontWeight.SemiBold,
                                )
                                OutlinedTextField(
                                    value = receiveCode,
                                    onValueChange = { receiveCode = it },
                                    modifier = Modifier.fillMaxWidth(),
                                    singleLine = true,
                                    label = { Text(texts.t("share.code-placeholder", "Enter code")) },
                                    trailingIcon = {
                                        IconButton(onClick = onOpenQrScanner) {
                                            Icon(
                                                RisukoIcons.QrCodeScanner,
                                                contentDescription = texts.t("share.scan-qr", "Scan QR code"),
                                            )
                                        }
                                    },
                                )
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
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
                                            Spacer(Modifier.width(Gap.Peer))
                                        }
                                        Text(texts.t("share.look-up", "Look up"))
                                    }
                                    OutlinedButton(
                                        onClick = onOpenQrScanner,
                                        modifier = Modifier.height(44.dp),
                                    ) {
                                        Icon(RisukoIcons.QrCodeScanner, contentDescription = null, modifier = Modifier.size(18.dp))
                                        Spacer(Modifier.width(Gap.Peer))
                                        Text(texts.t("share.scan-qr", "Scan QR code"))
                                    }
                                }

                                AnimatedVisibility(
                                    visible = resolvedSession != null,
                                    enter = expandVertically() + fadeIn(),
                                    exit = shrinkVertically() + fadeOut(),
                                ) {
                                    resolvedSession?.let { session ->
                                        val totalBytes = session.files.sumOf { it.size }
                                        Column(
                                            modifier = Modifier
                                                .fillMaxWidth()
                                                .clip(RoundedCornerShape(14.dp))
                                                .background(MaterialTheme.colorScheme.surfaceContainerHigh)
                                                .padding(Inset.Well),
                                            verticalArrangement = Arrangement.spacedBy(Gap.Group),
                                        ) {
                                            Text(
                                                text = "${texts.isolate(session.deviceCode)} · ${texts.tArgs("share.n-files", "{{count}} files", "count" to session.files.size)} · ${texts.size(totalBytes)}",
                                                style = MaterialTheme.typography.titleSmall,
                                                fontWeight = FontWeight.SemiBold,
                                            )
                                            for (shared in session.files.take(5)) {
                                                Text(
                                                    text = "${texts.isolate(shared.name)} (${texts.size(shared.size)})",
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
                                                label = { Text(texts.t("task.task-dir", "Save to")) },
                                                trailingIcon = {
                                                    IconButton(onClick = {
                                                        onPickDirectory { d ->
                                                            if (!d.isNullOrBlank()) {
                                                                if (d.startsWith("content://")) {
                                                                    viewModel.showToast(
                                                                        texts.t("app.mobile.folder-unmapped", "Selected folder cannot be mapped to a local storage path"),
                                                                    )
                                                                } else {
                                                                    receiveDir = d
                                                                }
                                                            }
                                                        }
                                                    }) {
                                                        Icon(RisukoIcons.FolderOpen, contentDescription = texts.t("app.browse", "Browse"))
                                                    }
                                                },
                                            )
                                            Button(
                                                onClick = {
                                                    if (!onRequestStorageAccess()) {
                                                        viewModel.showToast(
                                                            texts.t("app.mobile.storage-access-required", "Please grant storage access to save received files"),
                                                        )
                                                        return@Button
                                                    }
                                                    if (receiveDir.startsWith("content://")) {
                                                        viewModel.showToast(
                                                            texts.t("app.mobile.folder-unmapped", "Selected folder cannot be mapped to a local storage path"),
                                                        )
                                                        return@Button
                                                    }
                                                    receiveBusy = true
                                                    scope.launch {
                                                        val result = viewModel.share.receive(session, receiveDir)
                                                        receiveBusy = false
                                                        result.onSuccess {
                                                            resolvedSession = null
                                                            receiveCode = ""
                                                        }.onFailure {
                                                            viewModel.showToast(it.message ?: texts.t("share.status-error", "Failed"))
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
                                                    Spacer(Modifier.width(Gap.Peer))
                                                } else {
                                                    Icon(RisukoIcons.Download, contentDescription = null, modifier = Modifier.size(18.dp))
                                                    Spacer(Modifier.width(Gap.Peer))
                                                }
                                                Text(texts.t("share.choose-folder-receive", "Receive Files"))
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }

            if (transfers.isEmpty()) {
                item {
                    Box(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(vertical = Inset.Empty),
                        contentAlignment = Alignment.Center,
                    ) {
                        Text(
                            text = texts.t("share.empty-hint", "Add files or a folder to start sharing."),
                            style = MaterialTheme.typography.bodyMedium,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                            textAlign = TextAlign.Center,
                        )
                    }
                }
            } else {
                items(transfers, key = { it.id }) { transfer ->
                    ShareTransferCard(
                        texts = texts,
                        transfer = transfer,
                        qrData = transfer.url?.let { qrCache[it] },
                        onCopy = { text ->
                            clipboard.setText(AnnotatedString(text))
                            viewModel.showToast(texts.t("share.copied", "Copied to clipboard"))
                        },
                        onCancel = { viewModel.share.cancel(transfer.id) },
                        onRemove = { viewModel.share.remove(transfer.id) },
                    )
                }
            }
        }
    }
}

@Composable
private fun ShareTransferCard(
    texts: Texts,
    transfer: ShareTransfer,
    qrData: QrMatrix?,
    onCopy: (String) -> Unit,
    onCancel: () -> Unit,
    onRemove: () -> Unit,
) {
    val direction = if (transfer.isSend) "send" else "receive"
    val status = transfer.status.name.lowercase()
    val code = transfer.deviceCode
    val url = transfer.url
    val path = transfer.path
    val transferred = transfer.transferred
    val total = transfer.total
    val speed = transfer.speed
    val error = transfer.error
    val fileCount = transfer.fileCount
    val firstName = transfer.firstFile
        ?: if (transfer.isSend) texts.t("share.send-title", "Send files") else texts.t("share.receive-title", "Receive files")
    val rawProgress = if (total > 0L) (transferred.toDouble() / total.toDouble()).toFloat().coerceIn(0f, 1f) else 0f
    val animatedProgress by animateFloatAsState(targetValue = rawProgress, label = "share-progress")
    val active = transfer.status.isLive
    val directionLabel = if (direction == "send") texts.t("share.send", "Send") else texts.t("share.receive", "Receive")
    val statusLabel = texts.t("share.status-$status", transfer.status.name)
    val pathBadge: Pair<String, Color>? = when (path) {
        "direct" -> texts.t("share.path-direct-short", "P2P") to MaterialTheme.colorScheme.primary
        "relay" -> texts.t("share.path-relay-short", "Relay") to MaterialTheme.colorScheme.secondary
        "mixed" -> texts.t("share.path-mixed-short", "Mixed") to MaterialTheme.colorScheme.tertiary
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
            modifier = Modifier.padding(Inset.Card),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            Row(
                modifier = Modifier.fillMaxWidth(),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(Gap.Group),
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
                Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                    Text(
                        text = shareCardTitle(texts, firstName, fileCount),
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
                        imageVector = if (active) RisukoIcons.Close else RisukoIcons.Delete,
                        contentDescription = if (active) texts.t("share.cancel", "Cancel") else texts.t("share.remove", "Remove"),
                    )
                }
            }

            if (code != null && direction == "send" && active) {
                Column(
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(16.dp))
                        .background(MaterialTheme.colorScheme.surfaceContainerLow)
                        .padding(Inset.Well),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(Gap.Group),
                ) {
                    if (qrData != null) {
                        QrCanvas(
                            qr = qrData,
                            modifier = Modifier
                                .size(180.dp)
                                .aspectRatio(1f),
                        )
                        Text(
                            text = texts.t("share.qr-hint", "Scan to open on another device"),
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
                            text = texts.isolate(code),
                            style = MaterialTheme.typography.headlineMedium,
                            fontFamily = FontFamily.Monospace,
                            fontWeight = FontWeight.Bold,
                            letterSpacing = 3.sp,
                            modifier = Modifier.padding(horizontal = Inset.Card, vertical = Inset.Control),
                        )
                    }

                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                    ) {
                        FilledTonalButton(
                            onClick = { onCopy(code) },
                            modifier = Modifier
                                .weight(1f)
                                .height(42.dp),
                        ) {
                            Icon(RisukoIcons.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                            Spacer(Modifier.width(Gap.Peer))
                            Text(texts.t("share.copy-code", "Copy code"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                        }
                        if (url != null) {
                            OutlinedButton(
                                onClick = { onCopy(url) },
                                modifier = Modifier
                                    .weight(1f)
                                    .height(42.dp),
                            ) {
                                Icon(RisukoIcons.ContentCopy, contentDescription = null, modifier = Modifier.size(16.dp))
                                Spacer(Modifier.width(Gap.Peer))
                                Text(texts.t("share.copy-url", "Copy link"), maxLines = 1, overflow = TextOverflow.Ellipsis)
                            }
                        }
                    }
                }
            }

            if (total > 0L || status in setOf("preparing", "connecting")) {
                Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    if (status in setOf("preparing", "connecting") && transferred == 0L) {
                        LinearProgressIndicator(
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp)
                                .clip(RoundedCornerShape(3.dp)),
                            strokeCap = StrokeCap.Round,
                        )
                    } else {
                        ProgressBar(
                            progress = { animatedProgress },
                            modifier = Modifier
                                .fillMaxWidth()
                                .height(6.dp)
                                .clip(RoundedCornerShape(3.dp)),
                        )
                    }
                    Row(
                        modifier = Modifier.fillMaxWidth(),
                        horizontalArrangement = Arrangement.SpaceBetween,
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Row(
                            verticalAlignment = Alignment.CenterVertically,
                            horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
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
                                        modifier = Modifier.padding(horizontal = Inset.Control, vertical = Inset.Chip),
                                    )
                                }
                            }
                            if (total > 0L) {
                                val pct = (rawProgress * 100f).toInt()
                                Text(
                                    text = "$pct% · ${texts.sizeOf(transferred, total)}",
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                        }
                        if (speed > 0L && status == "transferring") {
                            Text(
                                text = texts.speed(speed),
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
                    text = texts.isolate(error),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}

@Composable
private fun QrCanvas(qr: QrMatrix, modifier: Modifier = Modifier) {
    Box(
        modifier = modifier
            .aspectRatio(1f)
            .clip(RoundedCornerShape(14.dp))
            .background(Color.White)
            .padding(Inset.Well),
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

internal fun shareCardTitle(texts: Texts, firstName: String, fileCount: Int): String =
    texts.isolate(firstName) + if (fileCount > 1) " ${texts.isolate("(+${fileCount - 1})")}" else ""
