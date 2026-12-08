use std::future::Future;
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::{h_flex, WindowExt as _};
use gpui_kit::{
    div, px, App, ClipboardItem, Context, Global, IntoElement as _, ParentElement as _,
    SharedString, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::motion::spinning_icon;
use crate::ui::run_on_core;
use crate::ui::theme::RisukoPalette;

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

struct UpdateProgressNotification;

fn record_toast(kind: ToastKind, message: SharedString, cx: &mut App) {
    let seq = cx
        .try_global::<LastToast>()
        .map_or(1, |prev| prev.seq.wrapping_add(1));
    cx.set_global(LastToast { seq, kind, message });
}

fn push_notification(mut note: Notification, window: &mut Window, cx: &mut App) {
    let vw = f32::from(window.viewport_size().width);
    if vw > 0.0 && vw < 420.0 {
        note = note.w(px((vw - 24.0).max(220.0)));
    }
    window.push_notification(note, cx);
}

pub fn push(kind: ToastKind, msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    let text: SharedString = msg.into();
    if text.trim().is_empty() {
        return;
    }
    record_toast(kind, text.clone(), cx);
    let note = Notification::new()
        .with_type(kind.to_notification_type())
        .message(text);
    push_notification(note, window, cx);
}

type ToastActionCb = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn error_with_action(
    msg: impl Into<SharedString>,
    action_label: impl Into<SharedString>,
    on_action: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let text: SharedString = msg.into();
    if text.trim().is_empty() {
        return;
    }
    let label: SharedString = action_label.into();
    let cb: ToastActionCb = Rc::new(on_action);
    record_toast(ToastKind::Error, text.clone(), cx);
    let note = Notification::new()
        .with_type(NotificationType::Error)
        .message(text)
        .action(move |_, _, cx| {
            let cb = cb.clone();
            Button::new("toast-action")
                .label(label.clone())
                .on_click(cx.listener(move |this, _, window, cx| {
                    cb(window, cx);
                    this.dismiss(window, cx);
                }))
        });
    push_notification(note, window, cx);
}

pub fn update_progress(
    msg: impl Into<SharedString>,
    finished: Option<ToastKind>,
    window: &mut Window,
    cx: &mut App,
) {
    let text: SharedString = msg.into();
    if text.trim().is_empty() {
        return;
    }
    record_toast(finished.unwrap_or(ToastKind::Info), text.clone(), cx);
    let note = if let Some(done_kind) = finished {
        Notification::new()
            .id::<UpdateProgressNotification>()
            .with_type(done_kind.to_notification_type())
            .message(text)
            .autohide(true)
    } else {
        let label = text;
        Notification::new()
            .id::<UpdateProgressNotification>()
            .autohide(false)
            .content(move |_, _, cx| {
                let palette = RisukoPalette::current(cx);
                h_flex()
                    .items_center()
                    .gap(px(8.))
                    .child(spinning_icon(
                        IconName::RefreshCw,
                        px(15.),
                        palette.primary,
                        "update-download-spin",
                        cx,
                    ))
                    .child(div().flex_1().min_w_0().child(label.clone()))
                    .into_any_element()
            })
    };
    push_notification(note, window, cx);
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
