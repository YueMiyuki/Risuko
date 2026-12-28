package app.risuko.mobile.ui.tasks

import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.triStateToggleable
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.OutlinedButton
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TriStateCheckbox
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.semantics.LiveRegionMode
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.state.ToggleableState
import androidx.compose.ui.semantics.liveRegion
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.looseRow

private val TouchTarget = 48.dp

@Composable
internal fun Field(
    value: String,
    onValueChange: (String) -> Unit,
    label: String,
    modifier: Modifier = Modifier.fillMaxWidth(),
    enabled: Boolean = true,
    lines: IntRange = 1..1,
    keyboard: KeyboardType = KeyboardType.Text,
    hint: String? = null,
    trailing: (@Composable () -> Unit)? = null,
) {
    TextField(
        value = value,
        onValueChange = onValueChange,
        label = { Text(label) },
        supportingText = hint?.let { { Text(it) } },
        enabled = enabled,
        singleLine = lines.last == 1,
        minLines = lines.first,
        maxLines = lines.last,
        keyboardOptions = KeyboardOptions(keyboardType = keyboard),
        trailingIcon = trailing,
        shape = MaterialTheme.shapes.small,
        colors = TextFieldDefaults.colors(
            focusedIndicatorColor = Color.Transparent,
            unfocusedIndicatorColor = Color.Transparent,
            disabledIndicatorColor = Color.Transparent,
        ),
        modifier = modifier,
    )
}

@Composable
internal fun FolderField(
    value: String,
    onValueChange: (String) -> Unit,
    texts: Texts,
    onPickDirectory: ((String?) -> Unit) -> Unit,
) {
    Field(
        value = value,
        onValueChange = onValueChange,
        label = texts.t("task.task-dir"),
        // A folder that has no path on the device comes back as a content address
        hint = if (value.startsWith("content://")) {
            texts.t("app.mobile.folder-unmapped")
        } else {
            null
        },
        trailing = {
            IconButton(onClick = { onPickDirectory { picked -> if (!picked.isNullOrBlank()) onValueChange(picked) } }) {
                Icon(RisukoIcons.FolderOpen, contentDescription = texts.t("app.browse"))
            }
        },
    )
}

@Composable
internal fun BusyButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    isBusy: Boolean = false,
    enabled: Boolean = true,
    // A step on the way to the sheet's own action does not compete with it
    isSecondary: Boolean = false,
) {
    val content: @Composable RowScope.() -> Unit = {
        if (isBusy) {
            CircularProgressIndicator(
                modifier = Modifier.padding(end = Gap.Peer).size(16.dp),
                strokeWidth = 2.dp,
                color = LocalContentColor.current,
            )
        }
        Text(text)
    }
    val sized = modifier.heightIn(min = TouchTarget)
    if (isSecondary) {
        OutlinedButton(onClick = onClick, enabled = enabled && !isBusy, modifier = sized, content = content)
    } else {
        Button(onClick = onClick, enabled = enabled && !isBusy, modifier = sized, content = content)
    }
}

@Composable
internal fun CheckRow(
    label: String,
    isChecked: Boolean,
    onChange: (Boolean) -> Unit,
    modifier: Modifier = Modifier,
    isMixed: Boolean = false,
) {
    val state = if (isMixed) ToggleableState.Indeterminate else ToggleableState(isChecked)
    Row(
        modifier = modifier
            .fillMaxWidth()
            .heightIn(min = TouchTarget)
            .looseRow(
                Modifier.triStateToggleable(state = state, role = Role.Checkbox, onClick = { onChange(!isChecked) }),
            ),
        horizontalArrangement = Arrangement.spacedBy(Gap.Group),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        TriStateCheckbox(state = state, onClick = null)
        Text(label, style = MaterialTheme.typography.bodyMedium)
    }
}

// Content scrolls, the actions stay at the bottom above the keyboard
@OptIn(ExperimentalMaterial3Api::class)
@Composable
internal fun TaskSheet(
    title: String,
    onDismiss: () -> Unit,
    actions: @Composable RowScope.() -> Unit,
    // Stays beside the actions, where scrolling cannot hide it
    error: String? = null,
    content: @Composable ColumnScope.() -> Unit,
) {
    ModalBottomSheet(
        onDismissRequest = onDismiss,
        sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true),
    ) {
        Column(modifier = Modifier.fillMaxWidth().navigationBarsPadding().imePadding()) {
            Column(
                modifier = Modifier
                    .fillMaxWidth()
                    .weight(1f, fill = false)
                    .verticalScroll(rememberScrollState())
                    .padding(horizontal = Inset.Dialog),
                verticalArrangement = Arrangement.spacedBy(Gap.Group),
            ) {
                Text(title, style = MaterialTheme.typography.titleLarge)
                content()
            }
            if (error != null) {
                Text(
                    error,
                    color = MaterialTheme.colorScheme.error,
                    style = MaterialTheme.typography.bodyMedium,
                    maxLines = 4,
                    overflow = TextOverflow.Ellipsis,
                    modifier = Modifier
                        .padding(start = Inset.Dialog, end = Inset.Dialog, top = Gap.Peer)
                        .semantics { liveRegion = LiveRegionMode.Polite },
                )
            }
            Row(
                modifier = Modifier.fillMaxWidth().padding(horizontal = Inset.Dialog, vertical = Gap.Group),
                horizontalArrangement = Arrangement.spacedBy(Gap.Peer, Alignment.End),
                verticalAlignment = Alignment.CenterVertically,
                content = actions,
            )
        }
    }
}

internal fun Context.copyText(text: String) {
    getSystemService(ClipboardManager::class.java)?.setPrimaryClip(ClipData.newPlainText(null, text))
}

internal fun Context.clipboardText(): String =
    getSystemService(ClipboardManager::class.java)?.primaryClip?.getItemAt(0)?.coerceToText(this)?.toString().orEmpty()
