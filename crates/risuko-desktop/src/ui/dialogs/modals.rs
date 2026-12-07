use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::{div, px, App, Entity, IntoElement, ParentElement as _, SharedString, Styled as _};
use risuko_core::i18n::I18n;

use crate::ui::action::{Dispatch, ModalAction, WorkspaceAction};
use crate::ui::control_input;
use crate::ui::theme::RisukoPalette;
use crate::ui::widgets::{chip_btn, ModalFrame, UiBtn};

pub fn render_confirm_delete(
    count: usize,
    task_name: &str,
    delete_files: bool,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let title = if count <= 1 {
        t.t("task.delete-task")
    } else {
        t.t("task.delete-selected-tasks")
    };
    let body_text = if count <= 1 {
        t.t_args("task.delete-task-confirm", &[("taskName", task_name)])
    } else {
        t.t_args(
            "task.batch-delete-task-confirm",
            &[("count", &count.to_string())],
        )
    };
    let d_tog = dispatch.clone();
    let d_can = dispatch.clone();
    let d_ok = dispatch.clone();
    let body = v_flex()
        .gap(px(12.))
        .child(
            div()
                .text_size(px(13.))
                .text_color(palette.text_2)
                .child(body_text),
        )
        .child(
            Checkbox::new("del-files-cb")
                .checked(delete_files)
                .label(t.t("task.delete-task-label"))
                .on_click(move |v: &bool, w, cx| {
                    d_tog(
                        WorkspaceAction::Modal(ModalAction::ToggleDeleteFiles(*v)),
                        w,
                        cx,
                    );
                }),
        );
    let footer = h_flex()
        .gap(px(8.))
        .child(
            UiBtn::new("del-cancel", t.t("app.cancel"))
                .test_support()
                .on_click(move |_, w, cx| d_can(WorkspaceAction::Modal(ModalAction::Close), w, cx))
                .render(palette, cx),
        )
        .child(
            UiBtn::new("del-confirm", t.t("app.yes"))
                .danger()
                .test_support()
                .on_click(move |_, w, cx| {
                    d_ok(WorkspaceAction::Modal(ModalAction::ConfirmDelete), w, cx)
                })
                .render(palette, cx),
        );
    ModalFrame::new("confirm-delete-dialog", px(410.), title, body)
        .footer(footer)
        .test_support()
        .render(palette)
}

pub fn render_confirm_quit(
    active_count: usize,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let body_text = if active_count > 0 {
        t.t_args(
            "app.quit-confirm-active",
            &[("count", &active_count.to_string())],
        )
    } else {
        t.t("app.quit-confirm")
    };
    #[cfg(target_os = "macos")]
    let shortcut = "⌘Q";
    #[cfg(not(target_os = "macos"))]
    let shortcut = "Ctrl+Q";
    let hint = t.t_args("app.quit-confirm-shortcut", &[("shortcut", shortcut)]);
    let d_can = dispatch.clone();
    let d_ok = dispatch.clone();
    let body = v_flex()
        .gap(px(5.))
        .child(
            div()
                .text_size(px(13.))
                .text_color(palette.text_2)
                .child(body_text),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(palette.text_3)
                .child(hint),
        );
    let footer = h_flex()
        .gap(px(8.))
        .child(
            UiBtn::new("quit-cancel", t.t("app.no"))
                .test_support()
                .on_click(move |_, w, cx| d_can(WorkspaceAction::Modal(ModalAction::Close), w, cx))
                .render(palette, cx),
        )
        .child(
            UiBtn::new("quit-confirm", t.t("app.yes"))
                .danger()
                .badge(shortcut)
                .test_support()
                .on_click(move |_, w, cx| {
                    d_ok(WorkspaceAction::Modal(ModalAction::ConfirmQuit), w, cx)
                })
                .render(palette, cx),
        );
    ModalFrame::new("confirm-quit-dialog", px(390.), t.t("app.quit"), body)
        .footer(footer)
        .test_support()
        .render(palette)
}

