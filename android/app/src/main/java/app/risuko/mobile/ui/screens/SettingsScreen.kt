package app.risuko.mobile.ui.screens

import androidx.activity.compose.BackHandler
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.PaddingValues
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.lazy.LazyColumn
import androidx.compose.foundation.lazy.LazyListState
import androidx.compose.foundation.lazy.items
import androidx.compose.foundation.lazy.itemsIndexed
import androidx.compose.foundation.lazy.rememberLazyListState
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import app.risuko.mobile.bridge.Setting
import app.risuko.mobile.bridge.SettingsSection
import app.risuko.mobile.bridge.Texts
import app.risuko.mobile.ui.RisukoIcons
import app.risuko.mobile.ui.WhileVisible
import app.risuko.mobile.ui.theme.BackPage
import app.risuko.mobile.ui.theme.EmptyState
import app.risuko.mobile.ui.theme.Field
import app.risuko.mobile.ui.theme.Gap
import app.risuko.mobile.ui.theme.GroupTitle
import app.risuko.mobile.ui.theme.Inset
import app.risuko.mobile.ui.theme.Panel
import app.risuko.mobile.ui.theme.RowItem
import app.risuko.mobile.ui.theme.ScreenBar
import app.risuko.mobile.ui.theme.groupShape
import app.risuko.mobile.ui.theme.PageSlot

// The settings that need their own block and have one here
private val OwnBlocks = setOf(
    "theme", "download-folder", "proxy", "user-agent", "trackers",
    "slsk-password", "usenet-profiles", "usenet-limits", "account", "reset",
)

internal fun Setting.isOnPhone() = isShown && (kind != "own" || own in OwnBlocks)

internal class SettingsGroup(val title: String, val settings: List<Setting>)

internal fun groupsOf(sections: List<SettingsSection>, tab: String): List<SettingsGroup> = sections
    .filter { it.tab == tab }
    .map { section -> SettingsGroup(section.title, section.settings.filter { it.isOnPhone() }) }
    .filter { it.settings.isNotEmpty() }

private fun tabsOf(sections: List<SettingsSection>): List<Pair<String, String>> = sections
    .filter { section -> section.settings.any { it.isOnPhone() } }
    .map { it.tab to it.tabLabel }
    .distinct()

@Composable
fun SettingsScreen(env: SettingsEnv, target: String?, onTargetShown: () -> Unit) {
    val texts = env.texts
    val sections by env.viewModel.settings.sections.collectAsState()
    WhileVisible(Unit) { env.viewModel.settings.watch() }
    var tab by rememberSaveable { mutableStateOf<String?>(null) }
    var key by rememberSaveable { mutableStateOf<String?>(null) }
    var query by rememberSaveable { mutableStateOf("") }

    fun open(section: SettingsSection, setting: Setting) {
        tab = section.tab
        key = setting.key
    }

    BackHandler(tab == null && query.isNotEmpty()) { query = "" }

    LaunchedEffect(target, sections) {
        if (target == null || sections.isEmpty()) return@LaunchedEffect
        sections.firstOrNull { section -> section.settings.any { it.key == target } }?.let {
            tab = it.tab
            key = target
        }
        // Dropped also when no page has it, or it would open one much later
        onTargetShown()
    }

    val shown = tab?.takeIf { sections.isNotEmpty() }
    PageSlot(shown, { if (it == null) 0 else 1 }, Modifier.fillMaxSize()) { opened ->
        if (opened != null) {
            // Done once: coming back to the page keeps where the user scrolled to
            CategoryPage(env, sections, opened, key, onScrolled = { key = null }) {
                tab = null
                key = null
            }
            return@PageSlot
        }
        ScreenBar(texts.t("app.nav-settings"))
        Field(
            value = query,
            onChange = { query = it },
            label = "",
            placeholder = texts.t("preferences.search-placeholder"),
            modifier = Modifier.padding(horizontal = Inset.Page, vertical = Gap.Peer),
            trailing = {
                if (query.isNotEmpty()) {
                    IconButton(onClick = { query = "" }) {
                        Icon(RisukoIcons.Close, contentDescription = texts.t("preferences.search-clear"))
                    }
                } else {
                    Icon(RisukoIcons.Search, contentDescription = null)
                }
            },
        )
        if (query.isBlank()) {
            Categories(env, tabsOf(sections)) { tab = it }
        } else {
            SearchResults(env, query, ::open)
        }
    }
}

