package app.risuko.mobile.ui.screens

import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.LinearProgressIndicator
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
import androidx.compose.ui.Modifier
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.input.PasswordVisualTransformation
import app.risuko.mobile.bridge.formatBytes
import app.risuko.mobile.ui.theme.BusyButton
import app.risuko.mobile.ui.theme.ConfirmDialog
import app.risuko.mobile.ui.theme.Field
import app.risuko.mobile.ui.theme.KeepInList
import app.risuko.mobile.ui.theme.Problem
import app.risuko.mobile.ui.theme.RowItem
import app.risuko.mobile.ui.theme.Sheet
import app.risuko.mobile.ui.theme.ToggleItem
import kotlinx.coroutines.launch
import org.json.JSONObject

@Composable
internal fun UsenetTestBlock(env: SettingsEnv, place: Place) {
    var isOpen by rememberSaveable { mutableStateOf(false) }
    Rows(place, { RowItem(env.texts.t("app.mobile.usenet-test-provider"), onClick = { isOpen = true }) })
    if (isOpen) UsenetTestSheet(env) { isOpen = false }
}

@Composable
private fun UsenetTestSheet(env: SettingsEnv, onDismiss: () -> Unit) {
    val texts = env.texts
    val scope = rememberCoroutineScope()
    var host by rememberSaveable { mutableStateOf("") }
    var port by rememberSaveable { mutableStateOf("563") }
    var isTls by rememberSaveable { mutableStateOf(true) }
    var user by rememberSaveable { mutableStateOf("") }
    var password by remember { mutableStateOf("") }
    var isBusy by remember { mutableStateOf(false) }
    var outcome by remember { mutableStateOf<Result<Unit>?>(null) }

    KeepInList()
    Sheet(texts.t("app.mobile.usenet-test-provider"), onDismiss) {
        Field(host, { host = it }, texts.t("preferences.usenet-profile-host"))
        Field(
            port,
            { port = it },
            texts.t("preferences.usenet-profile-port"),
            keyboard = KeyboardOptions(keyboardType = KeyboardType.Number),
        )
        ToggleItem(texts.t("preferences.usenet-tls"), isTls) {
            isTls = it
            if (port == "563" || port == "119") port = if (it) "563" else "119"
        }
        Field(user, { user = it }, texts.t("preferences.usenet-username"))
        Field(
            password,
            { password = it },
            texts.t("preferences.usenet-password"),
            keyboard = KeyboardOptions(keyboardType = KeyboardType.Password),
            transformation = PasswordVisualTransformation(),
        )
        outcome?.let { result ->
            result.onSuccess {
                Text(texts.tArgs("preferences.usenet-test-success", "name" to host.trim()))
            }
            result.onFailure {
                Problem(texts.tArgs("preferences.usenet-test-failed", "message" to it.message))
            }
        }
        BusyButton(
            texts.t("preferences.usenet-test"),
            onClick = {
                isBusy = true
                outcome = null
                scope.launch {
                    outcome = env.viewModel.settings
                        .testUsenetServer(host, port.toIntOrNull() ?: 563, isTls, user, password)
                    isBusy = false
                }
            },
            modifier = Modifier.fillMaxWidth(),
            isBusy = isBusy,
            enabled = host.isNotBlank(),
        )
    }
}

internal class ArchiveLimit(
    val key: String,
    val oldKey: String?,
    val label: String,
    val fallback: Long,
    val isBytes: Boolean = false,
)

internal val ArchiveLimits = listOf(
    ArchiveLimit("maxEntries", null, "preferences.usenet-max-entries", 100_000),
    ArchiveLimit("maxExpandedBytes", "maxTotalBytes", "preferences.usenet-max-expanded", 256L shl 30, true),
    ArchiveLimit("maxEntryBytes", null, "preferences.usenet-max-entry", 64L shl 30, true),
    ArchiveLimit("maxCompressionRatio", "maxRatio", "preferences.usenet-max-ratio", 1000),
    ArchiveLimit("freeSpaceReserveBytes", "minFreeBytes", "preferences.usenet-free-space-reserve", 2L shl 30, true),
    ArchiveLimit("maxActiveSeconds", "maxActiveSecs", "preferences.usenet-max-active-time", 7200),
)

internal fun limitOf(stored: JSONObject, limit: ArchiveLimit): Long = listOfNotNull(limit.key, limit.oldKey)
    .firstNotNullOfOrNull { key -> stored.opt(key)?.toString()?.toLongOrNull() }
    ?: limit.fallback

