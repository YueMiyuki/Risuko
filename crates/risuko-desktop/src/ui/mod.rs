pub mod action;
pub mod clip_prompt_view;
pub mod dialogs;
pub mod flyout_view;
pub mod health_view;
pub mod log_inspector;
pub mod model;
pub mod motion;
pub mod preferences_view;
pub mod share_view;
pub mod sidebar;
pub mod stats_view;
pub mod task_detail;
pub mod task_row;
pub mod tasks_view;
pub mod theme;
pub mod toast;
pub mod widgets;
pub mod workspace_view;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::component::input::{Input, InputState};
use gpui_kit::{px, App, Entity, Hsla, PathPromptOptions, Styled, Window};
use risuko_core::RisukoCore;

use crate::ui::theme::RisukoPalette;

pub type BoxUiAction = Box<dyn Fn(&mut Window, &mut App)>;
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
    let fut = f(core.clone());
    core.runtime_handle().spawn(async move {
        let _ = tx.send(fut.await);
    });
    rx
}

pub fn spawn_on_core<F, Fut>(core: &Arc<RisukoCore>, f: F)
where
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = ()> + Send + 'static,
{
    core.runtime_handle().spawn(f(core.clone()));
}

fn styled_input(state: &Entity<InputState>, height: f32) -> Input {
    let mut input = Input::new(state);
    let style = Styled::style(&mut input);
    style.size.height = Some(px(height).into());
    style.padding.top = Some(px(0.).into());
    style.padding.bottom = Some(px(0.).into());
    input
}

pub fn control_input(state: &Entity<InputState>) -> Input {
    styled_input(state, 32.0)
}

pub fn control_input_sm(state: &Entity<InputState>) -> Input {
    styled_input(state, 28.0)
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

pub fn piece_heat_color(level: u8, dark: bool) -> Hsla {
    let palette = if dark {
        RisukoPalette::dark()
    } else {
        RisukoPalette::light()
    };
    palette.graphic[(level as usize).min(4)]
}
