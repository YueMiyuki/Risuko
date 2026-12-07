use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, px, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{TaskCounts, TaskViewFilter};

use super::action::{Dispatch, WorkspaceAction};
use super::model::filter_title_key;
use super::motion::{glide_pill, smooth_f32, smooth_px};
use super::theme::RisukoPalette;
use super::NavSection;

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

pub fn top_pill_y(section: NavSection, filter: TaskViewFilter) -> Option<f32> {
    match section {
        NavSection::Tasks => {
            let idx = match filter {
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
        NavSection::Stats | NavSection::Preferences => None,
    }
}

pub fn bottom_pill_y(section: NavSection) -> Option<f32> {
    match section {
        NavSection::Stats => Some(0.0),
        NavSection::Preferences => Some(31.0),
        NavSection::Tasks | NavSection::Share | NavSection::Health => None,
    }
}

struct NavRowSpec {
    id: &'static str,
    icon: IconName,
    label: String,
    count: usize,
    active: bool,
    action: WorkspaceAction,
}

fn nav_row(
    spec: NavRowSpec,
    collapsed: bool,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> impl IntoElement {
    let d = dispatch.clone();
    let act = spec.action;
    let icon_color = if spec.active {
        palette.primary
    } else {
        palette.text_3
    };
    let label_color = if spec.active {
        palette.text_1
    } else {
        palette.text_2
    };
    h_flex()
        .id(spec.id)
        .h(px(30.))
        .px(px(8.))
        .rounded(px(6.))
        .cursor_pointer()
        .items_center()
        .when(collapsed, |el| el.justify_center())
        .when(!collapsed, |el| el.justify_between())
        .when(!spec.active, |el| {
            el.hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
        })
        .on_click(move |_, window, cx| d(act.clone(), window, cx))
        .child(
            h_flex()
                .gap(px(8.))
                .items_center()
                .min_w_0()
                .child(
                    Icon::new(spec.icon)
                        .size(px(15.))
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .when(!collapsed, |el| {
                    el.child(
                        div()
                            .text_size(px(13.))
                            .text_color(label_color)
                            .truncate()
                            .child(spec.label),
                    )
                }),
        )
        .when(!collapsed && spec.count > 0, |el| {
            el.child(
                div()
                    .text_size(px(11.))
                    .text_color(palette.text_3)
                    .flex_shrink_0()
                    .child(spec.count.to_string()),
            )
        })
        .test_support()
}

fn pill_bg(y: gpui_kit::Pixels, opacity: f32, palette: RisukoPalette) -> Div {
    div()
        .absolute()
        .left_0()
        .right_0()
        .top(y)
        .h(px(30.))
        .rounded(px(6.))
        .bg(palette.primary_soft)
        .opacity(opacity)
}

fn speed_stat(icon: IconName, bps: u64, palette: RisukoPalette) -> Div {
    h_flex()
        .items_center()
        .gap(px(3.))
        .text_size(px(11.))
        .text_color(palette.text_2)
        .child(Icon::new(icon).size(px(11.)).text_color(palette.text_3))
        .child(format!("{}/s", bytes_to_size(bps)))
}

fn render_speed_footer(props: &SidebarProps, palette: RisukoPalette, dispatch: &Dispatch) -> Div {
    let is_max = props.engine_mode == EngineMode::Max;
    let d = dispatch.clone();
    let mode_pill = h_flex()
        .id("toggle-max-speed")
        .h(px(22.))
        .px(px(if props.collapsed { 6. } else { 8. }))
        .rounded(px(5.))
        .items_center()
        .justify_center()
        .cursor_pointer()
        .text_size(px(10.5))
        .font_semibold()
        .border_1()
        .when(is_max, |el| {
            el.bg(palette.primary_soft)
                .border_color(palette.primary_selected_border)
                .text_color(palette.primary)
        })
        .when(!is_max, |el| {
            el.bg(palette.surface_2)
                .border_color(palette.border)
                .text_color(palette.text_2)
                .hover(|s| s.text_color(palette.text_1))
        })
        .on_click(move |_, window, cx| d(WorkspaceAction::ToggleEngineMode, window, cx))
        .child(if is_max {
            "MAX"
        } else if props.collapsed {
            "LIM"
        } else {
            "LIMIT"
        });

    if props.collapsed {
        return v_flex().items_center().pt(px(8.)).child(mode_pill);
    }
    h_flex()
        .pt(px(10.))
        .mt(px(6.))
        .border_t_1()
        .border_color(palette.border)
        .items_center()
        .justify_between()
        .gap(px(6.))
        .child(
            v_flex()
                .gap(px(2.))
                .child(speed_stat(
                    IconName::ArrowDown,
                    props.download_speed,
                    palette,
                ))
                .child(speed_stat(IconName::ArrowUp, props.upload_speed, palette)),
        )
        .child(mode_pill)
}

fn render_nav_groups(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    top_y: Pixels,
    top_op: f32,
) -> Div {
    let filters = [
        (
            TaskViewFilter::All,
            "filter-all",
            props.counts.all,
            IconName::LayoutList,
        ),
        (
            TaskViewFilter::Active,
            "filter-active",
            props.counts.active,
            IconName::Play,
        ),
        (
            TaskViewFilter::Waiting,
            "filter-waiting",
            props.counts.waiting,
            IconName::Pause,
        ),
        (
            TaskViewFilter::Completed,
            "filter-complete",
            props.counts.completed,
            IconName::CircleCheck,
        ),
        (
            TaskViewFilter::Stopped,
            "filter-stopped",
            props.counts.stopped,
            IconName::Square,
        ),
        (
            TaskViewFilter::Scheduled,
            "filter-scheduled",
            props.counts.scheduled,
            IconName::Clock,
        ),
    ];
    let mut group1 = v_flex().gap(px(1.)).mb(px(14.));
    for (flt, id, count, icon) in filters {
        group1 = group1.child(nav_row(
            NavRowSpec {
                id,
                icon,
                label: t.t(filter_title_key(flt)),
                count,
                active: props.section == NavSection::Tasks && props.filter == flt,
                action: WorkspaceAction::SelectFilter(flt),
            },
            props.collapsed,
            palette,
            dispatch,
        ));
    }
    let mut group2 = v_flex().gap(px(1.));
    for (sec, id, key, icon) in [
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
    ] {
        group2 = group2.child(nav_row(
            NavRowSpec {
                id,
                icon,
                label: t.t(key),
                count: 0,
                active: props.section == sec,
                action: WorkspaceAction::SelectSection(sec),
            },
            props.collapsed,
            palette,
            dispatch,
        ));
    }
    v_flex()
        .relative()
        .child(pill_bg(top_y, top_op, palette))
        .child(group1)
        .child(group2)
}

fn render_bottom_nav(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    bot_y: Pixels,
    bot_op: f32,
) -> Div {
    let mut bottom = v_flex()
        .relative()
        .gap(px(1.))
        .child(pill_bg(bot_y, bot_op, palette));
    for (sec, id, key, icon) in [
        (
            NavSection::Stats,
            "nav-stats",
            "app.nav-stats",
            IconName::ChartBar,
        ),
        (
            NavSection::Preferences,
            "nav-preferences",
            "subnav.preferences",
            IconName::Settings,
        ),
    ] {
        bottom = bottom.child(nav_row(
            NavRowSpec {
                id,
                icon,
                label: t.t(key),
                count: 0,
                active: props.section == sec,
                action: WorkspaceAction::SelectSection(sec),
            },
            props.collapsed,
            palette,
            dispatch,
        ));
    }
    bottom.child(nav_row(
        NavRowSpec {
            id: "nav-about",
            icon: IconName::Info,
            label: t.t("app.about"),
            count: 0,
            active: false,
            action: WorkspaceAction::OpenAbout,
        },
        props.collapsed,
        palette,
        dispatch,
    ))
}

pub fn render_sidebar(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let width = smooth_px(
        "sidebar-width",
        if props.collapsed { px(64.) } else { px(240.) },
        200,
        window,
        cx,
    );
    let rtl = t.is_rtl();
    let top_target = top_pill_y(props.section, props.filter);
    let bot_target = bottom_pill_y(props.section);
    let top_y = glide_pill(
        "sidebar-top-pill-y",
        px(top_target.unwrap_or(props.last_top_pill_y)),
        window,
        cx,
    );
    let top_op = smooth_f32(
        "sidebar-top-pill-op",
        if top_target.is_some() { 1.0 } else { 0.0 },
        150,
        window,
        cx,
    );
    let bot_y = glide_pill(
        "sidebar-bottom-pill-y",
        px(bot_target.unwrap_or(props.last_bottom_pill_y)),
        window,
        cx,
    );
    let bot_op = smooth_f32(
        "sidebar-bottom-pill-op",
        if bot_target.is_some() { 1.0 } else { 0.0 },
        150,
        window,
        cx,
    );

    let d_add = dispatch.clone();
    let add_btn = h_flex()
        .id("sidebar-add-task")
        .h(px(34.))
        .px(px(if props.collapsed { 0. } else { 12. }))
        .rounded(px(8.))
        .bg(palette.primary)
        .hover(|s| s.bg(palette.primary_hover))
        .text_color(gpui_kit::white())
        .items_center()
        .justify_center()
        .gap(px(6.))
        .cursor_pointer()
        .text_size(px(13.))
        .font_medium()
        .on_click(move |_, window, cx| d_add(WorkspaceAction::OpenAddTask, window, cx))
        .child(Icon::new(IconName::Plus).size(px(15.)))
        .when(!props.collapsed, |el| el.child(t.t("app.add-task")))
        .test_support();

    #[cfg(target_os = "macos")]
    let top_pad = px(44.);
    #[cfg(not(target_os = "macos"))]
    let top_pad = px(16.);

    v_flex()
        .id("sidebar")
        .w(width)
        .h_full()
        .flex_shrink_0()
        .bg(palette.surface_1)
        .when(!rtl, |el| el.border_r_1())
        .when(rtl, |el| el.border_l_1())
        .border_color(palette.border)
        .px(px(if props.collapsed { 10. } else { 14. }))
        .pt(top_pad)
        .pb(px(14.))
        .justify_between()
        .child(
            v_flex()
                .gap(px(14.))
                .child(
                    h_flex()
                        .px(px(6.))
                        .items_center()
                        .gap(px(8.))
                        .when(props.collapsed, |el| el.justify_center())
                        .child(img("logo.svg").size(px(22.)))
                        .when(!props.collapsed, |el| {
                            el.child(
                                div()
                                    .text_size(px(15.))
                                    .font_bold()
                                    .text_color(palette.text_1)
                                    .child("Risuko"),
                            )
                        }),
                )
                .child(add_btn)
                .child(render_nav_groups(
                    props, t, palette, dispatch, top_y, top_op,
                )),
        )
        .child(
            v_flex()
                .gap(px(4.))
                .child(render_bottom_nav(
                    props, t, palette, dispatch, bot_y, bot_op,
                ))
                .child(render_speed_footer(props, palette, dispatch)),
        )
        .test_support()
}
