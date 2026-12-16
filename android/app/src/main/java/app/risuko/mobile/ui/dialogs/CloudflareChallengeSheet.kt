package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import app.risuko.mobile.bridge.CloudflareChallengeModel
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun CloudflareChallengeSheet(
    state: RisukoUiState,
    challenge: CloudflareChallengeModel,
    onOpenUrl: (String) -> Unit,
    onRetry: (cookieHeader: String, userAgent: String, persist: Boolean, onDone: (Boolean) -> Unit) -> Unit,
    onSkipHost: () -> Unit,
    onDismiss: () -> Unit,
) {
    var cookieInput by remember(challenge.gid) { mutableStateOf("") }
    var userAgentInput by remember(challenge.gid) { mutableStateOf("") }
    var persistCookies by remember(challenge.gid) { mutableStateOf(true) }
    var submitting by remember(challenge.gid) { mutableStateOf(false) }

    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = Inset.Dialog, vertical = Gap.Group),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            Text(
                text = state.t("task.cloudflare-title", "Site Verification Required"),
                style = MaterialTheme.typography.titleLarge,
            )
            Text(
                text = if (challenge.host.isNotBlank()) {
                    state.tArgs(
                        "task.cloudflare-desc",
                        "{{host}} requires verification before this file can be downloaded.",
                        "host" to challenge.host,
                    )
                } else {
                    challenge.taskName
                },
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            if (challenge.retried) {
                Text(
                    text = state.t(
                        "task.cloudflare-retried-hint",
                        "Previous cookies were rejected. Please solve the challenge again and paste updated cookies.",
                    ),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
            if (challenge.url.isNotBlank()) {
                OutlinedButton(
                    onClick = { onOpenUrl(challenge.url) },
                    modifier = Modifier.fillMaxWidth(),
                ) {
                    Text(state.t("task.cloudflare-open-in-browser", "Open in browser"))
                }
            }
            OutlinedTextField(
                value = cookieInput,
                onValueChange = { cookieInput = it },
                label = { Text(state.t("task.cloudflare-cookie-label", "Cookie header")) },
                minLines = 2,
                maxLines = 4,
                modifier = Modifier.fillMaxWidth(),
            )
            OutlinedTextField(
                value = userAgentInput,
                onValueChange = { userAgentInput = it },
                label = { Text(state.t("task.task-user-agent", "User-Agent")) },
                singleLine = true,
                modifier = Modifier.fillMaxWidth(),
            )
            Row(
                verticalAlignment = Alignment.CenterVertically,
                modifier = Modifier.fillMaxWidth(),
            ) {
                Checkbox(
                    checked = persistCookies,
                    onCheckedChange = { persistCookies = it },
                )
                Text(
                    text = state.t("task.cloudflare-persist", "Save cookies for this domain"),
                    style = MaterialTheme.typography.bodySmall,
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                if (challenge.host.isNotBlank()) {
                    TextButton(onClick = onSkipHost) {
                        Text(state.t("task.cloudflare-skip-host", "Skip host"))
                    }
                }
                Spacer(Modifier.weight(1f))
                OutlinedButton(onClick = onDismiss) {
                    Text(state.t("app.cancel", "Cancel"))
                }
                Button(
                    enabled = !submitting && cookieInput.isNotBlank(),
                    onClick = {
                        submitting = true
                        onRetry(cookieInput, userAgentInput, persistCookies) { ok ->
                            submitting = false
                            if (ok) onDismiss()
                        }
                    },
                ) {
                    Text(state.t("task.cloudflare-retry", "Retry"))
                }
            }
            Spacer(Modifier.height(Gap.Section))
        }
    }
}
