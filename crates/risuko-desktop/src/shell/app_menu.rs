use std::sync::atomic::{AtomicBool, Ordering};

use gpui_kit::{actions, App, KeyBinding, Menu, MenuItem, OsAction};
use risuko_core::i18n::I18n;

use super::os_services::updates_via_package_manager;
use super::{ShellBus, ShellCommand};

static MENU_HIDDEN: AtomicBool = AtomicBool::new(false);

actions!(
    risuko,
    [
        NewTask,
        NewBtTask,
        OpenTorrentFile,
        CreateTorrent,
        ShowTaskList,
        PauseTask,
        ResumeTask,
        PauseAll,
        ResumeAll,
        ClearRecentTasks,
        OpenPreferences,
        CheckUpdates,
        ShowAbout,
        ShowMainWindow,
        HideApp,
        HideOtherApps,
        ShowAllApps,
        QuitApp,
        ReloadUi,
        CloseWindow,
        MinimizeWindow,
        MaximizeWindow,
        ToggleFullscreen,
        BringAllToFront,
        FocusSearch,
        SelectAllTasks,
        DeleteSelected,
        OpenWebsite,
        OpenDocs,
        OpenReleaseNotes,
        OpenReportProblem,
        ShowQuickPanel
    ]
);

#[cfg(target_os = "macos")]
macro_rules! mod_key {
    ($suffix:literal) => {
        concat!("cmd-", $suffix)
    };
}

#[cfg(not(target_os = "macos"))]
macro_rules! mod_key {
    ($suffix:literal) => {
        concat!("ctrl-", $suffix)
    };
}

pub fn install_app_menus_and_keys(cx: &mut App, t: &I18n, hide_app_menu: bool) {
    let mut bindings = vec![
        KeyBinding::new(mod_key!("n"), NewTask, None),
        KeyBinding::new(mod_key!("shift-n"), NewBtTask, None),
        KeyBinding::new(mod_key!("o"), OpenTorrentFile, None),
        KeyBinding::new(mod_key!("l"), ShowTaskList, None),
        KeyBinding::new(mod_key!("shift-p"), PauseAll, None),
        KeyBinding::new(mod_key!("shift-r"), ResumeAll, None),
        KeyBinding::new(mod_key!("shift-a"), SelectAllTasks, Some("!Input")),
        KeyBinding::new(mod_key!(","), OpenPreferences, None),
        KeyBinding::new(mod_key!("q"), QuitApp, None),
        KeyBinding::new(mod_key!("r"), ReloadUi, None),
        KeyBinding::new(mod_key!("w"), CloseWindow, None),
        KeyBinding::new(mod_key!("f"), FocusSearch, Some("!Input")),
        KeyBinding::new(mod_key!("a"), SelectAllTasks, Some("!Input")),
        KeyBinding::new("delete", DeleteSelected, Some("!Input")),
    ];
    if cfg!(target_os = "macos") {
        bindings.push(KeyBinding::new("backspace", DeleteSelected, Some("!Input")));
        bindings.push(KeyBinding::new("cmd-m", MinimizeWindow, None));
        bindings.push(KeyBinding::new("cmd-h", HideApp, None));
        bindings.push(KeyBinding::new("cmd-alt-h", HideOtherApps, None));
        bindings.push(KeyBinding::new("ctrl-cmd-f", ToggleFullscreen, None));
    } else {
        bindings.push(KeyBinding::new("f11", ToggleFullscreen, None));
    }
    cx.bind_keys(bindings);

    register_menu_actions(cx);
    MENU_HIDDEN.store(
        !cfg!(target_os = "macos") && hide_app_menu,
        Ordering::Relaxed,
    );
    update_native_menus(cx, t);
}

