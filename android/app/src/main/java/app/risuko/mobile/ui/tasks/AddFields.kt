package app.risuko.mobile.ui.tasks

import androidx.compose.animation.AnimatedVisibility
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.AddOptions
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.bridge.TorrentContentFile
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import java.io.File

@Composable
internal fun ChosenFiles(paths: List<String>, texts: Texts, onRemove: (String) -> Unit) {
    if (paths.isEmpty()) return
    Column {
        for (path in paths) {
            val name = File(path).name
            Row(
                modifier = Modifier.fillMaxWidth().heightIn(min = 48.dp),
                verticalAlignment = Alignment.CenterVertically,
            ) {
                Text(
                    texts.isolate(name),
                    style = MaterialTheme.typography.bodyMedium,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier.weight(1f),
                )
                IconButton(onClick = { onRemove(path) }) {
                    Icon(
                        RisukoIcons.Close,
                        contentDescription = texts.t("task.batch-remove-item", "Remove") + " " + name,
                    )
                }
            }
        }
    }
}

@Composable
internal fun MagnetFiles(
    files: List<TorrentContentFile>,
    picked: Set<Int>,
    texts: Texts,
    onPick: (Set<Int>) -> Unit,
) {
    Column {
        CheckRow(
            texts.tArgs(
                "task.torrent-preview-selected-count",
                "Selected files: {{count}} / {{total}}",
                "count" to picked.size,
                "total" to files.size,
            ),
            isChecked = picked.size == files.size,
            isMixed = picked.isNotEmpty() && picked.size < files.size,
            onChange = { all -> onPick(if (all) files.map { it.index }.toSet() else emptySet()) },
        )
        for (file in files.take(MAGNET_FILES_SHOWN)) {
            CheckRow(
                "${texts.isolate(file.path)} · ${texts.size(file.length)}",
                isChecked = file.index in picked,
                onChange = { onPick(if (it) picked + file.index else picked - file.index) },
            )
        }
        // The rest stays as the first box says; the task's own page lists them all
        if (files.size > MAGNET_FILES_SHOWN) {
            Text(
                texts.tArgs("task.bt-files-count", "{{count}} files", "count" to files.size),
                style = MaterialTheme.typography.bodySmall,
            )
        }
    }
}

private const val MAGNET_FILES_SHOWN = 100

@Composable
internal fun AdvancedOptions(
    isOpen: Boolean,
    onToggle: () -> Unit,
    options: AddOptions,
    onChange: (AddOptions) -> Unit,
    renamePattern: String,
    onRenamePattern: (String) -> Unit,
    texts: Texts,
) {
    TextButton(onClick = onToggle, modifier = Modifier.heightIn(min = 48.dp)) {
        Text(texts.t("task.show-advanced-options", "Advanced Options"))
        Icon(
            RisukoIcons.KeyboardArrowDown,
            contentDescription = null,
            modifier = Modifier.rotate(if (isOpen) 180f else 0f),
        )
    }
    AnimatedVisibility(visible = isOpen) {
        Column(verticalArrangement = Arrangement.spacedBy(Gap.Group)) {
            Field(options.out, { onChange(options.copy(out = it)) }, texts.t("task.task-out", "File name"))
            Field(
                renamePattern,
                onRenamePattern,
                texts.t("app.mobile.rename-pattern", "Batch rename pattern (e.g. ep_(01+1).mp4)"),
            )
            Field(
                options.split,
                { onChange(options.copy(split = it)) },
                texts.t("task.task-split", "Splits"),
                keyboard = KeyboardType.Number,
            )
            Field(
                options.userAgent,
                { onChange(options.copy(userAgent = it)) },
                texts.t("task.task-user-agent", "User-Agent"),
            )
            Field(options.referer, { onChange(options.copy(referer = it)) }, texts.t("task.task-referer", "Referer"))
            Field(options.cookie, { onChange(options.copy(cookie = it)) }, texts.t("task.task-cookie", "Cookie"))
            Field(
                options.authorization,
                { onChange(options.copy(authorization = it)) },
                texts.t("task.task-authorization", "Authorization"),
            )
            Field(
                options.proxy,
                { onChange(options.copy(proxy = it)) },
                texts.t("task.task-proxy", "Proxy"),
                keyboard = KeyboardType.Uri,
            )
        }
    }
}
