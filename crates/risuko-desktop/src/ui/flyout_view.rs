use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter as InputEnter, Input, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Context, Div, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};

use crate::shell::{ShellBus, ShellCommand};

use super::control_input;
use super::model::{filter_title_key, TaskItem, TaskStatus, TaskToggleOp};
use super::motion::{inline_presence, mo_enter, segmented_pill_overlay, EnterPreset};
use super::theme::RisukoPalette;
use super::toast;
use super::widgets::{progress_bar, BtnSize, IconBtn, UiBtn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlyoutPoll {
    Idle,
    Running,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum QuickAddState {
    Closed,
    Open { error: Option<String> },
}

pub struct FlyoutView {
    core: Arc<RisukoCore>,
    focus_handle: FocusHandle,
    was_active: bool,
    filter: TaskViewFilter,
    quick_add: QuickAddState,
    quick_add_req: Option<u64>,
    quick_add_seq: u64,
    search_input: Entity<InputState>,
    quick_url: Entity<InputState>,
    tasks: Vec<TaskItem>,
    counts: TaskCounts,
    dl_speed: u64,
    ul_speed: u64,
    poll: FlyoutPoll,
    refresh_seq: u64,
    _subs: Vec<Subscription>,
}

impl FlyoutView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let t = core.i18n();
        let focus_handle = cx.focus_handle();
        let search_input =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.filter-placeholder")));
        let quick_url =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.uri-task-tips")));
        let sub_search = cx.subscribe_in(
            &search_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.refresh(window, cx);
                }
            },
        );
        let sub_quick = cx.subscribe_in(&quick_url, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) {
                if let QuickAddState::Open { error, .. } = &mut this.quick_add {
                    if error.take().is_some() {
                        cx.notify();
                    }
                }
            }
        });
        let sub_active = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                crate::shell::windows::note_flyout_blur(cx);
                send_shell(cx, ShellCommand::HideFlyout);
            }
        });
        focus_handle.focus(window, cx);
        let mut view = Self {
            core,
            focus_handle,
            was_active: window.is_window_active(),
            filter: TaskViewFilter::All,
            quick_add: QuickAddState::Closed,
            quick_add_req: None,
            quick_add_seq: 0,
            search_input,
            quick_url,
            tasks: Vec::new(),
            counts: TaskCounts::default(),
            dl_speed: 0,
            ul_speed: 0,
            poll: FlyoutPoll::Idle,
            refresh_seq: 0,
            _subs: vec![sub_search, sub_quick, sub_active],
        };
        view.refresh(window, cx);
        view
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;
        let filter = self.filter;
        let query = self.search_input.read(cx).value().to_string();
        toast::spawn_core_result(
            &self.core,
            move |c| async move {
                c.list_tasks(filter, &query, "", TaskSortBy::Default, false)
                    .await
            },
            window,
            cx,
            move |v, res, window, cx| {
                if v.refresh_seq != seq {
                    return;
                }
                if let Ok(snap) = res {
                    v.tasks = snap.tasks.iter().map(TaskItem::from_value).collect();
                    v.counts = snap.counts;
                    v.dl_speed = snap.download_speed;
                    v.ul_speed = snap.upload_speed;
                    v.ensure_active_poll(window, cx);
                    cx.notify();
                }
            },
        );
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll == FlyoutPoll::Running || (self.counts.active == 0 && self.counts.waiting == 0)
        {
            return;
        }
        self.poll = FlyoutPoll::Running;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let keep_going = this
                .update_in(cx, |v, window, cx| {
                    if v.counts.active > 0 || v.counts.waiting > 0 {
                        v.refresh(window, cx);
                        true
                    } else {
                        v.poll = FlyoutPoll::Idle;
                        false
                    }
                })
                .unwrap_or(false);
            if !keep_going {
                break;
            }
        })
        .detach();
    }

    fn toggle_add_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.quick_add {
            QuickAddState::Closed => {
                self.quick_add = QuickAddState::Open { error: None };
                self.quick_url.update(cx, |s, cx| s.focus(window, cx));
            }
            QuickAddState::Open { .. } => self.quick_add = QuickAddState::Closed,
        }
        cx.notify();
    }

    fn submit_quick_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_add_req.is_some() {
            return;
        }
        let uri = self.quick_url.read(cx).value().trim().to_string();
        if uri.is_empty() {
            let t = self.core.i18n();
            toast::warning(t.t("task.new-task-uris-required"), window, cx);
            return;
        }
        self.quick_add_seq = self.quick_add_seq.wrapping_add(1);
        let req_id = self.quick_add_seq;
        let submitted_uri = uri.clone();
        self.quick_add_req = Some(req_id);
        self.quick_add = QuickAddState::Open { error: None };
        cx.notify();
        toast::spawn_core_result(
            &self.core,
            move |core| async move { core.add_uri(vec![uri], None, None).await },
            window,
            cx,
            move |v, res, window, cx| {
                let owns_req = v.quick_add_req == Some(req_id);
                if owns_req {
                    v.quick_add_req = None;
                }
                let t = v.core.i18n();
                match res {
                    Ok(_) => {
                        if owns_req {
                            if v.quick_url.read(cx).value().trim() == submitted_uri {
                                v.quick_url.update(cx, |s, cx| s.set_value("", window, cx));
                            }
                            if matches!(v.quick_add, QuickAddState::Open { .. })
                                && v.quick_url.read(cx).value().trim().is_empty()
                            {
                                v.quick_add = QuickAddState::Closed;
                            }
                        }
                        toast::success(
                            t.t_args("task.batch-all-success", &[("count", "1")]),
                            window,
                            cx,
                        );
                        v.refresh(window, cx);
                    }
                    Err(e) => {
                        toast::error(e.clone(), window, cx);
                        if owns_req && matches!(v.quick_add, QuickAddState::Open { .. }) {
                            v.quick_add = QuickAddState::Open { error: Some(e) };
                        }
                    }
                }
                cx.notify();
            },
        );
    }

    fn toggle_task(
        &mut self,
        gid: String,
        name: String,
        op: TaskToggleOp,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        toast::spawn_core_result(
            &self.core,
            move |c| async move {
                match op {
                    TaskToggleOp::StopSeeding | TaskToggleOp::Pause => {
                        c.pause_task(&gid).await.map(|_| ())
                    }
                    TaskToggleOp::StartNow => c.start_task_now(&gid).await.map(|_| ()),
                    TaskToggleOp::Resume => c.unpause_task(&gid).await.map(|_| ()),
                    TaskToggleOp::Restart => c.restart_task(&gid).await.map(|_| ()),
                }
            },
            window,
            cx,
            move |v, res, window, cx| {
                let t = v.core.i18n();
                match res {
                    Ok(()) => {
                        let msg = match op {
                            TaskToggleOp::StopSeeding => t.t("task.bt-stopping-seeding-tip"),
                            TaskToggleOp::Pause => {
                                t.t_args("task.download-pause-message", &[("taskName", &name)])
                            }
                            TaskToggleOp::StartNow
                            | TaskToggleOp::Resume
                            | TaskToggleOp::Restart => {
                                t.t_args("task.download-start-message", &[("taskName", &name)])
                            }
                        };
                        toast::info(msg, window, cx);
                    }
                    Err(e) => toast::error(e, window, cx),
                }
                v.refresh(window, cx);
            },
        );
    }

    fn remove_task(
        &mut self,
        gid: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        toast::spawn_core_result(
            &self.core,
            move |c| async move { c.remove_task(&gid, false).await },
            window,
            cx,
            move |v, res, window, cx| {
                let t = v.core.i18n();
                match res {
                    Ok(()) => toast::success(
                        t.t_args("task.delete-task-success", &[("taskName", &name)]),
                        window,
                        cx,
                    ),
                    Err(_) => toast::error(
                        t.t_args("task.delete-task-fail", &[("taskName", &name)]),
                        window,
                        cx,
                    ),
                }
                v.refresh(window, cx);
            },
        );
    }

    fn pause_or_resume_all(&mut self, pause: bool, window: &mut Window, cx: &mut Context<Self>) {
        toast::spawn_core_result(
            &self.core,
            move |c| async move {
                if pause {
                    c.pause_all().await
                } else {
                    c.unpause_all().await
                }
            },
            window,
            cx,
            move |v, res, window, cx| {
                let t = v.core.i18n();
                match (pause, res) {
                    (true, Ok(())) => {
                        toast::success(t.t("task.pause-all-task-success"), window, cx)
                    }
                    (true, Err(_)) => toast::error(t.t("task.pause-all-task-fail"), window, cx),
                    (false, Ok(())) => {
                        toast::success(t.t("task.resume-all-task-success"), window, cx)
                    }
                    (false, Err(_)) => toast::error(t.t("task.resume-all-task-fail"), window, cx),
                }
                v.refresh(window, cx);
            },
        );
    }

    fn render_tabs(
        &self,
        rtl: bool,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let tabs: [(TaskViewFilter, &str, IconName, usize); 5] = [
            (
                TaskViewFilter::All,
                "fly-tab-all",
                IconName::LayoutList,
                self.counts.all,
            ),
            (
                TaskViewFilter::Active,
                "fly-tab-act",
                IconName::Play,
                self.counts.active,
            ),
            (
                TaskViewFilter::Waiting,
                "fly-tab-wait",
                IconName::Pause,
                self.counts.waiting,
            ),
            (
                TaskViewFilter::Completed,
                "fly-tab-done",
                IconName::CircleCheck,
                self.counts.completed,
            ),
            (
                TaskViewFilter::Stopped,
                "fly-tab-stop",
                IconName::Square,
                self.counts.stopped,
            ),
        ];
        let active_idx = tabs
            .iter()
            .position(|&(flt, _, _, _)| flt == self.filter)
            .unwrap_or(0);
        let mut inner = h_flex().relative().w_full().h(px(28.)).child(
            segmented_pill_overlay(
                "flyout-tab-pill",
                active_idx,
                tabs.len(),
                rtl,
                palette.primary_soft,
                window,
                cx,
            )
            .rounded(px(6.)),
        );
        for (flt, id, icon, count) in tabs {
            let active = self.filter == flt;
            let fg = if active {
                palette.primary
            } else {
                palette.text_3
            };
            inner = inner.child(
                h_flex()
                    .id(id)
                    .relative()
                    .flex_1()
                    .h_full()
                    .rounded(px(6.))
                    .items_center()
                    .justify_center()
                    .gap(px(4.))
                    .cursor_pointer()
                    .when(!active, |el| el.hover(|s| s.bg(palette.surface_2)))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.filter = flt;
                        this.refresh(window, cx);
                    }))
                    .child(Icon::new(icon).size(px(13.)).text_color(fg))
                    .when(count > 0, |r| {
                        r.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(fg)
                                .child(count.to_string()),
                        )
                    }),
            );
        }
        h_flex()
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(palette.border)
            .child(inner)
    }

    fn render_row_actions(
        &self,
        task: &TaskItem,
        group_id: SharedString,
        rtl: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let gid = &task.gid;
        let op = task.status.primary_toggle_op();
        let gid_tog = gid.clone();
        let name_tog = task.name.clone();
        let gid_del = gid.clone();
        let name_del = task.name.clone();
        h_flex()
            .when(!rtl, |el| el.pl(px(4.)))
            .when(rtl, |el| el.pr(px(4.)))
            .gap(px(2.))
            .flex_shrink_0()
            .opacity(0.0)
            .group_hover(group_id, |s| s.opacity(1.0))
            .child(
                IconBtn::new(
                    SharedString::from(format!("fly-tog-{gid}")),
                    toggle_icon(op),
                )
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.toggle_task(gid_tog.clone(), name_tog.clone(), op, window, cx);
                }))
                .render(palette),
            )
            .when_some(task.primary_path.clone(), |r, path| {
                let core = self.core.clone();
                r.child(
                    IconBtn::new(
                        SharedString::from(format!("fly-dir-{gid}")),
                        IconName::Folder,
                    )
                    .on_click(move |_, window, cx| {
                        let t = core.i18n();
                        toast::reveal_folder(&path, &t, window, cx);
                    })
                    .render(palette),
                )
            })
            .child(
                IconBtn::new(
                    SharedString::from(format!("fly-del-{gid}")),
                    IconName::Trash,
                )
                .danger()
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.remove_task(gid_del.clone(), name_del.clone(), window, cx);
                }))
                .render(palette),
            )
    }

    fn render_task_row(
        &self,
        task: &TaskItem,
        rtl: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let gid = &task.gid;
        let group_id = SharedString::from(format!("fly-row-{gid}"));
        let prog = task.progress();
        let dot_col = task.status.dot_color(&palette);
        let bar_col = task.status.bar_color(&palette);

        h_flex()
            .id(SharedString::from(format!("fly-item-{gid}")))
            .group(group_id.clone())
            .w_full()
            .px(px(8.))
            .py(px(7.))
            .rounded(px(6.))
            .hover(|s| s.bg(palette.surface_1))
            .items_center()
            .gap(px(8.))
            .child(
                h_flex()
                    .w(px(26.))
                    .h(px(26.))
                    .rounded_full()
                    .bg(dot_col.opacity(0.14))
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(
                        Icon::new(status_icon(&task.status))
                            .size(px(13.))
                            .text_color(dot_col),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        h_flex()
                            .justify_between()
                            .gap(px(6.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_medium()
                                    .text_color(palette.text_1)
                                    .child(task.name.clone()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(palette.text_3)
                                    .flex_shrink_0()
                                    .child(format!("{:.0}%", prog * 100.0)),
                            ),
                    )
                    .child(progress_bar(prog, bar_col, 4.0, palette))
                    .child(
                        h_flex()
                            .justify_between()
                            .text_size(px(10.5))
                            .text_color(palette.text_3)
                            .child(format!(
                                "{} / {}",
                                bytes_to_size(task.completed_length),
                                bytes_to_size(task.total_length)
                            ))
                            .when(task.download_speed > 0, |r| {
                                r.child(
                                    div().text_color(palette.primary).child(format!(
                                        "↓ {}/s",
                                        bytes_to_size(task.download_speed)
                                    )),
                                )
                            }),
                    ),
            )
            .child(self.render_row_actions(task, group_id, rtl, palette, cx))
    }

    fn render_footer(&self, palette: RisukoPalette, cx: &mut Context<Self>) -> Div {
        h_flex()
            .px(px(10.))
            .py(px(8.))
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface_1)
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .gap(px(4.))
                    .child(
                        IconBtn::new("flyout-pause", IconName::Pause)
                            .size_px(28., 14.)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pause_or_resume_all(true, window, cx);
                            }))
                            .render(palette),
                    )
                    .child(
                        IconBtn::new("flyout-resume", IconName::Play)
                            .size_px(28., 14.)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.pause_or_resume_all(false, window, cx);
                            }))
                            .render(palette),
                    )
                    .child(
                        IconBtn::new("flyout-toggle-add", IconName::Plus)
                            .size_px(28., 14.)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.toggle_add_bar(window, cx);
                            }))
                            .render(palette),
                    ),
            )
            .child(
                h_flex()
                    .gap(px(4.))
                    .child(
                        IconBtn::new("flyout-open-main", IconName::ExternalLink)
                            .size_px(28., 14.)
                            .on_click(|_, _, cx| {
                                send_shell(cx, ShellCommand::HideFlyout);
                                send_shell(cx, ShellCommand::ShowMain);
                            })
                            .render(palette),
                    )
                    .child(
                        IconBtn::new("flyout-settings", IconName::Settings)
                            .size_px(28., 14.)
                            .on_click(|_, _, cx| {
                                send_shell(cx, ShellCommand::HideFlyout);
                                send_shell(cx, ShellCommand::ShowMain);
                                send_shell(cx, ShellCommand::NavigatePreferences);
                            })
                            .render(palette),
                    )
                    .child(
                        IconBtn::new("flyout-quit", IconName::Power)
                            .size_px(28., 14.)
                            .danger()
                            .on_click(|_, _, cx| {
                                send_shell(cx, ShellCommand::HideFlyout);
                                send_shell(cx, ShellCommand::ConfirmQuit);
                            })
                            .render(palette),
                    ),
            )
    }

    fn render_quick_add(
        &self,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let is_open = matches!(self.quick_add, QuickAddState::Open { .. });
        let sample = inline_presence("flyout-quick-add", is_open, 140, 100, window, cx);
        if !sample.should_render() {
            return None;
        }
        let busy = self.quick_add_req.is_some();
        let err = match &self.quick_add {
            QuickAddState::Open { error } => error.clone(),
            QuickAddState::Closed => None,
        };
        let p = sample.progress.clamp(0.0, 1.0);
        Some(
            v_flex()
                .relative()
                .top(px((1.0 - p) * -3.0))
                .opacity(p)
                .px(px(10.))
                .py(px(6.))
                .gap(px(4.))
                .border_b_1()
                .border_color(palette.border)
                .bg(palette.surface_1)
                .child(
                    h_flex()
                        .items_center()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex_1()
                                .capture_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                                    if !ev.secondary && !ev.shift {
                                        cx.stop_propagation();
                                        this.submit_quick_add(window, cx);
                                    }
                                }))
                                .child(control_input(&self.quick_url)),
                        )
                        .child(
                            UiBtn::new("flyout-add-submit", "")
                                .primary()
                                .size(BtnSize::Md)
                                .icon(IconName::Plus)
                                .loading(busy)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_quick_add(window, cx);
                                }))
                                .render(palette, cx),
                        ),
                )
                .when_some(err, |bar, msg| {
                    bar.child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.danger)
                            .child(msg),
                    )
                }),
        )
    }
}

