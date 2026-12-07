use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::WindowExt as _;
use gpui_kit::{px, App, ClipboardItem, Context, Global, SharedString, Styled as _, Window};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::run_on_core;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastKind {
    fn to_notification_type(self) -> NotificationType {
        match self {
            Self::Info => NotificationType::Info,
            Self::Success => NotificationType::Success,
            Self::Warning => NotificationType::Warning,
            Self::Error => NotificationType::Error,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastToast {
    pub seq: u64,
    pub kind: ToastKind,
    pub message: SharedString,
}

impl Global for LastToast {}

pub fn push(kind: ToastKind, msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    let text: SharedString = msg.into();
    if text.trim().is_empty() {
        return;
    }
    let seq = cx
        .try_global::<LastToast>()
        .map_or(1, |prev| prev.seq.wrapping_add(1));
    cx.set_global(LastToast {
        seq,
        kind,
        message: text.clone(),
    });
    let mut note = Notification::new()
        .with_type(kind.to_notification_type())
        .message(text);
    let vw = f32::from(window.viewport_size().width);
    if vw > 0.0 && vw < 420.0 {
        note = note.w(px((vw - 24.0).max(220.0)));
    }
    window.push_notification(note, cx);
}

pub fn info(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    push(ToastKind::Info, msg, window, cx);
}

pub fn success(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    push(ToastKind::Success, msg, window, cx);
}

pub fn warning(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    push(ToastKind::Warning, msg, window, cx);
}

pub fn error(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    push(ToastKind::Error, msg, window, cx);
}

pub fn copy_text(
    core: &RisukoCore,
    text: String,
    ok_msg: impl Into<SharedString>,
    window: &mut Window,
    cx: &mut App,
) {
    core.mark_clipboard_self_write(text.clone());
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    success(ok_msg, window, cx);
}

pub fn open_url(url: &str, t: &I18n, window: &mut Window, cx: &mut App) -> bool {
    match os_services::open_url(url) {
        Ok(()) => true,
        Err(_) => {
            error(t.t("app.open-url-failed"), window, cx);
            false
        }
    }
}

pub fn open_path(path: &str, task_name: &str, t: &I18n, window: &mut Window, cx: &mut App) {
    let p = Path::new(path);
    if !p.exists() {
        error(t.t("task.file-not-exist"), window, cx);
        return;
    }
    match os_services::open_path(p) {
        Ok(()) => info(
            t.t_args("task.opening-task-message", &[("taskName", task_name)]),
            window,
            cx,
        ),
        Err(e) => error(e, window, cx),
    }
}

pub fn reveal_folder(path: &str, t: &I18n, window: &mut Window, cx: &mut App) {
    let p = Path::new(path);
    if !p.exists() && !p.parent().is_some_and(Path::exists) {
        error(t.t("task.file-not-exist"), window, cx);
        return;
    }
    match os_services::reveal_in_folder(p) {
        Ok(()) => info(t.t("task.show-in-folder"), window, cx),
        Err(e) => error(e, window, cx),
    }
}

pub enum CoreOutcome<T> {
    Ok(T),
    Err(String),
    Cancelled,
}

pub fn spawn_core_outcome<V, T, F, Fut, H>(
    core: &Arc<RisukoCore>,
    work: F,
    window: &mut Window,
    cx: &mut Context<V>,
    on_done: H,
) where
    V: 'static,
    T: Send + 'static,
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = Result<T, String>> + Send + 'static,
    H: FnOnce(&mut V, CoreOutcome<T>, &mut Window, &mut Context<V>) + 'static,
{
    let rx = run_on_core(core, work);
    cx.spawn_in(window, async move |this, cx| {
        let res = match rx.await {
            Ok(Ok(val)) => CoreOutcome::Ok(val),
            Ok(Err(err)) => CoreOutcome::Err(err),
            Err(_) => CoreOutcome::Cancelled,
        };
        let _ = this.update_in(cx, |view, window, cx| on_done(view, res, window, cx));
    })
    .detach();
}

pub fn spawn_core<V, T, F, Fut, H>(
    core: &Arc<RisukoCore>,
    work: F,
    window: &mut Window,
    cx: &mut Context<V>,
    on_done: H,
) where
    V: 'static,
    T: Send + 'static,
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = T> + Send + 'static,
    H: FnOnce(&mut V, Result<T, String>, &mut Window, &mut Context<V>) + 'static,
{
    let rx = run_on_core(core, work);
    cx.spawn_in(window, async move |this, cx| {
        let res = rx.await.map_err(|_| "Operation cancelled".to_string());
        let _ = this.update_in(cx, |view, window, cx| on_done(view, res, window, cx));
    })
    .detach();
}

pub fn spawn_core_result<V, T, F, Fut, H>(
    core: &Arc<RisukoCore>,
    work: F,
    window: &mut Window,
    cx: &mut Context<V>,
    on_done: H,
) where
    V: 'static,
    T: Send + 'static,
    F: FnOnce(Arc<RisukoCore>) -> Fut,
    Fut: Future<Output = Result<T, String>> + Send + 'static,
    H: FnOnce(&mut V, Result<T, String>, &mut Window, &mut Context<V>) + 'static,
{
    let rx = run_on_core(core, work);
    cx.spawn_in(window, async move |this, cx| {
        let res = match rx.await {
            Ok(inner) => inner,
            Err(_) => Err("Operation cancelled".to_string()),
        };
        let _ = this.update_in(cx, |view, window, cx| on_done(view, res, window, cx));
    })
    .detach();
}
