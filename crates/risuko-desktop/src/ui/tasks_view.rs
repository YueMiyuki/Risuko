use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, radians, Animation, AnimationExt as _, AnyElement, App, Entity, Focusable as _,
    InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{TaskSortBy, TaskViewFilter};
use serde_json::Value;

use super::motion::{
    inline_presence, mo_enter, popover_presence, risuko_ease_out, smooth_f32, smooth_px,
    EnterPreset,
};
use super::task_row::{render_task_row, DraggedTasks, ReorderPage, TaskRowCallbacks};
use super::theme::RisukoPalette;
use super::{search_input, task_gid, task_u64, TaskDensity, UiAction, UiActionArg};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskToolbarMenu {
    Tag,
    Sort,
    PageSize,
}

pub struct TasksViewProps<'a> {
    pub filter: TaskViewFilter,
    pub tasks_filter: TaskViewFilter,
    pub tasks: &'a [Value],
    pub tags: &'a [String],
    pub selected_tag: Option<&'a str>,
    pub selected: &'a BTreeSet<String>,
    pub collapsed_files: &'a BTreeSet<String>,
    pub sort_by: TaskSortBy,
    pub sort_asc: bool,
    pub page: usize,
    pub page_size: usize,
    pub density: TaskDensity,
    pub search_input: &'a Entity<InputState>,
    pub can_reorder: bool,
    pub open_menu: Option<TaskToolbarMenu>,
    pub refresh_spin_at: Option<Instant>,
    pub inline_detail: Option<AnyElement>,
}

pub struct TasksViewCallbacks {
    pub row: TaskRowCallbacks,
    pub on_select_tag: UiActionArg<Option<String>>,
    pub on_change_sort: UiActionArg<TaskSortBy>,
    pub on_toggle_sort_dir: UiAction,
    pub on_change_page_size: UiActionArg<usize>,
    pub on_change_page: UiActionArg<usize>,
    pub on_toggle_menu: UiActionArg<Option<TaskToolbarMenu>>,
    pub on_refresh: UiAction,
    pub on_resume_action: UiAction,
    pub on_pause_action: UiAction,
    pub on_purge_completed: UiAction,
    pub on_toggle_select_all: UiAction,
    pub on_batch_delete: UiActionArg<bool>,
    pub on_add_task: UiAction,
}

fn header_icon_btn(
    id: &'static str,
    label: String,
    icon: IconName,
    disabled: bool,
    rotate_rad: Option<f32>,
    palette: RisukoPalette,
    on_click: impl Fn(&gpui_kit::ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let mut ic = Icon::new(icon).size(px(14.));
    if let Some(rad) = rotate_rad {
        ic = ic.rotate(radians(rad));
    }
    super::icon_button(id, label, 28.)
        .text_color(palette.text_2)
        .disabled(disabled)
        .on_click(on_click)
        .child(ic)
}

fn filter_title_key(filter: TaskViewFilter) -> &'static str {
    match filter {
        TaskViewFilter::All => "task.all",
        TaskViewFilter::Active => "task.active",
        TaskViewFilter::Waiting => "task.waiting",
        TaskViewFilter::Completed => "task.completed",
        TaskViewFilter::Stopped => "task.stopped",
        TaskViewFilter::Scheduled => "task.scheduled",
    }
}

fn sort_label_key(sort: TaskSortBy) -> &'static str {
    match sort {
        TaskSortBy::Default => "task.sort-default",
        TaskSortBy::Name => "task.sort-by-name",
        TaskSortBy::Size => "task.sort-by-size",
        TaskSortBy::Time => "task.sort-by-time",
    }
}

pub(super) fn page_tasks(tasks: &[Value], page: usize, page_size: usize) -> &[Value] {
    let size = page_size.max(1);
    let page = page.clamp(1, tasks.len().div_ceil(size).max(1));
    let start = (page - 1) * size;
    &tasks[start..start.saturating_add(size).min(tasks.len())]
}

