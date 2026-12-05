use std::rc::Rc;

use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, App, Entity, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::ui::theme::RisukoPalette;
use crate::ui::{control_input, UiAction, UiActionArg};

fn dialog_shell(width: f32, palette: RisukoPalette) -> gpui_kit::Div {
    v_flex()
        .w(px(width))
        .p(px(20.))
        .gap(px(14.))
        .rounded(px(8.))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
}

fn outline_btn(
    id: &'static str,
    label: String,
    palette: RisukoPalette,
    on_click: UiAction,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .h(px(30.))
        .px(px(12.))
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border_strong)
        .bg(palette.bg)
        .hover(|s| s.bg(palette.surface_2))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(12.5))
        .font_medium()
        .text_color(palette.text_1)
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
        .test_support()
}

fn solid_btn(
    id: &'static str,
    label: String,
    bg: gpui_kit::Hsla,
    hover_bg: gpui_kit::Hsla,
    on_click: UiAction,
) -> impl IntoElement {
    h_flex()
        .id(id)
        .h(px(30.))
        .px(px(14.))
        .rounded(px(6.))
        .bg(bg)
        .hover(move |s| s.bg(hover_bg))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(12.5))
        .font_medium()
        .text_color(gpui_kit::white())
        .on_click(move |_, window, cx| on_click(window, cx))
        .child(label)
        .test_support()
}

#[allow(clippy::too_many_arguments)]
pub fn render_confirm_delete(
    count: usize,
    task_name: &str,
    delete_files: bool,
    t: &I18n,
    palette: RisukoPalette,
    on_toggle_files: UiActionArg<bool>,
    on_confirm: UiAction,
    on_cancel: UiAction,
) -> impl IntoElement {
    let title = if count <= 1 {
        t.t("task.delete-task")
    } else {
        t.t("task.delete-selected-tasks")
    };
    let body = if count <= 1 {
        t.t_args("task.delete-task-confirm", &[("taskName", task_name)])
    } else {
        t.t_args(
            "task.batch-delete-task-confirm",
            &[("count", &count.to_string())],
        )
    };
    dialog_shell(410., palette)
        .id("confirm-delete-dialog")
        .child(
            div()
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(title),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(palette.text_2)
                .child(body),
        )
        .child(
            Checkbox::new("del-files-cb")
                .checked(delete_files)
                .label(t.t("task.delete-task-label"))
                .on_click(move |v: &bool, window, cx| on_toggle_files(*v, window, cx)),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(8.))
                .child(outline_btn(
                    "del-cancel",
                    t.t("app.cancel"),
                    palette,
                    on_cancel,
                ))
                .child(solid_btn(
                    "del-confirm",
                    t.t("app.yes"),
                    palette.danger,
                    palette.danger.opacity(0.88),
                    on_confirm,
                )),
        )
        .test_support()
}

pub fn render_confirm_quit(
    active_count: usize,
    t: &I18n,
    palette: RisukoPalette,
    on_quit: UiAction,
    on_cancel: UiAction,
) -> impl IntoElement {
    let body = if active_count > 0 {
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
    let shortcut_hint = t.t_args("app.quit-confirm-shortcut", &[("shortcut", shortcut)]);
    dialog_shell(390., palette)
        .id("confirm-quit-dialog")
        .child(
            div()
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(t.t("app.quit")),
        )
        .child(
            v_flex()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(palette.text_2)
                        .child(body),
                )
                .child(
                    div()
                        .text_size(px(12.))
                        .text_color(palette.text_3)
                        .child(shortcut_hint),
                ),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(8.))
                .child(outline_btn(
                    "quit-cancel",
                    t.t("app.no"),
                    palette,
                    on_cancel,
                ))
                .child(
                    h_flex()
                        .id("quit-confirm")
                        .h(px(30.))
                        .px(px(12.))
                        .rounded(px(6.))
                        .bg(palette.danger)
                        .hover(move |s| s.bg(palette.danger.opacity(0.88)))
                        .items_center()
                        .justify_center()
                        .gap(px(6.))
                        .cursor_pointer()
                        .text_size(px(12.5))
                        .font_medium()
                        .text_color(gpui_kit::white())
                        .on_click(move |_, window, cx| on_quit(window, cx))
                        .child(div().child(t.t("app.yes")))
                        .child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(gpui_kit::rgba(0xffffff2e))
                                .text_size(px(11.))
                                .child(shortcut),
                        )
                        .test_support(),
                ),
        )
        .test_support()
}

