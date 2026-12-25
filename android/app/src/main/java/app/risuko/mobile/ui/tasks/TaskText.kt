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

// Still has something to fetch, so a bar says how far it is
internal val TaskView.showsProgress
    get() = state != TaskState.Complete && state != TaskState.Seeding && progress < 1f

internal fun secondsLeft(task: TaskView): Long? {
    val left = task.total - task.completed
    if (task.state != TaskState.Active || left <= 0 || task.downloadSpeed <= 0) return null
    return (left + task.downloadSpeed - 1) / task.downloadSpeed
}

internal fun duration(seconds: Long, texts: Texts): String {
    if (seconds >= 86_400) return texts.t("app.gt1d", "> 1 day")
    val second = texts.t("app.second", "s")
    val parts = listOfNotNull(
        (seconds / 3600).takeIf { it > 0 }?.let { "$it${texts.t("app.hour", "h")}" },
        (seconds % 3600 / 60).takeIf { it > 0 }?.let { "$it${texts.t("app.minute", "m")}" },
        (seconds % 60).takeIf { it > 0 || seconds == 0L }?.let { "$it$second" },
    )
    return parts.joinToString(if (second.startsWith(' ')) " " else "")
}

internal fun speedText(task: TaskView, texts: Texts): String = listOfNotNull(
    if (task.state == TaskState.Active) "↓ ${texts.speed(task.downloadSpeed)}" else null,
    if (task.uploadSpeed > 0) "↑ ${texts.speed(task.uploadSpeed)}" else null,
).joinToString("  ")

private fun percent(task: TaskView, texts: Texts) =
    texts.isolate(String.format(Locale.US, "%.1f%%", task.progress * 100f))

private fun amount(task: TaskView, texts: Texts): String? = when {
    task.total <= 0 -> task.completed.takeIf { it > 0 }?.let(texts::size)
    task.completed >= task.total -> texts.size(task.total)
    else -> texts.sizeOf(task.completed, task.total)
}

private fun stateLabel(task: TaskView, texts: Texts, context: Context): String? = when (task.state) {
    TaskState.Checking -> texts.t("task.checking-files", "Checking files")
    TaskState.Waiting -> texts.t("task.waiting", "Waiting")
    TaskState.Paused -> texts.t("task.paused", "Paused")
    TaskState.Seeding -> texts.t("task.seeding", "Seeding")
    TaskState.Scheduled -> texts.t("task.scheduled", "Scheduled") +
        task.startAt?.let { " " + texts.isolate(startTime(context, texts.locale, it)) }.orEmpty()
    TaskState.Active, TaskState.Complete, TaskState.Error, TaskState.Removed -> null
}

internal fun summary(task: TaskView, texts: Texts, context: Context): String = listOfNotNull(
    stateLabel(task, texts, context),
    if (task.showsProgress && task.total > 0) percent(task, texts) else null,
    amount(task, texts).takeIf { task.state != TaskState.Checking },
    secondsLeft(task)?.let { "${texts.t("task.remaining-prefix", "Remaining")} ${texts.isolate(duration(it, texts))}" },
    // The two everybody uses say nothing
    task.protocol.takeUnless { it == "HTTP" || it == "BT" },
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
