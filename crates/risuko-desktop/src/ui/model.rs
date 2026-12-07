use std::path::Path;

use gpui_kit::Hsla;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{RisukoCore, TaskDetailSnapshot, TaskSortBy, TaskViewFilter};
use serde_json::Value;

use crate::shell::os_services;
use crate::ui::theme::RisukoPalette;
use crate::ui::TaskDensity;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskToggleOp {
    StopSeeding,
    Pause,
    StartNow,
    Resume,
    Restart,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowDoubleClick {
    OpenFile,
    Toggle(TaskToggleOp),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Active { seeding: bool },
    Waiting,
    Paused,
    Scheduled { start_at: Option<u64> },
    Complete,
    Error { message: Option<String> },
    Removed,
}

impl TaskStatus {
    pub fn dot_color(&self, palette: &RisukoPalette) -> Hsla {
        match self {
            Self::Active { seeding: true } => palette.status_seeding,
            Self::Active { seeding: false } => palette.status_active,
            Self::Waiting | Self::Paused => palette.status_waiting,
            Self::Complete => palette.status_complete,
            Self::Error { .. } => palette.status_error,
            Self::Scheduled { .. } => palette.status_scheduled,
            Self::Removed => palette.text_3,
        }
    }

    pub fn bar_color(&self, palette: &RisukoPalette) -> Hsla {
        match self {
            Self::Active { seeding: true } => palette.status_seeding,
            Self::Active { seeding: false } => palette.status_active,
            Self::Complete => palette.status_complete,
            Self::Error { .. } => palette.status_error,
            Self::Scheduled { .. } => palette.status_scheduled,
            Self::Waiting | Self::Paused | Self::Removed => palette.text_3,
        }
    }

    pub fn badge_text(&self) -> &'static str {
        match self {
            Self::Active { seeding: true } => "SEEDING",
            Self::Active { seeding: false } => "ACTIVE",
            Self::Waiting => "WAITING",
            Self::Paused => "PAUSED",
            Self::Scheduled { .. } => "SCHEDULED",
            Self::Complete => "COMPLETE",
            Self::Error { .. } => "ERROR",
            Self::Removed => "REMOVED",
        }
    }

    pub fn is_active_or_waiting(&self) -> bool {
        matches!(self, Self::Active { .. } | Self::Waiting)
    }

    pub fn can_edit(&self) -> bool {
        matches!(
            self,
            Self::Active { .. } | Self::Waiting | Self::Paused | Self::Scheduled { .. }
        )
    }

    pub fn can_schedule(&self) -> bool {
        matches!(self, Self::Paused | Self::Waiting | Self::Scheduled { .. })
    }

    pub fn primary_toggle_op(&self) -> TaskToggleOp {
        match self {
            Self::Active { seeding: true } => TaskToggleOp::StopSeeding,
            Self::Active { seeding: false } => TaskToggleOp::Pause,
            Self::Scheduled { .. } => TaskToggleOp::StartNow,
            Self::Waiting | Self::Paused => TaskToggleOp::Resume,
            Self::Complete | Self::Error { .. } | Self::Removed => TaskToggleOp::Restart,
        }
    }

    pub fn double_click_action(&self) -> RowDoubleClick {
        match self {
            Self::Complete => RowDoubleClick::OpenFile,
            Self::Active { .. }
            | Self::Waiting
            | Self::Paused
            | Self::Scheduled { .. }
            | Self::Error { .. }
            | Self::Removed => RowDoubleClick::Toggle(self.primary_toggle_op()),
        }
    }

    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Error { message } => message.as_deref(),
            Self::Active { .. }
            | Self::Waiting
            | Self::Paused
            | Self::Scheduled { .. }
            | Self::Complete
            | Self::Removed => None,
        }
    }

    pub fn reorder_group(&self) -> Option<u8> {
        match self {
            Self::Active { .. } => Some(0),
            Self::Waiting | Self::Paused => Some(1),
            Self::Scheduled { .. } => Some(2),
            Self::Complete | Self::Error { .. } | Self::Removed => None,
        }
    }

    pub fn scheduled_start(&self) -> Option<u64> {
        match self {
            Self::Scheduled { start_at } => *start_at,
            Self::Active { .. }
            | Self::Waiting
            | Self::Paused
            | Self::Complete
            | Self::Error { .. }
            | Self::Removed => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskProtocol {
    BitTorrent,
    Magnet,
    Ed2k,
    Usenet,
    Ftp,
    Hls,
    Http,
}

impl TaskProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::BitTorrent => "BT",
            Self::Magnet => "Magnet",
            Self::Ed2k => "eD2K",
            Self::Usenet => "Usenet",
            Self::Ftp => "FTP",
            Self::Hls => "HLS",
            Self::Http => "HTTP",
        }
    }
}

