use risuko_engine::engine::options::json_u64;
use risuko_engine::engine::task::{DownloadTask, TaskStatus};
use risuko_util::now_secs;
use serde_json::{Map, Value};

use super::{manager, RisukoCore};
use crate::policies::{lock, MissedTask};
use crate::tasks::{DetailParts, TaskDetail, TaskList, TaskQuery};
use crate::utils::format::build_magnet_link;

const MAX_CELLS: u64 = 128;

fn not_found(gid: &str) -> String {
    format!("Task {gid} not found")
}

impl RisukoCore {
    pub async fn list_tasks(&self, query: &TaskQuery) -> Result<TaskList, String> {
        let mgr = manager().await?;
        let list = |tasks: &[DownloadTask]| TaskList::new(tasks, &mgr.stat_of(tasks), query);
        let mut list = mgr.read_tasks(list).await;
        list.retrying = self.policies.pending_retries();
        Ok(list)
    }

    pub async fn task_detail(&self, gid: &str, parts: DetailParts) -> Result<TaskDetail, String> {
        let mgr = manager().await?;
        let pieces = mgr.pieces(gid).await;
        let default_split = split(lock(&self.config).get_system_config()).unwrap_or(32);
        let view = |task: &DownloadTask| {
            let cells = split(&task.options).unwrap_or(default_split).min(MAX_CELLS);
            TaskDetail::of(task, parts, pieces.as_deref(), cells as usize)
        };
        let detail = mgr.read_task(gid, view).await;
        let mut detail = detail.ok_or_else(|| not_found(gid))?;
        if parts.peers {
            detail.peers = Some(mgr.peers(gid).await);
        }
        (detail.download_history, detail.upload_history) = self.policies.recorder.speeds(gid);
        Ok(detail)
    }

    pub async fn task_link(&self, gid: &str) -> Result<Option<String>, String> {
        let link = |task: &DownloadTask| match &task.info_hash {
            Some(hash) => Some(build_magnet_link(hash, Some(&task.name()))),
            None => task.link().map(String::from),
        };
        let link = manager().await?.read_task(gid, link).await;
        link.ok_or_else(|| not_found(gid))
    }

    pub async fn task_options(&self, gid: &str) -> Result<Map<String, Value>, String> {
        let options = |task: &DownloadTask| task.options.clone();
        let options = manager().await?.read_task(gid, options).await;
        options.ok_or_else(|| not_found(gid))
    }

    pub async fn missed_schedules(&self) -> Result<Vec<MissedTask>, String> {
        let now = now_secs();
        let missed = |tasks: &[DownloadTask]| {
            let missed = tasks.iter().filter(|task| task.missed_its_start(now));
            let missed = missed.map(|task| MissedTask {
                gid: task.gid.clone(),
                name: task.name_or_gid(),
                start_at: task.start_at.unwrap_or_default(),
            });
            missed.collect()
        };
        Ok(manager().await?.read_tasks(missed).await)
    }

    pub async fn scheduled_starts(&self) -> Result<Vec<u64>, String> {
        let now = now_secs();
        let starts = |tasks: &[DownloadTask]| {
            let is_due_later = |task: &&DownloadTask| {
                task.status == TaskStatus::Scheduled && !task.missed_its_start(now)
            };
            let due = tasks.iter().filter(is_due_later);
            let mut starts: Vec<u64> = due.filter_map(|task| task.start_at).collect();
            starts.sort_unstable();
            starts
        };
        Ok(manager().await?.read_tasks(starts).await)
    }
}

fn split(options: &Map<String, Value>) -> Option<u64> {
    options
        .get("split")
        .and_then(json_u64)
        .filter(|split| *split > 0)
}
