package app.risuko.mobile.bridge

import android.app.Application
import android.os.Environment
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import app.risuko.mobile.MainActivity
import app.risuko.mobile.RisukoForegroundService
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

data class TaskCountsModel(
    val all: Int = 0,
    val active: Int = 0,
    val waiting: Int = 0,
    val scheduled: Int = 0,
    val completed: Int = 0,
    val stopped: Int = 0,
)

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
    val raw: JSONObject,
) {
    val progress: Float
        get() = when {
            totalLength > 0L -> (completedLength.toDouble() / totalLength.toDouble()).toFloat().coerceIn(0f, 1f)
            status == "complete" -> 1f
            else -> 0f
        }
}

data class LocaleOptionModel(
    val tag: String,
    val label: String,
    val rtl: Boolean,
)

data class RisukoUiState(
    val initialized: Boolean = false,
    val legalAccepted: Boolean = true,
    val filter: String = "all",
    val sortBy: String = "default",
    val sortDesc: Boolean = true,
    val searchQuery: String = "",
    val selectedTag: String = "",
    val tasks: List<TaskItemModel> = emptyList(),
    val counts: TaskCountsModel = TaskCountsModel(),
    val tags: List<String> = emptyList(),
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
    val pendingAddUri: String? = null,
    val pendingAddFiles: List<String> = emptyList(),
    val pendingShareCode: String? = null,
    val toastMessage: String? = null,
) {
    fun t(key: String, fallback: String = key): String =
        strings[key]?.takeIf { it.isNotBlank() } ?: fallback

    fun tArgs(key: String, fallback: String, vararg args: Pair<String, Any?>): String {
        var out = t(key, fallback)
        for ((name, value) in args) {
            val v = value?.toString().orEmpty()
            out = out.replace("{{$name}}", v).replace("{{ $name }}", v)
        }
        return out
    }
}

class RisukoViewModel(application: Application) : AndroidViewModel(application) {
    private val _state = MutableStateFlow(RisukoUiState())
    val state: StateFlow<RisukoUiState> = _state.asStateFlow()
    private val pendingUris = mutableListOf<String>()

    init {
        boot()
    }

