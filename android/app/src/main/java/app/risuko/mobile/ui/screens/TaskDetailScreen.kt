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
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.runtime.snapshotFlow
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.geometry.CornerRadius
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskItemModel
import app.risuko.mobile.bridge.hasFilesToCheck
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.bridge.verifiedLength
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.TaskFlightEnd
import app.risuko.mobile.ui.taskSurface
import app.risuko.mobile.ui.taskTitle
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TaskDetailScreen(
    gid: String,
    item: TaskItemModel?,
    state: RisukoUiState,
    flight: TaskFlight,
    snackbarHostState: SnackbarHostState,
    onBack: () -> Unit,
    onChanged: () -> Unit,
    onCheckFiles: (String) -> Unit,
) {
    val scope = rememberCoroutineScope()
    var detail by remember { mutableStateOf<JSONObject?>(null) }
    var tabIndex by remember { mutableIntStateOf(0) }
    var selectedFiles by remember { mutableStateOf<Set<Int>>(emptySet()) }
    var filesRead by remember { mutableIntStateOf(0) }
    var optionsRead by remember { mutableStateOf(false) }
    var menuOpen by remember { mutableStateOf(false) }
    var trackerInput by remember { mutableStateOf("") }
    var dlLimit by remember { mutableStateOf("") }
    var ulLimit by remember { mutableStateOf("") }
    var split by remember { mutableStateOf("") }
    var notice by remember { mutableStateOf<String?>(null) }
    var noticeIsError by remember { mutableStateOf(false) }

    suspend fun load() {
        val callRes = RisukoBridge.call("task_detail", JSONObject().put("gid", gid))
        if (callRes.isFailure) {
            if (detail == null) {
                notice = callRes.exceptionOrNull()?.message ?: "Failed to load task details"
                noticeIsError = true
            }
            return
        }
        val res = callRes.getOrNull() as? JSONObject ?: return
        if (detail == null) notice = null
        detail = res
        val files = res.optJSONObject("task")?.optJSONArray("files")
        // A magnet lists one placeholder until its files are known
        if (files != null && files.length() != filesRead) {
            filesRead = files.length()
            selectedFiles = buildSet {
                for (i in 0 until files.length()) {
                    val f = files.optJSONObject(i) ?: continue
                    if (f.optCleanString("selected", "true") == "true") add(i + 1)
                }
            }
        }
        val opts = res.optJSONObject("options")
        if (opts != null && !optionsRead) {
            optionsRead = true
            dlLimit = opts.optCleanString("max-download-limit")
            ulLimit = opts.optCleanString("max-upload-limit")
            split = opts.optCleanString("split")
        }
    }

    val listReads by rememberUpdatedState(state.listReads)
    LaunchedEffect(gid) {
        snapshotFlow { listReads }.conflate().collect { load() }
    }

    var name by remember { mutableStateOf(item?.name.orEmpty()) }
    if (item != null && item.name != name) name = item.name

    val tabs = listOf(
        state.t("task.detail-tab-general", "General"),
        state.t("task.detail-tab-files", "Files"),
        state.t("task.detail-tab-peers", "Peers"),
        state.t("task.detail-tab-trackers", "Trackers"),
        state.t("task.show-advanced-options", "Options"),
    )

    Scaffold(
        modifier = Modifier
            .taskSurface(gid, flight, TaskFlightEnd.Page)
            .fillMaxSize(),
        topBar = {
            TopAppBar(
                title = {
                    Text(
                        name,
                        maxLines = 1,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.fillMaxWidth().taskTitle(gid, flight),
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(
                            RisukoIcons.ArrowBack,
                            contentDescription = state.t("sync.login-back", "Back"),
                        )
                    }
                },
                actions = {
                    val live = detail?.optJSONObject("task")
                    if (live != null && live.hasFilesToCheck()) {
                        Box {
                            IconButton(onClick = { menuOpen = true }) {
                                Icon(
                                    RisukoIcons.MoreVert,
                                    contentDescription = state.t("task.more-actions", "More actions"),
                                )
                            }
                            DropdownMenu(expanded = menuOpen, onDismissRequest = { menuOpen = false }) {
                                DropdownMenuItem(
                                    text = { Text(state.t("task.check-files", "Check files again")) },
                                    enabled = live.verifiedLength == null,
                                    onClick = {
                                        menuOpen = false
                                        onCheckFiles(name)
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
                        it,
                        color = if (noticeIsError) MaterialTheme.colorScheme.error else MaterialTheme.colorScheme.primary,
                        style = MaterialTheme.typography.labelMedium,
                    )
                }
            }

            val snap = detail
            val task = snap?.optJSONObject("task") ?: item?.raw
            if (task == null || (snap == null && tabIndex != 0)) {
                if (notice != null && noticeIsError) {
                    Text(notice!!, color = MaterialTheme.colorScheme.error, modifier = Modifier.padding(Inset.Page))
                } else {
                    Text(state.t("stats.loading", "Loading..."), modifier = Modifier.padding(Inset.Page))
                }
            } else if (tabIndex == 1) {
                val files = snap?.optJSONObject("task")?.optJSONArray("files")
                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(Inset.Page),
                    verticalArrangement = Arrangement.spacedBy(Gap.Group),
                ) {
                    items(files?.length() ?: 0) { i ->
                        val f = files?.optJSONObject(i) ?: return@items
                        val idx = i + 1
                        val path = f.optString("path")
                        val len = f.optString("length", "0").toLongOrNull() ?: 0L
                        Row(
                            modifier = Modifier.fillMaxWidth(),
                            verticalAlignment = Alignment.CenterVertically,
                        ) {
                            Checkbox(
                                checked = selectedFiles.contains(idx),
                                onCheckedChange = { checked ->
                                    selectedFiles = if (checked) selectedFiles + idx else selectedFiles - idx
                                },
                            )
                            Column(modifier = Modifier.weight(1f)) {
                                Text(File(path).name.ifBlank { path }, style = MaterialTheme.typography.bodySmall)
                                Text(RisukoViewModel.formatBytes(len), style = MaterialTheme.typography.labelSmall)
                            }
                        }
                    }
                    item {
                        Button(onClick = {
                            if (selectedFiles.isNotEmpty()) {
                                scope.launch {
                                    val spec = selectedFiles.sorted().joinToString(",")
                                    val res = RisukoBridge.call(
                                        "change_task_option",
                                        JSONObject().put("gid", gid).put("options", JSONObject().put("select-file", spec)),
                                    )
                                    if (res.isFailure) {
                                        notice = res.exceptionOrNull()?.message ?: "Failed to update selection"
                                        noticeIsError = true
                                    } else {
                                        notice = state.t("task.edit-success", "Task updated")
                                        noticeIsError = false
                                        onChanged()
                                    }
                                }
                            }
                        }) { Text(state.t("app.save", "Save")) }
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
                            val total = task.optString("totalLength", "0").toLongOrNull() ?: 0L
                            val done = task.optString("completedLength", "0").toLongOrNull() ?: 0L
                            val dl = task.optString("downloadSpeed", "0").toLongOrNull() ?: 0L
                            val ul = task.optString("uploadSpeed", "0").toLongOrNull() ?: 0L
                            val checked = task.verifiedLength
                            val activity = if (checked == null) {
                                "↓ ${RisukoViewModel.formatBytes(dl)}/s ↑ ${RisukoViewModel.formatBytes(ul)}/s"
                            } else {
                                state.t("task.checking-files", "Checking files")
                            }
                            Text("${state.t("task.task-gid", "GID")}: $gid", style = MaterialTheme.typography.bodySmall)
                            Text("${state.t("task.task-dir", "Save to")}: ${task.optString("dir")}", style = MaterialTheme.typography.bodySmall)
                            Text(
                                "${RisukoViewModel.formatBytes(checked ?: done)} / ${RisukoViewModel.formatBytes(total)} • $activity",
                                style = MaterialTheme.typography.bodySmall,
                            )

                            val hist = snap?.optJSONArray("downloadHistory")
                            val samples = buildList {
                                if (hist != null) {
                                    for (i in 0 until hist.length()) add(hist.optLong(i, 0L))
                                }
                            }
                            if (samples.isNotEmpty()) {
                                val primary = MaterialTheme.colorScheme.primary
                                val track = MaterialTheme.colorScheme.surfaceContainerHighest
                                Text(state.t("app.mobile.speed-history-60s", "60s speed history"), style = MaterialTheme.typography.labelMedium)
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

                            val numPieces = task.optCleanString("numPieces", "0").toIntOrNull()
                                ?: task.optInt("numPieces", 0)
                            val grid = snap?.optJSONArray("pieceGrid")
                            if (numPieces > 0 && grid != null && grid.length() > 0) {
                                val heatColors = listOf(
                                    Color(0xFF2B292F),
                                    Color(0xFF3E3B8A),
                                    Color(0xFF5B5BD6),
                                    Color(0xFF8C89F5),
                                    Color(0xFFC3C0FF),
                                )
                                Text(state.t("app.mobile.piece-grid", "Pieces"), style = MaterialTheme.typography.labelMedium)
                                Canvas(modifier = Modifier.fillMaxWidth().height(64.dp)) {
                                    val cols = 32
                                    val rows = ((grid.length() + cols - 1) / cols).coerceAtLeast(1)
                                    val cw = size.width / cols
                                    val ch = size.height / rows
                                    for (i in 0 until grid.length()) {
                                        val lvl = grid.optInt(i, 0).coerceIn(0, 4)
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
                            val peers = snap?.optJSONArray("peers")
                            if (peers == null || peers.length() == 0) {
                                Text(state.t("task.no-peers", "No peers connected"), style = MaterialTheme.typography.bodySmall)
                            } else {
                                for (i in 0 until peers.length()) {
                                    val p = peers.optJSONObject(i) ?: continue
                                    val dl = p.optString("downloadSpeed", "0").toLongOrNull() ?: 0L
                                    val ul = p.optString("uploadSpeed", "0").toLongOrNull() ?: 0L
                                    Text(
                                        "${p.optString("ip")}:${p.optString("port")}  ↓ ${RisukoViewModel.formatBytes(dl)}/s  ↑ ${RisukoViewModel.formatBytes(ul)}/s",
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
                                    placeholder = { Text(state.t("app.mobile.add-tracker-placeholder", "Add tracker URL")) },
                                    singleLine = true,
                                    modifier = Modifier.weight(1f),
                                )
                                Button(onClick = {
                                    val u = trackerInput.trim()
                                    if (u.isNotEmpty()) {
                                        scope.launch {
                                            val res = RisukoBridge.call(
                                                "update_task",
                                                JSONObject()
                                                    .put("gid", gid)
                                                    .put("patch", JSONObject().put("trackers", JSONArray(listOf(u)))),
                                            )
                                            if (res.isFailure) {
                                                notice = res.exceptionOrNull()?.message ?: "Failed to add tracker"
                                                noticeIsError = true
                                            } else {
                                                trackerInput = ""
                                                notice = state.t("task.edit-success", "Task updated")
                                                noticeIsError = false
                                                load()
                                                onChanged()
                                            }
                                        }
                                    }
                                }) { Text(state.t("task.edit-mirror-add", "Add")) }
                            }
                            val tiers = task.optJSONObject("bittorrent")?.optJSONArray("announceList")
                            if (tiers != null) {
                                for (i in 0 until tiers.length()) {
                                    val tier = tiers.optJSONArray(i) ?: continue
                                    for (j in 0 until tier.length()) {
                                        Text(tier.optString(j), style = MaterialTheme.typography.bodySmall)
                                    }
                                }
                            }
                        }
                        4 -> {
                            OutlinedTextField(
                                value = dlLimit,
                                onValueChange = { dlLimit = it },
                                label = { Text(state.t("preferences.transfer-speed-download", "Download limit")) },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            OutlinedTextField(
                                value = ulLimit,
                                onValueChange = { ulLimit = it },
                                label = { Text(state.t("preferences.transfer-speed-upload", "Upload limit")) },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            OutlinedTextField(
                                value = split,
                                onValueChange = { split = it },
                                label = { Text(state.t("task.task-split", "Splits")) },
                                singleLine = true,
                                modifier = Modifier.fillMaxWidth(),
                            )
                            Button(onClick = {
                                scope.launch {
                                    val opts = JSONObject()
                                    if (dlLimit.isNotBlank()) opts.put("max-download-limit", dlLimit.trim())
                                    if (ulLimit.isNotBlank()) opts.put("max-upload-limit", ulLimit.trim())
                                    if (split.isNotBlank()) opts.put("split", split.trim())
                                    val res = RisukoBridge.call(
                                        "change_task_option",
                                        JSONObject().put("gid", gid).put("options", opts),
                                    )
                                    if (res.isFailure) {
                                        notice = res.exceptionOrNull()?.message ?: "Failed to update options"
                                        noticeIsError = true
                                    } else {
                                        notice = state.t("task.edit-success", "Task updated")
                                        noticeIsError = false
                                        onChanged()
                                    }
                                }
                            }) { Text(state.t("app.save", "Save")) }
                        }
                    }
                    noticeText()
                }
            }
        }
    }
}
