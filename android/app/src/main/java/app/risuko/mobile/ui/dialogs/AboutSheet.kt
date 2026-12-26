package app.risuko.mobile.ui.dialogs

import android.os.Build
import androidx.compose.foundation.Image
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.asImageBitmap
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.core.graphics.drawable.toBitmap
import app.risuko.mobile.BuildConfig
import app.risuko.mobile.bridge.Api
import app.risuko.mobile.bridge.EngineInfo
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.tasks.copyText
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Panel
import app.risuko.mobile.ui.theme.RowItem
import app.risuko.mobile.ui.theme.Sheet
import app.risuko.mobile.ui.theme.groupShape
import app.risuko.mobile.ui.theme.rememberTick

private const val SOURCE = "https://github.com/YueMiyuki/Risuko"
private const val VERSION = "v${BuildConfig.VERSION_NAME}"
private val IconSize = 88.dp

@Composable
fun AboutSheet(texts: Texts, onOpenUrl: (String) -> Unit, onDismiss: () -> Unit) {
    val engine by produceState<EngineInfo?>(null) { value = Api.engineInfo().getOrNull() }
    Sheet("", onDismiss) {
        Column(verticalArrangement = Arrangement.spacedBy(Gap.Region)) {
            Identity(texts)
            Facts(texts, engine)
            Links(texts, onOpenUrl)
        }
    }
}

@Composable
private fun Identity(texts: Texts) {
    val context = LocalContext.current
    val pixels = with(LocalDensity.current) { IconSize.roundToPx() }
    val icon = remember(pixels) {
        context.applicationInfo.loadIcon(context.packageManager).toBitmap(pixels, pixels).asImageBitmap()
    }
    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(Gap.Bound),
    ) {
        Image(icon, contentDescription = null, Modifier.padding(bottom = Gap.Peer).size(IconSize))
        Text("Risuko", style = MaterialTheme.typography.headlineSmall)
        Text(texts.isolate(VERSION), style = MaterialTheme.typography.bodyLarge)
        Text(
            texts.t("about.tagline"),
            style = MaterialTheme.typography.bodyMedium,
            color = MaterialTheme.colorScheme.onSurfaceVariant,
            textAlign = TextAlign.Center,
        )
    }
}

@Composable
private fun Facts(texts: Texts, engine: EngineInfo?) {
    val context = LocalContext.current
    val tick = rememberTick()
    var isCopied by remember { mutableStateOf(false) }
    val system = "Android ${Build.VERSION.RELEASE} ${Build.SUPPORTED_ABIS.first()}"
    val version = engine?.version.orEmpty()
    val facts = listOf(
        "about.engine-version" to version,
        "health.categories.system" to system,
        "about.protocols" to engine?.protocols.orEmpty().joinToString(),
    )
    Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
        for ((at, fact) in facts.withIndex()) {
            Panel(shape = groupShape(at == 0, at == facts.lastIndex)) {
                RowItem(texts.t(fact.first), hint = texts.isolate(fact.second))
            }
        }
        TextButton(
            onClick = {
                context.copyText("Risuko $VERSION\nEngine $version\n$system")
                tick()
                isCopied = true
            },
        ) {
            Icon(RisukoIcons.ContentCopy, contentDescription = null, Modifier.padding(end = Gap.Peer).size(18.dp))
            Text(texts.t(if (isCopied) "about.copied" else "about.copy-info"))
        }
    }
}

@Composable
private fun Links(texts: Texts, onOpenUrl: (String) -> Unit) {
    val links = listOf(
        texts.t("app.mobile.website") to "https://risuko.app",
        "GitHub" to SOURCE,
        texts.t("about.release") to "$SOURCE/releases",
        texts.t("about.support") to "$SOURCE/issues",
        texts.t("about.license") to "$SOURCE/blob/main/LICENSE",
    )
    Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
        for ((at, link) in links.withIndex()) {
            Panel(shape = groupShape(at == 0, at == links.lastIndex)) {
                RowItem(link.first, onClick = { onOpenUrl(link.second) })
            }
        }
    }
}
