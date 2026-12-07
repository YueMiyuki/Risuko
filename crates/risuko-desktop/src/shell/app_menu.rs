use gpui_kit::{actions, App, KeyBinding, Menu, MenuItem, OsAction};
use risuko_core::i18n::I18n;

use super::os_services::updates_via_package_manager;
use super::{ShellBus, ShellCommand};

actions!(
    risuko,
    [
        NewTask,
        NewBtTask,
        OpenTorrentFile,
        PauseAll,
        ResumeAll,
        OpenPreferences,
        CheckUpdates,
        ShowAbout,
        QuitApp,
        ReloadUi,
        FocusSearch,
        SelectAllTasks,
        DeleteSelected,
        OpenDocs,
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

pub fn install_app_menus_and_keys(cx: &mut App, t: &I18n) {
    let mut bindings = vec![
        KeyBinding::new(mod_key!("n"), NewTask, None),
        KeyBinding::new(mod_key!("shift-n"), NewBtTask, None),
        KeyBinding::new(mod_key!("o"), OpenTorrentFile, None),
        KeyBinding::new(mod_key!(","), OpenPreferences, None),
        KeyBinding::new(mod_key!("q"), QuitApp, None),
        KeyBinding::new(mod_key!("r"), ReloadUi, None),
        KeyBinding::new(mod_key!("f"), FocusSearch, Some("!Input")),
        KeyBinding::new(mod_key!("a"), SelectAllTasks, Some("!Input")),
        KeyBinding::new("delete", DeleteSelected, Some("!Input")),
    ];
    if cfg!(target_os = "macos") {
        bindings.push(KeyBinding::new("backspace", DeleteSelected, Some("!Input")));
    }
    cx.bind_keys(bindings);

    cx.on_action(|_: &NewTask, cx| emit(cx, ShellCommand::OpenNewTask(None)));
    cx.on_action(|_: &NewBtTask, cx| emit(cx, ShellCommand::OpenNewBtTask));
    cx.on_action(|_: &OpenTorrentFile, cx| emit(cx, ShellCommand::OpenFileDialog));
    cx.on_action(|_: &PauseAll, cx| emit(cx, ShellCommand::PauseAll));
    cx.on_action(|_: &ResumeAll, cx| emit(cx, ShellCommand::ResumeAll));
    cx.on_action(|_: &OpenPreferences, cx| emit(cx, ShellCommand::NavigatePreferences));
    cx.on_action(|_: &CheckUpdates, cx| emit(cx, ShellCommand::CheckForUpdates));
    cx.on_action(|_: &ShowAbout, cx| emit(cx, ShellCommand::ShowAbout));
    cx.on_action(|_: &QuitApp, cx| emit(cx, ShellCommand::ConfirmQuit));
    cx.on_action(|_: &ReloadUi, cx| emit(cx, ShellCommand::ReloadUi));
    cx.on_action(|_: &FocusSearch, cx| emit(cx, ShellCommand::FocusSearch));
    cx.on_action(|_: &SelectAllTasks, cx| emit(cx, ShellCommand::SelectAllTasks));
    cx.on_action(|_: &DeleteSelected, cx| emit(cx, ShellCommand::DeleteSelectedTasks));
    cx.on_action(|_: &ShowQuickPanel, cx| emit(cx, ShellCommand::ToggleFlyout));
    cx.on_action(|_: &OpenDocs, _| {
        let _ = super::os_services::open_url("https://risuko.app/docs");
    });

    update_native_menus(cx, t);
}

fn emit(cx: &App, cmd: ShellCommand) {
    if let Some(bus) = cx.try_global::<ShellBus>() {
        bus.send(cmd);
    }
}

pub fn update_native_menus(cx: &mut App, t: &I18n) {
    let mut app_items = vec![
        MenuItem::action(t.t("app.about"), ShowAbout),
        MenuItem::separator(),
        MenuItem::action(t.t("app.preferences"), OpenPreferences),
    ];
    if !updates_via_package_manager() {
        app_items.push(MenuItem::action(t.t("app.check-for-updates"), CheckUpdates));
    }
    app_items.push(MenuItem::separator());
    app_items.push(MenuItem::action(t.t("app.quit"), QuitApp));

    let task_items = vec![
        MenuItem::action(t.t("task.new-task"), NewTask),
        MenuItem::action(t.t("task.new-bt-task"), NewBtTask),
        MenuItem::action(t.t("task.open-file"), OpenTorrentFile),
        MenuItem::separator(),
        MenuItem::action(t.t("task.resume-all-task"), ResumeAll),
        MenuItem::action(t.t("task.pause-all-task"), PauseAll),
        MenuItem::separator(),
        MenuItem::action(t.t("task.delete-selected-tasks"), DeleteSelected),
    ];

    let edit_items = vec![
        MenuItem::os_action("Undo", gpui_kit::component::input::Undo, OsAction::Undo),
        MenuItem::os_action("Redo", gpui_kit::component::input::Redo, OsAction::Redo),
        MenuItem::separator(),
        MenuItem::os_action("Cut", gpui_kit::component::input::Cut, OsAction::Cut),
        MenuItem::os_action(
            t.t("edit.copy"),
            gpui_kit::component::input::Copy,
            OsAction::Copy,
        ),
        MenuItem::os_action("Paste", gpui_kit::component::input::Paste, OsAction::Paste),
        MenuItem::os_action(
            t.t("task.select-all-task"),
            gpui_kit::component::input::SelectAll,
            OsAction::SelectAll,
        ),
    ];

    cx.set_menus(vec![
        Menu {
            name: "Risuko".into(),
            items: app_items,
            disabled: false,
        },
        Menu {
            name: t.t("menu.task").into(),
            items: task_items,
            disabled: false,
        },
        Menu {
            name: t.t("menu.edit").into(),
            items: edit_items,
            disabled: false,
        },
        Menu {
            name: t.t("menu.window").into(),
            items: vec![
                MenuItem::action(t.t("window.reload"), ReloadUi),
                MenuItem::action(t.t("app.quick-panel"), ShowQuickPanel),
            ],
            disabled: false,
        },
        Menu {
            name: t.t("menu.help").into(),
            items: vec![MenuItem::action(t.t("help.manual"), OpenDocs)],
            disabled: false,
        },
    ]);
}
