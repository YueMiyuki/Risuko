package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.CoreEvent
import app.risuko.mobile.bridge.Repository
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.tasks.BusyButton
import app.risuko.mobile.ui.tasks.CheckRow
import app.risuko.mobile.ui.tasks.Field
import app.risuko.mobile.ui.tasks.TaskSheet

@Composable
fun CloudflareChallengeSheet(
    texts: Texts,
    challenge: CoreEvent.CloudflareChallenge,
    onOpenUrl: (String) -> Unit,
    onRetry: (cookieHeader: String, userAgent: String, persist: Boolean, onDone: (Boolean) -> Unit) -> Unit,
    onSkipHost: () -> Unit,
    onDismiss: () -> Unit,
) {
    var cookie by remember(challenge.gid) { mutableStateOf("") }
    var userAgent by remember(challenge.gid) { mutableStateOf("") }
    var isPersisted by remember(challenge.gid) { mutableStateOf(true) }
    var isSubmitting by remember(challenge.gid) { mutableStateOf(false) }
    var error by remember(challenge.gid) { mutableStateOf<String?>(null) }

    TaskSheet(
        title = texts.t("task.task-cloudflare-title", "Cloudflare protection blocked the download"),
        onDismiss = onDismiss,
        error = error?.let(texts::isolate),
        actions = {
            TextButton(onClick = onDismiss) { Text(texts.t("app.cancel", "Cancel")) }
            BusyButton(
                texts.t("task.task-cloudflare-retry", "I've solved it, retry"),
                isBusy = isSubmitting,
                enabled = cookie.isNotBlank(),
                onClick = {
                    isSubmitting = true
                    error = null
                    onRetry(cookie, userAgent, isPersisted) { isAccepted ->
                        isSubmitting = false
                        // The window's snackbar is behind the sheet and soon empties
                        error = if (isAccepted) null else Repository.message.value
                        if (isAccepted) onDismiss()
                    }
                },
            )
        },
    ) {
        Text(
            texts.isolate(challenge.host.ifBlank { challenge.name }),
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        if (challenge.wasRetried) {
            Text(
                texts.t(
                    "task.task-cloudflare-rejected",
                    "Cloudflare refused these cookies. Solve the check again and paste the new ones.",
                ),
                color = MaterialTheme.colorScheme.error,
            )
        }
        if (challenge.url.isNotBlank()) {
            OutlinedButton(
                onClick = { onOpenUrl(challenge.url) },
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
            ) { Text(texts.t("task.task-cloudflare-open-browser", "Open in browser")) }
        }
        Field(cookie, { cookie = it }, texts.t("task.task-cookie", "Cookie"), lines = 2..4)
        Field(userAgent, { userAgent = it }, texts.t("task.task-user-agent", "User-Agent"))
        CheckRow(texts.t("task.task-cloudflare-persist", "Save cookies for this domain"), isPersisted, {
            isPersisted = it
        })
        if (challenge.host.isNotBlank()) {
            TextButton(onClick = onSkipHost) {
                Text(texts.t("task.task-cloudflare-skip", "Don't ask again for this domain"))
            }
        }
    }
}
