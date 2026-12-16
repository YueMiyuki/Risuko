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
import app.risuko.mobile.BuildConfig
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun AboutSheet(
    state: RisukoUiState,
    onOpenUrl: (String) -> Unit,
    onDismiss: () -> Unit,
) {
    ModalBottomSheet(onDismissRequest = onDismiss) {
        Column(
            modifier = Modifier
                .fillMaxWidth()
                .padding(horizontal = Inset.Dialog, vertical = Gap.Group),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            Text(
                text = "Risuko",
                style = MaterialTheme.typography.headlineSmall,
                fontWeight = FontWeight.Bold,
            )
            Text(
                text = "v${BuildConfig.VERSION_NAME}",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Text(
                text = state.t("about.tagline", "A full-featured download manager"),
                style = MaterialTheme.typography.bodyMedium,
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                OutlinedButton(
                    onClick = { onOpenUrl("https://github.com/YueMiyuki/Risuko") },
                    modifier = Modifier.weight(1f),
                ) {
                    Text("GitHub")
                }
                OutlinedButton(
                    onClick = { onOpenUrl("https://risuko.app") },
                    modifier = Modifier.weight(1f),
                ) {
                    Text(state.t("app.mobile.website", "Website"))
                }
            }
            Spacer(Modifier.height(Gap.Section))
        }
    }
}
