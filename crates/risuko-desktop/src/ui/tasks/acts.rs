use std::sync::Arc;

use gpui_kit::{App, Window};
use risuko_core::tasks::{TaskState, TaskView};
use risuko_core::RisukoCore;

use crate::shell::TaskAct;
use crate::ui::dialogs::add_task::{self, Seed};
use crate::ui::dialogs::confirm::{Answer, Confirm};
use crate::ui::dialogs::{edit_task, schedule};
use crate::ui::kit::toast::{self, Kind, Toast};
use crate::ui::shared::{ask_core, i18n, prefs};
use crate::ui::system;

pub fn name_of(task: &TaskView, cx: &App) -> String {
    if task.name.is_empty() || task.name == task.gid {
        i18n(cx).t("task.get-task-name")
    } else {
        task.name.clone()
    }
}

pub fn toggle_label(state: TaskState) -> &'static str {
    match state {
        TaskState::Seeding => "task.stop-seeding",
        TaskState::Active | TaskState::Checking => "task.pause-task",
        TaskState::Scheduled => "task.start-now",
        TaskState::Waiting | TaskState::Paused => "task.resume-task",
        TaskState::Complete | TaskState::Error | TaskState::Removed => "task.restart-task",
    }
}

pub fn delete_label(state: TaskState) -> &'static str {
    if state.is_stopped() {
        "task.remove-record"
    } else {
        "task.delete-task"
    }
}

pub fn can_edit(task: &TaskView) -> bool {
    !matches!(task.state, TaskState::Complete | TaskState::Removed)
}

pub fn can_schedule(task: &TaskView) -> bool {
    let is_idle = matches!(
        task.state,
        TaskState::Waiting | TaskState::Paused | TaskState::Scheduled
    );
    is_idle && !is_torrent(task)
}

pub fn is_torrent(task: &TaskView) -> bool {
    matches!(task.protocol, "BT" | "Magnet")
}

fn told(
    key: &'static str,
    name: String,
) -> impl FnOnce(Result<(), String>, &mut Window, &mut App) + 'static {
    move |answer, window, cx| {
        if answer.is_err() {
            let text = i18n(cx).t_args(key, &[("taskName", &name)]);
            toast::error(text, window, cx);
        }
    }
}

pub fn run(act: TaskAct, task: &TaskView, window: &mut Window, cx: &mut App) {
    let gid = task.gid.clone();
    match act {
        TaskAct::Toggle => toggle(task, window, cx),
        TaskAct::Open => system::open_file(&task.path, &task.name, window, cx),
        TaskAct::ShowInFolder => system::reveal(&task.path, &task.dir, window, cx),
        TaskAct::CopyLink => copy_link(gid, window, cx),
        TaskAct::CheckFiles => check_files(task, window, cx),
        TaskAct::Edit => edit_task::open(gid, window, cx),
        TaskAct::Schedule => schedule::open(gid, name_of(task, cx), task.start_at, window, cx),
        TaskAct::Restart => {
            ask_core(
                |core| async move { core.restart_task(&gid).await },
                window,
                cx,
                told("task.resume-task-fail", name_of(task, cx)),
            );
        }
        TaskAct::RestartWithOptions => restart_with_options(task, window, cx),
        TaskAct::Delete => delete(std::slice::from_ref(task), false, window, cx),
        TaskAct::DeleteWithFiles => delete(std::slice::from_ref(task), true, window, cx),
        TaskAct::Details => {}
    }
}

fn toggle(task: &TaskView, window: &mut Window, cx: &mut App) {
    let (gid, name) = (task.gid.clone(), name_of(task, cx));
    match task.state {
        TaskState::Seeding => {
            let text = i18n(cx).t("task.bt-stopping-seeding-tip");
            Toast::new(Kind::Info, text).lasting(8).show(window, cx);
            let stop = |core: Arc<RisukoCore>| async move { core.stop_seeding(&gid).await };
            ask_core(stop, window, cx, told("task.pause-task-fail", name));
        }
        TaskState::Active | TaskState::Checking => {
            let pause = |core: Arc<RisukoCore>| async move { core.pause_tasks(&[gid]).await };
            ask_core(pause, window, cx, move |answer, window, cx| match answer {
                Ok(()) => {
                    let text = [("taskName", name.as_str())];
                    let text = i18n(cx).t_args("task.download-pause-message", &text);
                    let paused = Toast::new(Kind::Info, text).replacing("queue");
                    paused.show(window, cx);
                }
                Err(_) => told("task.pause-task-fail", name)(answer, window, cx),
            });
        }
        TaskState::Scheduled => {
            let start = |core: Arc<RisukoCore>| async move { core.start_task_now(&gid).await };
            ask_core(start, window, cx, told("task.start-now-fail", name));
        }
        TaskState::Waiting | TaskState::Paused => {
            let resume = |core: Arc<RisukoCore>| async move { core.resume_tasks(&[gid]).await };
            ask_core(resume, window, cx, told("task.resume-task-fail", name));
        }
        TaskState::Complete => restart_with_options(task, window, cx),
        TaskState::Error | TaskState::Removed => run(TaskAct::Restart, task, window, cx),
    }
}

fn copy_link(gid: String, window: &Window, cx: &mut App) {
    ask_core(
        |core| async move { core.task_link(&gid).await },
        window,
        cx,
        |link, window, cx| match link {
            Ok(Some(link)) => system::copy(link, "task.copy-link-success", window, cx),
            Ok(None) => {}
            Err(err) => toast::error(err, window, cx),
        },
    );
}

