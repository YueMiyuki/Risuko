use std::rc::Rc;

use gpui_kit::{App, Modifiers, Window};
use risuko_core::{TaskSortBy, TaskViewFilter};

use super::model::TaskToggleOp;
use super::tasks_view::TaskToolbarMenu;
use super::NavSection;

#[derive(Debug, Clone)]
pub struct TaskMove {
    pub gids: Vec<String>,
    pub target: String,
    pub after: bool,
}

pub type Dispatch = Rc<dyn Fn(WorkspaceAction, &mut Window, &mut App)>;

#[derive(Debug, Clone)]
pub enum ModalAction {
    Close,
    CheckUpdates,
    CopyAboutInfo,
    ConfirmUpdate,
    CancelUpdate,
    ConfirmQuit,
    ToggleDeleteFiles(bool),
    ConfirmDelete,
    OpenUrl(String),
    ApproveScript { command: String, args: String },
    DeclineScript { command: String, args: String },
    CancelShutdown,
    AcceptLegal,
}

#[derive(Debug, Clone)]
pub enum WorkspaceAction {
    OpenAddTask,
    SelectFilter(TaskViewFilter),
    SelectSection(NavSection),
    OpenAbout,
    ToggleEngineMode,

    SelectTask {
        gid: String,
        modifiers: Modifiers,
    },
    SetSelectedTasks(Vec<String>),
    OpenDetail(String),
    CloseDetail,
    ToggleTask {
        gid: String,
        name: String,
        op: TaskToggleOp,
        show_restart_dialog: bool,
    },
    DeleteTask {
        gid: String,
        delete_files: bool,
    },
    OpenFile {
        path: String,
        name: String,
    },
    RevealFolder {
        path: String,
        fallback_dir: Option<String>,
    },
    CopyLink(String),
    EditTask(String),
    ScheduleTask(String),
    CheckFiles {
        gid: String,
        name: String,
    },
    ToggleFiles(String),
    MoveTask(TaskMove),

    SelectTag(Option<String>),
    ChangeSort(TaskSortBy),
    ToggleSortDir,
    ChangePageSize(usize),
    ChangePage(usize),
    ToggleMenu(Option<TaskToolbarMenu>),
    ClearSearch,
    Refresh,
    ResumeAction,
    PauseAction,
    PurgeCompleted,
    ToggleSelectAll,
    BatchDelete {
        delete_files: bool,
    },

    Modal(ModalAction),
}
