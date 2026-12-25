use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::Hsla;
use risuko_core::engine::task::UsenetRepairFailure;
use risuko_core::runtime_policies::parse_u64;
use risuko_core::utils::format::{build_magnet_link, format_local_datetime};
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{RisukoCore, TaskDetailSnapshot, TaskListSnapshot, TaskSortBy, TaskViewFilter};
use serde::{Deserialize, Serialize};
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

impl TaskToggleOp {
    pub fn icon(self) -> IconName {
        match self {
            Self::StopSeeding => IconName::Square,
            Self::Pause => IconName::Pause,
            Self::StartNow | Self::Resume => IconName::Play,
            Self::Restart => IconName::RotateCcw,
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::StopSeeding => "task.stop-seeding",
            Self::Pause => "task.pause-task",
            Self::StartNow => "task.start-now",
            Self::Resume => "task.resume-task",
            Self::Restart => "task.restart-task",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowDoubleClick {
    OpenFile,
    Toggle(TaskToggleOp),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    Active { seeding: bool },
    Checking { read: u64 },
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
            Self::Active { seeding: false } | Self::Checking { .. } => palette.status_active,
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
            Self::Active { seeding: false } | Self::Checking { .. } => palette.status_active,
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
            Self::Checking { .. } => "CHECKING",
            Self::Waiting => "WAITING",
            Self::Paused => "PAUSED",
            Self::Scheduled { .. } => "SCHEDULED",
            Self::Complete => "COMPLETE",
            Self::Error { .. } => "ERROR",
            Self::Removed => "REMOVED",
        }
    }

    pub fn is_active_or_waiting(&self) -> bool {
        matches!(
            self,
            Self::Active { .. } | Self::Checking { .. } | Self::Waiting
        )
    }

    pub fn can_edit(&self) -> bool {
        matches!(
            self,
            Self::Active { .. }
                | Self::Checking { .. }
                | Self::Waiting
                | Self::Paused
                | Self::Scheduled { .. }
                | Self::Error { .. }
        )
    }

    pub fn can_schedule(&self) -> bool {
        matches!(self, Self::Paused | Self::Waiting | Self::Scheduled { .. })
    }

    pub fn is_record(&self) -> bool {
        matches!(self, Self::Complete | Self::Error { .. } | Self::Removed)
    }

    pub fn primary_toggle_op(&self) -> TaskToggleOp {
        match self {
            Self::Active { seeding: true } => TaskToggleOp::StopSeeding,
            Self::Active { seeding: false } | Self::Checking { .. } => TaskToggleOp::Pause,
            Self::Scheduled { .. } => TaskToggleOp::StartNow,
            Self::Waiting | Self::Paused => TaskToggleOp::Resume,
            Self::Complete | Self::Error { .. } | Self::Removed => TaskToggleOp::Restart,
        }
    }

    pub fn double_click_action(&self) -> Option<RowDoubleClick> {
        match self {
            Self::Complete => Some(RowDoubleClick::OpenFile),
            Self::Waiting | Self::Paused => Some(RowDoubleClick::Toggle(TaskToggleOp::Resume)),
            Self::Active { .. }
            | Self::Checking { .. }
            | Self::Scheduled { .. }
            | Self::Error { .. }
            | Self::Removed => None,
        }
    }

    pub fn still_to_check(&self, file: &TaskFile) -> bool {
        matches!(self, Self::Checking { .. }) && file.completed_length == 0
    }

    pub fn error_message(&self) -> Option<&str> {
        match self {
            Self::Error { message } => message.as_deref(),
            Self::Active { .. }
            | Self::Checking { .. }
            | Self::Waiting
            | Self::Paused
            | Self::Scheduled { .. }
            | Self::Complete
            | Self::Removed => None,
        }
    }

    pub fn reorder_group(&self) -> Option<u8> {
        match self {
            Self::Active { .. } | Self::Checking { .. } => Some(0),
            Self::Waiting | Self::Paused => Some(1),
            Self::Scheduled { .. } => Some(2),
            Self::Complete | Self::Error { .. } | Self::Removed => None,
        }
    }

    pub fn scheduled_start(&self) -> Option<u64> {
        match self {
            Self::Scheduled { start_at } => *start_at,
            Self::Active { .. }
            | Self::Checking { .. }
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
    Soulseek,
    Usenet,
    Ftp,
    Sftp,
    Hls,
    Http,
}

impl TaskProtocol {
    pub fn label(self) -> &'static str {
        match self {
            Self::BitTorrent => "BT",
            Self::Magnet => "Magnet",
            Self::Ed2k => "eD2K",
            Self::Soulseek => "Soulseek",
            Self::Usenet => "Usenet",
            Self::Ftp => "FTP",
            Self::Sftp => "SFTP",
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
    pub extension: String,
    pub length: u64,
    pub completed_length: u64,
    pub selected: bool,
    pub failed: bool,
}

#[derive(Debug, Clone)]
pub struct MirrorItem {
    pub uri: String,
    pub label: String,
    pub status: String,
    pub completed_length: u64,
    pub download_speed: u64,
    pub connections: u64,
}

#[derive(Debug, Clone)]
pub struct Ed2kKadInfo {
    pub state: String,
    pub discovered_sources: Option<u64>,
    pub queried_nodes: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct TaskItem {
    pub gid: String,
    pub name: String,
    pub status: TaskStatus,
    pub protocol: TaskProtocol,
    pub is_bt: bool,
    pub uploads: bool,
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
    pub meta_version: Option<String>,
    pub comment: Option<String>,
    pub creation_date: Option<u64>,
    pub piece_length: u64,
    pub num_pieces: u64,
    pub error_code: Option<String>,
    pub parked_error_message: Option<String>,
    pub warning: Option<TaskWarning>,
    pub usenet_repair_failure: Option<UsenetRepairFailure>,
    pub ed2k_kad: Option<Ed2kKadInfo>,
    pub split_progress: Vec<(String, u8)>,
    pub has_multi_chunk: bool,
    pub files: Arc<[TaskFile]>,
    pub mirrors: Vec<MirrorItem>,
    pub trackers: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskWarning {
    MissingParts,
    Usenet(String),
}

impl TaskWarning {
    fn from_value(v: &Value) -> Option<Self> {
        if v.get("missingParts").and_then(Value::as_bool) == Some(true) {
            return Some(Self::MissingParts);
        }
        non_empty_str(v, "usenetWarning").map(Self::Usenet)
    }

    pub fn details(&self, t: &risuko_core::i18n::I18n) -> String {
        match self {
            Self::MissingParts => t.t("task.missing-parts-tips"),
            Self::Usenet(code) => {
                let key = format!("task.usenet-warning-{code}");
                let text = t.t(&key);
                if text == key {
                    code.clone()
                } else {
                    text
                }
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Completion {
    Whole,
    MissingParts,
    Seeding,
}

impl Completion {
    pub fn new(seeded: bool, missing_parts: bool) -> Self {
        if seeded {
            Self::Seeding
        } else if missing_parts {
            Self::MissingParts
        } else {
            Self::Whole
        }
    }
}

pub fn parse_snapshot(mut snap: TaskListSnapshot) -> (TaskListSnapshot, Vec<TaskItem>) {
    let tasks = std::mem::take(&mut snap.tasks);
    (snap, tasks.iter().map(TaskItem::from_value).collect())
}

impl TaskItem {
    pub fn from_value(v: &Value) -> Self {
        let gid = val_str(v, "gid").to_string();
        let total_length = val_u64(v, "totalLength");
        let completed_length = val_u64(v, "completedLength");
        let info_hash = non_empty_str(v, "infoHash");
        let is_bt = v.get("bittorrent").is_some_and(|b| !b.is_null()) || info_hash.is_some();
        let status = parse_status(v);
        let error_code = non_empty_str(v, "errorCode").filter(|c| c != "0");
        let parked_failed = matches!(status, TaskStatus::Paused) && error_code.is_some();
        let files = parse_files(v, parked_failed);
        let name = parse_name(v, &files, &gid);
        let copy_uri = parse_copy_uri(v, info_hash.as_deref(), &name);
        let protocol = parse_protocol(v, is_bt, copy_uri.as_deref());
        let dir = val_str(v, "dir").to_string();
        let primary_path = resolve_primary_path(v, is_bt, &status, &dir, &files);
        let bt = v.get("bittorrent");
        let split_progress = risuko_core::utils::format::build_task_split_progress(v, 32);
        let has_multi_chunk = v
            .get("chunkProgress")
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.len() > 1);
        let usenet_repair_failure = v
            .get("usenetRepairFailure")
            .cloned()
            .and_then(|val| serde_json::from_value::<UsenetRepairFailure>(val).ok());
        let parked_error_message = parked_failed
            .then(|| non_empty_str(v, "errorMessage"))
            .flatten();

        Self {
            gid,
            name,
            status,
            protocol,
            is_bt,
            uploads: is_bt || protocol == TaskProtocol::Ed2k,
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
            meta_version: non_empty_str(v, "metaVersion"),
            comment: bt.and_then(|b| non_empty_str(b, "comment")),
            creation_date: bt.map(|b| val_u64(b, "creationDate")).filter(|&d| d > 0),
            piece_length: val_u64(v, "pieceLength"),
            num_pieces: val_u64(v, "numPieces"),
            error_code,
            parked_error_message,
            warning: TaskWarning::from_value(v),
            usenet_repair_failure,
            ed2k_kad: parse_ed2k_kad(v),
            split_progress,
            has_multi_chunk,
            files: files.into(),
            mirrors: parse_mirrors(v),
            trackers: parse_trackers(bt),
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
            ((self.shown_length() as f64 / self.total_length as f64) as f32).clamp(0.0, 1.0)
        }
    }

    pub fn shown_length(&self) -> u64 {
        if let TaskStatus::Checking { read } = self.status {
            read.min(self.total_length)
        } else {
            self.completed_length
        }
    }

    pub fn has_files_to_check(&self) -> bool {
        // A magnet has a name before its files are known
        self.is_bt
            && self.num_pieces > 0
            && matches!(
                self.status,
                TaskStatus::Active { .. }
                    | TaskStatus::Checking { .. }
                    | TaskStatus::Paused
                    | TaskStatus::Complete
                    | TaskStatus::Error { .. }
            )
    }

    pub fn display_error_message(&self, t: &risuko_core::i18n::I18n) -> Option<String> {
        if let Some(failure) = &self.usenet_repair_failure {
            let mut msg = t.t_args(
                "task.usenet-repair-insufficient",
                &[
                    ("neededBlocks", &failure.needed_blocks.to_string()),
                    ("availableBlocks", &failure.available_blocks.to_string()),
                ],
            );
            msg.push(' ');
            msg.push_str(&t.t(if failure.partials_retained {
                "task.usenet-repair-partials-retained"
            } else {
                "task.usenet-repair-partials-unavailable"
            }));
            return Some(msg);
        }
        self.status
            .error_message()
            .or(self.parked_error_message.as_deref())
            .map(str::to_string)
    }
}

#[derive(Debug, Clone)]
pub struct PeerItem {
    pub ip: String,
    pub port: String,
    pub client: String,
    pub percent: u8,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub seeder: bool,
}

impl PeerItem {
    pub fn from_value(v: &Value) -> Self {
        let client = non_empty_str(v, "peerClientName")
            .or_else(|| non_empty_str(v, "client"))
            .unwrap_or_default();
        let seeder = v
            .get("seeder")
            .and_then(|s| s.as_bool().or_else(|| s.as_str().map(|x| x == "true")))
            .unwrap_or(false);
        let percent = parse_peer_percent(v, seeder);
        Self {
            ip: val_str(v, "ip").to_string(),
            port: val_str(v, "port").to_string(),
            client,
            percent,
            download_speed: val_u64(v, "downloadSpeed"),
            upload_speed: val_u64(v, "uploadSpeed"),
            seeder,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskViewState {
    pub sort_by: String,
    pub sort_asc: bool,
    pub page_size: usize,
    #[serde(default)]
    pub page_map: HashMap<String, usize>,
}

impl Default for TaskViewState {
    fn default() -> Self {
        Self {
            sort_by: "default".to_string(),
            sort_asc: true,
            page_size: 20,
            page_map: HashMap::new(),
        }
    }
}

impl TaskViewState {
    pub fn load(core: &RisukoCore) -> Self {
        let path = core.paths.cache_dir.join("task_view_state.json");
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self::default();
        };
        let mut parsed: Self = serde_json::from_str(&raw).unwrap_or_default();
        if ![10usize, 20, 30, 40, 50].contains(&parsed.page_size) {
            parsed.page_size = 20;
        }
        parsed
    }

    pub fn save(&self, core: &RisukoCore) {
        let _ = std::fs::create_dir_all(&core.paths.cache_dir);
        let path = core.paths.cache_dir.join("task_view_state.json");
        if let Ok(json) = serde_json::to_string(self) {
            let _ = std::fs::write(path, json);
        }
    }

    pub fn parsed_sort_by(&self) -> TaskSortBy {
        match self.sort_by.as_str() {
            "name" => TaskSortBy::Name,
            "size" => TaskSortBy::Size,
            "time" => TaskSortBy::Time,
            _ => TaskSortBy::Default,
        }
    }

    pub fn sort_key(sb: TaskSortBy) -> &'static str {
        match sb {
            TaskSortBy::Default => "default",
            TaskSortBy::Name => "name",
            TaskSortBy::Size => "size",
            TaskSortBy::Time => "time",
        }
    }

    pub fn filter_key(f: TaskViewFilter) -> &'static str {
        match f {
            TaskViewFilter::All => "all",
            TaskViewFilter::Active => "active",
            TaskViewFilter::Waiting => "waiting",
            TaskViewFilter::Completed => "completed",
            TaskViewFilter::Stopped => "stopped",
            TaskViewFilter::Scheduled => "scheduled",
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
        let mut task = TaskItem::from_value(&snap.task);
        let split_cells = if snap.piece_grid.is_empty() {
            32
        } else {
            snap.piece_grid.len()
        };
        task.split_progress =
            risuko_core::utils::format::build_task_split_progress(&snap.task, split_cells);
        Self {
            task,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressBarMode {
    Hidden,
    Visible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppMenuMode {
    Visible,
    Hidden,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundRefreshMode {
    ForegroundOnly,
    AllowBackground,
}

impl BackgroundRefreshMode {
    pub fn from_value(cfg: &Value) -> Self {
        if cfg_bool(cfg, "refresh-in-background", false) {
            Self::AllowBackground
        } else {
            Self::ForegroundOnly
        }
    }

    pub fn should_refresh_window(self, window: &gpui_kit::Window) -> bool {
        self.should_refresh(window.is_window_active(), window.is_visible())
    }

    pub fn should_refresh(self, window_active: bool, window_visible: bool) -> bool {
        match self {
            Self::ForegroundOnly => window_active,
            Self::AllowBackground => window_active || window_visible,
        }
    }
}

#[derive(Debug, Clone)]
pub struct DesktopConfig {
    pub run_mode: i64,
    pub legal_accepted: bool,
    pub sidebar_layout: SidebarLayout,
    pub density: TaskDensity,
    pub engine_mode: EngineMode,
    pub tray_speedometer: SpeedometerMode,
    pub progress_bar: ProgressBarMode,
    pub app_menu: AppMenuMode,
    pub background_refresh: BackgroundRefreshMode,
    pub task_notification: NotifyMode,
    pub delete_confirm: DeleteConfirm,
    pub new_task_show_downloading: bool,
    pub dir: String,
    pub split: String,
    pub history_directories: Vec<String>,
    pub favorite_directories: Vec<String>,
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
        let favorite_directories = cfg
            .get("favorite-directories")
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
            tray_speedometer: if cfg_bool(cfg, "tray-speedometer", cfg!(target_os = "macos")) {
                SpeedometerMode::Visible
            } else {
                SpeedometerMode::Hidden
            },
            progress_bar: if cfg_bool(cfg, "show-progress-bar", true) {
                ProgressBarMode::Visible
            } else {
                ProgressBarMode::Hidden
            },
            app_menu: if cfg_bool(cfg, "hide-app-menu", !cfg!(target_os = "macos")) {
                AppMenuMode::Hidden
            } else {
                AppMenuMode::Visible
            },
            background_refresh: BackgroundRefreshMode::from_value(cfg),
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
            favorite_directories,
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

pub fn format_epoch_local(epoch: Option<u64>) -> Option<String> {
    epoch
        .filter(|&ts| ts > 0)
        .map(format_local_datetime)
        .filter(|s| !s.is_empty())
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
    parse_u64(v.get(key))
}

fn parse_status(v: &Value) -> TaskStatus {
    match val_str(v, "status") {
        "active" if v.get("verifiedLength").is_some() => TaskStatus::Checking {
            read: val_u64(v, "verifiedLength"),
        },
        "active" => {
            let seeder = v
                .get("seeder")
                .and_then(|s| s.as_bool().or_else(|| s.as_str().map(|x| x == "true")))
                .unwrap_or(false);
            TaskStatus::Active { seeding: seeder }
        }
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

fn parse_files(v: &Value, parked_failed: bool) -> Vec<TaskFile> {
    let Some(arr) = v.get("files").and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .map(|(i, f)| {
            let path = val_str(f, "path").to_string();
            let index = val_u64(f, "index")
                .try_into()
                .ok()
                .filter(|&n| n > 0)
                .unwrap_or(i + 1);
            let name = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
                .map(|s| s.trim_end_matches(".part").to_string())
                .unwrap_or_else(|| format!("#{index}"));
            let extension = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .unwrap_or_default();
            let selected = f
                .get("selected")
                .and_then(|s| s.as_bool().or_else(|| s.as_str().map(|x| x == "true")))
                .unwrap_or(true);
            let length = val_u64(f, "length");
            let completed_length = val_u64(f, "completedLength");
            TaskFile {
                index,
                path,
                name,
                extension,
                length,
                completed_length,
                selected,
                failed: parked_failed && selected && completed_length < length,
            }
        })
        .collect()
}

fn strip_part_suffix_once(path: &str) -> String {
    if path.len() >= 5 && path[path.len() - 5..].eq_ignore_ascii_case(".part") {
        path[..path.len() - 5].to_string()
    } else {
        path.to_string()
    }
}

fn resolve_primary_path(
    v: &Value,
    is_bt: bool,
    status: &TaskStatus,
    dir: &str,
    files: &[TaskFile],
) -> Option<String> {
    let is_magnet = v
        .get("bittorrent")
        .is_some_and(|b| !b.is_null() && b.get("info").is_none_or(Value::is_null));
    if is_magnet {
        return (!dir.is_empty()).then(|| dir.to_string());
    }
    if is_bt && files.len() > 1 {
        if let Some(bt_name) = v
            .get("bittorrent")
            .and_then(|b| b.get("info"))
            .and_then(|i| non_empty_str(i, "dirName").or_else(|| non_empty_str(i, "name")))
        {
            if !dir.is_empty() {
                return Some(Path::new(dir).join(bt_name).to_string_lossy().into_owned());
            }
        }
    }
    let is_complete = matches!(status, TaskStatus::Complete);
    files
        .first()
        .map(|f| {
            if is_complete {
                strip_part_suffix_once(&f.path)
            } else {
                f.path.clone()
            }
        })
        .filter(|p| !p.is_empty())
        .or_else(|| (!dir.is_empty()).then(|| dir.to_string()))
}

fn parse_ed2k_kad(v: &Value) -> Option<Ed2kKadInfo> {
    let kad = v.get("ed2kKad")?.as_object()?;
    let state = kad.get("state").and_then(Value::as_str)?.trim().to_string();
    if state.is_empty() {
        return None;
    }
    let discovered_sources = kad.get("discoveredSources").and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
    });
    let queried_nodes = kad.get("queriedNodes").and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_str().and_then(|s| s.parse().ok()))
    });
    Some(Ed2kKadInfo {
        state,
        discovered_sources,
        queried_nodes,
    })
}

fn parse_peer_percent(v: &Value, seeder: bool) -> u8 {
    if let Some(pct) = v.get("percent").and_then(|x| {
        x.as_u64()
            .or_else(|| x.as_f64().map(|f| f.round() as u64))
            .or_else(|| x.as_str().and_then(|s| s.trim().parse().ok()))
    }) {
        return pct.min(100) as u8;
    }
    if let Some(prog) = v.get("progress").and_then(Value::as_f64) {
        return (prog * 100.0).round().clamp(0.0, 100.0) as u8;
    }
    if seeder {
        return 100;
    }
    if let Some(bf) = v.get("bitfield").and_then(Value::as_str) {
        let mut set = 0u32;
        let mut total = 0u32;
        for b in bf.as_bytes() {
            if let Some(nib) = (*b as char).to_digit(16) {
                set += nib.count_ones();
                total += 4;
            }
        }
        if total > 0 {
            return ((f64::from(set) / f64::from(total)) * 100.0)
                .round()
                .clamp(0.0, 100.0) as u8;
        }
    }
    0
}

fn parse_copy_uri(v: &Value, info_hash: Option<&str>, name: &str) -> Option<String> {
    if let Some(h) = info_hash {
        return Some(build_magnet_link(h, Some(name)));
    }
    if let Some(ed2k) = non_empty_str(v, "ed2kLink") {
        return Some(ed2k);
    }
    if let Some(m3u8) = non_empty_str(v, "m3u8Link") {
        return Some(m3u8);
    }
    v.get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|u| u.first())
        .and_then(|u| non_empty_str(u, "uri"))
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
    if kind.eq_ignore_ascii_case("slsk") {
        return TaskProtocol::Soulseek;
    }
    if kind.eq_ignore_ascii_case("usenet") || v.get("usenet").is_some_and(|x| !x.is_null()) {
        return TaskProtocol::Usenet;
    }
    if kind.eq_ignore_ascii_case("m3u8") || v.get("m3u8Link").is_some_and(|x| !x.is_null()) {
        return TaskProtocol::Hls;
    }
    if let Some(uri) = copy_uri {
        let lower = uri.to_ascii_lowercase();
        if lower.starts_with("magnet:") {
            return TaskProtocol::Magnet;
        }
        if lower.starts_with("ed2k://") {
            return TaskProtocol::Ed2k;
        }
        if lower.starts_with("slsk://") {
            return TaskProtocol::Soulseek;
        }
        if lower.starts_with("sftp://") {
            return TaskProtocol::Sftp;
        }
        if lower.starts_with("ftp://") {
            return TaskProtocol::Ftp;
        }
        if lower.contains(".m3u8") {
            return TaskProtocol::Hls;
        }
    }
    TaskProtocol::Http
}

fn decode_uri_filename(uri: &str) -> Option<String> {
    let parsed = risuko_http::Url::parse(uri).ok()?;
    let seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let mut bytes = Vec::with_capacity(seg.len());
    let raw = seg.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' && i + 2 < raw.len() {
            let hi = (raw[i + 1] as char).to_digit(16);
            let lo = (raw[i + 2] as char).to_digit(16);
            if let (Some(h), Some(l)) = (hi, lo) {
                bytes.push(((h << 4) | l) as u8);
                i += 3;
                continue;
            }
        }
        bytes.push(raw[i]);
        i += 1;
    }
    let decoded = String::from_utf8_lossy(&bytes).trim().to_string();
    (!decoded.is_empty() && !decoded.contains(['/', '\\'])).then_some(decoded)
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
    if let Some(uri) = parse_copy_uri(v, None, "") {
        if let Some(decoded) = decode_uri_filename(&uri) {
            return decoded;
        }
        return uri;
    }
    let _ = gid;
    String::new()
}

fn label_mirrors(mut items: Vec<MirrorItem>) -> Vec<MirrorItem> {
    let parsed: Vec<Option<risuko_http::Url>> = items
        .iter()
        .map(|m| risuko_http::Url::parse(&m.uri).ok())
        .collect();
    let hosts: Vec<String> = parsed
        .iter()
        .enumerate()
        .map(|(i, u)| {
            u.as_ref()
                .and_then(|url| {
                    url.host_str().map(|h| match url.port() {
                        Some(p) => format!("{h}:{p}"),
                        None => h.to_string(),
                    })
                })
                .unwrap_or_else(|| items[i].uri.clone())
        })
        .collect();
    let paths: Vec<String> = parsed
        .iter()
        .enumerate()
        .map(|(i, u)| {
            u.as_ref()
                .map(|url| format!("{}{}", hosts[i], url.path()))
                .unwrap_or_else(|| items[i].uri.clone())
        })
        .collect();
    let mut host_counts: HashMap<&str, usize> = HashMap::new();
    let mut path_counts: HashMap<&str, usize> = HashMap::new();
    for h in &hosts {
        *host_counts.entry(h.as_str()).or_insert(0) += 1;
    }
    for p in &paths {
        *path_counts.entry(p.as_str()).or_insert(0) += 1;
    }
    for (i, item) in items.iter_mut().enumerate() {
        let label = if let Some(url) = parsed[i].as_ref() {
            if host_counts.get(hosts[i].as_str()).copied().unwrap_or(0) > 1 {
                if path_counts.get(paths[i].as_str()).copied().unwrap_or(0) > 1 {
                    match url.query() {
                        Some(q) if !q.is_empty() => format!("{}?{q}", paths[i]),
                        _ => paths[i].clone(),
                    }
                } else {
                    paths[i].clone()
                }
            } else {
                hosts[i].clone()
            }
        } else {
            hosts[i].clone()
        };
        item.label = label;
    }
    items
}

fn parse_mirrors(v: &Value) -> Vec<MirrorItem> {
    if let Some(arr) = v.get("mirrors").and_then(Value::as_array) {
        let direct: Vec<MirrorItem> = arr
            .iter()
            .filter_map(|m| {
                let uri = non_empty_str(m, "uri")?;
                Some(MirrorItem {
                    uri,
                    label: String::new(),
                    status: val_str(m, "status").to_string(),
                    completed_length: val_u64(m, "completedLength"),
                    download_speed: val_u64(m, "downloadSpeed"),
                    connections: val_u64(m, "connections"),
                })
            })
            .collect();
        if !direct.is_empty() {
            return label_mirrors(direct);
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
            label: String::new(),
            status: val_str(entry, "status").to_string(),
            completed_length: val_u64(entry, "completedLength"),
            download_speed: val_u64(entry, "downloadSpeed"),
            connections: val_u64(entry, "connections"),
        });
    }
    label_mirrors(out)
}

fn parse_trackers(bt: Option<&Value>) -> Vec<String> {
    let Some(tiers) = bt
        .and_then(|b| b.get("announceList"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in tiers {
        if let Some(arr) = entry.as_array() {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    out.push(s.to_string());
                }
            }
        } else if let Some(s) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) {
            out.push(s.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        format_epoch_local, BackgroundRefreshMode, DesktopConfig, TaskItem, TaskProtocol,
        TaskStatus, TaskToggleOp, TaskWarning,
    };

    #[test]
    fn formats_start_at_epoch_seconds() {
        let task = TaskItem::from_value(&json!({
            "gid": "g1",
            "status": "scheduled",
            "startAt": 1_700_000_000u64,
        }));
        let formatted = format_epoch_local(task.status.scheduled_start());
        assert!(formatted
            .as_deref()
            .is_some_and(|s| s.len() == 16 && s.contains(':')));
    }

    #[test]
    fn soulseek_tasks_get_their_own_protocol_badge() {
        let by_kind = TaskItem::from_value(&json!({
            "gid": "s1",
            "status": "active",
            "kind": "slsk",
        }));
        assert_eq!(by_kind.protocol, TaskProtocol::Soulseek);
        let by_uri = TaskItem::from_value(&json!({
            "gid": "s2",
            "status": "waiting",
            "files": [{"uris": [{"uri": "slsk://user/a/b.flac"}]}],
        }));
        assert_eq!(by_uri.protocol, TaskProtocol::Soulseek);
    }

    #[test]
    fn warnings_come_from_missing_parts_or_usenet() {
        let warning = |extra: serde_json::Value| {
            let mut task = json!({ "gid": "g", "status": "complete" });
            if let (Some(task), Some(extra)) = (task.as_object_mut(), extra.as_object()) {
                task.extend(extra.clone());
            }
            TaskItem::from_value(&task).warning
        };
        assert_eq!(warning(json!({})), None);
        assert_eq!(
            warning(json!({ "missingParts": true })),
            Some(TaskWarning::MissingParts)
        );
        assert_eq!(
            warning(json!({ "usenetWarning": "cleanup-incomplete" })),
            Some(TaskWarning::Usenet("cleanup-incomplete".to_string()))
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

    #[test]
    fn sftp_protocol_magnet_copy_uri_and_part_path_parity() {
        let sftp = TaskItem::from_value(&json!({
            "gid": "g3",
            "status": "active",
            "files": [{
                "path": "/tmp/archive.zip.part",
                "uris": [{ "uri": "sftp://host.example/archive.zip" }]
            }],
        }));
        assert_eq!(sftp.protocol, TaskProtocol::Sftp);
        assert_eq!(sftp.primary_path.as_deref(), Some("/tmp/archive.zip.part"));

        let complete = TaskItem::from_value(&json!({
            "gid": "g4",
            "status": "complete",
            "files": [{
                "path": "/tmp/archive.zip.part",
                "uris": [{ "uri": "https://host.example/archive.zip" }]
            }],
        }));
        assert_eq!(complete.primary_path.as_deref(), Some("/tmp/archive.zip"));

        let bt = TaskItem::from_value(&json!({
            "gid": "g5",
            "status": "active",
            "seeder": true,
            "infoHash": "0123456789abcdef0123456789abcdef01234567",
            "files": [{
                "path": "/tmp/movie.mkv",
                "uris": [{ "uri": "https://mirror.example/movie.mkv" }]
            }],
        }));
        assert_eq!(bt.status, TaskStatus::Active { seeding: true });
        assert_eq!(
            bt.copy_uri.as_deref(),
            Some("magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=movie.mkv")
        );
    }

    #[test]
    fn a_torrent_shows_how_much_of_its_files_was_checked() {
        let task = |status: &str, more: serde_json::Value| {
            let mut task = json!({
                "gid": "g",
                "kind": "torrent",
                "status": status,
                "seeder": true,
                "infoHash": "0123456789abcdef0123456789abcdef01234567",
                "numPieces": 4,
                "totalLength": "200",
                "completedLength": "10",
            });
            for (key, value) in more.as_object().into_iter().flatten() {
                task[key] = value.clone();
            }
            TaskItem::from_value(&task)
        };
        let checked = task("active", json!({ "verifiedLength": "50" }));
        assert_eq!(checked.status, TaskStatus::Checking { read: 50 });
        assert_eq!(checked.status.primary_toggle_op(), TaskToggleOp::Pause);
        assert_eq!((checked.shown_length(), checked.progress()), (50, 0.25));
        assert!(checked.has_files_to_check());

        for status in ["active", "paused", "error", "complete"] {
            let known = task(status, json!({}));
            assert!(known.has_files_to_check(), "{status}");
            assert_eq!(known.shown_length(), 10);
            assert!(!task(status, json!({ "numPieces": 0 })).has_files_to_check());
        }
        for status in ["waiting", "scheduled", "removed"] {
            assert!(!task(status, json!({})).has_files_to_check(), "{status}");
        }
    }

    #[test]
    fn background_refresh_mode_defaults_off_and_gates_inactive_windows() {
        let default_cfg = DesktopConfig::from_value(&json!({}));
        assert_eq!(
            default_cfg.background_refresh,
            BackgroundRefreshMode::ForegroundOnly
        );
        assert!(BackgroundRefreshMode::ForegroundOnly.should_refresh(true, true));
        assert!(BackgroundRefreshMode::ForegroundOnly.should_refresh(true, false));
        assert!(!BackgroundRefreshMode::ForegroundOnly.should_refresh(false, true));
        assert!(!BackgroundRefreshMode::ForegroundOnly.should_refresh(false, false));

        let enabled_cfg = DesktopConfig::from_value(&json!({ "refresh-in-background": true }));
        assert_eq!(
            enabled_cfg.background_refresh,
            BackgroundRefreshMode::AllowBackground
        );
        assert!(BackgroundRefreshMode::AllowBackground.should_refresh(true, true));
        assert!(BackgroundRefreshMode::AllowBackground.should_refresh(false, true));
        assert!(!BackgroundRefreshMode::AllowBackground.should_refresh(false, false));
    }
}
