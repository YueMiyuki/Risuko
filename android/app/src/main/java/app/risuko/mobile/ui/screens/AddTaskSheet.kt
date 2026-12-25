package app.risuko.mobile.ui.screens

import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Tab
import androidx.compose.material3.TabRow
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.rememberModalBottomSheetState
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
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.AddOptions
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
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
    val scrollState = rememberScrollState()
    val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
    var tabIndex by remember { mutableIntStateOf(if (initialFiles.isNotEmpty()) 1 else 0) }
    var urlsText by remember { mutableStateOf(initialUri.orEmpty()) }
    var curlText by remember { mutableStateOf("") }
    var selectedFiles by remember { mutableStateOf(initialFiles) }
    val config by viewModel.config.collectAsState()
    var dir by remember { mutableStateOf(config.dir) }
    var outName by remember { mutableStateOf("") }
    var renamePattern by remember { mutableStateOf("") }
    var split by remember { mutableStateOf(config.split) }
    var userAgent by remember { mutableStateOf("") }
    var referer by remember { mutableStateOf("") }
    var cookie by remember { mutableStateOf("") }
    var mirrorMode by remember { mutableStateOf(false) }
    var showAdvanced by remember { mutableStateOf(false) }
    var magnetBusy by remember { mutableStateOf(false) }
    var curlBusy by remember { mutableStateOf(false) }
    var submitBusy by remember { mutableStateOf(false) }
    var magnetFiles by remember { mutableStateOf<List<String>>(emptyList()) }
    var statusMsg by remember { mutableStateOf<String?>(null) }

    val chevronRotation by animateFloatAsState(
        targetValue = if (showAdvanced) 180f else 0f,
        label = "advanced-chevron",
    )

    LaunchedEffect(config) {
        if (dir.isBlank()) dir = config.dir
        if (split.isBlank()) split = config.split
    }

    LaunchedEffect(initialUri) {
        if (!initialUri.isNullOrBlank()) {
            urlsText = initialUri
            tabIndex = 0
        }
    }

    LaunchedEffect(initialFiles) {
        if (initialFiles.isNotEmpty()) {
            selectedFiles = initialFiles
            tabIndex = 1
        }
    }

    LaunchedEffect(showAdvanced) {
        if (showAdvanced) {
            delay(140)
            scrollState.animateScrollTo(scrollState.maxValue)
        }
    }

    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = sheetState,
    ) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .navigationBarsPadding()
                .imePadding(),
        ) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(scrollState)
                    .padding(horizontal = Inset.Dialog),
                verticalArrangement = Arrangement.spacedBy(Gap.Group),
            ) {
                Text(texts.t("task.new-task", "New Task"), style = MaterialTheme.typography.titleLarge)

                TabRow(selectedTabIndex = tabIndex) {
                    Tab(selected = tabIndex == 0, onClick = { tabIndex = 0 }, text = { Text(texts.t("task.add-tab-links", "Links")) })
                    Tab(selected = tabIndex == 1, onClick = { tabIndex = 1 }, text = { Text(texts.t("app.mobile.tab-files", "Torrent / NZB")) })
                    Tab(selected = tabIndex == 2, onClick = { tabIndex = 2 }, text = { Text(texts.t("app.mobile.tab-curl", "cURL")) })
                }

                AnimatedContent(
                    targetState = tabIndex,
                    transitionSpec = { fadeIn() togetherWith fadeOut() },
                    label = "add-task-tab",
                ) { currentTab ->
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(Gap.Peer),
                    ) {
                        when (currentTab) {
                            0 -> {
                                OutlinedTextField(
                                    value = urlsText,
                                    onValueChange = { urlsText = it },
                                    label = { Text(texts.t("app.mobile.url-input-label", "HTTP(S), Magnet, eD2K, FTP, HLS URLs")) },
                                    minLines = 3,
                                    maxLines = 5,
                                    modifier = Modifier.fillMaxWidth(),
                                )
                                Row(
                                    modifier = Modifier.fillMaxWidth(),
                                    verticalAlignment = Alignment.CenterVertically,
                                    horizontalArrangement = Arrangement.SpaceBetween,
                                ) {
                                    Row(verticalAlignment = Alignment.CenterVertically) {
                                        Checkbox(checked = mirrorMode, onCheckedChange = { mirrorMode = it })
                                        Text(texts.t("app.mobile.mirrors-one-file", "Mirrors of one file"), style = MaterialTheme.typography.bodySmall)
                                    }
                                    TextButton(
                                        enabled = !magnetBusy,
                                        onClick = {
                                            val mag = urlsText.lines().map { it.trim() }.firstOrNull { it.lowercase().startsWith("magnet:") }
                                            if (mag == null) {
                                                statusMsg = texts.t("app.mobile.enter-magnet-first", "Enter a magnet: link first")
                                            } else {
                                                magnetBusy = true
                                                statusMsg = texts.t("task.loading-resolve-magnet", "Resolving magnet metadata...")
                                                scope.launch {
                                                    val result = viewModel.add.resolveMagnet(mag)
                                                    magnetBusy = false
                                                    magnetFiles = result.getOrNull()?.files.orEmpty().map {
                                                        "${texts.isolate(it.path)} (${texts.size(it.length)})"
                                                    }
                                                    statusMsg = result.fold(
                                                        onSuccess = {
                                                            texts.tArgs("task.bt-files-count", "{{count}} files", "count" to magnetFiles.size)
                                                        },
                                                        onFailure = { it.message },
                                                    )
                                                }
                                            }
                                        },
                                    ) {
                                        if (magnetBusy) {
                                            CircularProgressIndicator(modifier = Modifier.size(14.dp), strokeWidth = 2.dp)
                                            Spacer(Modifier.width(Gap.Peer))
                                        }
                                        Text(texts.t("app.mobile.preview-magnet", "Preview magnet"))
                                    }
                                }
                                if (magnetFiles.isNotEmpty()) {
                                    Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                                        magnetFiles.take(10).forEach { Text(it, style = MaterialTheme.typography.labelSmall) }
                                    }
                                }
                            }
                            1 -> {
                                OutlinedButton(
                                    onClick = { onPickMetadataFiles { picked -> selectedFiles = picked } },
                                    modifier = Modifier.fillMaxWidth(),
                                ) {
                                    Text(texts.t("app.mobile.choose-metadata-files", "Choose .torrent / .nzb / .meta4 files"))
                                }
                                Text(
                                    if (selectedFiles.isEmpty()) texts.t("app.mobile.no-files-selected", "No files selected") else selectedFiles.joinToString("\n") { texts.isolate(it) },
                                    style = MaterialTheme.typography.bodySmall,
                                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                                )
                            }
                            2 -> {
                                OutlinedTextField(
                                    value = curlText,
                                    onValueChange = { curlText = it },
                                    label = { Text(texts.t("app.mobile.paste-curl", "Paste cURL command")) },
                                    minLines = 3,
                                    maxLines = 5,
                                    modifier = Modifier.fillMaxWidth(),
                                )
                                Button(
                                    enabled = curlText.isNotBlank() && !curlBusy,
                                    onClick = {
                                        curlBusy = true
                                        scope.launch {
                                            val command = viewModel.add.parseCurlCommand(curlText).getOrNull()
                                            curlBusy = false
                                            if (command == null) {
                                                statusMsg = texts.t("app.mobile.parse-curl-failed", "Could not parse cURL command")
                                            } else {
                                                urlsText = command.uri
                                                outName = command.out
                                                userAgent = command.userAgent
                                                referer = command.referer
                                                cookie = command.cookie
                                                showAdvanced = true
                                                tabIndex = 0
                                                statusMsg = texts.t("app.mobile.parse-curl-ok", "Parsed cURL command")
                                            }
                                        }
                                    },
                                ) {
                                    if (curlBusy) {
                                        CircularProgressIndicator(
                                            modifier = Modifier.size(16.dp),
                                            strokeWidth = 2.dp,
                                            color = MaterialTheme.colorScheme.onPrimary,
                                        )
                                        Spacer(Modifier.width(Gap.Peer))
                                    }
                                    Text(texts.t("app.mobile.parse-curl", "Parse cURL"))
                                }
                            }
                        }
                    }
                }

                OutlinedTextField(
                    value = dir,
                    onValueChange = { dir = it },
                    label = { Text(texts.t("task.task-dir", "Save to")) },
                    singleLine = true,
                    trailingIcon = {
                        IconButton(onClick = { onPickDirectory { picked -> if (!picked.isNullOrBlank()) dir = picked } }) {
                            Icon(
                                RisukoIcons.FolderOpen,
                                contentDescription = texts.t("app.browse", "Browse"),
                            )
                        }
                    },
                    modifier = Modifier.fillMaxWidth(),
                )

                Surface(
                    color = MaterialTheme.colorScheme.surfaceContainerLow,
                    shape = RoundedCornerShape(12.dp),
                    modifier = Modifier
                        .fillMaxWidth()
                        .clip(RoundedCornerShape(12.dp))
                        .clickable { showAdvanced = !showAdvanced },
                ) {
                    Row(
                        modifier = Modifier
                            .fillMaxWidth()
                            .padding(horizontal = Inset.Card, vertical = Inset.Well),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.SpaceBetween,
                    ) {
                        Column(modifier = Modifier.weight(1f)) {
                            Text(
                                text = if (showAdvanced) {
                                    texts.t("app.mobile.hide-advanced", "Hide advanced options")
                                } else {
                                    texts.t("task.show-advanced-options", "Advanced Options")
                                },
                                style = MaterialTheme.typography.titleSmall,
                                fontWeight = FontWeight.Medium,
                            )
                            Text(
                                text = texts.t("app.mobile.advanced-hint", "File name, splits, headers & batch rename"),
                                style = MaterialTheme.typography.bodySmall,
                                color = MaterialTheme.colorScheme.onSurfaceVariant,
                            )
                        }
                        Icon(
                            imageVector = RisukoIcons.KeyboardArrowDown,
                            contentDescription = null,
                            modifier = Modifier.rotate(chevronRotation),
                            tint = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                }

                AnimatedVisibility(
                    visible = showAdvanced,
                    enter = expandVertically() + fadeIn(),
                    exit = shrinkVertically() + fadeOut(),
                ) {
                    Column(
                        modifier = Modifier.fillMaxWidth(),
                        verticalArrangement = Arrangement.spacedBy(Gap.Group),
                    ) {
                        OutlinedTextField(value = outName, onValueChange = { outName = it }, label = { Text(texts.t("task.task-out", "File name")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
                        OutlinedTextField(value = renamePattern, onValueChange = { renamePattern = it }, label = { Text(texts.t("app.mobile.rename-pattern", "Batch rename pattern (e.g. ep_(01+1).mp4)")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
                        OutlinedTextField(value = split, onValueChange = { split = it }, label = { Text(texts.t("task.task-split", "Splits")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
                        OutlinedTextField(value = userAgent, onValueChange = { userAgent = it }, label = { Text(texts.t("task.task-user-agent", "User-Agent")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
                        OutlinedTextField(value = referer, onValueChange = { referer = it }, label = { Text(texts.t("task.task-referer", "Referer")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
                        OutlinedTextField(value = cookie, onValueChange = { cookie = it }, label = { Text(texts.t("task.task-cookie", "Cookie")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
                    }
                }

                statusMsg?.let {
                    Text(texts.isolate(it), color = MaterialTheme.colorScheme.primary, style = MaterialTheme.typography.bodySmall)
                }
            }

            HorizontalDivider(
                modifier = Modifier.padding(top = Gap.Peer),
                color = MaterialTheme.colorScheme.outlineVariant.copy(alpha = 0.5f),
            )
            Row(
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = Inset.Dialog, vertical = Gap.Group),
                horizontalArrangement = Arrangement.spacedBy(Gap.Peer, Alignment.End),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                TextButton(onClick = onDismiss, enabled = !submitBusy) {
                    Text(texts.t("app.cancel", "Cancel"))
                }
                Button(
                    enabled = !submitBusy,
                    onClick = {
                        val options = AddOptions(dir, outName, split, userAgent, referer, cookie)
                        if (tabIndex == 1 && selectedFiles.isEmpty()) {
                            statusMsg = texts.t("task.new-task-file-required", "Please select a torrent or metalink file")
                        } else {
                            submitBusy = true
                            scope.launch {
                                val result = if (tabIndex == 1) {
                                    viewModel.add.addFiles(selectedFiles, options)
                                } else {
                                    viewModel.add.addLinks(urlsText, mirrorMode, renamePattern, options)
                                }
                                submitBusy = false
                                result.onSuccess { onDismiss() }.onFailure { statusMsg = it.message }
                            }
                        }
                    },
                ) {
                    if (submitBusy) {
                        CircularProgressIndicator(
                            modifier = Modifier.size(16.dp),
                            strokeWidth = 2.dp,
                            color = MaterialTheme.colorScheme.onPrimary,
                        )
                        Spacer(Modifier.width(Gap.Peer))
                    }
                    Text(texts.t("task.clipboard-download-accept", "Download"))
                }
            }
        }
    }
}
