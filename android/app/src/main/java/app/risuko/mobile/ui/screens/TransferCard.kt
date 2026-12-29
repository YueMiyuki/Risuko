package app.risuko.mobile.ui.screens

import androidx.compose.animation.animateContentSize
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.IntrinsicSize
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.geometry.Size
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import app.risuko.mobile.bridge.QrMatrix
import app.risuko.mobile.bridge.ShareStatus
import app.risuko.mobile.bridge.ShareTransfer
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.ProgressBar
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.LocalAccents
import app.risuko.mobile.ui.theme.Panel

internal fun shareCardTitle(texts: Texts, firstName: String, fileCount: Int): String =
    texts.isolate(firstName) + if (fileCount > 1) " ${texts.isolate("(+${fileCount - 1})")}" else ""

private fun statusLine(texts: Texts, transfer: ShareTransfer): String {
    val path = transfer.path.takeIf { it in setOf("direct", "relay", "mixed") }
    val parts = listOfNotNull(
        texts.t("share.status-${transfer.status.name.lowercase()}"),
        path?.let { texts.t("share.path-$it-short") },
        texts.speed(transfer.speed).takeIf { transfer.status == ShareStatus.Transferring && transfer.speed > 0 },
    )
    return parts.joinToString(" · ")
}

@Composable
internal fun TransferCard(
    texts: Texts,
    transfer: ShareTransfer,
    qr: QrMatrix?,
    onCopy: (String) -> Unit,
    onCancel: () -> Unit,
    onRemove: () -> Unit,
) {
    val isLive = transfer.status.isLive
    val name = transfer.firstFile
        ?: texts.t(if (transfer.isSend) "share.send-title" else "share.receive-title")
    Panel(Modifier.animateContentSize()) {
        Row(
            Modifier.padding(start = Inset.Card, top = Inset.Control, end = Inset.Chip, bottom = Inset.Control),
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                Text(
                    shareCardTitle(texts, name, transfer.fileCount),
                    style = MaterialTheme.typography.titleMedium,
                    maxLines = 1,
                    overflow = TextOverflow.Ellipsis,
                )
                Text(
                    statusLine(texts, transfer),
                    style = MaterialTheme.typography.bodyMedium,
                    color = when (transfer.status) {
                        ShareStatus.Error -> MaterialTheme.colorScheme.error
                        ShareStatus.Completed -> LocalAccents.current.success
                        else -> MaterialTheme.colorScheme.onSurfaceVariant
                    },
                )
            }
            IconButton(onClick = if (isLive) onCancel else onRemove) {
                Icon(
                    if (isLive) RisukoIcons.Close else RisukoIcons.Delete,
                    contentDescription = texts.t(if (isLive) "share.cancel" else "share.remove"),
                )
            }
        }
        Column(
            Modifier.fillMaxWidth().padding(start = Inset.Card, end = Inset.Card, bottom = Inset.Card),
            verticalArrangement = Arrangement.spacedBy(Gap.Group),
        ) {
            val code = transfer.deviceCode
            if (transfer.isSend && isLive && code != null) Invitation(texts, code, transfer.url, qr, onCopy)
            TransferProgress(texts, transfer)
            transfer.error?.let {
                Text(
                    texts.isolate(it),
                    style = MaterialTheme.typography.bodySmall,
                    color = MaterialTheme.colorScheme.error,
                )
            }
        }
    }
}

@Composable
private fun Invitation(texts: Texts, code: String, url: String?, qr: QrMatrix?, onCopy: (String) -> Unit) {
    Column(
        Modifier.fillMaxWidth(),
        horizontalAlignment = Alignment.CenterHorizontally,
        verticalArrangement = Arrangement.spacedBy(Gap.Group),
    ) {
        if (qr != null) QrCode(qr, texts.t("share.qr-hint"), Modifier.padding(top = Gap.Peer))
        Text(
            texts.isolate(code),
            style = MaterialTheme.typography.headlineMedium,
            fontFamily = FontFamily.Monospace,
            letterSpacing = 4.sp,
            textAlign = TextAlign.Center,
        )
        Row(Modifier.height(IntrinsicSize.Min), horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
            BusyButton(
                texts.t("share.copy-code"),
                onClick = { onCopy(code) },
                modifier = Modifier.weight(1f).fillMaxHeight(),
                icon = RisukoIcons.ContentCopy,
            )
            if (url != null) {
                BusyButton(
                    texts.t("share.copy-url"),
                    onClick = { onCopy(url) },
                    modifier = Modifier.weight(1f).fillMaxHeight(),
                    isTonal = true,
                    icon = RisukoIcons.ContentCopy,
                )
            }
        }
    }
}

// Black on white in every theme, so that cameras can read it
@Composable
private fun QrCode(qr: QrMatrix, label: String, modifier: Modifier = Modifier) {
    Canvas(
        modifier
            .size(184.dp)
            .clip(MaterialTheme.shapes.medium)
            .background(Color.White)
            .padding(Inset.Well)
            .semantics { contentDescription = label },
    ) {
        val cell = size.width / qr.width
        for (y in 0 until qr.width) {
            for (x in 0 until qr.width) {
                if (qr.modules[y * qr.width + x]) {
                    drawRect(Color.Black, Offset(x * cell, y * cell), Size(cell + 0.5f, cell + 0.5f))
                }
            }
        }
    }
}

@Composable
private fun TransferProgress(texts: Texts, transfer: ShareTransfer) {
    val isStarting = transfer.status == ShareStatus.Preparing || transfer.status == ShareStatus.Connecting
    if (transfer.total <= 0 && !isStarting) return
    Column(verticalArrangement = Arrangement.spacedBy(Gap.Peer)) {
        val fraction = (transfer.transferred.toDouble() / transfer.total.coerceAtLeast(1)).toFloat().coerceIn(0f, 1f)
        if (isStarting && transfer.transferred == 0L) {
            LinearProgressIndicator(Modifier.fillMaxWidth())
        } else {
            ProgressBar({ fraction }, Modifier.fillMaxWidth())
        }
        if (transfer.total > 0) {
            Text(
                "${(fraction * 100).toInt()}% · ${texts.sizeOf(transfer.transferred, transfer.total)}",
                style = MaterialTheme.typography.bodySmall,
                color = MaterialTheme.colorScheme.onSurfaceVariant,
            )
        }
    }
}
