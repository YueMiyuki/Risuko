package app.risuko.mobile.ui.theme

import androidx.activity.compose.PredictiveBackHandler
import androidx.compose.animation.animateColorAsState
import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.RowScope
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.selection.selectableGroup
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicText
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.text.TextAutoSize
import androidx.compose.material3.Button
import androidx.compose.material3.ButtonColors
import androidx.compose.material3.ButtonDefaults
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.FilledTonalButton
import androidx.compose.material3.FilterChip
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.LocalContentColor
import androidx.compose.material3.LocalTextStyle
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.RadioButton
import androidx.compose.material3.Surface
import androidx.compose.material3.Switch
import androidx.compose.material3.Text
import androidx.compose.material3.TextField
import androidx.compose.material3.TextFieldDefaults
import androidx.compose.material3.TopAppBar
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.Shape
import androidx.compose.ui.graphics.TransformOrigin
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.hapticfeedback.HapticFeedbackType
import androidx.compose.ui.layout.LocalPinnableContainer
import androidx.compose.ui.layout.layout
import androidx.compose.ui.platform.LocalHapticFeedback
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.TextRange
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.input.TextFieldValue
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.offset
import app.risuko.mobile.ui.RisukoIcons
import kotlin.coroutines.cancellation.CancellationException

// A tick for something that was just confirmed
@Composable
fun rememberTick(): () -> Unit {
    val haptics = LocalHapticFeedback.current
    return remember(haptics) { { haptics.performHapticFeedback(HapticFeedbackType.Confirm) } }
}

// A word that is too long gets smaller letters instead of losing its end
@Composable
fun OneLine(text: String, style: TextStyle = LocalTextStyle.current, color: Color = LocalContentColor.current) {
    BasicText(
        text,
        style = style,
        overflow = TextOverflow.Ellipsis,
        maxLines = 1,
        color = { color },
        autoSize = TextAutoSize.StepBased(style.fontSize * 0.75f, style.fontSize),
    )
}

@OptIn(ExperimentalMaterial3Api::class)
@Composable
fun ScreenBar(
    title: String,
    backLabel: String = "",
    onBack: (() -> Unit)? = null,
    actions: @Composable () -> Unit = {},
) {
    TopAppBar(
        title = { OneLine(title) },
        navigationIcon = {
            if (onBack != null) {
                IconButton(onClick = onBack) { Icon(RisukoIcons.ArrowBack, contentDescription = backLabel) }
            }
        },
        actions = { actions() },
    )
}

// A dialog opened from a lazy row goes away with the row, which the keyboard may push off screen
@Composable
fun KeepInList() {
    val container = LocalPinnableContainer.current
    DisposableEffect(container) {
        val pinned = container?.pin()
        onDispose { pinned?.release() }
    }
}

// A page over another one shrinks a little while the back gesture is held
@Composable
fun BackPage(onBack: () -> Unit, modifier: Modifier = Modifier, content: @Composable ColumnScope.() -> Unit) {
    var pulled by remember { mutableFloatStateOf(0f) }
    PredictiveBackHandler { events ->
        try {
            events.collect { pulled = it.progress }
        } catch (cancelled: CancellationException) {
            pulled = 0f
            throw cancelled
        }
        // The page fades out from where it was pulled to
        onBack()
    }
    Column(
        modifier
            .fillMaxSize()
            .graphicsLayer {
                scaleX = 1f - pulled * 0.06f
                scaleY = 1f - pulled * 0.06f
                alpha = 1f - pulled * 0.3f
                transformOrigin = TransformOrigin.Center
            },
        content = content,
    )
}

fun groupShape(isFirst: Boolean, isLast: Boolean): Shape {
    val top = if (isFirst) Radius.Card else Radius.Mark
    val bottom = if (isLast) Radius.Card else Radius.Mark
    return RoundedCornerShape(top, top, bottom, bottom)
}

@Composable
fun Panel(
    modifier: Modifier = Modifier,
    shape: Shape = MaterialTheme.shapes.large,
    content: @Composable ColumnScope.() -> Unit,
) {
    Surface(modifier.fillMaxWidth(), shape = shape, color = MaterialTheme.colorScheme.surfaceContainer) {
        Column(content = content)
    }
}

