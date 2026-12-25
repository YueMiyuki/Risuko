package app.risuko.mobile.ui.screens

import android.net.Uri
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.ExperimentalLayoutApi
import androidx.compose.foundation.layout.FlowRow
import androidx.compose.material3.AssistChip
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.text.input.KeyboardType
import app.risuko.mobile.bridge.AddOptions
import app.risuko.mobile.bridge.CurlCommand
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.TorrentContent
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.tasks.AdvancedOptions
import app.risuko.mobile.ui.tasks.BusyButton
import app.risuko.mobile.ui.tasks.CheckRow
import app.risuko.mobile.ui.tasks.ChosenFiles
import app.risuko.mobile.ui.tasks.Field
import app.risuko.mobile.ui.tasks.FolderField
import app.risuko.mobile.ui.tasks.MagnetFiles
import app.risuko.mobile.ui.tasks.TaskSheet
import app.risuko.mobile.ui.tasks.clipboardText
import app.risuko.mobile.ui.theme.Gap
import kotlinx.coroutines.launch

private fun String.lineList() = lines().map { it.trim() }.filter { it.isNotEmpty() }

private fun String.appendLine(line: String) = if (isBlank()) line else trimEnd() + "\n" + line

// The one magnet link of the box, whose files can be chosen before it is added
internal fun singleMagnet(links: String): String? =
    links.lineList().singleOrNull()?.takeIf { it.startsWith("magnet:", ignoreCase = true) }

private class Preview(val link: String, val content: TorrentContent, val picked: Set<Int>)

