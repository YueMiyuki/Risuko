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
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.TasksState
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.launch

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun EditTaskSheet(
    task: TaskView,
    texts: Texts,
    tasks: TasksState,
    onDismiss: () -> Unit,
    onSaved: (scheduled: Boolean) -> Unit,
) {
    val scope = rememberCoroutineScope()
    val isTorrent = task.protocol == "BT" || task.protocol == "Magnet"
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
            Text(texts.t("task.edit-dialog-title", "Edit task"), style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(
                value = outName,
                onValueChange = { outName = it },
                enabled = !isTorrent && !saveBusy,
                label = { Text(texts.t("task.task-out", "File name")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = dir,
                onValueChange = { dir = it },
                enabled = !saveBusy,
                label = { Text(texts.t("task.task-dir", "Save to")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = dlLimit,
                onValueChange = { dlLimit = it },
                enabled = !saveBusy,
                label = { Text(texts.t("preferences.transfer-speed-download", "Download limit")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = ulLimit,
                onValueChange = { ulLimit = it },
                enabled = !saveBusy,
                label = { Text(texts.t("preferences.transfer-speed-upload", "Upload limit")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = delayMins,
                onValueChange = { delayMins = it },
                enabled = !saveBusy,
                label = { Text(texts.t("app.mobile.delay-start-minutes", "Delay start (minutes)")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )

            errorMsg?.let {
                Text(texts.isolate(it), color = MaterialTheme.colorScheme.error, style = MaterialTheme.typography.bodySmall)
            }

            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TextButton(onClick = onDismiss, enabled = !saveBusy) { Text(texts.t("app.cancel", "Cancel")) }
                Button(
                    enabled = !saveBusy,
                    onClick = {
                        saveBusy = true
                        errorMsg = null
                        scope.launch {
                            val options = mapOf("max-download-limit" to dlLimit, "max-upload-limit" to ulLimit)
                            val saved = tasks.edit(
                                task,
                                name = if (isTorrent) task.name else outName,
                                dir = dir,
                                options = options,
                                delayMinutes = delayMins.trim().toLongOrNull(),
                            )
                            saveBusy = false
                            saved.onSuccess(onSaved).onFailure { errorMsg = it.message }
                        }
                    },
                ) { Text(texts.t("task.edit-confirm", "Save")) }
            }
        }
    }
}
