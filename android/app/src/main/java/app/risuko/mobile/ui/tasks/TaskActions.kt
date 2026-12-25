package app.risuko.mobile.ui.tasks

import android.content.Context
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalHapticFeedback
import app.risuko.mobile.OpenOutcome
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskState
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.openFile
import app.risuko.mobile.revealFolder
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import java.io.File

internal class TaskAction(val icon: ImageVector, val label: String, val run: () -> Unit)

internal fun openLabel(task: TaskView, texts: Texts): String = if (task.state == TaskState.Complete) {
    texts.t("task.open", "Open")
} else {
    texts.t("task.show-in-folder", "Show in folder")
}

internal fun TaskView.canOpen() = path.isNotBlank() || dir.isNotBlank()

internal fun report(outcome: OpenOutcome, viewModel: RisukoViewModel, texts: Texts) = when (outcome) {
    OpenOutcome.Opened -> Unit
    OpenOutcome.NoHandler -> viewModel.showToast(
        texts.t("app.mobile.no-app-handler", "No app available to open this item"),
    )
    OpenOutcome.BadPath -> viewModel.showToast(
        texts.t("app.mobile.invalid-path", "File or folder path is unavailable"),
    )
    is OpenOutcome.Failed -> viewModel.showToast(outcome.message)
}

// A finished file opens, anything else shows its folder
internal fun open(context: Context, task: TaskView, viewModel: RisukoViewModel, texts: Texts) {
    val isDone = task.state == TaskState.Complete
    if (isDone && (task.path.startsWith("content://") || File(task.path).isFile)) {
        report(openFile(context, task.path, openLabel(task, texts)), viewModel, texts)
    } else {
        val ownFolder = task.path.takeIf { isDone && File(it).isDirectory }
        showFolder(context, ownFolder ?: task.dir.ifBlank { task.path }, viewModel, texts)
    }
}

internal fun showFolder(context: Context, path: String, viewModel: RisukoViewModel, texts: Texts) =
    report(revealFolder(context, path, texts.t("task.show-in-folder", "Show in folder")), viewModel, texts)

// The one thing a task most likely needs next
internal fun mainAction(context: Context, task: TaskView, viewModel: RisukoViewModel, texts: Texts): TaskAction {
    val toggle = { viewModel.tasks.toggle(task); Unit }
    return when (task.state) {
        TaskState.Active, TaskState.Checking, TaskState.Waiting ->
            TaskAction(RisukoIcons.Pause, texts.t("task.pause-task", "Pause"), toggle)
        TaskState.Seeding -> TaskAction(RisukoIcons.Pause, texts.t("task.stop-seeding", "Stop seeding"), toggle)
        TaskState.Paused -> TaskAction(RisukoIcons.PlayArrow, texts.t("task.resume-task", "Resume"), toggle)
        TaskState.Scheduled -> TaskAction(RisukoIcons.PlayArrow, texts.t("task.start-now", "Start now"), toggle)
        TaskState.Error, TaskState.Removed ->
            TaskAction(RisukoIcons.Refresh, texts.t("task.restart-task", "Restart"), toggle)
        TaskState.Complete -> TaskAction(RisukoIcons.FolderOpen, openLabel(task, texts)) {
            open(context, task, viewModel, texts)
        }
    }
}

// Asks once, unless the preference says not to
@Composable
internal fun deleteRequest(viewModel: RisukoViewModel, texts: Texts, onDeleted: () -> Unit = {}): (List<TaskView>) -> Unit {
    var asked by remember { mutableStateOf<List<TaskView>>(emptyList()) }
    val haptics = LocalHapticFeedback.current
    fun delete(tasks: List<TaskView>, deleteFiles: Boolean) {
        haptics.performHapticFeedback(HapticFeedbackType.Confirm)
        viewModel.tasks.remove(tasks.map { it.gid }, deleteFiles)
        asked = emptyList()
        onDeleted()
    }
    if (asked.isNotEmpty()) {
        DeleteDialog(texts, asked, onConfirm = { delete(asked, it) }, onDismiss = { asked = emptyList() })
    }
    return { tasks ->
        if (viewModel.config.value.json.optBoolean("no-confirm-before-delete-task")) {
            delete(tasks, false)
        } else {
            asked = tasks
        }
    }
}

@Composable
private fun DeleteDialog(texts: Texts, tasks: List<TaskView>, onConfirm: (Boolean) -> Unit, onDismiss: () -> Unit) {
    var deleteFiles by remember { mutableStateOf(false) }
    val single = tasks.singleOrNull()
    AlertDialog(
        onDismissRequest = onDismiss,
        title = {
            Text(
                if (single != null) {
                    texts.t("task.delete-task", "Delete Task")
                } else {
                    texts.t("task.delete-selected-tasks", "Delete Selected Tasks")
                },
            )
        },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                Text(
                    if (single != null) {
                        texts.tArgs(
                            "task.delete-task-confirm",
                            "Are you sure you want to remove download task \"{{taskName}}\"?",
                            "taskName" to single.name,
                        )
                    } else {
                        texts.tArgs(
                            "task.batch-delete-task-confirm",
                            "Are you sure you want to remove {{count}} download tasks in batch?",
                            "count" to tasks.size,
                        )
                    },
                )
                CheckRow(texts.t("task.delete-task-label", "Delete with Files"), deleteFiles, { deleteFiles = it })
            }
        },
        confirmButton = {
            TextButton(onClick = { onConfirm(deleteFiles) }) {
                Text(texts.t("app.yes", "Yes"), color = MaterialTheme.colorScheme.error)
            }
        },
        dismissButton = { TextButton(onClick = onDismiss) { Text(texts.t("app.cancel", "Cancel")) } },
    )
}
