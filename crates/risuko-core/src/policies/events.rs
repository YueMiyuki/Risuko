use risuko_engine::engine::counts::TaskCounts;
use serde::Serialize;

use crate::tasks::TaskError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MissedTask {
    pub gid: String,
    pub name: String,
    pub start_at: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StatUpdate {
    pub counts: TaskCounts,
    pub retrying: usize,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub progress: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
pub enum CoreEvent {
    TaskListChanged,
    StatUpdated(StatUpdate),
    DownloadStarted {
        gid: String,
        name: String,
    },
    DownloadStopped {
        gid: String,
        name: String,
    },
    DownloadPaused {
        gid: String,
        name: String,
        user_initiated: bool,
        count: usize,
    },
    DownloadComplete {
        gid: String,
        name: String,
        path: String,
        seeding: bool,
        missing_parts: bool,
    },
    DownloadFailed {
        gid: String,
        name: String,
        error: TaskError,
        will_retry: bool,
    },
    FilesChecked {
        gid: String,
        name: String,
        missing: u64,
        paused: bool,
    },
    CloudflareChallenge {
        gid: String,
        name: String,
        host: String,
        url: String,
        retried: bool,
    },
    MissedSchedules {
        tasks: Vec<MissedTask>,
    },
    UploadsChanged,
    ShareUpdated,
    AuthChanged,
    PreferencesChanged,
    ShutdownCountdown {
        seconds_left: Option<u32>,
    },
    ShutdownTriggered,
    ScriptNeedsApproval {
        command: String,
        args: String,
    },
    KeepAwake {
        awake: bool,
    },
}
