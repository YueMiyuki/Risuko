use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::base::ScrollBounce;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, InputState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::theme::Theme;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, InteractiveElementExt as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, uniform_list, AnyElement, AppContext as _, Context, Div, Entity, FocusHandle,
    Focusable as _, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, TestSupportExt as _,
    UniformListScrollHandle, Window, WindowControlArea,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::utils::format::{bytes_to_size, format_progress_percent};
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};
use serde_json::Value;

use crate::shell::{os_services, windows, ShellBus, ShellCommand};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};

use super::model::{
    filter_title_key, parse_snapshot, TaskItem, TaskProtocol, TaskStatus, TaskToggleOp,
};
use super::motion::{
    inline_presence, mo_enter, presence_timing, rtl_icon, segmented_pill_overlay, swap_content,
    EnterPreset,
};
use super::theme::{apply_risuko_theme, sp, sync_window_rem_size, tabular_nums, RisukoPalette};
use super::toast;
use super::widgets::{progress_bar, BtnSize, IconBtn, UiBtn};
use super::{control_input, icon_button, input_is_composing, search_input, VIRTUAL_ROWS_ABOVE};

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
    displayed_filter: TaskViewFilter,
    quick_add: QuickAddState,
    quick_add_req: Option<u64>,
    quick_add_seq: u64,
    search_input: Entity<InputState>,
    quick_url: Entity<InputState>,
    tasks: Vec<TaskItem>,
    counts: TaskCounts,
    dl_speed: u64,
    ul_speed: u64,
    refresh_seq: u64,
    refresh_running: Option<u64>,
    rows_scroll: UniformListScrollHandle,
    _subs: Vec<Subscription>,
}

