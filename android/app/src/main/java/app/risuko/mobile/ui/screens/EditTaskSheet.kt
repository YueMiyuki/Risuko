package app.risuko.mobile.ui.screens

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
import androidx.compose.ui.text.input.KeyboardType
import app.risuko.mobile.bridge.DetailState
import app.risuko.mobile.bridge.Repository
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.TasksState
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.tasks.BusyButton
import app.risuko.mobile.ui.tasks.Field
import app.risuko.mobile.ui.tasks.FolderField
import app.risuko.mobile.ui.tasks.TaskSheet
import app.risuko.mobile.ui.tasks.isTorrent
import kotlinx.coroutines.launch

private const val DOWNLOAD_LIMIT = "max-download-limit"
private const val UPLOAD_LIMIT = "max-upload-limit"
private const val SPLIT = "split"

// A limit of 0 is none, and reads as an empty field
internal fun shownOption(options: Map<String, String>, key: String): String =
    options[key].orEmpty().takeUnless { it == "0" }.orEmpty()

// Only what was edited is sent, and an emptied limit is sent as none
internal fun changedOptions(options: Map<String, String>, drafts: Map<String, String>): Map<String, String> =
    drafts.mapNotNull { (key, draft) ->
        val value = draft.trim()
        when {
            value == shownOption(options, key) -> null
            value.isNotEmpty() -> key to value
            key == SPLIT -> null
            else -> key to "0"
        }
    }.toMap()

@Composable
fun EditTaskSheet(
    task: TaskView,
    texts: Texts,
    tasks: TasksState,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onDismiss: () -> Unit,
    onSaved: (scheduled: Boolean) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val state = remember(task.gid) { DetailState(task.gid) }
    val detail by state.detail.collectAsState()
    val loadError by state.error.collectAsState()
    LaunchedEffect(state) { state.watch() }

    var name by remember(task.gid) { mutableStateOf(task.name) }
    var dir by remember(task.gid) { mutableStateOf(task.dir) }
    var drafts by remember(task.gid) { mutableStateOf(emptyMap<String, String>()) }
    var delay by remember(task.gid) { mutableStateOf("") }
    var isSaving by remember(task.gid) { mutableStateOf(false) }
    var error by remember(task.gid) { mutableStateOf<String?>(null) }
    val options = detail?.options.orEmpty()
    // Torrents name themselves and cannot be scheduled
    val canDelay = !task.isTorrent && !task.state.isStopped

    fun save() {
        val changed = changedOptions(options, drafts)
        val minutes = delay.trim().toLongOrNull()
        val isUntouched = changed.isEmpty() && minutes == null &&
            (task.isTorrent || name.trim() == task.name) && dir.trim() == task.dir
        if (isUntouched) {
            onDismiss()
            return
        }
        isSaving = true
        error = null
        scope.launch {
            val saved = tasks.edit(task, if (task.isTorrent) task.name else name, dir, changed, minutes)
            isSaving = false
            saved.onSuccess {
                Repository.say(texts.t("task.edit-success", "Task updated"))
                onSaved(it)
            }.onFailure { error = it.message }
        }
    }

    TaskSheet(
        title = texts.t("task.edit-dialog-title", "Edit task"),
        onDismiss = onDismiss,
        error = (error ?: loadError.takeIf { detail == null })?.let(texts::isolate),
        actions = {
            TextButton(onClick = onDismiss, enabled = !isSaving) { Text(texts.t("app.cancel", "Cancel")) }
            BusyButton(
                texts.t("task.edit-confirm", "Save"),
                onClick = ::save,
                isBusy = isSaving,
                // Fields show the task's own values only once they are read
                enabled = detail != null && !dir.startsWith("content://"),
            )
        },
    ) {
        if (!task.isTorrent) {
            Field(name, { name = it }, texts.t("task.task-out", "File name"))
        }
        FolderField(dir, { dir = it }, texts, onPickDirectory)
        fun draft(key: String) = drafts[key] ?: shownOption(options, key)
        val limitHint = texts.t("task.edit-speed-limit-placeholder", "0 or empty = unlimited (e.g. 500K)")
        Field(
            draft(DOWNLOAD_LIMIT),
            { drafts = drafts + (DOWNLOAD_LIMIT to it) },
            texts.t("preferences.transfer-speed-download", "Download limit"),
            hint = limitHint,
        )
        Field(
            draft(UPLOAD_LIMIT),
            { drafts = drafts + (UPLOAD_LIMIT to it) },
            texts.t("preferences.transfer-speed-upload", "Upload limit"),
            hint = limitHint,
        )
        Field(
            draft(SPLIT),
            { drafts = drafts + (SPLIT to it) },
            texts.t("task.task-split", "Splits"),
            keyboard = KeyboardType.Number,
        )
        if (canDelay) {
            Field(
                delay,
                { delay = it },
                texts.t("app.mobile.delay-start-minutes", "Delay start (minutes)"),
                keyboard = KeyboardType.Number,
            )
        }
    }
}