@Composable
fun GroupTitle(text: String, modifier: Modifier = Modifier) {
    Text(
        text,
        modifier = modifier.padding(start = Inset.Card, end = Inset.Card, top = Gap.Group, bottom = Gap.Bound),
        style = MaterialTheme.typography.labelLarge,
        color = MaterialTheme.colorScheme.primary,
    )
}

// For a row without a card: the touch highlight is round and reaches past the text on both sides
@Composable
fun Modifier.looseRow(touch: Modifier): Modifier = layout { row, room ->
    val out = Inset.Control.roundToPx()
    val wide = row.measure(room.offset(horizontal = out * 2))
    layout(wide.width - out * 2, wide.height) { wide.place(-out, 0) }
}.clip(MaterialTheme.shapes.medium).then(touch).padding(horizontal = Inset.Control)

// For text buttons at the start of a column: their words start where the text around them does
fun Modifier.wordsAtStart(): Modifier = layout { buttons, room ->
    val out = 12.dp.roundToPx()
    val wide = buttons.measure(room.offset(horizontal = out))
    layout(wide.width - out, wide.height) { wide.placeRelative(-out, 0) }
}

@Composable
fun RowItem(
    title: String,
    modifier: Modifier = Modifier,
    hint: String = "",
    value: String = "",
    level: Int = 0,
    titleColor: Color = Color.Unspecified,
    onClick: (() -> Unit)? = null,
    leading: (@Composable () -> Unit)? = null,
    trailing: (@Composable () -> Unit)? = null,
) {
    Row(
        modifier = modifier
            .fillMaxWidth()
            .then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier)
            .heightIn(min = 56.dp)
            .padding(horizontal = Inset.Card, vertical = Inset.Well)
            .padding(start = Inset.Card * level),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(Gap.Section),
    ) {
        leading?.invoke()
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
            Text(title, style = MaterialTheme.typography.bodyLarge, color = titleColor, textAlign = TextAlign.Start)
            if (value.isNotEmpty()) {
                Text(
                    value,
                    style = MaterialTheme.typography.bodyMedium,
                    color = MaterialTheme.colorScheme.primary,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
            if (hint.isNotEmpty()) {
                Text(hint, style = MaterialTheme.typography.bodySmall, color = MaterialTheme.colorScheme.onSurfaceVariant)
            }
        }
        trailing?.invoke()
    }
}

@Composable
fun ToggleItem(
    title: String,
    isOn: Boolean,
    modifier: Modifier = Modifier,
    hint: String = "",
    level: Int = 0,
    onChange: (Boolean) -> Unit,
) {
    val tick = rememberTick()
    RowItem(
        title = title,
        hint = hint,
        level = level,
        modifier = modifier.toggleable(value = isOn, role = Role.Switch) {
            tick()
            onChange(it)
        },
        trailing = { Switch(checked = isOn, onCheckedChange = null) },
    )
}

@Composable
fun RadioItem(title: String, isSelected: Boolean, onSelect: () -> Unit) {
    val touch = Modifier.selectable(selected = isSelected, role = Role.RadioButton, onClick = onSelect)
    Row(
        Modifier.fillMaxWidth().heightIn(min = 48.dp).looseRow(touch).padding(vertical = Inset.Chip),
        verticalAlignment = Alignment.CenterVertically,
        horizontalArrangement = Arrangement.spacedBy(Gap.Group),
    ) {
        RadioButton(selected = isSelected, onClick = null)
        Text(title, style = MaterialTheme.typography.bodyLarge)
    }
}

fun Modifier.controlsWidth(): Modifier = widthIn(max = ControlsWidth).fillMaxWidth()

// A filled track with the chosen part raised out of it
@Composable
fun <T> Segmented(options: List<Pair<T, String>>, selected: T, modifier: Modifier = Modifier, onSelect: (T) -> Unit) {
    val inner = RoundedCornerShape(Radius.inside(Radius.Control, Inset.Chip))
    Row(
        modifier
            .controlsWidth()
            .clip(MaterialTheme.shapes.medium)
            .background(MaterialTheme.colorScheme.surfaceContainerHigh)
            .padding(Inset.Chip)
            .selectableGroup(),
    ) {
        for ((value, label) in options) {
            val isSelected = value == selected
            val fill by animateColorAsState(
                if (isSelected) MaterialTheme.colorScheme.surface else Color.Transparent,
                label = "segment",
            )
            Box(
                Modifier
                    .weight(1f)
                    .heightIn(min = 40.dp)
                    .clip(inner)
                    .background(fill)
                    .selectable(selected = isSelected, role = Role.Tab) { onSelect(value) }
                    .padding(horizontal = Inset.Chip),
                contentAlignment = Alignment.Center,
            ) {
                OneLine(
                    label,
                    MaterialTheme.typography.labelLarge,
                    if (isSelected) {
                        MaterialTheme.colorScheme.onSurface
                    } else {
                        MaterialTheme.colorScheme.onSurfaceVariant
                    },
                )
            }
        }
    }
}