@OptIn(ExperimentalLayoutApi::class)
@Composable
fun AddTaskSheet(
    texts: Texts,
    viewModel: RisukoViewModel,
    initialUri: String?,
    initialFiles: List<String>,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onPickMetadataFiles: ((List<String>) -> Unit) -> Unit,
    onDismiss: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val haptics = LocalHapticFeedback.current
    val config by viewModel.config.collectAsState()

    var links by remember { mutableStateOf("") }
    var files by remember { mutableStateOf(emptyList<String>()) }
    var options by remember { mutableStateOf(AddOptions(dir = config.dir, split = config.split)) }
    var renamePattern by remember { mutableStateOf("") }
    var isMirrors by remember { mutableStateOf(false) }
    var isAdvancedOpen by remember { mutableStateOf(false) }
    var isResolving by remember { mutableStateOf(false) }
    var isAdding by remember { mutableStateOf(false) }
    var isScanning by remember { mutableStateOf(false) }
    var preview by remember { mutableStateOf<Preview?>(null) }
    var status by remember { mutableStateOf<String?>(null) }
    var error by remember { mutableStateOf<String?>(null) }
    var command by remember { mutableStateOf<CurlCommand?>(null) }

    LaunchedEffect(config) {
        if (options.dir.isBlank()) options = options.copy(dir = config.dir)
    }

    // A pasted or shared cURL command is taken apart, so that what it sends can be seen
    fun readCurl(text: String) {
        if (!text.trimStart().startsWith("curl ")) return
        scope.launch {
            // Several commands in one box are added one by one, each with its own headers
            if (viewModel.add.countLinks(text) > 1) return@launch
            val read = viewModel.add.parseCurlCommand(text).getOrNull()
            if (links != text) return@launch
            if (read == null) {
                error = texts.t("app.mobile.parse-curl-failed", "Could not parse cURL command")
                return@launch
            }
            command = read
            links = read.uri
            options = options.copy(
                out = read.out,
                userAgent = read.userAgent,
                referer = read.referer,
                cookie = read.cookie,
                authorization = read.authorization,
                proxy = read.proxy,
            )
            isAdvancedOpen = true
            status = texts.t("app.mobile.parse-curl-ok", "Parsed cURL command")
        }
    }

    fun edit(text: String) {
        val isPaste = text.length > links.length + 1
        links = text
        error = null
        if (preview?.link != singleMagnet(text)) preview = null
        // What a command sends to its host goes to no other
        val host = command?.let { Uri.parse(it.uri).host }
        if (host != null && text.lineList().any { Uri.parse(it).host != host }) {
            options = options.copy(out = "", referer = "", cookie = "", authorization = "")
            command = null
        }
        if (isPaste) readCurl(text)
    }

    LaunchedEffect(initialUri) {
        if (!initialUri.isNullOrBlank()) edit(initialUri)
    }
    LaunchedEffect(initialFiles) {
        files = (files + initialFiles).distinct()
    }

    fun resolve(magnet: String) {
        isResolving = true
        error = null
        status = texts.t("task.loading-resolve-magnet", "Resolving magnet metadata...")
        scope.launch {
            val result = viewModel.add.resolveMagnet(magnet)
            isResolving = false
            status = null
            result.onSuccess { content ->
                if (singleMagnet(links) == magnet) {
                    preview = Preview(magnet, content, content.files.map { it.index }.toSet())
                }
            }.onFailure { error = it.message }
        }
    }

    fun submit() {
        if (links.isBlank() && files.isEmpty()) {
            error = texts.t("task.new-task-uris-required", "Please enter at least one valid resource url")
            return
        }
        val chosen = preview?.takeIf { it.picked.size < it.content.files.size }
        isAdding = true
        error = null
        status = null
        scope.launch {
            var failure: String? = null
            if (links.isNotBlank()) {
                val selectFile = chosen?.picked?.sorted()?.joinToString(",").orEmpty()
                val mirrors = isMirrors && links.lineList().size > 1
                viewModel.add.addLinks(links, mirrors, renamePattern, options.copy(selectFile = selectFile))
                    .onSuccess {
                        links = ""
                        preview = null
                    }
                    .onFailure { failure = it.message }
            }
            if (failure == null && files.isNotEmpty()) {
                viewModel.add.addFiles(files, options)
                    .onSuccess { added ->
                        // Only what failed stays, so that another try adds nothing twice
                        files = added.filter { it.error != null }.map { it.path }
                        failure = added.mapNotNull { it.error }.joinToString("\n").ifEmpty { null }
                    }
                    .onFailure { failure = it.message }
            }
            isAdding = false
            error = failure
            if (failure == null) {
                haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                onDismiss()
            }
        }
    }

    TaskSheet(
        title = texts.t("task.new-task", "New Task"),
        onDismiss = onDismiss,
        error = error?.let(texts::isolate),
        actions = {
            TextButton(onClick = onDismiss, enabled = !isAdding) { Text(texts.t("app.cancel", "Cancel")) }
            BusyButton(
                texts.t("task.clipboard-download-accept", "Download"),
                onClick = ::submit,
                isBusy = isAdding,
                enabled = !options.dir.startsWith("content://") && preview?.picked?.isEmpty() != true,
            )
        },
    ) {
        Field(
            value = links,
            onValueChange = ::edit,
            label = texts.t("app.mobile.url-input-label", "HTTP(S), Magnet, eD2K, FTP, HLS URLs"),
            lines = 3..6,
            keyboard = KeyboardType.Uri,
        )
        FlowRow(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
            AssistChip(
                onClick = {
                    val text = context.clipboardText().trim()
                    if (text.isNotEmpty()) edit(links.appendLine(text))
                },
                label = { Text(texts.t("edit.paste", "Paste")) },
            )
            AssistChip(
                onClick = { isScanning = true },
                label = { Text(texts.t("share.scan-qr", "Scan QR code")) },
                leadingIcon = { Icon(RisukoIcons.QrCodeScanner, contentDescription = null) },
            )
            AssistChip(
                onClick = { onPickMetadataFiles { picked -> files = (files + picked).distinct() } },
                label = { Text(texts.t("app.mobile.tab-files", "Torrent / NZB")) },
                leadingIcon = { Icon(RisukoIcons.FolderOpen, contentDescription = null) },
            )
        }
        ChosenFiles(files, texts) { files = files - it }
        if (links.lineList().size > 1) {
            CheckRow(texts.t("app.mobile.mirrors-one-file", "Mirrors of one file"), isMirrors, { isMirrors = it })
        }
        val magnet = singleMagnet(links)
        val shown = preview
        if (shown != null) {
            MagnetFiles(shown.content.files, shown.picked, texts) {
                preview = Preview(shown.link, shown.content, it)
            }
        } else if (magnet != null) {
            BusyButton(
                texts.t("app.mobile.preview-magnet", "Preview magnet"),
                onClick = { resolve(magnet) },
                isBusy = isResolving,
                isSecondary = true,
            )
        }
        FolderField(options.dir, { options = options.copy(dir = it) }, texts, onPickDirectory)
        AdvancedOptions(
            isOpen = isAdvancedOpen,
            onToggle = { isAdvancedOpen = !isAdvancedOpen },
            options = options,
            onChange = { options = it },
            renamePattern = renamePattern,
            onRenamePattern = { renamePattern = it },
            texts = texts,
        )
        status?.let { Text(it, color = MaterialTheme.colorScheme.onSurfaceVariant) }
    }

    if (isScanning) {
        QrScannerSheet(
            texts = texts,
            onScanned = { code ->
                isScanning = false
                edit(links.appendLine(code.trim()))
            },
            onDismiss = { isScanning = false },
        )
    }
}
