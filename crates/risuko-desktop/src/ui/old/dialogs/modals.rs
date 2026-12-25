use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{div, px, App, Div, IntoElement, ParentElement as _, Styled as _};
use risuko_core::i18n::I18n;

use crate::ui::action::{Dispatch, ModalAction, WorkspaceAction};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::widgets::{ModalFrame, UiBtn};

pub struct ScriptApprovalCopy {
    pub intro: &'static str,
    pub program_label: &'static str,
    pub args_label: &'static str,
    pub args_none: &'static str,
    pub warning: &'static str,
    pub allow: &'static str,
    pub deny: &'static str,
}

pub fn script_approval_copy(locale: &str) -> ScriptApprovalCopy {
    match locale {
        "zh-CN" => ScriptApprovalCopy {
            intro: "Risuko 将在下载完成或失败时运行以下程序：",
            program_label: "程序",
            args_label: "参数",
            args_none: "（无）",
            warning: "只有在这是你自己设置的情况下才允许。",
            allow: "允许",
            deny: "不允许",
        },
        "zh-TW" => ScriptApprovalCopy {
            intro: "Risuko 將在下載完成或失敗時執行以下程式：",
            program_label: "程式",
            args_label: "參數",
            args_none: "（無）",
            warning: "只有在這是你自己設定的情況下才允許。",
            allow: "允許",
            deny: "不允許",
        },
        _ => ScriptApprovalCopy {
            intro: "Risuko is about to run this program when a download finishes or fails:",
            program_label: "Program",
            args_label: "Arguments",
            args_none: "(none)",
            warning: "Allow it only if you set this up yourself.",
            allow: "Allow",
            deny: "Don't Allow",
        },
    }
}

pub fn render_script_approval_body(
    command: &str,
    args: &str,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let copy = script_approval_copy(t.locale());
    let (vis_cmd, vis_args) =
        risuko_core::completion_script::ScriptPair::new(command, args).visible_summary();
    let args_text = if vis_args.trim().is_empty() {
        copy.args_none.to_string()
    } else {
        vis_args
    };
    let mono = mono_font_family();
    v_flex()
        .gap(gap::GROUP)
        .child(
            div()
                .text_size(sp(12.5))
                .text_color(palette.text_2)
                .child(copy.intro),
        )
        .child(
            v_flex()
                .p(inset::WELL)
                .gap(gap::PEER)
                .rounded(px(6.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border)
                .text_size(sp(12.))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_start()
                        .gap(gap::PEER)
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_medium()
                                .text_color(palette.text_3)
                                .child(format!("{}:", copy.program_label)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono)
                                .text_color(palette.text_1)
                                .child(vis_cmd),
                        ),
                )
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_start()
                        .gap(gap::PEER)
                        .child(
                            div()
                                .flex_shrink_0()
                                .font_medium()
                                .text_color(palette.text_3)
                                .child(format!("{}:", copy.args_label)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_family(mono)
                                .text_color(palette.text_2)
                                .child(args_text),
                        ),
                ),
        )
        .child(
            div()
                .text_size(sp(12.))
                .font_medium()
                .text_color(palette.warning)
                .child(copy.warning),
        )
}

pub struct ConfirmDeleteView<'a> {
    pub count: usize,
    pub task_name: &'a str,
    pub delete_files: bool,
    pub is_record: bool,
}