impl FlyoutView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let t = core.i18n();
        let saved = windows::load_flyout_state(cx);
        let focus_handle = cx.focus_handle();
        let search_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder(t.t("task.filter-placeholder"));
            if !saved.search.is_empty() {
                input.set_value(saved.search.clone(), window, cx);
            }
            input
        });
        let quick_url =
            cx.new(|cx| InputState::new(window, cx).placeholder(t.t("task.uri-task-tips")));
        let sub_search = cx.subscribe_in(
            &search_input,
            window,
            |this, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    let query = this.search_input.read(cx).value().to_string();
                    windows::save_flyout_state(this.filter, query, cx);
                    this.refresh(window, cx);
                } else if matches!(ev, InputEvent::Focus | InputEvent::Blur) {
                    cx.notify();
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
                windows::note_flyout_blur(cx);
                send_shell(cx, ShellCommand::HideFlyout);
            }
        });
        let appearance_core = core.clone();
        let sub_appearance = cx.observe_window_appearance(window, move |_, window, cx| {
            let cfg = appearance_core.get_config().unwrap_or(Value::Null);
            apply_risuko_theme(&cfg, window.appearance(), cx);
            cx.notify();
        });
        focus_handle.focus(window, cx);
        let mut view = Self {
            core,
            focus_handle,
            was_active: window.is_window_active(),
            filter: saved.filter,
            displayed_filter: saved.filter,
            quick_add: QuickAddState::Closed,
            quick_add_req: None,
            quick_add_seq: 0,
            search_input,
            quick_url,
            tasks: Vec::new(),
            counts: TaskCounts::default(),
            dl_speed: 0,
            ul_speed: 0,
            refresh_seq: 0,
            refresh_running: None,
            rows_scroll: UniformListScrollHandle::new(),
            _subs: vec![sub_search, sub_quick, sub_active, sub_appearance],
        };
        view.refresh(window, cx);
        view
    }

    pub fn refresh_from_core_event(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh(window, cx);
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        if self.refresh_running.is_none() {
            self.query_tasks(window, cx);
        }
    }

    fn query_tasks(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_running = Some(self.refresh_seq);
        let filter = self.displayed_filter;
        let query = self.search_input.read(cx).value().to_string();
        let asked = query.clone();
        toast::spawn_core_result(
            &self.core,
            move |c| async move {
                c.list_tasks(filter, &asked, "", TaskSortBy::Default, false)
                    .await
                    .map(parse_snapshot)
            },
            window,
            cx,
            move |v, res, window, cx| {
                let Some(seq) = v.refresh_running.take() else {
                    return;
                };
                let current = v.displayed_filter == filter
                    && v.search_input.read(cx).value().as_ref() == query;
                if !current || v.refresh_seq != seq {
                    v.query_tasks(window, cx);
                }
                if let Some((snap, tasks)) = res.ok().filter(|_| current) {
                    v.tasks = tasks;
                    v.counts = snap.counts;
                    v.dl_speed = snap.download_speed;
                    v.ul_speed = snap.upload_speed;
                    cx.notify();
                }
            },
        );
    }

    fn render_task_list(
        &self,
        search_q: &str,
        t: &I18n,
        rtl: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.tasks.len() > VIRTUAL_ROWS_ABOVE {
            let rows = cx.processor(|this, range: Range<usize>, _, cx| {
                let palette = RisukoPalette::current(cx);
                let t = this.core.i18n();
                let rtl = t.is_rtl();
                this.tasks
                    .get(range)
                    .into_iter()
                    .flatten()
                    .map(|task| {
                        // Every row must be as tall as the first, so no line may wrap
                        div()
                            .w_full()
                            .pb(gap::BOUND)
                            .whitespace_nowrap()
                            .child(this.render_task_row(task, &t, rtl, palette, cx))
                    })
                    .collect()
            });
            let list = uniform_list("flyout-tasks", self.tasks.len(), rows)
                .track_scroll(&self.rows_scroll)
                .size_full()
                .px(inset::WELL)
                .pt(inset::CONTROL)
                .pb(inset::CONTROL - gap::BOUND);
            return div()
                .size_full()
                .relative()
                .child(ScrollBounce::new("flyout-bounce", &self.rows_scroll, list))
                .vertical_scrollbar(&self.rows_scroll)
                .into_any_element();
        }
        let mut list = v_flex()
            .id("flyout-tasks")
            .flex_none()
            .min_h_full()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .gap(gap::BOUND);
        if self.tasks.is_empty() {
            list = list.child(render_empty_state(search_q, t, palette));
        } else {
            for task in &self.tasks {
                list = list.child(self.render_task_row(task, t, rtl, palette, cx));
            }
        }
        // Both kinds of list share one position, or passing the limit would jump to the top
        let scroll = self.rows_scroll.0.borrow().base_handle.clone();
        let area = v_flex()
            .id("flyout-area")
            .size_full()
            .track_scroll(&scroll)
            .overflow_y_scroll()
            .lock_scroll_axis()
            .child(list);
        div()
            .size_full()
            .relative()
            .child(ScrollBounce::new("flyout-bounce", &scroll, area))
            .vertical_scrollbar(&scroll)
            .into_any_element()
    }

    fn close_quick_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.quick_add = QuickAddState::Closed;
        self.quick_url
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn toggle_add_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.quick_add {
            QuickAddState::Closed => {
                self.quick_add = QuickAddState::Open { error: None };
                self.quick_url.focus_handle(cx).focus(window, cx);
            }
            QuickAddState::Open { .. } => {
                self.quick_add = QuickAddState::Closed;
                self.focus_handle.focus(window, cx);
            }
        }
        cx.notify();
    }

    fn submit_quick_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_add_req.is_some() || !matches!(self.quick_add, QuickAddState::Open { .. }) {
            return;
        }
        let raw = self.quick_url.read(cx).value().to_string();
        let uris = split_quick_add_uris(&raw);
        if uris.is_empty() {
            let t = self.core.i18n();
            toast::warning(t.t("task.new-task-uris-required"), window, cx);
            return;
        }
        self.quick_add_seq = self.quick_add_seq.wrapping_add(1);
        let req_id = self.quick_add_seq;
        let count = uris.len();
        self.quick_add_req = Some(req_id);
        self.quick_add = QuickAddState::Open { error: None };
        cx.notify();
        toast::spawn_core(
            &self.core,
            move |core| async move {
                core.add_batch(async {
                    let mut failed = Vec::new();
                    for uri in uris {
                        if let Err(e) = core.add_uri(vec![uri.clone()], None, None).await {
                            failed.push((uri, e));
                        }
                    }
                    failed
                })
                .await
            },
            window,
            cx,
            move |v, res, window, cx| {
                let owns_req = v.quick_add_req == Some(req_id);
                if owns_req {
                    v.quick_add_req = None;
                }
                let t = v.core.i18n();
                match res {
                    Ok(failed) if failed.is_empty() => {
                        if owns_req {
                            v.filter = TaskViewFilter::Active;
                            v.close_quick_add(window, cx);
                        }
                        toast::success(
                            t.t_args("task.batch-all-success", &[("count", &count.to_string())]),
                            window,
                            cx,
                        );
                        v.refresh(window, cx);
                    }
                    Ok(failed) => {
                        let remaining = failed
                            .iter()
                            .map(|(u, _)| u.as_str())
                            .collect::<Vec<_>>()
                            .join(" ");
                        let msg = failed
                            .iter()
                            .map(|(u, e)| format!("{u}: {e}"))
                            .collect::<Vec<_>>()
                            .join("; ");
                        toast::error(msg.clone(), window, cx);
                        if owns_req && matches!(v.quick_add, QuickAddState::Open { .. }) {
                            v.quick_url
                                .update(cx, |s, cx| s.set_value(remaining, window, cx));
                            v.quick_add = QuickAddState::Open { error: Some(msg) };
                        }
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
                    TaskToggleOp::StopSeeding => c.stop_seeding(&gid).await.map(|_| ()),
                    TaskToggleOp::Pause => c.pause_task(&gid).await.map(|_| ()),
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
        t: &I18n,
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
        let mut inner = h_flex()
            .relative()
            .w_full()
            .h(px(28.))
            .when(rtl, |el| el.flex_row_reverse())
            .child(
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
            let title = t.t(filter_title_key(flt));
            let tip = SharedString::from(title.clone());
            inner = inner.child(
                h_flex()
                    .flex_row_dir(cx)
                    .id(id)
                    .relative()
                    .flex_1()
                    .h_full()
                    .rounded(px(6.))
                    .items_center()
                    .justify_center()
                    .gap(gap::BOUND)
                    .cursor_pointer()
                    .aria_label(title)
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
                    .when(!active, |el| el.hover(|s| s.bg(palette.surface_2)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_filter(flt, cx);
                    }))
                    .child(rtl_icon(icon, rtl).size(px(15.)).text_color(fg))
                    .when(count > 0, |r| {
                        r.child(
                            div()
                                .text_size(sp(10.5))
                                .text_color(fg)
                                .child(count.to_string()),
                        )
                    }),
            );
        }
        h_flex()
            .flex_row_dir(cx)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .border_b_1()
            .border_color(palette.border)
            .child(inner)
    }

    fn select_filter(&mut self, flt: TaskViewFilter, cx: &mut Context<Self>) {
        self.filter = flt;
        let query = self.search_input.read(cx).value().to_string();
        windows::save_flyout_state(flt, query, cx);
        cx.notify();
    }

    fn step_filter(&mut self, delta: isize, cx: &mut Context<Self>) {
        const ORDER: [TaskViewFilter; 5] = [
            TaskViewFilter::All,
            TaskViewFilter::Active,
            TaskViewFilter::Waiting,
            TaskViewFilter::Completed,
            TaskViewFilter::Stopped,
        ];
        let cur = ORDER.iter().position(|&f| f == self.filter).unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(ORDER.len() as isize) as usize;
        self.select_filter(ORDER[next], cx);
    }

    fn render_row_actions(
        &self,
        task: &TaskItem,
        group_id: SharedString,
        t: &I18n,
        rtl: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let gid = &task.gid;
        let gid_del = gid.clone();
        let name_del = task.name.clone();
        let mut row = h_flex()
            .flex_row_dir(cx)
            .when(!rtl, |el| el.pl(inset::CHIP))
            .when(rtl, |el| el.pr(inset::CHIP))
            .gap(gap::BOUND)
            .flex_shrink_0()
            .opacity(0.0)
            .group_hover(group_id, |s| s.opacity(1.0));

        match task.status {
            TaskStatus::Active { .. }
            | TaskStatus::Checking { .. }
            | TaskStatus::Waiting
            | TaskStatus::Paused
            | TaskStatus::Scheduled { .. } => {
                let op = task.status.primary_toggle_op();
                let gid_tog = gid.clone();
                let name_tog = task.name.clone();
                row = row.child(
                    IconBtn::new(SharedString::from(format!("fly-tog-{gid}")), op.icon())
                        .tooltip(t.t(toggle_label_key(op)))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.toggle_task(gid_tog.clone(), name_tog.clone(), op, window, cx);
                        }))
                        .render(palette),
                );
            }
            TaskStatus::Complete => {
                if let Some(path) = task.primary_path.clone() {
                    let core = self.core.clone();
                    row = row.child(
                        IconBtn::new(
                            SharedString::from(format!("fly-open-{gid}")),
                            IconName::FolderOpen,
                        )
                        .tooltip(t.t("task.show-in-folder"))
                        .on_click(move |_, window, cx| {
                            let p = std::path::PathBuf::from(&path);
                            let missing = core.i18n().t("task.file-not-exist");
                            toast::open_off_thread(
                                move || {
                                    (p.exists() && os_services::open_path(&p).is_ok())
                                        .then_some(())
                                        .ok_or(missing)
                                },
                                |_, _| {},
                                window,
                                cx,
                            );
                        })
                        .render(palette),
                    );
                }
            }
            TaskStatus::Error { .. } | TaskStatus::Removed => {}
        }

        row.child(
            IconBtn::new(
                SharedString::from(format!("fly-del-{gid}")),
                IconName::Trash,
            )
            .danger()
            .tooltip(t.t("task.delete-task"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.remove_task(gid_del.clone(), name_del.clone(), window, cx);
            }))
            .render(palette),
        )
    }

    fn render_task_row(
        &self,
        task: &TaskItem,
        t: &I18n,
        rtl: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let gid = &task.gid;
        let group_id = SharedString::from(format!("fly-row-{gid}"));
        let prog = task.progress();
        let dot_col = task.status.dot_color(&palette);
        let bar_col = task.status.bar_color(&palette);
        let show_dl = matches!(task.status, TaskStatus::Active { .. }) && task.download_speed > 0;
        let show_ul = (task.is_bt || task.protocol == TaskProtocol::Ed2k) && task.upload_speed > 0;
        let name_tip = SharedString::from(task.name.clone());
        let pct = format_progress_percent(task.total_length, task.shown_length());

        h_flex()
            .flex_row_dir(cx)
            .id(SharedString::from(format!("fly-item-{gid}")))
            .group(group_id.clone())
            .w_full()
            .px(inset::CONTROL)
            .py(inset::CONTROL)
            .rounded(px(6.))
            .hover(|s| s.bg(palette.surface_1))
            .items_center()
            .gap(gap::PEER)
            .child(
                h_flex()
                    .w(px(28.))
                    .h(px(28.))
                    .rounded_full()
                    .bg(dot_col.opacity(0.14))
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(
                        Icon::new(flyout_kind_icon(task))
                            .size(px(15.))
                            .text_color(dot_col),
                    ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        h_flex()
                            .flex_row_dir(cx)
                            .justify_between()
                            .gap(gap::PEER)
                            .child(
                                div()
                                    .id(SharedString::from(format!("fly-name-{gid}")))
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(sp(12.))
                                    .font_medium()
                                    .text_color(palette.text_1)
                                    .tooltip(move |w, cx| {
                                        Tooltip::new(name_tip.clone()).build(w, cx)
                                    })
                                    .tooltip_show_delay(Duration::from_millis(300))
                                    .child(task.name.replace(['\r', '\n'], " ")),
                            )
                            .child(
                                div()
                                    .text_size(sp(11.))
                                    .font_semibold()
                                    .text_color(palette.text_3)
                                    .flex_shrink_0()
                                    .child(pct),
                            ),
                    )
                    .child(progress_bar(prog, bar_col, 4.0, palette, cx))
                    .child(render_row_meta(task, show_dl, show_ul, t, palette, cx)),
            )
            .child(self.render_row_actions(task, group_id, t, rtl, palette, cx))
            .test_support()
    }

    fn render_footer(
        &self,
        t: &I18n,
        rtl: bool,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let add_open = matches!(self.quick_add, QuickAddState::Open { .. });
        h_flex()
            .flex_row_dir(cx)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .border_t_1()
            .border_color(palette.border)
            .bg(palette.surface_1)
            .items_center()
            .justify_between()
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .child(flyout_icon_btn(
                        "flyout-pause",
                        t.t("task.pause-all-task"),
                        IconName::Pause,
                        palette,
                        FlyoutBtnTone::Neutral,
                        rtl,
                        cx.listener(|this, _, window, cx| {
                            this.pause_or_resume_all(true, window, cx);
                        }),
                    ))
                    .child(flyout_icon_btn(
                        "flyout-resume",
                        t.t("task.resume-all-task"),
                        IconName::Play,
                        palette,
                        FlyoutBtnTone::Neutral,
                        rtl,
                        cx.listener(|this, _, window, cx| {
                            this.pause_or_resume_all(false, window, cx);
                        }),
                    ))
                    .child(flyout_icon_btn(
                        "flyout-toggle-add",
                        t.t("task.new-task"),
                        IconName::Plus,
                        palette,
                        if add_open {
                            FlyoutBtnTone::Active
                        } else {
                            FlyoutBtnTone::Neutral
                        },
                        rtl,
                        cx.listener(|this, _, window, cx| {
                            this.toggle_add_bar(window, cx);
                        }),
                    )),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .gap(gap::BOUND)
                    .child(flyout_icon_btn(
                        "flyout-open-main",
                        t.t("app.show"),
                        IconName::ExternalLink,
                        palette,
                        FlyoutBtnTone::Neutral,
                        rtl,
                        |_, _, cx| {
                            send_shell(cx, ShellCommand::HideFlyout);
                            send_shell(cx, ShellCommand::ShowMain);
                        },
                    ))
                    .child(flyout_icon_btn(
                        "flyout-settings",
                        t.t("app.preferences"),
                        IconName::Settings,
                        palette,
                        FlyoutBtnTone::Neutral,
                        rtl,
                        |_, _, cx| {
                            send_shell(cx, ShellCommand::HideFlyout);
                            send_shell(cx, ShellCommand::ShowMain);
                            send_shell(cx, ShellCommand::NavigatePreferences);
                        },
                    ))
                    .child(flyout_icon_btn(
                        "flyout-quit",
                        t.t("app.quit"),
                        IconName::Power,
                        palette,
                        FlyoutBtnTone::Danger,
                        rtl,
                        |_, _, cx| {
                            send_shell(cx, ShellCommand::HideFlyout);
                            send_shell(cx, ShellCommand::ConfirmQuit);
                        },
                    )),
            )
    }

    fn render_quick_add(
        &self,
        t: &I18n,
        palette: RisukoPalette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let is_open = matches!(self.quick_add, QuickAddState::Open { .. });
        let sample = inline_presence("flyout-quick-add", is_open, 120, 100, window, cx);
        if !sample.should_render() {
            return None;
        }
        let busy = self.quick_add_req.is_some();
        let err = match &self.quick_add {
            QuickAddState::Open { error } => error.clone(),
            QuickAddState::Closed => None,
        };
        let has_err = err.is_some();
        let p = sample.progress.clamp(0.0, 1.0);
        Some(
            v_flex()
                .relative()
                .top(px((1.0 - p) * 3.0))
                .opacity(p)
                .px(inset::WELL)
                .py(inset::CONTROL)
                .gap(gap::BOUND)
                .border_t_1()
                .border_color(palette.border)
                .bg(palette.surface_1)
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::PEER)
                        .child(
                            div()
                                .flex_1()
                                .on_action(cx.listener(|this, ev: &InputEnter, window, cx| {
                                    if !ev.secondary
                                        && !ev.shift
                                        && !this.quick_url.read(cx).is_composing()
                                    {
                                        cx.stop_propagation();
                                        this.submit_quick_add(window, cx);
                                    }
                                }))
                                .child(
                                    gpui_kit::Styled::h(
                                        control_input(&self.quick_url, palette, cx),
                                        px(30.),
                                    )
                                    .disabled(busy || !is_open)
                                    .aria_label(t.t("app.add-task"))
                                    .px(inset::CONTROL)
                                    .text_size(sp(12.5))
                                    .when(has_err, |el| {
                                        el.focus_bordered(false).border_color(palette.danger)
                                    }),
                                ),
                        )
                        .child(
                            UiBtn::new("flyout-add-submit", t.t("app.add-task"))
                                .primary()
                                .size(BtnSize::Sm)
                                .height_px(30.)
                                .disabled(
                                    busy || !is_open
                                        || self.quick_url.read(cx).value().trim().is_empty(),
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_quick_add(window, cx);
                                }))
                                .render(palette, cx),
                        ),
                )
                .when_some(err, |bar, msg| {
                    bar.child(
                        div()
                            .text_size(sp(11.))
                            .text_color(palette.danger)
                            .child(paragraph(msg)),
                    )
                }),
        )
    }
}

