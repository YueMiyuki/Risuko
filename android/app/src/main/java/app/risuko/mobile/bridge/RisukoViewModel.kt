package app.risuko.mobile.bridge

import android.app.Application
import android.content.Context
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import app.risuko.mobile.KeepAwake
import app.risuko.mobile.MainActivity
import app.risuko.mobile.RisukoForegroundService
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.coroutines.withTimeoutOrNull
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.util.Locale

data class TaskCountsModel(
    val all: Int = 0,
    val active: Int = 0,
    val waiting: Int = 0,
    val paused: Int = 0,
    val scheduled: Int = 0,
    val missed: Int = 0,
    val completed: Int = 0,
    val stopped: Int = 0,
    val retrying: Int = 0,
    val checking: Int = 0,
) {
    val pendingWaiting: Int
        get() = (waiting - paused).coerceAtLeast(0)

    val soonWaiting: Int
        get() = pendingWaiting + retrying

    // Nothing starts a scheduled task once the process is gone, and a missed one waits for the user
    val heldWaiting: Int
        get() = if (active + soonWaiting == 0) (scheduled - missed).coerceAtLeast(0) else soonWaiting
}

data class TaskItemModel(
    val gid: String,
    val name: String,
    val status: String,
    val protocol: String,
    val totalLength: Long,
    val completedLength: Long,
    val downloadSpeed: Long,
    val uploadSpeed: Long,
    val dir: String,
    val primaryPath: String?,
    val errorMessage: String?,
    val isSeeding: Boolean = false,
    val verifiedLength: Long? = null,
    val startAt: Long? = null,
    val raw: JSONObject,
) {
    val progress: Float
        get() = when {
            totalLength > 0L ->
                ((verifiedLength ?: completedLength).toDouble() / totalLength.toDouble()).toFloat().coerceIn(0f, 1f)
            status == "complete" -> 1f
            else -> 0f
        }
}

val JSONObject.verifiedLength: Long?
    get() = optCleanString("verifiedLength").toLongOrNull()

// A magnet has a name before its files are known
fun JSONObject.hasFilesToCheck(): Boolean =
    optCleanString("kind") == "torrent" &&
        optCleanString("status") in setOf("active", "paused", "error", "complete") &&
        (optCleanString("numPieces").toLongOrNull() ?: 0L) > 0L

data class LocaleOptionModel(
    val tag: String,
    val label: String,
)

data class CloudflareChallengeModel(
    val gid: String,
    val host: String,
    val url: String,
    val taskName: String,
    val retried: Boolean,
)

data class RisukoUiState(
    val initialized: Boolean = false,
    val legalAccepted: Boolean = true,
    val filter: String = "all",
    val searchQuery: String = "",
    val tasks: List<TaskItemModel> = emptyList(),
    val listReads: Long = 0L,
    val counts: TaskCountsModel = TaskCountsModel(),
    val selectedGids: Set<String> = emptySet(),
    val downloadSpeed: Long = 0L,
    val uploadSpeed: Long = 0L,
    val overallProgress: Double = 0.0,
    val engineMode: String = "MAX",
    val config: JSONObject = JSONObject(),
    val themePref: String = "auto",
    val dynamicColor: Boolean = true,
    val localePref: String = "auto",
    val locale: String = "en-US",
    val isRtl: Boolean = false,
    val strings: Map<String, String> = emptyMap(),
    val availableLocales: List<LocaleOptionModel> = emptyList(),
    val isLoggedIn: Boolean = false,
    val userLabel: String? = null,
    val shareTransfers: List<JSONObject> = emptyList(),
    val statsView: JSONObject? = null,
    val healthReport: JSONObject? = null,
    val logFiles: List<JSONObject> = emptyList(),
    val logEntries: List<JSONObject> = emptyList(),
    val missedScheduleGids: List<String> = emptyList(),
    val cloudflareChallenge: CloudflareChallengeModel? = null,
    val pendingAddUri: String? = null,
    val pendingAddFiles: List<String> = emptyList(),
    val pendingShareCode: String? = null,
    val toastMessage: String? = null,
) {
    fun withoutLiveTaskData(): RisukoUiState = copy(
        tasks = emptyList(),
        listReads = 0L,
        counts = TaskCountsModel(),
        selectedGids = emptySet(),
        downloadSpeed = 0L,
        uploadSpeed = 0L,
        overallProgress = 0.0,
    )

    fun t(key: String, fallback: String = key): String {
        val text = strings[key]?.takeIf { it.isNotBlank() } ?: fallback
        // An untranslated sentence keeps its full stop at the end only with these marks
        val untranslated = isRtl && text.none { it in '\u0590'..'\u08FF' }
        return if (untranslated) mark(text, '\u2066') else text
    }

    private fun mark(text: String, opening: Char): String =
        text.lines().joinToString("\n") { if (it.isEmpty()) it else "$opening$it\u2069" }

    fun tArgs(key: String, fallback: String, vararg args: Pair<String, Any?>): String {
        var out = t(key, fallback)
        for ((name, value) in args) {
            val v = isolate(value?.toString().orEmpty())
            out = out.replace("{{$name}}", v).replace("{{ $name }}", v)
        }
        return out
    }

    // Right-to-left text turns "1.2 GB" around without the marks, and "3/5" with them
    fun isolate(value: String): String {
        val isNumber = value.all { it in '0'..'9' }
        return if (isRtl && !isNumber) mark(value, '\u2068') else value
    }

    fun size(bytes: Long): String = isolate(RisukoViewModel.formatBytes(bytes))

    fun speed(bytes: Long): String = isolate("${RisukoViewModel.formatBytes(bytes)}/s")

    fun sizeOf(done: Long, total: Long): String =
        isolate("${RisukoViewModel.formatBytes(done)} / ${RisukoViewModel.formatBytes(total)}")
}

