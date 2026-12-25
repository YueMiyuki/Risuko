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
import androidx.compose.runtime.collectAsState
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
import app.risuko.mobile.OpenOutcome
import app.risuko.mobile.openFile
import app.risuko.mobile.revealFolder
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskFilter
import app.risuko.mobile.bridge.TaskState
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.formatBytes
import app.risuko.mobile.ui.ProgressBar
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.TaskFlightEnd
import app.risuko.mobile.ui.WhileVisible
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
    texts: Texts,
    viewModel: RisukoViewModel,
    flight: TaskFlight,
    onOpenDetail: (String) -> Unit,
    onEditTask: (TaskView) -> Unit,
) {
    val list by viewModel.tasks.list.collectAsState()
    val query by viewModel.tasks.query.collectAsState()
    val selection by viewModel.tasks.selection.collectAsState()
    val config by viewModel.config.collectAsState()
    WhileVisible(Unit) { viewModel.tasks.watch() }
    var showSearch by rememberSaveable { mutableStateOf(false) }
    var confirmDeleteGids by remember { mutableStateOf<List<String>?>(null) }
    var deleteFilesChecked by remember { mutableStateOf(false) }
    val context = LocalContext.current

    Column(modifier = Modifier.fillMaxSize()) {
        if (selection.isNotEmpty()) {
            TopAppBar(
                title = {
                    Text(
                        texts.tArgs(
                            "share.selected-count",
                            "{{count}} selected",
                            "count" to selection.size,
                        ),
                    )
                },
                navigationIcon = {
                    IconButton(onClick = { viewModel.tasks.clearSelection() }) {
                        Icon(
                            RisukoIcons.Close,
                            contentDescription = texts.t("app.cancel", "Clear selection"),
                        )
                    }
                },
                actions = {
                    IconButton(onClick = { viewModel.tasks.selectAll() }) {
                        Icon(
                            RisukoIcons.SelectAll,
                            contentDescription = texts.t("task.select-all", "Select all"),
                        )
                    }
                    IconButton(onClick = { viewModel.tasks.resumeSelected() }) {
                        Icon(
                            RisukoIcons.PlayArrow,
                            contentDescription = texts.t("task.resume-selected", "Resume selected"),
                        )
                    }
                    IconButton(onClick = { viewModel.tasks.pauseSelected() }) {
                        Icon(
                            RisukoIcons.Pause,
                            contentDescription = texts.t("task.pause-selected", "Pause selected"),
                        )
                    }
                    IconButton(onClick = {
                        confirmDeleteGids = selection.toList()
                        deleteFilesChecked = false
                    }) {
                        Icon(
                            RisukoIcons.Delete,
                            contentDescription = texts.t("task.delete-selected-tasks", "Delete selected tasks"),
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
                            "↓ ${texts.speed(list.stat.downloadSpeed)}  ↑ ${texts.speed(list.stat.uploadSpeed)}",
                            style = MaterialTheme.typography.labelSmall,
                            color = MaterialTheme.colorScheme.onSurfaceVariant,
                        )
                    }
                },
                actions = {
                    AssistChip(
                        onClick = { viewModel.tasks.toggleEngineMode() },
                        label = { Text(config.engineMode) },
                        leadingIcon = { Icon(RisukoIcons.Speed, contentDescription = null) },
                    )
                    IconButton(onClick = { showSearch = !showSearch }) {
                        Icon(
                            RisukoIcons.Search,
                            contentDescription = texts.t("task.filter-placeholder", "Filter tasks"),
                        )
                    }
                    IconButton(onClick = { viewModel.tasks.resumeAll() }) {
                        Icon(
                            RisukoIcons.PlayArrow,
                            contentDescription = texts.t("task.resume-all-task", "Resume all"),
                        )
                    }
                    IconButton(onClick = { viewModel.tasks.pauseAll() }) {
                        Icon(
                            RisukoIcons.Pause,
                            contentDescription = texts.t("task.pause-all-task", "Pause all"),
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
                value = query.text,
                onValueChange = { viewModel.tasks.setSearch(it) },
                placeholder = { Text(texts.t("task.filter-placeholder", "Filter by name...")) },
                singleLine = true,
                modifier = Modifier
                    .fillMaxWidth()
                    .padding(horizontal = Inset.Page, vertical = Gap.Bound),
            )
        }

        val filters = listOf(
            Triple(TaskFilter.All, texts.t("task.all", "All"), list.stat.counts.all),
            Triple(TaskFilter.Active, texts.t("task.active", "Downloading"), list.stat.counts.active),
            Triple(TaskFilter.Waiting, texts.t("task.waiting", "Waiting"), list.stat.counts.waiting),
            Triple(TaskFilter.Scheduled, texts.t("task.scheduled", "Scheduled"), list.stat.counts.scheduled),
            Triple(TaskFilter.Completed, texts.t("task.completed", "Completed"), list.stat.counts.completed),
            Triple(TaskFilter.Stopped, texts.t("task.stopped", "Stopped"), list.stat.counts.stopped),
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
                    selected = query.view == key,
                    onClick = { viewModel.tasks.setView(key) },
                    label = { Text(if (count > 0) "$label ($count)" else label) },
                )
            }
        }

        if (list.tasks.isEmpty()) {
            Column(
                modifier = Modifier.fillMaxSize().padding(Inset.Empty),
                verticalArrangement = Arrangement.Center,
                horizontalAlignment = Alignment.CenterHorizontally,
            ) {
                Text(
                    texts.t("task.no-task", "No downloads yet"),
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
                items(list.tasks, key = { it.gid }) { task ->
                    val selected = task.gid in selection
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
                                    if (selection.isNotEmpty()) {
                                        viewModel.tasks.toggleSelected(task.gid)
                                    } else {
                                        onOpenDetail(task.gid)
                                    }
                                },
                                onLongClick = { viewModel.tasks.toggleSelected(task.gid) },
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
                                    texts.isolate(task.name),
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
                            val total = if (task.total > 0) formatBytes(task.total) else "—"
                            val checking = task.state == TaskState.Checking
                            val special = when {
                                checking -> "${texts.t("task.checking-files", "Checking files")}  •  $percent"
                                task.startAt != null -> {
                                    val time = startTime(LocalContext.current, texts.locale, task.startAt)
                                    "${texts.t("task.scheduled", "Scheduled")}  •  $time"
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
                                            texts.isolate(total)
                                        } else {
                                            val sizes = "${formatBytes(task.completed)} / $total"
                                            "${texts.isolate(sizes)}  •  $percent"
                                        },
                                        style = MaterialTheme.typography.labelSmall,
                                        color = MaterialTheme.colorScheme.onSurfaceVariant,
                                        maxLines = 1,
                                        overflow = TextOverflow.Ellipsis,
                                    )
                                    if (task.downloadSpeed > 0 || task.uploadSpeed > 0) {
                                        Text(
                                            "↓ ${texts.speed(task.downloadSpeed)}  ↑ ${texts.speed(task.uploadSpeed)}",
                                            style = MaterialTheme.typography.labelSmall,
                                            color = MaterialTheme.colorScheme.primary,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                    if (task.error != null) {
                                        Text(
                                            texts.isolate(task.error.message),
                                            style = MaterialTheme.typography.labelSmall,
                                            color = MaterialTheme.colorScheme.error,
                                            maxLines = 1,
                                            overflow = TextOverflow.Ellipsis,
                                        )
                                    }
                                }
                                Row {
                                    when (task.state) {
                                        TaskState.Error, TaskState.Removed -> {
                                            IconButton(onClick = { viewModel.tasks.restart(task.gid) }) {
                                                Icon(
                                                    RisukoIcons.Refresh,
                                                    contentDescription = texts.t("task.restart-task", "Restart"),
                                                )
                                            }
                                        }
                                        TaskState.Complete -> {}
                                        else -> {
                                            val isRunning = task.state.isRunning || task.state == TaskState.Waiting
                                            IconButton(onClick = { viewModel.tasks.toggle(task) }) {
                                                Icon(
                                                    if (isRunning) RisukoIcons.Pause else RisukoIcons.PlayArrow,
                                                    contentDescription = when {
                                                        task.state == TaskState.Seeding ->
                                                            texts.t("task.stop-seeding", "Stop seeding")
                                                        isRunning ->
                                                            texts.t("task.pause-task", "Pause")
                                                        else ->
                                                            texts.t("task.resume-task", "Resume")
                                                    },
                                                )
                                            }
                                        }
                                    }
                                    val path = task.path.ifBlank { task.dir }
                                    if (path.isNotBlank()) {
                                        IconButton(onClick = {
                                            val outcome = if (task.state == TaskState.Complete) {
                                                openFile(context, path, texts.t("task.open-file", "Open file"))
                                            } else {
                                                val folder = task.dir.ifBlank { path }
                                                revealFolder(context, folder, texts.t("task.show-in-folder", "Show in folder"))
                                            }
                                            when (outcome) {
                                                OpenOutcome.Opened -> {}
                                                OpenOutcome.NoHandler -> viewModel.showToast(
                                                    texts.t("app.mobile.no-app-handler", "No app available to open this item"),
                                                )
                                                OpenOutcome.BadPath -> viewModel.showToast(
                                                    texts.t("app.mobile.invalid-path", "File or folder path is unavailable"),
                                                )
                                                is OpenOutcome.Failed -> viewModel.showToast(outcome.message)
                                            }
                                        }) {
                                            Icon(
                                                RisukoIcons.FolderOpen,
                                                contentDescription = if (task.state == TaskState.Complete) {
                                                    texts.t("task.open-file", "Open file")
                                                } else {
                                                    texts.t("task.show-in-folder", "Show in folder")
                                                },
                                            )
                                        }
                                    }
                                    IconButton(onClick = { onEditTask(task) }) {
                                        Icon(
                                            RisukoIcons.Edit,
                                            contentDescription = texts.t("task.edit-dialog-title", "Edit task"),
                                        )
                                    }
                                    IconButton(onClick = {
                                        confirmDeleteGids = listOf(task.gid)
                                        deleteFilesChecked = false
                                    }) {
                                        Icon(
                                            RisukoIcons.Delete,
                                            contentDescription = texts.t("task.delete-task", "Delete task"),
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
            list.tasks.find { it.gid == gids[0] }?.name ?: gids[0]
        } else {
            null
        }
        AlertDialog(
            onDismissRequest = { confirmDeleteGids = null },
            title = {
                Text(
                    if (gids.size == 1) {
                        texts.t("task.delete-task", "Delete Task")
                    } else {
                        texts.t("task.delete-selected-tasks", "Delete Selected Tasks")
                    },
                )
            },
            text = {
                Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    Text(
                        if (singleTaskName != null) {
                            texts.tArgs(
                                "task.delete-task-confirm",
                                "Are you sure you want to remove download task \"{{taskName}}\"?",
                                "taskName" to singleTaskName,
                            )
                        } else {
                            texts.tArgs(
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
                        Text(texts.t("task.delete-task-label", "Delete with Files"))
                    }
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    viewModel.tasks.remove(gids, deleteFilesChecked)
                    confirmDeleteGids = null
                }) {
                    Text(texts.t("app.yes", "Yes"), color = MaterialTheme.colorScheme.error)
                }
            },
            dismissButton = {
                TextButton(onClick = { confirmDeleteGids = null }) { Text(texts.t("app.cancel", "Cancel")) }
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
