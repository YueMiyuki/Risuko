package app.risuko.mobile.ui.screens

import android.content.Context
import android.text.format.DateFormat
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.expandVertically
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.shrinkVertically
import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.combinedClickable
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
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.rememberScrollState
import app.risuko.mobile.ui.RisukoIcons
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.AssistChip
import androidx.compose.material3.CardDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ElevatedCard
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.MainActivity
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskItemModel
import app.risuko.mobile.ui.ProgressBar
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.TaskFlightEnd
import app.risuko.mobile.ui.taskSurface
import app.risuko.mobile.ui.taskTitle
import app.risuko.mobile.ui.theme.FabClearance
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Locale

@OptIn(ExperimentalMaterial3Api::class, ExperimentalFoundationApi::class)
@Composable
fun TasksScreen(
    state: RisukoUiState,
    viewModel: RisukoViewModel,
    flight: TaskFlight,
    onOpenDetail: (String) -> Unit,
    onEditTask: (TaskItemModel) -> Unit,
) {
    var showSearch by rememberSaveable { mutableStateOf(false) }
    var confirmDeleteGids by remember { mutableStateOf<List<String>?>(null) }
    var deleteFilesChecked by remember { mutableStateOf(false) }

    Column(modifier = Modifier.fillMaxSize()) {
        if (state.selectedGids.isNotEmpty()) {
            TopAppBar(
                title = {
                    Text(
                        state.tArgs(
                            "share.selected-count",
                            "{{count}} selected",
                            "count" to state.selectedGids.size,
                        ),
                    )
                },
                navigationIcon = {
                    IconButton(onClick = { viewModel.clearSelection() }) {
                        Icon(
                            RisukoIcons.Close,
                            contentDescription = state.t("app.cancel", "Clear selection"),
                        )
                    }
                },
                actions = {
                    IconButton(onClick = { viewModel.selectAllVisible() }) {
                        Icon(
                            RisukoIcons.SelectAll,
                            contentDescription = state.t("task.select-all", "Select all"),
                        )
                    }
                    IconButton(onClick = { viewModel.batchResumeSelected() }) {
                        Icon(
                            RisukoIcons.PlayArrow,
                            contentDescription = state.t("task.resume-selected", "Resume selected"),
                        )
                    }
                    IconButton(onClick = { viewModel.batchPauseSelected() }) {
                        Icon(
                            RisukoIcons.Pause,
                            contentDescription = state.t("task.pause-selected", "Pause selected"),
                        )
                    }
                    IconButton(onClick = {
                        confirmDeleteGids = state.selectedGids.toList()
                        deleteFilesChecked = false
                    }) {
                        Icon(
                            RisukoIcons.Delete,
                            contentDescription = state.t("task.delete-selected-tasks", "Delete selected tasks"),
                        )
                    }
                },
            )
        } else {
            TopAppBar(
                title = {
                    Column {
                        Text("Risuko", style = MaterialTheme.typography.titleLarge)
                        Text(
                            "↓ ${state.speed(state.downloadSpeed)}  ↑ ${state.speed(state.uploadSpeed)}",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                actions = {
                    AssistChip(
                        onClick = { viewModel.toggleEngineMode() },
                        label = { Text(state.engineMode) },
                        leadingIcon = { Icon(RisukoIcons.Speed, contentDescription = null) },
                    )
                    IconButton(onClick = { showSearch = !showSearch }) {
                        Icon(
                            RisukoIcons.Search,
                            contentDescription = state.t("task.filter-placeholder", "Filter tasks"),
                        )
                    }
                    IconButton(onClick = { viewModel.resumeAll() }) {
                        Icon(
                            RisukoIcons.PlayArrow,
                            contentDescription = state.t("task.resume-all-task", "Resume all"),
                        )
                    }
                    IconButton(onClick = { viewModel.pauseAll() }) {
                        Icon(
                            RisukoIcons.Pause,
                            contentDescription = state.t("task.pause-all-task", "Pause all"),
                        )
                    }
                },
            )
        }

        AnimatedVisibility(
            visible = showSearch,
            enter = expandVertically() + fadeIn(),
            exit = shrinkVertically() + fadeOut(),
        ) {
            OutlinedTextField(
                value = state.searchQuery,
                onValueChange = { viewModel.setSearchQuery(it) },
                placeholder = { Text(state.t("task.filter-placeholder", "Filter by name...")) },
                singleLine = true,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = Inset.Page, vertical = Gap.Bound),
            )
        }

        val filters = listOf(
            Triple("all", state.t("task.all", "All"), state.counts.all),
            Triple("active", state.t("task.active", "Downloading"), state.counts.active),
            Triple("waiting", state.t("task.waiting", "Waiting"), state.counts.waiting),
            Triple("scheduled", state.t("task.scheduled", "Scheduled"), state.counts.scheduled),
            Triple("completed", state.t("task.completed", "Completed"), state.counts.completed),
            Triple("stopped", state.t("task.stopped", "Stopped"), state.counts.stopped),
        )
        Row(
            modifier = Modifier
                .fillMaxWidth()
                .horizontalScroll(rememberScrollState())
                .padding(horizontal = Inset.Page, vertical = Gap.Peer),
            horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
        ) {
            for ((key, label, count) in filters) {
                FilterChip(
                    selected = state.filter == key,
                    onClick = { viewModel.setFilter(key) },
                    label = { Text(if (count > 0) "$label ($count)" else label) },
                )
            }
        }

        if (state.tasks.isEmpty()) {
            Column(
                modifier = Modifier.fillMaxSize().padding(Inset.Empty),
                verticalArrangement = Arrangement.Center,
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    state.t("task.no-task", "No downloads yet"),
                    style = MaterialTheme.typography.titleMedium,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        } else {
            LazyColumn(
                modifier = Modifier.fillMaxSize(),
                contentPadding = PaddingValues(start = Inset.Page, end = Inset.Page, top = Gap.Peer, bottom = FabClearance),
                verticalArrangement = Arrangement.spacedBy(Gap.Group),
            ) {
                items(state.tasks, key = { it.gid }) { task ->
                    val selected = state.selectedGids.contains(task.gid)
                    ElevatedCard(
                        colors = CardDefaults.elevatedCardColors(
                            containerColor = if (selected) {
                                MaterialTheme.colorScheme.primaryContainer
                            } else {
                                MaterialTheme.colorScheme.surfaceContainerLow
                            },
                        ),
                        shape = MaterialTheme.shapes.large,
                        modifier = Modifier
                            .taskSurface(task.gid, flight, TaskFlightEnd.Card)
                            .fillMaxWidth()
                            .combinedClickable(
                                onClick = {
                                    if (state.selectedGids.isNotEmpty()) {
                                        viewModel.toggleSelectGid(task.gid)
                                    } else {
                                        onOpenDetail(task.gid)
                                    }
                                },
                                onLongClick = { viewModel.toggleSelectGid(task.gid) },
                            ),
                    ) {
                        Column(modifier = Modifier.padding(Inset.Card)) {
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Surface(
                                    shape = MaterialTheme.shapes.small,
                                    color = MaterialTheme.colorScheme.secondaryContainer,
                                ) {
                                    Text(
                                        task.protocol,
                                        style = MaterialTheme.typography.labelSmall,
                                        modifier = Modifier.padding(horizontal = Inset.Control, vertical = Inset.Chip),
                                    )
                                }
                                Spacer(Modifier.width(Gap.Peer))
                                Text(
                                    state.isolate(task.name),
                                    style = MaterialTheme.typography.titleSmall,
                                    maxLines = 1,
                                    overflow = TextOverflow.Ellipsis,
                                    modifier = Modifier.weight(1f).taskTitle(task.gid, flight),
                                )
                            }
                            Spacer(Modifier.height(Gap.Peer))
                            ProgressBar(
                                progress = { task.progress },
                                modifier = Modifier.fillMaxWidth().height(6.dp),
                            )
                            Spacer(Modifier.height(Gap.Peer))
                            val percent = "%.1f%%".format(Locale.US, task.progress * 100f)
                            val total = if (task.totalLength > 0) RisukoViewModel.formatBytes(task.totalLength) else "—"
                            val checking = task.verifiedLength != null
                            val special = when {
                                checking -> "${state.t("task.checking-files", "Checking files")}  •  $percent"
                                task.startAt != null -> {
                                    val time = startTime(LocalContext.current, state.locale, task.startAt)
                                    "${state.t("task.scheduled", "Scheduled")}  •  $time"
                                }
                                else -> null
                            }
                            if (special != null) {
                                Text(
                                    special,
                                    style = MaterialTheme.typography.labelSmall,
                                    color = MaterialTheme.colorScheme.primary,
                                    maxLines = 2,
                                    overflow = TextOverflow.Ellipsis,
                                )
                            }
                            Row(
                                modifier = Modifier.fillMaxWidth(),
                                horizontalArrangement = Arrangement.SpaceBetween,
                                verticalAlignment = Alignment.CenterVertically,
                            ) {
                                Column(modifier = Modifier.weight(1f)) {
                                    Text(
                                        if (checking) {
                                            state.isolate(total)
                                        } else {
                                            val sizes = "${RisukoViewModel.formatBytes(task.completedLength)} / $total"
                                            "${state.isolate(sizes)}  •  $percent"
                                        },
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    if (task.downloadSpeed > 0 || task.uploadSpeed > 0) {
                                        Text(
                                            "↓ ${state.speed(task.downloadSpeed)}  ↑ ${state.speed(task.uploadSpeed)}",
                                            style = MaterialTheme.typography.labelSmall,
                                            color = MaterialTheme.colorScheme.primary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                    if (!task.errorMessage.isNullOrBlank()) {
                                        Text(
                                            state.isolate(task.errorMessage),
                                            style = MaterialTheme.typography.labelSmall,
                                            color = MaterialTheme.colorScheme.error,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                                Row {
                                    when (task.status) {
                                        "error", "removed" -> {
                                            IconButton(onClick = { viewModel.restartTask(task.gid) }) {
                                                Icon(
                                                    RisukoIcons.Refresh,
                                                    contentDescription = state.t("task.restart-task", "Restart"),
                                                )
                                            }
                                        }
                                        "complete" -> {}
                                        else -> {
                                            val isRunning = task.status == "active" || task.status == "waiting"
                                            IconButton(onClick = { viewModel.pauseOrResumeTask(task) }) {
                                                Icon(
                                                    if (isRunning) RisukoIcons.Pause else RisukoIcons.PlayArrow,
                                                    contentDescription = when {
                                                        task.status == "active" && task.isSeeding ->
                                                            state.t("task.stop-seeding", "Stop seeding")
                                                        isRunning ->
                                                            state.t("task.pause-task", "Pause")
                                                        else ->
                                                            state.t("task.resume-task", "Resume")
                                                    },
                                                )
                                            }
                                        }
                                    }
                                    if (task.primaryPath != null) {
                                        IconButton(onClick = {
                                            val outcome = if (task.status == "complete") {
                                                MainActivity.openFile(task.primaryPath)
                                            } else {
                                                MainActivity.revealFolder(task.dir.ifBlank { task.primaryPath })
                                            }
                                            if (outcome != "ok") {
                                                viewModel.showToast(
                                                    when (outcome) {
                                                        "no_handler" -> state.t(
                                                            "app.mobile.no-app-handler",
                                                            "No app available to open this item",
                                                        )
                                                        "invalid_path", "empty_path" -> state.t(
                                                            "app.mobile.invalid-path",
                                                            "File or folder path is unavailable",
                                                        )
                                                        else -> outcome
                                                    },
                                                )
                                            }
                                        }) {
                                            Icon(
                                                RisukoIcons.FolderOpen,
                                                contentDescription = if (task.status == "complete") {
                                                    state.t("task.open-file", "Open file")
                                                } else {
                                                    state.t("task.show-in-folder", "Show in folder")
                                                },
                                            )
                                        }
                                    }
                                    IconButton(onClick = { onEditTask(task) }) {
                                        Icon(
                                            RisukoIcons.Edit,
                                            contentDescription = state.t("task.edit-dialog-title", "Edit task"),
                                        )
                                    }
                                    IconButton(onClick = {
                                        confirmDeleteGids = listOf(task.gid)
                                        deleteFilesChecked = false
                                    }) {
                                        Icon(
                                            RisukoIcons.Delete,
                                            contentDescription = state.t("task.delete-task", "Delete task"),
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    confirmDeleteGids?.let { gids ->
        val singleTaskName = if (gids.size == 1) {
            state.tasks.find { it.gid == gids[0] }?.name ?: gids[0]
        } else {
            null
        }
        AlertDialog(
            onDismissRequest = { confirmDeleteGids = null },
            title = {
                Text(
                    if (gids.size == 1) {
                        state.t("task.delete-task", "Delete Task")
                    } else {
                        state.t("task.delete-selected-tasks", "Delete Selected Tasks")
                    },
                )
            },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    Text(
                        if (singleTaskName != null) {
                            state.tArgs(
                                "task.delete-task-confirm",
                                "Are you sure you want to remove download task \"{{taskName}}\"?",
                                "taskName" to singleTaskName,
                            )
                        } else {
                            state.tArgs(
                                "task.batch-delete-task-confirm",
                                "Are you sure you want to remove {{count}} download tasks in batch?",
                                "count" to gids.size,
                            )
                        },
                    )
                    Row(verticalAlignment = Alignment.CenterVertically) {
                        Checkbox(
                            checked = deleteFilesChecked,
                            onCheckedChange = { deleteFilesChecked = it },
                        )
                        Text(state.t("task.delete-task-label", "Delete with Files"))
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    viewModel.removeTasks(gids, deleteFilesChecked)
                    confirmDeleteGids = null
                }) {
                    Text(state.t("app.yes", "Yes"), color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmDeleteGids = null }) { Text(state.t("app.cancel", "Cancel")) }
            },
        )
    }
}

internal fun startSkeleton(at: Calendar, now: Calendar, hours24: Boolean): String {
    val day = when {
        at[Calendar.YEAR] != now[Calendar.YEAR] -> "yMMMd"
        at[Calendar.DAY_OF_YEAR] != now[Calendar.DAY_OF_YEAR] -> "MMMd"
        else -> ""
    }
    return day + if (hours24) "Hm" else "hm"
}

private fun startTime(context: Context, language: String, secs: Long): String {
    val locale = Locale.forLanguageTag(language)
    val at = Calendar.getInstance().apply { timeInMillis = secs * 1000L }
    val skeleton = startSkeleton(at, Calendar.getInstance(), DateFormat.is24HourFormat(context))
    return SimpleDateFormat(DateFormat.getBestDateTimePattern(locale, skeleton), locale).format(at.time)
}