pub fn render_schedule_dialog(
    gid: &str,
    minutes_input: &Entity<InputState>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let mut chips = h_flex().gap(px(6.));
    for (mins, lbl) in [(15u64, "15m"), (30, "30m"), (60, "1h"), (180, "3h")] {
        let d = dispatch.clone();
        chips = chips.child(chip_btn(
            SharedString::from(format!("sched-preset-{mins}")),
            lbl,
            false,
            false,
            palette,
            move |_, w, cx| {
                d(
                    WorkspaceAction::Modal(ModalAction::SchedulePreset(mins)),
                    w,
                    cx,
                )
            },
        ));
    }
    let body = v_flex()
        .gap(px(10.))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(palette.text_2)
                .child(t.t("task.schedule-dialog-hint")),
        )
        .child(chips)
        .child(control_input(minutes_input, palette));
    let d_can = dispatch.clone();
    let d_ok = dispatch.clone();
    let gid_owned = gid.to_string();
    let footer = h_flex()
        .gap(px(8.))
        .child(
            UiBtn::new("sched-cancel", t.t("app.cancel"))
                .test_support()
                .on_click(move |_, w, cx| d_can(WorkspaceAction::Modal(ModalAction::Close), w, cx))
                .render(palette, cx),
        )
        .child(
            UiBtn::new("sched-confirm", t.t("task.schedule-confirm"))
                .primary()
                .test_support()
                .on_click(move |_, w, cx| {
                    d_ok(
                        WorkspaceAction::Modal(ModalAction::ScheduleConfirm(gid_owned.clone())),
                        w,
                        cx,
                    );
                })
                .render(palette, cx),
        );
    ModalFrame::new(
        "schedule-dialog",
        px(390.),
        t.t("task.schedule-dialog-title"),
        body,
    )
    .footer(footer)
    .render(palette)
}

pub fn render_missed_schedules(
    gids: &[String],
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d_can = dispatch.clone();
    let d_ok = dispatch.clone();
    let list = gids.to_vec();
    let body = div()
        .text_size(px(13.))
        .text_color(palette.text_2)
        .child(t.t("task.missed-schedule-hint"));
    let footer = h_flex()
        .gap(px(8.))
        .child(
            UiBtn::new("missed-dismiss", t.t("task.missed-schedule-dismiss"))
                .test_support()
                .on_click(move |_, w, cx| d_can(WorkspaceAction::Modal(ModalAction::Close), w, cx))
                .render(palette, cx),
        )
        .child(
            UiBtn::new("missed-start-all", t.t("task.missed-schedule-start-all"))
                .primary()
                .test_support()
                .on_click(move |_, w, cx| {
                    d_ok(
                        WorkspaceAction::Modal(ModalAction::StartMissedSchedules(list.clone())),
                        w,
                        cx,
                    );
                })
                .render(palette, cx),
        );
    ModalFrame::new(
        "missed-schedules-dialog",
        px(420.),
        format!("{} ({})", t.t("task.missed-schedule-title"), gids.len()),
        body,
    )
    .footer(footer)
    .render(palette)
}

