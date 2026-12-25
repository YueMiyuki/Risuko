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
import androidx.compose.foundation.layout.BoxWithConstraints
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.consumeWindowInsets
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.material3.ExtendedFloatingActionButton
import androidx.compose.material3.Icon
import androidx.compose.material3.NavigationBar
import androidx.compose.material3.NavigationBarItem
import androidx.compose.material3.NavigationRail
import androidx.compose.material3.NavigationRailItem
import androidx.compose.material3.Scaffold
import androidx.compose.material3.SnackbarHost
import androidx.compose.material3.SnackbarHostState
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.MutableState
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.saveable.rememberSaveableStateHolder
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.vector.ImageVector
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import app.risuko.mobile.bridge.RisukoViewModel
import app.risuko.mobile.bridge.TaskView
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.screens.HealthScreen
import app.risuko.mobile.ui.screens.SettingsEnv
import app.risuko.mobile.ui.screens.SettingsScreen
import app.risuko.mobile.ui.screens.ShareScreen
import app.risuko.mobile.ui.screens.StatsScreen
import app.risuko.mobile.ui.screens.TaskDetailScreen
import app.risuko.mobile.ui.screens.TasksScreen
import kotlinx.coroutines.flow.update

internal enum class Tab(val label: String, val icon: ImageVector) {
    Tasks("app.nav-tasks", RisukoIcons.Download),
    Share("app.nav-share", RisukoIcons.Share),
    Stats("app.nav-stats", RisukoIcons.BarChart),
    Settings("app.nav-settings", RisukoIcons.Settings),
}

// What lies over the tabs, one at a time
internal enum class Popup { None, Add, Login, About, QrScanner }

// Where the user is, kept apart from what the engine reports
internal class Navigation(
    private val viewModel: RisukoViewModel,
    tab: MutableState<Tab>,
) {
    var tab by tab
        private set
    var popup by mutableStateOf(Popup.None)
    var detailGid by mutableStateOf<String?>(null)
    var editTask by mutableStateOf<TaskView?>(null)
    var isHealthOpen by mutableStateOf(false)
    var shareCode by mutableStateOf<String?>(null)
    var settingTarget by mutableStateOf<String?>(null)

    fun select(next: Tab) {
        if (next == Tab.Share) viewModel.share.refresh()
        // Switching in is loaded by the screen itself
        if (next == Tab.Stats && tab == Tab.Stats) viewModel.stats.refresh()
        isHealthOpen = false
        tab = next
    }

    fun openHealth() {
        viewModel.health.run(false)
        isHealthOpen = true
    }

    fun openSetting(key: String) {
        select(Tab.Settings)
        settingTarget = key
    }
}

// The system's own pickers and pages
internal class Platform(
    val onPickDirectory: ((String?) -> Unit) -> Unit,
    val onPickFiles: (List<String>, (List<String>) -> Unit) -> Unit,
    val onOpenExternalUrl: (String) -> Unit,
    val onRequestStorageAccess: () -> Boolean,
    val onFinishApp: () -> Unit,
)

@Composable
fun RisukoApp(
    viewModel: RisukoViewModel,
    onPickDirectory: ((String?) -> Unit) -> Unit,
    onPickFiles: (List<String>, (List<String>) -> Unit) -> Unit,
    onOpenExternalUrl: (String) -> Unit,
    onRequestStorageAccess: () -> Boolean,
    onFinishApp: () -> Unit,
) {
    val platform = remember {
        Platform(onPickDirectory, onPickFiles, onOpenExternalUrl, onRequestStorageAccess, onFinishApp)
    }
    val texts by viewModel.texts.collectAsState()
    val snackbar = remember { SnackbarHostState() }
    SayMessages(viewModel, texts, snackbar)

    // Without its texts the app would show their keys
    if (texts.strings.isEmpty()) {
        Surface(Modifier.fillMaxSize()) { Box { SnackbarHost(snackbar) } }
        return
    }

    val tab = rememberSaveable { mutableStateOf(Tab.Tasks) }
    val nav = remember { Navigation(viewModel, tab) }
    IncomingLinks(viewModel, nav)
    QuitOnSecondBack(viewModel, texts, nav, platform)
    Pages(viewModel, texts, nav, platform, snackbar)
    Popups(viewModel, texts, nav, platform)
    TaskPopups(viewModel, texts, nav, platform)
}

