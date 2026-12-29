package app.risuko.mobile

import android.app.AlarmManager
import android.app.PendingIntent
import android.content.ActivityNotFoundException
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.PowerManager
import android.provider.Settings
import android.util.Log
import app.risuko.mobile.bridge.Api
import app.risuko.mobile.bridge.Repository
import app.risuko.mobile.bridge.RisukoNotifications
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

private const val GRACE_MS = 5 * 60 * 1000L

// A sleeping phone can hold back an alarm that comes less than nine minutes after the last one
private const val NEAR_MS = 10 * 60 * 1000L
private const val AWAKE_MS = 2 * 60 * 1000L

// Android 15 refuses the service to an app that is still being told about the restart
private const val BOOT_MS = 30 * 1000L

internal fun parseStarts(saved: String): List<Long> = saved.split(',').mapNotNull { it.toLongOrNull() }

internal fun alarmTimeMillis(starts: List<Long>, now: Long, catchUp: Boolean): Long? {
    val times = starts.map { it * 1000L }
    if (!catchUp) return times.firstOrNull { it > now }
    val soonest = now + BOOT_MS
    return times.firstOrNull { soonest - it <= GRACE_MS }?.coerceAtLeast(soonest)
}

internal fun alarmCovers(starts: List<Long>, now: Long): Boolean {
    val open = starts.map { it * 1000L }.filter { now - it <= GRACE_MS }
    return open.isNotEmpty() && open.all { it - now > NEAR_MS }
}

internal fun awakeMillis(starts: List<Long>, now: Long): Long {
    val nearby = starts.map { it * 1000L - now }.lastOrNull { it in 0..NEAR_MS } ?: 0L
    return nearby + AWAKE_MS
}

internal fun hasNearbyStart(starts: List<Long>, now: Long): Boolean =
    starts.any { it * 1000L - now in 0..NEAR_MS }

object ScheduleAlarm {
    internal const val ACTION_START = "app.risuko.mobile.action.START_SCHEDULED"
    private const val TAG = "RisukoSchedule"
    private const val PREFS = "risuko_schedule"
    private const val KEY_STARTS = "starts"
    private const val KEY_ASKED = "asked_exact_alarm"
    private var wakeLock: PowerManager.WakeLock? = null

    private fun prefs(context: Context) = context.getSharedPreferences(PREFS, Context.MODE_PRIVATE)

    private fun starts(context: Context): List<Long> =
        parseStarts(prefs(context).getString(KEY_STARTS, "").orEmpty())

    fun canSchedule(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return true
        return context.getSystemService(AlarmManager::class.java)?.canScheduleExactAlarms() == true
    }

    fun covers(context: Context): Boolean =
        alarmCovers(starts(context), System.currentTimeMillis()) && canSchedule(context)

    fun takeAsk(context: Context): Boolean {
        if (canSchedule(context) || prefs(context).getBoolean(KEY_ASKED, false)) return false
        prefs(context).edit().putBoolean(KEY_ASKED, true).apply()
        return true
    }

    fun openSettings(context: Context): Boolean {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.S) return false
        val page = Uri.parse("package:${context.packageName}")
        return try {
            context.startActivity(Intent(Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM, page))
            true
        } catch (e: ActivityNotFoundException) {
            Log.w(TAG, "no alarm settings screen", e)
            false
        }
    }

    fun apply(context: Context, catchUp: Boolean = false) {
        val app = context.applicationContext
        val alarms = app.getSystemService(AlarmManager::class.java) ?: return
        val operation = PendingIntent.getBroadcast(
            app,
            0,
            Intent(app, ScheduleAlarmReceiver::class.java).setAction(ACTION_START),
            PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
        )
        val at = alarmTimeMillis(starts(app), System.currentTimeMillis(), catchUp)
        if (at == null || !canSchedule(app)) {
            alarms.cancel(operation)
            return
        }
        try {
            alarms.setExactAndAllowWhileIdle(AlarmManager.RTC_WAKEUP, at, operation)
        } catch (e: SecurityException) {
            Log.w(TAG, "exact alarm refused", e)
        }
    }

    // Every start is kept, since a restarted phone sets the alarm again before the app runs
    suspend fun refresh(context: Context): Boolean {
        val app = context.applicationContext
        val starts = Api.scheduledStarts().getOrNull() ?: return false
        if (starts != starts(app)) {
            prefs(app).edit().putString(KEY_STARTS, starts.joinToString(",")).apply()
            apply(app)
        }
        return true
    }

    internal fun holdAwake(context: Context) {
        val lock = wakeLock
            ?: context.getSystemService(PowerManager::class.java)
                ?.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "risuko:schedule")
                ?.apply { setReferenceCounted(false) }
                ?.also { wakeLock = it }
        lock?.acquire(awakeMillis(starts(context), System.currentTimeMillis()))
    }

    fun releaseAwake() {
        wakeLock?.takeIf { it.isHeld }?.release()
    }

    internal suspend fun startDue(app: Context) {
        var keepForNearby = false
        try {
            if (Repository.boot(app, isOpened = false).isSuccess) {
                for (attempt in 0 until 10) {
                    // The engine starts what is due on its one-second tick
                    delay(3000)
                    if (Repository.sync()) {
                        refresh(app)
                        keepForNearby = hasNearbyStart(starts(app), System.currentTimeMillis())
                        return
                    }
                }
            }
            RisukoForegroundService.hide(app)
        } finally {
            if (!keepForNearby) {
                releaseAwake()
            }
        }
    }
}

class ScheduleAlarmReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val app = context.applicationContext
        if (intent.action != ScheduleAlarm.ACTION_START) {
            ScheduleAlarm.apply(app, catchUp = true)
            RisukoNotifications.update(app)
            return
        }
        ScheduleAlarm.holdAwake(app)
        ScheduleAlarm.apply(app)
        Repository.start(app)
        RisukoForegroundService.showScheduled(app)
        MainScope().launch { ScheduleAlarm.startDue(app) }
    }
}
