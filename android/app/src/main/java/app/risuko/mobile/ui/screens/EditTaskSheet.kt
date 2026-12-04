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
import app.risuko.mobile.bridge.TaskItemModel
import kotlinx.coroutines.launch
import org.json.JSONObject

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun EditTaskSheet(
    task: TaskItemModel,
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
            Text("Edit Task & Schedule", style = MaterialTheme.typography.titleLarge)
            OutlinedTextField(value = outName, onValueChange = { outName = it }, label = { Text("Filename") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = dir, onValueChange = { dir = it }, label = { Text("Directory") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = dlLimit, onValueChange = { dlLimit = it }, label = { Text("Max Download (bytes/s)") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = ulLimit, onValueChange = { ulLimit = it }, label = { Text("Max Upload (bytes/s)") }, singleLine = true, modifier = Modifier.fillMaxWidth())
            OutlinedTextField(value = delayMins, onValueChange = { delayMins = it }, label = { Text("Delay start (minutes)") }, singleLine = true, modifier = Modifier.fillMaxWidth())

            Row(modifier = Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.End) {
                TextButton(onClick = onDismiss) { Text("Cancel") }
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
                }) { Text("Save") }
            }
        }
    }
}
