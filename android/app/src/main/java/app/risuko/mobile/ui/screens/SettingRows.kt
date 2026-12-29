package app.risuko.mobile.ui.screens

import android.os.Build
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.LinearProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import androidx.compose.ui.text.input.VisualTransformation
import androidx.compose.ui.unit.dp
import androidx.lifecycle.compose.LifecycleResumeEffect
import app.risuko.mobile.ScheduleAlarm
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.Setting
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.theme.Field
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.KeepInList
import app.risuko.mobile.ui.theme.Panel
import app.risuko.mobile.ui.theme.RadioItem
import app.risuko.mobile.ui.theme.RowItem
import app.risuko.mobile.ui.theme.Segmented
import app.risuko.mobile.ui.theme.TextButton
import app.risuko.mobile.ui.theme.ToggleItem
import app.risuko.mobile.ui.theme.groupShape
import app.risuko.mobile.ui.theme.rememberTick
import app.risuko.mobile.ui.theme.wordsAtStart
import java.security.SecureRandom
import kotlinx.coroutines.launch

class SettingsEnv(
    val texts: Texts,
    val viewModel: RisukoViewModel,
    val onPickDirectory: ((String?) -> Unit) -> Unit,
    val onRequestStorageAccess: () -> Boolean,
    val onOpenLogin: () -> Unit,
    val onOpenHealth: () -> Unit,
    val onOpenAbout: () -> Unit,
)

// Where an entry stands in its group, which rounds only its outer corners
internal class Place(val isFirst: Boolean, val isLast: Boolean)

@Composable
internal fun Rows(place: Place, vararg rows: (@Composable () -> Unit)?) {
    val shown = rows.filterNotNull()
    Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
        for ((at, row) in shown.withIndex()) {
            Panel(shape = groupShape(place.isFirst && at == 0, place.isLast && at == shown.lastIndex)) { row() }
        }
    }
}

@Composable
internal fun SettingEntry(env: SettingsEnv, setting: Setting, place: Place) {
    val texts = env.texts
    val scope = rememberCoroutineScope()

    // A switch has nowhere of its own to say what went wrong
    fun change(value: String) {
        scope.launch {
            env.viewModel.settings.change(setting.key, value)
                .onFailure { env.viewModel.showToast(it.message.orEmpty()) }
        }
    }

    when (setting.kind) {
        "switch", "either" -> {
            val hint = if (setting.key == KEEP_AWAKE) texts.t("app.mobile.prevent-sleep-hint") else hintOf(texts, setting)
            val alarm: @Composable () -> Unit = { ExactAlarmItem(env) }
            Rows(
                place,
                {
                    ToggleItem(texts.t(setting.label), setting.text == "true", hint = hint, level = setting.level) {
                        change(it.toString())
                    }
                },
                alarm.takeIf { setting.hasAlarmSwitch() },
            )
        }
        "choice" -> {
            val options = setting.options.map { (value, label) -> value to texts.t(label) }
            Rows(place, { ChoiceItem(env, setting, options, ::change) })
        }
        "language" -> {
            val current = texts.languages.find { it.tag == texts.locale }?.label ?: texts.locale
            val auto = "auto" to "${texts.t("preferences.theme-auto")} (${texts.isolate(current)})"
            val options = listOf(auto) + texts.languages.map { it.tag to it.label }
            Rows(place, { ChoiceItem(env, setting, options, ::change) })
        }
        "own" -> OwnEntry(env, setting, place)
        "folders" -> SharedFolders(env, setting, place)
        else -> Rows(place, { TypedItem(env, setting) })
    }
}

private const val KEEP_AWAKE = "prevent-sleep-while-downloading"

// The switch of the system for alarms has its place under the one for keeping awake
private fun Setting.hasAlarmSwitch() = key == KEEP_AWAKE && Build.VERSION.SDK_INT >= Build.VERSION_CODES.S

@Composable
private fun ExactAlarmItem(env: SettingsEnv) {
    val context = LocalContext.current
    var startsOnTime by remember { mutableStateOf(ScheduleAlarm.canSchedule(context)) }
    LifecycleResumeEffect(Unit) {
        startsOnTime = ScheduleAlarm.canSchedule(context)
        onPauseOrDispose {}
    }
    ToggleItem(
        env.texts.t("app.mobile.exact-alarm-setting"),
        startsOnTime,
        hint = env.texts.t("app.mobile.exact-alarm-hint"),
    ) {
        if (!ScheduleAlarm.openSettings(context)) {
            env.viewModel.showToast(env.texts.t("app.mobile.exact-alarm-open-failed"))
        }
    }
}

