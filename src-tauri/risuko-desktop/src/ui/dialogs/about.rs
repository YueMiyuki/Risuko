use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::{div, px, IntoElement, ParentElement as _, Styled as _};

use crate::shell::os_services;
use crate::ui::theme::RisukoPalette;
use crate::ui::UiAction;

pub fn render_about_dialog(
    palette: RisukoPalette,
    update_status: Option<String>,
    on_check_updates: UiAction,
    on_close: UiAction,
) -> impl IntoElement {
    v_flex()
        .w(px(420.))
        .p_6()
        .rounded_xl()
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .gap_4()
        .child(
            v_flex()
                .gap_1()
                .child(
                    div()
                        .text_xl()
                        .font_bold()
                        .text_color(palette.text_1)
                        .child(format!("Risuko v{}", env!("CARGO_PKG_VERSION"))),
                )
                .child(
                    div()
                        .text_xs()
                        .text_color(palette.text_2)
                        .child("Native Rust + GPUI GPU-Accelerated Download Manager"),
                ),
        )
        .child(
            h_flex()
                .gap_2()
                .child(
                    Button::new("about-website")
                        .small()
                        .label("Website")
                        .on_click(|_, _, _| {
                            let _ = os_services::open_url("https://risuko.app");
                        }),
                )
                .child(
                    Button::new("about-docs")
                        .small()
                        .label("Docs")
                        .on_click(|_, _, _| {
                            let _ = os_services::open_url("https://risuko.app/docs");
                        }),
                )
                .child(
                    Button::new("about-updates")
                        .small()
                        .label("Check for Updates")
                        .on_click(move |_, window, cx| on_check_updates(window, cx)),
                ),
        )
        .child(
            div()
                .text_xs()
                .text_color(palette.primary)
                .child(update_status.unwrap_or_default()),
        )
        .child(
            h_flex().justify_end().child(
                Button::new("about-close")
                    .primary()
                    .small()
                    .label("Close")
                    .on_click(move |_, window, cx| on_close(window, cx)),
            ),
        )
}
