use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, hsla, px, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::shell::os_services;
use crate::ui::theme::RisukoPalette;
use crate::ui::UiAction;

pub fn render_legal_gate(
    t: &I18n,
    palette: RisukoPalette,
    terms_focus: &FocusHandle,
    privacy_focus: &FocusHandle,
    on_accept: UiAction,
    on_decline: UiAction,
) -> impl IntoElement {
    div()
        .id("legal-gate-overlay")
        .absolute()
        .inset_0()
        .occlude()
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .flex()
        .items_center()
        .justify_center()
        .bg(hsla(0.0, 0.0, 0.0, 0.55))
        .child(
            v_flex()
                .w(px(480.))
                .p(px(24.))
                .rounded(px(8.))
                .bg(palette.bg)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_xl()
                .gap(px(14.))
                .child(
                    div()
                        .text_size(px(16.))
                        .font_semibold()
                        .text_color(palette.text_1)
                        .child(t.t("app.legal-title")),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(palette.text_2)
                        .child(t.t("app.legal-body")),
                )
                .child(
                    h_flex()
                        .gap(px(12.))
                        .text_size(px(12.))
                        .text_color(palette.primary)
                        .child(
                            div()
                                .id("legal-terms-link")
                                .track_focus(terms_focus)
                                .cursor_pointer()
                                .on_click(|_, _, _| {
                                    let _ = os_services::open_url("https://risuko.app/legal/terms");
                                })
                                .on_key_down(|ev: &KeyDownEvent, _, cx| {
                                    if matches!(
                                        ev.keystroke.key.to_ascii_lowercase().as_str(),
                                        "enter" | "space" | " "
                                    ) {
                                        cx.stop_propagation();
                                        let _ =
                                            os_services::open_url("https://risuko.app/legal/terms");
                                    }
                                })
                                .child(t.t("app.legal-terms")),
                        )
                        .child(
                            div()
                                .id("legal-privacy-link")
                                .track_focus(privacy_focus)
                                .cursor_pointer()
                                .on_click(|_, _, _| {
                                    let _ =
                                        os_services::open_url("https://risuko.app/legal/privacy");
                                })
                                .on_key_down(|ev: &KeyDownEvent, _, cx| {
                                    if matches!(
                                        ev.keystroke.key.to_ascii_lowercase().as_str(),
                                        "enter" | "space" | " "
                                    ) {
                                        cx.stop_propagation();
                                        let _ = os_services::open_url(
                                            "https://risuko.app/legal/privacy",
                                        );
                                    }
                                })
                                .child(t.t("app.legal-privacy")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(t.t("app.legal-agree-note")),
                )
                .child(
                    h_flex()
                        .justify_end()
                        .gap(px(8.))
                        .mt(px(4.))
                        .child(
                            h_flex()
                                .id("legal-decline")
                                .h(px(32.))
                                .px(px(14.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(palette.border_strong)
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .text_color(palette.text_1)
                                .hover(|s| s.bg(palette.surface_2))
                                .on_click(move |_, window, cx| on_decline(window, cx))
                                .child(t.t("app.quit")),
                        )
                        .child(
                            h_flex()
                                .id("legal-accept")
                                .h(px(32.))
                                .px(px(16.))
                                .rounded(px(6.))
                                .bg(palette.primary)
                                .hover(|s| s.bg(palette.primary_hover))
                                .items_center()
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(gpui_kit::white())
                                .on_click(move |_, window, cx| on_accept(window, cx))
                                .child(t.t("app.legal-agree"))
                                .test_support(),
                        ),
                ),
        )
        .test_support()
}
