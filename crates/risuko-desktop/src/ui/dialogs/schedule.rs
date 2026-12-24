use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Div, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, Styled as _, Window,
};
use risuko_core::runtime_policies::MissedScheduleItem;
use risuko_core::utils::format::{format_local_datetime, next_two_am_epoch};
use risuko_core::RisukoCore;

use crate::ui::dialogs::date_time_picker::{ClearPolicy, DateTimePicker, PastPolicy};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, tabular_nums, RisukoPalette};
use crate::ui::toast::{self, spawn_core_result};
use crate::ui::widgets::{BtnSize, ModalFrame, UiBtn};
use crate::ui::BoxUiAction;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub struct ScheduleDialogView {
    core: Arc<RisukoCore>,
    gid: String,
    task_name: String,
    picker: Entity<DateTimePicker>,
    busy: bool,
    on_done: BoxUiAction,
    on_cancel: BoxUiAction,
}

impl ScheduleDialogView {
    pub fn new(
        core: Arc<RisukoCore>,
        gid: String,
        task_name: String,
        existing_start_at: Option<u64>,
        cx: &mut Context<Self>,
        on_done: impl Fn(&mut Window, &mut App) + 'static,
        on_cancel: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        let initial = existing_start_at
            .filter(|&ts| ts > now_secs())
            .unwrap_or_else(next_two_am_epoch);
        let ph = core.i18n().t("task.schedule-pick-time");
        let weak = cx.weak_entity();
        let picker = cx.new(|_| {
            DateTimePicker::new(
                core.clone(),
                "schedule-dtp",
                ph,
                Some(initial),
                PastPolicy::Disallow,
                ClearPolicy::Required,
            )
            .on_change(move |_, _, cx| {
                let _ = weak.update(cx, |_, cx| cx.notify());
            })
        });
        Self {
            core,
            gid,
            task_name,
            picker,
            busy: false,
            on_done: Box::new(on_done),
            on_cancel: Box::new(on_cancel),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn can_confirm(&self, cx: &App) -> bool {
        !self.busy
            && self
                .picker
                .read(cx)
                .value()
                .is_some_and(|ts| ts > now_secs())
    }

    pub fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ts) = self.picker.read(cx).value().filter(|&v| v > now_secs()) else {
            return;
        };
        if self.busy {
            return;
        }
        let gid = self.gid.clone();
        self.busy = true;
        cx.notify();
        spawn_core_result(
            &self.core,
            move |c| async move { c.set_task_schedule(&gid, ts).await },
            window,
            cx,
            |v, res, w, cx| {
                v.busy = false;
                match res {
                    Ok(()) => {
                        (v.on_done)(w, cx);
                    }
                    Err(e) => {
                        let msg = if e.trim().is_empty() {
                            v.core.i18n().t("task.schedule-fail")
                        } else {
                            e
                        };
                        toast::error(msg, w, cx);
                        cx.notify();
                    }
                }
            },
        );
    }
}

impl Render for ScheduleDialogView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let can_ok = self.can_confirm(cx);
        let body = v_flex()
            .gap(gap::GROUP)
            .child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_2)
                    .child(paragraph(t.t("task.schedule-dialog-hint"))),
            )
            .when(!self.task_name.is_empty(), |col| {
                col.child(
                    div()
                        .truncate()
                        .text_size(sp(12.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(self.task_name.clone()),
                )
            })
            .child(self.picker.clone());
        let footer = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("sched-cancel", t.t("app.cancel"))
                    .ghost()
                    .disabled(self.busy)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| {
                        if !this.busy {
                            (this.on_cancel)(w, cx);
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("sched-confirm", t.t("task.schedule-confirm"))
                    .primary()
                    .loading(self.busy)
                    .disabled(!can_ok)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.confirm(w, cx)))
                    .render(palette, cx),
            );
        ModalFrame::new(
            "schedule-dialog",
            px(390.),
            t.t("task.schedule-dialog-title"),
            body,
        )
        .icon_badge(IconName::Clock, palette.warning, palette.warning_soft)
        .footer(footer)
        .test_support()
        .render(palette, cx)
    }
}

pub struct MissedScheduleDialogView {
    core: Arc<RisukoCore>,
    items: Vec<MissedScheduleItem>,
    busy: bool,
    on_close: BoxUiAction,
}