#[derive(Debug, Clone)]
pub struct TaskFile {
    pub index: usize,
    pub path: String,
    pub name: String,
    pub length: u64,
    pub completed_length: u64,
    pub selected: bool,
}

#[derive(Debug, Clone)]
pub struct MirrorItem {
    pub uri: String,
    pub status: String,
}

#[derive(Debug, Clone)]
pub struct TaskItem {
    pub gid: String,
    pub name: String,
    pub status: TaskStatus,
    pub protocol: TaskProtocol,
    pub is_bt: bool,
    pub total_length: u64,
    pub completed_length: u64,
    pub upload_length: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub num_seeders: u64,
    pub connections: u64,
    pub dir: String,
    pub primary_path: Option<String>,
    pub copy_uri: Option<String>,
    pub tag: Option<String>,
    pub info_hash: Option<String>,
    pub info_hash_v2: Option<String>,
    pub comment: Option<String>,
    pub creation_date: Option<u64>,
    pub piece_length: u64,
    pub num_pieces: u64,
    pub files: Vec<TaskFile>,
    pub mirrors: Vec<MirrorItem>,
    pub trackers: Vec<String>,
}

impl TaskItem {
    pub fn from_value(v: &Value) -> Self {
        let gid = val_str(v, "gid").to_string();
        let total_length = val_u64(v, "totalLength");
        let completed_length = val_u64(v, "completedLength");
        let info_hash = non_empty_str(v, "infoHash");
        let is_bt = v.get("bittorrent").is_some_and(|b| !b.is_null()) || info_hash.is_some();
        let status = parse_status(v, is_bt, total_length, completed_length);
        let files = parse_files(v);
        let copy_uri = parse_copy_uri(v, info_hash.as_deref());
        let protocol = parse_protocol(v, is_bt, copy_uri.as_deref());
        let dir = val_str(v, "dir").to_string();
        let primary_path = files
            .first()
            .map(|f| f.path.clone())
            .filter(|p| !p.is_empty())
            .or_else(|| (!dir.is_empty()).then(|| dir.clone()));
        let name = parse_name(v, &files, &gid);
        let bt = v.get("bittorrent");
        let comment = bt.and_then(|b| non_empty_str(b, "comment"));
        let creation_date = bt.map(|b| val_u64(b, "creationDate")).filter(|&d| d > 0);
        let trackers = parse_trackers(bt);

        Self {
            gid,
            name,
            status,
            protocol,
            is_bt,
            total_length,
            completed_length,
            upload_length: val_u64(v, "uploadLength"),
            download_speed: val_u64(v, "downloadSpeed"),
            upload_speed: val_u64(v, "uploadSpeed"),
            num_seeders: val_u64(v, "numSeeders"),
            connections: val_u64(v, "connections"),
            dir,
            primary_path,
            copy_uri,
            tag: non_empty_str(v, "tag"),
            info_hash,
            info_hash_v2: non_empty_str(v, "infoHashV2"),
            comment,
            creation_date,
            piece_length: val_u64(v, "pieceLength"),
            num_pieces: val_u64(v, "numPieces"),
            files,
            mirrors: parse_mirrors(v),
            trackers,
        }
    }

