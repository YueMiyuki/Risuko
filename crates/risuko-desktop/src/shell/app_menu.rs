use std::rc::Rc;

use gpui_kit::component::input::{Copy, Cut, Paste, Redo, SelectAll, Undo};
use gpui_kit::{App, KeyBinding, KeyBindingContextPredicate, Menu, MenuItem, OsAction};
use risuko_core::i18n::I18n;

use super::os_services::updates_via_package_manager;
use super::{Command, ListAct, Place};
use crate::ui::shared::{i18n, prefs};

const IS_MAC: bool = cfg!(target_os = "macos");
const NOT_TYPING: Option<&str> = Some("!Input");
pub const QUIT_KEYS: &str = if IS_MAC { "⌘Q" } else { "Ctrl+Q" };

pub const WEBSITE: &str = "https://risuko.app";
pub const MANUAL: &str = "https://risuko.app/docs";
pub const RELEASES: &str = "https://github.com/YueMiyuki/Risuko/releases";
pub const ISSUES: &str = "https://github.com/YueMiyuki/Risuko/issues";

macro_rules! main {
    ($key:literal) => {
        if IS_MAC {
            concat!("cmd-", $key)
        } else {
            concat!("ctrl-", $key)
        }
    };
}

pub fn install(cx: &mut App) {
    let key = |keys, command: Command, context| KeyBinding::new(keys, command, context);
    let list = |keys, act, context| key(keys, Command::List(act), context);
    let mut keys = vec![
        key(main!("n"), Command::NewTask(None), None),
        key(main!("shift-n"), Command::PickFiles, None),
        key(main!("o"), Command::PickFiles, None),
        key(main!("l"), Command::Go(Place::Tasks), None),
        key(main!(","), Command::Go(Place::Settings), None),
        key(main!("q"), Command::Quit, None),
        key(main!("w"), Command::CloseMain, None),
        list(main!("r"), ListAct::Refresh, None),
        list(main!("shift-p"), ListAct::PauseAll, None),
        list(main!("shift-r"), ListAct::ResumeAll, None),
        list(main!("f"), ListAct::Search, NOT_TYPING),
        list(main!("a"), ListAct::SelectAll, NOT_TYPING),
        list(main!("shift-a"), ListAct::SelectAll, NOT_TYPING),
        list("delete", ListAct::Delete, NOT_TYPING),
    ];
    if IS_MAC {
        keys.extend([
            list("backspace", ListAct::Delete, NOT_TYPING),
            key("cmd-m", Command::Minimize, None),
            key("cmd-h", Command::HideApp, None),
            key("cmd-alt-h", Command::HideOthers, None),
            key("ctrl-cmd-f", Command::Fullscreen, None),
        ]);
    } else {
        keys.push(key("f11", Command::Fullscreen, None));
    }
    // A field with several lines would put in a tab and never let the focus go
    let typing = KeyBindingContextPredicate::parse("Input").ok().map(Rc::new);
    for (pressed, action) in [("tab", "root::Tab"), ("shift-tab", "root::TabPrev")] {
        let action = cx.build_action(action, None).ok();
        keys.extend(action.and_then(|action| {
            KeyBinding::load(pressed, action, typing.clone(), false, None, cx).ok()
        }));
    }
    cx.bind_keys(keys);
    update(cx);
}

pub fn update(cx: &mut App) {
    let is_hidden = !IS_MAC && prefs(cx).on("hide-app-menu");
    let menus = if is_hidden {
        Vec::new()
    } else {
        menus(&i18n(cx))
    };
    cx.set_menus(menus);
}

fn menus(t: &I18n) -> Vec<Menu> {
    let item = |key: &str, command| Some(MenuItem::action(t.t(key), command));
    let mac = |key: &str, command| IS_MAC.then(|| MenuItem::action(t.t(key), command));
    let line = || Some(MenuItem::separator());
    let mac_line = || IS_MAC.then(MenuItem::separator);
    let menu = |key: &str, items: Vec<Option<MenuItem>>| Menu {
        name: t.t(key).into(),
        items: items.into_iter().flatten().collect(),
        disabled: false,
    };
    let updates = (!updates_via_package_manager())
        .then(|| MenuItem::action(t.t("app.check-for-updates"), Command::CheckForUpdates));
    let show = (!IS_MAC).then(|| MenuItem::action(t.t("app.show"), Command::ShowMain));
    let list = |key: &str, act| item(key, Command::List(act));
    vec![
        menu(
            if IS_MAC { "menu.app" } else { "menu.file" },
            vec![
                item("app.about", Command::About),
                line(),
                item("app.preferences", Command::Go(Place::Settings)),
                updates,
                mac_line(),
                mac("app.hide", Command::HideApp),
                mac("app.hide-others", Command::HideOthers),
                mac("app.show-all", Command::ShowOthers),
                show,
                line(),
                item("app.quit", Command::Quit),
            ],
        ),
        menu(
            "menu.task",
            vec![
                item("task.new-task", Command::NewTask(None)),
                item("task.open-file", Command::PickFiles),
                item("task.create-torrent-menu", Command::CreateTorrent),
                line(),
                item("app.task-list", Command::Go(Place::Tasks)),
                list("task.pause-task", ListAct::Pause),
                list("task.resume-task", ListAct::Resume),
                list("task.delete-task", ListAct::Delete),
                line(),
                list("task.pause-all-task", ListAct::PauseAll),
                list("task.resume-all-task", ListAct::ResumeAll),
                list("task.select-all-task", ListAct::SelectAll),
                list("task.purge-record", ListAct::ClearFinished),
            ],
        ),
        edit_menu(t),
        menu(
            "menu.window",
            vec![
                list("window.reload", ListAct::Refresh),
                item("window.close", Command::CloseMain),
                item("window.minimize", Command::Minimize),
                mac("window.zoom", Command::Zoom),
                item("window.toggle-fullscreen", Command::Fullscreen),
                item("app.quick-panel", Command::ToggleFlyout),
                mac_line(),
                mac("window.front", Command::ShowMain),
            ],
        ),
        menu(
            "menu.help",
            vec![
                item("help.official-website", Command::Visit(WEBSITE)),
                item("help.manual", Command::Visit(MANUAL)),
                item("help.release-notes", Command::Visit(RELEASES)),
                line(),
                item("help.report-problem", Command::Visit(ISSUES)),
            ],
        ),
    ]
}

fn edit_menu(t: &I18n) -> Menu {
    Menu {
        name: t.t("menu.edit").into(),
        items: vec![
            MenuItem::os_action(t.t("edit.undo"), Undo, OsAction::Undo),
            MenuItem::os_action(t.t("edit.redo"), Redo, OsAction::Redo),
            MenuItem::separator(),
            MenuItem::os_action(t.t("edit.cut"), Cut, OsAction::Cut),
            MenuItem::os_action(t.t("edit.copy"), Copy, OsAction::Copy),
            MenuItem::os_action(t.t("edit.paste"), Paste, OsAction::Paste),
            MenuItem::os_action(t.t("edit.select-all"), SelectAll, OsAction::SelectAll),
        ],
        disabled: false,
    }
}
