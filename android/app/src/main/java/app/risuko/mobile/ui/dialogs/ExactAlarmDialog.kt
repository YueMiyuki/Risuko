package app.risuko.mobile.ui.dialogs

import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import app.risuko.mobile.bridge.RisukoUiState

@Composable
fun ExactAlarmDialog(
    state: RisukoUiState,
    onOpenSettings: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(state.t("app.mobile.exact-alarm-title", "Start downloads on time?")) },
        text = {
            Text(
                state.t(
                    "app.mobile.exact-alarm-body",
                    "While the device sleeps, a scheduled download can start late or be missed. Turn on \"Alarms & reminders\" for Risuko to start it on time.",
                ),
            )
        },
        confirmButton = {
            Button(onClick = onOpenSettings) {
                Text(state.t("app.mobile.exact-alarm-open", "Open settings"))
            }
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text(state.t("app.mobile.exact-alarm-later", "Not now"))
            }
        },
    )
}