pub fn render_confirm_delete(
    spec: ConfirmDeleteView<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let title = if spec.count <= 1 {
        t.t(if spec.is_record {
            "task.remove-record"
        } else {
            "task.delete-task"
        })
    } else {
        t.t("task.delete-selected-tasks")
    };
    let body_text = if spec.count <= 1 {
        let key = if spec.is_record {
            "task.remove-record-confirm"
        } else {
            "task.delete-task-confirm"
        };
        t.t_args(key, &[("taskName", spec.task_name)])
    } else {
        t.t_args(
            "task.batch-delete-task-confirm",
            &[("count", &spec.count.to_string())],
        )
    };
    let cb_label = t.t(if spec.count <= 1 && spec.is_record {
        "task.remove-record-label"
    } else {
        "task.delete-task-label"
    });
    let d_tog = dispatch.clone();
    let d_can = dispatch.clone();
    let d_ok = dispatch.clone();
    let body = v_flex()
        .gap(gap::GROUP)
        .child(
            div()
                .text_size(sp(13.))
                .text_color(palette.text_2)
                .child(paragraph(body_text)),
        )
        .child(
            Checkbox::new("del-files-cb")
                .checked(spec.delete_files)
                .label(cb_label)
                .on_click(move |v: &bool, w, cx| {
                    d_tog(
                        WorkspaceAction::Modal(ModalAction::ToggleDeleteFiles(*v)),
                        w,
                        cx,
                    );
                }),
        );
    let footer = h_flex()
        .flex_row_dir(cx)
        .gap(gap::PEER)
        .child(
            UiBtn::new("del-cancel", t.t("app.no"))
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
        .warning_badge(palette)
        .footer(footer)
        .test_support()
        .render(palette, cx)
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
        .gap(gap::BOUND)
        .child(
            div()
                .text_size(sp(13.))
                .text_color(palette.text_2)
                .child(paragraph(body_text)),
        )
        .child(
            div()
                .text_size(sp(12.))
                .text_color(palette.text_3)
                .child(paragraph(hint)),
        );
    let confirm_btn = UiBtn::new("quit-confirm", t.t("app.yes"))
        .badge(shortcut)
        .test_support()
        .on_click(move |_, w, cx| d_ok(WorkspaceAction::Modal(ModalAction::ConfirmQuit), w, cx));
    let confirm_btn = if active_count > 0 {
        confirm_btn.danger()
    } else {
        confirm_btn.primary()
    };
    let footer = h_flex()
        .flex_row_dir(cx)
        .gap(gap::PEER)
        .child(
            UiBtn::new("quit-cancel", t.t("app.no"))
                .test_support()
                .on_click(move |_, w, cx| d_can(WorkspaceAction::Modal(ModalAction::Close), w, cx))
                .render(palette, cx),
        )
        .child(confirm_btn.render(palette, cx));
    let mut frame = ModalFrame::new("confirm-quit-dialog", px(390.), t.t("app.quit"), body)
        .footer(footer)
        .test_support();
    if active_count > 0 {
        frame = frame.warning_badge(palette);
    }
    frame.render(palette, cx)
}

pub fn render_confirm_update(
    version: &str,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let clean_ver = version.trim_start_matches(['v', 'V']);
    let body_text = format!("{} (v{clean_ver})", t.t("app.update-available"));
    let d_no = dispatch.clone();
    let d_yes = dispatch.clone();
    let body = div()
        .text_size(sp(13.))
        .text_color(palette.text_2)
        .child(body_text);
    let footer = h_flex()
        .flex_row_dir(cx)
        .gap(gap::PEER)
        .child(
            UiBtn::new("update-confirm-no", t.t("app.no"))
                .test_support()
                .on_click(move |_, w, cx| {
                    d_no(WorkspaceAction::Modal(ModalAction::CancelUpdate), w, cx)
                })
                .render(palette, cx),
        )
        .child(
            UiBtn::new("update-confirm-yes", t.t("app.yes"))
                .primary()
                .test_support()
                .on_click(move |_, w, cx| {
                    d_yes(WorkspaceAction::Modal(ModalAction::ConfirmUpdate), w, cx)
                })
                .render(palette, cx),
        );
    ModalFrame::new(
        "confirm-update-dialog",
        px(400.),
        t.t("app.check-for-updates-title"),
        body,
    )
    .footer(footer)
    .test_support()
    .render(palette, cx)
}

pub fn render_script_approval(
    command: &str,
    args: &str,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let copy = script_approval_copy(t.locale());
    let cmd_a = command.to_string();
    let args_a = args.to_string();
    let cmd_d = command.to_string();
    let args_d = args.to_string();
    let d_no = dispatch.clone();
    let d_ok = dispatch.clone();
    let body = render_script_approval_body(command, args, t, palette, cx);
    let footer = h_flex()
        .flex_row_dir(cx)
        .gap(gap::PEER)
        .child(
            UiBtn::new("script-decline", copy.deny)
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
            UiBtn::new("script-approve", copy.allow)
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
    .warning_badge(palette)
    .footer(footer)
    .render(palette, cx)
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
        .flex_row_dir(cx)
        .absolute()
        .bottom(inset::CARD)
        .inset_e(px(16.), cx)
        .px(inset::CARD)
        .py(inset::WELL)
        .gap(gap::GROUP)
        .rounded(px(8.))
        .bg(palette.popover)
        .border_1()
        .border_color(palette.warning)
        .shadow_lg()
        .items_center()
        .child(
            div()
                .text_size(sp(12.5))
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