impl Render for FlyoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        sync_window_rem_size(window, cx);
        let palette = RisukoPalette::current(cx);
        let font_family = Theme::global(cx).font_family.clone();
        let t = self.core.i18n();
        let rtl = t.is_rtl();
        let search_q = self.search_input.read(cx).value().to_string();
        let (shown, opacity) = swap_content(
            "fly-list",
            self.filter,
            |entering| presence_timing(entering, 120, 100),
            window,
            cx,
        );
        if shown != self.displayed_filter {
            self.displayed_filter = shown;
            self.tasks.clear();
            self.rows_scroll = UniformListScrollHandle::new();
            self.refresh(window, cx);
        }

        let list = self.render_task_list(&search_q, &t, rtl, palette, cx);

        let quick_add = self.render_quick_add(&t, palette, window, cx);
        let tab_total = filter_count(&self.counts, self.filter);
        let root = v_flex()
            .id("flyout-root")
            .font_family(font_family)
            .font_features(tabular_nums())
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                this.handle_key_down(ev, window, cx);
            }))
            .size_full()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border_strong)
            .rounded(px(8.))
            .overflow_hidden()
            .child(render_top_bar(
                &t,
                self.filter,
                tab_total,
                self.dl_speed,
                self.ul_speed,
                palette,
                cx,
            ))
            .child(self.render_tabs(&t, rtl, palette, window, cx))
            .child(render_search_box(&self.search_input, palette, window, cx))
            .child(
                v_flex()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .opacity(opacity)
                    .when(shown == self.filter, |el| el.top(px(4. * (1. - opacity))))
                    .child(list)
                    .when(shown != self.filter, |el| {
                        el.child(div().absolute().inset_0().occlude())
                    }),
            )
            .when_some(quick_add, |col, bar| col.child(bar))
            .child(self.render_footer(&t, rtl, palette, cx));

        mo_enter(root, "flyout-root-enter", EnterPreset::FlyoutIn, cx)
    }
}