fn register_menu_actions(cx: &mut App) {
    cx.on_action(|_: &NewTask, cx| emit(cx, ShellCommand::OpenNewTask(None)));
    cx.on_action(|_: &NewBtTask, cx| emit(cx, ShellCommand::OpenNewBtTask));
    cx.on_action(|_: &OpenTorrentFile, cx| emit(cx, ShellCommand::OpenFileDialog));
    cx.on_action(|_: &CreateTorrent, cx| emit(cx, ShellCommand::OpenCreateTorrent));
    cx.on_action(|_: &ShowTaskList, cx| emit(cx, ShellCommand::NavigateTasks));
    cx.on_action(|_: &PauseTask, cx| emit(cx, ShellCommand::PauseSelectedTasks));
    cx.on_action(|_: &ResumeTask, cx| emit(cx, ShellCommand::ResumeSelectedTasks));
    cx.on_action(|_: &PauseAll, cx| emit(cx, ShellCommand::PauseAll));
    cx.on_action(|_: &ResumeAll, cx| emit(cx, ShellCommand::ResumeAll));
    cx.on_action(|_: &ClearRecentTasks, cx| emit(cx, ShellCommand::ClearRecentTasks));
    cx.on_action(|_: &OpenPreferences, cx| emit(cx, ShellCommand::NavigatePreferences));
    cx.on_action(|_: &CheckUpdates, cx| emit(cx, ShellCommand::CheckForUpdates));
    cx.on_action(|_: &ShowAbout, cx| emit(cx, ShellCommand::ShowAbout));
    cx.on_action(|_: &ShowMainWindow, cx| emit(cx, ShellCommand::ShowMain));
    cx.on_action(|_: &HideApp, cx| cx.hide());
    cx.on_action(|_: &HideOtherApps, cx| cx.hide_other_apps());
    cx.on_action(|_: &ShowAllApps, cx| cx.unhide_other_apps());
    cx.on_action(|_: &QuitApp, cx| emit(cx, ShellCommand::ConfirmQuit));
    cx.on_action(|_: &ReloadUi, cx| emit(cx, ShellCommand::ReloadUi));
    cx.on_action(|_: &CloseWindow, cx| emit(cx, ShellCommand::CloseWindow));
    cx.on_action(|_: &MinimizeWindow, cx| emit(cx, ShellCommand::MinimizeWindow));
    cx.on_action(|_: &MaximizeWindow, cx| emit(cx, ShellCommand::MaximizeWindow));
    cx.on_action(|_: &ToggleFullscreen, cx| emit(cx, ShellCommand::ToggleFullscreen));
    cx.on_action(|_: &BringAllToFront, cx| emit(cx, ShellCommand::BringAllToFront));
    cx.on_action(|_: &FocusSearch, cx| emit(cx, ShellCommand::FocusSearch));
    cx.on_action(|_: &SelectAllTasks, cx| emit(cx, ShellCommand::SelectAllTasks));
    cx.on_action(|_: &DeleteSelected, cx| emit(cx, ShellCommand::DeleteSelectedTasks));
    cx.on_action(|_: &ShowQuickPanel, cx| emit(cx, ShellCommand::ToggleFlyout));
    cx.on_action(|_: &OpenWebsite, _| {
        super::os_services::open_url_detached("https://risuko.app");
    });
    cx.on_action(|_: &OpenDocs, _| {
        super::os_services::open_url_detached("https://risuko.app/docs");
    });
    cx.on_action(|_: &OpenReleaseNotes, _| {
        super::os_services::open_url_detached("https://github.com/YueMiyuki/Risuko/releases");
    });
    cx.on_action(|_: &OpenReportProblem, _| {
        super::os_services::open_url_detached("https://github.com/YueMiyuki/Risuko/issues");
    });
}

fn emit(cx: &App, cmd: ShellCommand) {
    if let Some(bus) = cx.try_global::<ShellBus>() {
        bus.send(cmd);
    }
}

pub fn set_app_menu_hidden(cx: &mut App, hidden: bool, t: &I18n) {
    if cfg!(target_os = "macos") {
        return;
    }
    MENU_HIDDEN.store(hidden, Ordering::Relaxed);
    update_native_menus(cx, t);
}

fn build_primary_menu(t: &I18n) -> Menu {
    let mut items = vec![
        MenuItem::action(t.t("app.about"), ShowAbout),
        MenuItem::separator(),
        MenuItem::action(t.t("app.preferences"), OpenPreferences),
    ];
    if !updates_via_package_manager() {
        items.push(MenuItem::action(t.t("app.check-for-updates"), CheckUpdates));
    }
    if cfg!(target_os = "macos") {
        items.extend([
            MenuItem::separator(),
            MenuItem::action(t.t("app.hide"), HideApp),
            MenuItem::action(t.t("app.hide-others"), HideOtherApps),
            MenuItem::action(t.t("app.show-all"), ShowAllApps),
            MenuItem::separator(),
            MenuItem::action(t.t("app.quit"), QuitApp),
        ]);
        Menu {
            name: t.t("menu.app").into(),
            items,
            disabled: false,
        }
    } else {
        items.extend([
            MenuItem::action(t.t("app.show"), ShowMainWindow),
            MenuItem::separator(),
            MenuItem::action(t.t("app.quit"), QuitApp),
        ]);
        Menu {
            name: t.t("menu.file").into(),
            items,
            disabled: false,
        }
    }
}

