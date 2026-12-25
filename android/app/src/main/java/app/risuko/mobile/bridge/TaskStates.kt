package app.risuko.mobile.bridge

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.async
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.combine
import kotlinx.coroutines.flow.conflate
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch

class TasksState(private val scope: CoroutineScope) {
    private val query_ = MutableStateFlow(TaskQuery())
    val query = query_.asStateFlow()

    private val list_ = MutableStateFlow(TaskList())
    val list = list_.asStateFlow()

    private val selection_ = MutableStateFlow(emptySet<String>())
    val selection = selection_.asStateFlow()

    // One read at a time, so an older answer never replaces a newer one
    suspend fun watch() {
        combine(query_, Repository.changes) { query, _ -> query }
            .conflate()
            .collect { query ->
                Api.listTasks(query).onSuccess { answer ->
                    list_.value = answer
                    // What a filter or a removal took out of sight is not acted on
                    selection_.update { picked -> picked.intersect(answer.tasks.mapTo(HashSet()) { it.gid }) }
                }
            }
    }

    fun setView(view: TaskFilter) = query_.update { it.copy(view = view) }

    fun setSearch(text: String) = query_.update { it.copy(text = text) }

    fun setTag(tag: String) = query_.update { it.copy(tag = tag) }

    fun setSort(sort: TaskSort, isDescending: Boolean) =
        query_.update { it.copy(sort = sort, isDescending = isDescending) }

    fun toggleSelected(gid: String) = selection_.update { if (gid in it) it - gid else it + gid }

    fun selectAll() {
        selection_.value = list_.value.tasks.map { it.gid }.toSet()
    }

    fun clearSelection() {
        selection_.value = emptySet()
    }

    private fun act(startsWork: Boolean = false, action: suspend () -> Result<*>) = scope.launch {
        val result = action()
        result.orSay()
        Repository.changed()
        if (startsWork && result.isSuccess) Repository.sync()
    }

    fun toggle(task: TaskView) {
        val gids = listOf(task.gid)
        when (task.state) {
            TaskState.Seeding -> act { Api.stopSeeding(task.gid) }
            TaskState.Active, TaskState.Checking, TaskState.Waiting -> act { Api.pauseTasks(gids) }
            TaskState.Scheduled -> act(startsWork = true) { Api.startTaskNow(task.gid) }
            TaskState.Error, TaskState.Removed -> restart(task.gid)
            else -> act(startsWork = true) { Api.resumeTasks(gids) }
        }
    }

    fun restart(gid: String) = act(startsWork = true) { Api.restartTask(gid) }

    fun remove(gids: Collection<String>, deleteFiles: Boolean) = act {
        Api.removeTasks(gids, deleteFiles).onSuccess { leftOver ->
            selection_.update { it - gids.toSet() }
            leftOver?.let(Repository::say)
        }
    }

    fun pauseSelected() = act { Api.pauseTasks(selection_.value).onSuccess { clearSelection() } }

    fun resumeSelected() = act(startsWork = true) {
        Api.resumeTasks(selection_.value).onSuccess { clearSelection() }
    }

    fun pauseAll() = act { Api.pauseAll() }

    fun resumeAll() = act(startsWork = true) { Api.resumeAll() }

    fun checkFiles(gid: String, name: String) {
        val texts = Repository.texts.value
        // Told first, since a small torrent is checked before the call returns
        Repository.say(texts.tArgs("task.check-files-message", "Checking the files of {{taskName}}", "taskName" to name))
        scope.launch {
            Api.checkTaskFiles(gid).onFailure {
                val failed = texts.tArgs(
                    "task.check-files-fail",
                    "Couldn't check the files of \"{{taskName}}\"",
                    "taskName" to name,
                )
                Repository.say("$failed: ${it.message.orEmpty()}")
            }.onSuccess { Repository.sync() }
            Repository.changed()
        }
    }

    fun toggleEngineMode() = scope.launch {
        if (Api.toggleEngineMode().orSay() != null) Repository.reload()
    }

    suspend fun startMissed(tasks: List<MissedTask>) {
        Repository.missed.value = emptyList()
        for (task in tasks) Api.startTaskNow(task.gid).orSay()
        Repository.changed()
        Repository.sync()
    }

    fun dismissMissed() {
        Repository.missed.value = emptyList()
    }

    fun dismissChallenge(skipHost: Boolean) {
        val host = Repository.challenge.value?.host.orEmpty()
        Repository.challenge.value = null
        if (skipHost && host.isNotBlank()) act { Api.skipCloudflareHost(host) }
    }

    suspend fun retryWithCookies(gid: String, cookie: String, userAgent: String, keepFor: String?): Boolean {
        Api.retryWithCookies(gid, cookie, userAgent, keepFor).orSay() ?: return false
        Repository.challenge.value = null
        Repository.changed()
        Repository.sync()
        return true
    }

