use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, img, px, App, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::ui::action::{Dispatch, ModalAction, WorkspaceAction};
use crate::ui::theme::RisukoPalette;
use crate::ui::widgets::UiBtn;

fn legal_link(
    id: &'static str,
    focus: &FocusHandle,
    label: String,
    url: &'static str,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> impl IntoElement {
    let d_click = dispatch.clone();
    let d_key = dispatch.clone();
    div()
        .id(id)
        .track_focus(focus)
        .cursor_pointer()
        .text_size(px(12.5))
        .font_medium()
        .text_color(palette.primary)
        .hover(|s| s.opacity(0.8))
        .on_click(move |_, w, cx| {
            d_click(
                WorkspaceAction::Modal(ModalAction::OpenUrl(url.to_string())),
                w,
                cx,
            )
        })
        .on_key_down(move |ev: &KeyDownEvent, w, cx| {
            if ev.keystroke.key.eq_ignore_ascii_case("enter")
                || ev.keystroke.key.eq_ignore_ascii_case("space")
            {
                d_key(
                    WorkspaceAction::Modal(ModalAction::OpenUrl(url.to_string())),
                    w,
                    cx,
                );
            }
        })
        .child(label)
}

pub fn render_legal_gate(
    t: &I18n,
    palette: RisukoPalette,
    terms_focus: &FocusHandle,
    privacy_focus: &FocusHandle,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d_dec = dispatch.clone();
    let d_acc = dispatch.clone();
    div()
        .id("legal-gate-overlay")
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .bg(gpui_kit::hsla(0.0, 0.0, 0.0, 0.55))
        .occlude()
        .child(
            v_flex()
                .w(px(420.))
                .p(px(24.))
                .gap(px(14.))
                .rounded(px(10.))
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_xl()
                .items_center()
                .child(img("logo.svg").size(px(44.)))
                .child(
                    div()
                        .text_size(px(18.))
                        .font_bold()
                        .text_color(palette.text_1)
                        .child(t.t("app.legal-title")),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(palette.text_2)
                        .text_center()
                        .child(t.t("app.legal-body")),
                )
                .child(
                    h_flex()
                        .gap(px(16.))
                        .child(legal_link(
                            "legal-terms-link",
                            terms_focus,
                            t.t("app.legal-terms"),
                            "https://risuko.app/legal/terms",
                            palette,
                            dispatch,
                        ))
                        .child(legal_link(
                            "legal-privacy-link",
                            privacy_focus,
                            t.t("app.legal-privacy"),
                            "https://risuko.app/legal/privacy",
                            palette,
                            dispatch,
                        )),
                )
                .child(
                    div()
                        .text_size(px(11.5))
                        .text_color(palette.text_3)
                        .child(t.t("app.legal-agree-note")),
                )
                .child(
                    h_flex()
                        .w_full()
                        .justify_end()
                        .gap(px(8.))
                        .pt(px(6.))
                        .child(
                            UiBtn::new("legal-decline", t.t("app.quit"))
                                .on_click(move |_, w, cx| {
                                    d_dec(WorkspaceAction::Modal(ModalAction::DeclineLegal), w, cx)
                                })
                                .render(palette, cx),
                        )
                        .child(
                            UiBtn::new("legal-accept", t.t("app.legal-agree"))
                                .primary()
                                .test_support()
                                .on_click(move |_, w, cx| {
                                    d_acc(WorkspaceAction::Modal(ModalAction::AcceptLegal), w, cx)
                                })
                                .render(palette, cx),
                        ),
                ),
        )
        .test_support()
}
