use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::Interpolate as _;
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
use super::motion::{glide_pill, rtl_icon, smooth_f32};
use super::spacing::{gap, inset};
use super::theme::{sp, tabular_nums, RisukoPalette};
use super::{icon_button, NavSection};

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

const RAIL_WIDTH: Pixels = px(64.0);
const FULL_WIDTH: Pixels = px(240.0);
const BORDER_WIDTH: Pixels = px(1.0);
const TOGGLE_SIZE: f32 = 24.0;
const NAV_ROW_HEIGHT: f32 = 30.0;
const NAV_GROUP_GAP: Pixels = gap::GROUP;

fn nav_row_y(rows_above: usize, groups_above: usize) -> f32 {
    let gaps = rows_above.saturating_sub(groups_above) as f32 * f32::from(gap::BOUND);
    rows_above as f32 * NAV_ROW_HEIGHT + gaps + groups_above as f32 * f32::from(NAV_GROUP_GAP)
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
            Some(nav_row_y(idx, 0))
        }
        NavSection::Share => Some(nav_row_y(6, 1)),
        NavSection::Health => Some(nav_row_y(7, 1)),
        NavSection::Stats | NavSection::Preferences => None,
    }
}

pub fn bottom_pill_y(section: NavSection) -> Option<f32> {
    match section {
        NavSection::Stats => Some(0.0),
        NavSection::Preferences => Some(nav_row_y(1, 0)),
        NavSection::Tasks | NavSection::Share | NavSection::Health => None,
    }
}

fn fading_text(expand: f32) -> Div {
    div()
        .overflow_hidden()
        .whitespace_nowrap()
        .opacity(expand)
        .when(expand >= 1.0, |el| el.text_ellipsis())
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
    expand: f32,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> impl IntoElement {
    let d = dispatch.clone();
    let act = spec.action;
    let labelled = expand > 0.0;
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
        .h(px(NAV_ROW_HEIGHT))
        .px(inset::WELL.interpolate(&inset::CONTROL, expand))
        .rounded(px(6.))
        .cursor_pointer()
        .items_center()
        .justify_between()
        .when(!labelled, |el| {
            el.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                .tooltip_show_delay(Duration::from_millis(300))
        })
        .when(!spec.active, |el| {
            el.hover(|s| s.bg(palette.surface_2).text_color(palette.text_1))
                .active(|s| s.bg(palette.border))
        })
        .on_click(move |_, window, cx| d(act.clone(), window, cx))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .gap(gap::PEER)
                .items_center()
                .min_w_0()
                .child(
                    Icon::new(spec.icon)
                        .size(px(15.))
                        .text_color(icon_color)
                        .flex_shrink_0(),
                )
                .when(labelled, |el| {
                    el.child(
                        fading_text(expand)
                            .text_size(sp(13.))
                            .text_color(label_color)
                            .child(spec.label),
                    )
                }),
        )
        .when(labelled && spec.count > 0, |el| {
            el.child(
                fading_text(expand)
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
        .h(px(NAV_ROW_HEIGHT))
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
        .gap(gap::BOUND)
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
    expand: f32,
    cx: &App,
) -> Option<Div> {
    if expand <= 0.0 {
        return None;
    }
    let is_max = props.engine_mode == EngineMode::Max;
    let d = dispatch.clone();
    let tip = SharedString::from(t.t("preferences.transfer-settings"));
    let mode_pill = h_flex()
        .id("toggle-max-speed")
        .min_w(px(44.))
        .h(px(20.))
        .px(inset::CONTROL)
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
            .mb(gap::GROUP)
            .px(inset::CONTROL)
            .py(inset::CONTROL)
            .rounded(px(6.))
            .bg(palette.bg)
            .border_1()
            .border_color(palette.border)
            .items_center()
            .gap(gap::PEER)
            .overflow_hidden()
            .opacity(expand)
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
    pill: Div,
    expand: f32,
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
    let mut group1 = v_flex().gap(gap::BOUND).mb(NAV_GROUP_GAP);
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
            expand,
            palette,
            dispatch,
            cx,
        ));
    }
    let mut group2 = v_flex().gap(gap::BOUND);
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
            expand,
            palette,
            dispatch,
            cx,
        ));
    }
    v_flex().relative().child(pill).child(group1).child(group2)
}

fn render_bottom_nav(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    pill: Div,
    expand: f32,
    cx: &App,
) -> Div {
    let mut bottom = v_flex().relative().gap(gap::BOUND).child(pill);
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
            expand,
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
        expand,
        palette,
        dispatch,
        cx,
    ))
}

