use gpui_kit::component::native_menu::NativeMenu;
use gpui_kit::App;
use risuko_core::tasks::{TaskQuery, TaskSort, TaskState, TaskView};

use super::acts::{can_edit, can_schedule, toggle_label};
use crate::shell::{Command, ListAct, TaskAct};
use crate::ui::kit::MenuItems as _;
use crate::ui::shared::i18n;

const SORTS: [(TaskSort, &str); 4] = [
    (TaskSort::Default, "task.sort-default"),
    (TaskSort::Name, "task.sort-by-name"),
    (TaskSort::Size, "task.sort-by-size"),
    (TaskSort::Time, "task.sort-by-time"),
];

pub fn task_menu(task: &TaskView, cx: &App) -> NativeMenu {
    let t = i18n(cx);
    let item = |menu: NativeMenu, label: &str, act| {
        menu.pick(t.t(label), Command::Task(act, task.gid.clone()))
    };
    let mut menu = item(
        NativeMenu::new(),
        "task.task-detail-title",
        TaskAct::Details,
    );
    if task.state == TaskState::Complete {
        menu = item(menu, "task.open", TaskAct::Open);
    }
    menu = item(menu, "task.show-in-folder", TaskAct::ShowInFolder);
    if task.has_link {
        menu = item(menu, "task.copy-link", TaskAct::CopyLink);
    }
    menu = item(menu.separator(), toggle_label(task.state), TaskAct::Toggle);
    if can_schedule(task) {
        let label = if task.state == TaskState::Scheduled {
            "task.reschedule-task"
        } else {
            "task.schedule-task"
        };
        menu = item(menu, label, TaskAct::Schedule);
    }
    if can_edit(task) {
        menu = item(menu, "task.edit-task", TaskAct::Edit);
    }
    if task.can_check_files {
        menu = item(menu, "task.check-files", TaskAct::CheckFiles);
    }
    let delete = if task.state.is_stopped() {
        "task.remove-record"
    } else {
        "task.delete-task"
    };
    item(menu.separator(), delete, TaskAct::Delete)
}

pub fn selection_menu(cx: &App) -> NativeMenu {
    let t = i18n(cx);
    NativeMenu::new()
        .pick(
            t.t("task.resume-selected-tasks"),
            Command::List(ListAct::Resume),
        )
        .pick(
            t.t("task.pause-selected-tasks"),
            Command::List(ListAct::Pause),
        )
        .separator()
        .pick(
            t.t("task.delete-selected-tasks"),
            Command::List(ListAct::Delete),
        )
}

pub fn list_menu(query: &TaskQuery, tags: &[String], can_clear: bool, cx: &App) -> NativeMenu {
    let t = i18n(cx);
    let mut sorts = NativeMenu::new();
    for (sort, label) in SORTS {
        let command = Command::List(ListAct::SortBy(sort));
        sorts = sorts.choice(t.t(label), query.sort == sort, command);
    }
    let sorts = sorts.separator();
    let sorts = [
        ("task.sort-ascending", false),
        ("task.sort-descending", true),
    ]
    .into_iter()
    .fold(sorts, |menu, (label, descending)| {
        let is_chosen = query.descending == descending;
        menu.choice(
            t.t(label),
            is_chosen,
            Command::List(ListAct::TurnOrder(descending)),
        )
    });
    let mut menu = NativeMenu::new().submenu(t.t("task.sort"), sorts);
    if !tags.is_empty() {
        let all = NativeMenu::new()
            .choice(
                t.t("task.filter-tag-all"),
                query.tag.is_empty(),
                Command::PickTag(None),
            )
            .separator();
        let tags = tags.iter().fold(all, |menu, tag| {
            menu.choice(
                tag.clone(),
                query.tag == *tag,
                Command::PickTag(Some(tag.clone())),
            )
        });
        menu = menu.submenu(t.t("task.filter-tag-placeholder"), tags);
    }
    menu = menu
        .separator()
        .pick(
            t.t("task.select-all-task"),
            Command::List(ListAct::SelectAll),
        )
        .pick(t.t("task.refresh-list"), Command::List(ListAct::Refresh));
    if can_clear {
        menu = menu.separator().pick(
            t.t("task.purge-record"),
            Command::List(ListAct::ClearFinished),
        );
    }
    menu
}
