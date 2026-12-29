package app.risuko.mobile

import android.Manifest
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import app.risuko.mobile.bridge.Api
import app.risuko.mobile.bridge.Ongoing
import app.risuko.mobile.bridge.Repository
import app.risuko.mobile.bridge.RisukoNotifications
import app.risuko.mobile.bridge.TaskQuery
import app.risuko.mobile.bridge.scheduledTitle
import kotlinx.coroutines.MainScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

// Every member is only used on the main thread
class RisukoForegroundService : Service() {
    override fun onBind(intent: Intent?): IBinder? = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        ensureChannels(this)
        isStarting = false
        val action = intent?.action
        // A service that was asked for has to show itself, even when it stops right away
        if (!isForeground && !promote(wanted ?: placeholder())) {
            stopSelf()
            return START_NOT_STICKY
        }
        if (action != null) {
            act(applicationContext, isPause = action == ACTION_PAUSE)
        } else if (wanted == null) {
            isForeground = false
            stopForeground(STOP_FOREGROUND_REMOVE)
            stopSelf(startId)
        } else {
            post(applicationContext)
        }
        return START_NOT_STICKY
    }

    private fun promote(ongoing: Ongoing): Boolean = startOrGiveUp {
        val notification = build(this, ongoing)
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            startForeground(ONGOING_ID, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC)
        } else {
            startForeground(ONGOING_ID, notification)
        }
        isForeground = true
        posted = ongoing
        KeepAwake.setServiceUp(applicationContext, true)
    }

    override fun onDestroy() {
        posted = null
        isForeground = false
        KeepAwake.setServiceUp(applicationContext, false)
        super.onDestroy()
    }

    override fun onTimeout(startId: Int, fgsType: Int) {
        Log.w(TAG, "foreground service time limit reached")
        isRefused = true
        posted = null
        isForeground = false
        ScheduleAlarm.releaseAwake()
        stopForeground(STOP_FOREGROUND_REMOVE)
        stopSelf()
    }

    companion object {
        private const val TAG = "RisukoService"
        private const val CHANNEL_ID = "risuko_downloads"
        private const val EVENTS_CHANNEL_ID = "risuko_task_events"
        private const val ONGOING_ID = 4737
        private const val PAUSED_ID = 4738
        private const val POST_GAP_MS = 1000L
        private const val ACTION_PAUSE = "app.risuko.mobile.action.PAUSE_ALL"
        private const val ACTION_RESUME = "app.risuko.mobile.action.RESUME_ALL"

        private var wanted: Ongoing? = null
        private var posted: Ongoing? = null
        private var postedAt = 0L
        private var isPostPending = false
        private var isForeground = false
        private var isStarting = false
        private var isRefused = false
        private var isPausedByUser = false
        private var channelNames: Pair<String, String>? = null
        private val handler by lazy { Handler(Looper.getMainLooper()) }

        // The six hours of a day start over once the app is in front again
        fun resetTimeout() {
            isRefused = false
        }

        private fun startOrGiveUp(start: () -> Unit): Boolean = try {
            start()
            true
        } catch (e: IllegalStateException) {
            isRefused = true
            Log.w(TAG, "foreground service could not start", e)
            false
        } catch (e: SecurityException) {
            isRefused = true
            Log.w(TAG, "foreground service start denied", e)
            false
        }

        fun refreshChannels(context: Context) {
            ensureChannels(context.applicationContext)
        }

        // What was posted without the permission never showed
        fun repost(context: Context) {
            posted = null
            if (isForeground) post(context.applicationContext)
        }

        internal fun show(context: Context, ongoing: Ongoing) {
            val app = context.applicationContext
            wanted = ongoing
            ensureChannels(app)
            if (ongoing.pauseLabel != null) {
                isPausedByUser = false
                manager(app)?.cancel(PAUSED_ID)
            }
            if (isRefused) return
            if (isForeground) {
                post(app)
            } else if (!isStarting) {
                val intent = Intent(app, RisukoForegroundService::class.java)
                isStarting = startOrGiveUp { ContextCompat.startForegroundService(app, intent) }
            }
        }

        fun showScheduled(context: Context) {
            isRefused = false
            if (isForeground) return
            val title = scheduledTitle(Repository.texts.value, 1)
            show(context, Ongoing(title, progress = null))
        }

        private fun post(context: Context) {
            val ongoing = wanted ?: return
            if (ongoing == posted || isPostPending) return
            val wait = postedAt + POST_GAP_MS - SystemClock.elapsedRealtime()
            if (wait > 0) {
                isPostPending = true
                handler.postDelayed({
                    isPostPending = false
                    if (isForeground) post(context)
                }, wait)
                return
            }
            if (notify(context, ONGOING_ID, build(context, ongoing))) {
                posted = ongoing
                postedAt = SystemClock.elapsedRealtime()
            }
        }

        fun hide(context: Context) {
            val app = context.applicationContext
            isRefused = false
            wanted = null
            posted = null
            ScheduleAlarm.releaseAwake()
            postPaused(app)
            // Stopping a service that has not come to the foreground yet kills the app, so it stops itself
            if (isStarting) return
            isForeground = false
            app.stopService(Intent(app, RisukoForegroundService::class.java))
            manager(app)?.cancel(ONGOING_ID)
        }

        // Nothing paused is left to resume
        fun dismissPaused(context: Context) {
            manager(context.applicationContext)?.cancel(PAUSED_ID)
        }

        // Pausing stops the service, so the way back needs its own notification
        private fun postPaused(app: Context) {
            if (!isPausedByUser) return
            val paused = RisukoNotifications.paused(Repository.texts.value) ?: return
            isPausedByUser = false
            notify(app, PAUSED_ID, build(app, paused, isOngoing = false))
        }

        private fun act(app: Context, isPause: Boolean) {
            MainScope().launch {
                if (!isPause) {
                    isPausedByUser = false
                    manager(app)?.cancel(PAUSED_ID)
                }
                val result = Repository.boot(app, isOpened = false).mapCatching {
                    awaitEngine()
                    (if (isPause) Api.pauseAll() else Api.resumeAll()).getOrThrow()
                }
                // Marked after the call, or a progress tick from before it would take the mark away
                if (isPause && result.isSuccess) isPausedByUser = true
                result.onFailure { postTaskEvent(app, "action", "Risuko", it.message.orEmpty()) }
                if (!Repository.sync()) hide(app)
            }
        }

        // A tap on a notification can start the process, and the engine starts only after the boot returns
        private suspend fun awaitEngine() {
            for (attempt in 0 until 40) {
                if (Api.listTasks(TaskQuery()).isSuccess) return
                delay(250)
            }
        }

        fun postTaskEvent(context: Context, gid: String, title: String, body: String) {
            val app = context.applicationContext
            ensureChannels(app)
            val notification = NotificationCompat.Builder(app, EVENTS_CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(title)
                .setContentText(body)
                .setStyle(NotificationCompat.BigTextStyle().bigText(body))
                .setContentIntent(launchIntent(app))
                .setAutoCancel(true)
                .setCategory(NotificationCompat.CATEGORY_STATUS)
                .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                .setPriority(NotificationCompat.PRIORITY_DEFAULT)
                .build()
            notify(app, eventNotificationId(gid), notification)
        }

        internal fun eventNotificationId(gid: String): Int = 10_000 + (gid.hashCode() and 0x7fffffff) % 1_000_000

        private fun manager(context: Context) = context.getSystemService(NotificationManager::class.java)

        private fun notify(context: Context, id: Int, notification: Notification): Boolean {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
                ContextCompat.checkSelfPermission(context, Manifest.permission.POST_NOTIFICATIONS) !=
                PackageManager.PERMISSION_GRANTED
            ) {
                return false
            }
            return try {
                manager(context)?.notify(id, notification)
                true
            } catch (e: SecurityException) {
                Log.w(TAG, "notification denied", e)
                false
            }
        }

        private fun launchIntent(context: Context): PendingIntent {
            val intent = context.packageManager.getLaunchIntentForPackage(context.packageName)
                ?: Intent(context, MainActivity::class.java)
            return PendingIntent.getActivity(
                context,
                0,
                intent,
                PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
            )
        }

        private fun actionIntent(context: Context, action: String): PendingIntent {
            val intent = Intent(context, RisukoForegroundService::class.java).setAction(action)
            val flags = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
            // A resume can come after the service is gone, and only this kind may start it again
            return if (action == ACTION_RESUME && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                PendingIntent.getForegroundService(context, 0, intent, flags)
            } else {
                PendingIntent.getService(context, 0, intent, flags)
            }
        }

        private fun placeholder() = Ongoing(Repository.texts.value.t("task.active", "Downloading"))

        private fun ensureChannels(context: Context) {
            if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) return
            val texts = Repository.texts.value
            val names = texts.t("task.active", "Downloading") to
                texts.t("sync.category-notifications", "Notifications")
            if (names == channelNames) return
            val manager = manager(context) ?: return
            // Creating a channel again renames it, so one that exists waits for the translations
            val isTranslated = texts.strings.isNotEmpty()
            if (isTranslated || manager.getNotificationChannel(CHANNEL_ID) == null) {
                val channel = NotificationChannel(CHANNEL_ID, names.first, NotificationManager.IMPORTANCE_LOW)
                channel.setShowBadge(false)
                manager.createNotificationChannel(channel)
            }
            if (isTranslated || manager.getNotificationChannel(EVENTS_CHANNEL_ID) == null) {
                manager.createNotificationChannel(
                    NotificationChannel(EVENTS_CHANNEL_ID, names.second, NotificationManager.IMPORTANCE_DEFAULT),
                )
            }
            if (isTranslated) channelNames = names
        }

        private fun build(context: Context, ongoing: Ongoing, isOngoing: Boolean = true): Notification {
            val builder = NotificationCompat.Builder(context, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_notification)
                .setContentTitle(ongoing.title)
                .setContentText(ongoing.text)
                .setContentIntent(launchIntent(context))
                .setOngoing(isOngoing)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .setCategory(NotificationCompat.CATEGORY_PROGRESS)
                .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
                .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
                .setPriority(NotificationCompat.PRIORITY_LOW)
            ongoing.pauseLabel?.let { builder.addAction(0, it, actionIntent(context, ACTION_PAUSE)) }
            ongoing.resumeLabel?.let { builder.addAction(0, it, actionIntent(context, ACTION_RESUME)) }
            ongoing.progress?.let { builder.setProgress(100, it.coerceAtLeast(0), it < 0) }
            return builder.build()
        }
    }
}