@Composable
fun <T> Chips(options: List<Pair<T, String>>, selected: T, modifier: Modifier = Modifier, onSelect: (T) -> Unit) {
    Row(modifier.horizontalScroll(rememberScrollState()), horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
        for ((value, label) in options) {
            FilterChip(
                selected = value == selected,
                onClick = { onSelect(value) },
                label = { Text(label) },
                border = null,
                colors = androidx.compose.material3.FilterChipDefaults.filterChipColors(
                    containerColor = MaterialTheme.colorScheme.surfaceContainer,
                ),
            )
        }
    }
}

@Composable
fun BusyButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    isBusy: Boolean = false,
    enabled: Boolean = true,
    isTonal: Boolean = false,
    icon: ImageVector? = null,
) {
    val label: @Composable () -> Unit = {
        if (isBusy) {
            CircularProgressIndicator(Modifier.size(18.dp), color = LocalContentColor.current, strokeWidth = 2.dp)
        } else if (icon != null) {
            Icon(icon, contentDescription = null, modifier = Modifier.size(18.dp))
        }
        if (isBusy || icon != null) Spacer(Modifier.size(Gap.Peer))
        Text(text, textAlign = TextAlign.Center)
    }
    val sized = modifier.heightIn(min = 48.dp)
    val padding = ButtonDefaults.ContentPadding
    val shape = MaterialTheme.shapes.medium
    if (isTonal) {
        FilledTonalButton(onClick, sized, enabled && !isBusy, shape, contentPadding = padding) { label() }
    } else {
        Button(onClick, sized, enabled && !isBusy, shape, contentPadding = padding) { label() }
    }
}

@Composable
fun TextButton(
    onClick: () -> Unit,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    colors: ButtonColors = ButtonDefaults.textButtonColors(),
    content: @Composable RowScope.() -> Unit,
) {
    val shape = MaterialTheme.shapes.medium
    androidx.compose.material3.TextButton(onClick, modifier, enabled, shape, colors, content = content)
}

@Composable
fun Field(
    value: String,
    onChange: (String) -> Unit,
    label: String,
    modifier: Modifier = Modifier,
    placeholder: String = "",
    error: String? = null,
    isSingleLine: Boolean = true,
    keyboard: KeyboardOptions = KeyboardOptions.Default,
    actions: KeyboardActions = KeyboardActions.Default,
    transformation: VisualTransformation = VisualTransformation.None,
    trailing: (@Composable () -> Unit)? = null,
) {
    // The cursor starts at the end of what is already there, not in front of it
    var held by remember { mutableStateOf(TextFieldValue(value, TextRange(value.length))) }
    val shown = if (held.text == value) held else TextFieldValue(value, TextRange(value.length))
    TextField(
        value = shown,
        onValueChange = {
            held = it
            if (it.text != value) onChange(it.text)
        },
        modifier = modifier.fillMaxWidth(),
        label = if (label.isEmpty()) null else ({ Text(label) }),
        placeholder = if (placeholder.isEmpty()) null else ({ Text(placeholder) }),
        supportingText = error?.let { { Text(it) } },
        isError = error != null,
        singleLine = isSingleLine,
        minLines = if (isSingleLine) 1 else 3,
        maxLines = if (isSingleLine) 1 else 8,
        keyboardOptions = keyboard,
        keyboardActions = actions,
        visualTransformation = transformation,
        trailingIcon = trailing,
        shape = MaterialTheme.shapes.medium,
        colors = TextFieldDefaults.colors(
            focusedContainerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
            unfocusedContainerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
            errorContainerColor = MaterialTheme.colorScheme.surfaceContainerHighest,
            focusedIndicatorColor = Color.Transparent,
            unfocusedIndicatorColor = Color.Transparent,
            errorIndicatorColor = Color.Transparent,
        ),
    )
}
