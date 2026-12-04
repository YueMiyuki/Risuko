use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::utils::speed_limit::EngineMode;
use risuko_core::{TaskCounts, TaskViewFilter};

use super::theme::RisukoPalette;
use super::{BoxUiAction, BoxUiActionArg, NavSection};

#[derive(Clone)]
pub struct SidebarProps {
    pub collapsed: bool,
    pub section: NavSection,
    pub filter: TaskViewFilter,
    pub selected_tag: Option<String>,
    pub tags: Vec<String>,
    pub counts: TaskCounts,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub engine_mode: EngineMode,
    pub user_email: Option<String>,
    pub syncing: bool,
    pub show_speed_popover: bool,
}

pub struct SidebarCallbacks {
    pub on_toggle_collapse: BoxUiAction,
    pub on_add_task: BoxUiAction,
    pub on_select_filter: BoxUiActionArg<TaskViewFilter>,
    pub on_select_tag: BoxUiActionArg<Option<String>>,
    pub on_select_section: BoxUiActionArg<NavSection>,
    pub on_toggle_speed_popover: BoxUiAction,
    pub on_toggle_engine_mode: BoxUiAction,
    pub on_open_login: BoxUiAction,
    pub on_sync_now: BoxUiAction,
}

pub fn render_sidebar(
    props: &SidebarProps,
    t: &I18n,
    palette: RisukoPalette,
    cb: SidebarCallbacks,
) -> impl IntoElement {
    let width = if props.collapsed { px(64.) } else { px(228.) };
    let on_collapse = std::rc::Rc::new(cb.on_toggle_collapse);
    let on_add = std::rc::Rc::new(cb.on_add_task);
    let on_filter = std::rc::Rc::new(cb.on_select_filter);
    let on_tag = std::rc::Rc::new(cb.on_select_tag);
    let on_section = std::rc::Rc::new(cb.on_select_section);
    let on_speed_pop = std::rc::Rc::new(cb.on_toggle_speed_popover);
    let on_engine_mode = std::rc::Rc::new(cb.on_toggle_engine_mode);
    let on_login = std::rc::Rc::new(cb.on_open_login);
    let on_sync = std::rc::Rc::new(cb.on_sync_now);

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
            IconName::ArrowDown,
        ),
        (
            TaskViewFilter::Waiting,
            "filter-waiting",
            "task.waiting",
            props.counts.waiting,
            IconName::Clock,
        ),
        (
            TaskViewFilter::Scheduled,
            "filter-scheduled",
            "task.scheduled",
            props.counts.scheduled,
            IconName::Calendar,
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
            IconName::CircleAlert,
        ),
    ];

    let mut filter_col = v_flex().gap_0p5();
    for &(flt, id, key, count, icon) in filters {
        let active = props.section == NavSection::Tasks
            && props.filter == flt
            && props.selected_tag.is_none();
        let on_filter = on_filter.clone();
        let label = t.t(key);
        let row_bg = if active {
            palette.surface_2
        } else {
            gpui_kit::transparent_black()
        };
        let text_col = if active {
            palette.primary
        } else {
            palette.text_1
        };

        let mut item = h_flex()
            .id(id)
            .px_2p5()
            .py_1p5()
            .rounded_md()
            .bg(row_bg)
            .text_color(text_col)
            .hover(|s| s.bg(palette.surface_2))
            .cursor_pointer()
            .items_center()
            .justify_between()
            .on_click(move |_, window, cx| on_filter(flt, window, cx))
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(icon)
                    .when(!props.collapsed, |el| {
                        el.child(div().text_sm().child(label))
                    }),
            );
        if !props.collapsed && count > 0 {
            item = item.child(
                div()
                    .px_1p5()
                    .py_0p5()
                    .rounded_full()
                    .bg(palette.bg)
                    .text_xs()
                    .text_color(palette.text_2)
                    .child(count.to_string()),
            );
        }
        filter_col = filter_col.child(item);
    }

    let mut tag_col = v_flex().gap_1();
    if !props.collapsed && !props.tags.is_empty() {
        let mut chips = h_flex().flex_wrap().gap_1().px_1();
        for tag in &props.tags {
            let tag_str = tag.clone();
            let is_sel = props.selected_tag.as_deref() == Some(tag.as_str());
            let on_tag = on_tag.clone();
            chips = chips.child(
                div()
                    .id(SharedString::from(format!("tag-{tag}")))
                    .px_2()
                    .py_0p5()
                    .rounded_full()
                    .text_xs()
                    .cursor_pointer()
                    .bg(if is_sel {
                        palette.primary
                    } else {
                        palette.surface_2
                    })
                    .text_color(if is_sel {
                        gpui_kit::white()
                    } else {
                        palette.text_2
                    })
                    .on_click(move |_, window, cx| {
                        let next = if is_sel { None } else { Some(tag_str.clone()) };
                        on_tag(next, window, cx);
                    })
                    .child(format!("#{tag}")),
            );
        }
        tag_col = tag_col.child(chips);
    }

    let nav_items: &[(NavSection, &str, &str, IconName)] = &[
        (
            NavSection::Share,
            "nav-share",
            "share.title",
            IconName::Share2,
        ),
        (
            NavSection::Stats,
            "nav-stats",
            "subnav.stats",
            IconName::ChartBar,
        ),
        (
            NavSection::Health,
            "nav-health",
            "health.title",
            IconName::Activity,
        ),
        (
            NavSection::Preferences,
            "nav-preferences",
            "app.preferences",
            IconName::Settings,
        ),
    ];

    let mut nav_col = v_flex().gap_0p5();
    for &(sec, id, key, icon) in nav_items {
        let active = props.section == sec;
        let on_section = on_section.clone();
        let label = t.t(key);
        nav_col = nav_col.child(
            h_flex()
                .id(id)
                .px_2p5()
                .py_1p5()
                .rounded_md()
                .cursor_pointer()
                .bg(if active {
                    palette.surface_2
                } else {
                    gpui_kit::transparent_black()
                })
                .text_color(if active {
                    palette.primary
                } else {
                    palette.text_1
                })
                .hover(|s| s.bg(palette.surface_2))
                .items_center()
                .gap_2()
                .on_click(move |_, window, cx| on_section(sec, window, cx))
                .child(icon)
                .when(!props.collapsed, |el| {
                    el.child(div().text_sm().child(label))
                })
                .test_support(),
        );
    }

    let mode_label = match props.engine_mode {
        EngineMode::Max => "MAX",
        EngineMode::Limit => "LIMIT",
    };

    v_flex()
        .id("sidebar")
        .w(width)
        .h_full()
        .flex_shrink_0()
        .bg(palette.surface_1)
        .border_r_1()
        .border_color(palette.border)
        .pt(px(36.))
        .pb_3()
        .px_2p5()
        .justify_between()
        .child(
            v_flex()
                .gap_3()
                .child(
                    h_flex()
                        .items_center()
                        .justify_between()
                        .px_1()
                        .when(!props.collapsed, |el| {
                            el.child(
                                div()
                                    .text_base()
                                    .font_semibold()
                                    .text_color(palette.text_1)
                                    .child("Risuko"),
                            )
                        })
                        .child(
                            Button::new("sidebar-collapse")
                                .ghost()
                                .xsmall()
                                .icon(if props.collapsed {
                                    IconName::PanelLeftOpen
                                } else {
                                    IconName::PanelLeftClose
                                })
                                .on_click(move |_, window, cx| on_collapse(window, cx)),
                        ),
                )
                .child(
                    Button::new("sidebar-add-task")
                        .primary()
                        .w_full()
                        .icon(IconName::Plus)
                        .when(!props.collapsed, |b| b.label(t.t("task.new-task")))
                        .on_click(move |_, window, cx| on_add(window, cx)),
                )
                .child(filter_col)
                .child(tag_col)
                .child(div().h(px(1.)).bg(palette.border).my_1())
                .child(nav_col),
        )
        .child(
            v_flex()
                .gap_2()
                .when(props.show_speed_popover && !props.collapsed, |el| {
                    let on_mode = on_engine_mode.clone();
                    el.child(
                        v_flex()
                            .p_2()
                            .rounded_md()
                            .bg(palette.bg)
                            .border_1()
                            .border_color(palette.border)
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_medium()
                                            .text_color(palette.text_2)
                                            .child(t.t("preferences.transfer-settings")),
                                    )
                                    .child(
                                        div()
                                            .text_xs()
                                            .font_semibold()
                                            .text_color(palette.primary)
                                            .child(mode_label),
                                    ),
                            )
                            .child(
                                Button::new("toggle-max-speed")
                                    .small()
                                    .w_full()
                                    .label(if props.engine_mode == EngineMode::Max {
                                        t.t("preferences.max-mode-disable")
                                    } else {
                                        t.t("preferences.max-mode-enable")
                                    })
                                    .on_click(move |_, window, cx| on_mode(window, cx)),
                            ),
                    )
                })
                .child(
                    div()
                        .id("sidebar-speed-meter")
                        .px_2()
                        .py_1p5()
                        .rounded_md()
                        .bg(palette.bg)
                        .border_1()
                        .border_color(palette.border)
                        .cursor_pointer()
                        .on_click(move |_, window, cx| on_speed_pop(window, cx))
                        .child(
                            v_flex()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_xs()
                                        .text_color(palette.primary)
                                        .child("↓")
                                        .when(!props.collapsed, |el| {
                                            el.child(format!(
                                                "{}/s",
                                                bytes_to_size(props.download_speed)
                                            ))
                                        }),
                                )
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .text_xs()
                                        .text_color(palette.success)
                                        .child("↑")
                                        .when(!props.collapsed, |el| {
                                            el.child(format!(
                                                "{}/s",
                                                bytes_to_size(props.upload_speed)
                                            ))
                                        }),
                                ),
                        ),
                )
                .when(!props.collapsed, |el| {
                    let on_login = on_login.clone();
                    let on_sync = on_sync.clone();
                    el.child(
                        h_flex()
                            .px_2()
                            .py_1p5()
                            .rounded_md()
                            .bg(palette.bg)
                            .border_1()
                            .border_color(palette.border)
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .id("sidebar-account")
                                    .cursor_pointer()
                                    .text_xs()
                                    .text_color(palette.text_1)
                                    .overflow_hidden()
                                    .on_click(move |_, window, cx| on_login(window, cx))
                                    .child(
                                        props
                                            .user_email
                                            .clone()
                                            .unwrap_or_else(|| t.t("sync.sign-in")),
                                    ),
                            )
                            .when(props.user_email.is_some(), |row| {
                                row.child(
                                    Button::new("sidebar-sync-now")
                                        .ghost()
                                        .xsmall()
                                        .loading(props.syncing)
                                        .icon(IconName::RefreshCw)
                                        .on_click(move |_, window, cx| on_sync(window, cx)),
                                )
                            }),
                    )
                }),
        )
        .test_support()
}
