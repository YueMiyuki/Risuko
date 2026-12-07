pub mod clip_prompt_view;
pub mod dialogs;
pub mod flyout_view;
pub mod health_view;
pub mod log_inspector;
pub mod motion;
pub mod preferences_view;
pub mod share_view;
pub mod sidebar;
pub mod stats_view;
pub mod task_detail;
pub mod task_row;
pub mod tasks_view;
pub mod theme;
mod toast;
pub mod workspace_view;

use std::future::Future;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{AnyInputState, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::{Icon, WindowExt as _};
use gpui_kit::{px, App, Entity, Hsla, PathPromptOptions, Styled, Window};
use risuko_core::RisukoCore;
use serde_json::Value;

use crate::ui::theme::RisukoPalette;

#[derive(Clone)]
pub(super) struct Choice<T>(pub String, pub T);

impl<T: Clone + PartialEq> gpui_kit::component::select::SelectItem for Choice<T> {
    type Value = T;
    fn title(&self) -> gpui_kit::SharedString {
        self.0.clone().into()
    }
    fn value(&self) -> &T {
        &self.1
    }
}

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

fn header_value(text: &str) -> String {
    text.split(['\r', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn field_surface(palette: RisukoPalette) -> Hsla {
    if palette.is_dark {
        palette.border_strong.opacity(0.3)
    } else {
        gpui_kit::transparent_black()
    }
}

pub fn control_input(state: &Entity<InputState>, palette: RisukoPalette) -> Input {
    Styled::h(Input::new(state), px(36.))
        .min_w_0()
        .px(px(12.))
        .py_0()
        .bg(field_surface(palette))
        .border_color(palette.border)
        .text_size(px(14.))
}

pub fn control_textarea(state: &Entity<TextareaState>, palette: RisukoPalette) -> Textarea {
    Textarea::new(state)
        .min_w_0()
        .min_h(px(64.))
        .bg(field_surface(palette))
        .text_size(px(12.))
}

pub fn search_input(state: &Entity<InputState>, palette: RisukoPalette, height: f32) -> Input {
    Styled::h(Input::new(state), px(height))
        .min_w_0()
        .px(px(8.))
        .py_0()
        .text_size(px(12.))
        .bg(palette.surface_1)
        .border_color(palette.border)
        .prefix(
            Icon::new(IconName::Search)
                .size(px(12.))
                .text_color(palette.text_3),
        )
        .cleanable(true)
}

pub fn input_is_composing(window: &mut Window, cx: &mut App) -> bool {
    match window.focused_input(cx) {
        Some(AnyInputState::Input(s)) => s.read(cx).is_composing(),
        Some(AnyInputState::Textarea(s)) => s.read(cx).is_composing(),
        _ => false,
    }
}

pub(super) fn icon_button(id: impl Into<gpui_kit::ElementId>, label: String, size: f32) -> Button {
    Button::new(id)
        .ghost()
        .p_0()
        .size(px(size))
        .rounded(px(6.))
        .accessibility_label(label.clone())
        .tooltip(label)
        .tooltip_show_delay(std::time::Duration::from_millis(300))
}

pub fn copy_to_clipboard(core: &RisukoCore, text: String, cx: &mut App) {
    core.mark_clipboard_self_write(text.clone());
    cx.write_to_clipboard(gpui_kit::ClipboardItem::new_string(text));
}

pub fn prompt_directory(
    cx: &mut App,
) -> futures_channel::oneshot::Receiver<gpui_kit::Result<Option<Vec<PathBuf>>>> {
    cx.prompt_for_paths(PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: None,
    })
}

pub fn prompt_files(
    multiple: bool,
    cx: &mut App,
) -> futures_channel::oneshot::Receiver<gpui_kit::Result<Option<Vec<PathBuf>>>> {
    cx.prompt_for_paths(PathPromptOptions {
        files: true,
        directories: false,
        multiple,
        prompt: None,
    })
}

pub fn task_gid(task: &Value) -> &str {
    task.get("gid").and_then(Value::as_str).unwrap_or("")
}

pub fn task_status(task: &Value) -> &str {
    task.get("status").and_then(Value::as_str).unwrap_or("")
}

pub fn task_is_bt(task: &Value) -> bool {
    task.get("bittorrent").is_some_and(|v| !v.is_null())
        || task
            .get("infoHash")
            .and_then(Value::as_str)
            .is_some_and(|s| !s.is_empty())
}

pub fn task_is_seeding(task: &Value) -> bool {
    if task_status(task) != "active" || !task_is_bt(task) {
        return false;
    }
    let total = task_u64(task, "totalLength");
    let completed = task_u64(task, "completedLength");
    total > 0 && completed >= total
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
    if task_is_bt(task) {
        return "BT";
    }
    if task.get("ed2k").is_some_and(|v| !v.is_null()) {
        return "eD2K";
    }
    if task.get("usenet").is_some_and(|v| !v.is_null()) {
        return "Usenet";
    }
    if let Some(uri) = task_copy_uri(task) {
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

pub fn task_copy_uri(task: &Value) -> Option<String> {
    if let Some(uri) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|u| u.first())
        .and_then(|u| u.get("uri"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(uri.to_string());
    }
    if let Some(hash) = task
        .get("infoHash")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(format!("magnet:?xt=urn:btih:{hash}"));
    }
    None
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

pub fn task_tag(task: &Value) -> Option<&str> {
    task.get("tag")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn status_dot_color(task: &Value, palette: &RisukoPalette) -> Hsla {
    if task_is_seeding(task) {
        return palette.status_seeding;
    }
    match task_status(task) {
        "active" => palette.status_active,
        "waiting" | "paused" => palette.status_waiting,
        "complete" => palette.status_complete,
        "error" => palette.status_error,
        "scheduled" => palette.status_scheduled,
        _ => palette.text_3,
    }
}

pub fn status_bar_color(task: &Value, palette: &RisukoPalette) -> Hsla {
    if task_is_seeding(task) {
        return palette.status_seeding;
    }
    match task_status(task) {
        "active" => palette.status_active,
        "complete" => palette.status_complete,
        "error" => palette.status_error,
        "scheduled" => palette.status_scheduled,
        _ => palette.text_3,
    }
}

pub fn status_accent(status: &str, dark: bool) -> Hsla {
    let palette = if dark {
        RisukoPalette::dark()
    } else {
        RisukoPalette::light()
    };
    match status {
        "active" => palette.status_active,
        "seeding" => palette.status_seeding,
        "complete" => palette.status_complete,
        "paused" | "waiting" => palette.status_waiting,
        "error" => palette.status_error,
        "scheduled" => palette.status_scheduled,
        _ => palette.text_3,
    }
}

pub fn piece_heat_color(level: u8, dark: bool) -> Hsla {
    let palette = if dark {
        RisukoPalette::dark()
    } else {
        RisukoPalette::light()
    };
    palette.graphic[(level as usize).min(4)]
}