impl FlyoutView {
    fn handle_key_down(&mut self, ev: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let in_input = self.search_input.focus_handle(cx).is_focused(window)
            || self.quick_url.focus_handle(cx).is_focused(window);
        let key = ev.keystroke.key.as_str();
        if key.eq_ignore_ascii_case("escape") && !input_is_composing(window, cx) {
            if matches!(self.quick_add, QuickAddState::Open { .. })
                && self.quick_url.focus_handle(cx).is_focused(window)
            {
                self.close_quick_add(window, cx);
            } else {
                send_shell(cx, ShellCommand::HideFlyout);
            }
            cx.stop_propagation();
            return;
        }
        if in_input {
            return;
        }
        let rtl = self.core.i18n().is_rtl();
        let next_step = if rtl { -1 } else { 1 };
        if key.eq_ignore_ascii_case("right") {
            self.step_filter(next_step, cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("left") {
            self.step_filter(-next_step, cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("down") {
            self.step_filter(1, cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("up") {
            self.step_filter(-1, cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("home") {
            self.select_filter(TaskViewFilter::All, cx);
            cx.stop_propagation();
        } else if key.eq_ignore_ascii_case("end") {
            self.select_filter(TaskViewFilter::Stopped, cx);
            cx.stop_propagation();
        }
    }
}

fn send_shell(cx: &gpui_kit::App, cmd: ShellCommand) {
    if let Some(bus) = cx.try_global::<ShellBus>() {
        bus.send(cmd);
    }
}

fn flyout_kind_icon(task: &TaskItem) -> IconName {
    if task.protocol == TaskProtocol::Magnet {
        return IconName::Magnet;
    }
    if task.is_bt {
        return IconName::Archive;
    }
    let lower = task.name.to_ascii_lowercase();
    if [
        ".mp4", ".mkv", ".webm", ".avi", ".mov", ".flv", ".m3u8", ".ts",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
    {
        return IconName::Video;
    }
    if [".zip", ".7z", ".rar", ".tar", ".gz", ".xz", ".bz2", ".iso"]
        .iter()
        .any(|ext| lower.ends_with(ext))
    {
        return IconName::Archive;
    }
    IconName::File
}

fn filter_count(counts: &TaskCounts, filter: TaskViewFilter) -> usize {
    match filter {
        TaskViewFilter::All => counts.all,
        TaskViewFilter::Active => counts.active,
        TaskViewFilter::Waiting => counts.waiting,
        TaskViewFilter::Completed => counts.completed,
        TaskViewFilter::Stopped => counts.stopped,
        TaskViewFilter::Scheduled => counts.scheduled,
    }
}

fn toggle_label_key(op: TaskToggleOp) -> &'static str {
    match op {
        TaskToggleOp::StopSeeding => "task.stop-seeding",
        TaskToggleOp::Pause => "task.pause-task",
        TaskToggleOp::StartNow => "task.start-now",
        TaskToggleOp::Resume => "task.resume-task",
        TaskToggleOp::Restart => "task.restart",
    }
}

fn render_row_meta(
    task: &TaskItem,
    show_dl: bool,
    show_ul: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &gpui_kit::App,
) -> Div {
    let dl_txt = ltr_value(
        t.locale(),
        &format!("{}/s", bytes_to_size(task.download_speed)),
    );
    let ul_txt = ltr_value(
        t.locale(),
        &format!("{}/s", bytes_to_size(task.upload_speed)),
    );
    let checking = matches!(task.status, TaskStatus::Checking { .. });
    let size_txt = if checking {
        t.t("task.checking-files")
    } else if task.total_length > 0 {
        let (done, total) = (task.completed_length, task.total_length);
        let sizes = format!("{} / {}", bytes_to_size(done), bytes_to_size(total));
        ltr_value(t.locale(), &sizes)
    } else {
        ltr_value(t.locale(), &bytes_to_size(task.completed_length))
    };
    h_flex()
        .flex_row_dir(cx)
        .justify_between()
        .gap(gap::PEER)
        .text_size(sp(10.5))
        .text_color(palette.text_3)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .when(show_dl, |r| {
                    r.child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::BOUND)
                            .text_color(palette.primary)
                            .child(Icon::new(IconName::ArrowDown).size(px(10.)))
                            .child(dl_txt),
                    )
                })
                .when(show_ul, |r| {
                    r.child(
                        h_flex()
                            .flex_row_dir(cx)
                            .items_center()
                            .gap(gap::BOUND)
                            .text_color(palette.success)
                            .child(Icon::new(IconName::ArrowUp).size(px(10.)))
                            .child(ul_txt),
                    )
                }),
        )
        .child(
            div()
                .when(checking, |el| el.text_color(palette.text_2))
                .child(size_txt),
        )
}

fn starts_with_uri_scheme(s: &str) -> bool {
    const SCHEMES: &[&str] = &[
        "ed2k://",
        "slsk://",
        "http://",
        "https://",
        "ftp://",
        "ftps://",
        "sftp://",
        "magnet:",
        "thunder://",
        "qqdl://",
        "flashget://",
        "adc://",
        "adcs://",
        "dchub://",
        "nmdc://",
        "gnutella:",
        "gnet:",
        "g2:",
        "nzb://",
        "risuko://",
    ];
    SCHEMES.iter().any(|scheme| {
        s.get(..scheme.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(scheme))
    })
}

fn next_uri_boundary(line: &str) -> usize {
    let mut prev_ws = false;
    for (idx, ch) in line.char_indices() {
        if ch.is_whitespace() {
            prev_ws = true;
        } else if prev_ws {
            if starts_with_uri_scheme(&line[idx..]) {
                return idx;
            }
            prev_ws = false;
        }
    }
    line.len()
}

fn is_complete_ed2k_record(candidate: &str) -> bool {
    let Some(body) = candidate
        .get(..13)
        .is_some_and(|p| p.eq_ignore_ascii_case("ed2k://|file|"))
        .then(|| candidate[13..].strip_suffix("|/"))
        .flatten()
    else {
        return false;
    };
    let mut parts = body.split('|');
    let (Some(_name), Some(size), Some(hash)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    size.parse::<u64>().is_ok() && hash.len() == 32 && hash.chars().all(|c| c.is_ascii_hexdigit())
}

fn consume_ed2k_sources(line: &str, mut end: usize, limit: usize) -> usize {
    while line[end..limit]
        .get(..9)
        .is_some_and(|p| p.eq_ignore_ascii_case("|sources,"))
    {
        let tail = &line[end + 9..limit];
        let seg_end = tail.find(char::is_whitespace).unwrap_or(tail.len());
        end += 9 + tail[..seg_end].find("|/").map_or(seg_end, |idx| idx + 2);
    }
    end
}

fn ed2k_token_len(rest: &str) -> usize {
    let line_end = rest.find(['\r', '\n']).unwrap_or(rest.len());
    let line = &rest[..line_end];
    if let Some(first_end) = line.find("|/") {
        if is_complete_ed2k_record(&line[..first_end + 2]) {
            return consume_ed2k_sources(line, first_end + 2, line.len());
        }
    }
    let limit = next_uri_boundary(line);
    match line[..limit].find("|/") {
        Some(first_end) => consume_ed2k_sources(line, first_end + 2, limit),
        None => limit,
    }
}

fn split_quick_add_uris(raw: &str) -> Vec<String> {
    let mut uris = Vec::new();
    let mut rest = raw.trim_start();
    while !rest.is_empty() {
        let len = if rest
            .get(..7)
            .is_some_and(|p| p.eq_ignore_ascii_case("ed2k://"))
        {
            ed2k_token_len(rest)
        } else {
            rest.find(char::is_whitespace).unwrap_or(rest.len())
        };
        let token = rest[..len].trim();
        if !token.is_empty() {
            uris.push(token.to_owned());
        }
        rest = rest[len..].trim_start();
    }
    uris
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlyoutBtnTone {
    Neutral,
    Active,
    Danger,
}

fn render_top_bar(
    t: &I18n,
    filter: TaskViewFilter,
    count: usize,
    dl_speed: u64,
    ul_speed: u64,
    palette: RisukoPalette,
    cx: &gpui_kit::App,
) -> Div {
    let dl_tip = SharedString::from(t.t("task.task-download-speed"));
    let ul_tip = SharedString::from(t.t("task.task-upload-speed"));
    let dl_txt = ltr_value(t.locale(), &format!("{}/s", bytes_to_size(dl_speed)));
    let ul_txt = ltr_value(t.locale(), &format!("{}/s", bytes_to_size(ul_speed)));
    h_flex()
        .flex_row_dir(cx)
        .window_control_area(WindowControlArea::Drag)
        .px(inset::WELL)
        .py(inset::WELL)
        .border_b_1()
        .border_color(palette.border)
        .justify_between()
        .items_center()
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::PEER)
                .child(
                    div()
                        .text_size(sp(13.))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(t.t(filter_title_key(filter))),
                )
                .when(count > 0, |row| {
                    row.child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(palette.text_3)
                            .child(count.to_string()),
                    )
                }),
        )
        .child(
            h_flex()
                .id("flyout-speeds")
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::PEER)
                .aria_label(t.t("app.total-transfer-speed"))
                .text_size(sp(11.))
                .text_color(palette.text_2)
                .child(
                    h_flex()
                        .id("flyout-dl-speed")
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::BOUND)
                        .tooltip(move |w, cx| Tooltip::new(dl_tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .child(Icon::new(IconName::ArrowDown).size(px(11.)))
                        .child(dl_txt),
                )
                .child(
                    h_flex()
                        .id("flyout-ul-speed")
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::BOUND)
                        .tooltip(move |w, cx| Tooltip::new(ul_tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .child(Icon::new(IconName::ArrowUp).size(px(11.)))
                        .child(ul_txt),
                ),
        )
}

fn flyout_icon_btn(
    id: &'static str,
    label: String,
    icon: IconName,
    palette: RisukoPalette,
    tone: FlyoutBtnTone,
    rtl: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    let fg = match tone {
        FlyoutBtnTone::Neutral => palette.text_2,
        FlyoutBtnTone::Active => palette.primary,
        FlyoutBtnTone::Danger => palette.danger,
    };
    icon_button(id, label, 30.)
        .cursor_pointer()
        .text_color(fg)
        .when(tone == FlyoutBtnTone::Active, |el| {
            el.bg(palette.primary_soft)
        })
        .on_click(on_click)
        .child(rtl_icon(icon, rtl).size(px(16.)))
}

fn render_search_box(
    input: &Entity<InputState>,
    palette: RisukoPalette,
    window: &Window,
    cx: &gpui_kit::App,
) -> Div {
    div()
        .px(inset::WELL)
        .pt(inset::CONTROL)
        .pb(inset::CHIP)
        .child(
            search_input(input, palette, 30., cx)
                .text_size(sp(12.5))
                .bg(gpui_kit::transparent_black())
                .focus_bordered(false)
                .border_color(if input.focus_handle(cx).is_focused(window) {
                    palette.border_strong
                } else {
                    palette.border
                }),
        )
}

fn render_empty_state(search_q: &str, t: &I18n, palette: RisukoPalette) -> Div {
    v_flex()
        .flex_1()
        .py(inset::EMPTY)
        .items_center()
        .justify_center()
        .gap(gap::GROUP)
        .child(
            Icon::new(IconName::Inbox)
                .size(px(34.))
                .text_color(palette.text_3),
        )
        .child(div().text_size(sp(12.5)).text_color(palette.text_3).child(
            if search_q.trim().is_empty() {
                t.t("app.flyout-empty")
            } else {
                t.t("app.flyout-no-match")
            },
        ))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        point, px, size, AnyWindowHandle, App, AppContext as _, Bounds, Entity, Pixels,
        ScrollDelta, SharedString, TestAppContext, Window, WindowBounds, WindowOptions,
    };
    use risuko_core::RisukoCore;
    use serde_json::json;

    use super::{split_quick_add_uris, FlyoutView, TaskItem, VIRTUAL_ROWS_ABOVE};
    use crate::ui::workspace_view::tests::{lock_engine, open_test_workspace};

    fn settle(cx: &mut TestAppContext, view: &Entity<FlyoutView>) {
        for _ in 0..500 {
            cx.run_until_parked();
            if cx.update(|cx| view.read(cx).refresh_running.is_none()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("the flyout refresh never finished");
    }

    fn open_flyout(
        cx: &mut TestAppContext,
        core: &std::sync::Arc<RisukoCore>,
    ) -> (AnyWindowHandle, Entity<FlyoutView>) {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(0.), px(0.)),
                size(px(396.), px(540.)),
            ))),
            ..Default::default()
        };
        let opened = cx.update(|cx| {
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| FlyoutView::new(core.clone(), window, cx))
            })
            .expect("open flyout")
        });
        settle(cx, &opened.1);
        opened
    }

    fn show_rows(window: &mut Window, view: &Entity<FlyoutView>, count: usize, cx: &mut App) {
        view.update(cx, |v, cx| {
            v.tasks = (1..=count)
                .map(|i| TaskItem::from_value(&json!({ "gid": i.to_string() })))
                .collect();
            cx.notify();
        });
        window.render_frame(cx);
    }

    fn row_top(window: &Window, i: usize) -> Option<Pixels> {
        let row = window.try_find(SharedString::from(format!("fly-item-{i}")));
        row.map(|row| row.bounds().top())
    }

    fn row_tops(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        view: &Entity<FlyoutView>,
        count: usize,
    ) -> (Pixels, Pixels, Pixels) {
        cx.update_window(handle, |_, window, cx| {
            show_rows(window, view, count, cx);
            let first = row_top(window, 1).expect("first row");
            let second = row_top(window, 2).expect("second row");
            assert_eq!(
                row_top(window, count).is_some(),
                count <= VIRTUAL_ROWS_ABOVE,
                "only a long list leaves rows out"
            );
            window.scroll(
                "fly-item-1",
                ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
                cx,
            );
            window.render_frame(cx);
            (first, second, row_top(window, count).expect("last row"))
        })
        .expect("measure rows")
    }

    #[gpui_kit::test]
    fn a_long_list_looks_like_a_short_one_and_builds_only_what_shows(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, core, _, _) = open_test_workspace(cx);
        let (handle, view) = open_flyout(cx, &core);
        let short = row_tops(cx, handle, &view, VIRTUAL_ROWS_ABOVE);
        let (handle, view) = open_flyout(cx, &core);
        let long = row_tops(cx, handle, &view, VIRTUAL_ROWS_ABOVE + 1);
        assert_eq!(short, long);
    }

    #[gpui_kit::test]
    fn a_list_that_passes_the_limit_keeps_its_place(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, core, _, _) = open_test_workspace(cx);
        let (handle, view) = open_flyout(cx, &core);
        cx.update_window(handle, |_, window, cx| {
            show_rows(window, &view, VIRTUAL_ROWS_ABOVE + 1, cx);
            window.scroll(
                "fly-item-1",
                ScrollDelta::Pixels(point(px(0.), px(-800.))),
                cx,
            );
            window.render_frame(cx);
            let shown: Vec<_> = (1..=VIRTUAL_ROWS_ABOVE)
                .filter_map(|i| Some((i, row_top(window, i)?)))
                .collect();
            assert!(!shown.is_empty() && shown.iter().all(|&(i, _)| i > 1));
            for count in [VIRTUAL_ROWS_ABOVE, VIRTUAL_ROWS_ABOVE + 1] {
                show_rows(window, &view, count, cx);
                for &(i, top) in &shown {
                    assert_eq!(row_top(window, i), Some(top), "{count} rows, row {i}");
                }
            }
        })
        .expect("measure rows");
    }

    #[gpui_kit::test]
    fn refreshes_share_one_query_and_always_run_a_trailing_one(cx: &mut TestAppContext) {
        let _engine = lock_engine();
        let (_dir, core, _, _) = open_test_workspace(cx);
        let (handle, view) = open_flyout(cx, &core);
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        let _watch = cx.update(|cx| {
            cx.observe(&view, move |view, cx| {
                log.borrow_mut().push(view.read(cx).refresh_running);
            })
        });
        let refresh = |cx: &mut TestAppContext| {
            cx.update_window(handle, |_, window, cx| {
                view.update(cx, |v, cx| {
                    v.refresh_from_core_event(window, cx);
                    (v.refresh_running, v.refresh_seq)
                })
            })
            .expect("refresh flyout")
        };

        let (running, first) = refresh(cx);
        assert_eq!(running, Some(first));
        let (running, second) = refresh(cx);
        assert_eq!(running, Some(first), "a second query started");

        settle(cx, &view);
        assert!(seen.borrow().contains(&Some(second)), "no trailing query");
    }

    #[test]
    fn quick_add_splits_whitespace_while_preserving_ed2k_spaces() {
        let ed2k = "ed2k://|file|My File Name.zip|12345|0123456789abcdef0123456789abcdef|/";
        let ed2k_sources = "ed2k://|file|My Video.avi|14997504|965c013e991ee246d63d45ea71954c4d|/|sources,202.89.123.6:4662|/";
        let input =
            format!("{ed2k} {ed2k_sources} https://example.com/a.zip\nhttps://example.com/b.iso");
        let parsed = split_quick_add_uris(&input);
        assert_eq!(
            parsed,
            vec![
                ed2k.to_string(),
                ed2k_sources.to_string(),
                "https://example.com/a.zip".to_string(),
                "https://example.com/b.iso".to_string(),
            ]
        );
        let rejoined = parsed.join(" ");
        assert_eq!(split_quick_add_uris(&rejoined), parsed);
        let with_broken_line = format!("ed2k://|file|incomplete\n{ed2k}");
        assert_eq!(
            split_quick_add_uris(&with_broken_line),
            vec!["ed2k://|file|incomplete".to_string(), ed2k.to_string()]
        );
        let space_joined_failed = "ed2k://|file|bad1 ed2k://|file|bad2";
        assert_eq!(
            split_quick_add_uris(space_joined_failed),
            vec![
                "ed2k://|file|bad1".to_string(),
                "ed2k://|file|bad2".to_string(),
            ]
        );
        let scheme_word_in_name =
            "ed2k://|file|Guide magnet: links.zip|123|0123456789abcdef0123456789abcdef|/";
        assert_eq!(
            split_quick_add_uris(&format!("{scheme_word_in_name} https://example.com/c.zip")),
            vec![
                scheme_word_in_name.to_string(),
                "https://example.com/c.zip".to_string(),
            ]
        );
        assert_eq!(
            split_quick_add_uris("ed2k://|file|bad adc://hub.example:411/file"),
            vec![
                "ed2k://|file|bad".to_string(),
                "adc://hub.example:411/file".to_string(),
            ]
        );
    }
}
