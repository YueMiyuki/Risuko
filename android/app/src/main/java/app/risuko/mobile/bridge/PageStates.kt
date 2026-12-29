package app.risuko.mobile.bridge

import app.risuko.mobile.KeepAwake
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONObject

class SettingsState(private val scope: CoroutineScope) {
    private val sections_ = MutableStateFlow(emptyList<SettingsSection>())
    val sections = sections_.asStateFlow()

    // Which settings show depends on the values of others
    suspend fun watch() {
        Repository.config.collectLatest { Api.settings().onSuccess { sections_.value = it } }
    }

    suspend fun search(query: String): List<Pair<SettingsSection, Setting>> {
        if (query.isBlank()) return emptyList()
        if (sections_.value.isEmpty()) Api.settings().onSuccess { sections_.value = it }
        val all = sections_.value.flatMap { section -> section.settings.map { section to it } }
        val byKey = all.associateBy { it.second.key }
        return Api.searchSettings(query).getOrNull().orEmpty().mapNotNull(byKey::get)
    }

    // A refusal can be the key of a text
    suspend fun change(key: String, text: String): Result<Unit> = Api.changeSetting(key, text)
        .recoverCatching { error(Repository.texts.value.t(it.message.orEmpty())) }
        .onSuccess { Repository.reload() }

    fun save(key: String, value: Any) {
        scope.launch {
            Api.savePreference(JSONObject().put(key, value)).orSay() ?: return@launch
            Repository.reload()
        }
    }

    suspend fun syncTrackers(): Result<String> = Api.syncTrackers().onSuccess { Repository.reload() }

    suspend fun soulseekPassword(password: String?) = Api.soulseekPassword(password)

    suspend fun soulseekRescan() = Api.soulseekRescan()

    suspend fun testUsenetServer(host: String, port: Int, isTls: Boolean, username: String, password: String) =
        Api.testUsenetServer(host.trim(), port, isTls, username, password)

    suspend fun restartEngine() = Api.restartEngine().also { Repository.changed() }

    suspend fun resetSession() = Api.resetSession().also { Repository.changed() }
}

class ShareState(private val scope: CoroutineScope) {
    val transfers = Repository.shares

    fun refresh() = Repository.readShares()

    fun send(paths: List<String>, stagingDir: java.io.File, onDone: () -> Unit) {
        scope.launch {
            Repository.sendShare(paths, stagingDir).orSay()
            onDone()
        }
    }

    fun cancel(id: String) = act { Api.shareCancel(id) }

    fun remove(id: String) = act { Api.shareRemove(id) }

    private fun act(action: suspend () -> Result<Unit>) {
        scope.launch {
            action().orSay()
            refresh()
        }
    }

    suspend fun qrCode(content: String) = Api.qrCode(content)

    // A link names a share by its id, anything else is a device code
    suspend fun lookUp(input: String): Result<ShareSession> {
        val byId = shareIdFromLink(input)?.let { Api.shareResolveId(it) }
        return byId?.takeIf { it.isSuccess } ?: Api.shareLookupCode(input.trim())
    }

    suspend fun receive(session: ShareSession, destDir: String): Result<Unit> =
        Api.shareStartReceive(session, destDir).onSuccess { refresh() }}

fun shareIdFromLink(raw: String): String? {
    val trimmed = raw.trim()
    val marker = "risuko://share/"
    val start = trimmed.indexOf(marker, ignoreCase = true)
    if (start < 0) return null
    return trimmed.substring(start + marker.length).substringBefore('/').substringBefore('?')
        .substringBefore('#').trim().takeIf { it.isNotEmpty() }
}

class StatsState {
    private val preset_ = MutableStateFlow("30d")
    val preset = preset_.asStateFlow()

    private val reloads = MutableStateFlow(0)

    private val timeline_ = MutableStateFlow<Result<StatsTimeline>?>(null)
    val timeline = timeline_.asStateFlow()

    // A failure leaves the figures already on the page
    suspend fun watch() {
        combine(preset_, reloads) { preset, _ -> preset }.collectLatest { preset ->
            val answer = Api.statsTimeline(preset)
            answer.orSay()
            timeline_.update { shown -> if (answer.isFailure && shown?.isSuccess == true) shown else answer }
        }
    }

    fun show(preset: String) {
        preset_.value = preset
    }

    fun refresh() = reloads.update { it + 1 }
}

data class LogQuery(val file: String? = null, val level: String? = null, val search: String = "")

class HealthState(private val scope: CoroutineScope) {
    private val report_ = MutableStateFlow<HealthReport?>(null)
    val report = report_.asStateFlow()

    private val query_ = MutableStateFlow(LogQuery())
    val query = query_.asStateFlow()

    private val files_ = MutableStateFlow(emptyList<LogFile>())
    val files = files_.asStateFlow()

    private val entries_ = MutableStateFlow(emptyList<LogEntry>())
    val entries = entries_.asStateFlow()

    private val reloads = MutableStateFlow(0)

    private val checking_ = MutableStateFlow(false)
    val isChecking = checking_.asStateFlow()

    fun run(slowProbes: Boolean) {
        if (checking_.value) return
        checking_.value = true
        scope.launch {
            Api.healthChecks(slowProbes, KeepAwake.held).onSuccess { report_.value = it }.orSay()
            checking_.value = false
        }
    }

    suspend fun watchLogs() {
        combine(query_, reloads) { query, _ -> query }.collectLatest { query ->
            // Typing replaces the read before it starts
            if (query.search.isNotBlank()) delay(200)
            val files = Api.logFiles().orSay() ?: return@collectLatest
            files_.value = files
            val name = query.file ?: files.firstOrNull()?.name
            entries_.value = name?.let { Api.readLog(it, query.level, query.search).orSay() }.orEmpty()
        }
    }

    fun show(query: LogQuery) {
        query_.value = query
    }

    fun refreshLogs() = reloads.update { it + 1 }
}

class AccountState(private val scope: CoroutineScope) {
    val account = Repository.account

    suspend fun requestOtp(email: String) = Api.requestOtp(email)

    suspend fun verifyOtp(email: String, code: String) =
        Api.verifyOtp(email, code).onSuccess { signedIn() }

    suspend fun githubUrl() = Api.githubOauthUrl()

    suspend fun logout() = Api.logout().onSuccess { Repository.readAccount() }

    fun completeLogin(code: String) {
        scope.launch {
            val outcome = Api.completeGithubLogin(code).getOrNull()
            val texts = Repository.texts.value
            if (outcome == "signed-in") {
                signedIn()
                Repository.say(texts.t("sync.login-verify-success"))
            } else {
                Repository.readAccount()
                Repository.say(texts.t("sync.login-link-fail"))
            }
        }
    }

    private suspend fun signedIn() {
        Repository.readAccount()
        Repository.reload()
    }

    fun syncNow(onDone: () -> Unit) {
        scope.launch {
            val result = Api.syncNow()
            onDone()
            // Other categories may have synced before one failed
            Repository.reload()
            result.onSuccess {
                Repository.say(Repository.texts.value.t("sync.cloud-sync-success"))
            }.orSay()
        }
    }
}
