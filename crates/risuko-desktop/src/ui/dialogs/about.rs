use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, px, rgba, Animation, AnimationExt as _, App, InteractiveElement as _, IntoElement,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;

use crate::shell::os_services;
use crate::ui::motion::{risuko_ease_out, spinning_icon};
use crate::ui::theme::RisukoPalette;
use crate::ui::UiAction;

#[allow(clippy::too_many_arguments)]
pub fn render_about_dialog(
    t: &I18n,
    palette: RisukoPalette,
    update_status: Option<String>,
    copied: bool,
    on_check_updates: UiAction,
    on_copy_info: UiAction,
    on_close: UiAction,
    cx: &App,
) -> impl IntoElement {
    let version = env!("CARGO_PKG_VERSION");
    let features = [
        "HTTP/2",
        "BitTorrent v1/v2",
        "eD2K/Kad",
        "FTP/SFTP",
        "Usenet/PAR2",
        "HLS/M3U8",
        "P2P Share",
    ];
    let mut chips = h_flex().flex_wrap().gap(px(5.)).justify_center();
    for feat in features {
        chips = chips.child(
            div()
                .px(px(7.))
                .py(px(2.))
                .rounded(px(4.))
                .bg(palette.surface_2)
                .text_size(px(10.5))
                .text_color(palette.text_2)
                .child(feat),
        );
    }

    let logo_box = h_flex().size(px(60.)).justify_center().child(
        h_flex()
            .rounded(px(16.))
            .bg(palette.surface_1)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_md()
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
            ),
    );

    let checking = update_status.as_deref() == Some(t.t("app.update-checking").as_str());
    v_flex()
        .id("about-dialog")
        .w(px(420.))
        .rounded(px(8.))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
        .overflow_hidden()
        .child(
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
                    h_flex()
                        .id("about-close-x")
                        .absolute()
                        .top(px(12.))
                        .right(px(12.))
                        .w(px(26.))
                        .h(px(26.))
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .text_color(palette.text_3)
                        .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                        .on_click(move |_, window, cx| on_close(window, cx))
                        .child(Icon::new(IconName::X).size(px(14.))),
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
                        .child(
                            div()
                                .px(px(7.))
                                .py(px(2.))
                                .rounded(px(5.))
                                .bg(palette.surface_2)
                                .text_size(px(11.))
                                .font_medium()
                                .text_color(palette.text_2)
                                .child(format!("v{version}")),
                        ),
                )
                .child(
                    div()
                        .text_size(px(12.5))
                        .text_color(palette.text_2)
                        .child(t.t("about.tagline")),
                ),
        )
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
                                .child(format!("risuko-engine v{version}")),
                        ),
                )
                .child(
                    v_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(
                            div()
                                .text_size(px(11.))
                                .font_medium()
                                .text_color(palette.text_3)
                                .child(t.t("about.features")),
                        )
                        .child(chips),
                )
                .child(
                    h_flex()
                        .gap(px(8.))
                        .mt(px(4.))
                        .child(
                            h_flex()
                                .id("about-updates")
                                .flex_1()
                                .h(px(32.))
                                .rounded(px(6.))
                                .bg(palette.primary)
                                .hover(|s| s.bg(palette.primary_hover))
                                .items_center()
                                .justify_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(gpui_kit::white())
                                .on_click(move |_, window, cx| on_check_updates(window, cx))
                                .child(if checking {
                                    spinning_icon(
                                        IconName::RefreshCw,
                                        px(13.),
                                        gpui_kit::white(),
                                        "about-upd-spin",
                                        cx,
                                    )
                                } else {
                                    Icon::new(IconName::RefreshCw)
                                        .size(px(13.))
                                        .into_any_element()
                                })
                                .child(t.t("about.check-updates")),
                        )
                        .child(
                            h_flex()
                                .id("about-copy-info")
                                .flex_1()
                                .h(px(32.))
                                .rounded(px(6.))
                                .border_1()
                                .border_color(palette.border_strong)
                                .bg(palette.bg)
                                .hover(|s| s.bg(palette.surface_2))
                                .items_center()
                                .justify_center()
                                .gap(px(6.))
                                .cursor_pointer()
                                .text_size(px(12.5))
                                .font_medium()
                                .text_color(palette.text_1)
                                .on_click(move |_, window, cx| on_copy_info(window, cx))
                                .child(
                                    Icon::new(if copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    })
                                    .size(px(13.)),
                                )
                                .child(if copied {
                                    t.t("about.copied")
                                } else {
                                    t.t("about.copy-info")
                                }),
                        ),
                )
                .when_some(update_status, |col, st| {
                    col.child(
                        div()
                            .text_size(px(11.5))
                            .text_color(palette.primary)
                            .text_center()
                            .child(st),
                    )
                }),
        )
        .child(
            h_flex()
                .px(px(20.))
                .py(px(12.))
                .border_t_1()
                .border_color(palette.border)
                .bg(palette.surface_1)
                .items_center()
                .justify_between()
                .text_size(px(11.))
                .text_color(palette.text_3)
                .child("© 2026 Risuko")
                .child(
                    h_flex()
                        .gap(px(8.))
                        .child(footer_link(
                            "about-gh",
                            "GitHub",
                            "https://github.com/YueMiyuki/Risuko",
                            palette,
                        ))
                        .child("·")
                        .child(footer_link(
                            "about-rel",
                            &t.t("about.release"),
                            "https://github.com/YueMiyuki/Risuko/releases",
                            palette,
                        ))
                        .child("·")
                        .child(footer_link(
                            "about-sup",
                            &t.t("about.support"),
                            "https://github.com/YueMiyuki/Risuko/issues",
                            palette,
                        ))
                        .child("·")
                        .child(footer_link(
                            "about-lic",
                            &t.t("about.license"),
                            "https://github.com/YueMiyuki/Risuko/blob/dev/LICENSE",
                            palette,
                        )),
                ),
        )
        .test_support()
}

fn footer_link(
    id: &'static str,
    label: &str,
    url: &'static str,
    palette: RisukoPalette,
) -> impl IntoElement {
    div()
        .id(id)
        .cursor_pointer()
        .hover(|s| s.text_color(palette.text_1))
        .on_click(move |_, _, _| {
            let _ = os_services::open_url(url);
        })
        .child(label.to_string())
}
