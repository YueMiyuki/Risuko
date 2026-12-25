package app.risuko.mobile.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.QrMatrix
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.ShareSession
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.EmptyState
import app.risuko.mobile.ui.theme.Field
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.Problem
import app.risuko.mobile.ui.theme.RowItem
import app.risuko.mobile.ui.theme.ScreenBar
import app.risuko.mobile.ui.theme.Segmented
import app.risuko.mobile.ui.theme.Sheet
import app.risuko.mobile.ui.theme.rememberTick
import kotlinx.coroutines.launch

private enum class ShareMode { Send, Receive }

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
    val account by viewModel.account.account.collectAsState()
    ScreenBar(texts.t("share.title"))
    if (!account.isLoggedIn) {
        Column(Modifier.padding(Inset.Page), verticalArrangement = Arrangement.spacedBy(Gap.Group)) {
            EmptyState(
                RisukoIcons.Share,
                texts.t("share.login-required-title"),
                Modifier.weight(1f),
                hint = texts.t("share.login-required-description"),
            )
            BusyButton(texts.t("sync.login"), onOpenLogin, Modifier.fillMaxWidth())
        }
        return
    }

    val scope = rememberCoroutineScope()
    var mode by rememberSaveable { mutableStateOf(ShareMode.Send) }
    var code by rememberSaveable { mutableStateOf("") }
    var isLooking by remember { mutableStateOf(false) }
    var found by remember { mutableStateOf<ShareSession?>(null) }

    fun lookUp(input: String) {
        if (input.isBlank() || isLooking) return
        isLooking = true
        scope.launch {
            viewModel.share.lookUp(input)
                .onSuccess { found = it }
                .onFailure { viewModel.showToast(it.message.orEmpty()) }
            isLooking = false
        }
    }

    LaunchedEffect(initialCode) {
        if (!initialCode.isNullOrBlank()) {
            mode = ShareMode.Receive
            code = initialCode
            onConsumeCode()
            lookUp(initialCode)
        }
    }

    Segmented(
        listOf(ShareMode.Send to texts.t("share.send"), ShareMode.Receive to texts.t("share.receive")),
        mode,
        Modifier.padding(horizontal = Inset.Page, vertical = Gap.Peer),
    ) { mode = it }

    val actions: @Composable (Modifier) -> Unit = { modifier ->
        Column(
            modifier.padding(horizontal = Inset.Page, vertical = Gap.Group),
            verticalArrangement = Arrangement.spacedBy(Gap.Peer),
        ) {
            if (mode == ShareMode.Send) {
                SendActions(texts, viewModel, onPickFiles, onPickDirectory, onRequestStorageAccess)
            } else {
                Field(
                    code,
                    { code = it },
                    texts.t("share.code-placeholder"),
                    keyboard = KeyboardOptions(autoCorrectEnabled = false, imeAction = ImeAction.Search),
                    actions = KeyboardActions(onSearch = { lookUp(code) }),
                    trailing = {
                        IconButton(onClick = onOpenQrScanner) {
                            Icon(RisukoIcons.QrCodeScanner, contentDescription = texts.t("share.scan-qr"))
                        }
                    },
                )
                BusyButton(
                    texts.t("share.look-up"),
                    onClick = { lookUp(code) },
                    modifier = Modifier.fillMaxWidth(),
                    isBusy = isLooking,
                    enabled = code.isNotBlank(),
                )
            }
        }
    }

    // On its side a phone has no height to spare, so the actions go beside the list
    BoxWithConstraints {
        if (maxWidth > maxHeight) {
            Row {
                Transfers(texts, viewModel, mode == ShareMode.Send, Modifier.weight(1f).fillMaxHeight())
                actions(Modifier.width(320.dp).fillMaxHeight().verticalScroll(rememberScrollState()))
            }
        } else {
            Column {
                Transfers(texts, viewModel, mode == ShareMode.Send, Modifier.weight(1f))
                actions(Modifier.fillMaxWidth())
            }
        }
    }

    found?.let { session ->
        IncomingSheet(
            texts,
            viewModel,
            session,
            onPickDirectory,
            onRequestStorageAccess,
            onReceiving = {
                found = null
                code = ""
            },
            onDismiss = { found = null },
        )
    }
}

