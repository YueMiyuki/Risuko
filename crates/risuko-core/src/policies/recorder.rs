use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use risuko_engine::engine::stats::{
    DownloadStatsManager, DownloadStatsMinuteInput, DownloadStatsTaskInput,
};
use risuko_engine::engine::task::TaskKind;

use super::sample::Sample;

const SPEEDS_PER_TASK: usize = 60;
const TASKS_WITH_SPEEDS: usize = 200;

#[derive(Default)]
struct Speeds {
    download: VecDeque<u64>,
    upload: VecDeque<u64>,
    last: u64,
}

#[derive(Default)]
struct State {
    speeds: HashMap<String, Speeds>,
    samples: u64,
    minute: i64,
    month: String,
    tasks: HashMap<String, DownloadStatsTaskInput>,
    checked: HashSet<String>,
}

pub struct Recorder {
    pub(super) stats: Arc<DownloadStatsManager>,
    state: Mutex<State>,
    on_recorded: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

impl Recorder {
    pub(super) fn new(stats: Arc<DownloadStatsManager>) -> Self {
        Self {
            stats,
            state: Mutex::default(),
            on_recorded: OnceLock::new(),
        }
    }

    pub(crate) fn on_recorded(&self, hook: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_recorded.set(Box::new(hook));
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn speeds(&self, gid: &str) -> (Vec<u64>, Vec<u64>) {
        let state = self.state();
        let Some(speeds) = state.speeds.get(gid) else {
            return Default::default();
        };
        let list = |speeds: &VecDeque<u64>| speeds.iter().copied().collect();
        (list(&speeds.download), list(&speeds.upload))
    }

    pub(crate) fn forget(&self, gid: &str) {
        self.state().speeds.remove(gid);
    }

    // What a check finds on the disk was not downloaded now
    pub(crate) async fn count_anew(&self, gids: Vec<String>) {
        let was_sampled = {
            let state = self.state();
            gids.iter().any(|gid| state.tasks.contains_key(gid))
        };
        if was_sampled {
            self.flush().await;
        }
        self.state().checked.extend(gids);
    }

    pub(crate) fn cancel_count_anew(&self, gid: &str) {
        self.state().checked.remove(gid);
    }

    pub(crate) async fn record(&self, tasks: &[Sample]) {
        if tasks.is_empty() {
            return;
        }
        let checking = tasks.iter().filter(|task| task.is_checking);
        self.count_anew(checking.map(|task| task.gid.clone()).collect())
            .await;
        let now = chrono::Local::now();
        let minute = now.timestamp().div_euclid(60) * 60;
        let is_new_minute = self.state().minute != minute;
        if is_new_minute {
            self.flush().await;
        }
        let mut state = self.state();
        state.minute = minute;
        state.month = now.format("%Y-%m").to_string();
        state.samples += 1;
        for task in tasks {
            state.add(task);
        }
        state.drop_old_speeds();
    }

    pub(crate) async fn flush(&self) {
        let minute = {
            let mut state = self.state();
            if state.tasks.is_empty() {
                return;
            }
            DownloadStatsMinuteInput {
                minute: state.minute,
                month: state.month.clone(),
                tasks: state.tasks.drain().map(|(_, task)| task).collect(),
            }
        };
        match self.stats.record_minute(minute).await {
            Ok(()) => {
                if let Some(hook) = self.on_recorded.get() {
                    hook();
                }
            }
            Err(e) => tracing::warn!("Failed to record a minute of download stats: {e}"),
        }
    }
}

impl State {
    fn add(&mut self, task: &Sample) {
        let is_torrent = task.kind == TaskKind::Torrent;
        let shares = is_torrent || task.kind == TaskKind::Ed2k;
        let download = if task.is_seeding {
            0
        } else {
            task.download_speed
        };
        let upload = if shares { task.upload_speed } else { 0 };

        let speeds = self.speeds.entry(task.gid.clone()).or_default();
        speeds.last = self.samples;
        for (list, speed) in [
            (&mut speeds.download, download),
            (&mut speeds.upload, upload),
        ] {
            if list.len() == SPEEDS_PER_TASK {
                list.pop_front();
            }
            list.push_back(speed);
        }

        let is_unread = is_torrent && task.total == 0;
        if is_unread || task.is_checking {
            return;
        }
        let starts_over = self.checked.remove(&task.gid);
        let entry = self.tasks.entry(task.gid.clone());
        let entry = entry.or_insert_with(|| DownloadStatsTaskInput {
            gid: task.gid.clone(),
            kind: task.kind.as_str().to_string(),
            first_completed_length: Some(task.completed),
            completed_length: task.completed,
            download_speed_sum: 0,
            upload_speed_sum: 0,
            samples: 0,
            starts_over,
        });
        entry.completed_length = entry.completed_length.max(task.completed);
        entry.download_speed_sum = entry.download_speed_sum.saturating_add(download);
        entry.upload_speed_sum = entry.upload_speed_sum.saturating_add(upload);
        entry.samples += 1;
    }

    fn drop_old_speeds(&mut self) {
        while self.speeds.len() > TASKS_WITH_SPEEDS {
            let oldest = self.speeds.iter().min_by_key(|(_, speeds)| speeds.last);
            match oldest.map(|(gid, speeds)| (gid.clone(), speeds.last)) {
                Some((gid, last)) if last < self.samples => self.speeds.remove(&gid),
                _ => return,
            };
        }
    }
}
