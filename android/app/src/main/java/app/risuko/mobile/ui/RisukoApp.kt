package app.risuko.mobile.ui

import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.ExperimentalSharedTransitionApi
import androidx.compose.animation.SharedTransitionLayout
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.ScaffoldDefaults
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import kotlinx.coroutines.launch
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LifecycleResumeEffect
import app.risuko.mobile.ScheduleAlarm
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.ui.dialogs.AboutSheet
import app.risuko.mobile.ui.dialogs.CloudflareChallengeSheet
import app.risuko.mobile.ui.dialogs.ExactAlarmDialog
import app.risuko.mobile.ui.dialogs.LegalGateDialog
import app.risuko.mobile.ui.dialogs.LoginDialog
import app.risuko.mobile.ui.dialogs.MissedSchedulesSheet
import app.risuko.mobile.ui.screens.AddTaskSheet
import app.risuko.mobile.ui.screens.EditTaskSheet
import app.risuko.mobile.ui.screens.HealthScreen
import app.risuko.mobile.ui.screens.QrScannerSheet
import app.risuko.mobile.ui.screens.SettingsScreen
import app.risuko.mobile.ui.screens.ShareScreen
import app.risuko.mobile.ui.screens.StatsScreen
import app.risuko.mobile.ui.screens.TaskDetailScreen
import app.risuko.mobile.ui.screens.TasksScreen

private enum class MobileTab { Tasks, Share, Stats, Settings }

