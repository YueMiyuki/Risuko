use std::future::Future;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _, WindowExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, ClipboardItem, Context, Global, InteractiveElement as _,
    IntoElement as _, ParentElement as _, SharedString, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::motion::spinning_icon;
use crate::ui::run_on_core;
use crate::ui::theme::{sp, RisukoPalette};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}

impl ToastKind {
    fn icon_name(self) -> IconName {
        match self {
            Self::Info => IconName::Info,
            Self::Success => IconName::CircleCheck,
            Self::Warning => IconName::TriangleAlert,
            Self::Error => IconName::CircleX,
        }
    }
}

fn render_toast_row(
    seq: Option<u64>,
    kind: ToastKind,
    text: SharedString,
    hovered: Option<Arc<AtomicBool>>,
    cx: &App,
) -> AnyElement {
    let (_, _, fg) = RisukoPalette::current(cx).toast_colors(kind);
    let suffix = seq.map_or_else(|| "static".to_string(), |s| s.to_string());
    h_flex()
        .id(SharedString::from(format!("toast-row-{suffix}")))
        .flex_row_dir(cx)
        .w_full()
        .items_center()
        .gap(px(10.))
        .text_size(sp(13.))
        .text_color(fg)
        .when_some(hovered, |el, hov| {
            el.on_hover(move |&h, _, _| hov.store(h, Ordering::Relaxed))
        })
        .child(
            div()
                .id(SharedString::from(format!("toast-icon-{suffix}")))
                .flex_shrink_0()
                .flex()
                .items_center()
                .justify_center()
                .child(Icon::new(kind.icon_name()).size(px(16.)).text_color(fg))
                .test_support(),
        )
        .child(
            div()
                .id(SharedString::from(format!("toast-text-{suffix}")))
                .flex_1()
                .min_w_0()
                .child(text)
                .test_support(),
        )
        .test_support()
        .into_any_element()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastToast {
    pub seq: u64,
    pub kind: ToastKind,
    pub message: SharedString,
}

impl Global for LastToast {}

struct UpdateProgressNotification;
struct TimedToast;

const DEFAULT_TOAST_DURATION: Duration = Duration::from_millis(3000);

fn record_toast(kind: ToastKind, message: SharedString, cx: &mut App) -> u64 {
    let seq = cx
        .try_global::<LastToast>()
        .map_or(1, |prev| prev.seq.wrapping_add(1));
    cx.set_global(LastToast { seq, kind, message });
    seq
}

fn style_rich_toast(note: Notification, kind: ToastKind, cx: &App) -> Notification {
    let (bg, border, fg) = RisukoPalette::current(cx).toast_colors(kind);
    note.py(px(10.))
        .px(px(14.))
        .text_size(sp(13.))
        .bg(bg)
        .border_color(border)
        .text_color(fg)
}

fn push_notification(mut note: Notification, window: &mut Window, cx: &mut App) {
    let vw = f32::from(window.viewport_size().width);
    if vw > 0.0 && vw < 412.0 {
        note = note.w(px((vw - 32.0).max(240.0)));
    }
    window.push_notification(note, cx);
}

fn spawn_hover_paused_dismiss(
    key: gpui_kit::ElementId,
    duration: Duration,
    hovered: Arc<AtomicBool>,
    window: &mut Window,
    cx: &mut App,
) {
    window
        .spawn(cx, async move |cx| {
            let mut elapsed = Duration::ZERO;
            let step = Duration::from_millis(200);
            while elapsed < duration {
                cx.background_executor().timer(step).await;
                if !hovered.load(Ordering::Relaxed) {
                    elapsed = elapsed.saturating_add(step);
                }
            }
            let _ = cx.update(|window, cx| {
                window.remove_notification1::<TimedToast>(key, cx);
            });
        })
        .detach();
}

pub fn push_with_duration(
    kind: ToastKind,
    msg: impl Into<SharedString>,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) {
    let text: SharedString = msg.into();
    if text.trim().is_empty() {
        return;
    }
    let seq = record_toast(kind, text.clone(), cx);
    let key = gpui_kit::ElementId::NamedInteger("timed-toast".into(), seq);
    if duration == Duration::from_secs(5) {
        let msg_body = text;
        let note = style_rich_toast(
            Notification::new()
                .id1::<TimedToast>(key)
                .autohide(true)
                .content(move |_, _, cx| {
                    render_toast_row(Some(seq), kind, msg_body.clone(), None, cx)
                }),
            kind,
            cx,
        );
        push_notification(note, window, cx);
        return;
    }
    let hovered = Arc::new(AtomicBool::new(false));
    let hov_cb = hovered.clone();
    let msg_body = text;
    let note = style_rich_toast(
        Notification::new()
            .id1::<TimedToast>(key.clone())
            .autohide(false)
            .content(move |_, _, cx| {
                render_toast_row(Some(seq), kind, msg_body.clone(), Some(hov_cb.clone()), cx)
            }),
        kind,
        cx,
    );
    push_notification(note, window, cx);
    spawn_hover_paused_dismiss(key, duration, hovered, window, cx);
}

pub fn push(kind: ToastKind, msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    push_with_duration(kind, msg, DEFAULT_TOAST_DURATION, window, cx);
}

type ToastActionCb = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn error_with_action(
    msg: impl Into<SharedString>,
    action_label: impl Into<SharedString>,
    on_action: impl Fn(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    error_with_action_for(
        msg,
        action_label,
        Duration::from_secs(5),
        on_action,
        window,
        cx,
    );
}

pub fn error_with_action_for(
    msg: impl Into<SharedString>,
    action_label: impl Into<SharedString>,
    duration: Duration,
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
    let seq = record_toast(ToastKind::Error, text.clone(), cx);
    let key = gpui_kit::ElementId::NamedInteger("timed-toast".into(), seq);
    let hovered = Arc::new(AtomicBool::new(false));
    let hov_cb = hovered.clone();
    let note = style_rich_toast(
        Notification::new()
            .id1::<TimedToast>(key.clone())
            .autohide(false)
            .content(move |_, _, cx| {
                let (_, border, fg) = RisukoPalette::current(cx).toast_colors(ToastKind::Error);
                let hov = hov_cb.clone();
                let cb = cb.clone();
                v_flex()
                    .id(SharedString::from(format!("toast-act-body-{seq}")))
                    .w_full()
                    .gap(px(8.))
                    .text_size(sp(13.))
                    .on_hover(move |&h, _, _| hov.store(h, Ordering::Relaxed))
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .w_full()
                            .items_center()
                            .gap(px(10.))
                            .child(
                                Icon::new(ToastKind::Error.icon_name())
                                    .size(px(16.))
                                    .flex_shrink_0()
                                    .text_color(fg),
                            )
                            .child(div().flex_1().min_w_0().text_color(fg).child(text.clone())),
                    )
                    .child(
                        h_flex().flex_row_dir(cx).ps(px(26.), cx).child(
                            div()
                                .id(SharedString::from(format!("toast-action-{seq}")))
                                .px(px(10.))
                                .py(px(4.))
                                .rounded(px(5.))
                                .border_1()
                                .border_color(border)
                                .text_color(fg)
                                .font_medium()
                                .cursor_pointer()
                                .hover(|s| s.opacity(0.85))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    cb(window, cx);
                                    this.dismiss(window, cx);
                                }))
                                .child(label.clone()),
                        ),
                    )
                    .into_any_element()
            }),
        ToastKind::Error,
        cx,
    );
    push_notification(note, window, cx);
    spawn_hover_paused_dismiss(key, duration, hovered, window, cx);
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
    let _ = record_toast(finished.unwrap_or(ToastKind::Info), text.clone(), cx);
    let note = if let Some(done_kind) = finished {
        let msg_body = text;
        style_rich_toast(
            Notification::new()
                .id::<UpdateProgressNotification>()
                .autohide(true)
                .content(move |_, _, cx| {
                    render_toast_row(None, done_kind, msg_body.clone(), None, cx)
                }),
            done_kind,
            cx,
        )
    } else {
        let label = text;
        style_rich_toast(
            Notification::new()
                .id::<UpdateProgressNotification>()
                .autohide(false)
                .content(move |_, _, cx| {
                    let palette = RisukoPalette::current(cx);
                    h_flex()
                        .flex_row_dir(cx)
                        .w_full()
                        .items_center()
                        .gap(px(10.))
                        .child(spinning_icon(
                            IconName::LoaderCircle,
                            px(16.),
                            palette.primary,
                            "update-download-spin",
                            cx,
                        ))
                        .child(div().flex_1().min_w_0().child(label.clone()))
                        .into_any_element()
                }),
            ToastKind::Info,
            cx,
        )
    };
    push_notification(note, window, cx);
}