pub fn render_schedule_dialog(
    minutes_input: &Entity<InputState>,
    t: &I18n,
    palette: RisukoPalette,
    on_pick_preset: UiActionArg<u64>,
    on_confirm: UiAction,
    on_cancel: UiAction,
) -> impl IntoElement {
    let presets = [(15u64, "15m"), (30, "30m"), (60, "1h"), (180, "3h")];
    let mut chips = h_flex().gap(px(6.));
    for (mins, lbl) in presets {
        let cb = on_pick_preset.clone();
        chips = chips.child(
            h_flex()
                .id(gpui_kit::SharedString::from(format!("sched-preset-{mins}")))
                .h(px(26.))
                .px(px(10.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .hover(|s| s.bg(palette.primary_soft).text_color(palette.primary))
                .items_center()
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(palette.text_2)
                .on_click(move |_, window, cx| cb(mins, window, cx))
                .child(lbl),
        );
    }

    dialog_shell(410., palette)
        .child(
            div()
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(t.t("task.schedule-dialog-title")),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(palette.text_2)
                .child(t.t("task.schedule-dialog-hint")),
        )
        .child(chips)
        .child(
            v_flex()
                .gap(px(4.))
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_2)
                        .child(t.t("task.schedule-pick-time")),
                )
                .child(control_input(minutes_input)),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(8.))
                .child(outline_btn(
                    "sched-cancel",
                    t.t("app.cancel"),
                    palette,
                    on_cancel,
                ))
                .child(solid_btn(
                    "sched-confirm",
                    t.t("task.schedule-confirm"),
                    palette.primary,
                    palette.primary_hover,
                    on_confirm,
                )),
        )
}

pub fn render_missed_schedules(
    gids: &[String],
    t: &I18n,
    palette: RisukoPalette,
    on_start_all: UiAction,
    on_dismiss: UiAction,
) -> impl IntoElement {
    dialog_shell(440., palette)
        .child(
            div()
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(format!(
                    "{} ({})",
                    t.t("task.missed-schedule-title"),
                    gids.len()
                )),
        )
        .child(
            div()
                .text_size(px(13.))
                .text_color(palette.text_2)
                .child(t.t("task.missed-schedule-hint")),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(8.))
                .child(outline_btn(
                    "missed-dismiss",
                    t.t("task.missed-schedule-dismiss"),
                    palette,
                    on_dismiss,
                ))
                .child(solid_btn(
                    "missed-start-all",
                    t.t("task.missed-schedule-start-all"),
                    palette.primary,
                    palette.primary_hover,
                    on_start_all,
                )),
        )
}

pub fn render_cloudflare_modal(
    host: &str,
    url: &str,
    t: &I18n,
    palette: RisukoPalette,
    on_open_browser: UiAction,
    on_retry: UiAction,
    on_dismiss: UiAction,
) -> impl IntoElement {
    dialog_shell(480., palette)
        .child(
            div()
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(format!("{} ({host})", t.t("task.task-cloudflare-title"))),
        )
        .child(
            div()
                .text_size(px(12.5))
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
                .text_size(px(11.5))
                .text_color(palette.text_2)
                .truncate()
                .child(url.to_string()),
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(8.))
                .child(outline_btn(
                    "cf-dismiss",
                    t.t("task.task-cloudflare-cancel"),
                    palette,
                    on_dismiss,
                ))
                .child(outline_btn(
                    "cf-open-browser",
                    t.t("task.task-cloudflare-open-browser"),
                    palette,
                    on_open_browser,
                ))
                .child(solid_btn(
                    "cf-retry",
                    t.t("task.task-cloudflare-retry"),
                    palette.primary,
                    palette.primary_hover,
                    on_retry,
                )),
        )
}

pub fn render_script_approval(
    command: &str,
    args: &str,
    t: &I18n,
    palette: RisukoPalette,
    on_approve: UiAction,
    on_decline: UiAction,
) -> impl IntoElement {
    dialog_shell(480., palette)
        .border_color(palette.warning)
        .child(
            div()
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(t.t("preferences.completion-script")),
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
        )
        .child(
            h_flex()
                .justify_end()
                .gap(px(8.))
                .child(outline_btn(
                    "script-decline",
                    t.t("app.no"),
                    palette,
                    on_decline,
                ))
                .child(solid_btn(
                    "script-approve",
                    t.t("app.yes"),
                    palette.primary,
                    palette.primary_hover,
                    on_approve,
                )),
        )
}

pub fn render_shutdown_banner(
    seconds_left: u32,
    t: &I18n,
    palette: RisukoPalette,
    on_cancel: Rc<dyn Fn(&mut App)>,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .px(px(16.))
        .py(px(8.))
        .bg(palette.warning)
        .items_center()
        .justify_between()
        .child(
            div()
                .text_size(px(12.))
                .font_semibold()
                .text_color(gpui_kit::black())
                .child(t.t_args(
                    "preferences.shutdown-countdown-title",
                    &[("seconds", &seconds_left.to_string())],
                )),
        )
        .child(
            h_flex()
                .id("cancel-shutdown")
                .h(px(26.))
                .px(px(10.))
                .rounded(px(6.))
                .bg(gpui_kit::black().opacity(0.15))
                .hover(|s| s.bg(gpui_kit::black().opacity(0.25)))
                .items_center()
                .cursor_pointer()
                .text_size(px(11.5))
                .font_medium()
                .text_color(gpui_kit::black())
                .on_click(move |_, _, cx| on_cancel(cx))
                .child(t.t("preferences.shutdown-countdown-cancel")),
        )
}