@Composable
private fun ChoiceItem(
    env: SettingsEnv,
    setting: Setting,
    options: List<Pair<String, String>>,
    onChoose: (String) -> Unit,
) {
    var isOpen by rememberSaveable { mutableStateOf(false) }
    // The language is stored as "auto" or a tag, and the core answers the tag as it is
    val selected = options.find { it.first.equals(setting.text, ignoreCase = true) }
    RowItem(
        title = env.texts.t(setting.label),
        value = selected?.second ?: setting.text,
        hint = hintOf(env.texts, setting),
        level = setting.level,
        onClick = { isOpen = true },
    )
    if (!isOpen) return
    val tick = rememberTick()
    KeepInList()
    AlertDialog(
        onDismissRequest = { isOpen = false },
        title = { Text(env.texts.t(setting.label)) },
        text = {
            Column(Modifier.heightIn(max = 420.dp).verticalScroll(rememberScrollState())) {
                for ((value, label) in options) {
                    RadioItem(label, value == selected?.first) {
                        tick()
                        isOpen = false
                        onChoose(value)
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = { isOpen = false }) { Text(env.texts.t("app.cancel")) } },
    )
}

internal fun shownValue(texts: Texts, setting: Setting): String {
    val text = setting.text
    return when (setting.kind) {
        "secret" -> if (text.isEmpty()) "" else "••••••••"
        "speed" -> if (text == "0") {
            texts.t("app.mobile.unlimited")
        } else {
            texts.isolate("${text.dropLast(1)} ${if (text.endsWith("K")) "KB/s" else "MB/s"}")
        }
        "lowest-speed" -> texts.isolate("$text KB/s")
        "number" -> if (setting.unit.isEmpty()) text else texts.isolate("$text ${texts.t(setting.unit)}")
        "lines", "folders" -> text.lines().filter { it.isNotBlank() }.joinToString { texts.isolate(it) }
        else -> if (text.isEmpty()) "" else texts.isolate(text)
    }
}

// Everything that is typed: the row shows the value, a dialog changes it
private fun hintOf(texts: Texts, setting: Setting) =
    if (setting.hint.isEmpty()) "" else texts.tArgs(setting.hint, "port" to setting.text)

@Composable
private fun TypedItem(env: SettingsEnv, setting: Setting) {
    val texts = env.texts
    var isOpen by rememberSaveable { mutableStateOf(false) }
    RowItem(
        title = texts.t(setting.label),
        value = shownValue(texts, setting),
        hint = hintOf(texts, setting),
        level = setting.level,
        onClick = { isOpen = true },
    )
    if (isOpen) {
        ValueDialog(
            env = env,
            title = texts.t(setting.label),
            spec = specOf(setting),
            onSave = { value ->
                env.viewModel.settings.change(setting.key, value).exceptionOrNull()?.message
            },
            onDismiss = { isOpen = false },
        )
    }
}

@Composable
private fun SharedFolders(env: SettingsEnv, setting: Setting, place: Place) {
    val scope = rememberCoroutineScope()
    var isScanning by remember { mutableStateOf(false) }

    fun rescan() {
        if (isScanning) return
        isScanning = true
        scope.launch {
            val shared = env.viewModel.settings.soulseekRescan()
            env.viewModel.showToast(shared.getOrElse { it.message.orEmpty() })
            isScanning = false
        }
    }

    Rows(
        place,
        { TypedItem(env, setting) },
        {
            RowItem(env.texts.t("app.soulseek-rescan"), onClick = ::rescan)
            if (isScanning) LinearProgressIndicator(Modifier.fillMaxWidth())
        },
    )
}

internal enum class Input { Text, Digits, Decimal, Address, Secret, Lines, Speed }

internal class ValueSpec(
    val input: Input,
    val initial: String,
    val placeholder: String = "",
    val random: IntRange? = null,
    val canGenerate: Boolean = false,
    val isFolder: Boolean = false,
)

private fun specOf(setting: Setting) = ValueSpec(
    input = when (setting.kind) {
        "number", "port", "lowest-speed" -> Input.Digits
        "decimal" -> Input.Decimal
        "url" -> Input.Address
        "secret" -> Input.Secret
        "lines", "folders" -> Input.Lines
        "speed" -> Input.Speed
        else -> Input.Text
    },
    initial = setting.text,
    placeholder = setting.placeholder,
    random = setting.random,
    canGenerate = setting.canGenerate,
    isFolder = setting.isFolder || setting.kind == "folders",
)

private fun newSecret(): String {
    val letters = ('a'..'z') + ('A'..'Z') + ('0'..'9')
    val random = SecureRandom()
    return String(CharArray(16) { letters[random.nextInt(letters.size)] })
}

// `onSave` answers what is wrong with the value, or null when it was taken
@Composable
internal fun ValueDialog(
    env: SettingsEnv,
    title: String,
    spec: ValueSpec,
    onSave: suspend (String) -> String?,
    onDismiss: () -> Unit,
) {
    val texts = env.texts
    val scope = rememberCoroutineScope()
    val tick = rememberTick()
    val isSpeed = spec.input == Input.Speed
    val isList = spec.input == Input.Lines
    val start = if (isSpeed) spec.initial.trimEnd('K', 'M') else spec.initial
    // A secret stays out of the saved instance state
    var draft by if (spec.input == Input.Secret) {
        remember { mutableStateOf(start) }
    } else {
        rememberSaveable { mutableStateOf(start) }
    }
    var unit by rememberSaveable { mutableStateOf(if (spec.initial.endsWith("K")) "K" else "M") }
    var problem by remember { mutableStateOf<String?>(null) }
    var isShown by rememberSaveable { mutableStateOf(false) }
    val focus = remember { FocusRequester() }

    fun save() {
        scope.launch {
            val value = if (isSpeed) "${draft.ifBlank { "0" }}$unit" else draft
            problem = onSave(value)
            if (problem == null) {
                tick()
                onDismiss()
            }
        }
    }

    KeepInList()
    AlertDialog(
        onDismissRequest = onDismiss,
        title = { Text(title) },
        text = {
            LaunchedEffect(Unit) { focus.requestFocus() }
            Column(
                Modifier.verticalScroll(rememberScrollState()),
                verticalArrangement = Arrangement.spacedBy(Gap.Peer),
            ) {
                Field(
                    value = draft,
                    onChange = {
                        draft = it
                        problem = null
                    },
                    label = "",
                    modifier = Modifier.focusRequester(focus),
                    placeholder = if (spec.placeholder.isEmpty()) "" else texts.t(spec.placeholder),
                    error = problem,
                    isSingleLine = !isList,
                    keyboard = KeyboardOptions(
                        keyboardType = when (spec.input) {
                            Input.Digits -> KeyboardType.Number
                            Input.Decimal, Input.Speed -> KeyboardType.Decimal
                            Input.Address -> KeyboardType.Uri
                            Input.Secret -> KeyboardType.Password
                            Input.Text, Input.Lines -> KeyboardType.Text
                        },
                        autoCorrectEnabled = false,
                        imeAction = if (isList) ImeAction.Default else ImeAction.Done,
                    ),
                    actions = KeyboardActions(onDone = { save() }),
                    transformation = if (spec.input == Input.Secret && !isShown) {
                        PasswordVisualTransformation()
                    } else {
                        VisualTransformation.None
                    },
                )
                if (isSpeed) {
                    Segmented(listOf("K" to "KB/s", "M" to "MB/s"), unit) { unit = it }
                }
                Row(Modifier.wordsAtStart(), horizontalArrangement = Arrangement.spacedBy(Gap.Peer)) {
                    spec.random?.let { range ->
                        TextButton(onClick = { draft = range.random().toString() }) {
                            Text(texts.t("preferences.randomize-port"))
                        }
                    }
                    if (spec.input == Input.Secret) {
                        TextButton(onClick = { isShown = !isShown }) { Text(texts.t("app.mobile.show-secret")) }
                    }
                    if (spec.canGenerate) {
                        TextButton(
                            onClick = {
                                draft = newSecret()
                                isShown = true
                            },
                        ) { Text(texts.t("app.mobile.generate-secret")) }
                    }
                    if (spec.isFolder) {
                        TextButton(
                            onClick = {
                                env.onPickDirectory { picked ->
                                    if (picked.isNullOrBlank()) return@onPickDirectory
                                    if (picked.startsWith("content://")) {
                                        problem = texts.t("app.mobile.folder-unmapped")
                                    } else {
                                        problem = null
                                        draft = if (isList && draft.isNotBlank()) "${draft.trimEnd()}\n$picked" else picked
                                    }
                                }
                            },
                        ) { Text(texts.t("app.browse")) }
                    }
                }
            }
        },
        confirmButton = { TextButton(onClick = ::save) { Text(texts.t("app.save")) } },
        dismissButton = { TextButton(onClick = onDismiss) { Text(texts.t("app.cancel")) } },
    )
}