    // Only what changed is sent; answers whether a start was scheduled
    suspend fun edit(
        task: TaskView,
        name: String,
        dir: String,
        options: Map<String, String>,
        delayMinutes: Long?,
    ): Result<Boolean> = scope.async {
        runCatching {
            val set = options.filterValues { it.isNotBlank() }.mapValues { it.value.trim() }
            if (set.isNotEmpty()) Api.changeTaskOptions(task.gid, set).getOrThrow()
            val newName = name.trim().takeIf { it.isNotEmpty() && it != task.name }
            val newDir = dir.trim().takeIf { it.isNotEmpty() && it != task.dir }
            if (newName != null || newDir != null) {
                Api.updateTask(task.gid, out = newName, dir = newDir).getOrThrow()
            }
            val delay = delayMinutes?.takeIf { it > 0 }
            if (delay != null) {
                Api.scheduleTask(task.gid, System.currentTimeMillis() / 1000 + delay * 60).getOrThrow()
            }
            delay != null
        }.also { Repository.changed() }
    }.await()
}

class DetailState(private val gid: String) {
    private val detail_ = MutableStateFlow<TaskDetail?>(null)
    val detail = detail_.asStateFlow()

    private val error_ = MutableStateFlow<String?>(null)
    val error = error_.asStateFlow()

    suspend fun watch() {
        Repository.changes.collect {
            Api.taskDetail(gid)
                .onSuccess {
                    detail_.value = it
                    error_.value = null
                }
                .onFailure { if (detail_.value == null) error_.value = it.message }
        }
    }

    private fun <T> Result<T>.refreshing() = onSuccess { Repository.changed() }

    suspend fun selectFiles(indexes: Set<Int>) =
        Api.changeTaskOptions(gid, mapOf("select-file" to indexes.sorted().joinToString(","))).refreshing()

    suspend fun addTracker(url: String) =
        Api.updateTask(gid, trackers = listOf(url.trim())).refreshing()
}

// What a sheet started is finished even when the sheet is swiped away
class AddState(private val scope: CoroutineScope) {
    suspend fun resolveMagnet(link: String) = Api.resolveMagnet(link)

    suspend fun parseCurlCommand(raw: String) = Api.parseCurlCommand(raw)

    suspend fun countLinks(raw: String): Int = Api.parseLinks(raw).getOrNull()?.size ?: 0

    suspend fun addLinks(raw: String, isMirrors: Boolean, renamePattern: String, options: AddOptions): Result<Unit> =
        scope.async { submitLinks(raw, isMirrors, renamePattern, options) }.await()

    private suspend fun submitLinks(raw: String, isMirrors: Boolean, renamePattern: String, options: AddOptions) =
        runCatching<Unit> {
            val links = Api.parseLinks(raw).getOrThrow()
            check(links.isNotEmpty()) {
                Repository.texts.value.t("task.new-task-uris-required", "Please enter at least one valid resource url")
            }
            val uris = links.map { it.uri }
            if (isMirrors) {
                Api.addMirrors(uris, options.withCurl(links.firstNotNullOfOrNull { it.curl })).getOrThrow()
            } else {
                val names = if (renamePattern.isNotBlank()) {
                    Api.renameOuts(uris.size, renamePattern.trim()).getOrThrow()
                } else {
                    links.map { it.out }.takeIf { outs -> outs.any { it.isNotBlank() } }.orEmpty()
                }
                if (links.all { it.curl == null }) {
                    Api.addLinks(uris, names, options).getOrThrow()
                } else {
                    // Each command has headers of its own
                    val results = links.mapIndexed { index, link ->
                        val name = listOfNotNull(names.getOrNull(index))
                        Api.addLinks(listOf(link.uri), name, options.withCurl(link.curl))
                    }
                    val refusals = results.mapNotNull { it.exceptionOrNull() }
                    if (refusals.size == results.size) throw refusals.first()
                    // Another try would add the others twice, so the sheet closes and the refusal is said
                    refusals.firstOrNull()?.let { Repository.say(it.message.orEmpty()) }
                }
            }
            added()
        }

    suspend fun addFiles(paths: List<String>, options: AddOptions): Result<List<AddedFile>> = scope.async {
        Api.addFiles(paths, options).onSuccess { files -> if (files.any { it.gid != null }) added() }
    }.await()

    private fun AddOptions.withCurl(curl: CurlCommand?) = if (curl == null) {
        this
    } else {
        copy(
            userAgent = curl.userAgent.ifBlank { userAgent },
            referer = curl.referer.ifBlank { referer },
            cookie = curl.cookie.ifBlank { cookie },
            authorization = curl.authorization.ifBlank { authorization },
            proxy = curl.proxy.ifBlank { proxy },
        )
    }

    private suspend fun added() {
        Repository.changed()
        Repository.sync()
    }
}
