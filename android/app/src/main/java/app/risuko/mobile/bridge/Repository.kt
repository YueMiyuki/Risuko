package app.risuko.mobile.bridge

import android.content.Context
import app.risuko.mobile.RisukoForegroundService
import app.risuko.mobile.ScheduleAlarm
import java.io.File
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.NonCancellable
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext

// What the whole process knows: the windows, the service and the alarm all read it
object Repository {
    private val config_ = MutableStateFlow(AppConfig())
    val config = config_.asStateFlow()

    private val texts_ = MutableStateFlow(Texts())
    val texts = texts_.asStateFlow()

    private val palettes_ = MutableStateFlow<Palettes?>(null)
    val palettes = palettes_.asStateFlow()

    private val stat_ = MutableStateFlow<StatUpdate?>(null)
    val stat = stat_.asStateFlow()

    private val shares_ = MutableStateFlow(emptyList<ShareTransfer>())
    val shares = shares_.asStateFlow()

    private val account_ = MutableStateFlow(Account())
    val account = account_.asStateFlow()

    private val changes_ = MutableStateFlow(0L)

    // Counts up whenever a task list or a task may read differently
    val changes = changes_.asStateFlow()

    val message = MutableStateFlow<String?>(null)
    val missed = MutableStateFlow(emptyList<MissedTask>())
    val challenge = MutableStateFlow<CoreEvent.CloudflareChallenge?>(null)

    var isAwake = false
        private set

    private var app: Context? = null
    private val scope by lazy { CoroutineScope(Dispatchers.Main.immediate) }
    private val listChanges = Channel<Int>(Channel.CONFLATED)
    private val shareChanges = Channel<Unit>(Channel.CONFLATED)
    private val staged = mutableSetOf<File>()
    private var sends = 0
    private var sendsRunning = 0

    // Immediate, so it is subscribed before the engine emits: events are not replayed
    fun start(context: Context) {
        if (app != null) return
        val app = context.applicationContext.also { app = it }
        scope.launch { RisukoBridge.events.collect { handle(app, it) } }
        scope.launch {
            for (change in listChanges) {
                if (ScheduleAlarm.refresh(app)) RisukoNotifications.startsRead(app, change)
            }
        }
        scope.launch {
            for (change in shareChanges) {
                readShares(app)
                delay(250)
            }
        }
    }

    suspend fun boot(context: Context, isOpened: Boolean): Result<Unit> {
        start(context)
        return RisukoBridge.start(context, isOpened).onSuccess { reload() }
    }

    suspend fun reload() {
        Api.palettes().onSuccess { palettes_.value = it }
        Api.config().onSuccess { config_.value = it }
        Api.texts().onSuccess {
            texts_.value = Texts(it.strings, it.isRtl, it.locale, it.languages)
        }
        app?.let {
            RisukoForegroundService.refreshChannels(it)
            RisukoNotifications.update(it)
        }
    }

    fun say(text: String) {
        message.value = text
    }

    fun changed() {
        changes_.update { it + 1 }
    }

    // For the moment an action started work, while the app may still start a service
    suspend fun sync(): Boolean {
        val list = Api.listTasks(TaskQuery(TaskFilter.Active)).getOrNull() ?: return false
        stat_.value = list.stat
        app?.let(RisukoNotifications::update)
        return true
    }

    // The engine is gone, and with it everything it would report
    fun forgetEngine() {
        stat_.value = null
        isAwake = false
        app?.let(RisukoForegroundService::hide)
    }

    suspend fun readAccount() {
        Api.account().onSuccess { account_.value = it }
    }

    fun readShares() {
        shareChanges.trySend(Unit)
    }

    suspend fun sendShare(paths: List<String>, stagingDir: File): Result<ShareTransfer> {
        val copies = paths.map(::File).filter { it.parentFile == stagingDir }
        staged.addAll(copies)
        sends++
        sendsRunning++
        return try {
            withContext(NonCancellable) { Api.shareStartSend(paths) }
        } finally {
            sendsRunning--
            sends++
            readShares()
        }
    }

    fun stagedFiles(): Set<File> = staged.toSet()

    private suspend fun readShares(app: Context) {
        val sendsBefore = sends
        val list = Api.shareList().getOrNull() ?: return
        shares_.value = list
        RisukoNotifications.update(app)
        // A list read while a send started or ended may lack it
        if (sends != sendsBefore || sendsRunning > 0 || list.any { it.status.isLive }) return
        val unused = staged.toList()
        staged.clear()
        withContext(Dispatchers.IO) { unused.forEach { it.delete() } }
    }

    private fun handle(app: Context, event: CoreEvent) {
        when (event) {
            is CoreEvent.TaskListChanged -> {
                changed()
                listChanges.trySend(RisukoNotifications.listChanged())
            }
            is CoreEvent.StatUpdated -> {
                stat_.value = event.stat
                val counts = event.stat.counts
                if (counts.active > 0 || counts.waiting > counts.paused) changed()
                RisukoNotifications.update(app)
            }
            is CoreEvent.KeepAwake -> {
                isAwake = event.isAwake
                RisukoNotifications.update(app)
            }
            is CoreEvent.DownloadComplete, is CoreEvent.DownloadFailed -> RisukoNotifications.tell(app, event)
            is CoreEvent.FilesChecked -> say(checkedFilesText(texts.value, event))
            is CoreEvent.CloudflareChallenge -> {
                challenge.value = event
                changed()
            }
            is CoreEvent.MissedSchedules -> if (event.tasks.isNotEmpty()) missed.value = event.tasks
            is CoreEvent.ShareUpdated -> readShares()
            is CoreEvent.AuthChanged -> scope.launch { readAccount() }
            is CoreEvent.PreferencesChanged -> scope.launch { reload() }
        }
    }
}

fun <T> Result<T>.orSay(): T? = onFailure { Repository.say(it.message.orEmpty()) }.getOrNull()
