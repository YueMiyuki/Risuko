use gpui_kit::assets::IconName;
use gpui_kit::base::{FocusTrapElement as _, LayoutDirection, LogicalStyledExt as _};
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::{
    div, px, App, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::ui::action::{Dispatch, ModalAction, WorkspaceAction};
use crate::ui::motion::{mo_enter, rtl_icon, EnterPreset};
use crate::ui::paragraph::paragraph;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{sp, RisukoPalette};

pub struct LegalGateFocus<'a> {
    pub card: &'a FocusHandle,
    pub terms: &'a FocusHandle,
    pub privacy: &'a FocusHandle,
    pub agree: &'a FocusHandle,
}

fn legal_link(
    id: &'static str,
    focus: &FocusHandle,
    label: String,
    url: &'static str,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d_click = dispatch.clone();
    let d_key = dispatch.clone();
    h_flex()
        .id(id)
        .flex_row_dir(cx)
        .track_focus(focus)
        .items_center()
        .gap(gap::BOUND)
        .px(inset::CARD)
        .py(inset::CONTROL)
        .rounded(px(6.))
        .border_1()
        .border_color(palette.border)
        .bg(palette.surface_2)
        .cursor_pointer()
        .text_size(sp(13.))
        .font_medium()
        .text_color(palette.text_1)
        .focus_visible(move |s| s.border_2().border_color(palette.primary))
        .hover(|s| s.bg(palette.surface_1).border_color(palette.border_strong))
        .active(|s| s.bg(palette.border))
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
                cx.stop_propagation();
                d_key(
                    WorkspaceAction::Modal(ModalAction::OpenUrl(url.to_string())),
                    w,
                    cx,
                );
            }
        })
        .child(label)
        .child(
            rtl_icon(IconName::ExternalLink, LayoutDirection::global(cx).is_rtl())
                .size(px(13.))
                .text_color(palette.text_2),
        )
}

pub fn render_legal_gate(
    t: &I18n,
    palette: RisukoPalette,
    focus: LegalGateFocus<'_>,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d_acc_click = dispatch.clone();
    let d_acc_key = dispatch.clone();
    let card = v_flex()
        .id("legal-gate-card")
        .w(px(440.))
        .p(inset::PAGE)
        .rounded(px(12.))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border)
        .shadow_xl()
        .focus_trap("legal-gate-focus", focus.card)
        .on_key_down(|ev: &KeyDownEvent, _, cx| {
            if ev.keystroke.key.eq_ignore_ascii_case("escape") {
                cx.stop_propagation();
            }
        })
        .child(
            div()
                .text_size(sp(20.))
                .font_bold()
                .text_color(palette.text_1)
                .child(t.t("app.legal-title")),
        )
        .child(
            div()
                .mt(gap::GROUP)
                .text_size(sp(14.))
                .text_color(palette.text_2)
                .child(paragraph(t.t("app.legal-body"))),
        )
        .child(
            h_flex()
                .flex_row_dir(cx)
                .flex_wrap()
                .mt(gap::SECTION)
                .gap(gap::GROUP)
                .child(legal_link(
                    "legal-terms-link",
                    focus.terms,
                    t.t("app.legal-terms"),
                    "https://risuko.app/legal/terms",
                    palette,
                    dispatch,
                    cx,
                ))
                .child(legal_link(
                    "legal-privacy-link",
                    focus.privacy,
                    t.t("app.legal-privacy"),
                    "https://risuko.app/legal/privacy",
                    palette,
                    dispatch,
                    cx,
                )),
        )
        .child(
            h_flex()
                .id("legal-accept")
                .track_focus(focus.agree)
                .w_full()
                .mt(gap::REGION)
                .py(inset::WELL)
                .rounded(px(6.))
                .bg(palette.primary)
                .text_color(palette.primary_fg)
                .text_size(sp(14.))
                .font_semibold()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .focus_visible(move |s| s.border_2().border_color(palette.text_1))
                .hover(|s| s.bg(palette.primary_hover))
                .active(|s| s.bg(palette.primary_active))
                .on_click(move |_, w, cx| {
                    d_acc_click(WorkspaceAction::Modal(ModalAction::AcceptLegal), w, cx)
                })
                .on_key_down(move |ev: &KeyDownEvent, w, cx| {
                    if ev.keystroke.key.eq_ignore_ascii_case("enter")
                        || ev.keystroke.key.eq_ignore_ascii_case("space")
                    {
                        cx.stop_propagation();
                        d_acc_key(WorkspaceAction::Modal(ModalAction::AcceptLegal), w, cx);
                    }
                })
                .child(t.t("app.legal-agree"))
                .test_support(),
        )
        .child(
            div()
                .w_full()
                .mt(gap::GROUP)
                .text_center()
                .text_size(sp(12.))
                .text_color(palette.text_3)
                .child(t.t("app.legal-agree-note")),
        );

    div()
        .id("legal-gate-overlay")
        .absolute()
        .inset_0()
        .p(inset::DIALOG)
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.bg.opacity(0.84))
        .occlude()
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .child(mo_enter(card, "legal-gate-in", EnterPreset::Fade, cx))
        .test_support()
}