@Composable
private fun SayMessages(viewModel: RisukoViewModel, texts: Texts, snackbar: SnackbarHostState) {
    val message by viewModel.message.collectAsState()
    LaunchedEffect(message) {
        val shown = message
        if (!shown.isNullOrBlank()) {
            snackbar.showSnackbar(texts.isolate(shown))
            viewModel.message.update { if (it == shown) null else it }
        }
    }
}

@Composable
private fun IncomingLinks(viewModel: RisukoViewModel, nav: Navigation) {
    val incoming by viewModel.incoming.collectAsState()
    LaunchedEffect(incoming) {
        if (incoming.link != null || incoming.files.isNotEmpty()) {
            nav.select(Tab.Tasks)
            nav.popup = Popup.Add
        } else if (incoming.shareLink != null) {
            nav.shareCode = incoming.shareLink
            nav.detailGid = null
            nav.select(Tab.Share)
            viewModel.consumeIncoming()
        }
    }
}

// Screens over the tabs handle back themselves, being composed later
@Composable
private fun QuitOnSecondBack(viewModel: RisukoViewModel, texts: Texts, nav: Navigation, platform: Platform) {
    val selection by viewModel.tasks.selection.collectAsState()
    var lastPress by remember { mutableLongStateOf(0L) }
    BackHandler {
        val now = System.currentTimeMillis()
        when {
            selection.isNotEmpty() -> viewModel.tasks.clearSelection()
            nav.tab != Tab.Tasks -> nav.select(Tab.Tasks)
            now - lastPress < 2000L -> platform.onFinishApp()
            else -> {
                lastPress = now
                viewModel.showToast(texts.t("app.android-back-again-to-quit"))
            }
        }
    }
}