impl Render for FlyoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let search_q = self.search_input.read(cx).value().to_string();

        let mut list = v_flex()
            .id("flyout-tasks")
            .flex_1()
            .overflow_y_scroll()
            .px(px(10.))
            .py(px(6.))
            .gap(px(4.));

        if self.tasks.is_empty() {
            list = list.child(render_empty_state(&search_q, &t, palette));
        } else {
            for task in self.tasks.iter().take(24) {
                list = list.child(self.render_task_row(task, rtl, palette, cx));
            }
        }

        let quick_add = self.render_quick_add(palette, window, cx);
        let root = v_flex()
            .id("flyout-root")
            .track_focus(&self.focus_handle)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                    send_shell(cx, ShellCommand::HideFlyout);
                }
            })
            .size_full()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .rounded(px(8.))
            .overflow_hidden()
            .child(render_top_bar(
                &t,
                self.filter,
                self.tasks.len(),
                self.dl_speed,
                self.ul_speed,
                palette,
            ))
            .child(self.render_tabs(rtl, palette, window, cx))
            .child(render_search_box(&self.search_input, palette))
            .when_some(quick_add, |col, bar| col.child(bar))
            .child(mo_enter(
                v_flex().flex_1().min_h_0().child(list),
                SharedString::from(format!(
                    "fly-list-{:?}-{}",
                    self.filter,
                    self.tasks.is_empty()
                )),
                EnterPreset::TabEnter,
                cx,
            ))
            .child(self.render_footer(palette, cx));

        mo_enter(root, "flyout-root-enter", EnterPreset::PromptIn, cx)
    }
}

