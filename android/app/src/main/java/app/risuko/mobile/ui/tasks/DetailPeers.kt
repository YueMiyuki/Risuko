package app.risuko.mobile.ui.tasks

import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.items
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.DetailState
import app.risuko.mobile.bridge.Peer
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import kotlinx.coroutines.launch

@Composable
internal fun PeersTab(peers: List<Peer>, texts: Texts) {
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(Inset.Page),
        verticalArrangement = Arrangement.spacedBy(Gap.Group),
    ) {
        if (peers.isEmpty()) {
            item { Quiet(texts.t("task.no-peers")) }
        }
        // One address can be connected twice, so it is no key
        items(peers) { peer ->
            Row(
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                horizontalArrangement = Arrangement.spacedBy(Gap.Group),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Column(modifier = Modifier.weight(1f)) {
                    Text(texts.isolate("${peer.ip}:${peer.port}"), style = MaterialTheme.typography.bodyMedium)
                    Quiet(
                        listOfNotNull(
                            peer.client.takeIf { it.isNotBlank() }?.let(texts::isolate),
                            texts.isolate("${peer.percent}%"),
                        ).joinToString(" · "),
                    )
                }
                Text(
                    "↓ ${texts.speed(peer.downloadSpeed)}\n↑ ${texts.speed(peer.uploadSpeed)}",
                    style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
                )
            }
        }
    }
}

@Composable
internal fun TrackersTab(trackers: List<String>, state: DetailState, texts: Texts, viewModel: RisukoViewModel) {
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    var input by remember { mutableStateOf("") }
    var isAdding by remember { mutableStateOf(false) }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(Inset.Page),
        verticalArrangement = Arrangement.spacedBy(Gap.Group),
    ) {
        item(key = "add") {
            Row(
                horizontalArrangement = Arrangement.spacedBy(Gap.Peer),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Field(
                    value = input,
                    onValueChange = { input = it },
                    label = texts.t("app.mobile.add-tracker-placeholder"),
                    keyboard = KeyboardType.Uri,
                    modifier = Modifier.weight(1f),
                )
                BusyButton(
                    texts.t("task.edit-mirror-add"),
                    modifier = Modifier.heightIn(min = 56.dp),
                    isBusy = isAdding,
                    enabled = input.isNotBlank(),
                    onClick = {
                        isAdding = true
                        scope.launch {
                            val added = state.addTracker(input)
                            isAdding = false
                            added.onSuccess {
                                input = ""
                                viewModel.showToast(texts.t("task.edit-success"))
                            }.onFailure { viewModel.showToast(it.message.orEmpty()) }
                        }
                    },
                )
            }
        }
        items(trackers) { tracker ->
            Text(
                texts.isolate(tracker),
                style = MaterialTheme.typography.bodySmall,
                modifier = Modifier.fillMaxWidth(),
            )
        }
    }
}

@Composable
private fun Quiet(text: String) {
    Text(text, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
}
