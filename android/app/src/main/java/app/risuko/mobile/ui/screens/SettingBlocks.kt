package app.risuko.mobile.ui.screens

import android.os.Build
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.selection.selectable
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.Repository
import app.risuko.mobile.bridge.Setting
import app.risuko.mobile.bridge.ThemeSide
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.RowItem
import app.risuko.mobile.ui.theme.Segmented
import app.risuko.mobile.ui.theme.ToggleItem
import app.risuko.mobile.ui.theme.opaque
import kotlinx.coroutines.launch
import org.json.JSONObject

@Composable
internal fun OwnEntry(env: SettingsEnv, setting: Setting, place: Place) {
    when (setting.own) {
        "theme" -> ThemeBlock(env, setting, place)
        "download-folder" -> FolderBlock(env, setting, place)
        "proxy" -> ProxyBlock(env, place)
        "user-agent" -> UserAgentBlock(env, setting, place)
        "trackers" -> TrackersBlock(env, setting, place)
        "slsk-password" -> SoulseekPasswordBlock(env, setting, place)
        "usenet-profiles" -> UsenetTestBlock(env, place)
        "usenet-limits" -> UsenetLimitsBlock(env, place)
        "account" -> AccountBlock(env, place)
        "reset" -> ResetBlock(env, place)
    }
}

@Composable
private fun ThemeBlock(env: SettingsEnv, setting: Setting, place: Place) {
    val texts = env.texts
    val scope = rememberCoroutineScope()
    val palettes by Repository.palettes.collectAsState()
    val isDynamic by env.viewModel.dynamicColor.collectAsState()
    val canBeDynamic = Build.VERSION.SDK_INT >= Build.VERSION_CODES.S
    val dynamic: (@Composable () -> Unit)? = if (canBeDynamic) {
        { ToggleItem(texts.t("app.mobile.dynamic-color"), isDynamic) { env.viewModel.setDynamicColor(it) } }
    } else {
        null
    }
    val shown = palettes?.takeIf { !(isDynamic && canBeDynamic) }
    Rows(
        place,
        {
            Segmented(
                listOf("auto", "light", "dark").map { it to texts.t("preferences.theme-$it") },
                setting.text,
                Modifier.padding(Inset.Card),
            ) { mode -> scope.launch { env.viewModel.settings.change(setting.key, mode) } }
        },
        dynamic,
        shown?.let { { Schemes(env, "color-scheme-light", it.light) } },
        shown?.let { { Schemes(env, "color-scheme-dark", it.dark) } },
    )
}

@Composable
private fun Schemes(env: SettingsEnv, key: String, side: ThemeSide) {
    val texts = env.texts
    Text(
        texts.t("preferences.$key"),
        modifier = Modifier.padding(start = Inset.Card, end = Inset.Card, top = Inset.Well, bottom = Inset.Chip),
        style = MaterialTheme.typography.bodyLarge,
    )
    Row(
        Modifier
            .horizontalScroll(rememberScrollState())
            .padding(start = Inset.Control, end = Inset.Control, bottom = Inset.Control),
        horizontalArrangement = Arrangement.spacedBy(Gap.Bound),
    ) {
        for (scheme in side.choices) {
            val isSelected = scheme.id == side.selected
            val ring = if (isSelected) MaterialTheme.colorScheme.primary else MaterialTheme.colorScheme.outlineVariant
            Column(
                Modifier
                    .width(84.dp)
                    .clip(MaterialTheme.shapes.medium)
                    .selectable(selected = isSelected, role = Role.RadioButton) {
                        env.viewModel.settings.save(key, scheme.id)
                    }
                    .padding(Inset.Control),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(Gap.Bound),
            ) {
                Box(
                    Modifier
                        .size(48.dp)
                        .border(if (isSelected) 3.dp else 1.dp, ring, CircleShape)
                        .padding(Inset.Chip)
                        .background(opaque(scheme.bg), CircleShape),
                    contentAlignment = Alignment.Center,
                ) {
                    Box(Modifier.size(16.dp).background(opaque(scheme.accent), CircleShape))
                }
                Text(
                    texts.t(scheme.name),
                    style = MaterialTheme.typography.labelMedium,
                    textAlign = TextAlign.Center,
                    minLines = 2,
                    maxLines = 2,
                    overflow = TextOverflow.Ellipsis,
                )
            }
        }
    }
}

@Composable
private fun FolderBlock(env: SettingsEnv, setting: Setting, place: Place) {
    val texts = env.texts
    var isOpen by rememberSaveable { mutableStateOf(false) }
    Rows(
        place,
        { RowItem(texts.t(setting.label), value = texts.isolate(setting.text), onClick = { isOpen = true }) },
        {
            RowItem(
                texts.t("app.mobile.storage-access"),
                onClick = {
                    if (env.onRequestStorageAccess()) {
                        env.viewModel.showToast(texts.t("app.mobile.storage-access-granted"))
                    }
                },
            )
        },
    )
    if (isOpen) {
        ValueDialog(
            env,
            texts.t(setting.label),
            ValueSpec(Input.Text, setting.text, isFolder = true),
            onSave = { env.viewModel.settings.change(setting.key, it).exceptionOrNull()?.message },
            onDismiss = { isOpen = false },
        )
    }
}

private enum class ProxyField { Server, Bypass }

