package app.risuko.mobile.ui.dialogs

import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import app.risuko.mobile.bridge.MissedTask
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.tasks.BusyButton
import app.risuko.mobile.ui.tasks.TaskSheet
import app.risuko.mobile.ui.tasks.startTime

@Composable
fun MissedSchedulesSheet(
    texts: Texts,
    tasks: List<MissedTask>,
    onStartAll: () -> Unit,
    onDismiss: () -> Unit,
) {
    val context = LocalContext.current
    val haptics = LocalHapticFeedback.current
    TaskSheet(
        title = texts.t("task.missed-schedule-title", "Missed scheduled downloads"),
        onDismiss = onDismiss,
        actions = {
            TextButton(onClick = onDismiss) { Text(texts.t("task.missed-schedule-dismiss", "Dismiss")) }
            BusyButton(texts.t("task.missed-schedule-start-all", "Start all"), onClick = {
                haptics.performHapticFeedback(HapticFeedbackType.Confirm)
                onStartAll()
            })
        },
    ) {
        for (task in tasks) {
            Text(
                "${texts.isolate(task.name)} · ${texts.isolate(startTime(context, texts.locale, task.startAt))}",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}
