use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, point, px, relative, rgba, Animation, AnimationExt as _, App, BoxShadow, Div,
    InteractiveElement as _, IntoElement, ParentElement as _, StatefulInteractiveElement as _,
    Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::current_year;

use crate::shell::os_services;
use crate::ui::action::{Dispatch, ModalAction, WorkspaceAction};
use crate::ui::motion::risuko_ease_out;
use crate::ui::spacing::{gap, inset};
use crate::ui::theme::{mono_font_family, sp, RisukoPalette};
use crate::ui::widgets::{pill_badge, BtnSize, IconBtn, UiBtn};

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

pub struct AboutProps<'a> {
    pub engine_version: &'a str,
    pub enabled_features: &'a [String],
    pub update: &'a AboutUpdateState,
    pub copied: bool,
}

fn update_button_spec(update: &AboutUpdateState, t: &I18n) -> (String, IconName, bool) {
    match update {
        AboutUpdateState::Checking => (t.t("app.update-checking"), IconName::LoaderCircle, true),
        AboutUpdateState::Downloading(_) => {
            (t.t("app.update-download"), IconName::LoaderCircle, true)
        }
        AboutUpdateState::Downloaded(_) => {
            (t.t("app.update-download"), IconName::CircleCheck, false)
        }
        AboutUpdateState::UpToDate => (t.t("app.update-unavailable"), IconName::CircleCheck, false),
        AboutUpdateState::Available { .. } | AboutUpdateState::Confirming { .. } => {
            (t.t("app.update-available"), IconName::RefreshCw, false)
        }
        AboutUpdateState::Idle | AboutUpdateState::Failed(_) => {
            (t.t("about.check-updates"), IconName::RefreshCw, false)
        }
    }
}

fn render_about_footer(
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> gpui_kit::Div {
    let year = current_year();
    let d_brand = dispatch.clone();
    let mut links = h_flex().flex_row_dir(cx).gap(gap::GROUP).items_center();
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
                .text_size(sp(11.5))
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

    h_flex()
        .flex_row_dir(cx)
        .justify_between()
        .items_center()
        .gap(gap::GROUP)
        .px(inset::DIALOG)
        .py(inset::WELL)
        .rounded_b(px(9.))
        .bg(palette.surface_1)
        .border_t_1()
        .border_color(palette.border)
        .child(
            div()
                .id("about-brand-link")
                .cursor_pointer()
                .text_size(sp(11.5))
                .font_medium()
                .text_color(palette.text_2)
                .hover(|s| s.text_color(palette.primary))
                .on_click(move |_, w, cx| {
                    d_brand(
                        WorkspaceAction::Modal(ModalAction::OpenUrl(
                            "https://risuko.app".to_string(),
                        )),
                        w,
                        cx,
                    )
                })
                .child(format!("© {year} Risuko")),
        )
        .child(links)
}

fn render_about_header(
    version: &str,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Div {
    let mono = mono_font_family();
    let logo_shadow = vec![BoxShadow {
        color: if palette.is_dark {
            rgba(0x00000040).into()
        } else {
            rgba(0x00000018).into()
        },
        offset: point(px(0.), px(4.)),
        blur_radius: px(10.),
        spread_radius: px(0.),
        inset: false,
    }];
    let logo_box = h_flex()
        .size(px(60.))
        .flex_shrink_0()
        .items_center()
        .justify_center()
        .child(if cx.reduce_motion() {
            h_flex()
                .size(px(60.))
                .rounded(px(16.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border_strong)
                .shadow(logo_shadow)
                .items_center()
                .justify_center()
                .child(img("logo.svg").size(px(38.)))
                .into_any_element()
        } else {
            h_flex()
                .rounded(px(16.))
                .bg(palette.surface_1)
                .border_1()
                .border_color(palette.border_strong)
                .shadow(logo_shadow)
                .items_center()
                .justify_center()
                .with_animation(
                    "about-logo-pop",
                    Animation::new(Duration::from_millis(420)).with_easing(risuko_ease_out()),
                    |el, p| {
                        let scale = 0.86 + 0.14 * p;
                        el.size(px(60. * scale))
                            .opacity(p)
                            .child(img("logo.svg").size(px(38. * scale)))
                    },
                )
                .into_any_element()
        });
    let d_cls = dispatch.clone();
    h_flex()
        .flex_row_dir(cx)
        .relative()
        .pt(inset::DIALOG)
        .pb(inset::CARD)
        .ps(inset::DIALOG, cx)
        .pe(inset::WELL + px(28.) + gap::BOUND, cx)
        .items_center()
        .gap(gap::GROUP)
        .overflow_hidden()
        .border_b_1()
        .border_color(palette.border)
        .child(
            div()
                .absolute()
                .top(inset::WELL)
                .inset_e(inset::WELL, cx)
                .child(
                    IconBtn::new("about-close-x", IconName::X)
                        .tooltip(t.t("window.close"))
                        .on_click(move |_, w, cx| {
                            d_cls(WorkspaceAction::Modal(ModalAction::Close), w, cx);
                        })
                        .render(palette),
                ),
        )
        .child(logo_box)
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(gap::BOUND)
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .items_center()
                        .gap(gap::PEER)
                        .child(
                            div()
                                .text_size(sp(20.))
                                .line_height(relative(1.15))
                                .font_bold()
                                .text_color(palette.text_1)
                                .child("Risuko"),
                        )
                        .child(
                            pill_badge(format!("v{version}"), palette.text_2, palette.surface_2)
                                .font_family(mono),
                        ),
                )
                .child(
                    div()
                        .text_size(sp(12.5))
                        .line_height(relative(1.45))
                        .text_color(palette.text_2)
                        .child(t.t("about.tagline")),
                ),
        )
}

fn render_about_specs(
    engine_version: &str,
    enabled_features: &[String],
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let mono = mono_font_family();
    let eng_ver = if engine_version.trim().is_empty() {
        "--"
    } else {
        engine_version
    };
    let mut chips = h_flex().flex_row_dir(cx).flex_wrap().gap(gap::BOUND);
    for feat in enabled_features {
        chips = chips
            .child(pill_badge(feat.clone(), palette.text_2, palette.surface_2).font_family(mono));
    }
    v_flex()
        .rounded(px(8.))
        .bg(palette.surface_1)
        .border_1()
        .border_color(palette.border)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .justify_between()
                .items_center()
                .px(inset::WELL)
                .py(inset::CONTROL)
                .text_size(sp(12.))
                .child(
                    div()
                        .text_color(palette.text_2)
                        .child(t.t("about.engine-version")),
                )
                .child(
                    div()
                        .font_family(mono)
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(eng_ver.to_string()),
                ),
        )
        .when(!enabled_features.is_empty(), |box_el| {
            box_el.child(
                v_flex()
                    .px(inset::WELL)
                    .py(inset::CONTROL)
                    .gap(gap::PEER)
                    .border_t_1()
                    .border_dashed()
                    .border_color(palette.border)
                    .child(
                        div()
                            .text_size(sp(11.5))
                            .text_color(palette.text_2)
                            .child(t.t("about.features")),
                    )
                    .child(chips),
            )
        })
}

