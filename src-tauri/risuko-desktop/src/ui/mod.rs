pub mod clip_prompt_view;
pub mod dialogs;
pub mod flyout_view;
pub mod health_view;
pub mod log_inspector;
pub mod preferences_view;
pub mod share_view;
pub mod sidebar;
pub mod stats_view;
pub mod task_detail;
pub mod task_row;
pub mod tasks_view;
pub mod theme;
pub mod workspace_view;

use std::future::Future;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::{hsla, rgb, App, Hsla, Window};
use risuko_core::RisukoCore;
use serde_json::Value;

pub type UiAction = Rc<dyn Fn(&mut Window, &mut App)>;
pub type BoxUiAction = Box<dyn Fn(&mut Window, &mut App)>;
pub type UiActionArg<T> = Rc<dyn Fn(T, &mut Window, &mut App)>;
pub type UiActionArg2<A, B> = Rc<dyn Fn(A, B, &mut Window, &mut App)>;
pub type BoxUiActionArg<T> = Box<dyn Fn(T, &mut Window, &mut App)>;
pub type BoxAppActionArg<T> = Box<dyn Fn(T, &mut App)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSection {
    Tasks,
    Share,
    Stats,
    Health,
    Preferences,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskDensity {
    Compact,
    Card,
}

pub fn run_on_core<T, F, Fut>(core: &Arc<RisukoCore>, f: F) -> futures_channel::oneshot::Receiver<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = futures_channel::oneshot::channel();
    let cloned = core.clone();
    let fut = f(cloned);
    core.runtime_handle().spawn(async move {
        let out = fut.await;
        let _ = tx.send(out);
    });
    rx
}

pub fn spawn_on_core<F, Fut>(core: &Arc<RisukoCore>, f: F)
where
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    let cloned = core.clone();
    let fut = f(cloned);
    core.runtime_handle().spawn(fut);
}

pub fn task_gid(task: &Value) -> &str {
    task.get("gid").and_then(Value::as_str).unwrap_or("")
}

pub fn task_status(task: &Value) -> &str {
    task.get("status").and_then(Value::as_str).unwrap_or("")
}

pub fn task_name(task: &Value) -> String {
    if let Some(name) = task
        .get("bittorrent")
        .and_then(|b| b.get("info"))
        .and_then(|i| i.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return name.to_string();
    }
    if let Some(first) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
    {
        if let Some(path) = first
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            if let Some(name) = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|s| !s.is_empty())
            {
                return name.trim_end_matches(".part").to_string();
            }
        }
        if let Some(uri) = first
            .get("uris")
            .and_then(Value::as_array)
            .and_then(|u| u.first())
            .and_then(|u| u.get("uri"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            return uri.to_string();
        }
    }
    task_gid(task).to_string()
}

pub fn task_u64(task: &Value, key: &str) -> u64 {
    match task.get(key) {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    }
}

pub fn task_progress(task: &Value) -> f32 {
    let total = task_u64(task, "totalLength");
    let completed = task_u64(task, "completedLength");
    if total == 0 {
        if task_status(task) == "complete" {
            1.0
        } else {
            0.0
        }
    } else {
        ((completed as f64 / total as f64) as f32).clamp(0.0, 1.0)
    }
}

pub fn task_protocol_label(task: &Value) -> &'static str {
    if task.get("bittorrent").is_some_and(|v| !v.is_null()) || task.get("infoHash").is_some() {
        return "BT";
    }
    if task.get("ed2k").is_some_and(|v| !v.is_null()) {
        return "eD2K";
    }
    if task.get("usenet").is_some_and(|v| !v.is_null()) {
        return "Usenet";
    }
    if let Some(uri) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|u| u.first())
        .and_then(|u| u.get("uri"))
        .and_then(Value::as_str)
    {
        let lower = uri.to_ascii_lowercase();
        if lower.starts_with("magnet:") {
            return "Magnet";
        }
        if lower.starts_with("ftp://") || lower.starts_with("sftp://") {
            return "FTP";
        }
        if lower.contains(".m3u8") {
            return "HLS";
        }
    }
    "HTTP"
}

pub fn task_primary_path(task: &Value) -> Option<String> {
    let dir = task.get("dir").and_then(Value::as_str).unwrap_or("");
    if let Some(path) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|f| f.get("path"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(path.to_string());
    }
    (!dir.is_empty()).then(|| dir.to_string())
}

pub fn status_accent(status: &str, dark: bool) -> Hsla {
    match status {
        "active" => {
            if dark {
                rgb(0x5c7cfa).into()
            } else {
                rgb(0x4c6ef5).into()
            }
        }
        "complete" => {
            if dark {
                rgb(0x34d399).into()
            } else {
                rgb(0x16a34a).into()
            }
        }
        "paused" => {
            if dark {
                rgb(0xfbbf24).into()
            } else {
                rgb(0xd97706).into()
            }
        }
        "waiting" => {
            if dark {
                rgb(0x60a5fa).into()
            } else {
                rgb(0x2563eb).into()
            }
        }
        "error" => {
            if dark {
                rgb(0xf87171).into()
            } else {
                rgb(0xdc2626).into()
            }
        }
        _ => hsla(0.0, 0.0, 0.55, 1.0),
    }
}

pub fn piece_heat_color(level: u8, dark: bool) -> Hsla {
    if dark {
        match level {
            0 => rgb(0x1e1e24).into(),
            1 => rgb(0x1e2a4a).into(),
            2 => rgb(0x2b4480).into(),
            3 => rgb(0x3b5bdb).into(),
            _ => rgb(0x5c7cfa).into(),
        }
    } else {
        match level {
            0 => rgb(0xf4f4f5).into(),
            1 => rgb(0xdbe4ff).into(),
            2 => rgb(0x91a7ff).into(),
            3 => rgb(0x5c7cfa).into(),
            _ => rgb(0x4c6ef5).into(),
        }
    }
}
