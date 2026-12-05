use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, px, App, InteractiveElement as _, IntoElement, ParentElement as _,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{TaskCounts, TaskViewFilter};

use super::motion::{glide_pill, smooth_f32, smooth_px};
use super::theme::RisukoPalette;
use super::{BoxUiAction, BoxUiActionArg, NavSection};

#[derive(Clone)]
pub struct SidebarProps {
    pub collapsed: bool,
    pub section: NavSection,
    pub filter: TaskViewFilter,
    pub last_top_pill_y: f32,
    pub last_bottom_pill_y: f32,
    pub counts: TaskCounts,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub engine_mode: EngineMode,
}

pub struct SidebarCallbacks {
    pub on_add_task: BoxUiAction,
    pub on_select_filter: BoxUiActionArg<TaskViewFilter>,
    pub on_select_section: BoxUiActionArg<NavSection>,
    pub on_toggle_engine_mode: BoxUiAction,
    pub on_open_about: BoxUiAction,
}

pub fn render_sidebar(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    cb: SidebarCallbacks,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let target_w = if props.collapsed { px(64.) } else { px(240.) };
    let width = smooth_px("sidebar-width", target_w, 200, window, cx);
    let rtl = t.is_rtl();

    let on_add = std::rc::Rc::new(cb.on_add_task);
    let on_filter = std::rc::Rc::new(cb.on_select_filter);
    let on_section = std::rc::Rc::new(cb.on_select_section);
    let on_engine_mode = std::rc::Rc::new(cb.on_toggle_engine_mode);
    let on_about = std::rc::Rc::new(cb.on_open_about);

    let filters: &[(TaskViewFilter, &str, &str, usize, IconName)] = &[
        (
            TaskViewFilter::All,
            "filter-all",
            "task.all",
            props.counts.all,
            IconName::LayoutList,
        ),
        (
            TaskViewFilter::Active,
            "filter-active",
            "task.active",
            props.counts.active,
            IconName::Play,
        ),
        (
            TaskViewFilter::Waiting,
            "filter-waiting",
            "task.waiting",
            props.counts.waiting,
            IconName::Pause,
        ),
        (
            TaskViewFilter::Completed,
            "filter-complete",
            "task.completed",
            props.counts.completed,
            IconName::CircleCheck,
        ),
        (
            TaskViewFilter::Stopped,
            "filter-stopped",
            "task.stopped",
            props.counts.stopped,
            IconName::Square,
        ),
        (
            TaskViewFilter::Scheduled,
            "filter-scheduled",
            "task.scheduled",
            props.counts.scheduled,
            IconName::Clock,
        ),
    ];

    let top_pill_target: Option<f32> = match props.section {
        NavSection::Tasks => {
            let idx = match props.filter {
                TaskViewFilter::All => 0,
                TaskViewFilter::Active => 1,
                TaskViewFilter::Waiting => 2,
                TaskViewFilter::Completed => 3,
                TaskViewFilter::Stopped => 4,
                TaskViewFilter::Scheduled => 5,
            };
            Some(idx as f32 * 31.0)
        }
        NavSection::Share => Some(199.0),
        NavSection::Health => Some(230.0),
        _ => None,
    };

    let bottom_pill_target: Option<f32> = match props.section {
        NavSection::Stats => Some(0.0),
        NavSection::Preferences => Some(31.0),
        _ => None,
    };

    let top_pill_y = glide_pill(
        "sidebar-top-pill-y",
        px(top_pill_target.unwrap_or(props.last_top_pill_y)),
        window,
        cx,
    );
    let top_pill_op = smooth_f32(
        "sidebar-top-pill-op",
        if top_pill_target.is_some() { 1.0 } else { 0.0 },
        150,
        window,
        cx,
    );
    let bottom_pill_y = glide_pill(
        "sidebar-bottom-pill-y",
        px(bottom_pill_target.unwrap_or(props.last_bottom_pill_y)),
        window,
        cx,
    );
    let bottom_pill_op = smooth_f32(
        "sidebar-bottom-pill-op",
        if bottom_pill_target.is_some() {
            1.0
        } else {
            0.0
        },
        150,
        window,
        cx,
    );

    let mut group1 = v_flex().gap(px(1.)).mb(px(14.));
    for &(flt, id, key, count, icon) in filters {
        let active = props.section == NavSection::Tasks && props.filter == flt;
        let on_filter = on_filter.clone();
        let label = t.t(key);
        let icon_color = if active {
            palette.primary
        } else {
            palette.text_3
        };
        let label_color = if active {
            palette.text_1
        } else {
            palette.text_2
        };

        let mut item = h_flex()
            .id(id)
            .h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .items_center()
            .when(props.collapsed, |el| el.justify_center())
            .when(!props.collapsed, |el| el.justify_between())
            .when(!active, |el| {
                el.hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
            })
            .on_click(move |_, window, cx| on_filter(flt, window, cx))
            .child(
                h_flex()
                    .gap(px(8.))
                    .items_center()
                    .min_w_0()
                    .child(
                        Icon::new(icon)
                            .size(px(15.))
                            .text_color(icon_color)
                            .flex_shrink_0(),
                    )
                    .when(!props.collapsed, |el| {
                        el.child(
                            div()
                                .text_size(px(13.))
                                .font_normal()
                                .text_color(label_color)
                                .truncate()
                                .child(label),
                        )
                    }),
            );

        if !props.collapsed && count > 0 {
            item = item.child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_3)
                    .flex_shrink_0()
                    .child(count.to_string()),
            );
        }
        group1 = group1.child(item.test_support());
    }

    let group2_items: &[(NavSection, &str, &str, IconName)] = &[
        (
            NavSection::Share,
            "nav-share",
            "app.nav-share",
            IconName::Share2,
        ),
        (
            NavSection::Health,
            "nav-health",
            "app.nav-health",
            IconName::Activity,
        ),
    ];

    let mut group2 = v_flex().gap(px(1.)).mb(px(14.));
    for &(sec, id, key, icon) in group2_items {
        let active = props.section == sec;
        let on_section = on_section.clone();
        let label = t.t(key);
        let icon_color = if active {
            palette.primary
        } else {
            palette.text_3
        };
        let label_color = if active {
            palette.text_1
        } else {
            palette.text_2
        };

        group2 = group2.child(
            h_flex()
                .id(id)
                .h(px(30.))
                .px(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .items_center()
                .gap(px(8.))
                .when(props.collapsed, |el| el.justify_center())
                .when(!active, |el| {
                    el.hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                })
                .on_click(move |_, window, cx| on_section(sec, window, cx))
                .child(
                    Icon::new(icon)
                        .size(px(15.))
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .when(!props.collapsed, |el| {
                    el.child(
                        div()
                            .text_size(px(13.))
                            .font_normal()
                            .text_color(label_color)
                            .truncate()
                            .child(label),
                    )
                })
                .test_support(),
        );
    }

    let bottom_nav_items: &[(NavSection, &str, &str, IconName)] = &[
        (
            NavSection::Stats,
            "nav-stats",
            "app.nav-stats",
            IconName::Activity,
        ),
        (
            NavSection::Preferences,
            "nav-preferences",
            "app.nav-settings",
            IconName::Settings2,
        ),
    ];

    let mut bottom_group = v_flex().relative().gap(px(1.));
    if bottom_pill_op > 0.01 {
        bottom_group = bottom_group.child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(bottom_pill_y)
                .h(px(30.))
                .rounded(px(6.))
                .bg(palette.primary_soft)
                .opacity(bottom_pill_op.clamp(0.0, 1.0)),
        );
    }

    for &(sec, id, key, icon) in bottom_nav_items {
        let active = props.section == sec;
        let on_section = on_section.clone();
        let label = t.t(key);
        let icon_color = if active {
            palette.primary
        } else {
            palette.text_3
        };
        let label_color = if active {
            palette.text_1
        } else {
            palette.text_2
        };

        bottom_group = bottom_group.child(
            h_flex()
                .id(id)
                .h(px(30.))
                .px(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .items_center()
                .gap(px(8.))
                .when(props.collapsed, |el| el.justify_center())
                .when(!active, |el| {
                    el.hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                })
                .on_click(move |_, window, cx| on_section(sec, window, cx))
                .child(
                    Icon::new(icon)
                        .size(px(15.))
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .when(!props.collapsed, |el| {
                    el.child(
                        div()
                            .text_size(px(13.))
                            .font_normal()
                            .text_color(label_color)
                            .truncate()
                            .child(label),
                    )
                })
                .test_support(),
        );
    }

    let about_label = t.t("app.about");
    bottom_group = bottom_group.child(
        h_flex()
            .id("nav-about")
            .h(px(30.))
            .px(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .items_center()
            .gap(px(8.))
            .when(props.collapsed, |el| el.justify_center())
            .hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
            .on_click(move |_, window, cx| on_about(window, cx))
            .child(
                Icon::new(IconName::Info)
                    .size(px(15.))
                    .text_color(palette.text_3)
                    .flex_shrink_0(),
            )
            .when(!props.collapsed, |el| {
                el.child(
                    div()
                        .text_size(px(13.))
                        .font_normal()
                        .text_color(palette.text_2)
                        .truncate()
                        .child(about_label),
                )
            })
            .test_support(),
    );

    let is_limit = props.engine_mode == EngineMode::Limit;
    let mode_text = if is_limit { "LIMIT" } else { "MAX" };
    let transfer_box = if props.collapsed {
        h_flex()
            .id("toggle-max-speed")
            .mb(px(10.))
            .h(px(28.))
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border)
            .bg(if is_limit {
                palette.primary_soft
            } else {
                palette.bg
            })
            .items_center()
            .justify_center()
            .cursor_pointer()
            .on_click(move |_, window, cx| on_engine_mode(window, cx))
            .child(
                div()
                    .text_size(px(9.5))
                    .font_semibold()
                    .text_color(if is_limit {
                        palette.primary
                    } else {
                        palette.text_3
                    })
                    .child(if is_limit { "LIM" } else { "MAX" }),
            )
    } else {
        h_flex()
            .id("sidebar-speed-meter")
            .mb(px(10.))
            .px(px(9.))
            .py(px(7.))
            .rounded(px(6.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.bg)
            .items_center()
            .gap(px(8.))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(3.))
                    .child(
                        Icon::new(IconName::ArrowDown)
                            .size(px(12.))
                            .text_color(palette.text_3),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_2)
                            .child(format!("{}/s", bytes_to_size(props.download_speed))),
                    ),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(3.))
                    .child(
                        Icon::new(IconName::ArrowUp)
                            .size(px(12.))
                            .text_color(palette.text_3),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(palette.text_2)
                            .child(format!("{}/s", bytes_to_size(props.upload_speed))),
                    ),
            )
            .child(div().flex_1())
            .child(
                div()
                    .id("toggle-max-speed")
                    .min_w(px(44.))
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .bg(if is_limit {
                        palette.primary_soft
                    } else {
                        palette.surface_2
                    })
                    .hover(|s| {
                        s.bg(if is_limit {
                            palette.primary_soft
                        } else {
                            palette.border_strong
                        })
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .on_click(move |_, window, cx| on_engine_mode(window, cx))
                    .child(
                        div()
                            .text_size(px(10.))
                            .font_semibold()
                            .text_color(if is_limit {
                                palette.primary
                            } else {
                                palette.text_3
                            })
                            .child(mode_text),
                    ),
            )
    };

    #[cfg(target_os = "macos")]
    let brand_pt = px(38.);
    #[cfg(not(target_os = "macos"))]
    let brand_pt = px(14.);

    let mut nav_container = v_flex().relative().flex_1().px(px(12.));
    if top_pill_op > 0.01 {
        nav_container = nav_container.child(
            div()
                .absolute()
                .left(px(12.))
                .right(px(12.))
                .top(top_pill_y)
                .h(px(30.))
                .rounded(px(6.))
                .bg(palette.primary_soft)
                .opacity(top_pill_op.clamp(0.0, 1.0)),
        );
    }
    nav_container = nav_container.child(group1).child(group2);

    v_flex()
        .id("sidebar")
        .w(width)
        .h_full()
        .flex_shrink_0()
        .bg(palette.surface_1)
        .when(!rtl, |el| el.border_r_1().border_color(palette.border))
        .when(rtl, |el| el.border_l_1().border_color(palette.border))
        .child(
            h_flex()
                .pt(brand_pt)
                .px(px(16.))
                .pb(px(10.))
                .gap(px(8.))
                .items_center()
                .when(props.collapsed, |el| el.justify_center())
                .child(img("logo.svg").size(px(20.)).flex_shrink_0())
                .when(!props.collapsed, |el| {
                    el.child(
                        div()
                            .text_size(px(13.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child("Risuko"),
                    )
                    .child(
                        div()
                            .text_size(px(10.5))
                            .text_color(palette.text_3)
                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                    )
                }),
        )
        .child(
            div().px(px(12.)).pt(px(4.)).pb(px(10.)).child(
                h_flex()
                    .id("sidebar-add-task")
                    .w_full()
                    .h(px(30.))
                    .rounded(px(6.))
                    .bg(palette.primary)
                    .hover(|s| s.bg(palette.primary_hover))
                    .active(|s| s.bg(palette.primary_active))
                    .cursor_pointer()
                    .items_center()
                    .justify_center()
                    .gap(px(6.))
                    .text_color(gpui_kit::white())
                    .on_click(move |_, window, cx| on_add(window, cx))
                    .child(Icon::new(IconName::Plus).size(px(15.)))
                    .when(!props.collapsed, |el| {
                        el.child(
                            div()
                                .text_size(px(12.5))
                                .font_semibold()
                                .child(t.t("app.add-task")),
                        )
                    })
                    .test_support(),
            ),
        )
        .child(nav_container)
        .child(
            v_flex()
                .px(px(12.))
                .pb(px(10.))
                .child(transfer_box)
                .child(bottom_group),
        )
        .test_support()
}