    pub fn progress(&self) -> f32 {
        if self.total_length == 0 {
            if matches!(self.status, TaskStatus::Complete) {
                1.0
            } else {
                0.0
            }
        } else {
            ((self.completed_length as f64 / self.total_length as f64) as f32).clamp(0.0, 1.0)
        }
    }
}

#[derive(Debug, Clone)]
pub struct PeerItem {
    pub ip: String,
    pub port: String,
    pub client: String,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub seeder: bool,
}

impl PeerItem {
    pub fn from_value(v: &Value) -> Self {
        let client = non_empty_str(v, "peerClientName")
            .or_else(|| non_empty_str(v, "client"))
            .unwrap_or_else(|| "Peer".to_string());
        let seeder = v
            .get("seeder")
            .and_then(|s| s.as_bool().or_else(|| s.as_str().map(|x| x == "true")))
            .unwrap_or(false);
        Self {
            ip: val_str(v, "ip").to_string(),
            port: val_str(v, "port").to_string(),
            client,
            download_speed: val_u64(v, "downloadSpeed"),
            upload_speed: val_u64(v, "uploadSpeed"),
            seeder,
        }
    }
}

#[derive(Debug, Clone)]
pub struct TaskDetailModel {
    pub task: TaskItem,
    pub peers: Vec<PeerItem>,
    pub options: Value,
    pub download_history: Vec<u64>,
    pub upload_history: Vec<u64>,
    pub piece_grid: Vec<u8>,
}

