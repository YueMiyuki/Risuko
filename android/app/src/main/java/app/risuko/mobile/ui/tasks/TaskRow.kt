package app.risuko.mobile.ui.tasks

import androidx.compose.foundation.ExperimentalFoundationApi
import androidx.compose.foundation.background
import androidx.compose.foundation.combinedClickable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.material3.Checkbox
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.SwipeToDismissBox
import androidx.compose.material3.SwipeToDismissBoxValue
import androidx.compose.material3.Text
import androidx.compose.material3.rememberSwipeToDismissBoxState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.selected
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.ProgressBar
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.TaskFlight
import app.risuko.mobile.ui.TaskFlightEnd
import app.risuko.mobile.ui.taskSurface
import app.risuko.mobile.ui.taskTitle
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset

// Null outside selection mode
@OptIn(ExperimentalMaterial3Api::class, ExperimentalFoundationApi::class)
@Composable
internal fun TaskRow(
    task: TaskView,
    texts: Texts,
    isSelected: Boolean?,
    action: TaskAction,
    flight: TaskFlight,
    onClick: () -> Unit,
    onLongClick: () -> Unit,
    onDelete: () -> Unit,
) {
    val swipeAction by rememberUpdatedState(action)
    val delete by rememberUpdatedState(onDelete)
    val haptics = LocalHapticFeedback.current
    val swipe = rememberSwipeToDismissBoxState(
        // The row always springs back: the list itself shows what happened
        confirmValueChange = { value ->
            when (value) {
                SwipeToDismissBoxValue.StartToEnd -> swipeAction.run()
                SwipeToDismissBoxValue.EndToStart -> delete()
                SwipeToDismissBoxValue.Settled -> Unit
            }
            if (value != SwipeToDismissBoxValue.Settled) haptics.performHapticFeedback(HapticFeedbackType.Confirm)
            false
        },
        positionalThreshold = { width -> width * 0.35f },
    )
    SwipeToDismissBox(
        state = swipe,
        gesturesEnabled = isSelected == null,
        backgroundContent = { SwipeHint(swipe.dismissDirection, action, texts) },
    ) {
        Surface(
            color = if (isSelected == true) {
                lerp(MaterialTheme.colorScheme.surfaceContainerLow, MaterialTheme.colorScheme.primary, 0.16f)
            } else {
                MaterialTheme.colorScheme.surfaceContainerLow
            },
            shape = MaterialTheme.shapes.large,
            modifier = Modifier
                .taskSurface(task.gid, flight, TaskFlightEnd.Card)
                .fillMaxWidth()
                .clip(MaterialTheme.shapes.large)
                .semantics { if (isSelected != null) selected = isSelected }
                .combinedClickable(onClick = onClick, onLongClick = onLongClick),
        ) {
            Row(
                modifier = Modifier.padding(start = Inset.Card, top = Inset.Well, bottom = Inset.Well, end = Inset.Chip),
                verticalAlignment = Alignment.CenterVertically,
                horizontalArrangement = Arrangement.spacedBy(Gap.Bound),
            ) {
                RowText(task, texts, flight, Modifier.weight(1f))
                if (isSelected == null) {
                    IconButton(onClick = action.run) { Icon(action.icon, contentDescription = action.label) }
                } else {
                    Checkbox(checked = isSelected, onCheckedChange = null, modifier = Modifier.padding(Inset.Well))
                }
            }
        }
    }
}

@Composable
private fun RowText(task: TaskView, texts: Texts, flight: TaskFlight, modifier: Modifier) {
    Column(modifier = modifier, verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
        Text(
            texts.isolate(task.name),
            style = MaterialTheme.typography.titleSmall,
            maxLines = 2,
            overflow = TextOverflow.Ellipsis,
            modifier = Modifier.taskTitle(task.gid, flight),
        )
        if (task.showsProgress) {
            ProgressBar(progress = { task.progress }, modifier = Modifier.fillMaxWidth().height(4.dp))
        }
        val speeds = speedText(task, texts)
        if (speeds.isNotEmpty()) Caption(speeds, MaterialTheme.colorScheme.primary)
        val facts = summary(task, texts, LocalContext.current)
        if (facts.isNotEmpty()) Caption(facts, MaterialTheme.colorScheme.onSurfaceVariant)
        task.error?.message?.takeIf { it.isNotBlank() }?.let {
            Caption(texts.isolate(it), MaterialTheme.colorScheme.error)
        }
    }
}

@Composable
private fun Caption(text: String, color: Color) {
    Text(
        text,
        style = MaterialTheme.typography.bodySmall.copy(fontFeatureSettings = "tnum"),
        color = color,
        maxLines = 4,
        overflow = TextOverflow.Ellipsis,
    )
}

@Composable
private fun SwipeHint(direction: SwipeToDismissBoxValue, action: TaskAction, texts: Texts) {
    val isDelete = direction == SwipeToDismissBoxValue.EndToStart
    if (direction == SwipeToDismissBoxValue.Settled) return
    Box(
        modifier = Modifier
            .fillMaxSize()
            .clip(MaterialTheme.shapes.large)
            .background(
                if (isDelete) MaterialTheme.colorScheme.errorContainer else MaterialTheme.colorScheme.primaryContainer,
            )
            .padding(horizontal = Inset.Dialog),
        contentAlignment = if (isDelete) Alignment.CenterEnd else Alignment.CenterStart,
    ) {
        Icon(
            if (isDelete) RisukoIcons.Delete else action.icon,
            contentDescription = if (isDelete) texts.t("task.delete-task", "Delete task") else action.label,
            tint = if (isDelete) {
                MaterialTheme.colorScheme.onErrorContainer
            } else {
                MaterialTheme.colorScheme.onPrimaryContainer
            },
            modifier = Modifier.size(24.dp),
        )
    }
}