pub fn render_about_dialog(
    props: AboutProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let version = env!("CARGO_PKG_VERSION");
    let show_updater = !os_services::updates_via_package_manager();
    let (upd_label, upd_icon, upd_busy) = update_button_spec(props.update, t);
    let d_upd = dispatch.clone();
    let d_cp = dispatch.clone();

    v_flex()
        .id("about-dialog")
        .w(px(420.))
        .rounded(px(10.))
        .bg(palette.bg)
        .border_1()
        .border_color(palette.border_strong)
        .shadow_lg()
        .overflow_hidden()
        .child(render_about_header(version, t, palette, dispatch, cx))
        .child(
            v_flex()
                .px(inset::DIALOG)
                .py(inset::CARD)
                .gap(gap::GROUP)
                .child(render_about_specs(
                    props.engine_version,
                    props.enabled_features,
                    t,
                    palette,
                    cx,
                ))
                .child(
                    h_flex()
                        .flex_row_dir(cx)
                        .w_full()
                        .gap(gap::PEER)
                        .when(show_updater, |row| {
                            row.child(
                                div().flex_1().child(
                                    UiBtn::new("about-updates", upd_label)
                                        .soft()
                                        .size(BtnSize::Md)
                                        .icon(upd_icon)
                                        .loading(upd_busy)
                                        .on_click(move |_, w, cx| {
                                            d_upd(
                                                WorkspaceAction::Modal(ModalAction::CheckUpdates),
                                                w,
                                                cx,
                                            );
                                        })
                                        .render(palette, cx),
                                ),
                            )
                        })
                        .child(
                            div().flex_1().child(
                                UiBtn::new(
                                    "about-copy-info",
                                    t.t(if props.copied {
                                        "about.copied"
                                    } else {
                                        "about.copy-info"
                                    }),
                                )
                                .size(BtnSize::Md)
                                .icon(if props.copied {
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
                        ),
                ),
        )
        .child(render_about_footer(t, palette, dispatch, cx))
        .test_support()
}
