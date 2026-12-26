package app.risuko.mobile.ui

import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.compose.LifecycleResumeEffect
import app.risuko.mobile.ScheduleAlarm
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.dialogs.AboutSheet
import app.risuko.mobile.ui.dialogs.CloudflareChallengeSheet
import app.risuko.mobile.ui.dialogs.ExactAlarmDialog
import app.risuko.mobile.ui.dialogs.LegalGateDialog
import app.risuko.mobile.ui.dialogs.LoginDialog
import app.risuko.mobile.ui.dialogs.MissedSchedulesSheet
import app.risuko.mobile.ui.screens.AddTaskSheet
import app.risuko.mobile.ui.screens.EditTaskSheet
import app.risuko.mobile.ui.screens.QrScannerSheet
import kotlinx.coroutines.launch

@Composable
internal fun Popups(viewModel: RisukoViewModel, texts: Texts, nav: Navigation, platform: Platform) {
    fun close() {
        nav.popup = Popup.None
    }
    when (nav.popup) {
        Popup.None -> {}
        Popup.Add -> {
            val incoming by viewModel.incoming.collectAsState()
            AddTaskSheet(
                texts = texts,
                viewModel = viewModel,
                initialUri = incoming.link,
                initialFiles = incoming.files,
                onPickDirectory = platform.onPickDirectory,
                onPickMetadataFiles = { onPicked ->
                    val types = listOf("application/x-bittorrent", "application/x-nzb", "application/metalink4+xml")
                    platform.onPickFiles(types + "*/*", onPicked)
                },
                onDismiss = {
                    close()
                    viewModel.consumeIncoming()
                },
            )
        }
        Popup.Login -> LoginDialog(texts, platform.onOpenExternalUrl, viewModel.account, ::close)
        Popup.About -> AboutSheet(texts, platform.onOpenExternalUrl, ::close)
        Popup.QrScanner -> QrScannerSheet(
            texts = texts,
            onScanned = { code ->
                close()
                nav.shareCode = code
            },
            onDismiss = ::close,
        )
    }

    val config by viewModel.config.collectAsState()
    val isInitialized by viewModel.isInitialized.collectAsState()
    if (isInitialized && !config.isLegalAccepted) {
        LegalGateDialog(
            texts = texts,
            onOpenExternalUrl = platform.onOpenExternalUrl,
            onAccept = { viewModel.acceptLegal() },
            onDecline = { viewModel.declineLegal(platform.onFinishApp) },
        )
    }
}

// What the download list and the engine ask on their own
@Composable
internal fun TaskPopups(viewModel: RisukoViewModel, texts: Texts, nav: Navigation, platform: Platform) {
    val context = LocalContext.current
    val scope = rememberCoroutineScope()
    val missed by viewModel.missed.collectAsState()
    val cloudflare by viewModel.challenge.collectAsState()
    var isAskingForAlarms by rememberSaveable { mutableStateOf(false) }
    var isInAlarmSettings by rememberSaveable { mutableStateOf(false) }

    fun warnOfLateStarts() = viewModel.showToast(texts.t("app.mobile.exact-alarm-off"))

    nav.editTask?.let { task ->
        EditTaskSheet(
            task = task,
            texts = texts,
            tasks = viewModel.tasks,
            onPickDirectory = platform.onPickDirectory,
            onDismiss = { nav.editTask = null },
            onSaved = { isScheduled ->
                nav.editTask = null
                if (isScheduled && ScheduleAlarm.takeAsk(context)) isAskingForAlarms = true
            },
        )
    }
    if (isAskingForAlarms) {
        ExactAlarmDialog(
            texts = texts,
            onOpenSettings = {
                isAskingForAlarms = false
                isInAlarmSettings = ScheduleAlarm.openSettings(context)
                if (!isInAlarmSettings) viewModel.showToast(texts.t("app.mobile.exact-alarm-open-failed"))
            },
            onDismiss = {
                isAskingForAlarms = false
                warnOfLateStarts()
            },
        )
    }
    LifecycleResumeEffect(Unit) {
        if (isInAlarmSettings) {
            isInAlarmSettings = false
            if (!ScheduleAlarm.canSchedule(context)) warnOfLateStarts()
        }
        onPauseOrDispose {}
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
            onOpenUrl = platform.onOpenExternalUrl,
            onRetry = { cookie, userAgent, isKept, onDone ->
                val page = challenge.url.takeIf { isKept }
                scope.launch { onDone(viewModel.tasks.retryWithCookies(challenge.gid, cookie, userAgent, page)) }
            },
            onSkipHost = { viewModel.tasks.dismissChallenge(skipHost = true) },
            onDismiss = { viewModel.tasks.dismissChallenge(skipHost = false) },
        )
    }
}
