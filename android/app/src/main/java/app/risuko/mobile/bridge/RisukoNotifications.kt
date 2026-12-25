package app.risuko.mobile.bridge

import android.content.Context
import app.risuko.mobile.KeepAwake
import app.risuko.mobile.RisukoForegroundService
import app.risuko.mobile.ScheduleAlarm
import kotlinx.coroutines.flow.MutableStateFlow

internal data class Work(
    val stat: StatUpdate = StatUpdate(),
    val shares: List<ShareTransfer> = emptyList(),
    val isAwake: Boolean = false,
) {
    private val pending get() = (stat.counts.waiting - stat.counts.paused).coerceAtLeast(0)
    private val soon get() = pending + stat.retrying
    val liveShares get() = shares.filter { it.status.isLive }

    // Nothing starts a scheduled task once the process is gone, and a missed one waits for the user
    val held: Int
        get() {
            val counts = stat.counts
            return if (counts.active + soon == 0) (counts.scheduled - counts.missed).coerceAtLeast(0) else soon
        }

    // Only waiting for a scheduled start
    val isIdle get() = stat.counts.active + soon == 0 && liveShares.isEmpty() && !isAwake

    val canPause get() = stat.counts.active + pending > 0
    val canResume get() = stat.counts.paused > 0

    // Waiting in a service uses up the six hours a day Android 15 allows, and none are left for the download
    fun needsService(isAlarmSet: Boolean): Boolean = !isIdle || (held > 0 && !isAlarmSet)
}

// A progress of -1 is unknown, and none at all has no bar
data class Ongoing(
    val title: String,
    val text: String? = null,
    val progress: Int? = -1,
    val pauseLabel: String? = null,
    val resumeLabel: String? = null,
)

internal fun renderOngoing(texts: Texts, work: Work): Ongoing {
    val counts = work.stat.counts
    val shares = work.liveShares
    val pause = texts.t("task.pause-all-task", "Pause all").takeIf { work.canPause }
    val resume = texts.t("task.resume-all-task", "Resume all").takeIf { work.canResume }
    val tasks = counts.active + work.held
    fun percent(ratio: Double?) = if (ratio == null) -1 else (ratio * 100).toInt().coerceIn(0, 100)
    if (tasks > 0 && work.isIdle) {
        return Ongoing(scheduledTitle(texts, tasks), progress = null, resumeLabel = resume)
    }
    if (tasks == 0 && shares.isNotEmpty()) {
        val total = shares.sumOf { it.total }
        val ratio = if (total > 0) shares.sumOf { it.transferred }.toDouble() / total else null
        return Ongoing(
            "${texts.t("app.nav-share", "Share")} (${shares.size})",
            texts.speed(shares.sumOf { it.speed }),
            percent(ratio),
            resumeLabel = resume,
        )
    }
    if (tasks == 0) {
        return Ongoing(texts.t("cloudSinks.jobStatusActive", "Uploading"), resumeLabel = resume)
    }
    val text = when {
        counts.active <= 0 -> texts.t("task.waiting", "Waiting")
        counts.checking >= counts.active -> texts.t("task.checking-files", "Checking files")
        else -> "↓ ${texts.speed(work.stat.downloadSpeed)}  ↑ ${texts.speed(work.stat.uploadSpeed)}"
    }
    return Ongoing(
        "${texts.t("task.active", "Downloading")} (${tasks + shares.size})",
        text,
        percent(work.stat.progress.takeIf { counts.active > 0 }),
        pause,
        resume,
    )
}

internal fun scheduledTitle(texts: Texts, count: Int): String = "${texts.t("task.scheduled", "Scheduled")} ($count)"

object RisukoNotifications {
    // The window asks for the permission once something wants to show
    val isWanted = MutableStateFlow(false)

    private var listChange = 0
    private var startsReadAt = 0

    fun listChanged(): Int = ++listChange

    fun startsRead(context: Context, change: Int) {
        startsReadAt = change
        update(context)
    }

    private fun work(): Work? {
        val stat = Repository.stat.value
        val work = Work(stat ?: StatUpdate(), Repository.shares.value, Repository.isAwake)
        return work.takeIf { stat != null || work.liveShares.isNotEmpty() }
    }

    fun update(context: Context) {
        val work = work() ?: return
        val isSharing = work.liveShares.isNotEmpty() && Repository.config.value.preventsSleep
        KeepAwake.setBusy(context, work.isAwake || isSharing)
        if (!work.canResume) RisukoForegroundService.dismissPaused(context)
        // The starts are being read again, and startsRead follows
        if (work.isIdle && startsReadAt != listChange) return
        if (!work.needsService(work.isIdle && ScheduleAlarm.covers(context))) {
            RisukoForegroundService.hide(context)
            return
        }
        isWanted.value = true
        RisukoForegroundService.show(context, renderOngoing(Repository.texts.value, work))
    }

    internal fun paused(texts: Texts): Ongoing? {
        val work = work() ?: return null
        val count = work.stat.counts.paused
        if (count == 0 || !work.isIdle) return null
        return Ongoing(
            "${texts.t("task.paused", "Paused")} ($count)",
            progress = null,
            resumeLabel = texts.t("task.resume-all-task", "Resume all"),
        )
    }

    fun tell(context: Context, event: CoreEvent) {
        if (!Repository.config.value.notifiesTasks) return
        val texts = Repository.texts.value
        when (event) {
            is CoreEvent.DownloadComplete -> {
                val title = if (event.isSeeding) {
                    texts.t("task.bt-download-complete-notify", "BT Download Completed, seeding...")
                } else {
                    texts.t("task.download-complete-notify", "Download Completed")
                }
                val tip = texts.t("task.bt-download-complete-tips", "Tips: You can stop a task to end its seeding")
                val body = if (event.isSeeding) "${event.name}\n$tip" else event.name
                RisukoForegroundService.postTaskEvent(context, event.gid, title, body)
            }
            is CoreEvent.DownloadFailed -> if (!event.willRetry) {
                val title = texts.tArgs(
                    "task.download-error-message",
                    "Error occurred when downloading {{taskName}}",
                    "taskName" to event.name,
                )
                RisukoForegroundService.postTaskEvent(context, event.gid, title, event.message.ifBlank { event.name })
            }
            else -> {}
        }
    }
}