class RisukoViewModel(application: Application) : AndroidViewModel(application) {
    private val uiPrefs = application.getSharedPreferences("risuko_ui_prefs", Context.MODE_PRIVATE)
    private val _state = MutableStateFlow(
        RisukoUiState(dynamicColor = uiPrefs.getBoolean("dynamic_color", true)),
    )
    val state: StateFlow<RisukoUiState> = _state.asStateFlow()
    private val pendingUris = mutableListOf<String>()
    private val pendingFiles = mutableListOf<String>()
    private var isBooted = false
    private var loadLogsJob: Job? = null
    private var statsJob: Job? = null
    private var statsPreset = "30d"
    private val visible = MutableStateFlow(false)
    private val refreshRequests = Channel<Unit>(Channel.CONFLATED)
    private val shareRequests = Channel<Unit>(Channel.CONFLATED)
    private var appliedShares = ""

    init {
        boot()
    }

    private fun boot() {
        RisukoNotifications.start(getApplication())
        viewModelScope.launch {
            RisukoBridge.events.collect { ev -> handleCoreEvent(ev) }
        }
        viewModelScope.launch {
            val initRes = RisukoBridge.start(getApplication(), opened = true)
            if (initRes.isFailure) {
                showToast(initRes.exceptionOrNull()?.message ?: "Engine init failed")
                return@launch
            }
            loadConfigAndI18nInternal()
            refreshAuth()
            refreshTasksInternal()
            refreshShares()
            launch {
                for (request in refreshRequests) {
                    refreshTasksInternal()
                    // A hidden list is only read to correct the notification when an event was dropped
                    withTimeoutOrNull(5000) { visible.first { it } }
                }
            }
            launch {
                for (request in shareRequests) {
                    refreshSharesInternal()
                    delay(250)
                }
            }

            val (queuedUris, queuedFiles) = synchronized(pendingUris) {
                isBooted = true
                _state.update { it.copy(initialized = true) }
                val u = pendingUris.toList()
                val f = pendingFiles.toList()
                pendingUris.clear()
                pendingFiles.clear()
                u to f
            }
            for (uri in queuedUris) {
                processIncomingUri(uri)
            }
            if (queuedFiles.isNotEmpty()) {
                processIncomingFiles(queuedFiles)
            }

            launch {
                for (attempt in 0 until 15) {
                    val res = RisukoBridge.call("get_missed_schedules")
                    if (res.isSuccess) {
                        val arr = res.getOrNull() as? JSONArray
                        val gids = buildList {
                            if (arr != null) {
                                for (i in 0 until arr.length()) {
                                    val obj = arr.optJSONObject(i)
                                    val gid = obj?.optCleanString("gid") ?: arr.optString(i)
                                    if (gid.isNotBlank() && gid != "null") add(gid)
                                }
                            }
                        }
                        if (gids.isNotEmpty()) {
                            _state.update { it.copy(missedScheduleGids = gids) }
                        }
                        refreshTasks()
                        break
                    }
                    delay(300)
                }
            }
            launch {
                visible.collectLatest { shown ->
                    while (shown) {
                        delay(1500)
                        val counts = _state.value.counts
                        if (counts.active > 0 || counts.soonWaiting > 0) {
                            refreshTasks()
                        }
                    }
                }
            }
            launch {
                // Events can be dropped, so a live transfer is still read now and then
                _state.map { s ->
                    s.shareTransfers.any { tr ->
                        tr.optCleanString("status") in LIVE_SHARE_STATUSES
                    }
                }.distinctUntilChanged().collectLatest { live ->
                    while (live) {
                        delay(2000)
                        refreshShares()
                    }
                }
            }
        }
    }

    fun setVisible(shown: Boolean) {
        visible.value = shown
        if (shown) refreshTasks()
    }

    private fun notifyForegroundActivityStarted() {
        val app = getApplication<Application>()
        val s = _state.value
        val count = (s.counts.active + s.counts.pendingWaiting).coerceAtLeast(1)
        val prog = if (s.overallProgress < 0.0 || s.counts.active <= 0) {
            -1
        } else {
            (s.overallProgress * 100.0).toInt().coerceIn(0, 100)
        }
        val detail = if (s.downloadSpeed > 0L || s.uploadSpeed > 0L) {
            "↓ ${s.speed(s.downloadSpeed)}  ↑ ${s.speed(s.uploadSpeed)}"
        } else {
            ""
        }
        MainActivity.requestNotificationPermissionIfActive()
        RisukoForegroundService.show(app, prog, count, detail)
    }

