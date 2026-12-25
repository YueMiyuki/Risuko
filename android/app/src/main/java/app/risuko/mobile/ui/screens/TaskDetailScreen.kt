package app.risuko.mobile.ui.screens

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Button
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.ScrollableTabRow
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Tab
import androidx.compose.material3.Text
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.DetailState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskState
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.ProgressBar
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.TaskFlightEnd
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.taskSurface
import app.risuko.mobile.ui.taskTitle
import app.risuko.mobile.ui.tasks.FilesTab
import app.risuko.mobile.ui.tasks.GeneralTab
import app.risuko.mobile.ui.tasks.PeersTab
import app.risuko.mobile.ui.tasks.TaskAction
import app.risuko.mobile.ui.tasks.TrackersTab
import app.risuko.mobile.ui.tasks.barHeight
import app.risuko.mobile.ui.tasks.canOpen
import app.risuko.mobile.ui.tasks.deleteRequest
import app.risuko.mobile.ui.tasks.isTorrent
import app.risuko.mobile.ui.tasks.mainAction
import app.risuko.mobile.ui.tasks.open
import app.risuko.mobile.ui.tasks.showsProgress
import app.risuko.mobile.ui.tasks.openLabel
import app.risuko.mobile.ui.tasks.speedText
import app.risuko.mobile.ui.tasks.summary
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

