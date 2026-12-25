package app.risuko.mobile.ui.screens

import androidx.compose.foundation.Canvas
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Scaffold
import androidx.compose.material3.ScrollableTabRow
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Tab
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
import androidx.compose.runtime.collectAsState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.DetailState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskState
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.TaskFlightEnd
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.taskSurface
import app.risuko.mobile.ui.taskTitle
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TaskDetailScreen(
    gid: String,
    item: TaskView?,
    texts: Texts,
    viewModel: RisukoViewModel,
    flight: TaskFlight,
    snackbarHostState: SnackbarHostState,
    onBack: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    // Read anew on every visit, so that Save never writes back what was changed elsewhere
    val state = remember(gid) { DetailState(gid) }
    val latest by state.detail.collectAsState()
    val detail = latest
    val loadError by state.error.collectAsState()
    var tabIndex by remember { mutableIntStateOf(0) }
    var selectedFiles by remember { mutableStateOf<Set<Int>>(emptySet()) }
    var menuOpen by remember { mutableStateOf(false) }
    var trackerInput by remember { mutableStateOf("") }
    var dlLimit by remember { mutableStateOf("") }
    var ulLimit by remember { mutableStateOf("") }
    var split by remember { mutableStateOf("") }
    var notice by remember { mutableStateOf<String?>(null) }
    var noticeIsError by remember { mutableStateOf(false) }

    WhileVisible(gid) { state.watch() }
    // A magnet lists one placeholder until its files are known
    LaunchedEffect(detail?.files?.size) {
        selectedFiles = detail?.files.orEmpty().filter { it.isSelected }.map { it.index }.toSet()
    }
    LaunchedEffect(detail != null) {
        val options = detail?.options ?: return@LaunchedEffect
        dlLimit = options["max-download-limit"].orEmpty()
        ulLimit = options["max-upload-limit"].orEmpty()
        split = options["split"].orEmpty()
    }

    fun report(result: Result<*>) {
        noticeIsError = result.isFailure
        notice = result.fold(
            onSuccess = { texts.t("task.edit-success", "Task updated") },
            onFailure = { it.message.orEmpty() },
        )
    }

    val task = detail?.task ?: item
    val name = task?.name.orEmpty()

    val tabs = listOf(
        texts.t("task.detail-tab-general", "General"),
        texts.t("task.detail-tab-files", "Files"),
        texts.t("task.detail-tab-peers", "Peers"),
        texts.t("task.detail-tab-trackers", "Trackers"),
        texts.t("task.show-advanced-options", "Options"),
    )

    Scaffold(
        modifier = Modifier
            .taskSurface(gid, flight, TaskFlightEnd.Page)
            .fillMaxSize(),
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        texts.isolate(name),
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.fillMaxWidth().taskTitle(gid, flight),
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            RisukoIcons.ArrowBack,
                            contentDescription = texts.t("sync.login-back", "Back"),
                        )
                    }
                },
                actions = {
                    if (detail?.task?.canCheckFiles == true) {
                        Box {
                            IconButton(onClick = { menuOpen = true }) {
                                Icon(
                                    RisukoIcons.MoreVert,
                                    contentDescription = texts.t("task.more-actions", "More actions"),
                                )
                            }
                            DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                                DropdownMenuItem(
                                    text = { Text(texts.t("task.check-files", "Check files again")) },
                                    enabled = detail.task.state != TaskState.Checking,
                                    onClick = {
                                        menuOpen = false
                                        viewModel.tasks.checkFiles(gid, name)
                                    },
                                )
                            }
                        }
                    }
                },
            )
        },
        snackbarHost = { SnackbarHost(snackbarHostState) },
    ) { padding ->
        Column(
            modifier = Modifier
                .fillMaxSize()
                .padding(padding)
                .consumeWindowInsets(padding)
                .imePadding(),
        ) {
            ScrollableTabRow(selectedTabIndex = tabIndex, edgePadding = Inset.Page) {
                tabs.forEachIndexed { index, title ->
                    Tab(
                        selected = tabIndex == index,
                        onClick = { tabIndex = index },
                        text = { Text(title) },
                    )
                }
            }

            val noticeText: @Composable () -> Unit = {
                notice?.let {
                    Text(
                        texts.isolate(it),
                        color = if (noticeIsError) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary,
                        style = MaterialTheme.typography.labelMedium,
                    )
                }
            }

            if (task == null || (detail == null && tabIndex != 0)) {
                loadError?.let {
                    Text(texts.isolate(it), color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(Inset.Page))
                } ?: Text(texts.t("stats.loading", "Loading..."), modifier = Modifier.padding(Inset.Page))
            } else if (tabIndex == 1) {
                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(Inset.Page),
                    verticalArrangement = Arrangement.spacedBy(Gap.Group),
                ) {
                    items(detail?.files.orEmpty()) { file ->
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Checkbox(
                                checked = file.index in selectedFiles,
                                onCheckedChange = { checked ->
                                    selectedFiles =
                                        if (checked) selectedFiles + file.index else selectedFiles - file.index
                                },
                            )
                            Column(modifier = Modifier.weight(1f)) {
                                Text(texts.isolate(file.name), style = MaterialTheme.typography.bodySmall)
                                Text(texts.size(file.length), style = MaterialTheme.typography.labelSmall)
                            }
                        }
                    }
                    item {
                        Button(onClick = {
                            if (selectedFiles.isNotEmpty()) {
                                scope.launch { report(state.selectFiles(selectedFiles)) }
                            }
                        }) { Text(texts.t("app.save", "Save")) }
                    }
                    if (notice != null) {
                        item { noticeText() }
                    }
                }
            } else {
                Column(
                    modifier = Modifier
                        .fillMaxSize()
                        .verticalScroll(rememberScrollState())
                        .padding(Inset.Page),
                    verticalArrangement = Arrangement.spacedBy(Gap.Group),
                ) {
                    when (tabIndex) {
                        0 -> {
                            val activity = if (task.state == TaskState.Checking) {
                                texts.t("task.checking-files", "Checking files")
                            } else {
                                "↓ ${texts.speed(task.downloadSpeed)} ↑ ${texts.speed(task.uploadSpeed)}"
                            }
                            Text("${texts.t("task.task-gid", "GID")}: $gid", style = MaterialTheme.typography.bodySmall)
                            Text("${texts.t("task.task-dir", "Save to")}: ${texts.isolate(task.dir)}", style = MaterialTheme.typography.bodySmall)
                            Text(
                                "${texts.sizeOf(task.completed, task.total)} • $activity",
                                style = MaterialTheme.typography.bodySmall,
                            )

                            val samples = detail?.downloadHistory.orEmpty()
                            if (samples.isNotEmpty()) {
                                val primary = MaterialTheme.colorScheme.primary
                                val track = MaterialTheme.colorScheme.surfaceContainerHighest
                                Text(texts.t("app.mobile.speed-history-60s", "60s speed history"), style = MaterialTheme.typography.labelMedium)
                                Canvas(modifier = Modifier.fillMaxWidth().height(84.dp)) {
                                    drawRoundRect(track, cornerRadius = CornerRadius(12f, 12f))
                                    val maxVal = samples.maxOrNull()?.coerceAtLeast(1L) ?: 1L
                                    val bw = size.width / samples.size.coerceAtLeast(1)
                                    samples.forEachIndexed { idx, v ->
                                        val h = (v.toFloat() / maxVal.toFloat()).coerceIn(0.05f, 1f) * size.height
                                        drawRect(
                                            color = primary,
                                            topLeft = Offset(idx * bw + 1f, size.height - h),
                                            size = Size((bw - 2f).coerceAtLeast(1f), h),
                                        )
                                    }
                                }
                            }

                            val grid = detail?.pieces.orEmpty()
                            if (grid.isNotEmpty()) {
                                val heatColors = listOf(
                                    Color(0xFF2B292F),
                                    Color(0xFF3E3B8A),
                                    Color(0xFF5B5BD6),
                                    Color(0xFF8C89F5),
                                    Color(0xFFC3C0FF),
                                )
                                Text(texts.t("app.mobile.piece-grid", "Pieces"), style = MaterialTheme.typography.labelMedium)
                                Canvas(modifier = Modifier.fillMaxWidth().height(64.dp)) {
                                    val cols = 32
                                    val rows = ((grid.size + cols - 1) / cols).coerceAtLeast(1)
                                    val cw = size.width / cols
                                    val ch = size.height / rows
                                    for ((i, percent) in grid.withIndex()) {
                                        val lvl = if (percent >= 100) 4 else (percent * 3 + 99) / 100
                                        val r = i / cols
                                        val c = i % cols
                                        drawRoundRect(
                                            color = heatColors[lvl],
                                            topLeft = Offset(c * cw + 1f, r * ch + 1f),
                                            size = Size((cw - 2f).coerceAtLeast(1f), (ch - 2f).coerceAtLeast(1f)),
                                            cornerRadius = CornerRadius(3f, 3f),
                                        )
                                    }
                                }
                            }
                        }
                        2 -> {
                            val peers = detail?.peers.orEmpty()
                            if (peers.isEmpty()) {
                                Text(texts.t("task.no-peers", "No peers connected"), style = MaterialTheme.typography.bodySmall)
                            } else {
                                for (peer in peers) {
                                    Text(
                                        "${texts.isolate("${peer.ip}:${peer.port}")}  ↓ ${texts.speed(peer.downloadSpeed)}  ↑ ${texts.speed(peer.uploadSpeed)}",
                                        style = MaterialTheme.typography.bodySmall,
                                    )
                                }
                            }
                        }
                        3 -> {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                OutlinedTextField(
                                    value = trackerInput,
                                    onValueChange = { trackerInput = it },
                                    placeholder = { Text(texts.t("app.mobile.add-tracker-placeholder", "Add tracker URL")) },
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                )
                                Button(onClick = {
                                    val url = trackerInput.trim()
                                    if (url.isNotEmpty()) {
                                        scope.launch {
                                            val result = state.addTracker(url)
                                            if (result.isSuccess) trackerInput = ""
                                            report(result)
                                        }
                                    }
                                }) { Text(texts.t("task.edit-mirror-add", "Add")) }
                            }
                            for (tracker in detail?.torrent?.trackers.orEmpty()) {
                                Text(texts.isolate(tracker), style = MaterialTheme.typography.bodySmall)
                            }
                        }
                        4 -> {
                            OutlinedTextField(
                                value = dlLimit,
                                onValueChange = { dlLimit = it },
                                label = { Text(texts.t("preferences.transfer-speed-download", "Download limit")) },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            OutlinedTextField(
                                value = ulLimit,
                                onValueChange = { ulLimit = it },
                                label = { Text(texts.t("preferences.transfer-speed-upload", "Upload limit")) },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            OutlinedTextField(
                                value = split,
                                onValueChange = { split = it },
                                label = { Text(texts.t("task.task-split", "Splits")) },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            Button(onClick = {
                                val options = mapOf(
                                    "max-download-limit" to dlLimit,
                                    "max-upload-limit" to ulLimit,
                                    "split" to split,
                                )
                                scope.launch { report(state.changeOptions(options)) }
                            }) { Text(texts.t("app.save", "Save")) }
                        }
                    }
                    noticeText()
                }
            }
        }
    }
}
