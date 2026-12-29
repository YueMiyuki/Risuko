use serde::Serialize;
use serde_json::Value;

use super::task::{DownloadTask, TaskStatus};
use super::util::now_secs;

pub(super) const SCHEDULE_GRACE_SECS: u64 = 300;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCounts {
    pub all: usize,
    pub active: usize,
    pub checking: usize,
    pub waiting: usize,
    pub paused: usize,
    pub scheduled: usize,
    pub missed: usize,
    pub completed: usize,
    pub stopped: usize,
}

impl TaskCounts {
    pub fn pending_waiting(&self) -> usize {
        self.waiting.saturating_sub(self.paused)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GlobalStat {
    pub counts: TaskCounts,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub active_length: u64,
    pub active_completed: u64,
}

impl DownloadTask {
    pub fn missed_its_start(&self, now_secs: u64) -> bool {
        let is_overdue = |start: u64| now_secs.saturating_sub(start) > SCHEDULE_GRACE_SECS;
        self.status == TaskStatus::Scheduled
            && (self.schedule_missed || self.start_at.is_some_and(is_overdue))
    }
}

impl GlobalStat {
    pub fn of(tasks: &[DownloadTask]) -> Self {
        let now = now_secs();
        let mut stat = Self::default();
        let counts = &mut stat.counts;
        counts.all = tasks.len();
        for task in tasks {
            match task.status {
                TaskStatus::Active => {
                    counts.active += 1;
                    counts.checking += usize::from(task.checked_length().is_some());
                    stat.download_speed += task.download_speed;
                    stat.upload_speed += task.upload_speed;
                    stat.active_length = stat.active_length.saturating_add(task.total_length);
                    stat.active_completed =
                        stat.active_completed.saturating_add(task.completed_length);
                }
                TaskStatus::Waiting => counts.waiting += 1,
                TaskStatus::Paused => {
                    counts.waiting += 1;
                    counts.paused += 1;
                }
                TaskStatus::Scheduled => {
                    counts.scheduled += 1;
                    counts.missed += usize::from(task.missed_its_start(now));
                }
                TaskStatus::Complete => counts.completed += 1,
                TaskStatus::Error | TaskStatus::Removed => counts.stopped += 1,
            }
        }
        stat
    }

    pub fn progress(&self) -> Option<f64> {
        let is_known = self.counts.active > 0 && self.active_length > 0;
        is_known.then(|| (self.active_completed as f64 / self.active_length as f64).min(1.0))
    }

    pub fn to_rpc(&self) -> Value {
        let counts = &self.counts;
        let stopped = (counts.completed + counts.stopped).to_string();
        serde_json::json!({
            "numActive": counts.active.to_string(),
            "numWaiting": (counts.waiting + counts.scheduled).to_string(),
            "numStopped": stopped,
            "numStoppedTotal": stopped,
            "numCompleted": counts.completed.to_string(),
            "numStoppedError": counts.stopped.to_string(),
            "numScheduled": counts.scheduled.to_string(),
            "numScheduleMissed": counts.missed.to_string(),
            "numPaused": counts.paused.to_string(),
            "downloadSpeed": self.download_speed.to_string(),
            "uploadSpeed": self.upload_speed.to_string(),
        })
    }
}