    private fun handleCoreEvent(ev: JSONObject) {
        when (ev.optCleanString("kind")) {
            "global-stat-updated" -> {
                val dl = ev.optLong("download_speed", 0L)
                val ul = ev.optLong("upload_speed", 0L)
                val rawProg = ev.optDouble("progress", -1.0)
                _state.update { it.copy(downloadSpeed = dl, uploadSpeed = ul, overallProgress = rawProg) }
            }
            "task-list-changed" -> {
                refreshTasks()
            }
            "share-updated" -> refreshShares()
            "auth-changed" -> refreshAuth()
            "files-checked" -> showToast(checkedFilesText(_state.value, ev))
            "missed-schedules" -> {
                val arr = ev.optJSONArray("gids")
                val list = buildList {
                    if (arr != null) {
                        for (i in 0 until arr.length()) add(arr.optString(i))
                    }
                }.filter { it.isNotBlank() && it != "null" }
                if (list.isNotEmpty()) {
                    _state.update { it.copy(missedScheduleGids = list) }
                }
            }
            "cloudflare-challenge" -> {
                val gid = ev.optCleanString("gid")
                if (gid.isNotBlank()) {
                    val model = CloudflareChallengeModel(
                        gid = gid,
                        host = ev.optCleanString("host"),
                        url = ev.optCleanString("url"),
                        taskName = ev.optCleanString("task_name").ifBlank { gid },
                        retried = ev.optBoolean("retried", false),
                    )
                    _state.update { it.copy(cloudflareChallenge = model) }
                }
                refreshTasks()
            }
        }
    }

    fun loadConfigAndI18n() {
        viewModelScope.launch {
            loadConfigAndI18nInternal()
        }
    }

    private suspend fun loadConfigAndI18nInternal() {
        val cfgRes = RisukoBridge.call("get_config")
        val cfg = cfgRes.getOrNull() as? JSONObject ?: JSONObject()
        val bundle = RisukoNotifications.readBundle() ?: JSONObject()
        val map = RisukoNotifications.stringsOf(bundle)
        val locArr = bundle.optJSONArray("locales")
        val locs = buildList {
            if (locArr != null) {
                for (i in 0 until locArr.length()) {
                    val o = locArr.optJSONObject(i) ?: continue
                    add(LocaleOptionModel(o.optString("tag"), o.optString("label")))
                }
            }
        }
        val theme = cfg.optCleanString("theme", "auto")
        val localePref = cfg.optCleanString("locale", "auto").ifBlank { "auto" }
        val legalAccepted = cfg.optBoolean("legal-accepted", false)
        val engineMode = cfg.optCleanString("engine-mode", "MAX")

        _state.update {
            it.copy(
                config = cfg,
                themePref = theme,
                legalAccepted = legalAccepted,
                engineMode = engineMode,
                localePref = localePref,
                locale = bundle.optString("locale", "en-US"),
                isRtl = bundle.optBoolean("rtl", false),
                strings = map,
                availableLocales = locs,
            )
        }
        RisukoNotifications.texts = RisukoUiState(config = cfg, isRtl = bundle.optBoolean("rtl", false), strings = map)
        val app = getApplication<Application>()
        RisukoForegroundService.refreshChannels(app)
        RisukoNotifications.resync(app)
    }

    fun acceptLegal() {
        savePreference(JSONObject().put("legal-accepted", true))
        _state.update { it.copy(legalAccepted = true) }
        MainActivity.requestNotificationPermissionIfActive()
    }