// All six are written back under their current names
internal fun limitsWith(stored: JSONObject, changed: ArchiveLimit, value: Long): JSONObject {
    val next = JSONObject(stored.toString())
    for (limit in ArchiveLimits) {
        next.put(limit.key, if (limit === changed) value else limitOf(stored, limit))
        limit.oldKey?.let(next::remove)
    }
    return next
}

@Composable
internal fun UsenetLimitsBlock(env: SettingsEnv, place: Place) {
    val texts = env.texts
    val config by env.viewModel.config.collectAsState()
    val stored = config.json.optJSONObject("usenet-archive-limits") ?: JSONObject()
    var editing by rememberSaveable { mutableStateOf<String?>(null) }
    val rows = ArchiveLimits.map<ArchiveLimit, @Composable () -> Unit> { limit ->
        {
            val value = limitOf(stored, limit)
            RowItem(
                texts.t(limit.label),
                value = texts.isolate(if (limit.isBytes) formatBytes(value) else value.toString()),
                onClick = { editing = limit.key },
            )
        }
    }
    Rows(place, *rows.toTypedArray())
    val limit = ArchiveLimits.find { it.key == editing } ?: return
    ValueDialog(
        env,
        texts.t(limit.label),
        ValueSpec(Input.Digits, limitOf(stored, limit).toString()),
        onSave = { text ->
            val value = text.trim().toLongOrNull()?.takeIf { it >= 0 } ?: limit.fallback
            env.viewModel.settings.save("usenet-archive-limits", limitsWith(stored, limit, value))
            null
        },
        onDismiss = { editing = null },
    )
}

@Composable
internal fun AccountBlock(env: SettingsEnv, place: Place) {
    val texts = env.texts
    val account by env.viewModel.account.account.collectAsState()
    val config by env.viewModel.config.collectAsState()
    var isSyncing by remember { mutableStateOf(false) }
    val sync: (@Composable () -> Unit)? = if (account.isLoggedIn) {
        {
            BusyButton(
                texts.t("subnav.sync"),
                onClick = {
                    isSyncing = true
                    env.viewModel.account.syncNow { isSyncing = false }
                },
                isBusy = isSyncing,
                isTonal = true,
            )
        }
    } else {
        null
    }
    Rows(
        place,
        {
            RowItem(
                texts.t(if (account.isLoggedIn) "sync.cloud-sync" else "sync.login"),
                value = if (account.isLoggedIn) texts.isolate(account.label.orEmpty()) else "",
                hint = if (account.isLoggedIn) "" else texts.t("sync.cloud-sync-login-required"),
                onClick = env.onOpenLogin,
                trailing = sync,
            )
        },
        {
            ToggleItem(texts.t("sync.cloud-sync-auto"), config.json.optBoolean("cloud-sync-auto")) {
                env.viewModel.settings.save("cloud-sync-auto", it)
            }
        },
    )
}

private enum class Engine { Idle, Restarting, Resetting }

@Composable
internal fun ResetBlock(env: SettingsEnv, place: Place) {
    val texts = env.texts
    val scope = rememberCoroutineScope()
    var engine by remember { mutableStateOf(Engine.Idle) }
    var isAsking by rememberSaveable { mutableStateOf(false) }

    fun run(doing: Engine, done: String, action: suspend () -> Result<Unit>) {
        engine = doing
        scope.launch {
            val failure = action().exceptionOrNull()?.message
            engine = Engine.Idle
            env.viewModel.showToast(failure ?: texts.t(done))
        }
    }

    Rows(
        place,
        {
            RowItem(
                texts.t("health.fixes.restart-engine"),
                onClick = {
                    if (engine == Engine.Idle) {
                        run(Engine.Restarting, "app.mobile.engine-restarted") { env.viewModel.settings.restartEngine() }
                    }
                },
            )
            if (engine == Engine.Restarting) LinearProgressIndicator(Modifier.fillMaxWidth())
        },
        {
            RowItem(
                texts.t("preferences.session-reset"),
                titleColor = MaterialTheme.colorScheme.error,
                onClick = { if (engine == Engine.Idle) isAsking = true },
            )
            if (engine == Engine.Resetting) LinearProgressIndicator(Modifier.fillMaxWidth())
        },
    )
    if (isAsking) {
        ConfirmDialog(
            title = texts.t("preferences.session-reset"),
            text = texts.t("preferences.session-reset-confirm"),
            confirm = texts.t("app.yes"),
            cancel = texts.t("app.cancel"),
            onConfirm = {
                run(Engine.Resetting, "preferences.save-success-message") { env.viewModel.settings.resetSession() }
            },
            onDismiss = { isAsking = false },
        )
    }
}
