package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.Button
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import app.risuko.mobile.bridge.RisukoUiState
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun MissedSchedulesSheet(
    state: RisukoUiState,
    gids: List<String>,
    onStartAll: () -> Unit,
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
                text = state.t("task.missed-schedule-title", "Missed scheduled downloads"),
                style = MaterialTheme.typography.titleLarge,
            )
            Text(
                text = "${state.t("task.missed-schedule-hint", "These downloads were due while the app was closed.")} (${gids.size})",
                style = MaterialTheme.typography.bodyMedium,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
            Row(
                modifier = Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                OutlinedButton(onClick = onDismiss, modifier = Modifier.weight(1f)) {
                    Text(state.t("task.missed-schedule-dismiss", "Dismiss"))
                }
                Button(onClick = onStartAll, modifier = Modifier.weight(1f)) {
                    Text(state.t("task.missed-schedule-start-all", "Start all"))
                }
            }
            Spacer(Modifier.height(Gap.Section))
        }
    }
}
