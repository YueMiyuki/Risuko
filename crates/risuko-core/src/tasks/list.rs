use std::collections::BTreeSet;

use risuko_engine::engine::counts::{GlobalStat, TaskCounts};
use risuko_engine::engine::task::{DownloadTask, TaskStatus};
use serde::{Deserialize, Serialize};

use super::TaskView;
use crate::utils::fold::folded;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskFilter {
    #[default]
    All,
    Active,
    Waiting,
    Scheduled,
    Completed,
    Stopped,
}

impl TaskFilter {
    fn shows(self, status: TaskStatus) -> bool {
        match self {
            Self::All => true,
            Self::Active => status == TaskStatus::Active,
            Self::Waiting => matches!(status, TaskStatus::Waiting | TaskStatus::Paused),
            Self::Scheduled => status == TaskStatus::Scheduled,
            Self::Completed => status == TaskStatus::Complete,
            Self::Stopped => matches!(status, TaskStatus::Error | TaskStatus::Removed),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskSort {
    #[default]
    Default,
    Name,
    Size,
    Time,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskQuery {
    pub view: TaskFilter,
    pub text: String,
    pub tag: String,
    pub sort: TaskSort,
    pub descending: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskList {
    pub tasks: Vec<TaskView>,
    pub tags: Vec<String>,
    pub counts: TaskCounts,
    pub retrying: usize,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub progress: Option<f64>,
    pub total: u64,
    pub completed: u64,
}

fn group(task: &DownloadTask) -> u8 {
    match task.status {
        TaskStatus::Active => 0,
        TaskStatus::Waiting | TaskStatus::Paused => 1,
        TaskStatus::Scheduled => 2,
        TaskStatus::Complete | TaskStatus::Error | TaskStatus::Removed => 3,
    }
}

fn tag_of(task: &DownloadTask) -> Option<String> {
    let tag = task.tag.as_ref()?.trim().to_lowercase();
    (!tag.is_empty()).then_some(tag)
}

impl TaskList {
    pub fn new(tasks: &[DownloadTask], stat: &GlobalStat, query: &TaskQuery) -> Self {
        let in_view = |task: &&DownloadTask| query.view.shows(task.status);
        let mut shown: Vec<&DownloadTask> = tasks.iter().filter(in_view).collect();
        shown.sort_by_key(|task| group(task));

        let tags: BTreeSet<String> = shown.iter().filter_map(|task| tag_of(task)).collect();
        let started = shown.iter().filter(|t| t.status != TaskStatus::Scheduled);
        let (total, completed) = started.fold((0u64, 0u64), |(total, completed), task| {
            (
                total.saturating_add(task.total_length),
                completed.saturating_add(task.completed_length),
            )
        });

        let tag = query.tag.trim().to_lowercase();
        if !tag.is_empty() {
            shown.retain(|task| tag_of(task).as_ref() == Some(&tag));
        }
        let text = query.text.trim().to_lowercase();
        if !text.is_empty() {
            shown.retain(|task| {
                task.name().to_lowercase().contains(&text) || task.gid.contains(&text)
            });
        }
        match query.sort {
            TaskSort::Default => {}
            TaskSort::Name => shown.sort_by_cached_key(|task| {
                let name = task.name();
                (folded(&name), name.to_lowercase())
            }),
            TaskSort::Size => shown.sort_by_key(|task| task.total_length),
            TaskSort::Time => shown.sort_by_key(|task| task.created_at),
        }
        if query.descending && query.sort != TaskSort::Default {
            shown.reverse();
        }

        Self {
            tasks: shown.into_iter().map(TaskView::of).collect(),
            tags: tags.into_iter().collect(),
            counts: stat.counts,
            retrying: 0,
            download_speed: stat.download_speed,
            upload_speed: stat.upload_speed,
            progress: stat.progress(),
            total,
            completed,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task(gid: &str, status: TaskStatus) -> DownloadTask {
        DownloadTask {
            gid: gid.into(),
            status,
            uris: vec![format!("http://h/{gid}.bin")],
            ..Default::default()
        }
    }

    fn listed(tasks: &[DownloadTask], query: TaskQuery) -> Vec<String> {
        let list = TaskList::new(tasks, &GlobalStat::of(tasks), &query);
        list.tasks.into_iter().map(|task| task.gid).collect()
    }

    #[test]
    fn a_view_keeps_the_order_of_each_group() {
        let tasks = [
            task("c", TaskStatus::Complete),
            task("s", TaskStatus::Scheduled),
            task("w", TaskStatus::Waiting),
            task("a", TaskStatus::Active),
            task("p", TaskStatus::Paused),
            task("e", TaskStatus::Error),
        ];
        for (view, expected) in [
            (TaskFilter::All, vec!["a", "w", "p", "s", "c", "e"]),
            (TaskFilter::Active, vec!["a"]),
            (TaskFilter::Waiting, vec!["w", "p"]),
            (TaskFilter::Scheduled, vec!["s"]),
            (TaskFilter::Completed, vec!["c"]),
            (TaskFilter::Stopped, vec!["e"]),
        ] {
            let query = TaskQuery {
                view,
                ..Default::default()
            };
            assert_eq!(listed(&tasks, query), expected);
        }
    }

    #[test]
    fn tasks_can_be_found_and_sorted() {
        let sized = |gid: &str, total_length, tag: Option<&str>| DownloadTask {
            total_length,
            tag: tag.map(String::from),
            ..task(gid, TaskStatus::Waiting)
        };
        let tasks = [
            sized("beta", 5, Some(" Films ")),
            sized("alpha", 9, None),
            sized("gamma", 7, Some("films")),
        ];
        let query = |text: &str, tag: &str, sort, descending| TaskQuery {
            view: TaskFilter::All,
            text: text.into(),
            tag: tag.into(),
            sort,
            descending,
        };
        let default = TaskSort::Default;
        assert_eq!(listed(&tasks, query("ALPHA", "", default, true)), ["alpha"]);
        assert_eq!(
            listed(&tasks, query("", "FILMS", default, false)),
            ["beta", "gamma"]
        );
        let by_name = query("", "", TaskSort::Name, false);
        assert_eq!(listed(&tasks, by_name), ["alpha", "beta", "gamma"]);
        let by_size = query("", "", TaskSort::Size, true);
        assert_eq!(listed(&tasks, by_size), ["alpha", "gamma", "beta"]);
        let list = TaskList::new(
            &tasks,
            &GlobalStat::of(&tasks),
            &query("x", "", default, true),
        );
        assert_eq!((list.tags, list.total), (vec!["films".to_string()], 21));
    }
}