@Composable
private fun ProxyBlock(env: SettingsEnv, place: Place) {
    val texts = env.texts
    val config by env.viewModel.config.collectAsState()
    val proxy = config.json.optJSONObject("proxy") ?: JSONObject()
    val http = proxy.optJSONObject("http") ?: JSONObject()
    var editing by rememberSaveable { mutableStateOf<ProxyField?>(null) }

    fun save(field: String, value: Any) {
        val changed = JSONObject(http.toString()).put(field, value)
        env.viewModel.settings.save("proxy", JSONObject(proxy.toString()).put("http", changed))
    }

    val server = http.optString("server")
    val bypass = http.optString("bypass").split(',', '\n').map { it.trim() }.filter { it.isNotEmpty() }
    Rows(
        place,
        { ToggleItem(texts.t("preferences.enable-proxy"), http.optBoolean("enable")) { save("enable", it) } },
        {
            RowItem(
                texts.t("preferences.proxy-http-profile"),
                value = texts.isolate(server),
                level = 1,
                onClick = { editing = ProxyField.Server },
            )
        },
        {
            RowItem(
                texts.t("preferences.proxy-bypass-input-tips"),
                value = bypass.joinToString { texts.isolate(it) },
                level = 1,
                onClick = { editing = ProxyField.Bypass },
            )
        },
    )
    val field = editing ?: return
    val isServer = field == ProxyField.Server
    ValueDialog(
        env,
        texts.t(if (isServer) "preferences.proxy-http-profile" else "preferences.proxy"),
        if (isServer) {
            ValueSpec(Input.Address, server, placeholder = "http://host:port")
        } else {
            ValueSpec(Input.Lines, bypass.joinToString("\n"))
        },
        onSave = { value ->
            save(if (isServer) "server" else "bypass", value.trim())
            null
        },
        onDismiss = { editing = null },
    )
}

@Composable
private fun UserAgentBlock(env: SettingsEnv, setting: Setting, place: Place) {
    var isOpen by rememberSaveable { mutableStateOf(false) }
    val title = env.texts.t(setting.label)
    Rows(place, { RowItem(title, value = env.texts.isolate(setting.text), onClick = { isOpen = true }) })
    if (isOpen) {
        ValueDialog(
            env,
            title,
            ValueSpec(Input.Text, setting.text),
            onSave = { env.viewModel.settings.change(setting.key, it).exceptionOrNull()?.message },
            onDismiss = { isOpen = false },
        )
    }
}

@Composable
private fun TrackersBlock(env: SettingsEnv, setting: Setting, place: Place) {
    val texts = env.texts
    val scope = rememberCoroutineScope()
    val config by env.viewModel.config.collectAsState()
    var isOpen by rememberSaveable { mutableStateOf(false) }
    var isSyncing by remember { mutableStateOf(false) }
    val trackers = setting.text.split(',', '\n').map { it.trim() }.filter { it.isNotEmpty() }

    fun sync() {
        isSyncing = true
        scope.launch {
            val failure = env.viewModel.settings.syncTrackers().exceptionOrNull()?.message
            isSyncing = false
            env.viewModel.showToast(failure ?: texts.t("preferences.save-success-message"))
        }
    }

    Rows(
        place,
        {
            RowItem(
                texts.t(setting.label),
                value = texts.tArgs("app.mobile.server-count", "count" to trackers.size),
                onClick = { isOpen = true },
                trailing = {
                    BusyButton(texts.t("preferences.sync-tracker-tips"), ::sync, isBusy = isSyncing, isTonal = true)
                },
            )
        },
        {
            ToggleItem(
                texts.t("preferences.auto-sync-tracker"),
                config.json.optBoolean("auto-sync-tracker", true),
            ) { env.viewModel.settings.save("auto-sync-tracker", it) }
        },
    )
    if (isOpen) {
        ValueDialog(
            env,
            texts.t(setting.label),
            ValueSpec(Input.Lines, trackers.joinToString("\n")),
            onSave = { value ->
                val joined = value.lines().map { it.trim() }.filter { it.isNotEmpty() }.joinToString(",")
                env.viewModel.settings.change(setting.key, joined).exceptionOrNull()?.message
            },
            onDismiss = { isOpen = false },
        )
    }
}

@Composable
private fun SoulseekPasswordBlock(env: SettingsEnv, setting: Setting, place: Place) {
    val texts = env.texts
    val scope = rememberCoroutineScope()
    var isOpen by rememberSaveable { mutableStateOf(false) }

    fun forget() {
        scope.launch {
            val failure = env.viewModel.settings.soulseekPassword(null).exceptionOrNull()?.message
            env.viewModel.showToast(failure ?: texts.t("preferences.slsk-password-forgotten"))
        }
    }

    Rows(
        place,
        { RowItem(texts.t(setting.label), hint = texts.t(setting.hint), onClick = { isOpen = true }) },
        { RowItem(texts.t("preferences.slsk-password-forget"), onClick = ::forget) },
    )
    if (isOpen) {
        ValueDialog(
            env,
            texts.t(setting.label),
            ValueSpec(Input.Secret, ""),
            onSave = { password ->
                if (password.isEmpty()) return@ValueDialog texts.t("preferences.slsk-password-empty")
                val result = env.viewModel.settings.soulseekPassword(password)
                result.onSuccess { isInFile ->
                    val key = if (isInFile) "preferences.slsk-password-saved-file" else "preferences.slsk-password-saved"
                    env.viewModel.showToast(texts.t(key))
                }.exceptionOrNull()?.message
            },
            onDismiss = { isOpen = false },
        )
    }
}
