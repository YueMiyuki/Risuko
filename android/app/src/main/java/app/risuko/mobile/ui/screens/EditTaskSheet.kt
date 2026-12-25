package app.risuko.mobile.ui.screens

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.TaskItemModel
import app.risuko.mobile.bridge.optCleanString
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.launch
import org.json.JSONObject

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun EditTaskSheet(
    task: TaskItemModel,
    state: RisukoUiState,
    onDismiss: () -> Unit,
    onSaved: (scheduled: Boolean) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val isTorrent = task.raw.optCleanString("kind").equals("torrent", ignoreCase = true) ||
        (task.raw.has("bittorrent") && !task.raw.isNull("bittorrent"))
    var outName by remember(task.gid) { mutableStateOf(task.name) }
    var dir by remember(task.gid) { mutableStateOf(task.dir) }
    var dlLimit by remember(task.gid) { mutableStateOf("") }
    var ulLimit by remember(task.gid) { mutableStateOf("") }
    var delayMins by remember(task.gid) { mutableStateOf("") }
    var saveBusy by remember(task.gid) { mutableStateOf(false) }
    var errorMsg by remember(task.gid) { mutableStateOf<String?>(null) }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = Inset.Dialog)
                .padding(bottom = Gap.Region),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            Text(state.t("task.edit-dialog-title", "Edit task"), style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(
                value = outName,
                onValueChange = { outName = it },
                enabled = !isTorrent && !saveBusy,
                label = { Text(state.t("task.task-out", "File name")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = dir,
                onValueChange = { dir = it },
                enabled = !saveBusy,
                label = { Text(state.t("task.task-dir", "Save to")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = dlLimit,
                onValueChange = { dlLimit = it },
                enabled = !saveBusy,
                label = { Text(state.t("preferences.transfer-speed-download", "Download limit")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = ulLimit,
                onValueChange = { ulLimit = it },
                enabled = !saveBusy,
                label = { Text(state.t("preferences.transfer-speed-upload", "Upload limit")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = delayMins,
                onValueChange = { delayMins = it },
                enabled = !saveBusy,
                label = { Text(state.t("app.mobile.delay-start-minutes", "Delay start (minutes)")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )

            errorMsg?.let {
                Text(state.isolate(it), color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
            }

            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TextButton(onClick = onDismiss, enabled = !saveBusy) { Text(state.t("app.cancel", "Cancel")) }
                Button(
                    enabled = !saveBusy,
                    onClick = {
                        saveBusy = true
                        errorMsg = null
                        scope.launch {
                            val opts = JSONObject()
                            if (dlLimit.isNotBlank()) opts.put("max-download-limit", dlLimit.trim())
                            if (ulLimit.isNotBlank()) opts.put("max-upload-limit", ulLimit.trim())
                            if (opts.length() > 0) {
                                val res = RisukoBridge.call(
                                    "change_task_option",
                                    JSONObject().put("gid", task.gid).put("options", opts),
                                )
                                if (res.isFailure) {
                                    saveBusy = false
                                    errorMsg = res.exceptionOrNull()?.message ?: "Failed to update task options"
                                    return@launch
                                }
                            }
                            val patch = JSONObject()
                            val trimmedOut = outName.trim()
                            val trimmedDir = dir.trim()
                            if (!isTorrent && trimmedOut.isNotEmpty() && trimmedOut != task.name) {
                                patch.put("out", trimmedOut)
                            }
                            if (trimmedDir.isNotEmpty() && trimmedDir != task.dir) {
                                patch.put("dir", trimmedDir)
                            }
                            if (patch.length() > 0) {
                                val res = RisukoBridge.call(
                                    "update_task",
                                    JSONObject().put("gid", task.gid).put("patch", patch),
                                )
                                if (res.isFailure) {
                                    saveBusy = false
                                    errorMsg = res.exceptionOrNull()?.message ?: "Failed to update task"
                                    return@launch
                                }
                            }
                            val mins = delayMins.trim().toLongOrNull()?.takeIf { it > 0L }
                            if (mins != null) {
                                val targetSecs = System.currentTimeMillis() / 1000L + mins * 60L
                                val res = RisukoBridge.call(
                                    "set_task_schedule",
                                    JSONObject().put("gid", task.gid).put("startAt", targetSecs),
                                )
                                if (res.isFailure) {
                                    saveBusy = false
                                    errorMsg = res.exceptionOrNull()?.message ?: "Failed to schedule task"
                                    return@launch
                                }
                            }
                            saveBusy = false
                            onSaved(mins != null)
                        }
                    },
                ) { Text(state.t("task.edit-confirm", "Save")) }
            }
        }
    }
}