impl MissedScheduleDialogView {
    pub fn new(
        core: Arc<RisukoCore>,
        items: Vec<MissedScheduleItem>,
        on_close: impl Fn(&mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            core,
            items,
            busy: false,
            on_close: Box::new(on_close),
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn start_one(
        &mut self,
        gid: String,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.notify();
        let gid_req = gid.clone();
        spawn_core_result(
            &self.core,
            move |c| async move { c.start_task_now(&gid_req).await },
            window,
            cx,
            move |v, res, w, cx| {
                v.busy = false;
                match res {
                    Ok(()) => {
                        v.items.retain(|it| it.gid != gid);
                        if v.items.is_empty() {
                            (v.on_close)(w, cx);
                        } else {
                            cx.notify();
                        }
                    }
                    Err(e) => {
                        let msg = if e.trim().is_empty() {
                            v.core
                                .i18n()
                                .t_args("task.start-now-fail", &[("taskName", &name)])
                        } else {
                            e
                        };
                        toast::error(msg, w, cx);
                        cx.notify();
                    }
                }
            },
        );
    }

    pub fn start_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.items.is_empty() {
            return;
        }
        let pending = self.items.clone();
        self.busy = true;
        cx.notify();
        let rx = crate::ui::run_on_core(&self.core, move |c| async move {
            let mut failed = Vec::new();
            let mut first_err: Option<String> = None;
            for item in pending {
                if let Err(e) = c.start_task_now(&item.gid).await {
                    if first_err.is_none() && !e.trim().is_empty() {
                        first_err = Some(e);
                    }
                    failed.push(item);
                }
            }
            (failed, first_err)
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok((failed, first_err)) = rx.await else {
                return;
            };
            let _ = this.update_in(cx, |v, w, cx| {
                v.busy = false;
                if failed.is_empty() {
                    (v.on_close)(w, cx);
                } else {
                    let count = failed.len();
                    v.items = failed;
                    let msg = first_err.unwrap_or_else(|| {
                        v.core.i18n().t_args(
                            "task.missed-schedule-start-all-fail",
                            &[("count", &count.to_string())],
                        )
                    });
                    toast::error(msg, w, cx);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl MissedScheduleDialogView {
    fn render_item_row(
        &self,
        idx: usize,
        item: &MissedScheduleItem,
        t: &risuko_core::i18n::I18n,
        palette: RisukoPalette,
        cx: &mut Context<Self>,
    ) -> Div {
        let gid = item.gid.clone();
        let name = if item.name.trim().is_empty() {
            item.gid.clone()
        } else {
            item.name.clone()
        };
        let time_str = if item.start_at > 0 {
            format_local_datetime(item.start_at)
        } else {
            String::new()
        };
        let name_for_click = name.clone();
        h_flex()
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::PEER)
            .px(inset::WELL)
            .py(inset::CONTROL)
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface_1)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(gap::BOUND)
                    .child(
                        div()
                            .truncate()
                            .text_size(sp(12.))
                            .font_medium()
                            .text_color(palette.text_1)
                            .child(name),
                    )
                    .when(!time_str.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(sp(11.))
                                .font_features(tabular_nums())
                                .text_color(palette.text_3)
                                .child(time_str),
                        )
                    }),
            )
            .child(
                UiBtn::new(
                    SharedString::from(format!("missed-start-one-{idx}")),
                    t.t("task.start-now"),
                )
                .size(BtnSize::Xs)
                .disabled(self.busy)
                .on_click(cx.listener(move |this, _, w, cx| {
                    this.start_one(gid.clone(), name_for_click.clone(), w, cx);
                }))
                .render(palette, cx),
            )
    }
}

impl Render for MissedScheduleDialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = RisukoPalette::current(cx);
        let t = self.core.i18n();
        let max_h = window.viewport_size().height * 0.5;
        let mut list = v_flex()
            .id("missed-sched-scroll")
            .max_h(max_h)
            .gap(gap::PEER)
            .child(
                div()
                    .text_size(sp(12.))
                    .text_color(palette.text_2)
                    .child(paragraph(t.t("task.missed-schedule-hint"))),
            );
        for (idx, item) in self.items.iter().enumerate() {
            list = list.child(self.render_item_row(idx, item, &t, palette, cx));
        }

        let footer = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                UiBtn::new("missed-dismiss", t.t("task.missed-schedule-dismiss"))
                    .ghost()
                    .disabled(self.busy)
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| {
                        if !this.busy {
                            (this.on_close)(w, cx);
                        }
                    }))
                    .render(palette, cx),
            )
            .child(
                UiBtn::new("missed-start-all", t.t("task.missed-schedule-start-all"))
                    .primary()
                    .loading(self.busy)
                    .disabled(self.items.is_empty())
                    .test_support()
                    .on_click(cx.listener(|this, _, w, cx| this.start_all(w, cx)))
                    .render(palette, cx),
            );

        ModalFrame::new(
            "missed-schedules-dialog",
            px(420.),
            t.t("task.missed-schedule-title"),
            list.overflow_y_scrollbar(),
        )
        .icon_badge(
            IconName::CalendarClock,
            palette.warning,
            palette.warning_soft,
        )
        .footer(footer)
        .test_support()
        .render(palette, cx)
    }
}
