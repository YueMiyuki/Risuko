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
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.bridge.TaskItemModel
import kotlinx.coroutines.launch
import org.json.JSONObject

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun EditTaskSheet(
    task: TaskItemModel,
    state: RisukoUiState,
    onDismiss: () -> Unit,
    onSaved: () -> Unit,
) {
    val scope = rememberCoroutineScope()
    var outName by remember { mutableStateOf(task.name) }
    var dir by remember { mutableStateOf(task.dir) }
    var dlLimit by remember { mutableStateOf("") }
    var ulLimit by remember { mutableStateOf("") }
    var delayMins by remember { mutableStateOf("") }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 16.dp)
                .padding(bottom = 28.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(state.t("task.edit-dialog-title", "Edit task"), style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(value = outName, onValueChange = { outName = it }, label = { Text(state.t("task.task-out", "File name")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = dir, onValueChange = { dir = it }, label = { Text(state.t("task.task-dir", "Save to")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = dlLimit, onValueChange = { dlLimit = it }, label = { Text(state.t("preferences.transfer-speed-download", "Download limit")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = ulLimit, onValueChange = { ulLimit = it }, label = { Text(state.t("preferences.transfer-speed-upload", "Upload limit")) }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = delayMins, onValueChange = { delayMins = it }, label = { Text(state.t("app.mobile.delay-start-minutes", "Delay start (minutes)")) }, singleLine = true, modifier = Modifier.fillMaxWidth())

            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TextButton(onClick = onDismiss) { Text(state.t("app.cancel", "Cancel")) }
                Button(onClick = {
                    scope.launch {
                        val opts = JSONObject()
                        if (dlLimit.isNotBlank()) opts.put("max-download-limit", dlLimit.trim())
                        if (ulLimit.isNotBlank()) opts.put("max-upload-limit", ulLimit.trim())
                        if (opts.length() > 0) {
                            RisukoBridge.call("change_task_option", JSONObject().put("gid", task.gid).put("options", opts))
                        }
                        val patch = JSONObject()
                        if (outName.isNotBlank()) patch.put("out", outName.trim())
                        if (dir.isNotBlank()) patch.put("dir", dir.trim())
                        if (patch.length() > 0) {
                            RisukoBridge.call("update_task", JSONObject().put("gid", task.gid).put("patch", patch))
                        }
                        val mins = delayMins.trim().toLongOrNull()
                        if (mins != null && mins > 0L) {
                            val targetMs = System.currentTimeMillis() + mins * 60_000L
                            RisukoBridge.call("set_task_schedule", JSONObject().put("gid", task.gid).put("startAt", targetMs))
                        }
                        onSaved()
                    }
                }) { Text(state.t("task.edit-confirm", "Save")) }
            }
        }
    }
}
