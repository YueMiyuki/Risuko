package app.risuko.mobile.ui.tasks

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyRow
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.Checkbox
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilterChip
import androidx.compose.material3.FilterChipDefaults
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskFilter
import app.risuko.mobile.bridge.TaskList
import app.risuko.mobile.bridge.TaskQuery
import app.risuko.mobile.bridge.TaskSort
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun ListBar(
    texts: Texts,
    viewModel: RisukoViewModel,
    list: TaskList,
    query: TaskQuery,
    onSearch: () -> Unit,
    onSetLimit: () -> Unit,
) {
    val config by viewModel.config.collectAsState()
    TopAppBar(
        // Two lines of large text need more than the usual height
        expandedHeight = barHeight(),
        title = {
            Column {
                Text("Risuko", style = MaterialTheme.typography.titleLarge, maxLines = 1)
                val speeds = listOfNotNull(
                    "↓ ${texts.speed(list.stat.downloadSpeed)}",
                    list.stat.uploadSpeed.takeIf { it > 0 }?.let { "↑ ${texts.speed(it)}" },
                )
                Text(
                    speeds.joinToString("  "),
                    style = MaterialTheme.typography.labelMedium.copy(fontFeatureSettings = "tnum"),
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        },
        actions = {
            TextButton(
                onClick = {
                    viewModel.tasks.toggleEngineMode()
                    // Without a number there is nothing to limit yet
                    if (!config.isLimited && config.speedLimit.isEmpty()) onSetLimit()
                },
                colors = ButtonDefaults.textButtonColors(
                    contentColor = if (config.isLimited) {
                        MaterialTheme.colorScheme.primary
                    } else {
                        MaterialTheme.colorScheme.onSurface
                    },
                ),
                modifier = Modifier.semantics { selected = config.isLimited },
            ) {
                Icon(RisukoIcons.Speed, contentDescription = texts.t("preferences.speed-limit-enabled"))
                if (config.isLimited && config.speedLimit.isNotEmpty()) {
                    Text(texts.isolate(config.speedLimit), Modifier.padding(start = Gap.Bound))
                }
            }
            IconButton(onClick = onSearch) {
                Icon(RisukoIcons.Search, contentDescription = texts.t("task.filter-placeholder"))
            }
            ListMenu(texts, viewModel, query)
        },
    )
}

@Composable
internal fun barHeight() = 64.dp * LocalDensity.current.fontScale.coerceAtLeast(1f)

@Composable
private fun ListMenu(texts: Texts, viewModel: RisukoViewModel, query: TaskQuery) {
    var isOpen by remember { mutableStateOf(false) }
    fun close(action: () -> Unit) {
        isOpen = false
        action()
    }
    IconButton(onClick = { isOpen = true }) {
        Icon(RisukoIcons.MoreVert, contentDescription = texts.t("task.more-actions"))
    }
    DropdownMenu(expanded = isOpen, onDismissRequest = { isOpen = false }) {
        DropdownMenuItem(
            text = { Text(texts.t("task.resume-all-task")) },
            leadingIcon = { Icon(RisukoIcons.PlayArrow, contentDescription = null) },
            onClick = { close { viewModel.tasks.resumeAll() } },
        )
        DropdownMenuItem(
            text = { Text(texts.t("task.pause-all-task")) },
            leadingIcon = { Icon(RisukoIcons.Pause, contentDescription = null) },
            onClick = { close { viewModel.tasks.pauseAll() } },
        )
        HorizontalDivider()
        Text(
            texts.t("task.sort"),
            style = MaterialTheme.typography.labelMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            modifier = Modifier.padding(horizontal = Inset.Well, vertical = Gap.Peer),
        )
        for (sort in TaskSort.entries) {
            DropdownMenuItem(
                text = { Text(sortLabel(sort, texts)) },
                leadingIcon = { RadioButton(selected = query.sort == sort, onClick = null) },
                onClick = { close { viewModel.tasks.setSort(sort, query.isDescending) } },
            )
        }
        DropdownMenuItem(
            text = { Text(texts.t("task.sort-descending")) },
            leadingIcon = { Checkbox(checked = query.isDescending, onCheckedChange = null) },
            onClick = { close { viewModel.tasks.setSort(query.sort, !query.isDescending) } },
        )
    }
}

private fun sortLabel(sort: TaskSort, texts: Texts) = when (sort) {
    TaskSort.Default -> texts.t("task.sort-default")
    TaskSort.Name -> texts.t("task.sort-by-name")
    TaskSort.Size -> texts.t("task.sort-by-size")
    TaskSort.Time -> texts.t("task.sort-by-time")
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SearchBar(texts: Texts, text: String, onChange: (String) -> Unit, onClose: () -> Unit) {
    val focus = remember { FocusRequester() }
    LaunchedEffect(Unit) { focus.requestFocus() }
    TopAppBar(
        navigationIcon = {
            IconButton(onClick = onClose) {
                Icon(RisukoIcons.ArrowBack, contentDescription = texts.t("sync.login-back"))
            }
        },
        title = {
            Field(
                value = text,
                onValueChange = onChange,
                label = texts.t("task.filter-placeholder"),
                modifier = Modifier.fillMaxWidth().padding(end = Gap.Peer).focusRequester(focus),
            )
        },
        expandedHeight = 72.dp,
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun SelectionBar(texts: Texts, count: Int, onSelectAll: () -> Unit, onClose: () -> Unit) {
    TopAppBar(
        title = { Text(texts.tArgs("share.selected-count", "count" to count)) },
        navigationIcon = {
            IconButton(onClick = onClose) {
                Icon(RisukoIcons.Close, contentDescription = texts.t("app.cancel"))
            }
        },
        actions = {
            IconButton(onClick = onSelectAll) {
                Icon(RisukoIcons.SelectAll, contentDescription = texts.t("task.select-all-task"))
            }
        },
    )
}

// Within reach of the thumb, unlike the bar at the top
@Composable
internal fun SelectionActions(actions: List<TaskAction>) {
    Surface(color = MaterialTheme.colorScheme.surfaceContainer) {
        Row(
            modifier = Modifier.fillMaxWidth().padding(horizontal = Inset.Control, vertical = Gap.Bound),
            horizontalArrangement = Arrangement.SpaceEvenly,
        ) {
            for (action in actions) {
                IconButton(onClick = action.run) { Icon(action.icon, contentDescription = action.label) }
            }
        }
    }
}

@Composable
internal fun FilterRow(texts: Texts, viewModel: RisukoViewModel, list: TaskList, query: TaskQuery) {
    val counts = list.stat.counts
    val filters = listOf(
        Triple(TaskFilter.All, texts.t("task.all"), counts.all),
        Triple(TaskFilter.Active, texts.t("task.active"), counts.active),
        Triple(TaskFilter.Waiting, texts.t("task.waiting"), counts.waiting),
        Triple(TaskFilter.Scheduled, texts.t("task.scheduled"), counts.scheduled),
        Triple(TaskFilter.Completed, texts.t("task.completed"), counts.completed),
        Triple(TaskFilter.Stopped, texts.t("task.stopped"), counts.stopped),
    )
    // A tag whose last task is gone stays listed, so it can be switched off
    val tags = (list.tags + query.tag).filter { it.isNotBlank() }.distinct()
    LazyRow(
        contentPadding = PaddingValues(horizontal = Inset.Page),
        horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
    ) {
        items(filters, key = { it.first }) { (view, label, count) ->
            Chip(query.view == view, if (count > 0) "$label ${texts.isolate(count.toString())}" else label) {
                viewModel.tasks.setView(view)
            }
        }
        items(tags, key = { "tag:$it" }) { tag ->
            Chip(query.tag == tag, "#${texts.isolate(tag)}") {
                viewModel.tasks.setTag(if (query.tag == tag) "" else tag)
            }
        }
    }
}

@Composable
private fun Chip(isSelected: Boolean, label: String, onClick: () -> Unit) {
    FilterChip(
        selected = isSelected,
        onClick = onClick,
        label = { Text(label) },
        border = null,
        colors = FilterChipDefaults.filterChipColors(containerColor = MaterialTheme.colorScheme.surfaceContainerHigh),
    )
}
