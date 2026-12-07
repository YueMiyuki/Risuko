use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Enter as InputEnter, InputEvent, InputState};
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{RisukoCore, TaskCounts, TaskSortBy, TaskViewFilter};
use serde_json::Value;

use crate::shell::{os_services, ShellBus, ShellCommand};

use super::motion::{
    inline_presence, mo_enter, presence_timing, segmented_pill_overlay, smooth_f32, smooth_px,
    swap_content, EnterPreset,
};
use super::theme::RisukoPalette;
use super::{
    control_input, input_is_composing, run_on_core, search_input, status_bar_color,
    status_dot_color, task_gid, task_name, task_primary_path, task_progress, task_status, task_u64,
};

pub struct FlyoutView {
    core: Arc<RisukoCore>,
    focus_handle: FocusHandle,
    was_active: bool,
    filter: TaskViewFilter,
    displayed_filter: TaskViewFilter,
    show_add_bar: bool,
    adding: bool,
    quick_error: Option<String>,
    search_input: Entity<InputState>,
    quick_url: Entity<InputState>,
    tasks: Vec<Value>,
    counts: TaskCounts,
    dl_speed: u64,
    ul_speed: u64,
    hovered_gid: Option<String>,
    poll_running: bool,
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
                } else if matches!(ev, InputEvent::Focus | InputEvent::Blur) {
                    cx.notify();
                }
            },
        );
        let sub_quick = cx.subscribe_in(&quick_url, window, |this, _, ev: &InputEvent, _, cx| {
            if matches!(ev, InputEvent::Change) && this.quick_error.is_some() {
                this.quick_error = None;
                cx.notify();
            }
        });
        let sub_active = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.was_active = true;
            } else if this.was_active {
                this.hovered_gid = None;
                crate::shell::windows::note_flyout_blur(cx);
                if let Some(bus) = cx.try_global::<ShellBus>() {
                    bus.send(ShellCommand::HideFlyout);
                }
            }
        });
        focus_handle.focus(window, cx);
        let mut view = Self {
            core,
            focus_handle,
            was_active: window.is_window_active(),
            filter: TaskViewFilter::All,
            displayed_filter: TaskViewFilter::All,
            show_add_bar: false,
            adding: false,
            quick_error: None,
            search_input,
            quick_url,
            tasks: Vec::new(),
            counts: TaskCounts::default(),
            dl_speed: 0,
            ul_speed: 0,
            hovered_gid: None,
            poll_running: false,
            refresh_seq: 0,
            _subs: vec![sub_search, sub_quick, sub_active],
        };
        view.refresh(window, cx);
        view
    }

    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.refresh_seq = self.refresh_seq.wrapping_add(1);
        let seq = self.refresh_seq;
        let filter = self.displayed_filter;
        let query = self.search_input.read(cx).value().to_string();
        let rx = run_on_core(&self.core, |c| async move {
            c.list_tasks(filter, &query, "", TaskSortBy::Default, false)
                .await
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Ok(snap)) = rx.await {
                let _ = this.update_in(cx, |v, window, cx| {
                    if v.refresh_seq != seq {
                        return;
                    }
                    v.tasks = snap.tasks;
                    if let Some(ref hovered) = v.hovered_gid {
                        if !v.tasks.iter().any(|t| task_gid(t) == hovered.as_str()) {
                            v.hovered_gid = None;
                        }
                    }
                    v.counts = snap.counts;
                    v.dl_speed = snap.download_speed;
                    v.ul_speed = snap.upload_speed;
                    v.ensure_active_poll(window, cx);
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn ensure_active_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.poll_running || (self.counts.active == 0 && self.counts.waiting == 0) {
            return;
        }
        self.poll_running = true;
        cx.spawn_in(window, async move |this, cx| loop {
            cx.background_executor().timer(Duration::from_secs(1)).await;
            let keep_going = this
                .update_in(cx, |v, window, cx| {
                    if v.counts.active > 0 || v.counts.waiting > 0 {
                        v.refresh(window, cx);
                        true
                    } else {
                        v.poll_running = false;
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

    fn close_quick_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_add_bar = false;
        self.quick_error = None;
        self.quick_url
            .update(cx, |s, cx| s.set_value("", window, cx));
        self.focus_handle.focus(window, cx);
        cx.notify();
    }

    fn quick_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.adding || !self.show_add_bar {
            return;
        }
        let raw = self.quick_url.read(cx).value().to_string();
        if raw.trim().is_empty() {
            return;
        }
        self.adding = true;
        self.quick_error = None;
        cx.notify();
        let rx = run_on_core(&self.core, |core| async move {
            let mut errors = Vec::new();
            for uri in raw.split_whitespace() {
                if let Err(e) = core.add_uri(vec![uri.to_owned()], None, None).await {
                    errors.push(e);
                }
            }
            errors
        });
        cx.spawn_in(window, async move |this, cx| {
            let res = rx.await;
            let _ = this.update_in(cx, |v, window, cx| {
                v.adding = false;
                if let Ok(errors) = res {
                    if errors.is_empty() {
                        v.filter = TaskViewFilter::Active;
                        v.close_quick_add(window, cx);
                    } else {
                        v.quick_error = Some(errors.join("; "));
                    }
                    if v.filter == v.displayed_filter {
                        v.refresh(window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

fn flyout_tab_title_key(filter: TaskViewFilter) -> &'static str {
    match filter {
        TaskViewFilter::All => "task.all",
        TaskViewFilter::Active => "task.active",
        TaskViewFilter::Waiting => "task.waiting",
        TaskViewFilter::Completed => "task.completed",
        TaskViewFilter::Stopped => "task.stopped",
        TaskViewFilter::Scheduled => "task.scheduled",
    }
}

impl Render for FlyoutView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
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
            self.refresh(window, cx);
        }

        let tabs: &[(TaskViewFilter, &str, IconName, usize)] = &[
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
        let mut tab_inner = h_flex()
            .relative()
            .w_full()
            .h(px(28.))
            .child(segmented_pill_overlay(
                "flyout-tab-pill",
                active_idx,
                tabs.len(),
                rtl,
                palette.primary_soft,
                px(6.),
                window,
                cx,
            ));
        for &(flt, id, icon, count) in tabs {
            let active = self.filter == flt;
            tab_inner = tab_inner.child(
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
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.filter = flt;
                        cx.notify();
                    }))
                    .child(Icon::new(icon).size(px(13.)).text_color(if active {
                        palette.primary
                    } else {
                        palette.text_3
                    }))
                    .when(count > 0, |r| {
                        r.child(
                            div()
                                .text_size(px(10.5))
                                .text_color(if active {
                                    palette.primary
                                } else {
                                    palette.text_3
                                })
                                .child(count.to_string()),
                        )
                    }),
            );
        }
        let tab_bar = h_flex()
            .px(px(10.))
            .py(px(6.))
            .border_b_1()
            .border_color(palette.border)
            .child(tab_inner);
        let add_bar_sample =
            inline_presence("flyout-quick-add", self.show_add_bar, 120, 100, window, cx);

        let mut list = v_flex()
            .id("flyout-tasks")
            .flex_1()
            .overflow_y_scroll()
            .px(px(10.))
            .py(px(6.))
            .gap(px(4.));

        if self.tasks.is_empty() {
            list = list.child(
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
                    )),
            );
        } else {
            for task in self.tasks.iter().take(24) {
                let gid = task_gid(task).to_string();
                let gid_h = gid.clone();
                let gid_p = gid.clone();
                let gid_d = gid.clone();
                let st = task_status(task).to_string();
                let st_p = st.clone();
                let prog = task_progress(task);
                let dl = task_u64(task, "downloadSpeed");
                let done = task_u64(task, "completedLength");
                let total = task_u64(task, "totalLength");
                let dot_col = status_dot_color(task, &palette);
                let bar_col = status_bar_color(task, &palette);
                let path_opt = task_primary_path(task);
                let is_hovered = self.hovered_gid.as_deref() == Some(gid.as_str());
                let btn_count = if path_opt.is_some() { 3.0 } else { 2.0 };
                let actions_target_w = 8.0 + btn_count * 26.0 + (btn_count - 1.0) * 2.0;
                let act_w = smooth_px(
                    SharedString::from(format!("fly-act-w-{gid}")),
                    px(if is_hovered { actions_target_w } else { 0.0 }),
                    140,
                    window,
                    cx,
                );
                let act_op = smooth_f32(
                    SharedString::from(format!("fly-act-op-{gid}")),
                    if is_hovered { 1.0 } else { 0.0 },
                    120,
                    window,
                    cx,
                );

                let status_icon = match st.as_str() {
                    "active" => IconName::ArrowDown,
                    "complete" => IconName::CircleCheck,
                    "error" => IconName::CircleAlert,
                    _ => IconName::Pause,
                };

                list = list.child(
                    h_flex()
                        .id(SharedString::from(format!("fly-item-{gid}")))
                        .w_full()
                        .px(px(8.))
                        .py(px(7.))
                        .rounded(px(6.))
                        .when(is_hovered, |el| el.bg(palette.surface_1))
                        .hover(|s| s.bg(palette.surface_1))
                        .on_hover(cx.listener(move |this, &hovered, _, cx| {
                            if hovered {
                                if this.hovered_gid.as_deref() != Some(gid_h.as_str()) {
                                    this.hovered_gid = Some(gid_h.clone());
                                    cx.notify();
                                }
                            } else if this.hovered_gid.as_deref() == Some(gid_h.as_str()) {
                                this.hovered_gid = None;
                                cx.notify();
                            }
                        }))
                        .items_center()
                        .child(
                            h_flex()
                                .w(px(26.))
                                .h(px(26.))
                                .when(!rtl, |el| el.mr(px(8.)))
                                .when(rtl, |el| el.ml(px(8.)))
                                .rounded_full()
                                .bg(dot_col.opacity(0.14))
                                .items_center()
                                .justify_center()
                                .flex_shrink_0()
                                .child(Icon::new(status_icon).size(px(13.)).text_color(dot_col)),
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
                                                .child(task_name(task)),
                                        )
                                        .child(
                                            div()
                                                .text_size(px(11.))
                                                .text_color(palette.text_3)
                                                .flex_shrink_0()
                                                .child(format!("{:.0}%", prog * 100.0)),
                                        ),
                                )
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(4.))
                                        .rounded_full()
                                        .bg(palette.surface_2)
                                        .overflow_hidden()
                                        .child(
                                            div().h_full().w(gpui_kit::relative(prog)).bg(bar_col),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_size(px(10.5))
                                        .text_color(palette.text_3)
                                        .child(format!(
                                            "{} / {}",
                                            bytes_to_size(done),
                                            bytes_to_size(total)
                                        ))
                                        .when(dl > 0, |r| {
                                            r.child(
                                                div()
                                                    .text_color(palette.primary)
                                                    .child(format!("↓ {}/s", bytes_to_size(dl))),
                                            )
                                        }),
                                ),
                        )
                        .child(
                            div()
                                .w(act_w)
                                .overflow_hidden()
                                .flex_shrink_0()
                                .opacity(act_op)
                                .child(
                                    h_flex()
                                        .when(!rtl, |el| el.pl(px(8.)))
                                        .when(rtl, |el| el.pr(px(8.)))
                                        .gap(px(2.))
                                        .child(
                                            h_flex()
                                                .id(SharedString::from(format!("fly-tog-{gid}")))
                                                .w(px(26.))
                                                .h(px(26.))
                                                .rounded(px(6.))
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .text_color(palette.text_2)
                                                .hover(|s| {
                                                    s.bg(palette.surface_2)
                                                        .text_color(palette.text_1)
                                                })
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let g = gid_p.clone();
                                                        let s_cur = st_p.clone();
                                                        let rx = run_on_core(
                                                            &this.core,
                                                            |c| async move {
                                                                match s_cur.as_str() {
                                                                    "active" => {
                                                                        c.pause_task(&g).await
                                                                    }
                                                                    "scheduled" => c
                                                                        .start_task_now(&g)
                                                                        .await
                                                                        .map(|_| String::new()),
                                                                    "complete" | "removed"
                                                                    | "error" => {
                                                                        c.restart_task(&g).await
                                                                    }
                                                                    _ => c.unpause_task(&g).await,
                                                                }
                                                            },
                                                        );
                                                        cx.spawn_in(
                                                            window,
                                                            async move |ent, cx| {
                                                                let _ = rx.await;
                                                                let _ = ent
                                                                    .update_in(cx, |v, w, cx| {
                                                                        v.refresh(w, cx)
                                                                    });
                                                            },
                                                        )
                                                        .detach();
                                                    },
                                                ))
                                                .child(
                                                    Icon::new(match st.as_str() {
                                                        "active" => IconName::Pause,
                                                        "complete" | "removed" | "error" => {
                                                            IconName::RotateCcw
                                                        }
                                                        _ => IconName::Play,
                                                    })
                                                    .size(px(13.)),
                                                ),
                                        )
                                        .when_some(path_opt, |r, p| {
                                            r.child(
                                                h_flex()
                                                    .id(SharedString::from(format!(
                                                        "fly-dir-{gid}"
                                                    )))
                                                    .w(px(26.))
                                                    .h(px(26.))
                                                    .rounded(px(6.))
                                                    .items_center()
                                                    .justify_center()
                                                    .cursor_pointer()
                                                    .text_color(palette.text_2)
                                                    .hover(|s| {
                                                        s.bg(palette.surface_2)
                                                            .text_color(palette.text_1)
                                                    })
                                                    .on_click(move |_, _, _| {
                                                        let _ = os_services::reveal_in_folder(
                                                            Path::new(&p),
                                                        );
                                                    })
                                                    .child(
                                                        Icon::new(IconName::Folder).size(px(13.)),
                                                    ),
                                            )
                                        })
                                        .child(
                                            h_flex()
                                                .id(SharedString::from(format!("fly-del-{gid}")))
                                                .w(px(26.))
                                                .h(px(26.))
                                                .rounded(px(6.))
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .text_color(palette.text_2)
                                                .hover(|s| {
                                                    s.bg(palette.surface_2)
                                                        .text_color(palette.danger)
                                                })
                                                .on_click(cx.listener(
                                                    move |this, _, window, cx| {
                                                        let g = gid_d.clone();
                                                        let rx = run_on_core(
                                                            &this.core,
                                                            |c| async move {
                                                                c.remove_task(&g, false).await
                                                            },
                                                        );
                                                        cx.spawn_in(
                                                            window,
                                                            async move |ent, cx| {
                                                                let _ = rx.await;
                                                                let _ = ent
                                                                    .update_in(cx, |v, w, cx| {
                                                                        v.refresh(w, cx)
                                                                    });
                                                            },
                                                        )
                                                        .detach();
                                                    },
                                                ))
                                                .child(Icon::new(IconName::Trash).size(px(13.))),
                                        ),
                                ),
                        ),
                );
            }
        }

        mo_enter(
            v_flex()
                .id("flyout-root")
                .track_focus(&self.focus_handle)
                .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                    if ev.keystroke.key.eq_ignore_ascii_case("escape")
                        && !input_is_composing(window, cx)
                    {
                        if this.show_add_bar && this.quick_url.focus_handle(cx).is_focused(window) {
                            this.close_quick_add(window, cx);
                        } else if let Some(bus) = cx.try_global::<ShellBus>() {
                            bus.send(ShellCommand::HideFlyout);
                        }
                        cx.stop_propagation();
                    }
                }))
                .size_full()
                .bg(palette.bg)
                .border_1()
                .border_color(palette.border_strong)
                .rounded(px(8.))
                .overflow_hidden()
                .child(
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
                                        .child(t.t(flyout_tab_title_key(self.filter))),
                                )
                                .child(
                                    div()
                                        .text_size(px(11.5))
                                        .text_color(palette.text_3)
                                        .child(self.tasks.len().to_string()),
                                ),
                        )
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(palette.text_2)
                                .child(format!(
                                    "↓ {}/s  ↑ {}/s",
                                    bytes_to_size(self.dl_speed),
                                    bytes_to_size(self.ul_speed)
                                )),
                        ),
                )
                .child(tab_bar)
                .child(
                    div().px(px(10.)).pt(px(8.)).pb(px(4.)).child(
                        search_input(&self.search_input, palette, 30.)
                            .text_size(px(12.5))
                            .bg(gpui_kit::transparent_black())
                            .focus_bordered(false)
                            .border_color(
                                if self.search_input.focus_handle(cx).is_focused(window) {
                                    palette.border_strong
                                } else {
                                    palette.border
                                },
                            ),
                    ),
                )
                .when(add_bar_sample.should_render(), |col| {
                    let p = add_bar_sample.progress.clamp(0.0, 1.0);
                    col.child(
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
                                            .on_action(cx.listener(
                                                |this, ev: &InputEnter, window, cx| {
                                                    if !ev.secondary
                                                        && !ev.shift
                                                        && !this.quick_url.read(cx).is_composing()
                                                    {
                                                        cx.stop_propagation();
                                                        this.quick_add(window, cx);
                                                    }
                                                },
                                            ))
                                            .child(
                                                gpui_kit::Styled::h(
                                                    control_input(&self.quick_url, palette),
                                                    px(30.),
                                                )
                                                .disabled(self.adding || !self.show_add_bar)
                                                .aria_label(t.t("app.add-task"))
                                                .px(px(9.))
                                                .text_size(px(12.5))
                                                .when(self.quick_error.is_some(), |el| {
                                                    el.focus_bordered(false)
                                                        .border_color(palette.danger)
                                                }),
                                            ),
                                    )
                                    .child(
                                        super::icon_button(
                                            "flyout-add-submit",
                                            t.t("app.add-task"),
                                            30.,
                                        )
                                        .disabled(self.adding || !self.show_add_bar)
                                        .bg(palette.primary)
                                        .text_color(gpui_kit::white())
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.quick_add(window, cx);
                                        }))
                                        .child(Icon::new(IconName::Plus).size(px(14.))),
                                    ),
                            )
                            .when_some(self.quick_error.clone(), |bar, err| {
                                bar.child(
                                    div()
                                        .text_size(px(11.))
                                        .text_color(palette.danger)
                                        .child(err),
                                )
                            }),
                    )
                })
                .child(
                    v_flex()
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .opacity(opacity)
                        .when(shown == self.filter, |el| el.top(px(4. * (1. - opacity))))
                        .child(list)
                        .when(shown != self.filter, |el| {
                            el.child(div().absolute().inset_0().occlude())
                        }),
                )
                .child(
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
                                .child(flyout_icon_btn(
                                    "flyout-pause",
                                    t.t("task.pause-all-task"),
                                    IconName::Pause,
                                    palette,
                                    false,
                                    cx.listener(|this, _, window, cx| {
                                        let rx = run_on_core(&this.core, |c| async move {
                                            let _ = c.pause_all().await;
                                        });
                                        cx.spawn_in(window, async move |ent, cx| {
                                            let _ = rx.await;
                                            let _ = ent.update_in(cx, |v, w, cx| v.refresh(w, cx));
                                        })
                                        .detach();
                                    }),
                                ))
                                .child(flyout_icon_btn(
                                    "flyout-resume",
                                    t.t("task.resume-all-task"),
                                    IconName::Play,
                                    palette,
                                    false,
                                    cx.listener(|this, _, window, cx| {
                                        let rx = run_on_core(&this.core, |c| async move {
                                            let _ = c.unpause_all().await;
                                        });
                                        cx.spawn_in(window, async move |ent, cx| {
                                            let _ = rx.await;
                                            let _ = ent.update_in(cx, |v, w, cx| v.refresh(w, cx));
                                        })
                                        .detach();
                                    }),
                                ))
                                .child(flyout_icon_btn(
                                    "flyout-toggle-add",
                                    t.t("task.new-task"),
                                    IconName::Plus,
                                    palette,
                                    false,
                                    cx.listener(|this, _, window, cx| {
                                        this.show_add_bar = !this.show_add_bar;
                                        if this.show_add_bar {
                                            this.quick_url.focus_handle(cx).focus(window, cx);
                                        } else {
                                            this.focus_handle.focus(window, cx);
                                        }
                                        this.quick_error = None;
                                        cx.notify();
                                    }),
                                )),
                        )
                        .child(
                            h_flex()
                                .gap(px(4.))
                                .child(flyout_icon_btn(
                                    "flyout-open-main",
                                    t.t("app.show"),
                                    IconName::ExternalLink,
                                    palette,
                                    false,
                                    |_, _, cx| {
                                        if let Some(bus) = cx.try_global::<ShellBus>() {
                                            bus.send(ShellCommand::HideFlyout);
                                            bus.send(ShellCommand::ShowMain);
                                        }
                                    },
                                ))
                                .child(flyout_icon_btn(
                                    "flyout-settings",
                                    t.t("app.preferences"),
                                    IconName::Settings,
                                    palette,
                                    false,
                                    |_, _, cx| {
                                        if let Some(bus) = cx.try_global::<ShellBus>() {
                                            bus.send(ShellCommand::HideFlyout);
                                            bus.send(ShellCommand::ShowMain);
                                            bus.send(ShellCommand::NavigatePreferences);
                                        }
                                    },
                                ))
                                .child(flyout_icon_btn(
                                    "flyout-quit",
                                    t.t("app.quit"),
                                    IconName::Power,
                                    palette,
                                    true,
                                    |_, _, cx| {
                                        if let Some(bus) = cx.try_global::<ShellBus>() {
                                            bus.send(ShellCommand::HideFlyout);
                                            bus.send(ShellCommand::ConfirmQuit);
                                        }
                                    },
                                )),
                        ),
                ),
            "flyout-root-enter",
            EnterPreset::PromptIn,
            cx,
        )
    }
}

fn flyout_icon_btn(
    id: &'static str,
    label: String,
    icon: IconName,
    palette: RisukoPalette,
    danger: bool,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut gpui_kit::App) + 'static,
) -> impl IntoElement {
    super::icon_button(id, label, 28.)
        .cursor_pointer()
        .text_color(if danger {
            palette.danger
        } else {
            palette.text_2
        })
        .on_click(on_click)
        .child(Icon::new(icon).size(px(14.)))
}
