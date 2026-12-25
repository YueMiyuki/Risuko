use risuko_engine::engine::task::{DownloadTask, TaskKind, TaskStatus, UsenetRepairFailure};
use serde::Serialize;

mod detail;
mod list;

pub use detail::{DetailParts, FileView, MirrorView, TaskDetail, TorrentInfo};
pub use list::{TaskFilter, TaskList, TaskQuery, TaskSort};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Active,
    Seeding,
    Checking,
    Waiting,
    Paused,
    Scheduled,
    Complete,
    Error,
    Removed,
}

impl TaskState {
    pub fn of(task: &DownloadTask) -> Self {
        match task.status {
            TaskStatus::Active if task.checked_length().is_some() => Self::Checking,
            TaskStatus::Active if task.seeder => Self::Seeding,
            TaskStatus::Active => Self::Active,
            TaskStatus::Waiting => Self::Waiting,
            TaskStatus::Paused => Self::Paused,
            TaskStatus::Scheduled => Self::Scheduled,
            TaskStatus::Complete => Self::Complete,
            TaskStatus::Error => Self::Error,
            TaskStatus::Removed => Self::Removed,
        }
    }

    pub fn is_running(self) -> bool {
        matches!(self, Self::Active | Self::Seeding | Self::Checking)
    }