    fun savePreference(patch: JSONObject, onDone: (() -> Unit)? = null) {
        viewModelScope.launch {
            val res = RisukoBridge.call("save_preference", JSONObject().put("patch", patch))
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: _state.value.t("preferences.save-fail-message", "Save failed"))
            } else {
                loadConfigAndI18nInternal()
                onDone?.invoke()
            }
        }
    }

    fun setFilter(filter: String) {
        _state.update { it.copy(filter = filter) }
        refreshTasks()
    }

    fun setSearchQuery(query: String) {
        _state.update { it.copy(searchQuery = query) }
        refreshTasks()
    }

    fun toggleSelectGid(gid: String) {
        _state.update {
            val next = it.selectedGids.toMutableSet()
            if (!next.add(gid)) next.remove(gid)
            it.copy(selectedGids = next)
        }
    }

    fun clearSelection() {
        _state.update { it.copy(selectedGids = emptySet()) }
    }

    fun selectAllVisible() {
        _state.update { it.copy(selectedGids = it.tasks.map { t -> t.gid }.toSet()) }
    }

    fun refreshTasks() {
        refreshRequests.trySend(Unit)
    }

    private suspend fun refreshTasksInternal() {
        val s = _state.value
        val params = JSONObject()
            .put("view", s.filter)
            .put("filterText", s.searchQuery)
        val res = RisukoBridge.call("list_tasks", params).getOrNull() as? JSONObject ?: return
        val parsedTasks = withContext(Dispatchers.Default) { parseTaskList(res.optJSONArray("tasks")) }
        val counts = parseCounts(res.optJSONObject("counts"))
        val dl = res.optLong("downloadSpeed", s.downloadSpeed)
        val ul = res.optLong("uploadSpeed", s.uploadSpeed)
        val rawProg = res.optDouble("overallProgress", -1.0)
        _state.update {
            it.copy(
                tasks = parsedTasks,
                listReads = it.listReads + 1,
                counts = counts,
                downloadSpeed = dl,
                uploadSpeed = ul,
                overallProgress = rawProg,
            )
        }
        RisukoNotifications.sync(getApplication(), counts, rawProg, dl, ul)
    }

    fun addUris(
        uris: List<String>,
        outs: List<String>?,
        options: JSONObject,
        mirrorMode: Boolean = false,
        onDone: (Boolean) -> Unit,
    ) {
        viewModelScope.launch {
            val params = JSONObject()
                .put("uris", JSONArray(uris))
                .put("options", options)
                .put("mirrorMode", mirrorMode)
            if (!outs.isNullOrEmpty()) {
                params.put("outs", JSONArray(outs))
            }
            val res = RisukoBridge.call("add_uri", params)
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: "Add task failed")
                onDone(false)
            } else {
                notifyForegroundActivityStarted()
                refreshTasks()
                onDone(true)
            }
        }
    }

    fun addLocalMetadataFiles(paths: List<String>, options: JSONObject, onDone: (Boolean) -> Unit) {
        viewModelScope.launch {
            val torrents = paths.filter {
                val lower = it.lowercase(Locale.ROOT)
                lower.endsWith(".torrent") || (!lower.endsWith(".nzb") && !lower.endsWith(".meta4") && !lower.endsWith(".metalink"))
            }
            val nzbs = paths.filter { it.lowercase(Locale.ROOT).endsWith(".nzb") }
            val metalinks = paths.filter {
                val lower = it.lowercase(Locale.ROOT)
                lower.endsWith(".meta4") || lower.endsWith(".metalink")
            }
            val errors = mutableListOf<String>()
            var addedAny = false
            suspend fun submitBatch(method: String, batch: List<String>) {
                if (batch.isEmpty()) return
                val res = RisukoBridge.call(method, JSONObject().put("paths", JSONArray(batch)).put("options", options))
                if (res.isFailure) {
                    errors.add(res.exceptionOrNull()?.message ?: "Add task failed")
                    return
                }
                val arr = res.getOrNull() as? JSONArray
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        val item = arr.optJSONObject(i) ?: continue
                        val itemErr = item.optNullableString("error")
                        if (itemErr != null) {
                            errors.add(itemErr)
                        } else if (item.optNullableString("gid") != null) {
                            addedAny = true
                        }
                    }
                } else {
                    addedAny = true
                }
            }
            submitBatch("add_torrent_files", torrents)
            submitBatch("add_nzb_files", nzbs)
            submitBatch("add_metalink_files", metalinks)
            if (addedAny) {
                notifyForegroundActivityStarted()
                refreshTasks()
            }
            if (errors.isNotEmpty()) {
                showToast(errors.joinToString("\n"))
                onDone(false)
            } else {
                onDone(true)
            }
        }
    }

    fun pauseOrResumeTask(task: TaskItemModel) {
        viewModelScope.launch {
            val (method, resuming) = when {
                task.status == "active" && task.isSeeding -> "stop_seeding" to false
                task.status == "active" || task.status == "waiting" -> "pause_task" to false
                task.status == "scheduled" -> "start_task_now" to true
                task.status == "removed" -> "restart_task" to true
                else -> "unpause_task" to true
            }
            val res = RisukoBridge.call(method, JSONObject().put("gid", task.gid))
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: "Action failed")
            } else if (resuming) {
                notifyForegroundActivityStarted()
            }
            refreshTasks()
        }
    }

    fun restartTask(gid: String) {
        viewModelScope.launch {
            val res = RisukoBridge.call("restart_task", JSONObject().put("gid", gid))
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: "Restart failed")
            } else {
                notifyForegroundActivityStarted()
            }
            refreshTasks()
        }
    }

    fun checkTaskFiles(gid: String, name: String) {
        viewModelScope.launch {
            val s = _state.value
            // Told first, since a small torrent is checked before the call returns
            showToast(s.tArgs("task.check-files-message", "Checking the files of {{taskName}}", "taskName" to name))
            val res = RisukoBridge.call("check_task_files", JSONObject().put("gid", gid))
            if (res.isFailure) {
                val failed = s.tArgs(
                    "task.check-files-fail",
                    "Couldn't check the files of \"{{taskName}}\"",
                    "taskName" to name,
                )
                showToast(listOfNotNull(failed, res.exceptionOrNull()?.message).joinToString(": "))
            } else {
                notifyForegroundActivityStarted()
            }
            refreshTasks()
        }
    }

    fun removeTasks(gids: List<String>, deleteFiles: Boolean) {
        viewModelScope.launch {
            RisukoBridge.call(
                "batch_remove",
                JSONObject().put("gids", JSONArray(gids)).put("deleteFiles", deleteFiles),
            )
            clearSelection()
            refreshTasks()
        }
    }

    fun batchPauseSelected() {
        viewModelScope.launch {
            val gids = _state.value.selectedGids.toList()
            RisukoBridge.call("batch_pause", JSONObject().put("gids", JSONArray(gids)))
            clearSelection()
            refreshTasks()
        }
    }

    fun batchResumeSelected() {
        viewModelScope.launch {
            val gids = _state.value.selectedGids.toList()
            RisukoBridge.call("batch_resume", JSONObject().put("gids", JSONArray(gids)))
            clearSelection()
            refreshTasks()
        }
    }

    fun pauseAll() = simpleAction("pause_all")
    fun resumeAll() = simpleAction("unpause_all")

    fun toggleEngineMode() {
        viewModelScope.launch {
            val res = RisukoBridge.call("toggle_engine_mode")
            val mode = res.getOrNull()?.toString()?.trim('"')
            if (!mode.isNullOrBlank()) {
                _state.update { it.copy(engineMode = mode) }
            }
        }
    }

    fun startMissedSchedules(gids: List<String>) {
        viewModelScope.launch {
            for (g in gids) {
                RisukoBridge.call("start_task_now", JSONObject().put("gid", g))
            }
            _state.update { it.copy(missedScheduleGids = emptyList()) }
            refreshTasks()
        }
    }

    fun dismissMissedSchedules() {
        _state.update { it.copy(missedScheduleGids = emptyList()) }
    }

    fun dismissCloudflareChallenge(skipHost: Boolean = false) {
        val current = _state.value.cloudflareChallenge
        _state.update { it.copy(cloudflareChallenge = null) }
        if (skipHost && current != null && current.host.isNotBlank()) {
            viewModelScope.launch {
                RisukoBridge.call("skip_cloudflare_host", JSONObject().put("host", current.host))
            }
        }
    }

    fun retryCloudflareWithCookies(
        gid: String,
        cookieHeader: String,
        userAgent: String,
        persist: Boolean,
        onDone: (Boolean) -> Unit,
    ) {
        viewModelScope.launch {
            val payload = JSONObject()
                .put("cookie", cookieHeader.trim())
                .put("persist", persist)
            if (userAgent.isNotBlank()) {
                payload.put("userAgent", userAgent.trim())
            }
            val res = RisukoBridge.call(
                "retry_with_cookies",
                JSONObject().put("gid", gid).put("payload", payload),
            )
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: _state.value.t("task.cloudflare-retry-failed", "Retry failed"))
                onDone(false)
            } else {
                _state.update { it.copy(cloudflareChallenge = null) }
                notifyForegroundActivityStarted()
                refreshTasks()
                onDone(true)
            }
        }
    }

    fun refreshShares() {
        shareRequests.trySend(Unit)
    }

    private suspend fun refreshSharesInternal() {
        val snapshotGen = currentShareSendGeneration()
        val arr = RisukoBridge.call("share_list").getOrNull() as? JSONArray ?: return
        // JSONObject compares by identity, so unchanged data would still recompose
        val json = arr.toString()
        val unchanged = json == appliedShares
        if (unchanged && !hasStagedShares()) return
        val list = buildList {
            for (i in 0 until arr.length()) {
                arr.optJSONObject(i)?.let { add(it) }
            }
        }
        reconcileStagedShares(list, snapshotGen)
        if (unchanged) return
        appliedShares = json
        _state.update { it.copy(shareTransfers = list) }
    }

    fun startShareSend(paths: List<String>, onDone: (() -> Unit)? = null) {
        viewModelScope.launch {
            beginShareSend()
            var finished = false
            val stagingDir = File(getApplication<Application>().cacheDir, "share-staging")
            val staged = stagedCopies(paths, stagingDir)
            try {
                val res = RisukoBridge.call("share_start_send", JSONObject().put("paths", JSONArray(paths)))
                onDone?.invoke()
                val sent = res.getOrNull() as? JSONObject
                val id = sent?.optNullableString("id")
                val status = sent?.optCleanString("status").orEmpty()
                finished = true
                deleteStagedFiles(finishShareSend(id, status, staged))
                res.onFailure { showToast(it.message ?: _state.value.t("share.status-error", "Failed")) }
                refreshShares()
            } finally {
                if (!finished) {
                    val stale = finishShareSend(null, "", staged)
                    withContext(NonCancellable + Dispatchers.IO) {
                        stale.forEach {
                            try {
                                it.delete()
                            } catch (_: SecurityException) {
                            }
                        }
                    }
                }
            }
        }
    }

    fun cancelShare(id: String) {
        viewModelScope.launch {
            markShareCancelled(id)
            RisukoBridge.call("share_cancel", JSONObject().put("id", id))
            deleteStagedFiles(removeTrackedShare(id))
            refreshShares()
        }
    }

    fun removeShare(id: String) {
        viewModelScope.launch {
            markShareCancelled(id)
            RisukoBridge.call("share_remove", JSONObject().put("id", id))
            deleteStagedFiles(removeTrackedShare(id))
            refreshShares()
        }
    }

    fun refreshStats(preset: String = statsPreset) {
        statsPreset = preset
        statsJob?.cancel()
        statsJob = viewModelScope.launch {
            val params = JSONObject().put("preset", preset)
            val data = RisukoBridge.call("get_stats_timeline", params).getOrNull() as? JSONObject
            _state.update { it.copy(statsView = data) }
        }
    }

    fun runHealthChecks(slowProbes: Boolean) {
        viewModelScope.launch {
            val params = JSONObject().put("slowProbes", slowProbes).put("sleepInhibitActive", KeepAwake.held)
            val rep = RisukoBridge.call("run_health_checks", params).getOrNull() as? JSONObject
            _state.update { it.copy(healthReport = rep) }
        }
    }

    fun loadLogs(selectedFile: String? = null, level: String? = null, search: String? = null) {
        loadLogsJob?.cancel()
        loadLogsJob = viewModelScope.launch {
            if (!search.isNullOrBlank()) {
                delay(200)
            }
            val arr = RisukoBridge.call("list_log_files").getOrNull() as? JSONArray
            val files = buildList {
                if (arr != null) {
                    for (i in 0 until arr.length()) arr.optJSONObject(i)?.let { add(it) }
                }
            }
            val target = selectedFile ?: files.firstOrNull()?.optString("name")
            val entries = if (!target.isNullOrBlank()) {
                val p = JSONObject().put("name", target)
                if (!level.isNullOrBlank()) p.put("levels", JSONArray(listOf(level)))
                if (!search.isNullOrBlank()) p.put("search", search)
                val res = RisukoBridge.call("read_log_file", p).getOrNull() as? JSONObject
                val eArr = res?.optJSONArray("entries")
                buildList {
                    if (eArr != null) {
                        for (i in 0 until eArr.length()) eArr.optJSONObject(i)?.let { add(it) }
                    }
                }
            } else emptyList()
            _state.update { it.copy(logFiles = files, logEntries = entries) }
        }
    }

    fun refreshAuth() {
        viewModelScope.launch {
            val snap = RisukoBridge.call("auth_snapshot").getOrNull() as? JSONObject ?: return@launch
            val user = snap.optJSONObject("user")
            val label = user?.optNullableString("email")
                ?: user?.optNullableString("githubUsername")
            _state.update { it.copy(isLoggedIn = snap.optBoolean("isLoggedIn"), userLabel = label) }
        }
    }

    fun syncNow(onDone: (() -> Unit)? = null) {
        viewModelScope.launch {
            val res = RisukoBridge.call("sync_now", JSONObject().put("forceRestore", false))
            onDone?.invoke()
            // Other categories may have synced before one failed
            loadConfigAndI18nInternal()
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: _state.value.t("sync.cloud-sync-fail", "Sync failed"))
            } else {
                showToast(_state.value.t("sync.cloud-sync-success", "Settings synced successfully"))
            }
        }
    }

    fun stopEngine(onStopped: (() -> Unit)? = null) {
        viewModelScope.launch {
            RisukoBridge.call("stop_engine")
            RisukoForegroundService.hide(getApplication())
            onStopped?.invoke()
        }
    }

    fun handleIncomingUri(uri: String) {
        val ready = synchronized(pendingUris) {
            if (!isBooted) {
                pendingUris.add(uri)
                false
            } else {
                true
            }
        }
        if (ready) {
            processIncomingUri(uri)
        }
    }

    fun handleIncomingFiles(files: List<String>) {
        if (files.isEmpty()) return
        val ready = synchronized(pendingUris) {
            if (!isBooted) {
                pendingFiles.addAll(files)
                false
            } else {
                true
            }
        }
        if (ready) {
            processIncomingFiles(files)
        }
    }

    private fun processIncomingFiles(files: List<String>) {
        _state.update { it.copy(pendingAddFiles = (it.pendingAddFiles + files).distinct()) }
    }

    private fun processIncomingUri(uri: String) {
        val lower = uri.lowercase(Locale.ROOT)
        when {
            lower.startsWith("risuko://auth") -> {
                val code = android.net.Uri.parse(uri).getQueryParameter("code")
                if (!code.isNullOrBlank()) {
                    viewModelScope.launch {
                        val res = RisukoBridge.call("complete_github_login", JSONObject().put("code", code))
                        val outcome = (res.getOrNull() as? String)?.trim()?.lowercase(Locale.ROOT)
                        refreshAuth()
                        when (outcome) {
                            "signed-in" -> {
                                loadConfigAndI18nInternal()
                                showToast(_state.value.t("sync.login-verify-success", "Logged in successfully"))
                            }
                            else -> {
                                showToast(_state.value.t("sync.login-link-fail", "Sign-in link expired or invalid"))
                            }
                        }
                    }
                }
            }
            lower.startsWith("risuko://share/") -> {
                _state.update { it.copy(pendingShareCode = uri) }
            }
            lower.startsWith("content://") || lower.endsWith(".torrent") || lower.endsWith(".nzb") || lower.endsWith(".meta4") || lower.endsWith(".metalink") -> {
                processIncomingFiles(listOf(uri))
            }
            else -> {
                _state.update { it.copy(pendingAddUri = uri) }
            }
        }
    }

    fun consumePendingIntents() {
        _state.update { it.copy(pendingAddUri = null, pendingAddFiles = emptyList(), pendingShareCode = null) }
    }

    fun setDynamicColor(enabled: Boolean) {
        uiPrefs.edit().putBoolean("dynamic_color", enabled).apply()
        _state.update { it.copy(dynamicColor = enabled) }
    }

    fun showToast(msg: String) {
        _state.update { it.copy(toastMessage = msg) }
    }

    fun clearToast() {
        _state.update { it.copy(toastMessage = null) }
    }

    private fun simpleAction(method: String) {
        viewModelScope.launch {
            RisukoBridge.call(method)
            refreshTasks()
        }
    }

    companion object {
        private val LIVE_SHARE_STATUSES = setOf("preparing", "waiting", "connecting", "transferring")

        private data class StagedShare(val generation: Long, val files: List<File>)

        private val stagedLock = Any()
        private val stagedByShare = HashMap<String, StagedShare>()
        private val cancelledShares = HashSet<String>()
        private var pendingShareSends = 0
        private var shareSendGeneration = 0L

        internal fun filesBeingShared(): Set<File> =
            synchronized(stagedLock) { stagedByShare.values.flatMap { it.files }.toSet() }

        internal fun hasStagedShares(): Boolean =
            synchronized(stagedLock) { stagedByShare.isNotEmpty() }

        internal fun currentShareSendGeneration(): Long =
            synchronized(stagedLock) { shareSendGeneration }

        internal fun beginShareSend() {
            synchronized(stagedLock) { pendingShareSends += 1 }
        }

        internal fun finishShareSend(id: String?, status: String, staged: List<File>): List<File> =
            synchronized(stagedLock) {
                pendingShareSends = (pendingShareSends - 1).coerceAtLeast(0)
                val cancelled = id != null && cancelledShares.remove(id)
                if (pendingShareSends == 0) {
                    cancelledShares.clear()
                }
                if (id == null || cancelled || status !in LIVE_SHARE_STATUSES) {
                    staged
                } else {
                    if (staged.isNotEmpty()) {
                        shareSendGeneration += 1
                        stagedByShare[id] = StagedShare(shareSendGeneration, staged)
                    }
                    emptyList()
                }
            }

        internal fun markShareCancelled(id: String) {
            synchronized(stagedLock) {
                if (id !in stagedByShare && pendingShareSends > 0) {
                    cancelledShares.add(id)
                }
            }
        }

        internal fun removeTrackedShare(id: String): List<File> =
            synchronized(stagedLock) {
                stagedByShare.remove(id)?.files.orEmpty()
            }

        internal fun pruneStagedShares(
            liveTransfers: List<JSONObject>,
            snapshotGen: Long = Long.MAX_VALUE,
        ): List<File> {
            val liveIds = liveTransfers.mapNotNullTo(HashSet()) { tr ->
                tr.optNullableString("id")?.takeIf { tr.optCleanString("status") in LIVE_SHARE_STATUSES }
            }
            return synchronized(stagedLock) {
                val stale = mutableListOf<File>()
                val iter = stagedByShare.entries.iterator()
                while (iter.hasNext()) {
                    val (id, entry) = iter.next()
                    if (entry.generation <= snapshotGen && id !in liveIds) {
                        stale.addAll(entry.files)
                        iter.remove()
                    }
                }
                stale
            }
        }

        internal suspend fun reconcileStagedShares(
            liveTransfers: List<JSONObject>,
            snapshotGen: Long = Long.MAX_VALUE,
        ) {
            deleteStagedFiles(pruneStagedShares(liveTransfers, snapshotGen))
        }

        internal suspend fun deleteStagedFiles(files: List<File>) {
            if (files.isEmpty()) return
            withContext(Dispatchers.IO) {
                files.forEach {
                    try {
                        it.delete()
                    } catch (_: SecurityException) {
                    }
                }
            }
        }

        internal fun resetStagedSharesForTest() {
            synchronized(stagedLock) {
                stagedByShare.clear()
                cancelledShares.clear()
                pendingShareSends = 0
                shareSendGeneration = 0L
            }
        }

        internal fun stagedCopies(paths: List<String>, stagingDir: File): List<File> =
            paths.map(::File).filter { it.parentFile == stagingDir }

        internal fun checkedFilesText(texts: RisukoUiState, ev: JSONObject): String {
            val missing = ev.optLong("missing", 0L)
            val (key, fallback) = when {
                missing <= 0L -> "task.check-files-complete" to "The files of {{taskName}} are complete"
                ev.optBoolean("paused", false) ->
                    "task.check-files-missing" to "{{taskName}}: {{size}} missing or damaged"
                else ->
                    "task.check-files-damaged" to "{{taskName}}: {{size}} missing or damaged, downloading it again"
            }
            return texts.tArgs(key, fallback, "taskName" to ev.optCleanString("name"), "size" to formatBytes(missing))
        }

        fun parseCounts(obj: JSONObject?): TaskCountsModel {
            if (obj == null) return TaskCountsModel()
            return TaskCountsModel(
                all = obj.optInt("all"),
                active = obj.optInt("active"),
                waiting = obj.optInt("waiting"),
                paused = obj.optInt("paused"),
                scheduled = obj.optInt("scheduled"),
                missed = obj.optInt("missed"),
                completed = obj.optInt("completed"),
                stopped = obj.optInt("stopped"),
                retrying = obj.optInt("retrying"),
                checking = obj.optInt("checking"),
            )
        }

        fun parseTaskList(arr: JSONArray?): List<TaskItemModel> {
            if (arr == null) return emptyList()
            val out = ArrayList<TaskItemModel>(arr.length())
            for (i in 0 until arr.length()) {
                val obj = arr.optJSONObject(i) ?: continue
                val gid = obj.optCleanString("gid")
                val status = obj.optCleanString("status")
                val btName = obj.optJSONObject("bittorrent")?.optJSONObject("info")?.optNullableString("name")
                val files = obj.optJSONArray("files")
                val firstFile = files?.optJSONObject(0)
                val firstPath = firstFile?.optNullableString("path")
                val firstUri = firstFile?.optJSONArray("uris")?.optJSONObject(0)?.optNullableString("uri")
                val pathName = firstPath?.let { File(it).name.removeSuffix(".part") }?.takeIf { it.isNotBlank() && it != "null" }
                val name = when {
                    !btName.isNullOrBlank() -> btName
                    !pathName.isNullOrBlank() -> pathName
                    !firstUri.isNullOrBlank() -> firstUri
                    else -> gid
                }
                val kind = obj.optCleanString("kind").lowercase(Locale.ROOT)
                val uriLower = firstUri?.lowercase(Locale.ROOT).orEmpty()
                val protocol = when (kind) {
                    "torrent" -> if (uriLower.startsWith("magnet:")) "Magnet" else "BT"
                    "ed2k" -> "eD2K"
                    "usenet" -> "Usenet"
                    "ftp" -> when {
                        uriLower.startsWith("sftp://") -> "SFTP"
                        uriLower.startsWith("ftps://") -> "FTPS"
                        else -> "FTP"
                    }
                    "m3u8" -> "HLS"
                    "metalink" -> "Metalink"
                    "media" -> "Media"
                    "adc" -> "ADC"
                    "gnutella" -> "Gnutella"
                    "g2" -> "G2"
                    "slsk" -> "Soulseek"
                    "http" -> "HTTP"
                    else -> when {
                        obj.has("bittorrent") && !obj.isNull("bittorrent") -> "BT"
                        obj.has("ed2k") && !obj.isNull("ed2k") -> "eD2K"
                        obj.has("usenet") && !obj.isNull("usenet") -> "Usenet"
                        uriLower.startsWith("magnet:") -> "Magnet"
                        uriLower.startsWith("sftp://") -> "SFTP"
                        uriLower.startsWith("ftps://") -> "FTPS"
                        uriLower.startsWith("ftp://") -> "FTP"
                        uriLower.startsWith("slsk://") -> "Soulseek"
                        else -> "HTTP"
                    }
                }
                val dir = obj.optCleanString("dir")
                val totalLength = obj.optCleanString("totalLength", "0").toLongOrNull() ?: obj.optLong("totalLength", 0L)
                val completedLength = obj.optCleanString("completedLength", "0").toLongOrNull() ?: obj.optLong("completedLength", 0L)
                val hasBt = kind == "torrent" || (obj.has("bittorrent") && !obj.isNull("bittorrent"))
                val isDone = status == "active" && hasBt && totalLength > 0L && completedLength >= totalLength
                val isSeeding = obj.verifiedLength == null && (obj.optBoolean("seeding", false) || isDone)
                out.add(
                    TaskItemModel(
                        gid = gid,
                        name = name,
                        status = status,
                        protocol = protocol,
                        totalLength = totalLength,
                        completedLength = completedLength,
                        downloadSpeed = obj.optCleanString("downloadSpeed", "0").toLongOrNull() ?: obj.optLong("downloadSpeed", 0L),
                        uploadSpeed = obj.optCleanString("uploadSpeed", "0").toLongOrNull() ?: obj.optLong("uploadSpeed", 0L),
                        dir = dir,
                        primaryPath = firstPath ?: dir.takeIf { it.isNotBlank() },
                        errorMessage = obj.optNullableString("errorMessage"),
                        isSeeding = isSeeding,
                        verifiedLength = obj.verifiedLength,
                        startAt = obj.optCleanString("startAt").toLongOrNull()?.takeIf { status == "scheduled" },
                        raw = obj,
                    ),
                )
            }
            return out
        }

        fun extractShareIdFromLink(raw: String): String? {
            val trimmed = raw.trim()
            val lower = trimmed.lowercase(Locale.ROOT)
            val marker = "risuko://share/"
            val idx = lower.indexOf(marker)
            if (idx >= 0) {
                val seg = trimmed.substring(idx + marker.length)
                    .split('/', '?', '#')
                    .firstOrNull()
                    ?.trim()
                    .orEmpty()
                return seg.takeIf { it.isNotEmpty() }
            }
            return null
        }

        fun formatBytes(bytes: Long): String {
            if (bytes < 1024L) return "${bytes} B"
            val kb = bytes / 1024.0
            if (kb < 1024.0) return String.format(Locale.US, "%.1f KB", kb)
            val mb = kb / 1024.0
            if (mb < 1024.0) return String.format(Locale.US, "%.1f MB", mb)
            return String.format(Locale.US, "%.2f GB", mb / 1024.0)
        }
    }
}
