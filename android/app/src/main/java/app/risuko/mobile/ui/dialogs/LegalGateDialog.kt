package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.wordsAtStart

@Composable
fun LegalGateDialog(
    texts: Texts,
    onOpenExternalUrl: (String) -> Unit,
    onAccept: () -> Unit,
    onDecline: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = {},
        title = { Text(texts.t("app.legal-title")) },
        text = {
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                Text(
                    text = texts.t("app.legal-body"),
                    style = MaterialTheme.typography.bodyMedium,
                )
                Row(Modifier.wordsAtStart(), horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    TextButton(onClick = { onOpenExternalUrl("https://risuko.app/legal/terms") }) {
                        Text(texts.t("app.legal-terms"))
                    }
                    TextButton(onClick = { onOpenExternalUrl("https://risuko.app/legal/privacy") }) {
                        Text(texts.t("app.legal-privacy"))
                    }
                }
                Text(
                    text = texts.t("app.legal-agree-note"),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Button(onClick = onAccept) {
                Text(texts.t("app.legal-agree"))
            }
        },
        dismissButton = {
            TextButton(onClick = onDecline) {
                Text(texts.t("app.quit"))
            }
        },
    )
}
