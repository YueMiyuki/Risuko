use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, img, px, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
    WindowControlArea,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size_precision;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{TaskCounts, TaskViewFilter};

use super::action::{Dispatch, WorkspaceAction};
use super::model::filter_title_key;
use super::motion::{glide_pill, smooth_f32, smooth_px};
use super::theme::{sp, tabular_nums, RisukoPalette};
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
    cx: &App,
) -> impl IntoElement {
    let d = dispatch.clone();
    let act = spec.action;
    let tip = SharedString::from(spec.label.clone());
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
        .flex_row_dir(cx)
        .h(px(30.))
        .px(px(if collapsed { 0. } else { 8. }))
        .rounded(px(6.))
        .cursor_pointer()
        .items_center()
        .when(collapsed, |el| {
            el.justify_center()
                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(300))
        })
        .when(!collapsed, |el| el.justify_between())
        .when(!spec.active, |el| {
            el.hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .active(|s| s.bg(palette.border))
        })
        .on_click(move |_, window, cx| d(act.clone(), window, cx))
        .child(
            h_flex()
                .flex_row_dir(cx)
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
                            .text_size(sp(13.))
                            .text_color(label_color)
                            .truncate()
                            .child(spec.label),
                    )
                }),
        )
        .when(!collapsed && spec.count > 0, |el| {
            el.child(
                div()
                    .text_size(sp(11.))
                    .font_features(tabular_nums())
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
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .items_center()
        .gap(px(3.))
        .text_size(sp(11.))
        .font_features(tabular_nums())
        .text_color(palette.text_2)
        .child(
            Icon::new(icon)
                .size(px(12.))
                .text_color(palette.text_3)
                .flex_shrink_0(),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(format!("{}/s", bytes_to_size_precision(bps, 1))),
        )
}

fn render_speed_card(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Option<Div> {
    if props.collapsed {
        return None;
    }
    let is_max = props.engine_mode == EngineMode::Max;
    let d = dispatch.clone();
    let tip = SharedString::from(t.t("preferences.transfer-settings"));
    let mode_pill = h_flex()
        .id("toggle-max-speed")
        .min_w(px(44.))
        .h(px(20.))
        .px(px(6.))
        .rounded(px(4.))
        .items_center()
        .justify_center()
        .flex_shrink_0()
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.border_2().border_color(palette.primary))
        .cursor_pointer()
        .text_size(sp(10.))
        .font_semibold()
        .bg(palette.surface_2)
        .text_color(palette.text_3)
        .hover(|s| s.text_color(palette.text_1))
        .active(|s| s.bg(palette.border))
        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
        .tooltip_show_delay(Duration::from_millis(300))
        .on_click(move |_, window, cx| d(WorkspaceAction::ToggleEngineMode, window, cx))
        .child(if is_max { "MAX" } else { "LIMIT" });

    Some(
        h_flex()
            .flex_row_dir(cx)
            .mb(px(10.))
            .px(px(9.))
            .py(px(7.))
            .rounded(px(6.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .items_center()
            .gap(px(8.))
            .child(speed_stat(
                IconName::ArrowDown,
                props.download_speed,
                palette,
            ))
            .child(speed_stat(IconName::ArrowUp, props.upload_speed, palette))
            .child(mode_pill),
    )
}

fn render_nav_groups(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    top_y: Pixels,
    top_op: f32,
    cx: &App,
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
            cx,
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
            cx,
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
    cx: &App,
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
            IconName::Activity,
        ),
        (
            NavSection::Preferences,
            "nav-preferences",
            "app.nav-settings",
            IconName::Settings2,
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
            cx,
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
        cx,
    ))
}

fn render_brand_header(collapsed: bool, palette: RisukoPalette, cx: &App) -> Div {
    #[cfg(target_os = "macos")]
    let top_pad = px(38.);
    #[cfg(not(target_os = "macos"))]
    let top_pad = px(14.);

    h_flex()
        .flex_row_dir(cx)
        .window_control_area(WindowControlArea::Drag)
        .pt(top_pad)
        .pb(px(10.))
        .px(px(if collapsed { 0. } else { 16. }))
        .items_center()
        .gap(px(8.))
        .when(collapsed, |el| el.justify_center())
        .child(img("logo.svg").size(px(20.)))
        .when(!collapsed, |el| {
            el.child(
                div()
                    .text_size(sp(13.))
                    .font_semibold()
                    .text_color(palette.text_1)
                    .child("Risuko"),
            )
            .child(
                div()
                    .text_size(sp(10.5))
                    .font_features(tabular_nums())
                    .text_color(palette.text_3)
                    .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
            )
        })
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
    let add_tip = SharedString::from(t.t("app.add-task"));
    let add_btn = h_flex()
        .id("sidebar-add-task")
        .flex_row_dir(cx)
        .h(px(30.))
        .px(px(if props.collapsed { 0. } else { 12. }))
        .rounded(px(6.))
        .bg(palette.primary)
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.border_2().border_color(palette.text_1))
        .hover(|s| s.bg(palette.primary_hover))
        .active(|s| s.bg(palette.primary_active))
        .text_color(palette.primary_fg)
        .items_center()
        .justify_center()
        .gap(px(6.))
        .cursor_pointer()
        .text_size(sp(12.5))
        .font_semibold()
        .tooltip(move |w, cx| Tooltip::new(add_tip.clone()).build(w, cx))
        .tooltip_show_delay(Duration::from_millis(300))
        .on_click(move |_, window, cx| d_add(WorkspaceAction::OpenAddTask, window, cx))
        .child(Icon::new(IconName::Plus).size(px(15.)))
        .when(!props.collapsed, |el| el.child(t.t("app.add-task")))
        .test_support();

    v_flex()
        .id("sidebar")
        .w(width)
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .bg(palette.surface_1)
        .border_e(px(1.), cx)
        .border_color(palette.border)
        .child(render_brand_header(props.collapsed, palette, cx))
        .child(div().px(px(12.)).pt(px(4.)).pb(px(10.)).child(add_btn))
        .child(
            v_flex()
                .id("sidebar-nav-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(px(12.))
                .child(render_nav_groups(
                    props, t, palette, dispatch, top_y, top_op, cx,
                ))
                .child(
                    div()
                        .flex_1()
                        .min_h(px(12.))
                        .window_control_area(WindowControlArea::Drag),
                ),
        )
        .child(
            v_flex()
                .flex_shrink_0()
                .px(px(12.))
                .pb(px(10.))
                .when_some(
                    render_speed_card(props, t, palette, dispatch, cx),
                    |el, card| el.child(card),
                )
                .child(render_bottom_nav(
                    props, t, palette, dispatch, bot_y, bot_op, cx,
                )),
        )
        .test_support()
}
