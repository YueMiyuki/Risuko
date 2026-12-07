use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, px, rgba, Animation, AnimationExt as _, App, Div, InteractiveElement as _,
    IntoElement, ParentElement as _, StatefulInteractiveElement as _, Styled as _,
    TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::ui::action::{Dispatch, ModalAction, WorkspaceAction};
use crate::ui::motion::risuko_ease_out;
use crate::ui::theme::RisukoPalette;
use crate::ui::widgets::{pill_badge, status_banner, IconBtn, UiBtn};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AboutUpdateState {
    Idle,
    Checking,
    Confirming { version: String, url: String },
    Available { version: String, url: String },
    Downloading(String),
    Downloaded(String),
    UpToDate,
    Failed(String),
}

fn render_update_banner(
    t: &I18n,
    palette: RisukoPalette,
    update: &AboutUpdateState,
    dispatch: &Dispatch,
    cx: &App,
) -> Option<gpui_kit::AnyElement> {
    match update {
        AboutUpdateState::Idle => None,
        AboutUpdateState::Checking => {
            Some(status_banner(t.t("app.update-checking"), false, palette).into_any_element())
        }
        AboutUpdateState::Downloading(msg) | AboutUpdateState::Downloaded(msg) => {
            Some(status_banner(msg.clone(), false, palette).into_any_element())
        }
        AboutUpdateState::UpToDate => {
            Some(status_banner(t.t("app.update-unavailable"), false, palette).into_any_element())
        }
        AboutUpdateState::Failed(msg) => {
            Some(status_banner(msg.clone(), true, palette).into_any_element())
        }
        AboutUpdateState::Available { version: v, url }
        | AboutUpdateState::Confirming { version: v, url } => {
            let d = dispatch.clone();
            let u = url.clone();
            Some(
                h_flex()
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(6.))
                    .bg(palette.primary_soft)
                    .border_1()
                    .border_color(palette.primary_selected_border)
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(palette.primary)
                            .child(format!("{}: v{v}", t.t("app.update-available"))),
                    )
                    .child(
                        UiBtn::new("about-open-update", t.t("app.update-download"))
                            .primary()
                            .on_click(move |_, w, cx| {
                                d(
                                    WorkspaceAction::Modal(ModalAction::OpenUpdateUrl(u.clone())),
                                    w,
                                    cx,
                                );
                            })
                            .render(palette, cx),
                    )
                    .into_any_element(),
            )
        }
    }
}

fn render_about_links(t: &I18n, palette: RisukoPalette, dispatch: &Dispatch) -> gpui_kit::Div {
    let mut links = h_flex().justify_center().gap(px(14.)).pt(px(4.));
    for (id, label, url) in [
        (
            "about-gh",
            "GitHub".to_string(),
            "https://github.com/YueMiyuki/Risuko",
        ),
        (
            "about-rel",
            t.t("about.release"),
            "https://github.com/YueMiyuki/Risuko/releases",
        ),
        (
            "about-sup",
            t.t("about.support"),
            "https://github.com/YueMiyuki/Risuko/issues",
        ),
        (
            "about-lic",
            t.t("about.license"),
            "https://github.com/YueMiyuki/Risuko/blob/main/LICENSE",
        ),
    ] {
        let d = dispatch.clone();
        links = links.child(
            div()
                .id(id)
                .cursor_pointer()
                .text_size(px(11.5))
                .text_color(palette.text_3)
                .hover(|s| s.text_color(palette.primary))
                .on_click(move |_, w, cx| {
                    d(
                        WorkspaceAction::Modal(ModalAction::OpenUrl(url.to_string())),
                        w,
                        cx,
                    )
                })
                .child(label),
        );
    }
    links
}