impl From<TaskDetailSnapshot> for TaskDetailModel {
    fn from(snap: TaskDetailSnapshot) -> Self {
        Self {
            task: TaskItem::from_value(&snap.task),
            peers: snap.peers.iter().map(PeerItem::from_value).collect(),
            options: snap.options,
            download_history: snap.download_history,
            upload_history: snap.upload_history,
            piece_grid: snap.piece_grid,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidebarLayout {
    Expanded,
    Collapsed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteConfirm {
    Ask,
    Skip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotifyMode {
    Enabled,
    Silent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedometerMode {
    Hidden,
    Visible,
}

#[derive(Debug, Clone)]
pub struct DesktopConfig {
    pub run_mode: i64,
    pub legal_accepted: bool,
    pub sidebar_layout: SidebarLayout,
    pub density: TaskDensity,
    pub engine_mode: EngineMode,
    pub tray_speedometer: SpeedometerMode,
    pub task_notification: NotifyMode,
    pub delete_confirm: DeleteConfirm,
    pub new_task_show_downloading: bool,
    pub dir: String,
    pub split: String,
    pub history_directories: Vec<String>,
}

impl DesktopConfig {
    pub fn load(core: &RisukoCore) -> Self {
        let cfg = core.get_config().unwrap_or(Value::Null);
        Self::from_value(&cfg)
    }

    pub fn from_value(cfg: &Value) -> Self {
        let split = match cfg.get("split") {
            Some(Value::String(s)) if !s.is_empty() => s.clone(),
            Some(Value::Number(n)) => n.to_string(),
            _ => "16".to_string(),
        };
        let history_directories = cfg
            .get("history-directories")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        let density = match cfg.get("task-list-style").and_then(Value::as_str) {
            Some("card") => TaskDensity::Card,
            _ => TaskDensity::Compact,
        };
        let engine_mode = cfg
            .as_object()
            .map(EngineMode::from_config)
            .unwrap_or(EngineMode::Max);

        Self {
            run_mode: cfg
                .get("run-mode")
                .and_then(Value::as_i64)
                .unwrap_or(os_services::RUN_MODE_STANDARD),
            legal_accepted: cfg_bool(cfg, "legal-accepted", false),
            sidebar_layout: if cfg_bool(cfg, "sidebar-collapsed", false) {
                SidebarLayout::Collapsed
            } else {
                SidebarLayout::Expanded
            },
            density,
            engine_mode,
            tray_speedometer: if cfg_bool(cfg, "tray-speedometer", false) {
                SpeedometerMode::Visible
            } else {
                SpeedometerMode::Hidden
            },
            task_notification: if cfg_bool(cfg, "task-notification", true) {
                NotifyMode::Enabled
            } else {
                NotifyMode::Silent
            },
            delete_confirm: if cfg_bool(cfg, "no-confirm-before-delete-task", false) {
                DeleteConfirm::Skip
            } else {
                DeleteConfirm::Ask
            },
            new_task_show_downloading: cfg_bool(cfg, "new-task-show-downloading", true),
            dir: val_str(cfg, "dir").to_string(),
            split,
            history_directories,
        }
    }
}

pub fn filter_title_key(filter: TaskViewFilter) -> &'static str {
    match filter {
        TaskViewFilter::All => "task.all",
        TaskViewFilter::Active => "task.active",
        TaskViewFilter::Waiting => "task.waiting",
        TaskViewFilter::Completed => "task.completed",
        TaskViewFilter::Stopped => "task.stopped",
        TaskViewFilter::Scheduled => "task.scheduled",
    }
}

pub fn sort_label_key(sort: TaskSortBy) -> &'static str {
    match sort {
        TaskSortBy::Default => "task.sort-default",
        TaskSortBy::Name => "task.sort-by-name",
        TaskSortBy::Size => "task.sort-by-size",
        TaskSortBy::Time => "task.sort-by-time",
    }
}

pub fn format_epoch_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02} {hour:02}:{minute:02} UTC")
}

pub fn format_scheduled_start(start_at: Option<u64>) -> Option<String> {
    start_at.filter(|&ts| ts > 0).map(format_epoch_utc)
}

fn cfg_bool(cfg: &Value, key: &str, default: bool) -> bool {
    cfg.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn val_str<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

fn non_empty_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn val_u64(v: &Value, key: &str) -> u64 {
    match v.get(key) {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

fn parse_status(v: &Value, is_bt: bool, total: u64, completed: u64) -> TaskStatus {
    match val_str(v, "status") {
        "active" => TaskStatus::Active {
            seeding: is_bt && total > 0 && completed >= total,
        },
        "waiting" => TaskStatus::Waiting,
        "paused" => TaskStatus::Paused,
        "scheduled" => {
            let start_at = v
                .get("startAt")
                .or_else(|| v.get("scheduledAt"))
                .and_then(|x| {
                    x.as_u64()
                        .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
                })
                .filter(|&ts| ts > 0);
            TaskStatus::Scheduled { start_at }
        }
        "complete" => TaskStatus::Complete,
        "error" => TaskStatus::Error {
            message: non_empty_str(v, "errorMessage"),
        },
        _ => TaskStatus::Removed,
    }
}

fn parse_files(v: &Value) -> Vec<TaskFile> {
    let Some(arr) = v.get("files").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .map(|(i, f)| {
            let path = val_str(f, "path").to_string();
            let name = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_end_matches(".part").to_string())
                .unwrap_or_else(|| format!("#{}", i + 1));
            let selected = f
                .get("selected")
                .and_then(|s| s.as_bool().or_else(|| s.as_str().map(|x| x == "true")))
                .unwrap_or(true);
            TaskFile {
                index: i + 1,
                path,
                name,
                length: val_u64(f, "length"),
                completed_length: val_u64(f, "completedLength"),
                selected,
            }
        })
        .collect()
}

fn parse_copy_uri(v: &Value, info_hash: Option<&str>) -> Option<String> {
    if let Some(uri) = v
        .get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|u| u.first())
        .and_then(|u| non_empty_str(u, "uri"))
    {
        return Some(uri);
    }
    if let Some(ed2k) = non_empty_str(v, "ed2kLink") {
        return Some(ed2k);
    }
    info_hash.map(|h| format!("magnet:?xt=urn:btih:{h}"))
}

fn parse_protocol(v: &Value, is_bt: bool, copy_uri: Option<&str>) -> TaskProtocol {
    if is_bt {
        return TaskProtocol::BitTorrent;
    }
    let kind = val_str(v, "kind");
    if kind.eq_ignore_ascii_case("ed2k")
        || v.get("ed2kLink").is_some_and(|x| !x.is_null())
        || v.get("ed2k").is_some_and(|x| !x.is_null())
    {
        return TaskProtocol::Ed2k;
    }
    if kind.eq_ignore_ascii_case("usenet") || v.get("usenet").is_some_and(|x| !x.is_null()) {
        return TaskProtocol::Usenet;
    }
    if let Some(uri) = copy_uri {
        let lower = uri.to_ascii_lowercase();
        if lower.starts_with("magnet:") {
            return TaskProtocol::Magnet;
        }
        if lower.starts_with("ed2k://") {
            return TaskProtocol::Ed2k;
        }
        if lower.starts_with("ftp://") || lower.starts_with("sftp://") {
            return TaskProtocol::Ftp;
        }
        if lower.contains(".m3u8") {
            return TaskProtocol::Hls;
        }
    }
    TaskProtocol::Http
}

fn parse_name(v: &Value, files: &[TaskFile], gid: &str) -> String {
    if let Some(name) = v
        .get("bittorrent")
        .and_then(|b| b.get("info"))
        .and_then(|i| non_empty_str(i, "name"))
    {
        return name;
    }
    if let Some(first) = files.first() {
        if !first.path.is_empty() {
            return first.name.clone();
        }
    }
    if let Some(uri) = parse_copy_uri(v, None) {
        return uri;
    }
    gid.to_string()
}

fn parse_mirrors(v: &Value) -> Vec<MirrorItem> {
    if let Some(arr) = v.get("mirrors").and_then(Value::as_array) {
        let direct: Vec<MirrorItem> = arr
            .iter()
            .filter_map(|m| {
                let uri = non_empty_str(m, "uri")?;
                let status = val_str(m, "status").to_string();
                Some(MirrorItem { uri, status })
            })
            .collect();
        if !direct.is_empty() {
            return direct;
        }
    }
    let Some(uris) = v
        .get("files")
        .and_then(Value::as_array)
        .and_then(|files| files.first())
        .and_then(|first| first.get("uris"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in uris {
        let Some(uri) = non_empty_str(entry, "uri") else {
            continue;
        };
        if out.iter().any(|m: &MirrorItem| m.uri == uri) {
            continue;
        }
        out.push(MirrorItem {
            uri,
            status: val_str(entry, "status").to_string(),
        });
    }
    out
}

fn parse_trackers(bt: Option<&Value>) -> Vec<String> {
    let Some(tiers) = bt
        .and_then(|b| b.get("announceList"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    tiers
        .iter()
        .flat_map(|tier| tier.as_array().into_iter().flatten())
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{format_scheduled_start, TaskItem, TaskProtocol, TaskStatus, TaskToggleOp};

    #[test]
    fn formats_start_at_epoch_seconds() {
        let task = TaskItem::from_value(&json!({
            "gid": "g1",
            "status": "scheduled",
            "startAt": 1_700_000_000u64,
        }));
        assert_eq!(
            format_scheduled_start(task.status.scheduled_start()).as_deref(),
            Some("2023-11-14 22:13 UTC")
        );
    }

    #[test]
    fn parses_ed2k_and_error_restart_op() {
        let task = TaskItem::from_value(&json!({
            "gid": "g2",
            "status": "error",
            "kind": "ed2k",
            "errorMessage": "timeout",
        }));
        assert_eq!(task.protocol, TaskProtocol::Ed2k);
        assert_eq!(
            task.status,
            TaskStatus::Error {
                message: Some("timeout".to_string())
            }
        );
        assert_eq!(task.status.primary_toggle_op(), TaskToggleOp::Restart);
    }
}
