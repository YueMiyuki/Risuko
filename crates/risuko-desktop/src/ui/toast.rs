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
    div, px, AnyElement, App, AsyncWindowContext, ClipboardItem, Context, Global,
    InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::RisukoCore;

use crate::shell::os_services;
use crate::ui::motion::spinning_icon;
use crate::ui::paragraph::paragraph;
use crate::ui::run_on_core;
use crate::ui::spacing::{gap, inset};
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
        .gap(gap::PEER)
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
                .text_start(cx)
                .child(paragraph(text))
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
    note.py(inset::WELL)
        .px(inset::CARD)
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

pub fn push_about_task(kind: ToastKind, msg: String, window: &mut Window, cx: &mut App) {
    if has_room(kind, window, cx) {
        push(kind, msg, window, cx);
    }
}

// gpui-kit draws every toast as it ends, also those it never had room for, so a burst of task events must not queue up
pub fn has_room(kind: ToastKind, window: &mut Window, cx: &mut App) -> bool {
    let most = match kind {
        ToastKind::Info | ToastKind::Success => 5,
        ToastKind::Warning | ToastKind::Error => 10,
    };
    window.notifications(cx).len() < most
}

type ToastActionCb = Rc<dyn Fn(&mut Window, &mut App)>;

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
                    .gap(gap::PEER)
                    .text_size(sp(13.))
                    .on_hover(move |&h, _, _| hov.store(h, Ordering::Relaxed))
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .w_full()
                            .items_center()
                            .gap(gap::PEER)
                            .child(
                                Icon::new(ToastKind::Error.icon_name())
                                    .size(px(16.))
                                    .flex_shrink_0()
                                    .text_color(fg),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_start(cx)
                                    .text_color(fg)
                                    .child(paragraph(text.clone())),
                            ),
                    )
                    .child(
                        h_flex().flex_row_dir(cx).ps(px(16.) + gap::PEER, cx).child(
                            div()
                                .id(SharedString::from(format!("toast-action-{seq}")))
                                .px(inset::WELL)
                                .py(inset::CHIP)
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

pub async fn tell_if_slow<T>(
    work: impl Future<Output = T>,
    message: String,
    cx: &mut AsyncWindowContext,
) -> T {
    let slow = cx.background_executor().timer(Duration::from_millis(400));
    tokio::pin!(work);
    tokio::select! {
        biased;
        done = &mut work => return done,
        () = slow => {}
    }
    let _ = cx.update(|window, cx| update_progress(message, None, window, cx));
    work.await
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
                        .gap(gap::PEER)
                        .child(spinning_icon(
                            IconName::LoaderCircle,
                            px(16.),
                            palette.primary,
                            "update-download-spin",
                            cx,
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_start(cx)
                                .child(paragraph(label.clone())),
                        )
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

// opening can block for a launcher or a Windows prompt, so it stays off the UI thread
pub fn open_off_thread(
    open: impl FnOnce() -> Result<(), String> + Send + 'static,
    on_opened: impl FnOnce(&mut Window, &mut App) + 'static,
    window: &mut Window,
    cx: &mut App,
) {
    let opened = cx.background_executor().spawn(async move { open() });
    window
        .spawn(cx, async move |cx| {
            let result = opened.await;
            let _ = cx.update(|window, cx| match result {
                Ok(()) => on_opened(window, cx),
                Err(message) => error(message, window, cx),
            });
        })
        .detach();
}

pub fn open_url(url: &str, t: &I18n, window: &mut Window, cx: &mut App) {
    let url = url.to_string();
    let failed = t.t("app.open-url-failed");
    open_off_thread(
        move || os_services::open_url(&url).map_err(|_| failed),
        |_, _| {},
        window,
        cx,
    );
}

pub fn open_path(path: &str, task_name: &str, t: &I18n, window: &mut Window, cx: &mut App) {
    let p = Path::new(path);
    let missing = t.t("task.file-not-exist");
    if !p.is_absolute() {
        error(missing, window, cx);
        return;
    }
    let p = p.to_path_buf();
    let opening = t.t_args("task.opening-task-message", &[("taskName", task_name)]);
    open_off_thread(
        move || {
            if !p.exists() {
                return Err(missing);
            }
            os_services::open_path(&p)
        },
        move |window, cx| info(opening, window, cx),
        window,
        cx,
    );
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
    let primary = path.trim().to_string();
    let fallback = fallback_dir
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let missing = t.t("task.file-not-exist");
    open_off_thread(
        move || {
            reveal_either(&primary, fallback.as_deref())
                .then_some(())
                .ok_or(missing)
        },
        |_, _| {},
        window,
        cx,
    );
}

fn reveal_either(primary: &str, fallback: Option<&str>) -> bool {
    if !primary.is_empty() {
        let p = Path::new(primary);
        if p.is_absolute()
            && (p.exists() || p.parent().is_some_and(Path::exists))
            && os_services::reveal_in_folder(p).is_ok()
        {
            return true;
        }
    }
    fallback.filter(|d| *d != primary).is_some_and(|dir| {
        let fp = Path::new(dir);
        fp.is_absolute() && fp.exists() && os_services::reveal_in_folder(fp).is_ok()
    })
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, TestAppContext, WindowOptions};
    use risuko_core::i18n::I18n;

    use super::{open_off_thread, open_path, open_url, reveal_folder, tell_if_slow, LastToast};

    #[gpui_kit::test]
    fn only_slow_work_says_what_it_is_doing(cx: &mut TestAppContext) {
        let (window, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .expect("open window")
        });
        for (takes, said) in [(100, false), (1000, true)] {
            let (finish, work) = tokio::sync::oneshot::channel();
            let (done, mut result) = tokio::sync::oneshot::channel();
            cx.update_window(window, |_, window, cx| {
                window
                    .spawn(cx, async move |cx| {
                        let _ = done.send(tell_if_slow(work, "saving".to_string(), cx).await);
                    })
                    .detach();
            })
            .expect("start");
            cx.run_until_parked();
            cx.executor().advance_clock(Duration::from_millis(takes));
            cx.run_until_parked();
            let toast = cx.read(|cx| cx.try_global::<LastToast>().map(|t| t.message.clone()));
            assert_eq!(toast.as_deref() == Some("saving"), said, "{takes} ms");
            assert!(result.try_recv().is_err());
            finish.send(7).expect("still waiting");
            cx.run_until_parked();
            assert_eq!(result.try_recv(), Ok(Ok(7)));
        }
    }

    #[gpui_kit::test]
    fn slow_work_is_waited_for_also_when_its_window_was_closed(cx: &mut TestAppContext) {
        let (window, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .expect("open window")
        });
        let (finish, work) = tokio::sync::oneshot::channel();
        let (done, mut result) = tokio::sync::oneshot::channel();
        cx.update_window(window, |_, window, cx| {
            window
                .spawn(cx, async move |cx| {
                    let _ = done.send(tell_if_slow(work, "saving".to_string(), cx).await);
                })
                .detach();
        })
        .expect("start");
        cx.run_until_parked();
        cx.update_window(window, |_, window, _| window.remove_window())
            .expect("close");
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.run_until_parked();
        assert!(result.try_recv().is_err());
        finish.send(7).expect("still waiting");
        cx.run_until_parked();
        assert_eq!(result.try_recv(), Ok(Ok(7)));
    }

    #[gpui_kit::test]
    fn opening_runs_off_the_ui_thread_and_still_toasts_failures(cx: &mut TestAppContext) {
        let t = I18n::new("en-US");
        let ran = Arc::new(AtomicBool::new(false));
        let (window, _) = cx.update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(WindowOptions::default(), cx, |_, cx| {
                cx.new(|_| gpui_kit::Empty)
            })
            .expect("open window")
        });
        let message = |cx: &mut TestAppContext| {
            cx.run_until_parked();
            cx.read(|cx| cx.global::<LastToast>().message.to_string())
        };

        let flag = ran.clone();
        cx.update_window(window, |_, window, cx| {
            let open = move || {
                flag.store(true, Ordering::SeqCst);
                Err("launcher failed".to_string())
            };
            open_off_thread(open, |_, _| {}, window, cx);
            assert!(!ran.load(Ordering::SeqCst), "opened on the UI thread");
        })
        .expect("open");
        assert_eq!(message(cx), "launcher failed");
        assert!(ran.load(Ordering::SeqCst));

        cx.update_window(window, |_, window, cx| {
            open_url("file:///etc/passwd", &t, window, cx)
        })
        .expect("open url");
        assert_eq!(message(cx), t.t("app.open-url-failed"));

        cx.update_window(window, |_, window, cx| {
            reveal_folder("/risuko-missing/file", &t, window, cx)
        })
        .expect("reveal");
        assert_eq!(message(cx), t.t("task.file-not-exist"));

        cx.update_window(window, |_, window, cx| {
            open_url("file:///etc/passwd", &t, window, cx)
        })
        .expect("reset toast");
        assert_eq!(message(cx), t.t("app.open-url-failed"));

        let missing_abs = std::env::temp_dir().join("risuko-missing").join("file");
        assert!(missing_abs.is_absolute());
        let missing_abs = missing_abs.to_string_lossy().into_owned();
        cx.update_window(window, |_, window, cx| {
            open_path(&missing_abs, "file", &t, window, cx);
            assert_eq!(
                cx.global::<LastToast>().message.as_ref(),
                t.t("app.open-url-failed"),
                "existence check ran on the UI thread"
            );
        })
        .expect("open missing absolute path");
        assert_eq!(message(cx), t.t("task.file-not-exist"));

        cx.update_window(window, |_, window, cx| {
            open_url("file:///etc/passwd", &t, window, cx)
        })
        .expect("reset toast");
        assert_eq!(message(cx), t.t("app.open-url-failed"));

        cx.update_window(window, |_, window, cx| {
            open_path("relative/file", "file", &t, window, cx);
            assert_eq!(
                cx.global::<LastToast>().message.as_ref(),
                t.t("task.file-not-exist")
            );
        })
        .expect("open relative path");
    }
}
