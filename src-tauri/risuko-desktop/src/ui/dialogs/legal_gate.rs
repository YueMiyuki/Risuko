use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, InteractiveElement as _, IntoElement, ParentElement as _, Styled as _,
    TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::ui::theme::RisukoPalette;
use crate::ui::UiAction;

pub fn render_legal_gate(
    t: &I18n,
    palette: RisukoPalette,
    on_accept: UiAction,
    on_decline: UiAction,
) -> impl IntoElement {
    div()
        .id("legal-gate-overlay")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.55))
        .child(
            v_flex()
                .w(px(500.))
                .p_6()
                .rounded_xl()
                .bg(palette.bg)
                .border_1()
                .border_color(palette.border)
                .gap_4()
                .child(
                    div()
                        .text_lg()
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child("Welcome to Risuko"),
                )
                .child(
                    div()
                        .text_sm()
                        .text_color(palette.text_2)
                        .child("Risuko is an open-source multi-protocol download manager. Please ensure you have the legal right to download, share, and store any content accessed with this application."),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(
                            Button::new("legal-decline")
                                .label(t.t("app.quit"))
                                .on_click(move |_, window, cx| on_decline(window, cx)),
                        )
                        .child(
                            Button::new("legal-accept")
                                .primary()
                                .label("I Agree & Continue")
                                .on_click(move |_, window, cx| on_accept(window, cx)),
                        ),
                ),
        )
        .test_support()
}