@Composable
private fun SendActions(
    texts: Texts,
    viewModel: RisukoViewModel,
    onPickFiles: ((List<String>) -> Unit) -> Unit,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onRequestStorageAccess: () -> Boolean,
) {
    var isSending by remember { mutableStateOf(false) }

    fun send(paths: List<String>) {
        isSending = true
        viewModel.share.send(paths, viewModel.stagingDir) { isSending = false }
    }

    Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
        BusyButton(
            texts.t("share.add-folder"),
            onClick = {
                if (!onRequestStorageAccess()) {
                    viewModel.showToast(texts.t("app.mobile.storage-access-required"))
                } else {
                    onPickDirectory { folder ->
                        when {
                            folder.isNullOrBlank() -> {}
                            folder.startsWith("content://") ->
                                viewModel.showToast(texts.t("app.mobile.folder-unmapped"))
                            else -> send(listOf(folder))
                        }
                    }
                }
            },
            modifier = Modifier.weight(1f).fillMaxHeight(),
            enabled = !isSending,
            isTonal = true,
            icon = RisukoIcons.FolderOpen,
        )
        BusyButton(
            texts.t("share.add-files"),
            onClick = { onPickFiles { paths -> if (paths.isNotEmpty()) send(paths) } },
            modifier = Modifier.weight(1f).fillMaxHeight(),
            isBusy = isSending,
            icon = RisukoIcons.UploadFile,
        )
    }
}

@Composable
private fun Transfers(texts: Texts, viewModel: RisukoViewModel, isSend: Boolean, modifier: Modifier) {
    val all by viewModel.share.transfers.collectAsState()
    val clipboard = LocalClipboardManager.current
    val tick = rememberTick()
    val shown = all.filter { it.isSend == isSend }
    if (shown.isEmpty()) {
        EmptyState(
            if (isSend) RisukoIcons.UploadFile else RisukoIcons.Download,
            texts.t(if (isSend) "share.empty-hint" else "share.receive-description"),
            modifier,
        )
        return
    }
    LazyColumn(
        modifier = modifier.fillMaxWidth(),
        contentPadding = PaddingValues(horizontal = Inset.Page, vertical = Gap.Peer),
        verticalArrangement = Arrangement.spacedBy(Gap.Group),
    ) {
        items(shown, key = { it.id }, contentType = { "transfer" }) { transfer ->
            val url = transfer.url
            val qr by produceState<QrMatrix?>(null, url) {
                value = url?.let { viewModel.share.qrCode(it).getOrNull() }
            }
            TransferCard(
                texts = texts,
                transfer = transfer,
                qr = qr,
                onCopy = { text ->
                    clipboard.setText(AnnotatedString(text))
                    tick()
                    viewModel.showToast(texts.t("share.copied"))
                },
                onCancel = { viewModel.share.cancel(transfer.id) },
                onRemove = { viewModel.share.remove(transfer.id) },
            )
        }
    }
}

@Composable
private fun IncomingSheet(
    texts: Texts,
    viewModel: RisukoViewModel,
    session: ShareSession,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onRequestStorageAccess: () -> Boolean,
    onReceiving: () -> Unit,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val tick = rememberTick()
    val config by viewModel.config.collectAsState()
    var folder by rememberSaveable { mutableStateOf(config.dir) }
    var problem by remember { mutableStateOf<String?>(null) }
    var isStarting by remember { mutableStateOf(false) }

    fun receive() {
        if (!onRequestStorageAccess()) {
            problem = texts.t("app.mobile.storage-access-required")
            return
        }
        isStarting = true
        problem = null
        scope.launch {
            viewModel.share.receive(session, folder)
                .onSuccess {
                    tick()
                    onReceiving()
                }
                .onFailure { problem = it.message }
            isStarting = false
        }
    }

    Sheet(texts.t("share.incoming-files"), onDismiss) {
        if (session.files.isEmpty()) {
            Text(texts.t("share.incoming-pending"), style = MaterialTheme.typography.bodyMedium)
        }
        if (session.files.isNotEmpty()) {
            val count = texts.tArgs("share.n-files", "{{count}} files", "count" to session.files.size)
            val total = texts.size(session.files.sumOf { it.size })
            Text("$count · $total", style = MaterialTheme.typography.titleMedium)
            // Bounded, so that the folder and the button stay in reach however many files are offered
            LazyColumn(Modifier.heightIn(max = 280.dp)) {
                items(session.files) { file ->
                    RowItem(
                        texts.isolate(file.name.ifBlank { texts.t("share.untitled") }),
                        hint = texts.size(file.size),
                    )
                }
            }
        }
        RowItem(
            texts.t("app.mobile.save-to"),
            value = texts.isolate(folder),
            onClick = {
                onPickDirectory { picked ->
                    if (picked.isNullOrBlank()) return@onPickDirectory
                    if (picked.startsWith("content://")) {
                        problem = texts.t("app.mobile.folder-unmapped")
                    } else {
                        problem = null
                        folder = picked
                    }
                }
            },
        )
        Problem(problem)
        BusyButton(
            texts.t("share.receive"),
            onClick = ::receive,
            modifier = Modifier.fillMaxWidth(),
            isBusy = isStarting,
            enabled = folder.isNotBlank(),
            icon = RisukoIcons.Download,
        )
    }
}
