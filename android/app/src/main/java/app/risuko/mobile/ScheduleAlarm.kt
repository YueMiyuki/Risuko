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
import app.risuko.mobile.bridge.RisukoBridge
import app.risuko.mobile.bridge.RisukoNotifications
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.json.JSONArray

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

internal interface AwakeLock {
    val isHeld: Boolean
    fun acquire(timeoutMs: Long)
    fun release()
}

internal class WakeLockHolder {
    private var lock: AwakeLock? = null

    @Synchronized
    fun hold(timeoutMs: Long, create: () -> AwakeLock?) {
        releaseLocked()
        val created = create() ?: return
        created.acquire(timeoutMs)
        lock = created
    }

    @Synchronized
    fun release() {
        releaseLocked()
    }

    @Synchronized
    internal fun isHolding(): Boolean = lock?.isHeld == true

    private fun releaseLocked() {
        val current = lock ?: return
        lock = null
        if (current.isHeld) {
            try {
                current.release()
            } catch (_: RuntimeException) {
            }
        }
    }
}

object ScheduleAlarm {
    internal const val ACTION_START = "app.risuko.mobile.action.START_SCHEDULED"
    private const val TAG = "RisukoSchedule"
    private const val PREFS = "risuko_schedule"
    private const val KEY_STARTS = "starts"
    private const val KEY_ASKED = "asked_exact_alarm"
    private val wakeLock = WakeLockHolder()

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

    internal suspend fun refreshWith(
        fetch: suspend () -> Any?,
        readCurrent: () -> List<Long>,
        writeAndApply: (List<Long>) -> Unit,
    ): Boolean {
        val list = fetch() as? JSONArray ?: return false
        val starts = List(list.length()) { list.optLong(it) }
        if (starts != readCurrent()) {
            writeAndApply(starts)
        }
        return true
    }

    // Every start is kept, since a restarted phone sets the alarm again before the app runs
    suspend fun refresh(context: Context): Boolean {
        val app = context.applicationContext
        return refreshWith(
            fetch = { RisukoBridge.call("get_scheduled_starts").getOrNull() },
            readCurrent = { starts(app) },
            writeAndApply = { starts ->
                prefs(app).edit().putString(KEY_STARTS, starts.joinToString(",")).apply()
                apply(app)
            },
        )
    }

    internal fun holdAwake(context: Context) {
        val timeout = awakeMillis(starts(context), System.currentTimeMillis())
        val pm = context.getSystemService(PowerManager::class.java) ?: return
        wakeLock.hold(timeout) {
            val raw = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "risuko:schedule").apply {
                setReferenceCounted(false)
            }
            object : AwakeLock {
                override val isHeld: Boolean get() = raw.isHeld
                override fun acquire(timeoutMs: Long) = raw.acquire(timeoutMs)
                override fun release() = raw.release()
            }
        }
    }

    fun releaseAwake() {
        wakeLock.release()
    }

    internal suspend fun startDue(app: Context) {
        var keepForNearby = false
        try {
            if (RisukoBridge.start(app, opened = false).isSuccess) {
                RisukoNotifications.loadTexts()
                for (attempt in 0 until 10) {
                    // The engine starts what is due on its one-second tick
                    delay(3000)
                    if (RisukoNotifications.syncFromList(app)) {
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
            RisukoNotifications.resync(app)
            return
        }
        ScheduleAlarm.holdAwake(app)
        ScheduleAlarm.apply(app)
        RisukoNotifications.start(app)
        RisukoForegroundService.showScheduled(app)
        MainScope().launch { ScheduleAlarm.startDue(app) }
    }
}
