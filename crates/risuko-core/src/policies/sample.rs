use risuko_engine::engine::task::{DownloadTask, TaskKind};

#[derive(Debug, Clone)]
pub(crate) struct Sample {
    pub(crate) gid: String,
    pub(crate) kind: TaskKind,
    pub(crate) is_seeding: bool,
    pub(crate) is_checking: bool,
    pub(crate) total: u64,
    pub(crate) completed: u64,
    pub(crate) download_speed: u64,
    pub(crate) upload_speed: u64,
}

impl Sample {
    pub(crate) fn of(task: &DownloadTask) -> Self {
        Self {
            gid: task.gid.clone(),
            kind: task.kind,
            is_seeding: task.seeder,
            is_checking: task.checked_length().is_some(),
            total: task.total_length,
            completed: task.completed_length,
            download_speed: task.download_speed,
            upload_speed: task.upload_speed,
        }
    }
}
