package app.risuko.mobile.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.tasks.FilterRow
import app.risuko.mobile.ui.tasks.ListBar
import app.risuko.mobile.ui.tasks.SearchBar
import app.risuko.mobile.ui.tasks.SelectionActions
import app.risuko.mobile.ui.tasks.SelectionBar
import app.risuko.mobile.ui.tasks.TaskAction
import app.risuko.mobile.ui.tasks.TaskRow
import app.risuko.mobile.ui.tasks.canOpen
import app.risuko.mobile.ui.tasks.deleteRequest
import app.risuko.mobile.ui.tasks.mainAction
import app.risuko.mobile.ui.tasks.open
import app.risuko.mobile.ui.tasks.openLabel
import app.risuko.mobile.ui.theme.FabClearance
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.pageSlot

@Composable
fun TasksScreen(
    texts: Texts,
    viewModel: RisukoViewModel,
    flight: TaskFlight,
    onOpenDetail: (String) -> Unit,
    onEditTask: (TaskView) -> Unit,
    onSetLimit: () -> Unit,
) {
    val list by viewModel.tasks.list.collectAsState()
    val query by viewModel.tasks.query.collectAsState()
    val selection by viewModel.tasks.selection.collectAsState()
    val isInitialized by viewModel.isInitialized.collectAsState()
    WhileVisible(Unit) { viewModel.tasks.watch() }
    var isSearching by rememberSaveable { mutableStateOf(false) }
    val delete = deleteRequest(viewModel, texts)
    val context = LocalContext.current
    fun closeSearch() {
        isSearching = false
        viewModel.tasks.setSearch("")
    }
    BackHandler(enabled = isSearching && selection.isEmpty(), onBack = ::closeSearch)

    Column(modifier = Modifier.fillMaxSize()) {
        when {
            selection.isNotEmpty() -> SelectionBar(
                texts,
                selection.size,
                onSelectAll = viewModel.tasks::selectAll,
                onClose = viewModel.tasks::clearSelection,
            )
            isSearching -> SearchBar(texts, query.text, viewModel.tasks::setSearch, ::closeSearch)
            else -> ListBar(texts, viewModel, list, query, { isSearching = true }, onSetLimit)
        }
        FilterRow(texts, viewModel, list, query)

        Box(Modifier.weight(1f).pageSlot(list.view.ordinal)) {
            // Read here, or the list would show new rows a frame before its slot moves
            val tasks = list.tasks
            if (tasks.isNotEmpty()) {
                LazyColumn(
                    modifier = Modifier.fillMaxSize(),
                    contentPadding = PaddingValues(
                        start = Inset.Page,
                        end = Inset.Page,
                        top = Gap.Group,
                        bottom = if (selection.isEmpty()) FabClearance else Gap.Group,
                    ),
                    verticalArrangement = Arrangement.spacedBy(Gap.Peer),
                ) {
                    items(tasks, key = { it.gid }, contentType = { "task" }) { task ->
                        TaskRow(
                            task = task,
                            texts = texts,
                            isSelected = if (selection.isEmpty()) null else task.gid in selection,
                            action = mainAction(context, task, viewModel, texts),
                            flight = flight,
                            onClick = {
                                if (selection.isEmpty()) {
                                    onOpenDetail(task.gid)
                                } else {
                                    viewModel.tasks.toggleSelected(task.gid)
                                }
                            },
                            onLongClick = { viewModel.tasks.toggleSelected(task.gid) },
                            onDelete = { delete(listOf(task)) },
                        )
                    }
                }
            } else if (isInitialized) {
                // Nothing is said before the engine has answered once
                NoTasks(texts)
            }
        }

        if (selection.isNotEmpty()) {
            val selected = list.tasks.filter { it.gid in selection }
            val single = selected.singleOrNull()
            SelectionActions(
                listOfNotNull(
                    TaskAction(RisukoIcons.PlayArrow, texts.t("task.resume-task")) {
                        viewModel.tasks.resumeSelected()
                    },
                    TaskAction(RisukoIcons.Pause, texts.t("task.pause-task")) {
                        viewModel.tasks.pauseSelected()
                    },
                    single?.takeIf { it.canOpen() }?.let { task ->
                        TaskAction(RisukoIcons.FolderOpen, openLabel(task, texts)) {
                            open(context, task, viewModel, texts)
                        }
                    },
                    single?.let { task ->
                        TaskAction(RisukoIcons.Edit, texts.t("task.edit-task")) { onEditTask(task) }
                    },
                    TaskAction(RisukoIcons.Delete, texts.t("task.delete-task")) { delete(selected) },
                ),
            )
        }
    }
}

@Composable
private fun NoTasks(texts: Texts) {
    Column(
        modifier = Modifier.fillMaxSize().padding(Inset.Empty),
        verticalArrangement = Arrangement.spacedBy(Gap.Group, Alignment.CenterVertically),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Icon(
            RisukoIcons.Download,
            contentDescription = null,
            tint = MaterialTheme.colorScheme.outlineVariant,
            modifier = Modifier.size(48.dp),
        )
        Text(
            texts.t("task.no-task"),
            style = MaterialTheme.typography.titleMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}
