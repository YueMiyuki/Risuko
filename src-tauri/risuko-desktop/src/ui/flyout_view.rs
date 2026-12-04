use std::sync::Arc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::{
    div, px, AppContext as _, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{RisukoCore, TaskSortBy, TaskViewFilter};
use serde_json::Value;

use crate::shell::{ShellBus, ShellCommand};

use super::theme::RisukoPalette;
use super::{run_on_core, spawn_on_core, task_name, task_progress, task_u64};

pub struct FlyoutView {
    core: Arc<RisukoCore>,
    quick_url: Entity<InputState>,
    tasks: Vec<Value>,
    dl_speed: u64,
    ul_speed: u64,
}

impl FlyoutView {
    pub fn new(core: Arc<RisukoCore>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let quick_url =
            cx.new(|cx| InputState::new(window, cx).placeholder("Paste URL to download..."));
        let mut view = Self {
            core,
            quick_url,
            tasks: Vec::new(),
            dl_speed: 0,
            ul_speed: 0,
        };
        view.start_poll(window, cx);
        view
    }

    fn start_poll(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let core = self.core.clone();
        cx.spawn_in(window, async move |this, cx| loop {
            let rx = run_on_core(&core, |c| async move {
                c.list_tasks(TaskViewFilter::Active, "", "", TaskSortBy::Default, false)
                    .await
            });
            if let Ok(Ok(snap)) = rx.await {
                let alive = this
                    .update(cx, |v, cx| {
                        v.tasks = snap.tasks;
                        v.dl_speed = snap.download_speed;
                        v.ul_speed = snap.upload_speed;
                        cx.notify();
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
            cx.background_executor().timer(Duration::from_secs(1)).await;
        })
        .detach();
    }

    fn quick_add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let raw = self.quick_url.read(cx).value().to_string();
        if raw.trim().is_empty() {
            return;
        }
        let uri = raw.trim().to_string();
        self.quick_url
            .update(cx, |s, cx| s.set_value("", window, cx));
        spawn_on_core(&self.core, |core| async move {
            let _ = core.add_uri(vec![uri], None, None).await;
        });
    }
}

impl Render for FlyoutView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();

        let mut list = v_flex()
            .id("flyout-tasks")
            .flex_1()
            .overflow_y_scroll()
            .gap_2();
        if self.tasks.is_empty() {
            list = list.child(
                div()
                    .py_8()
                    .text_center()
                    .text_xs()
                    .text_color(palette.text_2)
                    .child(t.t("task.no-task")),
            );
        } else {
            for task in self.tasks.iter().take(12) {
                let prog = task_progress(task);
                let spd = task_u64(task, "downloadSpeed");
                list = list.child(
                    v_flex()
                        .p_2()
                        .rounded_md()
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .gap_1()
                        .child(
                            h_flex()
                                .justify_between()
                                .text_xs()
                                .child(
                                    div()
                                        .flex_1()
                                        .overflow_hidden()
                                        .font_medium()
                                        .text_color(palette.text_1)
                                        .child(task_name(task)),
                                )
                                .child(
                                    div()
                                        .text_color(palette.primary)
                                        .child(format!("{}/s", bytes_to_size(spd))),
                                ),
                        )
                        .child(
                            div()
                                .w_full()
                                .h(px(3.))
                                .rounded_full()
                                .bg(palette.surface_2)
                                .overflow_hidden()
                                .child(
                                    div()
                                        .h_full()
                                        .w(gpui_kit::relative(prog))
                                        .bg(palette.primary),
                                ),
                        ),
                );
            }
        }

        v_flex()
            .size_full()
            .p_3()
            .gap_3()
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .rounded_lg()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child("Risuko Quick Panel"),
                    )
                    .child(div().text_xs().text_color(palette.text_2).child(format!(
                        "↓ {}/s  ↑ {}/s",
                        bytes_to_size(self.dl_speed),
                        bytes_to_size(self.ul_speed)
                    ))),
            )
            .child(
                h_flex()
                    .gap_1p5()
                    .child(div().flex_1().child(Input::new(&self.quick_url)))
                    .child(
                        Button::new("flyout-add")
                            .primary()
                            .small()
                            .icon(IconName::Plus)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.quick_add(window, cx);
                            })),
                    ),
            )
            .child(list)
            .child(
                h_flex()
                    .justify_between()
                    .pt_2()
                    .border_t_1()
                    .border_color(palette.border)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(
                                Button::new("flyout-resume")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Play)
                                    .on_click(cx.listener(|this, _, _, _| {
                                        spawn_on_core(&this.core, |c| async move {
                                            let _ = c.unpause_all().await;
                                        });
                                    })),
                            )
                            .child(
                                Button::new("flyout-pause")
                                    .ghost()
                                    .xsmall()
                                    .icon(IconName::Pause)
                                    .on_click(cx.listener(|this, _, _, _| {
                                        spawn_on_core(&this.core, |c| async move {
                                            let _ = c.pause_all().await;
                                        });
                                    })),
                            ),
                    )
                    .child(
                        Button::new("flyout-open-main")
                            .small()
                            .label(t.t("app.show"))
                            .on_click(|_, _, cx| {
                                if let Some(bus) = cx.try_global::<ShellBus>() {
                                    bus.send(ShellCommand::HideFlyout);
                                    bus.send(ShellCommand::ShowMain);
                                }
                            }),
                    ),
            )
    }
}
