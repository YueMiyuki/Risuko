use std::rc::Rc;

use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::{div, px, App, IntoElement, ParentElement as _, Styled as _};

use crate::ui::theme::RisukoPalette;
use crate::ui::{UiAction, UiActionArg};

pub fn render_confirm_delete(
    count: usize,
    delete_files: bool,
    palette: RisukoPalette,
    on_toggle_files: UiActionArg<bool>,
    on_confirm: UiAction,
    on_cancel: UiAction,
) -> impl IntoElement {
    v_flex()
        .w(px(400.))
        .p_5()
        .gap_4()
        .rounded_xl()
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_base()
                .font_semibold()
                .text_color(palette.text_1)
                .child(format!("Delete {count} task(s)?")),
        )
        .child(
            Checkbox::new("del-files-cb")
                .checked(delete_files)
                .label("Also delete downloaded files from disk")
                .on_click(move |v: &bool, window, cx| on_toggle_files(*v, window, cx)),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("del-cancel")
                        .small()
                        .label("Cancel")
                        .on_click(move |_, window, cx| on_cancel(window, cx)),
                )
                .child(
                    Button::new("del-confirm")
                        .danger()
                        .small()
                        .label("Delete")
                        .on_click(move |_, window, cx| on_confirm(window, cx)),
                ),
        )
}

pub fn render_confirm_quit(
    palette: RisukoPalette,
    on_quit: UiAction,
    on_cancel: UiAction,
) -> impl IntoElement {
    v_flex()
        .w(px(380.))
        .p_5()
        .gap_4()
        .rounded_xl()
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_base()
                .font_semibold()
                .text_color(palette.text_1)
                .child("Quit Risuko?"),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.text_2)
                .child("Active downloads will be paused and saved before exiting."),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("quit-cancel")
                        .small()
                        .label("Cancel")
                        .on_click(move |_, window, cx| on_cancel(window, cx)),
                )
                .child(
                    Button::new("quit-confirm")
                        .danger()
                        .small()
                        .label("Quit")
                        .on_click(move |_, window, cx| on_quit(window, cx)),
                ),
        )
}

pub fn render_missed_schedules(
    gids: &[String],
    palette: RisukoPalette,
    on_start_all: UiAction,
    on_dismiss: UiAction,
) -> impl IntoElement {
    v_flex()
        .w(px(440.))
        .p_5()
        .gap_4()
        .rounded_xl()
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_base()
                .font_semibold()
                .text_color(palette.text_1)
                .child(format!("{} missed scheduled task(s)", gids.len())),
        )
        .child(
            div()
                .text_sm()
                .text_color(palette.text_2)
                .child("These tasks passed their scheduled start time while Risuko was closed."),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("missed-dismiss")
                        .small()
                        .label("Keep Paused")
                        .on_click(move |_, window, cx| on_dismiss(window, cx)),
                )
                .child(
                    Button::new("missed-start-all")
                        .primary()
                        .small()
                        .label("Start Now")
                        .on_click(move |_, window, cx| on_start_all(window, cx)),
                ),
        )
}

pub fn render_cloudflare_modal(
    host: &str,
    url: &str,
    palette: RisukoPalette,
    on_open_browser: UiAction,
    on_retry: UiAction,
    on_dismiss: UiAction,
) -> impl IntoElement {
    v_flex()
        .w(px(480.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .child(
            div()
                .text_base()
                .font_semibold()
                .text_color(palette.text_1)
                .child(format!("Browser Verification Required ({host})")),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.text_2)
                .child(format!(
                    "Open {url} in your browser, complete verification, import cookies in Preferences, then retry."
                )),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("cf-dismiss")
                        .ghost()
                        .small()
                        .label("Dismiss")
                        .on_click(move |_, window, cx| on_dismiss(window, cx)),
                )
                .child(
                    Button::new("cf-open-browser")
                        .small()
                        .label("Open in Browser")
                        .on_click(move |_, window, cx| on_open_browser(window, cx)),
                )
                .child(
                    Button::new("cf-retry")
                        .primary()
                        .small()
                        .label("Retry with Stored Cookies")
                        .on_click(move |_, window, cx| on_retry(window, cx)),
                ),
        )
}

pub fn render_script_approval(
    command: &str,
    args: &str,
    palette: RisukoPalette,
    on_approve: UiAction,
    on_decline: UiAction,
) -> impl IntoElement {
    v_flex()
        .w(px(480.))
        .p_5()
        .gap_3()
        .rounded_xl()
        .bg(palette.bg)
        .border_1()
        .border_color(palette.warning)
        .child(
            div()
                .text_base()
                .font_semibold()
                .text_color(palette.text_1)
                .child("Approve Completion Script?"),
        )
        .child(
            div()
                .p_2p5()
                .rounded_md()
                .bg(palette.surface_1)
                .text_xs()
                .text_color(palette.text_1)
                .child(format!("{command} {args}")),
        )
        .child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(
                    Button::new("script-decline")
                        .small()
                        .label("Decline")
                        .on_click(move |_, window, cx| on_decline(window, cx)),
                )
                .child(
                    Button::new("script-approve")
                        .primary()
                        .small()
                        .label("Approve & Run")
                        .on_click(move |_, window, cx| on_approve(window, cx)),
                ),
        )
}

pub fn render_shutdown_banner(
    seconds_left: u32,
    palette: RisukoPalette,
    on_cancel: Rc<dyn Fn(&mut App)>,
) -> impl IntoElement {
    h_flex()
        .w_full()
        .px_4()
        .py_2()
        .bg(palette.warning)
        .items_center()
        .justify_between()
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(gpui_kit::black())
                .child(format!(
                    "All downloads complete. System will shut down in {seconds_left}s."
                )),
        )
        .child(
            Button::new("cancel-shutdown")
                .small()
                .label("Cancel Shutdown")
                .on_click(move |_, _, cx| on_cancel(cx)),
        )
}
