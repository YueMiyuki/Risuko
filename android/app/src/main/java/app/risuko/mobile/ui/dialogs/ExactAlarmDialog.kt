package app.risuko.mobile.ui.dialogs

import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.TextButton

@Composable
fun ExactAlarmDialog(
    texts: Texts,
    onOpenSettings: () -> Unit,
    onDismiss: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(texts.t("app.mobile.exact-alarm-title")) },
        text = {
            Text(
                texts.t(
                    "app.mobile.exact-alarm-body",
                    "While the device sleeps, a scheduled download can start late or be missed. Turn on \"Alarms & reminders\" for Risuko to start it on time.",
                ),
            )
        },
        confirmButton = {
            BusyButton(texts.t("app.mobile.exact-alarm-open"), onOpenSettings)
        },
        dismissButton = {
            TextButton(onClick = onDismiss) {
                Text(texts.t("app.mobile.exact-alarm-later"))
            }
        },
    )
}
