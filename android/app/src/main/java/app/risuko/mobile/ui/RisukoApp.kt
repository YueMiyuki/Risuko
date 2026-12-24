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
import androidx.compose.runtime.derivedStateOf
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.runtime.structuralEqualityPolicy
import androidx.compose.ui.Modifier
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LifecycleResumeEffect
import app.risuko.mobile.ScheduleAlarm
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskItemModel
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
    val state by viewModel.state.collectAsState()
    // These screens read no task or speed data, so this keeps them out of the once-a-second updates
    val chrome by remember { derivedStateOf(structuralEqualityPolicy()) { state.withoutLiveTaskData() } }
    var currentTab by rememberSaveable { mutableStateOf(MobileTab.Tasks) }
    var storagePrompted by rememberSaveable { mutableStateOf(false) }
    var showAddSheet by remember { mutableStateOf(false) }
    var detailGid by remember { mutableStateOf<String?>(null) }
    var editTask by remember { mutableStateOf<TaskItemModel?>(null) }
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

    LaunchedEffect(state.toastMessage) {
        val msg = state.toastMessage
        if (!msg.isNullOrBlank()) {
            snackbarHostState.showSnackbar(state.isolate(msg))
            viewModel.clearToast()
        }
    }

    LaunchedEffect(state.pendingAddUri, state.pendingAddFiles, state.pendingShareCode) {
        if (state.pendingAddUri != null || state.pendingAddFiles.isNotEmpty()) {
            currentTab = MobileTab.Tasks
            showAddSheet = true
        } else if (state.pendingShareCode != null) {
            scannedShareCode = state.pendingShareCode
            detailGid = null
            currentTab = MobileTab.Share
            viewModel.consumePendingIntents()
        }
    }

    BackHandler {
        when {
            showHealth -> showHealth = false
            state.selectedGids.isNotEmpty() -> viewModel.clearSelection()
            currentTab != MobileTab.Tasks -> currentTab = MobileTab.Tasks
            else -> {
                val now = System.currentTimeMillis()
                if (now - lastBackPressMs < 2000L) {
                    onFinishApp()
                } else {
                    lastBackPressMs = now
                    viewModel.showToast(state.t("app.android-back-again-to-quit", "Swipe back again to quit Risuko"))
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
                TaskDetailScreen(
                    gid = openGid,
                    item = state.tasks.find { it.gid == openGid },
                    state = state,
                    flight = flight,
                    snackbarHostState = snackbarHostState,
                    onBack = { detailGid = null },
                    onChanged = { viewModel.refreshTasks() },
                    onCheckFiles = { name -> viewModel.checkTaskFiles(openGid, name) },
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
                                        label = { Text(state.t("app.nav-tasks", "Tasks")) },
                                    )
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Share,
                                        onClick = {
                                            currentTab = MobileTab.Share
                                            viewModel.refreshShares()
                                        },
                                        icon = { Icon(RisukoIcons.Share, contentDescription = null) },
                                        label = { Text(state.t("app.nav-share", "Share")) },
                                    )
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Stats,
                                        onClick = {
                                            // Switching in is loaded by StatsScreen itself
                                            if (currentTab == MobileTab.Stats) viewModel.refreshStats()
                                            currentTab = MobileTab.Stats
                                        },
                                        icon = { Icon(RisukoIcons.BarChart, contentDescription = null) },
                                        label = { Text(state.t("app.nav-stats", "Stats")) },
                                    )
                                    NavigationBarItem(
                                        selected = currentTab == MobileTab.Settings,
                                        onClick = { currentTab = MobileTab.Settings },
                                        icon = { Icon(RisukoIcons.Settings, contentDescription = null) },
                                        label = { Text(state.t("app.nav-settings", "Settings")) },
                                    )
                                }
                            }
                        },
                        floatingActionButton = {
                            if (!showHealth && currentTab == MobileTab.Tasks && state.selectedGids.isEmpty()) {
                                ExtendedFloatingActionButton(
                                    onClick = {
                                        if (!storagePrompted) {
                                            storagePrompted = true
                                            onRequestStorageAccess()
                                        }
                                        showAddSheet = true
                                    },
                                    icon = { Icon(RisukoIcons.Add, contentDescription = null) },
                                    text = { Text(state.t("task.new-task", "Add")) },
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
                                    state = chrome,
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
                                            state = state,
                                            viewModel = viewModel,
                                            flight = flight,
                                            onOpenDetail = { detailGid = it },
                                            onEditTask = { editTask = it },
                                        )
                                        MobileTab.Share -> ShareScreen(
                                            state = chrome,
                                            viewModel = viewModel,
                                            initialCode = scannedShareCode,
                                            onConsumeCode = { scannedShareCode = null },
                                            onPickFiles = { cb -> onPickFiles(listOf("*/*"), cb) },
                                            onPickDirectory = onPickDirectory,
                                            onRequestStorageAccess = onRequestStorageAccess,
                                            onOpenQrScanner = { showQrScanner = true },
                                            onOpenLogin = { showLogin = true },
                                        )
                                        MobileTab.Stats -> StatsScreen(state = chrome, viewModel = viewModel)
                                        MobileTab.Settings -> SettingsScreen(
                                            state = chrome,
                                            viewModel = viewModel,
                                            onPickDirectory = onPickDirectory,
                                            onOpenLogin = { showLogin = true },
                                            onOpenHealth = {
                                                viewModel.runHealthChecks(false)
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
            state = state,
            viewModel = viewModel,
            initialUri = state.pendingAddUri,
            initialFiles = state.pendingAddFiles,
            onPickDirectory = onPickDirectory,
            onPickMetadataFiles = { cb ->
                onPickFiles(
                    listOf("application/x-bittorrent", "application/x-nzb", "application/metalink4+xml", "*/*"),
                    cb,
                )
            },
            onDismiss = {
                showAddSheet = false
                viewModel.consumePendingIntents()
            },
        )
    }

    editTask?.let { task ->
        EditTaskSheet(
            task = task,
            state = state,
            onDismiss = { editTask = null },
            onSaved = { scheduled ->
                editTask = null
                viewModel.refreshTasks()
                if (scheduled && ScheduleAlarm.takeAsk(context)) askExactAlarm = true
            },
        )
    }

    fun warnOfLateStarts() = viewModel.showToast(
        state.t(
            "app.mobile.exact-alarm-off",
            "Scheduled downloads may start late or be missed. You can change this in Settings.",
        ),
    )
    if (askExactAlarm) {
        ExactAlarmDialog(
            state = state,
            onOpenSettings = {
                askExactAlarm = false
                inAlarmSettings = ScheduleAlarm.openSettings(context)
                if (!inAlarmSettings) {
                    viewModel.showToast(state.t("app.mobile.exact-alarm-open-failed", "Couldn't open the settings"))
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
            state = state,
            onScanned = { code ->
                showQrScanner = false
                scannedShareCode = code
            },
            onDismiss = { showQrScanner = false },
        )
    }

    if (showLogin) {
        LoginDialog(
            state = state,
            onOpenExternalUrl = onOpenExternalUrl,
            onChanged = { viewModel.refreshAuth() },
            onDismiss = { showLogin = false },
        )
    }

    if (showAbout) {
        AboutSheet(
            state = state,
            onOpenUrl = onOpenExternalUrl,
            onDismiss = { showAbout = false },
        )
    }

    if (state.missedScheduleGids.isNotEmpty()) {
        MissedSchedulesSheet(
            state = state,
            gids = state.missedScheduleGids,
            onStartAll = { viewModel.startMissedSchedules(state.missedScheduleGids) },
            onDismiss = { viewModel.dismissMissedSchedules() },
        )
    }

    state.cloudflareChallenge?.let { challenge ->
        CloudflareChallengeSheet(
            state = state,
            challenge = challenge,
            onOpenUrl = onOpenExternalUrl,
            onRetry = { cookie, ua, persist, onDone ->
                viewModel.retryCloudflareWithCookies(challenge.gid, cookie, ua, persist, onDone)
            },
            onSkipHost = { viewModel.dismissCloudflareChallenge(skipHost = true) },
            onDismiss = { viewModel.dismissCloudflareChallenge(skipHost = false) },
        )
    }

    if (state.initialized && !state.legalAccepted) {
        LegalGateDialog(
            state = state,
            onOpenExternalUrl = onOpenExternalUrl,
            onAccept = { viewModel.acceptLegal() },
            onDecline = { viewModel.stopEngine { onFinishApp() } },
        )
    }
}