fn render_about_header(
    version: &str,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Div {
    let logo_box = h_flex()
        .size(px(60.))
        .items_center()
        .justify_center()
        .child(if cx.reduce_motion() {
            h_flex()
                .size(px(60.))
                .rounded(px(16.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_md()
                .items_center()
                .justify_center()
                .child(img("logo.svg").size(px(40.)))
                .into_any_element()
        } else {
            h_flex()
                .rounded(px(16.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_md()
                .items_center()
                .justify_center()
                .with_animation(
                    "about-logo-pop",
                    Animation::new(Duration::from_millis(420)).with_easing(risuko_ease_out()),
                    |el, p| {
                        let scale = 0.86 + 0.14 * p;
                        el.size(px(60. * scale))
                            .opacity(p)
                            .child(img("logo.svg").size(px(40. * scale)))
                    },
                )
                .into_any_element()
        });
    let d_cls = dispatch.clone();
    v_flex()
        .relative()
        .pt(px(24.))
        .pb(px(18.))
        .px(px(24.))
        .items_center()
        .gap(px(8.))
        .bg(if palette.is_dark {
            rgba(0x818cf814)
        } else {
            rgba(0x818cf810)
        })
        .border_b_1()
        .border_color(palette.border)
        .child(
            div().absolute().top(px(12.)).right(px(12.)).child(
                IconBtn::new("about-close-x", IconName::X)
                    .on_click(move |_, w, cx| {
                        d_cls(WorkspaceAction::Modal(ModalAction::Close), w, cx);
                    })
                    .render(palette),
            ),
        )
        .child(logo_box)
        .child(
            h_flex()
                .items_center()
                .gap(px(8.))
                .mt(px(4.))
                .child(
                    div()
                        .text_size(px(21.))
                        .font_bold()
                        .text_color(palette.text_1)
                        .child("Risuko"),
                )
                .child(pill_badge(
                    format!("v{version}"),
                    palette.text_2,
                    palette.surface_2,
                )),
        )
        .child(
            div()
                .text_size(px(12.5))
                .text_color(palette.text_2)
                .child(t.t("about.tagline")),
        )
}

pub fn render_about_dialog(
    t: &I18n,
    palette: RisukoPalette,
    update: &AboutUpdateState,
    copied: bool,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let version = env!("CARGO_PKG_VERSION");
    let mut chips = h_flex().flex_wrap().gap(px(5.)).justify_center();
    for feat in [
        "HTTP/2",
        "BitTorrent v1/v2",
        "eD2K/Kad",
        "FTP/SFTP",
        "Usenet/PAR2",
        "HLS/M3U8",
        "P2P Share",
    ] {
        chips = chips.child(pill_badge(feat, palette.text_2, palette.surface_2));
    }

    let checking = matches!(
        update,
        AboutUpdateState::Checking
            | AboutUpdateState::Confirming { .. }
            | AboutUpdateState::Downloading(_)
    );
    let update_banner = render_update_banner(t, palette, update, dispatch, cx);
    let d_upd = dispatch.clone();
    let d_cp = dispatch.clone();

    v_flex()
        .id("about-dialog")
        .w(px(420.))
        .rounded(px(8.))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
        .overflow_hidden()
        .child(render_about_header(version, t, palette, dispatch, cx))
        .child(
            v_flex()
                .px(px(24.))
                .py(px(16.))
                .gap(px(12.))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .px(px(12.))
                        .py(px(8.))
                        .rounded(px(8.))
                        .bg(palette.surface_1)
                        .border_1()
                        .border_color(palette.border)
                        .text_size(px(12.))
                        .child(
                            div()
                                .text_color(palette.text_2)
                                .child(t.t("about.engine-version")),
                        )
                        .child(
                            div()
                                .font_medium()
                                .text_color(palette.text_1)
                                .child(format!("v{version}")),
                        ),
                )
                .child(chips)
                .when_some(update_banner, |el, b| el.child(b))
                .child(
                    h_flex()
                        .gap(px(8.))
                        .justify_center()
                        .child(
                            UiBtn::new("about-updates", t.t("about.check-updates"))
                                .icon(IconName::RefreshCw)
                                .loading(checking)
                                .on_click(move |_, w, cx| {
                                    d_upd(WorkspaceAction::Modal(ModalAction::CheckUpdates), w, cx);
                                })
                                .render(palette, cx),
                        )
                        .child(
                            UiBtn::new(
                                "about-copy-info",
                                t.t(if copied {
                                    "about.copied"
                                } else {
                                    "about.copy-info"
                                }),
                            )
                            .icon(if copied {
                                IconName::Check
                            } else {
                                IconName::Copy
                            })
                            .test_support()
                            .on_click(move |_, w, cx| {
                                d_cp(WorkspaceAction::Modal(ModalAction::CopyAboutInfo), w, cx);
                            })
                            .render(palette, cx),
                        ),
                )
                .child(render_about_links(t, palette, dispatch)),
        )
        .test_support()
}