fn build_task_menu(t: &I18n) -> Menu {
    let mut items = vec![
        MenuItem::action(t.t("task.new-task"), NewTask),
        MenuItem::action(t.t("task.new-bt-task"), NewBtTask),
        MenuItem::action(t.t("task.open-file"), OpenTorrentFile),
        MenuItem::action(t.t("task.create-torrent-menu"), CreateTorrent),
        MenuItem::separator(),
        MenuItem::action(t.t("app.task-list"), ShowTaskList),
        MenuItem::action(t.t("task.pause-task"), PauseTask),
        MenuItem::action(t.t("task.resume-task"), ResumeTask),
        MenuItem::action(t.t("task.delete-task"), DeleteSelected),
        MenuItem::separator(),
        MenuItem::action(t.t("task.pause-all-task"), PauseAll),
        MenuItem::action(t.t("task.resume-all-task"), ResumeAll),
        MenuItem::action(t.t("task.select-all-task"), SelectAllTasks),
    ];
    if cfg!(target_os = "macos") {
        items.push(MenuItem::separator());
        items.push(MenuItem::action(
            t.t("task.clear-recent-tasks"),
            ClearRecentTasks,
        ));
    }
    Menu {
        name: t.t("menu.task").into(),
        items,
        disabled: false,
    }
}

fn build_edit_menu(t: &I18n) -> Menu {
    Menu {
        name: t.t("menu.edit").into(),
        items: vec![
            MenuItem::os_action(
                t.t("edit.undo"),
                gpui_kit::component::input::Undo,
                OsAction::Undo,
            ),
            MenuItem::os_action(
                t.t("edit.redo"),
                gpui_kit::component::input::Redo,
                OsAction::Redo,
            ),
            MenuItem::separator(),
            MenuItem::os_action(
                t.t("edit.cut"),
                gpui_kit::component::input::Cut,
                OsAction::Cut,
            ),
            MenuItem::os_action(
                t.t("edit.copy"),
                gpui_kit::component::input::Copy,
                OsAction::Copy,
            ),
            MenuItem::os_action(
                t.t("edit.paste"),
                gpui_kit::component::input::Paste,
                OsAction::Paste,
            ),
            MenuItem::os_action(
                t.t("edit.select-all"),
                gpui_kit::component::input::SelectAll,
                OsAction::SelectAll,
            ),
        ],
        disabled: false,
    }
}

fn build_window_menu(t: &I18n) -> Menu {
    let mut items = vec![
        MenuItem::action(t.t("window.reload"), ReloadUi),
        MenuItem::action(t.t("window.close"), CloseWindow),
        MenuItem::action(t.t("window.minimize"), MinimizeWindow),
    ];
    if cfg!(target_os = "macos") {
        items.push(MenuItem::action(t.t("window.zoom"), MaximizeWindow));
    }
    items.push(MenuItem::action(
        t.t("window.toggle-fullscreen"),
        ToggleFullscreen,
    ));
    items.push(MenuItem::action(t.t("app.quick-panel"), ShowQuickPanel));
    if cfg!(target_os = "macos") {
        items.push(MenuItem::separator());
        items.push(MenuItem::action(t.t("window.front"), BringAllToFront));
    }
    Menu {
        name: t.t("menu.window").into(),
        items,
        disabled: false,
    }
}

fn build_help_menu(t: &I18n) -> Menu {
    Menu {
        name: t.t("menu.help").into(),
        items: vec![
            MenuItem::action(t.t("help.official-website"), OpenWebsite),
            MenuItem::action(t.t("help.manual"), OpenDocs),
            MenuItem::action(t.t("help.release-notes"), OpenReleaseNotes),
            MenuItem::separator(),
            MenuItem::action(t.t("help.report-problem"), OpenReportProblem),
        ],
        disabled: false,
    }
}

pub fn update_native_menus(cx: &mut App, t: &I18n) {
    if !cfg!(target_os = "macos") && MENU_HIDDEN.load(Ordering::Relaxed) {
        cx.set_menus(Vec::new());
        return;
    }
    cx.set_menus(vec![
        build_primary_menu(t),
        build_task_menu(t),
        build_edit_menu(t),
        build_window_menu(t),
        build_help_menu(t),
    ]);
}
