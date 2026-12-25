package app.risuko.mobile.ui.tasks

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.selection.toggleable
import androidx.compose.material3.Checkbox
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.DetailState
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskFile
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.formatBytes
import app.risuko.mobile.openFile
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import java.util.Locale
import kotlinx.coroutines.launch

@Composable
internal fun FilesTab(
    files: List<TaskFile>,
    dir: String,
    state: DetailState,
    texts: Texts,
    viewModel: RisukoViewModel,
) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val chosen = files.filter { it.isSelected }.map { it.index }.toSet()
    // Null follows the task. A magnet lists one placeholder until its files are known
    var draft by remember(files.size) { mutableStateOf<Set<Int>?>(null) }
    LaunchedEffect(chosen) { if (draft == chosen) draft = null }
    val picked = draft ?: chosen
    val isChanged = picked != chosen
    val folders = remember(files, dir) {
        val all = files.map { it.path.removePrefix(dir).removePrefix("/").substringBeforeLast('/', "") }
        // A torrent's own folder is the title of the page already
        val root = all.firstOrNull()?.substringBefore('/').orEmpty()
        val isShared = root.isNotEmpty() && all.all { it == root || it.startsWith("$root/") }
        files.map { it.index }.zip(if (isShared) all.map { it.removePrefix(root).removePrefix("/") } else all).toMap()
    }

    Column(modifier = Modifier.fillMaxSize()) {
        LazyColumn(
            modifier = Modifier.fillMaxWidth().weight(1f),
            contentPadding = PaddingValues(horizontal = Inset.Page, vertical = Gap.Peer),
        ) {
            item(key = "all") {
                val size = files.filter { it.index in picked }.sumOf { it.length }
                CheckRow(
                    texts.tArgs(
                        "task.selected-files-sum",
                        "{{selectedFilesCount}} files selected · {{selectedFilesTotalSize}}",
                        "selectedFilesCount" to picked.size,
                        "selectedFilesTotalSize" to formatBytes(size),
                    ),
                    isChecked = picked.size == files.size,
                    isMixed = picked.isNotEmpty() && picked.size < files.size,
                    onChange = { all -> draft = if (all) files.map { it.index }.toSet() else emptySet() },
                )
            }
            items(files, key = { it.index }) { file ->
                val isDone = file.length > 0 && file.completed >= file.length
                FileRow(
                    file = file,
                    folder = folders[file.index].orEmpty(),
                    texts = texts,
                    isPicked = file.index in picked,
                    onPick = { draft = if (it) picked + file.index else picked - file.index },
                    onOpen = if (isDone) {
                        { report(openFile(context, file.path, texts.t("task.open", "Open")), viewModel, texts) }
                    } else {
                        null
                    },
                )
            }
        }
        if (isChanged) {
            Surface(color = MaterialTheme.colorScheme.surfaceContainer) {
                Row(
                    modifier = Modifier.fillMaxWidth().padding(horizontal = Inset.Page, vertical = Gap.Peer),
                    horizontalArrangement = Arrangement.spacedBy(Gap.Peer, Alignment.End),
                    verticalAlignment = Alignment.CenterVertically,
                ) {
                    if (picked.isEmpty()) {
                        Text(
                            texts.t("task.select-at-least-one", "Please select at least one file"),
                            style = MaterialTheme.typography.bodySmall,
                            color = MaterialTheme.colorScheme.error,
                            modifier = Modifier.weight(1f),
                        )
                    }
                    TextButton(onClick = { draft = null }) { Text(texts.t("app.reset", "Discard")) }
                    BusyButton(
                        texts.t("app.save", "Save"),
                        enabled = picked.isNotEmpty(),
                        onClick = {
                            scope.launch {
                                val saved = state.selectFiles(picked)
                                viewModel.showToast(
                                    saved.fold(
                                        onSuccess = { texts.t("task.edit-success", "Task updated") },
                                        onFailure = { it.message.orEmpty() },
                                    ),
                                )
                            }
                        },
                    )
                }
            }
        }
    }
}

@Composable
private fun FileRow(
    file: TaskFile,
    folder: String,
    texts: Texts,
    isPicked: Boolean,
    onPick: (Boolean) -> Unit,
    onOpen: (() -> Unit)?,
) {
    Row(
        modifier = Modifier
            .fillMaxWidth()
            .heightIn(min = 56.dp)
            .toggleable(value = isPicked, role = Role.Checkbox, onValueChange = onPick),
        horizontalArrangement = Arrangement.spacedBy(Gap.Group),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Checkbox(checked = isPicked, onCheckedChange = null)
        Column(modifier = Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
            Text(texts.isolate(file.name), style = MaterialTheme.typography.bodyMedium)
            val percent = if (file.length > 0) file.completed * 100 / file.length else 0
            Text(
                listOfNotNull(
                    texts.size(file.length),
                    texts.isolate(String.format(Locale.US, "%d%%", percent)),
                    folder.takeIf { it.isNotEmpty() }?.let(texts::isolate),
                ).joinToString(" · "),
                style = MaterialTheme.typography.bodySmall,
                color = if (file.hasFailed) {
                    MaterialTheme.colorScheme.error
                } else {
                    MaterialTheme.colorScheme.onSurfaceVariant
                },
            )
        }
        if (onOpen != null) {
            IconButton(onClick = onOpen) {
                Icon(RisukoIcons.FolderOpen, contentDescription = texts.t("task.open", "Open"))
            }
        }
    }
}
