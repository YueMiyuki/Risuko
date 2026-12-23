package app.risuko.mobile.bridge

import android.content.Context
import app.risuko.mobile.MainActivity
import app.risuko.mobile.RisukoForegroundService
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.launch
import org.json.JSONObject

object RisukoNotifications {
    private var job: Job? = null
    var texts = RisukoUiState()

    fun start(context: Context) {
        if (job != null) return
        val app = context.applicationContext
        // Immediate, so it is subscribed before the engine emits: events are not replayed
        job = CoroutineScope(Dispatchers.Main.immediate).launch {
            RisukoBridge.events.collect { ev -> handle(app, ev) }
        }
    }

    private fun handle(app: Context, ev: JSONObject) {
        when (ev.optCleanString("kind")) {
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
        )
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
        if (total > 0) {
            val prog = if (rawProgress < 0.0 || active <= 0) {
                -1
            } else {
                (rawProgress * 100.0).toInt().coerceIn(0, 100)
            }
            val idleTitle = if (active + counts.soonWaiting == 0) {
                "${texts.t("task.scheduled", "Scheduled")} ($total)"
            } else {
                ""
            }
            val detail = if (active > 0) {
                "↓ ${RisukoViewModel.formatBytes(downloadSpeed)}/s  ↑ ${RisukoViewModel.formatBytes(uploadSpeed)}/s"
            } else {
                texts.t("task.waiting", "Waiting")
            }
            MainActivity.requestNotificationPermissionIfActive()
            RisukoForegroundService.show(app, prog, total, detail, idleTitle)
        } else {
            RisukoForegroundService.hide(app)
        }
    }
}
