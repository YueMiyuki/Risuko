package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Button
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.unit.dp

@Composable
fun LegalGateDialog(
    onAccept: () -> Unit,
    onDecline: () -> Unit,
) {
    AlertDialog(
        onDismissRequest = {},
        title = { Text("Terms of Use & Legal Notice") },
        text = {
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                Text(
                    text = "Risuko is a neutral multi-protocol download manager. You are solely responsible for ensuring that every file you download, share, or distribute complies with applicable laws and intellectual property rights in your jurisdiction.",
                    style = MaterialTheme.typography.bodyMedium,
                )
                Text(
                    text = "By continuing, you acknowledge and accept these terms.",
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.onSurfaceVariant,
                )
            }
        },
        confirmButton = {
            Button(onClick = onAccept) {
                Text("Accept & Continue")
            }
        },
        dismissButton = {
            TextButton(onClick = onDecline) {
                Text("Exit")
            }
        },
    )
}
