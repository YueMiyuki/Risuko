package app.risuko.mobile.ui.tasks

import android.content.Context
import android.text.format.DateFormat
import app.risuko.mobile.bridge.TaskState
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import java.text.SimpleDateFormat
import java.util.Calendar
import java.util.Locale

internal val TaskView.isTorrent get() = protocol == "BT" || protocol == "Magnet"

private val TaskView.isConnecting
    get() = state == TaskState.Active && completed == 0L && downloadSpeed == 0L

internal val TaskView.showsProgress
    get() = when (state) {
        TaskState.Active, TaskState.Checking -> progress < 1f
        TaskState.Waiting, TaskState.Paused, TaskState.Scheduled -> progress > 0f && progress < 1f
        TaskState.Complete, TaskState.Seeding, TaskState.Error, TaskState.Removed -> false
    }

internal fun secondsLeft(task: TaskView): Long? {
    val left = task.total - task.completed
    if (task.state != TaskState.Active || left <= 0 || task.downloadSpeed <= 0) return null
    return (left + task.downloadSpeed - 1) / task.downloadSpeed
}

internal fun duration(seconds: Long, texts: Texts): String {
    if (seconds >= 86_400) return texts.t("app.gt1d")
    val second = texts.t("app.second")
    val parts = listOfNotNull(
        (seconds / 3600).takeIf { it > 0 }?.let { "$it${texts.t("app.hour")}" },
        (seconds % 3600 / 60).takeIf { it > 0 }?.let { "$it${texts.t("app.minute")}" },
        (seconds % 60).takeIf { it > 0 || seconds == 0L }?.let { "$it$second" },
    )
    return parts.joinToString(if (second.startsWith(' ')) " " else "")
}

internal fun speedText(task: TaskView, texts: Texts): String = listOfNotNull(
    if (task.state == TaskState.Active && !task.isConnecting) "↓ ${texts.speed(task.downloadSpeed)}" else null,
    if (task.uploadSpeed > 0) "↑ ${texts.speed(task.uploadSpeed)}" else null,
).joinToString("  ")

private fun percent(task: TaskView, texts: Texts): String {
    val percent = String.format(Locale.US, "%.1f", task.progress * 100f)
    return texts.isolate(percent.removeSuffix(".0") + "%")
}

private fun amount(task: TaskView, texts: Texts): String? = when {
    task.total <= 0 -> task.completed.takeIf { it > 0 }?.let(texts::size)
    task.completed <= 0 || task.completed >= task.total -> texts.size(task.total)
    else -> texts.sizeOf(task.completed, task.total)
}

private fun stateLabel(task: TaskView, texts: Texts, context: Context): String? = when (task.state) {
    TaskState.Checking -> "${texts.t("task.checking-files")} · ${percent(task, texts)}"
    TaskState.Waiting -> texts.t("task.waiting")
    TaskState.Paused -> texts.t("task.paused")
    TaskState.Seeding -> texts.t("task.seeding")
    TaskState.Scheduled -> texts.tArgs("task.scheduled", "count" to 1) +
        task.startAt?.let { " " + texts.isolate(startTime(context, texts.locale, it)) }.orEmpty()
    TaskState.Active -> when {
        task.isConnecting -> texts.t("share.status-connecting")
        task.total > 0 -> percent(task, texts)
        else -> null
    }
    TaskState.Removed -> texts.tArgs("task.stopped", "count" to 1)
    TaskState.Complete, TaskState.Error -> null
}

internal fun summary(task: TaskView, texts: Texts, context: Context): String = listOfNotNull(
    stateLabel(task, texts, context),
    amount(task, texts).takeIf { task.state != TaskState.Checking },
    secondsLeft(task)?.let { texts.isolate(duration(it, texts)) },
    // The two everybody uses say nothing
    task.protocol.takeUnless { it == "HTTP" || it == "BT" },
    task.tag?.let(texts::isolate),
    task.warningKey?.let { texts.t(it) },
).joinToString(" · ")

internal fun startSkeleton(at: Calendar, now: Calendar, hours24: Boolean): String {
    val day = when {
        at[Calendar.YEAR] != now[Calendar.YEAR] -> "yMMMd"
        at[Calendar.DAY_OF_YEAR] != now[Calendar.DAY_OF_YEAR] -> "MMMd"
        else -> ""
    }
    return day + if (hours24) "Hm" else "hm"
}

internal fun startTime(context: Context, language: String, secs: Long): String {
    val locale = Locale.forLanguageTag(language)
    val at = Calendar.getInstance().apply { timeInMillis = secs * 1000L }
    val skeleton = startSkeleton(at, Calendar.getInstance(), DateFormat.is24HourFormat(context))
    return SimpleDateFormat(DateFormat.getBestDateTimePattern(locale, skeleton), locale).format(at.time)
}