    pub fn is_stopped(self) -> bool {
        matches!(self, Self::Complete | Self::Error | Self::Removed)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskError {
    pub code: String,
    pub message: String,
    pub repair: Option<UsenetRepairFailure>,
}

impl TaskError {
    pub fn of(task: &DownloadTask) -> Self {
        Self {
            code: task.error_code.clone().unwrap_or_default(),
            message: reason_of(task.error_message.as_deref().unwrap_or_default()),
            repair: task.usenet_repair_failure.clone(),
        }
    }

    // A download that failed can be paused afterwards, and it still has to say why it stopped
    fn shown_for(task: &DownloadTask) -> Option<Self> {
        let has_failed = || task.error_code.as_ref().is_some_and(|code| code != "0");
        match task.status {
            TaskStatus::Error => Some(Self::of(task)),
            TaskStatus::Paused if has_failed() => Some(Self::of(task)),
            _ => None,
        }
    }
}

// The engine also says at which step it failed, which only helps in its log
pub(crate) fn reason_of(message: &str) -> String {
    if message.contains("is already registered") {
        return "This torrent is already in the list".to_string();
    }
    const STEPS: [&str; 7] = [
        "Download failed: ",
        "HTTP request failed: ",
        "Range probe request failed: ",
        "Stream error: ",
        "connection error: ",
        "request error: ",
        "io error: ",
    ];
    let mut reason = message;
    while let Some(rest) = STEPS.iter().find_map(|step| reason.strip_prefix(step)) {
        reason = rest;
    }
    let reason = match reason.rfind(" (os error ") {
        Some(at) if reason.ends_with(')') => &reason[..at],
        _ => reason,
    };
    let mut letters = reason.chars();
    let first = letters.next().map(|first| first.to_uppercase().to_string());
    first.unwrap_or_default() + letters.as_str()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskView {
    pub gid: String,
    pub name: String,
    pub state: TaskState,
    pub protocol: &'static str,
    pub shares: bool,
    pub total: u64,
    pub completed: u64,
    pub uploaded: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub seeders: u32,
    pub connections: u32,
    pub dir: String,
    pub path: String,
    pub tag: Option<String>,
    pub start_at: Option<u64>,
    pub error: Option<TaskError>,
    pub warning: Option<String>,
    pub files: usize,
    pub has_link: bool,
    pub can_check_files: bool,
    pub created_at: u64,
}

impl TaskView {
    pub fn of(task: &DownloadTask) -> Self {
        let state = TaskState::of(task);
        let read = task.checked_length();
        Self {
            gid: task.gid.clone(),
            name: task.name_or_gid(),
            state,
            protocol: protocol(task),
            shares: matches!(task.kind, TaskKind::Torrent | TaskKind::Ed2k),
            total: task.total_length,
            completed: read.map_or(task.completed_length, |read| read.min(task.total_length)),
            uploaded: task.upload_length,
            download_speed: task.download_speed,
            upload_speed: task.upload_speed,
            seeders: task.num_seeders,
            connections: task.connections,
            dir: task.dir.clone(),
            path: task.main_path(),
            tag: task.tag.clone().filter(|tag| !tag.trim().is_empty()),
            start_at: task.start_at.filter(|_| state == TaskState::Scheduled),
            error: TaskError::shown_for(task),
            warning: warning(task),
            files: task.files.len(),
            has_link: task.info_hash.is_some() || task.link().is_some(),
            can_check_files: can_check_files(task, state),
            created_at: task.created_at,
        }
    }

    pub fn progress(&self) -> f64 {
        match self.total {
            0 if self.state == TaskState::Complete => 1.0,
            0 => 0.0,
            total => (self.completed as f64 / total as f64).clamp(0.0, 1.0),
        }
    }

    pub fn seconds_left(&self) -> Option<u64> {
        let left = self.total.saturating_sub(self.completed);
        let is_loading = self.state == TaskState::Active && left > 0 && self.download_speed > 0;
        is_loading.then(|| left.div_ceil(self.download_speed))
    }
}

fn protocol(task: &DownloadTask) -> &'static str {
    let has_scheme = |scheme: &str| {
        let link = task.link().unwrap_or_default();
        link.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    match task.kind {
        // Its files are not known yet
        TaskKind::Torrent if task.num_pieces == 0 => "Magnet",
        TaskKind::Torrent => "BT",
        TaskKind::Ed2k => "eD2K",
        TaskKind::Slsk => "Soulseek",
        TaskKind::Usenet => "Usenet",
        TaskKind::M3u8 => "HLS",
        TaskKind::Metalink => "Metalink",
        TaskKind::Media => "Media",
        TaskKind::Adc => "ADC",
        TaskKind::Gnutella => "Gnutella",
        TaskKind::G2 => "G2",
        TaskKind::Ftp if has_scheme("sftp:") => "SFTP",
        TaskKind::Ftp if has_scheme("ftps:") => "FTPS",
        TaskKind::Ftp => "FTP",
        TaskKind::Http => "HTTP",
    }
}

fn warning(task: &DownloadTask) -> Option<String> {
    if task.missing_parts {
        return Some("task.missing-parts-tips".to_string());
    }
    let code = task.usenet_warning.as_ref()?;
    Some(format!("task.usenet-warning-{code}"))
}

fn can_check_files(task: &DownloadTask, state: TaskState) -> bool {
    task.kind == TaskKind::Torrent
        && task.num_pieces > 0
        && (state.is_running()
            || matches!(
                state,
                TaskState::Paused | TaskState::Complete | TaskState::Error
            ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_view_shows_what_is_checked_failed_or_planned() {
        let task = |status| DownloadTask {
            gid: "g".into(),
            kind: TaskKind::Torrent,
            status,
            total_length: 100,
            completed_length: 100,
            num_pieces: 4,
            start_at: Some(9),
            error_code: Some("2".into()),
            error_message: Some("Download failed: io error: timed out (os error 60)".into()),
            ..Default::default()
        };
        let checking = DownloadTask {
            verified_length: Some(40),
            ..task(TaskStatus::Active)
        };
        let view = TaskView::of(&checking);
        assert_eq!((view.state, view.completed), (TaskState::Checking, 40));
        assert!(view.can_check_files && view.error.is_none() && view.start_at.is_none());

        let failed = TaskView::of(&task(TaskStatus::Paused));
        assert_eq!(failed.error.unwrap().message, "Timed out");
        assert_eq!(failed.name, "g");

        let planned = TaskView::of(&task(TaskStatus::Scheduled));
        assert_eq!(planned.start_at, Some(9));
        assert!(!planned.can_check_files);
    }

    #[test]
    fn a_protocol_is_named_after_the_link_and_what_is_known() {
        let label = |kind, link: &str, num_pieces| {
            protocol(&DownloadTask {
                kind,
                uris: vec![link.into()],
                num_pieces,
                ..Default::default()
            })
        };
        assert_eq!(label(TaskKind::Ftp, "SFTP://h/a", 0), "SFTP");
        assert_eq!(label(TaskKind::Ftp, "ftps://h/a", 0), "FTPS");
        assert_eq!(label(TaskKind::Ftp, "ftp://h/a", 0), "FTP");
        assert_eq!(label(TaskKind::Torrent, "magnet:?xt=x", 0), "Magnet");
        assert_eq!(label(TaskKind::Torrent, "magnet:?xt=x", 3), "BT");
    }
}