fn check_files(task: &TaskView, window: &Window, cx: &mut App) {
    let (gid, name) = (task.gid.clone(), name_of(task, cx));
    let text = i18n(cx).t_args("task.check-files-message", &[("taskName", &name)]);
    toast::info(text, window, cx);
    ask_core(
        |core| async move { core.check_task_files(&gid).await },
        window,
        cx,
        move |answer, window, cx| {
            if let Err(err) = answer {
                let text = i18n(cx).t_args("task.check-files-fail", &[("taskName", &name)]);
                toast::error(format!("{text}: {err}"), window, cx);
            }
        },
    );
}

fn restart_with_options(task: &TaskView, window: &Window, cx: &mut App) {
    let (gid, name) = (task.gid.clone(), task.name.clone());
    let task = task.clone();
    ask_core(
        |core| async move {
            let link = core.task_link(&gid).await?;
            Ok::<_, String>((link, core.task_options(&gid).await?))
        },
        window,
        cx,
        move |answer, window, cx| match answer {
            Ok((Some(link), options)) => {
                let seed = Seed {
                    links: vec![link],
                    options,
                    name: Some(name),
                    ..Seed::default()
                };
                add_task::open(seed, window, cx);
            }
            Ok((None, _)) => run(TaskAct::Restart, &task, window, cx),
            Err(err) => toast::error(err, window, cx),
        },
    );
}

pub fn delete(tasks: &[TaskView], with_files: bool, window: &mut Window, cx: &mut App) {
    let Some(first) = tasks.first() else {
        return;
    };
    let t = i18n(cx);
    let name = name_of(first, cx);
    let count = tasks.len().to_string();
    let is_record = first.state.is_stopped();
    let gids: Vec<String> = tasks.iter().map(|task| task.gid.clone()).collect();
    let done = match (tasks.len(), is_record) {
        (1, true) => ["task.remove-record-success", "task.remove-record-fail"],
        (1, false) => ["task.delete-task-success", "task.delete-task-fail"],
        _ => [
            "task.batch-delete-task-success",
            "task.batch-delete-task-fail",
        ],
    }
    .map(|key| t.t_args(key, &[("taskName", &name)]));
    if prefs(cx).on("no-confirm-before-delete-task") {
        return remove(gids, with_files, done, window, cx);
    }
    let (title, text) = match (tasks.len(), is_record) {
        (1, true) => ("task.remove-record", "task.remove-record-confirm"),
        (1, false) => ("task.delete-task", "task.delete-task-confirm"),
        _ => (
            "task.delete-selected-tasks",
            "task.batch-delete-task-confirm",
        ),
    };
    let option = if is_record && tasks.len() == 1 {
        "task.remove-record-label"
    } else {
        "task.delete-task-label"
    };
    let text = t.t_args(text, &[("taskName", &name), ("count", &count)]);
    Confirm::ask("delete", t.t(title), cx)
        .text(text)
        .option(t.t(option), with_files)
        .no(t.t("app.no"))
        .danger()
        .then(window, cx, move |answer, window, cx| {
            if let Answer::Yes { option } = answer {
                remove(gids, option, done, window, cx);
            }
        });
}

fn remove(
    gids: Vec<String>,
    with_files: bool,
    [done, failed]: [String; 2],
    window: &Window,
    cx: &mut App,
) {
    ask_core(
        move |core| async move { core.remove_tasks(&gids, with_files).await },
        window,
        cx,
        move |answer, window, cx| match answer {
            Ok(None) => toast::success(done, window, cx),
            Ok(Some(kept)) => {
                let text = i18n(cx).t("task.remove-task-file-fail");
                toast::error(format!("{text}\n{kept}"), window, cx);
            }
            Err(err) => toast::error(format!("{failed}: {err}"), window, cx),
        },
    );
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Batch {
    Pause,
    Resume,
    Clear,
}

// Every task when no selection is given
pub fn run_batch(batch: Batch, chosen: Option<Vec<String>>, window: &Window, cx: &mut App) {
    let of = |all: [&'static str; 2], chosen_keys: [&'static str; 2]| {
        if chosen.is_some() {
            chosen_keys
        } else {
            all
        }
    };
    let [done, failed] = match batch {
        Batch::Pause => of(
            ["task.pause-all-task-success", "task.pause-all-task-fail"],
            [
                "task.pause-selected-tasks-success",
                "task.pause-selected-tasks-fail",
            ],
        ),
        Batch::Resume => of(
            ["task.resume-all-task-success", "task.resume-all-task-fail"],
            [
                "task.resume-selected-tasks-success",
                "task.resume-selected-tasks-fail",
            ],
        ),
        Batch::Clear => ["task.purge-record-success", "task.purge-record-fail"],
    };
    ask_core(
        move |core| async move {
            match (batch, chosen) {
                (Batch::Pause, Some(gids)) => core.pause_tasks(&gids).await,
                (Batch::Pause, None) => core.pause_all().await,
                (Batch::Resume, Some(gids)) => core.resume_tasks(&gids).await,
                (Batch::Resume, None) => core.resume_all().await,
                (Batch::Clear, _) => core.clear_finished().await,
            }
        },
        window,
        cx,
        move |answer, window, cx| match answer {
            Ok(()) => toast::success(i18n(cx).t(done), window, cx),
            Err(_) => toast::error(i18n(cx).t(failed), window, cx),
        },
    );
}