@OptIn(ExperimentalSharedTransitionApi::class)
@Composable
private fun Pages(
    viewModel: RisukoViewModel,
    texts: Texts,
    nav: Navigation,
    platform: Platform,
    snackbar: SnackbarHostState,
) {
    val home = rememberSaveableStateHolder()
    SharedTransitionLayout(Modifier.fillMaxSize()) {
        AnimatedContent(
            targetState = nav.detailGid,
            transitionSpec = { taskFlightTransform() },
            label = "task-detail",
            modifier = Modifier.fillMaxSize(),
        ) { openGid ->
            val flight = TaskFlight(this@SharedTransitionLayout, this@AnimatedContent)
            if (openGid != null) {
                BackHandler(enabled = nav.detailGid == openGid) { nav.detailGid = null }
                val list by viewModel.tasks.list.collectAsState()
                TaskDetailScreen(
                    gid = openGid,
                    item = list.tasks.find { it.gid == openGid },
                    texts = texts,
                    viewModel = viewModel,
                    flight = flight,
                    snackbarHostState = snackbar,
                    onEditTask = { nav.editTask = it },
                    onBack = { nav.detailGid = null },
                )
            } else {
                home.SaveableStateProvider("home") {
                    Home(viewModel, texts, nav, platform, snackbar) {
                        TasksScreen(
                            texts = texts,
                            viewModel = viewModel,
                            flight = flight,
                            onOpenDetail = { nav.detailGid = it },
                            onEditTask = { nav.editTask = it },
                            onSetLimit = { nav.openSetting("engine-mode") },
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun Home(
    viewModel: RisukoViewModel,
    texts: Texts,
    nav: Navigation,
    platform: Platform,
    snackbar: SnackbarHostState,
    tasks: @Composable () -> Unit,
) {
    val tabs = rememberSaveableStateHolder()
    BoxWithConstraints {
        val isWide = maxWidth >= 600.dp
        Row {
            if (isWide) {
                NavigationRail {
                    for (tab in Tab.entries) {
                        NavigationRailItem(
                            selected = nav.tab == tab,
                            onClick = { nav.select(tab) },
                            icon = { Icon(tab.icon, contentDescription = null) },
                            label = { TabLabel(texts.t(tab.label)) },
                        )
                    }
                }
            }
            val sides = WindowInsetsSides.Bottom + if (isWide) WindowInsetsSides.End else WindowInsetsSides.Horizontal
            Scaffold(
                contentWindowInsets = WindowInsets.safeDrawing.only(sides),
                snackbarHost = { SnackbarHost(snackbar) },
                bottomBar = {
                    if (!isWide && !nav.isHealthOpen) {
                        NavigationBar {
                            for (tab in Tab.entries) {
                                NavigationBarItem(
                                    selected = nav.tab == tab,
                                    onClick = { nav.select(tab) },
                                    icon = { Icon(tab.icon, contentDescription = null) },
                                    label = { TabLabel(texts.t(tab.label)) },
                                )
                            }
                        }
                    }
                },
                floatingActionButton = { AddButton(viewModel, texts, nav, platform) },
            ) { padding ->
                Box(Modifier.padding(padding).consumeWindowInsets(padding).imePadding()) {
                    if (nav.isHealthOpen) {
                        HealthScreen(texts, viewModel, { nav.isHealthOpen = false }, nav::openSetting)
                    } else {
                        AnimatedContent(
                            targetState = nav.tab,
                            transitionSpec = { fadeIn(tween(150)) togetherWith fadeOut(tween(90)) },
                            label = "tab",
                        ) { tab ->
                            tabs.SaveableStateProvider(tab) {
                                Column(Modifier.fillMaxSize()) {
                                    TabPage(tab, viewModel, texts, nav, platform, tasks)
                                }
                            }
                        }
                    }
                }
            }
        }
    }
}

// At a large font size a word would break in two
@Composable
private fun TabLabel(text: String) = Text(text, maxLines = 1, overflow = TextOverflow.Ellipsis)

@Composable
private fun AddButton(viewModel: RisukoViewModel, texts: Texts, nav: Navigation, platform: Platform) {
    val selection by viewModel.tasks.selection.collectAsState()
    var isStorageAsked by rememberSaveable { mutableStateOf(false) }
    if (nav.isHealthOpen || nav.tab != Tab.Tasks || selection.isNotEmpty()) return
    ExtendedFloatingActionButton(
        onClick = {
            if (!isStorageAsked) {
                isStorageAsked = true
                val _ = platform.onRequestStorageAccess()
            }
            nav.popup = Popup.Add
        },
        icon = { Icon(RisukoIcons.Add, contentDescription = null) },
        text = { Text(texts.t("task.new-task")) },
    )
}

@Composable
private fun TabPage(
    tab: Tab,
    viewModel: RisukoViewModel,
    texts: Texts,
    nav: Navigation,
    platform: Platform,
    tasks: @Composable () -> Unit,
) {
    when (tab) {
        Tab.Tasks -> tasks()
        Tab.Share -> ShareScreen(
            texts = texts,
            viewModel = viewModel,
            initialCode = nav.shareCode,
            onConsumeCode = { nav.shareCode = null },
            onPickFiles = { onPicked -> platform.onPickFiles(listOf("*/*"), onPicked) },
            onPickDirectory = platform.onPickDirectory,
            onRequestStorageAccess = platform.onRequestStorageAccess,
            onOpenQrScanner = { nav.popup = Popup.QrScanner },
            onOpenLogin = { nav.popup = Popup.Login },
        )
        Tab.Stats -> StatsScreen(texts, viewModel)
        Tab.Settings -> SettingsScreen(
            env = SettingsEnv(
                texts = texts,
                viewModel = viewModel,
                onPickDirectory = platform.onPickDirectory,
                onRequestStorageAccess = platform.onRequestStorageAccess,
                onOpenLogin = { nav.popup = Popup.Login },
                onOpenHealth = nav::openHealth,
                onOpenAbout = { nav.popup = Popup.About },
            ),
            target = nav.settingTarget,
            onTargetShown = { nav.settingTarget = null },
        )
    }
}
