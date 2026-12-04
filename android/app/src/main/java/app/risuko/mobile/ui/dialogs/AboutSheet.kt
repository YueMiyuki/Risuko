package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import app.risuko.mobile.BuildConfig

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AboutSheet(
    onOpenUrl: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = 20.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(10.dp),
        ) {
            Text(
                text = "Risuko",
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.Bold,
            )
            Text(
                text = "Version ${BuildConfig.VERSION_NAME} (Native Rust + Material 3)",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Text(
                text = "Cross-platform multi-protocol download manager powered by the unified Rust risuko-engine and Jetpack Compose.",
                style = MaterialTheme.typography.bodyMedium,
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
            ) {
                OutlinedButton(
                    onClick = { onOpenUrl("https://github.com/risuko-app/Risuko") },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("GitHub")
                }
                OutlinedButton(
                    onClick = { onOpenUrl("https://risuko.app") },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("Website")
                }
            }
            Spacer(Modifier.height(16.dp))
        }
    }
}