pub fn info(msg: impl Into<SharedString>, window: &mut Window, cx: &mut App) {
    push(ToastKind::Info, msg, window, cx);
}

pub fn info_for(
    msg: impl Into<SharedString>,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) {
    push_with_duration(ToastKind::Info, msg, duration, window, cx);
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

pub fn error_for(
    msg: impl Into<SharedString>,
    duration: Duration,
    window: &mut Window,
    cx: &mut App,
) {
    push_with_duration(ToastKind::Error, msg, duration, window, cx);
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
    if !p.is_absolute() || !p.exists() {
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
    reveal_folder_with_fallback(path, None, t, window, cx);
}

pub fn reveal_folder_with_fallback(
    path: &str,
    fallback_dir: Option<&str>,
    t: &I18n,
    window: &mut Window,
    cx: &mut App,
) {
    let primary = path.trim();
    let fallback = fallback_dir.map(str::trim).filter(|s| !s.is_empty());
    if !primary.is_empty() {
        let p = Path::new(primary);
        if p.is_absolute()
            && (p.exists() || p.parent().is_some_and(Path::exists))
            && os_services::reveal_in_folder(p).is_ok()
        {
            return;
        }
    }
    if let Some(dir) = fallback.filter(|d| *d != primary) {
        let fp = Path::new(dir);
        if fp.is_absolute() && fp.exists() && os_services::reveal_in_folder(fp).is_ok() {
            return;
        }
    }
    error(t.t("task.file-not-exist"), window, cx);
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