@OptIn(ExperimentalSharedTransitionApi::class)
@Composable
fun RisukoApp(
    viewModel: RisukoViewModel,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onPickFiles: (List<String>, (List<String>) -> Unit) -> Unit,
    onOpenExternalUrl: (String) -> Unit,
    onRequestStorageAccess: () -> Boolean,
    onFinishApp: () -> Unit,
) {
    val texts by viewModel.texts.collectAsState()
    val config by viewModel.config.collectAsState()
    val isInitialized by viewModel.isInitialized.collectAsState()
    val incoming by viewModel.incoming.collectAsState()
    val message by viewModel.message.collectAsState()
    val selection by viewModel.tasks.selection.collectAsState()
    val missed by viewModel.missed.collectAsState()
    val cloudflare by viewModel.challenge.collectAsState()
    var currentTab by rememberSaveable { mutableStateOf(MobileTab.Tasks) }
    var storagePrompted by rememberSaveable { mutableStateOf(false) }
    var showAddSheet by remember { mutableStateOf(false) }
    var detailGid by remember { mutableStateOf<String?>(null) }
    var editTask by remember { mutableStateOf<TaskView?>(null) }
    var askExactAlarm by rememberSaveable { mutableStateOf(false) }
    var inAlarmSettings by rememberSaveable { mutableStateOf(false) }
    val context = LocalContext.current
    var showHealth by remember { mutableStateOf(false) }
    var showLogin by remember { mutableStateOf(false) }
    var showAbout by remember { mutableStateOf(false) }
    var showQrScanner by remember { mutableStateOf(false) }
    var scannedShareCode by remember { mutableStateOf<String?>(null) }
    var lastBackPressMs by remember { mutableLongStateOf(0L) }
    val snackbarHostState = remember { SnackbarHostState() }
    val scope = rememberCoroutineScope()

    LaunchedEffect(message) {
        val shown = message
        if (!shown.isNullOrBlank()) {
            snackbarHostState.showSnackbar(texts.isolate(shown))
            viewModel.message.compareAndSet(shown, null)
        }
    }

    LaunchedEffect(incoming) {
        if (incoming.link != null || incoming.files.isNotEmpty()) {
            currentTab = MobileTab.Tasks
            showAddSheet = true
        } else if (incoming.shareLink != null) {
            scannedShareCode = incoming.shareLink
            detailGid = null
            currentTab = MobileTab.Share
            viewModel.consumeIncoming()
        }
    }

    BackHandler {
        when {
            showHealth -> showHealth = false
            selection.isNotEmpty() -> viewModel.tasks.clearSelection()
            currentTab != MobileTab.Tasks -> currentTab = MobileTab.Tasks
            else -> {
                val now = System.currentTimeMillis()
                if (now - lastBackPressMs < 2000L) {
                    onFinishApp()
                } else {
                    lastBackPressMs = now
                    viewModel.showToast(texts.t("app.android-back-again-to-quit", "Swipe back again to quit Risuko"))
                }
            }
        }
    }

    val home = rememberSaveableStateHolder()
    SharedTransitionLayout(modifier = Modifier.fillMaxSize()) {
        AnimatedContent(
            targetState = detailGid,
            transitionSpec = { taskFlightTransform() },
            label = "task-detail",
            modifier = Modifier.fillMaxSize(),
        ) { openGid ->
            val flight = TaskFlight(this@SharedTransitionLayout, this@AnimatedContent)
            if (openGid != null) {
                BackHandler(enabled = detailGid == openGid) { detailGid = null }
                val list by viewModel.tasks.list.collectAsState()
                TaskDetailScreen(
                    gid = openGid,
                    item = list.tasks.find { it.gid == openGid },
                    texts = texts,
                    viewModel = viewModel,
                    flight = flight,
                    snackbarHostState = snackbarHostState,
                    onEditTask = { editTask = it },
                    onBack = { detailGid = null },
                )
            } else {
                home.SaveableStateProvider("home") {
                    Scaffold(
                        contentWindowInsets = ScaffoldDefaults.contentWindowInsets.only(
                            WindowInsetsSides.Horizontal + WindowInsetsSides.Bottom,
                        ),
                        snackbarHost = { SnackbarHost(snackbarHostState) },
                        bottomBar = {
                            if (!showHealth) {
                                NavigationBar {
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Tasks,
                                        onClick = { currentTab = MobileTab.Tasks },
                                        icon = { Icon(RisukoIcons.Download, contentDescription = null) },
                                        label = { Text(texts.t("app.nav-tasks", "Tasks")) },
                                    )
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Share,
                                        onClick = {
                                            currentTab = MobileTab.Share
                                            viewModel.share.refresh()
                                        },
                                        icon = { Icon(RisukoIcons.Share, contentDescription = null) },
                                        label = { Text(texts.t("app.nav-share", "Share")) },
                                    )
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Stats,
                                        onClick = {
                                            // Switching in is loaded by StatsScreen itself
                                            if (currentTab == MobileTab.Stats) viewModel.stats.refresh()
                                            currentTab = MobileTab.Stats
                                        },
                                        icon = { Icon(RisukoIcons.BarChart, contentDescription = null) },
                                        label = { Text(texts.t("app.nav-stats", "Stats")) },
                                    )
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Settings,
                                        onClick = { currentTab = MobileTab.Settings },
                                        icon = { Icon(RisukoIcons.Settings, contentDescription = null) },
                                        label = { Text(texts.t("app.nav-settings", "Settings")) },
                                    )
                                }
                            }
                        },
                        floatingActionButton = {
                            if (!showHealth && currentTab == MobileTab.Tasks && selection.isEmpty()) {
                                ExtendedFloatingActionButton(
                                    onClick = {
                                        if (!storagePrompted) {
                                            storagePrompted = true
                                            onRequestStorageAccess()
                                        }
                                        showAddSheet = true
                                    },
                                    icon = { Icon(RisukoIcons.Add, contentDescription = null) },
                                    text = { Text(texts.t("task.new-task", "Add")) },
                                )
                            }
                        },
                    ) { padding ->
                        Box(
                            modifier = Modifier
                                .padding(padding)
                                .consumeWindowInsets(padding),
                        ) {
                            if (showHealth) {
                                HealthScreen(
                                    texts = texts,
                                    viewModel = viewModel,
                                    onBack = { showHealth = false },
                                )
                            } else {
                                AnimatedContent(
                                    targetState = currentTab,
                                    transitionSpec = { fadeIn(tween(180)) togetherWith fadeOut(tween(140)) },
                                    label = "mobile-tab-transition",
                                ) { tab ->
                                    when (tab) {
                                        MobileTab.Tasks -> TasksScreen(
                                            texts = texts,
                                            viewModel = viewModel,
                                            flight = flight,
                                            onOpenDetail = { detailGid = it },
                                            onEditTask = { editTask = it },
                                        )
                                        MobileTab.Share -> ShareScreen(
                                            texts = texts,
                                            viewModel = viewModel,
                                            initialCode = scannedShareCode,
                                            onConsumeCode = { scannedShareCode = null },
                                            onPickFiles = { cb -> onPickFiles(listOf("*/*"), cb) },
                                            onPickDirectory = onPickDirectory,
                                            onRequestStorageAccess = onRequestStorageAccess,
                                            onOpenQrScanner = { showQrScanner = true },
                                            onOpenLogin = { showLogin = true },
                                        )
                                        MobileTab.Stats -> StatsScreen(texts = texts, viewModel = viewModel)
                                        MobileTab.Settings -> SettingsScreen(
                                            texts = texts,
                                            viewModel = viewModel,
                                            onPickDirectory = onPickDirectory,
                                            onOpenLogin = { showLogin = true },
                                            onOpenHealth = {
                                                viewModel.health.run(false)
                                                showHealth = true
                                            },
                                            onOpenAbout = { showAbout = true },
                                            onRequestStorageAccess = onRequestStorageAccess,
                                        )
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if (showAddSheet) {
        AddTaskSheet(
            texts = texts,
            viewModel = viewModel,
            initialUri = incoming.link,
            initialFiles = incoming.files,
            onPickDirectory = onPickDirectory,
            onPickMetadataFiles = { cb ->
                onPickFiles(
                    listOf("application/x-bittorrent", "application/x-nzb", "application/metalink4+xml", "*/*"),
                    cb,
                )
            },
            onDismiss = {
                showAddSheet = false
                viewModel.consumeIncoming()
            },
        )
    }

    editTask?.let { task ->
        EditTaskSheet(
            task = task,
            texts = texts,
            tasks = viewModel.tasks,
            onPickDirectory = onPickDirectory,
            onDismiss = { editTask = null },
            onSaved = { scheduled ->
                editTask = null
                if (scheduled && ScheduleAlarm.takeAsk(context)) askExactAlarm = true
            },
        )
    }

    fun warnOfLateStarts() = viewModel.showToast(
        texts.t(
            "app.mobile.exact-alarm-off",
            "Scheduled downloads may start late or be missed. You can change this in Settings.",
        ),
    )
    if (askExactAlarm) {
        ExactAlarmDialog(
            texts = texts,
            onOpenSettings = {
                askExactAlarm = false
                inAlarmSettings = ScheduleAlarm.openSettings(context)
                if (!inAlarmSettings) {
                    viewModel.showToast(texts.t("app.mobile.exact-alarm-open-failed", "Couldn't open the settings"))
                }
            },
            onDismiss = {
                askExactAlarm = false
                warnOfLateStarts()
            },
        )
    }
    LifecycleResumeEffect(Unit) {
        if (inAlarmSettings) {
            inAlarmSettings = false
            if (!ScheduleAlarm.canSchedule(context)) warnOfLateStarts()
        }
        onPauseOrDispose {}
    }

    if (showQrScanner) {
        QrScannerSheet(
            texts = texts,
            onScanned = { code ->
                showQrScanner = false
                scannedShareCode = code
            },
            onDismiss = { showQrScanner = false },
        )
    }

    if (showLogin) {
        LoginDialog(
            texts = texts,
            onOpenExternalUrl = onOpenExternalUrl,
            account = viewModel.account,
            onDismiss = { showLogin = false },
        )
    }

    if (showAbout) {
        AboutSheet(
            texts = texts,
            onOpenUrl = onOpenExternalUrl,
            onDismiss = { showAbout = false },
        )
    }

    if (missed.isNotEmpty()) {
        MissedSchedulesSheet(
            texts = texts,
            tasks = missed,
            onStartAll = { scope.launch { viewModel.tasks.startMissed(missed) } },
            onDismiss = { viewModel.tasks.dismissMissed() },
        )
    }

    cloudflare?.let { challenge ->
        CloudflareChallengeSheet(
            texts = texts,
            challenge = challenge,
            onOpenUrl = onOpenExternalUrl,
            onRetry = { cookie, ua, _, onDone ->
                scope.launch { onDone(viewModel.tasks.retryWithCookies(challenge.gid, cookie, ua)) }
            },
            onSkipHost = { viewModel.tasks.dismissChallenge(skipHost = true) },
            onDismiss = { viewModel.tasks.dismissChallenge(skipHost = false) },
        )
    }

    if (isInitialized && !config.isLegalAccepted) {
        LegalGateDialog(
            texts = texts,
            onOpenExternalUrl = onOpenExternalUrl,
            onAccept = { viewModel.acceptLegal() },
            onDecline = { viewModel.declineLegal(onFinishApp) },
        )
    }
}
