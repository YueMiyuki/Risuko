pub(crate) mod action;
pub mod clip_prompt_view;
pub(crate) mod dialogs;
pub mod flyout_view;
pub(crate) mod health_view;
pub(crate) mod log_inspector;
pub(crate) mod model;
pub(crate) mod motion;
pub(crate) mod preferences_view;
pub(crate) mod share_view;
pub(crate) mod sidebar;
pub(crate) mod stats_view;
pub(crate) mod task_detail;
pub(crate) mod task_row;
pub(crate) mod tasks_view;
pub mod theme;
pub mod toast;
pub(crate) mod widgets;
pub mod workspace_view;

use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{AnyInputState, Input, InputState, Textarea, TextareaState};
use gpui_kit::component::select::{Select, SelectItem, SelectState};
use gpui_kit::component::{Icon, WindowExt as _};
use gpui_kit::{px, App, Entity, Hsla, PathPromptOptions, Styled, Window};
use risuko_core::RisukoCore;

use crate::ui::theme::{sp, RisukoPalette};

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

pub type BoxUiAction = Box<dyn Fn(&mut Window, &mut App)>;
pub type BoxUiActionArg<T> = Box<dyn Fn(T, &mut Window, &mut App)>;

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

pub fn run_on_core<T, F, Fut>(core: &Arc<RisukoCore>, f: F) -> tokio::sync::oneshot::Receiver<T>
where
    T: Send + 'static,
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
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

pub(super) fn header_value(text: &str) -> String {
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
    Styled::h(Input::new(state), px(34.))
        .min_w_0()
        .px(px(10.))
        .py_0()
        .bg(field_surface(palette))
        .border_color(palette.border)
        .text_size(sp(13.))
}

pub fn control_select<D>(state: &Entity<SelectState<D>>) -> Select<D>
where
    D: gpui_kit::component::select::SelectDelegate + 'static,
    <D::Item as SelectItem>::Value: PartialEq + Clone,
{
    Select::new(state).w_full().h(px(34.)).py_0()
}

pub fn control_textarea(state: &Entity<TextareaState>, palette: RisukoPalette) -> Textarea {
    Textarea::new(state)
        .min_w_0()
        .min_h(px(64.))
        .bg(field_surface(palette))
        .text_size(sp(12.))
}

pub fn search_input(state: &Entity<InputState>, palette: RisukoPalette, height: f32) -> Input {
    Styled::h(Input::new(state), px(height))
        .min_w_0()
        .px(px(8.))
        .py_0()
        .text_size(sp(12.))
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
        Some(AnyInputState::Editor(s)) => s.read(cx).is_composing(),
        Some(AnyInputState::Otp(_)) | None => false,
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

fn forward_prompt(
    opts: PathPromptOptions,
    cx: &mut App,
) -> tokio::sync::oneshot::Receiver<gpui_kit::Result<Option<Vec<PathBuf>>>> {
    let gpui_rx = cx.prompt_for_paths(opts);
    let (tx, rx) = tokio::sync::oneshot::channel();
    cx.background_executor()
        .spawn(async move {
            if let Ok(result) = gpui_rx.await {
                let _ = tx.send(result);
            }
        })
        .detach();
    rx
}

pub fn prompt_directory(
    cx: &mut App,
) -> tokio::sync::oneshot::Receiver<gpui_kit::Result<Option<Vec<PathBuf>>>> {
    forward_prompt(
        PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: None,
        },
        cx,
    )
}

pub fn prompt_files(
    multiple: bool,
    cx: &mut App,
) -> tokio::sync::oneshot::Receiver<gpui_kit::Result<Option<Vec<PathBuf>>>> {
    forward_prompt(
        PathPromptOptions {
            files: true,
            directories: false,
            multiple,
            prompt: None,
        },
        cx,
    )
}

pub fn piece_heat_color(level: u8, dark: bool) -> Hsla {
    let palette = if dark {
        RisukoPalette::dark()
    } else {
        RisukoPalette::light()
    };
    palette.graphic[(level as usize).min(4)]
}