fn send_shell(cx: &gpui_kit::App, cmd: ShellCommand) {
    if let Some(bus) = cx.try_global::<ShellBus>() {
        bus.send(cmd);
    }
}

fn status_icon(status: &TaskStatus) -> IconName {
    match status {
        TaskStatus::Active { .. } => IconName::ArrowDown,
        TaskStatus::Complete => IconName::CircleCheck,
        TaskStatus::Error { .. } => IconName::CircleAlert,
        TaskStatus::Waiting
        | TaskStatus::Paused
        | TaskStatus::Scheduled { .. }
        | TaskStatus::Removed => IconName::Pause,
    }
}

fn toggle_icon(op: TaskToggleOp) -> IconName {
    match op {
        TaskToggleOp::StopSeeding => IconName::Square,
        TaskToggleOp::Pause => IconName::Pause,
        TaskToggleOp::StartNow | TaskToggleOp::Resume => IconName::Play,
        TaskToggleOp::Restart => IconName::RotateCcw,
    }
}

fn render_top_bar(
    t: &I18n,
    filter: TaskViewFilter,
    count: usize,
    dl_speed: u64,
    ul_speed: u64,
    palette: RisukoPalette,
) -> Div {
    h_flex()
        .px(px(12.))
        .py(px(10.))
        .border_b_1()
        .border_color(palette.border)
        .justify_between()
        .items_center()
        .child(
            h_flex()
                .items_center()
                .gap(px(6.))
                .child(
                    div()
                        .text_size(px(13.))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(t.t(filter_title_key(filter))),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(count.to_string()),
                ),
        )
        .child(
            div()
                .text_size(px(11.))
                .text_color(palette.text_2)
                .child(format!(
                    "↓ {}/s  ↑ {}/s",
                    bytes_to_size(dl_speed),
                    bytes_to_size(ul_speed)
                )),
        )
}

fn render_search_box(search_input: &Entity<InputState>, palette: RisukoPalette) -> Div {
    div().px(px(10.)).pt(px(8.)).pb(px(4.)).child(
        h_flex()
            .h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(palette.surface_2)
            .items_center()
            .gap(px(6.))
            .child(
                Icon::new(IconName::Search)
                    .size(px(12.))
                    .text_color(palette.text_3),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.5))
                    .child(Input::new(search_input).appearance(false)),
            ),
    )
}

fn render_empty_state(search_q: &str, t: &I18n, palette: RisukoPalette) -> Div {
    v_flex()
        .flex_1()
        .py(px(48.))
        .items_center()
        .justify_center()
        .gap(px(10.))
        .child(
            Icon::new(IconName::Inbox)
                .size(px(34.))
                .text_color(palette.text_3),
        )
        .child(div().text_size(px(12.5)).text_color(palette.text_3).child(
            if search_q.trim().is_empty() {
                t.t("app.flyout-empty")
            } else {
                t.t("app.flyout-no-match")
            },
        ))
}