fn render_toggle(
    collapsed: bool,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> impl IntoElement {
    let d = dispatch.clone();
    let (icon, label) = if collapsed {
        (IconName::PanelLeftOpen, t.t("app.expand-sidebar"))
    } else {
        (IconName::PanelLeftClose, t.t("app.collapse-sidebar"))
    };
    // The header drags the window, so without this Windows reads a click here as a caption drag
    div().flex_shrink_0().occlude().child(
        icon_button("sidebar-toggle", label, TOGGLE_SIZE)
            .text_color(palette.text_3)
            .on_click(move |_, window, cx| d(WorkspaceAction::ToggleSidebar, window, cx))
            .child(rtl_icon(icon, t.is_rtl()).size(px(15.))),
    )
}

fn render_brand_header(
    toggle: impl IntoElement,
    palette: RisukoPalette,
    expand: f32,
    cx: &App,
) -> Div {
    #[cfg(target_os = "macos")]
    let top_pad = super::spacing::TITLEBAR_HEIGHT;
    #[cfg(not(target_os = "macos"))]
    let top_pad = inset::CARD;
    let centered = (RAIL_WIDTH - BORDER_WIDTH - px(TOGGLE_SIZE)) / 2.;

    h_flex()
        .flex_row_dir(cx)
        .window_control_area(WindowControlArea::Drag)
        .pt(top_pad)
        .pb(inset::CONTROL)
        .px(centered.interpolate(&inset::CARD, expand))
        .items_center()
        .when(expand > 0.0, |el| {
            el.child(
                h_flex()
                    .flex_row_dir(cx)
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .opacity(expand)
                    .items_center()
                    .gap(gap::PEER)
                    .child(img("logo.svg").size(px(20.)).flex_shrink_0())
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(sp(13.))
                            .font_semibold()
                            .text_color(palette.text_1)
                            .child("Risuko"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(sp(10.5))
                            .font_features(tabular_nums())
                            .text_color(palette.text_3)
                            .child(format!("v{}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
        })
        .child(toggle)
}

fn render_add_button(
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    expand: f32,
    cx: &App,
) -> impl IntoElement {
    let d_add = dispatch.clone();
    let add_tip = SharedString::from(t.t("app.add-task"));
    h_flex()
        .id("sidebar-add-task")
        .flex_row_dir(cx)
        .h(px(30.))
        .px(inset::WELL * expand)
        .overflow_hidden()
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
        .gap(gap::BOUND * expand)
        .cursor_pointer()
        .text_size(sp(12.5))
        .font_semibold()
        .tooltip(move |w, cx| Tooltip::new(add_tip.clone()).build(w, cx))
        .tooltip_show_delay(Duration::from_millis(300))
        .on_click(move |_, window, cx| d_add(WorkspaceAction::OpenAddTask, window, cx))
        .child(Icon::new(IconName::Plus).size(px(15.)).flex_shrink_0())
        .when(expand > 0.0, |el| {
            el.child(
                fading_text(expand)
                    .max_w(FULL_WIDTH * expand)
                    .child(t.t("app.add-task")),
            )
        })
        .test_support()
}

pub fn render_sidebar(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let expand = smooth_f32(
        "sidebar-expand",
        if props.collapsed { 0.0 } else { 1.0 },
        200,
        window,
        cx,
    );
    let width = RAIL_WIDTH.interpolate(&FULL_WIDTH, expand);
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

    v_flex()
        .id("sidebar")
        .w(width)
        .h_full()
        .min_h_0()
        .flex_shrink_0()
        .bg(palette.surface_1)
        .border_e(BORDER_WIDTH, cx)
        .border_color(palette.border)
        .child(render_brand_header(
            render_toggle(props.collapsed, t, palette, dispatch),
            palette,
            expand,
            cx,
        ))
        .child(
            div()
                .px(inset::WELL)
                .pt(inset::CHIP)
                .pb(inset::WELL)
                .child(render_add_button(t, palette, dispatch, expand, cx)),
        )
        .child(
            v_flex()
                .id("sidebar-nav-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .px(inset::WELL)
                .child(render_nav_groups(
                    props,
                    t,
                    palette,
                    dispatch,
                    pill_bg(top_y, top_op, palette),
                    expand,
                    cx,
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
                .px(inset::WELL)
                .pb(inset::WELL)
                .when_some(
                    render_speed_card(props, t, palette, dispatch, expand, cx),
                    |el, card| el.child(card),
                )
                .child(render_bottom_nav(
                    props,
                    t,
                    palette,
                    dispatch,
                    pill_bg(bot_y, bot_op, palette),
                    expand,
                    cx,
                )),
        )
        .test_support()
}