pub fn render_tasks_view(
    props: TasksViewProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cb: TasksViewCallbacks,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let win_w = window.viewport_size().width;
    let header_mx = if win_w < px(568.) { px(16.) } else { px(36.) };
    let search_focused = props.search_input.focus_handle(cx).is_focused(window);
    let search_w = smooth_px(
        "task-search-width",
        if search_focused { px(210.) } else { px(180.) },
        160,
        window,
        cx,
    );

    let spin_angle = props.refresh_spin_at.and_then(|at| {
        if cx.reduce_motion() {
            return None;
        }
        let elapsed = at.elapsed();
        let dur = Duration::from_millis(500);
        if elapsed < dur {
            window.request_animation_frame();
            let frac = elapsed.as_secs_f32() / dur.as_secs_f32();
            Some(frac * std::f32::consts::TAU)
        } else {
            None
        }
    });

    let total_tasks = props.tasks.len();
    let page_size = props.page_size.max(1);
    let total_pages = total_tasks.div_ceil(page_size).max(1);
    let page = props.page.clamp(1, total_pages);
    let page_tasks = page_tasks(props.tasks, page, page_size);

    let show_total_progress = !matches!(
        props.filter,
        TaskViewFilter::Completed | TaskViewFilter::Stopped
    );
    let sum_total: u64 = props.tasks.iter().map(|v| task_u64(v, "totalLength")).sum();
    let sum_done: u64 = props
        .tasks
        .iter()
        .map(|v| task_u64(v, "completedLength"))
        .sum();
    let total_pct = if sum_total > 0 {
        ((sum_done as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };

    let reorder = props
        .can_reorder
        .then(|| ReorderPage::new(page_tasks, props.selected));

    let on_sel_all = cb.on_toggle_select_all.clone();
    let on_batch_del = cb.on_batch_delete.clone();
    let on_refresh = cb.on_refresh.clone();
    let on_resume = cb.on_resume_action.clone();
    let on_pause = cb.on_pause_action.clone();
    let on_purge = cb.on_purge_completed.clone();
    let on_add = cb.on_add_task.clone();
    let on_toggle_menu = cb.on_toggle_menu.clone();
    let on_sort_dir = cb.on_toggle_sort_dir.clone();
    let on_page_prev = cb.on_change_page.clone();
    let on_page_next = cb.on_change_page.clone();

    #[cfg(not(target_os = "macos"))]
    let header_pr = px(128.);
    #[cfg(target_os = "macos")]
    let header_pr = px(0.);

    let total_prog_sample = inline_presence(
        "task-hdr-total-prog",
        show_total_progress && sum_total > 0 && props.tasks_filter == props.filter,
        150,
        110,
        window,
        cx,
    );
    let is_stopped = props.filter == TaskViewFilter::Stopped;
    let del_slot_w = smooth_px(
        "hdr-del-slot-w",
        if is_stopped { px(0.) } else { px(28.) },
        160,
        window,
        cx,
    );
    let del_slot_op = smooth_f32(
        "hdr-del-slot-op",
        if is_stopped { 0.0 } else { 1.0 },
        140,
        window,
        cx,
    );
    let purge_slot_w = smooth_px(
        "hdr-purge-slot-w",
        if is_stopped { px(28.) } else { px(0.) },
        160,
        window,
        cx,
    );
    let purge_slot_op = smooth_f32(
        "hdr-purge-slot-op",
        if is_stopped { 1.0 } else { 0.0 },
        140,
        window,
        cx,
    );

    let header = h_flex()
        .mx(header_mx)
        .pt(px(8.))
        .pb(px(8.))
        .pr(header_pr)
        .border_b_1()
        .border_color(palette.border)
        .items_center()
        .justify_between()
        .gap(px(12.))
        .child(
            div()
                .id("task-filter-title")
                .text_size(px(15.))
                .font_semibold()
                .text_color(palette.text_1)
                .child(t.t(filter_title_key(props.filter)))
                .test_support(),
        )
        .child(
            h_flex()
                .items_center()
                .gap(px(2.))
                .when(total_prog_sample.should_render(), |row| {
                    let p = total_prog_sample.progress.clamp(0.0, 1.0);
                    row.child(
                        h_flex()
                            .h(px(24.))
                            .px(px(8.))
                            .mr(px(4.))
                            .rounded(px(6.))
                            .bg(palette.surface_2)
                            .opacity(p)
                            .items_center()
                            .gap(px(4.))
                            .text_size(px(11.))
                            .child(div().text_color(palette.text_2).child(format!(
                                "{} / {}",
                                bytes_to_size(sum_done),
                                bytes_to_size(sum_total)
                            )))
                            .child(
                                div()
                                    .text_color(palette.text_3)
                                    .child(format!("· {:.0}%", total_pct)),
                            ),
                    )
                })
                .child(header_icon_btn(
                    "hdr-select-all",
                    t.t(
                        if !page_tasks.is_empty()
                            && page_tasks
                                .iter()
                                .all(|task| props.selected.contains(task_gid(task)))
                        {
                            "task.deselect-all-task"
                        } else {
                            "task.select-all-task"
                        },
                    ),
                    IconName::ListChecks,
                    total_tasks == 0,
                    None,
                    palette,
                    move |_, window, cx| on_sel_all(window, cx),
                ))
                .when(f32::from(del_slot_w) > 0.5 || !is_stopped, |row| {
                    row.child(
                        div()
                            .w(del_slot_w)
                            .h(px(28.))
                            .overflow_hidden()
                            .opacity(del_slot_op.clamp(0.0, 1.0))
                            .child(header_icon_btn(
                                "hdr-delete-selected",
                                t.t("task.delete-selected-tasks"),
                                IconName::Trash,
                                is_stopped || props.selected.is_empty(),
                                None,
                                palette,
                                move |ev, window, cx| {
                                    on_batch_del(ev.modifiers().shift, window, cx);
                                },
                            )),
                    )
                })
                .child(header_icon_btn(
                    "hdr-refresh",
                    t.t("task.refresh-list"),
                    IconName::RefreshCw,
                    false,
                    spin_angle,
                    palette,
                    move |_, window, cx| on_refresh(window, cx),
                ))
                .child(header_icon_btn(
                    "btn-resume-all",
                    t.t(if props.selected.is_empty() {
                        "task.resume-all-task"
                    } else {
                        "task.resume-selected-tasks"
                    }),
                    IconName::Play,
                    false,
                    None,
                    palette,
                    move |_, window, cx| on_resume(window, cx),
                ))
                .child(header_icon_btn(
                    "btn-pause-all",
                    t.t(if props.selected.is_empty() {
                        "task.pause-all-task"
                    } else {
                        "task.pause-selected-tasks"
                    }),
                    IconName::Pause,
                    false,
                    None,
                    palette,
                    move |_, window, cx| on_pause(window, cx),
                ))
                .when(f32::from(purge_slot_w) > 0.5 || is_stopped, |row| {
                    row.child(
                        div()
                            .w(purge_slot_w)
                            .h(px(28.))
                            .overflow_hidden()
                            .opacity(purge_slot_op.clamp(0.0, 1.0))
                            .child(header_icon_btn(
                                "btn-purge",
                                t.t("task.purge-record"),
                                IconName::Eraser,
                                !is_stopped,
                                None,
                                palette,
                                move |_, window, cx| on_purge(window, cx),
                            )),
                    )
                }),
        );

    let on_menu_tag = on_toggle_menu.clone();
    let on_menu_sort = on_toggle_menu.clone();
    let on_menu_page = on_toggle_menu.clone();
    let on_menu_dismiss = on_toggle_menu.clone();
    let menu_open = props.open_menu;

    let tag_pop_sample = popover_presence(
        "task-pop-tag",
        !props.tags.is_empty() && menu_open == Some(TaskToolbarMenu::Tag),
        window,
        cx,
    );
    let sort_pop_sample = popover_presence(
        "task-pop-sort",
        menu_open == Some(TaskToolbarMenu::Sort),
        window,
        cx,
    );
    let ps_pop_sample = popover_presence(
        "task-pop-ps",
        menu_open == Some(TaskToolbarMenu::PageSize),
        window,
        cx,
    );
    let sort_dir_sample = inline_presence(
        "task-sort-dir",
        props.sort_by != TaskSortBy::Default,
        140,
        100,
        window,
        cx,
    );

    let mut right_controls = h_flex().items_center().gap(px(4.));

    if !props.tags.is_empty() {
        let tag_label = props
            .selected_tag
            .map(str::to_string)
            .unwrap_or_else(|| t.t("task.filter-tag-all"));
        let is_open = menu_open == Some(TaskToolbarMenu::Tag);
        let mut tag_wrap = div().relative().child(
            h_flex()
                .id("toolbar-tag-btn")
                .h(px(24.))
                .px(px(8.))
                .rounded(px(6.))
                .bg(palette.surface_2)
                .items_center()
                .gap(px(4.))
                .cursor_pointer()
                .text_size(px(11.))
                .text_color(palette.text_2)
                .hover(|s| s.text_color(palette.text_1))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    on_menu_tag(
                        if is_open {
                            None
                        } else {
                            Some(TaskToolbarMenu::Tag)
                        },
                        window,
                        cx,
                    );
                })
                .child(tag_label)
                .child(
                    Icon::new(IconName::ChevronDown)
                        .size(px(11.))
                        .text_color(palette.text_3),
                ),
        );
        if tag_pop_sample.should_render() {
            let p = tag_pop_sample.progress.clamp(0.0, 1.0);
            let mut pop = v_flex()
                .id("toolbar-tag-pop")
                .absolute()
                .top(px(28.0 - (1.0 - p) * 3.0))
                .right_0()
                .opacity(p)
                .min_w(px(136.))
                .p(px(4.))
                .rounded(px(6.))
                .bg(palette.popover)
                .border_1()
                .border_color(palette.border_strong)
                .shadow_md()
                .gap(px(1.))
                .on_click(|_, _, cx| cx.stop_propagation());
            let on_all = cb.on_select_tag.clone();
            pop = pop.child(
                h_flex()
                    .id("tag-opt-all")
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(if props.selected_tag.is_none() {
                        palette.primary
                    } else {
                        palette.text_1
                    })
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(move |_, window, cx| on_all(None, window, cx))
                    .child(t.t("task.filter-tag-all")),
            );
            for tag in props.tags {
                let tag_c = tag.clone();
                let on_t = cb.on_select_tag.clone();
                let active = props.selected_tag == Some(tag.as_str());
                pop = pop.child(
                    h_flex()
                        .id(SharedString::from(format!("tag-opt-{tag}")))
                        .px(px(8.))
                        .py(px(5.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_size(px(11.5))
                        .text_color(if active {
                            palette.primary
                        } else {
                            palette.text_1
                        })
                        .hover(|s| s.bg(palette.surface_2))
                        .on_click(move |_, window, cx| on_t(Some(tag_c.clone()), window, cx))
                        .child(tag.clone()),
                );
            }
            tag_wrap = tag_wrap.child(pop);
        }
        right_controls = right_controls.child(tag_wrap);
    }

    let sort_open = menu_open == Some(TaskToolbarMenu::Sort);
    let mut sort_wrap = div().relative().child(
        h_flex()
            .id("toolbar-sort-btn")
            .h(px(24.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(palette.surface_2)
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(palette.text_2)
            .hover(|s| s.text_color(palette.text_1))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_menu_sort(
                    if sort_open {
                        None
                    } else {
                        Some(TaskToolbarMenu::Sort)
                    },
                    window,
                    cx,
                );
            })
            .child(t.t(sort_label_key(props.sort_by)))
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(11.))
                    .text_color(palette.text_3),
            ),
    );
    if sort_pop_sample.should_render() {
        let p = sort_pop_sample.progress.clamp(0.0, 1.0);
        let mut pop = v_flex()
            .id("toolbar-sort-pop")
            .absolute()
            .top(px(28.0 - (1.0 - p) * 3.0))
            .right_0()
            .opacity(p)
            .min_w(px(144.))
            .p(px(4.))
            .rounded(px(6.))
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_md()
            .gap(px(1.))
            .on_click(|_, _, cx| cx.stop_propagation());
        for sb in [
            TaskSortBy::Default,
            TaskSortBy::Name,
            TaskSortBy::Size,
            TaskSortBy::Time,
        ] {
            let active = props.sort_by == sb;
            let on_s = cb.on_change_sort.clone();
            pop = pop.child(
                h_flex()
                    .id(SharedString::from(format!("sort-{sb:?}")))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_1
                    })
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(move |_, window, cx| on_s(sb, window, cx))
                    .child(t.t(sort_label_key(sb))),
            );
        }
        sort_wrap = sort_wrap.child(pop);
    }
    right_controls = right_controls.child(sort_wrap);

    if sort_dir_sample.should_render() {
        let p = sort_dir_sample.progress.clamp(0.0, 1.0);
        right_controls = right_controls.child(
            h_flex()
                .id("toolbar-sort-dir")
                .w(px(24. * p))
                .h(px(24.))
                .overflow_hidden()
                .opacity(p)
                .rounded(px(6.))
                .bg(palette.surface_2)
                .items_center()
                .justify_center()
                .cursor_pointer()
                .text_color(palette.text_2)
                .hover(|s| s.text_color(palette.text_1))
                .on_click(move |_, window, cx| on_sort_dir(window, cx))
                .child(
                    Icon::new(if props.sort_asc {
                        IconName::ArrowUpNarrowWide
                    } else {
                        IconName::ArrowDownNarrowWide
                    })
                    .size(px(12.)),
                ),
        );
    }

    let ps_open = menu_open == Some(TaskToolbarMenu::PageSize);
    let ps_label = t.t_args("task.tasks-per-page", &[("count", &page_size.to_string())]);
    let mut ps_wrap = div().relative().child(
        h_flex()
            .id("toolbar-pagesize-btn")
            .h(px(24.))
            .px(px(8.))
            .rounded(px(6.))
            .bg(palette.surface_2)
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(palette.text_2)
            .hover(|s| s.text_color(palette.text_1))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                on_menu_page(
                    if ps_open {
                        None
                    } else {
                        Some(TaskToolbarMenu::PageSize)
                    },
                    window,
                    cx,
                );
            })
            .child(ps_label)
            .child(
                Icon::new(IconName::ChevronDown)
                    .size(px(11.))
                    .text_color(palette.text_3),
            ),
    );
    if ps_pop_sample.should_render() {
        let p = ps_pop_sample.progress.clamp(0.0, 1.0);
        let mut pop = v_flex()
            .id("toolbar-pagesize-pop")
            .absolute()
            .top(px(28.0 - (1.0 - p) * 3.0))
            .right_0()
            .opacity(p)
            .min_w(px(136.))
            .p(px(4.))
            .rounded(px(6.))
            .bg(palette.popover)
            .border_1()
            .border_color(palette.border_strong)
            .shadow_md()
            .gap(px(1.))
            .on_click(|_, _, cx| cx.stop_propagation());
        for n in [10usize, 20, 30, 40, 50] {
            let active = page_size == n;
            let on_ps = cb.on_change_page_size.clone();
            pop = pop.child(
                h_flex()
                    .id(SharedString::from(format!("ps-opt-{n}")))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(4.))
                    .cursor_pointer()
                    .text_size(px(11.5))
                    .text_color(if active {
                        palette.primary
                    } else {
                        palette.text_1
                    })
                    .hover(|s| s.bg(palette.surface_2))
                    .on_click(move |_, window, cx| on_ps(n, window, cx))
                    .child(t.t_args("task.tasks-per-page", &[("count", &n.to_string())])),
            );
        }
        ps_wrap = ps_wrap.child(pop);
    }
    right_controls = right_controls.child(ps_wrap);

    let sub_toolbar = h_flex()
        .mx(header_mx)
        .pt(px(8.))
        .mb(px(8.))
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            search_input(props.search_input, palette, 24.)
                .w(search_w)
                .bg(palette.surface_2)
                .focus_bordered(false)
                .border_color(
                    palette
                        .primary
                        .opacity(if search_focused { 0.4 } else { 0. }),
                )
                .text_size(px(11.))
                .font_medium(),
        )
        .child(right_controls);

    let list_section: AnyElement = if page_tasks.is_empty() {
        mo_enter(
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(
                    h_flex()
                        .w(px(48.))
                        .h(px(48.))
                        .rounded_full()
                        .bg(palette.surface_2)
                        .items_center()
                        .justify_center()
                        .child(
                            Icon::new(IconName::Inbox)
                                .size(px(22.))
                                .text_color(palette.text_3),
                        ),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(palette.text_3)
                        .child(t.t("task.no-task")),
                )
                .child(
                    h_flex()
                        .id("empty-add-task")
                        .h(px(32.))
                        .px(px(14.))
                        .rounded(px(6.))
                        .border_1()
                        .border_color(palette.border_strong)
                        .bg(palette.bg)
                        .hover(|s| s.bg(palette.surface_2))
                        .cursor_pointer()
                        .items_center()
                        .gap(px(6.))
                        .text_size(px(12.5))
                        .font_medium()
                        .text_color(palette.text_1)
                        .on_click(move |_, window, cx| on_add(window, cx))
                        .child(Icon::new(IconName::Plus).size(px(14.)))
                        .child(t.t("app.add-task")),
                ),
            "tasks-empty",
            EnterPreset::Fade,
            cx,
        )
    } else {
        let scroll = window
            .use_state(cx, |_, _| gpui_kit::ScrollHandle::new())
            .read(cx)
            .clone();
        let mut rows = v_flex()
            .id("tasks-list-scroll")
            .flex_1()
            .overflow_y_scroll()
            .track_scroll(&scroll)
            .when(props.can_reorder, |el| {
                el.on_drag_move(move |ev: &gpui_kit::DragMoveEvent<DraggedTasks>, _, _| {
                    let p = ev.event.position;
                    if ev.bounds.contains(&p) {
                        let mut offset = scroll.offset();
                        if p.y < ev.bounds.top() + px(44.) {
                            offset.y = (offset.y + px(14.)).min(px(0.));
                        } else if p.y > ev.bounds.bottom() - px(44.) {
                            offset.y = (offset.y - px(14.)).max(-scroll.max_offset().y);
                        }
                        scroll.set_offset(offset);
                    }
                })
            })
            .px(header_mx)
            .pt(px(4.))
            .pb(px(16.));
        for (index, task) in page_tasks.iter().enumerate() {
            let gid = task_gid(task);
            let sel = props.selected.contains(gid);
            let files_collapsed = props.collapsed_files.contains(gid);
            let row = render_task_row(
                task,
                sel,
                files_collapsed,
                reorder.clone().map(|page| (page, index)),
                props.density,
                t,
                palette,
                &cb.row,
                window,
                cx,
            );
            rows = if cx.reduce_motion() || page_tasks.len() >= 120 {
                rows.child(row)
            } else {
                rows.child(row.relative().with_animations(
                    SharedString::from(format!("task-enter-{gid}")),
                    vec![
                        Animation::new(Duration::from_millis(30 * (index as u64 + 1).min(20))),
                        Animation::new(Duration::from_millis(400)).with_easing(risuko_ease_out()),
                    ],
                    |el, phase, p| {
                        let p = if phase == 0 { 0. } else { p };
                        el.top(px(5. * (1. - p))).opacity(p)
                    },
                ))
            };
        }
        rows.into_any_element()
    };

    let pagination = (total_tasks > 0).then(|| {
        let prev_disabled = page <= 1;
        let next_disabled = page >= total_pages;
        h_flex()
            .border_t_1()
            .border_color(palette.border)
            .pt(px(8.))
            .pb(px(14.))
            .px(px(16.))
            .items_center()
            .justify_center()
            .gap(px(10.))
            .child(
                h_flex()
                    .id("pagination-prev")
                    .min_w(px(64.))
                    .h(px(28.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(palette.text_1)
                    .when(prev_disabled, |el| el.opacity(0.4))
                    .when(!prev_disabled, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(palette.surface_2))
                            .on_click(move |_, window, cx| {
                                on_page_prev(page.saturating_sub(1), window, cx);
                            })
                    })
                    .child(t.t("task.pagination-prev")),
            )
            .child(
                h_flex()
                    .min_w(px(72.))
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(palette.text_3)
                    .child(format!("{page} / {total_pages}")),
            )
            .child(
                h_flex()
                    .id("pagination-next")
                    .min_w(px(64.))
                    .h(px(28.))
                    .px(px(10.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(palette.text_1)
                    .when(next_disabled, |el| el.opacity(0.4))
                    .when(!next_disabled, |el| {
                        el.cursor_pointer()
                            .hover(|s| s.bg(palette.surface_2))
                            .on_click(move |_, window, cx| {
                                on_page_next((page + 1).min(total_pages), window, cx);
                            })
                    })
                    .child(t.t("task.pagination-next")),
            )
    });

    v_flex()
        .id("tasks-view")
        .flex_1()
        .h_full()
        .min_w_0()
        .bg(palette.bg)
        .when(menu_open.is_some(), |el| {
            el.on_click(move |_, window, cx| on_menu_dismiss(None, window, cx))
        })
        .child(mo_enter(
            header,
            "tasks-header",
            EnterPreset::HeaderEnter,
            cx,
        ))
        .child(sub_toolbar)
        .child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .h_full()
                        .child(list_section)
                        .when_some(pagination, |col, pg| col.child(pg)),
                )
                .when_some(props.inline_detail, |row, det| row.child(det)),
        )
        .test_support()
}