@Composable
private fun CategoryPage(
    env: SettingsEnv,
    sections: List<SettingsSection>,
    tab: String,
    key: String?,
    onScrolled: () -> Unit,
    onBack: () -> Unit,
) {
    val texts = env.texts
    BackPage(onBack) {
        val title = tabsOf(sections).firstOrNull { it.first == tab }?.second.orEmpty()
        ScreenBar(texts.t(title), texts.t("sync.login-back"), onBack)
        val groups = remember(sections, tab) { groupsOf(sections, tab) }
        val list = rememberLazyListState()
        ScrollTo(list, groups, key, onScrolled)
        LazyColumn(
            state = list,
            modifier = Modifier.fillMaxSize(),
            contentPadding = PaddingValues(start = Inset.Page, end = Inset.Page, bottom = Gap.Region),
            verticalArrangement = Arrangement.spacedBy(Gap.Bound),
        ) {
            for ((index, group) in groups.withIndex()) {
                item(key = "title-$index", contentType = "title") {
                    if (group.title.isEmpty()) {
                        Spacer(Modifier.height(Gap.Group))
                    } else {
                        GroupTitle(texts.t(group.title))
                    }
                }
                itemsIndexed(group.settings, key = { _, it -> it.key }, contentType = { _, it -> it.kind }) { at, setting ->
                    val isLast = at == group.settings.lastIndex
                    val hasAlarm = setting.hasAlarmSwitch()
                    Column(verticalArrangement = Arrangement.spacedBy(Gap.Bound)) {
                        Panel(shape = groupShape(at == 0, isLast && !hasAlarm)) { SettingEntry(env, setting) }
                        if (hasAlarm) Panel(shape = groupShape(false, isLast)) { ExactAlarmItem(env) }
                    }
                }
            }
        }
    }
}

@Composable
private fun ScrollTo(list: LazyListState, groups: List<SettingsGroup>, key: String?, onScrolled: () -> Unit) {
    LaunchedEffect(key, groups.isNotEmpty()) {
        var at = 0
        for (group in groups) {
            val found = group.settings.indexOfFirst { it.key == key }
            if (found >= 0) {
                list.scrollToItem(at + 1 + found)
                onScrolled()
                return@LaunchedEffect
            }
            at += group.settings.size + 1
        }
    }
}

@Composable
private fun Categories(env: SettingsEnv, tabs: List<Pair<String, String>>, onOpen: (String) -> Unit) {
    val texts: Texts = env.texts
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(start = Inset.Page, end = Inset.Page, bottom = Gap.Region),
        verticalArrangement = Arrangement.spacedBy(Gap.Bound),
    ) {
        itemsIndexed(tabs, key = { _, it -> it.first }) { at, (tab, label) ->
            Panel(shape = groupShape(at == 0, at == tabs.lastIndex)) {
                RowItem(title = texts.t(label), onClick = { onOpen(tab) })
            }
        }
        item(key = "more") {
            Panel(Modifier.padding(top = Gap.Group), shape = groupShape(isFirst = true, isLast = false)) {
                RowItem(title = texts.t("app.mobile.diagnostics-logs"), onClick = env.onOpenHealth)
            }
        }
        item(key = "about") {
            Panel(shape = groupShape(isFirst = false, isLast = true)) {
                RowItem(title = texts.t("app.about"), onClick = env.onOpenAbout)
            }
        }
    }
}

@Composable
private fun SearchResults(env: SettingsEnv, query: String, onOpen: (SettingsSection, Setting) -> Unit) {
    val texts = env.texts
    var found by remember { mutableStateOf<List<Pair<SettingsSection, Setting>>?>(null) }
    LaunchedEffect(query) {
        found = env.viewModel.settings.search(query).filter { it.second.isOnPhone() }
    }
    val hits = found ?: return
    if (hits.isEmpty()) {
        EmptyState(RisukoIcons.Search, texts.t("preferences.search-no-results"))
        return
    }
    LazyColumn(
        modifier = Modifier.fillMaxSize(),
        contentPadding = PaddingValues(Inset.Page),
        verticalArrangement = Arrangement.spacedBy(Gap.Bound),
    ) {
        items(hits, key = { it.second.key }) { (section, setting) ->
            Panel(shape = groupShape(setting == hits.first().second, setting == hits.last().second)) {
                RowItem(
                    title = texts.t(setting.label),
                    hint = texts.t(section.tabLabel),
                    onClick = { onOpen(section, setting) },
                )
            }
        }
    }
}
