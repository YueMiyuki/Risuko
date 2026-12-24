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
import android.os.IBinder
import android.util.Log
import androidx.core.app.NotificationCompat
import androidx.core.content.ContextCompat
import app.risuko.mobile.bridge.RisukoNotifications
import app.risuko.mobile.bridge.RisukoUiState

class RisukoForegroundService : Service() {
  override fun onBind(intent: Intent?): IBinder? = null

  private fun promoteToForeground(notification: Notification) {
    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
      startForeground(
        NOTIFICATION_ID,
        notification,
        ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC,
      )
    } else {
      startForeground(NOTIFICATION_ID, notification)
    }
  }

  override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
    ensureChannels(this)
    val progress = intent?.getIntExtra(EXTRA_PROGRESS, -1) ?: -1
    val activeCount = intent?.getIntExtra(EXTRA_ACTIVE_COUNT, 0)?.coerceAtLeast(0) ?: 0
    val detail = intent?.getStringExtra(EXTRA_DETAIL).orEmpty()
    val idleTitle = intent?.getStringExtra(EXTRA_IDLE_TITLE).orEmpty()
    deliveredStart = intent?.getIntExtra(EXTRA_START, deliveredStart) ?: deliveredStart
    val effectiveCount = if (lastActiveCount <= 0) 0 else activeCount

    if (intent == null || effectiveCount <= 0) {
      if (!isRunningInForeground && Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
        try {
          promoteToForeground(buildNotification(this, -1, 1, ""))
        } catch (_: IllegalStateException) {
        } catch (_: SecurityException) {
        }
      }
      isRunningInForeground = false
      stopForeground(STOP_FOREGROUND_REMOVE)
      stopSelf(startId)
      return START_NOT_STICKY
    }

    val normalizedProgress = if (progress < 0) -1 else progress.coerceIn(0, 100)
    lastProgress = normalizedProgress
    lastActiveCount = effectiveCount
    lastDetail = detail
    lastIdleTitle = idleTitle

    val notification = buildNotification(this, normalizedProgress, effectiveCount, detail, idleTitle)
    // This intent can be older than the last post, so the next show must not be skipped
    posted = null
    if (isRunningInForeground) {
      try {
        getSystemService(NotificationManager::class.java)?.notify(NOTIFICATION_ID, notification)
      } catch (e: SecurityException) {
        Log.w(TAG, "notification update denied", e)
      }
      return START_NOT_STICKY
    }

    if (!runForegroundStart(start = {
      promoteToForeground(notification)
      isRunningInForeground = true
      KeepAwake.setServiceUp(applicationContext, true)
    })) {
      isRunningInForeground = false
      stopSelf()
      return START_NOT_STICKY
    }
    return START_NOT_STICKY
  }

  override fun onDestroy() {
    posted = null
    isRunningInForeground = false
    KeepAwake.setServiceUp(applicationContext, false)
    super.onDestroy()
  }

  override fun onTimeout(startId: Int, fgsType: Int) {
    Log.w(TAG, "foreground service time limit reached")
    timedOut = true
    posted = null
    isRunningInForeground = false
    ScheduleAlarm.releaseAwake()
    stopForeground(STOP_FOREGROUND_REMOVE)
    stopSelf()
  }

  companion object {
    private const val TAG = "RisukoService"
    private const val CHANNEL_ID = "risuko_downloads"
    private const val EVENTS_CHANNEL_ID = "risuko_task_events"
    private const val NOTIFICATION_ID = 4737
    private const val EXTRA_PROGRESS = "progress"
    private const val EXTRA_ACTIVE_COUNT = "activeCount"
    private const val EXTRA_DETAIL = "detail"
    private const val EXTRA_IDLE_TITLE = "idleTitle"
    private const val EXTRA_START = "start"

    @Volatile
    private var isRunningInForeground = false

    @Volatile
    private var requestedStart = 0

    @Volatile
    private var deliveredStart = 0

    @Volatile
    private var timedOut = false

    @Volatile
    private var lastProgress = -1

    @Volatile
    private var lastActiveCount = 0

    @Volatile
    private var lastDetail = ""

    @Volatile
    private var lastIdleTitle = ""

    @Volatile
    private var posted: List<Any>? = null

    @Volatile
    private var namedChannels: Pair<String, String>? = null

    fun resetTimeout() {
      timedOut = false
    }

    internal fun isTimedOut(): Boolean = timedOut

    internal fun runForegroundStart(
      start: () -> Unit,
      onIllegalState: (IllegalStateException) -> Unit = {
        Log.w(TAG, "foreground service could not start", it)
      },
      onSecurity: (SecurityException) -> Unit = {
        Log.w(TAG, "foreground service start denied", it)
      },
    ): Boolean {
      return try {
        start()
        true
      } catch (e: IllegalStateException) {
        timedOut = true
        onIllegalState(e)
        false
      } catch (e: SecurityException) {
        timedOut = true
        onSecurity(e)
        false
      }
    }

    fun refreshChannels(context: Context) {
      ensureChannels(context.applicationContext)
    }

    fun show(
      context: Context,
      progress: Int,
      activeCount: Int,
      detail: String,
      idleTitle: String = "",
    ) {
      val appCtx = context.applicationContext
      ensureChannels(appCtx)
      val normalizedCount = activeCount.coerceAtLeast(0)
      if (normalizedCount <= 0) {
        hide(appCtx)
        return
      }
      val normalizedProgress = if (progress < 0) -1 else progress.coerceIn(0, 100)
      lastProgress = normalizedProgress
      lastActiveCount = normalizedCount
      lastDetail = detail
      lastIdleTitle = idleTitle
      if (timedOut) {
        return
      }
      if (isRunningInForeground) {
        val content = ongoingContent(
          RisukoNotifications.texts,
          normalizedProgress,
          normalizedCount,
          detail,
          idleTitle,
        )
        if (content == posted) {
          return
        }
        val notification =
          buildNotification(appCtx, normalizedProgress, normalizedCount, detail, idleTitle)
        try {
          appCtx.getSystemService(NotificationManager::class.java)
            ?.notify(NOTIFICATION_ID, notification)
          posted = content
        } catch (e: SecurityException) {
          Log.w(TAG, "notification update denied", e)
        }
        return
      }
      val start = requestedStart + 1
      val intent = Intent(appCtx, RisukoForegroundService::class.java).apply {
        putExtra(EXTRA_PROGRESS, normalizedProgress)
        putExtra(EXTRA_ACTIVE_COUNT, normalizedCount)
        putExtra(EXTRA_DETAIL, detail)
        putExtra(EXTRA_IDLE_TITLE, idleTitle)
        putExtra(EXTRA_START, start)
      }
      if (runForegroundStart(start = {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
          appCtx.startForegroundService(intent)
        } else {
          appCtx.startService(intent)
        }
      })) {
        requestedStart = start
      }
    }

    fun hide(context: Context) {
      val appCtx = context.applicationContext
      timedOut = false
      lastActiveCount = 0
      lastProgress = -1
      lastDetail = ""
      lastIdleTitle = ""
      posted = null
      ScheduleAlarm.releaseAwake()
      // Stopping a service that has not come to the foreground yet kills the app, so it stops itself
      if (requestedStart != deliveredStart) return
      isRunningInForeground = false
      appCtx.stopService(Intent(appCtx, RisukoForegroundService::class.java))
      appCtx.getSystemService(NotificationManager::class.java)?.cancel(NOTIFICATION_ID)
    }

    fun showScheduled(context: Context) {
      timedOut = false
      if (isRunningInForeground) return
      show(context, -1, 1, "", RisukoNotifications.scheduledTitle(1))
    }

    fun refreshIfActive(context: Context) {
      val count = lastActiveCount
      if (count <= 0) return
      val appCtx = context.applicationContext
      ensureChannels(appCtx)
      val rendered = RisukoNotifications.currentOngoing()
      val progress = rendered?.progress ?: lastProgress
      val activeCount = rendered?.count ?: count
      val detail = rendered?.detail ?: lastDetail
      val idleTitle = rendered?.idleTitle ?: if (lastIdleTitle.isNotBlank()) {
        RisukoNotifications.scheduledTitle(activeCount)
      } else {
        ""
      }
      lastProgress = progress
      lastActiveCount = activeCount
      lastDetail = detail
      lastIdleTitle = idleTitle
      if (isRunningInForeground) {
        val notification = buildNotification(appCtx, progress, activeCount, detail, idleTitle)
        val content = ongoingContent(RisukoNotifications.texts, progress, activeCount, detail, idleTitle)
        try {
          appCtx.getSystemService(NotificationManager::class.java)
            ?.notify(NOTIFICATION_ID, notification)
          posted = content
        } catch (e: SecurityException) {
          Log.w(TAG, "notification refresh denied", e)
        }
      } else if (!timedOut) {
        show(appCtx, progress, activeCount, detail, idleTitle)
      }
    }

    fun postTaskEventNotification(context: Context, gid: String, title: String, body: String) {
      val appCtx = context.applicationContext
      if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU &&
        ContextCompat.checkSelfPermission(appCtx, Manifest.permission.POST_NOTIFICATIONS) !=
        PackageManager.PERMISSION_GRANTED
      ) {
        return
      }
      ensureChannels(appCtx)
      val notification = NotificationCompat.Builder(appCtx, EVENTS_CHANNEL_ID)
        .setSmallIcon(R.drawable.ic_notification)
        .setContentTitle(title)
        .setContentText(body)
        .setStyle(NotificationCompat.BigTextStyle().bigText(body))
        .setContentIntent(launchPendingIntent(appCtx))
        .setAutoCancel(true)
        .setOngoing(false)
        .setCategory(NotificationCompat.CATEGORY_STATUS)
        .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
        .setPriority(NotificationCompat.PRIORITY_DEFAULT)
        .build()
      try {
        appCtx.getSystemService(NotificationManager::class.java)
          ?.notify(eventNotificationId(gid), notification)
      } catch (e: SecurityException) {
        Log.w(TAG, "task event notification denied", e)
      }
    }

    internal fun eventNotificationId(gid: String): Int {
      val hash = gid.hashCode() and 0x7fffffff
      return 10_000 + (hash % 1_000_000)
    }

    private fun launchPendingIntent(context: Context): PendingIntent {
      val launchIntent = context.packageManager.getLaunchIntentForPackage(context.packageName)
        ?: Intent(context, MainActivity::class.java)
      return PendingIntent.getActivity(
        context,
        0,
        launchIntent,
        PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT,
      )
    }

    internal fun channelNames(texts: RisukoUiState): Pair<String, String> =
      texts.t("task.active", "Downloading") to
        texts.t("sync.category-notifications", "Notifications")

    internal fun ongoingContent(
      texts: RisukoUiState,
      progress: Int,
      activeCount: Int,
      detail: String,
      idleTitle: String,
    ): List<Any> = listOf(
      progress,
      ongoingText(texts, progress, activeCount, detail, idleTitle),
    )

    internal fun ongoingText(
      texts: RisukoUiState,
      progress: Int,
      activeCount: Int,
      detail: String,
      idleTitle: String,
    ): Pair<String, String?> {
      if (idleTitle.isNotBlank()) return idleTitle to null
      val downloading = texts.t("task.active", "Downloading")
      val text = detail.ifBlank { if (progress < 0) downloading else "$progress%" }
      return "$downloading ($activeCount)" to text
    }

    private fun ensureChannels(context: Context) {
      if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
        return
      }
      val texts = RisukoNotifications.texts
      val names = channelNames(texts)
      if (names == namedChannels) {
        return
      }
      val manager = context.getSystemService(NotificationManager::class.java) ?: return
      // Creating a channel again renames it, so one that exists waits for the translations
      val translated = texts.strings.isNotEmpty()
      if (translated || manager.getNotificationChannel(CHANNEL_ID) == null) {
        val channel = NotificationChannel(
          CHANNEL_ID,
          names.first,
          NotificationManager.IMPORTANCE_LOW,
        ).apply {
          setShowBadge(false)
        }
        manager.createNotificationChannel(channel)
      }
      if (translated || manager.getNotificationChannel(EVENTS_CHANNEL_ID) == null) {
        val eventsChannel = NotificationChannel(
          EVENTS_CHANNEL_ID,
          names.second,
          NotificationManager.IMPORTANCE_DEFAULT,
        )
        manager.createNotificationChannel(eventsChannel)
      }
      if (translated) {
        namedChannels = names
      }
    }

    private fun buildNotification(
      context: Context,
      progress: Int,
      activeCount: Int,
      detail: String,
      idleTitle: String = "",
    ): Notification {
      val indeterminate = progress < 0
      val clampedProgress = progress.coerceIn(0, 100)
      val (title, text) =
        ongoingText(RisukoNotifications.texts, progress, activeCount, detail, idleTitle)

      val builder = NotificationCompat.Builder(context, CHANNEL_ID)
        .setSmallIcon(R.drawable.ic_notification)
        .setContentTitle(title)
        .setContentText(text)
        .setContentIntent(launchPendingIntent(context))
        .setOngoing(true)
        .setOnlyAlertOnce(true)
        .setShowWhen(false)
        .setCategory(NotificationCompat.CATEGORY_PROGRESS)
        .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
        .setForegroundServiceBehavior(NotificationCompat.FOREGROUND_SERVICE_IMMEDIATE)
        .setPriority(NotificationCompat.PRIORITY_LOW)

      if (idleTitle.isNotBlank()) {
        return builder.build()
      }
      if (indeterminate) {
        builder.setProgress(0, 0, true)
      } else {
        builder.setProgress(100, clampedProgress, false)
      }
      return builder.build()
    }
  }
}