pub fn render_cloudflare_modal(
    gid: &str,
    host: &str,
    url: &str,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d_dis = dispatch.clone();
    let d_open = dispatch.clone();
    let d_ret = dispatch.clone();
    let url_owned = url.to_string();
    let gid_owned = gid.to_string();
    let body = v_flex()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(13.))
                .text_color(palette.text_2)
                .child(t.t("task.task-cloudflare-explain")),
        )
        .child(
            div()
                .px(px(10.))
                .py(px(6.))
                .rounded(px(6.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border)
                .text_size(px(12.))
                .text_color(palette.text_1)
                .child(host.to_string()),
        );
    let footer = h_flex()
        .gap(px(8.))
        .child(
            UiBtn::new("cf-dismiss", t.t("task.task-cloudflare-cancel"))
                .test_support()
                .on_click(move |_, w, cx| d_dis(WorkspaceAction::Modal(ModalAction::Close), w, cx))
                .render(palette, cx),
        )
        .child(
            UiBtn::new("cf-open-browser", t.t("task.task-cloudflare-open-browser"))
                .test_support()
                .on_click(move |_, w, cx| {
                    d_open(
                        WorkspaceAction::Modal(ModalAction::OpenUrl(url_owned.clone())),
                        w,
                        cx,
                    );
                })
                .render(palette, cx),
        )
        .child(
            UiBtn::new("cf-retry", t.t("task.task-cloudflare-retry"))
                .primary()
                .test_support()
                .on_click(move |_, w, cx| {
                    d_ret(
                        WorkspaceAction::Modal(ModalAction::RetryCloudflare(gid_owned.clone())),
                        w,
                        cx,
                    );
                })
                .render(palette, cx),
        );
    ModalFrame::new(
        "cloudflare-dialog",
        px(460.),
        t.t("task.task-cloudflare-title"),
        body,
    )
    .footer(footer)
    .render(palette)
}

pub fn render_script_approval(
    command: &str,
    args: &str,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let cmd_a = command.to_string();
    let args_a = args.to_string();
    let cmd_d = command.to_string();
    let args_d = args.to_string();
    let d_no = dispatch.clone();
    let d_ok = dispatch.clone();
    let body = v_flex()
        .gap(px(8.))
        .child(
            div()
                .text_size(px(12.5))
                .text_color(palette.text_2)
                .child(t.t("preferences.completion-script-tips")),
        )
        .child(
            div()
                .p(px(10.))
                .rounded(px(6.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border)
                .text_size(px(12.))
                .text_color(palette.text_1)
                .child({
                    let (vis_cmd, vis_args) =
                        risuko_core::completion_script::ScriptPair::new(command, args)
                            .visible_summary();
                    if vis_args.is_empty() {
                        vis_cmd
                    } else {
                        format!("{vis_cmd} {vis_args}")
                    }
                }),
        );
    let footer = h_flex()
        .gap(px(8.))
        .child(
            UiBtn::new("script-decline", t.t("app.no"))
                .test_support()
                .on_click(move |_, w, cx| {
                    d_no(
                        WorkspaceAction::Modal(ModalAction::DeclineScript {
                            command: cmd_d.clone(),
                            args: args_d.clone(),
                        }),
                        w,
                        cx,
                    );
                })
                .render(palette, cx),
        )
        .child(
            UiBtn::new("script-approve", t.t("app.yes"))
                .primary()
                .test_support()
                .on_click(move |_, w, cx| {
                    d_ok(
                        WorkspaceAction::Modal(ModalAction::ApproveScript {
                            command: cmd_a.clone(),
                            args: args_a.clone(),
                        }),
                        w,
                        cx,
                    );
                })
                .render(palette, cx),
        );
    ModalFrame::new(
        "script-approval-dialog",
        px(460.),
        t.t("preferences.completion-script"),
        body,
    )
    .footer(footer)
    .render(palette)
}

pub fn render_shutdown_banner(
    seconds_left: u32,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d = dispatch.clone();
    h_flex()
        .absolute()
        .bottom(px(16.))
        .right(px(16.))
        .px(px(14.))
        .py(px(10.))
        .gap(px(12.))
        .rounded(px(8.))
        .bg(palette.popover)
        .border_1()
        .border_color(palette.warning)
        .shadow_lg()
        .items_center()
        .child(
            div()
                .text_size(px(12.5))
                .text_color(palette.text_1)
                .child(t.t_args(
                    "preferences.shutdown-countdown-title",
                    &[("seconds", &seconds_left.to_string())],
                )),
        )
        .child(
            UiBtn::new(
                "cancel-shutdown",
                t.t("preferences.shutdown-countdown-cancel"),
            )
            .on_click(move |_, w, cx| d(WorkspaceAction::Modal(ModalAction::CancelShutdown), w, cx))
            .render(palette, cx),
        )
}
