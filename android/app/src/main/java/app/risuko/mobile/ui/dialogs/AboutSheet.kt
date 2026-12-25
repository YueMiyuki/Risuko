package app.risuko.mobile.ui.dialogs

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Row
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Modifier
import app.risuko.mobile.BuildConfig
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Sheet

@Composable
fun AboutSheet(texts: Texts, onOpenUrl: (String) -> Unit, onDismiss: () -> Unit) {
    Sheet("Risuko", onDismiss) {
        Text(
            texts.isolate("v${BuildConfig.VERSION_NAME}"),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
        )
        Text(texts.t("about.tagline"), style = MaterialTheme.typography.bodyMedium)
        Row(horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
            BusyButton(
                "GitHub",
                onClick = { onOpenUrl("https://github.com/YueMiyuki/Risuko") },
                modifier = Modifier.weight(1f),
                isTonal = true,
            )
            BusyButton(
                texts.t("app.mobile.website"),
                onClick = { onOpenUrl("https://risuko.app") },
                modifier = Modifier.weight(1f),
                isTonal = true,
            )
        }
    }
}