    private fun boot() {
        viewModelScope.launch {
            val app = getApplication<Application>()
            val downloadsDir = Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)
                ?.let { File(it, "Risuko") }
                ?.absolutePath
                ?: File(app.getExternalFilesDir(null) ?: app.filesDir, "Downloads").absolutePath

            val initRes = RisukoBridge.init(
                context = app.applicationContext,
                filesDir = app.filesDir.absolutePath,
                cacheDir = app.cacheDir.absolutePath,
                defaultDownloadDir = downloadsDir,
            )
            if (initRes.isFailure) {
                showToast(initRes.exceptionOrNull()?.message ?: "Engine init failed")
                return@launch
            }
            loadConfigAndI18n()
            refreshAuth()
            refreshTasks()
            refreshShares()
            _state.update { it.copy(initialized = true) }

            val queued = synchronized(pendingUris) {
                val copy = pendingUris.toList()
                pendingUris.clear()
                copy
            }
            for (uri in queued) {
                processIncomingUri(uri)
            }

            launch {
                RisukoBridge.events.collect { ev -> handleCoreEvent(ev) }
            }
            launch {
                while (true) {
                    delay(1500)
                    val s = _state.value
                    if (s.counts.active > 0 || s.counts.waiting > 0) {
                        refreshTasks()
                    }
                }
            }
            launch {
                while (true) {
                    delay(500)
                    val hasActiveShare = _state.value.shareTransfers.any { tr ->
                        tr.optCleanString("status") in setOf("preparing", "waiting", "connecting", "transferring")
                    }
                    if (hasActiveShare) {
                        refreshShares()
                    }
                }
            }
        }
    }

    private fun handleCoreEvent(ev: JSONObject) {
        when (ev.optCleanString("kind")) {
            "global-stat-updated" -> {
                val dl = ev.optLong("download_speed", 0L)
                val ul = ev.optLong("upload_speed", 0L)
                val active = ev.optInt("num_active", 0)
                val prog = (ev.optDouble("progress", 0.0) * 100.0).toInt().coerceIn(0, 100)
                _state.update { it.copy(downloadSpeed = dl, uploadSpeed = ul, overallProgress = ev.optDouble("progress", 0.0)) }
                val app = getApplication<Application>()
                if (active > 0) {
                    MainActivity.requestNotificationPermissionIfActive()
                    RisukoForegroundService.show(app, prog, active, "↓ ${formatBytes(dl)}/s  ↑ ${formatBytes(ul)}/s")
                } else {
                    RisukoForegroundService.hide(app)
                }
            }
            "task-list-changed", "download-complete", "download-paused", "download-error" -> {
                refreshTasks()
            }
            "share-updated" -> refreshShares()
            "auth-changed" -> refreshAuth()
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
        }
    }

    fun loadConfigAndI18n() {
        viewModelScope.launch {
            val cfgRes = RisukoBridge.call("get_config")
            val cfg = cfgRes.getOrNull() as? JSONObject ?: JSONObject()
            val systemLocale = java.util.Locale.getDefault().toLanguageTag()
            val bundleRes = RisukoBridge.call(
                "get_i18n_bundle",
                JSONObject().put("systemLocale", systemLocale),
            )
            val bundle = bundleRes.getOrNull() as? JSONObject ?: JSONObject()

            val strObj = bundle.optJSONObject("strings")
            val map = buildMap {
                if (strObj != null) {
                    val keys = strObj.keys()
                    while (keys.hasNext()) {
                        val k = keys.next()
                        put(k, strObj.optString(k))
                    }
                }
            }
            val locArr = bundle.optJSONArray("locales")
            val locs = buildList {
                if (locArr != null) {
                    for (i in 0 until locArr.length()) {
                        val o = locArr.optJSONObject(i) ?: continue
                        add(LocaleOptionModel(o.optString("tag"), o.optString("label"), o.optBoolean("rtl")))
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
        }
    }

    fun acceptLegal() {
        savePreference(JSONObject().put("legal-accepted", true))
        _state.update { it.copy(legalAccepted = true) }
    }

    fun savePreference(patch: JSONObject, onDone: (() -> Unit)? = null) {
        viewModelScope.launch {
            val res = RisukoBridge.call("save_preference", JSONObject().put("patch", patch))
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: _state.value.t("preferences.save-fail-message", "Save failed"))
            } else {
                loadConfigAndI18n()
                onDone?.invoke()
            }
        }
    }

    fun setFilter(filter: String) {
        _state.update { it.copy(filter = filter, selectedTag = "") }
        refreshTasks()
    }

    fun setSearchQuery(query: String) {
        _state.update { it.copy(searchQuery = query) }
        refreshTasks()
    }

    fun setSort(sortBy: String) {
        _state.update {
            if (it.sortBy == sortBy) it.copy(sortDesc = !it.sortDesc)
            else it.copy(sortBy = sortBy, sortDesc = true)
        }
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
        viewModelScope.launch {
            val s = _state.value
            val params = JSONObject()
                .put("view", s.filter)
                .put("filterText", s.searchQuery)
                .put("filterTag", s.selectedTag)
                .put("sortBy", s.sortBy)
                .put("sortDesc", s.sortDesc)
            val res = RisukoBridge.call("list_tasks", params).getOrNull() as? JSONObject ?: return@launch
            val parsedTasks = parseTaskList(res.optJSONArray("tasks"))
            val countsObj = res.optJSONObject("counts")
            val counts = if (countsObj != null) {
                TaskCountsModel(
                    all = countsObj.optInt("all"),
                    active = countsObj.optInt("active"),
                    waiting = countsObj.optInt("waiting"),
                    scheduled = countsObj.optInt("scheduled"),
                    completed = countsObj.optInt("completed"),
                    stopped = countsObj.optInt("stopped"),
                )
            } else TaskCountsModel()
            val tagsArr = res.optJSONArray("tags")
            val tags = buildList {
                if (tagsArr != null) {
                    for (i in 0 until tagsArr.length()) add(tagsArr.optString(i))
                }
            }
            _state.update {
                it.copy(
                    tasks = parsedTasks,
                    counts = counts,
                    tags = tags,
                    downloadSpeed = res.optLong("downloadSpeed", it.downloadSpeed),
                    uploadSpeed = res.optLong("uploadSpeed", it.uploadSpeed),
                    overallProgress = res.optDouble("overallProgress", it.overallProgress),
                )
            }
        }
    }

    fun addUris(uris: List<String>, outs: List<String>?, options: JSONObject, onSuccess: () -> Unit) {
        viewModelScope.launch {
            val params = JSONObject()
                .put("uris", JSONArray(uris))
                .put("options", options)
            if (!outs.isNullOrEmpty()) {
                params.put("outs", JSONArray(outs))
            }
            val res = RisukoBridge.call("add_uri", params)
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: "Add task failed")
            } else {
                refreshTasks()
                onSuccess()
            }
        }
    }

    fun addLocalMetadataFiles(paths: List<String>, options: JSONObject, onSuccess: () -> Unit) {
        viewModelScope.launch {
            val torrents = paths.filter { it.lowercase().endsWith(".torrent") || (!it.lowercase().endsWith(".nzb") && !it.lowercase().endsWith(".meta4") && !it.lowercase().endsWith(".metalink")) }
            val nzbs = paths.filter { it.lowercase().endsWith(".nzb") }
            val metalinks = paths.filter { it.lowercase().endsWith(".meta4") || it.lowercase().endsWith(".metalink") }
            var err: String? = null
            if (torrents.isNotEmpty()) {
                val r = RisukoBridge.call("add_torrent_files", JSONObject().put("paths", JSONArray(torrents)).put("options", options))
                if (r.isFailure) err = r.exceptionOrNull()?.message
            }
            if (nzbs.isNotEmpty()) {
                val r = RisukoBridge.call("add_nzb_files", JSONObject().put("paths", JSONArray(nzbs)).put("options", options))
                if (r.isFailure) err = r.exceptionOrNull()?.message
            }
            if (metalinks.isNotEmpty()) {
                val r = RisukoBridge.call("add_metalink_files", JSONObject().put("paths", JSONArray(metalinks)).put("options", options))
                if (r.isFailure) err = r.exceptionOrNull()?.message
            }
            if (err != null) {
                showToast(err)
            } else {
                refreshTasks()
                onSuccess()
            }
        }
    }

    fun pauseOrResumeTask(task: TaskItemModel) {
        viewModelScope.launch {
            val method = if (task.status == "active" || task.status == "waiting") "pause_task" else "unpause_task"
            RisukoBridge.call(method, JSONObject().put("gid", task.gid))
            refreshTasks()
        }
    }

    fun restartTask(gid: String) {
        viewModelScope.launch {
            RisukoBridge.call("restart_task", JSONObject().put("gid", gid))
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
    fun purgeCompleted() = simpleAction("purge_download_result")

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

    fun refreshShares() {
        viewModelScope.launch {
            val arr = RisukoBridge.call("share_list").getOrNull() as? JSONArray ?: return@launch
            val list = buildList {
                for (i in 0 until arr.length()) {
                    arr.optJSONObject(i)?.let { add(it) }
                }
            }
            _state.update { it.copy(shareTransfers = list) }
        }
    }

    fun startShareSend(paths: List<String>) {
        viewModelScope.launch {
            val res = RisukoBridge.call("share_start_send", JSONObject().put("paths", JSONArray(paths)))
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: "Share failed")
            }
            refreshShares()
        }
    }

    fun cancelShare(id: String) {
        viewModelScope.launch {
            RisukoBridge.call("share_cancel", JSONObject().put("id", id))
            refreshShares()
        }
    }

    fun removeShare(id: String) {
        viewModelScope.launch {
            RisukoBridge.call("share_remove", JSONObject().put("id", id))
            refreshShares()
        }
    }

    fun refreshStats(preset: String = "30d") {
        viewModelScope.launch {
            val params = JSONObject().put("preset", preset)
            val data = RisukoBridge.call("get_stats_timeline", params).getOrNull() as? JSONObject
            _state.update { it.copy(statsView = data) }
        }
    }

    fun runHealthChecks(slowProbes: Boolean) {
        viewModelScope.launch {
            val rep = RisukoBridge.call("run_health_checks", JSONObject().put("slowProbes", slowProbes))
                .getOrNull() as? JSONObject
            _state.update { it.copy(healthReport = rep) }
        }
    }

    fun loadLogs(selectedFile: String? = null, level: String? = null, search: String? = null) {
        viewModelScope.launch {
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

    fun syncNow() {
        viewModelScope.launch {
            val res = RisukoBridge.call("sync_now", JSONObject().put("forceRestore", false))
            if (res.isFailure) {
                showToast(res.exceptionOrNull()?.message ?: _state.value.t("sync.cloud-sync-fail", "Sync failed"))
            } else {
                loadConfigAndI18n()
                showToast(_state.value.t("sync.cloud-sync-success", "Settings synced successfully"))
            }
        }
    }

    fun handleIncomingUri(uri: String) {
        if (!_state.value.initialized) {
            synchronized(pendingUris) {
                pendingUris.add(uri)
            }
            return
        }
        processIncomingUri(uri)
    }

    private fun processIncomingUri(uri: String) {
        val lower = uri.lowercase()
        when {
            lower.startsWith("risuko://auth") -> {
                val code = android.net.Uri.parse(uri).getQueryParameter("code")
                if (!code.isNullOrBlank()) {
                    viewModelScope.launch {
                        val res = RisukoBridge.call("complete_github_login", JSONObject().put("code", code))
                        val outcome = (res.getOrNull() as? String)?.trim()?.lowercase()
                        refreshAuth()
                        when (outcome) {
                            "signed-in" -> {
                                loadConfigAndI18n()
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
                _state.update { it.copy(pendingAddFiles = listOf(uri)) }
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
                val protocol = when {
                    obj.has("bittorrent") && !obj.isNull("bittorrent") -> "BT"
                    obj.has("ed2k") && !obj.isNull("ed2k") -> "eD2K"
                    obj.has("usenet") && !obj.isNull("usenet") -> "Usenet"
                    firstUri?.lowercase()?.startsWith("magnet:") == true -> "Magnet"
                    firstUri?.lowercase()?.startsWith("ftp://") == true -> "FTP"
                    else -> "HTTP"
                }
                val dir = obj.optCleanString("dir")
                out.add(
                    TaskItemModel(
                        gid = gid,
                        name = name,
                        status = status,
                        protocol = protocol,
                        totalLength = obj.optCleanString("totalLength", "0").toLongOrNull() ?: obj.optLong("totalLength", 0L),
                        completedLength = obj.optCleanString("completedLength", "0").toLongOrNull() ?: obj.optLong("completedLength", 0L),
                        downloadSpeed = obj.optCleanString("downloadSpeed", "0").toLongOrNull() ?: obj.optLong("downloadSpeed", 0L),
                        uploadSpeed = obj.optCleanString("uploadSpeed", "0").toLongOrNull() ?: obj.optLong("uploadSpeed", 0L),
                        dir = dir,
                        primaryPath = firstPath ?: dir.takeIf { it.isNotBlank() },
                        errorMessage = obj.optNullableString("errorMessage"),
                        raw = obj,
                    ),
                )
            }
            return out
        }

        fun formatBytes(bytes: Long): String {
            if (bytes < 1024L) return "${bytes} B"
            val kb = bytes / 1024.0
            if (kb < 1024.0) return String.format("%.1f KB", kb)
            val mb = kb / 1024.0
            if (mb < 1024.0) return String.format("%.1f MB", mb)
            return String.format("%.2f GB", mb / 1024.0)
        }
    }
}