private enum class DetailTab(val key: String, val fallback: String) {
    General("task.detail-tab-general", "General"),
    Files("task.detail-tab-files", "Files"),
    Peers("task.detail-tab-peers", "Peers"),
    Trackers("task.detail-tab-trackers", "Trackers"),
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun TaskDetailScreen(
    gid: String,
    item: TaskView?,
    texts: Texts,
    viewModel: RisukoViewModel,
    flight: TaskFlight,
    snackbarHostState: SnackbarHostState,
    onEditTask: (TaskView) -> Unit,
    onBack: () -> Unit,
) {
    // Read anew on every visit, so that nothing old is shown or saved back
    val state = remember(gid) { DetailState(gid) }
    val detail by state.detail.collectAsState()
    val loadError by state.error.collectAsState()
    var tab by remember { mutableStateOf(DetailTab.General) }
    val delete = deleteRequest(viewModel, texts, onDeleted = onBack)
    WhileVisible(gid) { state.watch() }

    val task = detail?.task ?: item
    val tabs = listOfNotNull(
        DetailTab.General,
        DetailTab.Files.takeIf { (detail?.files?.size ?: 0) > 1 },
        DetailTab.Peers.takeIf { task?.isTorrent == true },
        DetailTab.Trackers.takeIf { task?.isTorrent == true },
    )
    val shown = tab.takeIf { it in tabs } ?: DetailTab.General

    Scaffold(
        modifier = Modifier
            .taskSurface(gid, flight, TaskFlightEnd.Page)
            .fillMaxSize(),
        topBar = {
            TopAppBar(
                expandedHeight = barHeight(),
                title = {
                    Text(
                        texts.isolate(task?.name.orEmpty()),
                        style = MaterialTheme.typography.titleMedium,
                        maxLines = 2,
                        overflow = TextOverflow.Ellipsis,
                        modifier = Modifier.fillMaxWidth().taskTitle(gid, flight),
                    )
                },
                navigationIcon = {
                    IconButton(onClick = onBack) {
                        Icon(RisukoIcons.ArrowBack, contentDescription = texts.t("sync.login-back", "Back"))
                    }
                },
                actions = {
                    if (task != null) {
                        DetailMenu(task, texts, viewModel, onEdit = { onEditTask(task) }, onDelete = {
                            delete(listOf(task))
                        })
                    }
                },
            )
        },
        bottomBar = { if (task != null) DetailActions(task, texts, viewModel) },
        snackbarHost = { SnackbarHost(snackbarHostState) },
    ) { padding ->
        Column(modifier = Modifier.fillMaxSize().padding(padding).consumeWindowInsets(padding).imePadding()) {
            if (task == null) {
                Text(
                    loadError?.let(texts::isolate) ?: texts.t("stats.loading", "Loading..."),
                    modifier = Modifier.padding(Inset.Page),
                )
                return@Column
            }
            Summary(task, texts)
            if (tabs.size > 1) {
                ScrollableTabRow(
                    selectedTabIndex = tabs.indexOf(shown),
                    edgePadding = Inset.Page,
                    // It would only run as far as the tabs do
                    divider = {},
                ) {
                    for (entry in tabs) {
                        Tab(
                            selected = shown == entry,
                            onClick = { tab = entry },
                            text = { Text(texts.t(entry.key, entry.fallback)) },
                        )
                    }
                }
            }
            Box(modifier = Modifier.fillMaxSize()) {
                when (shown) {
                    DetailTab.General -> GeneralTab(task, detail, texts, viewModel)
                    DetailTab.Files -> FilesTab(detail?.files.orEmpty(), task.dir, state, texts, viewModel)
                    DetailTab.Peers -> PeersTab(detail?.peers.orEmpty(), texts)
                    DetailTab.Trackers ->
                        TrackersTab(detail?.torrent?.trackers.orEmpty(), state, texts, viewModel)
                }
            }
        }
    }
}

@Composable
private fun Summary(task: TaskView, texts: Texts) {
    val context = LocalContext.current
    Column(
        modifier = Modifier.fillMaxWidth().padding(horizontal = Inset.Page, vertical = Gap.Peer),
        verticalArrangement = Arrangement.spacedBy(Gap.Peer),
    ) {
        if (task.showsProgress) {
            ProgressBar(progress = { task.progress }, modifier = Modifier.fillMaxWidth().height(6.dp))
        }
        val style = MaterialTheme.typography.bodyMedium.copy(fontFeatureSettings = "tnum")
        val speeds = speedText(task, texts)
        if (speeds.isNotEmpty()) Text(speeds, style = style, color = MaterialTheme.colorScheme.primary)
        Text(summary(task, texts, context), style = style, color = MaterialTheme.colorScheme.onSurfaceVariant)
    }
}

@Composable
private fun DetailMenu(
    task: TaskView,
    texts: Texts,
    viewModel: RisukoViewModel,
    onEdit: () -> Unit,
    onDelete: () -> Unit,
) {
    var isOpen by remember { mutableStateOf(false) }
    val entries = listOfNotNull(
        TaskAction(RisukoIcons.Edit, texts.t("task.edit-task", "Edit"), onEdit),
        if (task.canCheckFiles && task.state != TaskState.Checking) {
            TaskAction(RisukoIcons.Refresh, texts.t("task.check-files", "Check files again")) {
                viewModel.tasks.checkFiles(task.gid, task.name)
            }
        } else {
            null
        },
        if (task.state == TaskState.Complete) {
            TaskAction(RisukoIcons.Refresh, texts.t("task.restart-task", "Restart")) {
                viewModel.tasks.restart(task.gid)
            }
        } else {
            null
        },
        TaskAction(RisukoIcons.Delete, texts.t("task.delete-task", "Delete"), onDelete),
    )
    Box {
        IconButton(onClick = { isOpen = true }) {
            Icon(RisukoIcons.MoreVert, contentDescription = texts.t("task.more-actions", "More actions"))
        }
        DropdownMenu(expanded = isOpen, onDismissRequest = { isOpen = false }) {
            for (entry in entries) {
                DropdownMenuItem(
                    text = { Text(entry.label) },
                    leadingIcon = { Icon(entry.icon, contentDescription = null) },
                    onClick = {
                        isOpen = false
                        entry.run()
                    },
                )
            }
        }
    }
}

@Composable
private fun DetailActions(task: TaskView, texts: Texts, viewModel: RisukoViewModel) {
    val context = LocalContext.current
    val main = mainAction(context, task, viewModel, texts)
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .navigationBarsPadding()
            .padding(horizontal = Inset.Page, vertical = Gap.Peer),
        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        // A finished task's main action already opens it
        if (task.canOpen() && task.state != TaskState.Complete) {
            IconButton(
                onClick = { open(context, task, viewModel, texts) },
                modifier = Modifier.size(56.dp).background(
                    MaterialTheme.colorScheme.surfaceContainerHigh,
                    MaterialTheme.shapes.large,
                ),
            ) { Icon(RisukoIcons.FolderOpen, contentDescription = openLabel(task, texts)) }
        }
        Button(onClick = main.run, modifier = Modifier.weight(1f).heightIn(min = 56.dp)) {
            Icon(main.icon, contentDescription = null, modifier = Modifier.padding(end = Gap.Peer))
            Text(main.label, textAlign = TextAlign.Center)
        }
    }
}
