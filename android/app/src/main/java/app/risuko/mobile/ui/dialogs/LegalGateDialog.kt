package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.ui.theme.Gap

@Composable
fun LegalGateDialog(
    state: RisukoUiState,
    onOpenExternalUrl: (String) -> Unit,
    onAccept: () -> Unit,
    onDecline: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = {},
        title = { Text(state.t("app.legal-title", "Welcome to Risuko")) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                Text(
                    text = state.t(
                        "app.legal-body",
                        "Before you get started, please review our Terms of Service and Privacy Policy.",
                    ),
                    style = MaterialTheme.typography.bodyMedium,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    TextButton(onClick = { onOpenExternalUrl("https://risuko.app/legal/terms") }) {
                        Text(state.t("app.legal-terms", "Terms of Service"))
                    }
                    TextButton(onClick = { onOpenExternalUrl("https://risuko.app/legal/privacy") }) {
                        Text(state.t("app.legal-privacy", "Privacy Policy"))
                    }
                }
                Text(
                    text = state.t("app.legal-agree-note", "By continuing, you agree to both."),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Button(onClick = onAccept) {
                Text(state.t("app.legal-agree", "I Agree & Continue"))
            }
        },
        dismissButton = {
            TextButton(onClick = onDecline) {
                Text(state.t("app.quit", "Quit Risuko"))
            }
        },
    )
}
