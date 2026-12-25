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
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.Gap

@Composable
fun LegalGateDialog(
    texts: Texts,
    onOpenExternalUrl: (String) -> Unit,
    onAccept: () -> Unit,
    onDecline: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = {},
        title = { Text(texts.t("app.legal-title", "Welcome to Risuko")) },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                Text(
                    text = texts.t(
                        "app.legal-body",
                        "Before you get started, please review our Terms of Service and Privacy Policy.",
                    ),
                    style = MaterialTheme.typography.bodyMedium,
                )
                Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    TextButton(onClick = { onOpenExternalUrl("https://risuko.app/legal/terms") }) {
                        Text(texts.t("app.legal-terms", "Terms of Service"))
                    }
                    TextButton(onClick = { onOpenExternalUrl("https://risuko.app/legal/privacy") }) {
                        Text(texts.t("app.legal-privacy", "Privacy Policy"))
                    }
                }
                Text(
                    text = texts.t("app.legal-agree-note", "By continuing, you agree to both."),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Button(onClick = onAccept) {
                Text(texts.t("app.legal-agree", "I Agree & Continue"))
            }
        },
        dismissButton = {
            TextButton(onClick = onDecline) {
                Text(texts.t("app.quit", "Quit Risuko"))
            }
        },
    )
}
