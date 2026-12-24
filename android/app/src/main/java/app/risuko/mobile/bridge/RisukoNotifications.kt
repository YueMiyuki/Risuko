package app.risuko.mobile.bridge

import android.content.Context
import app.risuko.mobile.KeepAwake
import app.risuko.mobile.MainActivity
import app.risuko.mobile.RisukoForegroundService
import app.risuko.mobile.ScheduleAlarm
import java.util.Locale
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import org.json.JSONObject

object RisukoNotifications {
    private var job: Job? = null
    var texts = RisukoUiState()
    private val listChanges = Channel<Int>(Channel.CONFLATED)
    private var lastChange = 0
    private var startsReadFor = 0
    private var idleCounts: TaskCountsModel? = null

    fun start(context: Context) {
        if (job != null) return
        val app = context.applicationContext
        // Immediate, so it is subscribed before the engine emits: events are not replayed
        job = CoroutineScope(Dispatchers.Main.immediate).launch {
            launch {
                for (change in listChanges) {
                    ScheduleAlarm.refresh(app)
                    startsReadFor = change
                    resync(app)
                }
            }
            RisukoBridge.events.collect { ev -> handle(app, ev) }
        }
    }

    suspend fun loadTexts() {
        if (texts.strings.isNotEmpty()) return
        val cfg = RisukoBridge.call("get_config").getOrNull() as? JSONObject ?: return
        val bundle = readBundle() ?: return
        texts = RisukoUiState(config = cfg, isRtl = bundle.optBoolean("rtl", false), strings = stringsOf(bundle))
    }

    suspend fun readBundle(): JSONObject? = RisukoBridge.call(
        "get_i18n_bundle",
        JSONObject().put("systemLocale", Locale.getDefault().toLanguageTag()),
    ).getOrNull() as? JSONObject

    fun stringsOf(bundle: JSONObject): Map<String, String> = buildMap {
        val strings = bundle.optJSONObject("strings") ?: return@buildMap
        for (key in strings.keys()) put(key, strings.optString(key))
    }

    suspend fun syncFromList(app: Context): Boolean {
        val list = RisukoBridge.call("list_tasks", JSONObject().put("view", "active")).getOrNull() as? JSONObject
            ?: return false
        sync(
            app,
            RisukoViewModel.parseCounts(list.optJSONObject("counts")),
            list.optDouble("overallProgress", -1.0),
            list.optLong("downloadSpeed", 0L),
            list.optLong("uploadSpeed", 0L),
        )
        return true
    }

    fun resync(app: Context) {
        val counts = idleCounts ?: return
        sync(app, counts, -1.0, 0L, 0L)
    }

    private fun handle(app: Context, ev: JSONObject) {
        when (ev.optCleanString("kind")) {
            "task-list-changed" -> {
                lastChange += 1
                listChanges.trySend(lastChange)
            }
            "download-activity-changed" -> KeepAwake.setBusy(app, ev.optBoolean("downloading"))
            "global-stat-updated" -> sync(
                app,
                countsOf(ev),
                ev.optDouble("progress", -1.0),
                ev.optLong("download_speed", 0L),
                ev.optLong("upload_speed", 0L),
            )
            "download-complete" -> {
                val s = texts
                if (!s.config.optBoolean("task-notification", true)) return
                val gid = ev.optCleanString("gid")
                val name = ev.optCleanString("name").ifBlank { gid }
                val seeded = ev.optBoolean("seeded", false)
                val title = if (seeded) {
                    s.t("task.bt-download-complete-notify", "BT Download Completed, seeding...")
                } else {
                    s.t("task.download-complete-notify", "Download Completed")
                }
                val body = if (seeded) {
                    "$name\n${s.t("task.bt-download-complete-tips", "Tips: You can stop a task to end its seeding")}"
                } else {
                    name
                }
                RisukoForegroundService.postTaskEventNotification(app, gid, title, body)
            }
            "download-error" -> {
                val s = texts
                if (!s.config.optBoolean("task-notification", true) || ev.optBoolean("will_retry", false)) return
                val gid = ev.optCleanString("gid")
                val name = ev.optCleanString("name").ifBlank { gid }
                val errorMessage = ev.optCleanString("error_message")
                val title = s.tArgs(
                    "task.download-error-message",
                    "Error occurred when downloading {{taskName}}",
                    "taskName" to name,
                )
                val body = errorMessage.ifBlank { name }
                RisukoForegroundService.postTaskEventNotification(app, gid, title, body)
            }
        }
    }

    internal fun countsOf(ev: JSONObject): TaskCountsModel {
        val scheduled = ev.optInt("num_scheduled", 0)
        return TaskCountsModel(
            active = ev.optInt("num_active", 0),
            waiting = ev.optInt("num_waiting", 0) - scheduled,
            paused = ev.optInt("num_paused", 0),
            scheduled = scheduled,
            missed = ev.optInt("num_missed", 0),
            retrying = ev.optInt("num_retrying", 0),
            checking = ev.optInt("num_checking", 0),
        )
    }

    internal fun detailText(
        texts: RisukoUiState,
        counts: TaskCountsModel,
        downloadSpeed: Long,
        uploadSpeed: Long,
    ): String = when {
        counts.active <= 0 -> texts.t("task.waiting", "Waiting")
        counts.checking >= counts.active -> texts.t("task.checking-files", "Checking files")
        else -> "↓ ${texts.speed(downloadSpeed)}  ↑ ${texts.speed(uploadSpeed)}"
    }

    fun sync(
        app: Context,
        counts: TaskCountsModel,
        rawProgress: Double,
        downloadSpeed: Long,
        uploadSpeed: Long,
    ) {
        val active = counts.active
        val total = active + counts.heldWaiting
        val idle = total > 0 && active + counts.soonWaiting == 0
        idleCounts = counts.takeIf { idle }
        // The starts are being read again, and resync follows
        if (idle && startsReadFor != lastChange) return
        if (!needsService(counts, idle && ScheduleAlarm.covers(app))) {
            RisukoForegroundService.hide(app)
            return
        }
        val prog = if (rawProgress < 0.0 || active <= 0) {
            -1
        } else {
            (rawProgress * 100.0).toInt().coerceIn(0, 100)
        }
        val idleTitle = if (idle) scheduledTitle(total) else ""
        val detail = detailText(texts, counts, downloadSpeed, uploadSpeed)
        MainActivity.requestNotificationPermissionIfActive()
        RisukoForegroundService.show(app, prog, total, detail, idleTitle)
    }

    fun scheduledTitle(count: Int): String = "${texts.t("task.scheduled", "Scheduled")} ($count)"

    // Waiting in a service uses up the six hours a day Android 15 allows, and none are left for the download
    internal fun needsService(counts: TaskCountsModel, alarmCovers: Boolean): Boolean =
        counts.active + counts.soonWaiting > 0 || (counts.heldWaiting > 0 && !alarmCovers)
}
