use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, radians, Animation, AnimationExt as _, AnyElement, App, Bounds, Div, DragMoveEvent,
    Entity, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
    Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::bytes_to_size;
use risuko_core::{TaskSortBy, TaskViewFilter};

use super::action::{Dispatch, WorkspaceAction};
use super::model::{filter_title_key, sort_label_key, TaskItem};
use super::motion::{
    inline_presence, mo_enter, popover_presence, risuko_ease_out, smooth_px, EnterPreset,
};
use super::task_row::{render_task_row, DraggedTasks, ReorderPage, TaskRowProps};
use super::theme::RisukoPalette;
use super::widgets::{dropdown_menu, DropdownOption, DropdownSpec, IconBtn, UiBtn};
use super::{icon_button, search_input, TaskDensity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskToolbarMenu {
    Tag,
    Sort,
    PageSize,
}

pub struct TasksViewProps<'a> {
    pub filter: TaskViewFilter,
    pub tasks_filter: TaskViewFilter,
    pub tasks: &'a [TaskItem],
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

pub(super) fn page_tasks(tasks: &[TaskItem], page: usize, page_size: usize) -> &[TaskItem] {
    let size = page_size.max(1);
    let page = page.clamp(1, tasks.len().div_ceil(size).max(1));
    let start = (page - 1) * size;
    &tasks[start..start.saturating_add(size).min(tasks.len())]
}

fn spin_angle(at: Option<Instant>, window: &mut Window, cx: &App) -> Option<f32> {
    let at = at?;
    if cx.reduce_motion() {
        return None;
    }
    let elapsed = at.elapsed();
    let dur = Duration::from_millis(500);
    if elapsed < dur {
        window.request_animation_frame();
        Some((elapsed.as_secs_f32() / dur.as_secs_f32()) * std::f32::consts::TAU)
    } else {
        None
    }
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
    icon_button(id, label, 28.)
        .text_color(palette.text_2)
        .disabled(disabled)
        .on_click(on_click)
        .child(ic)
}

fn render_total_progress_pill(
    props: &TasksViewProps<'_>,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) -> Option<Div> {
    let sum_total: u64 = props.tasks.iter().map(|it| it.total_length).sum();
    let sum_done: u64 = props.tasks.iter().map(|it| it.completed_length).sum();
    let pct = if sum_total > 0 {
        ((sum_done as f64 / sum_total as f64) * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let show_prog = !matches!(
        props.filter,
        TaskViewFilter::Completed | TaskViewFilter::Stopped
    ) && sum_total > 0
        && props.tasks_filter == props.filter;
    let prog_sample = inline_presence("task-hdr-total-prog", show_prog, 150, 110, window, cx);
    prog_sample.should_render().then(|| {
        h_flex()
            .h(px(24.))
            .px(px(8.))
            .mr(px(4.))
            .rounded(px(6.))
            .bg(palette.surface_2)
            .opacity(prog_sample.progress.clamp(0.0, 1.0))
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
                    .child(format!("· {pct:.0}%")),
            )
    })
}

fn render_header_actions(
    props: &TasksViewProps<'_>,
    current_page: &[TaskItem],
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let total_tasks = props.tasks.len();
    let total_prog = render_total_progress_pill(props, palette, window, cx);
    let is_stopped = props.filter == TaskViewFilter::Stopped;
    let spin = spin_angle(props.refresh_spin_at, window, cx);
    let all_page_selected = !current_page.is_empty()
        && current_page
            .iter()
            .all(|task| props.selected.contains(&task.gid));

    let (d_sel, d_del, d_ref, d_res, d_pau, d_pur) = (
        dispatch.clone(),
        dispatch.clone(),
        dispatch.clone(),
        dispatch.clone(),
        dispatch.clone(),
        dispatch.clone(),
    );

    h_flex()
        .items_center()
        .gap(px(2.))
        .when_some(total_prog, |row, pill| row.child(pill))
        .child(header_icon_btn(
            "hdr-select-all",
            t.t(if all_page_selected {
                "task.deselect-all-task"
            } else {
                "task.select-all-task"
            }),
            IconName::ListChecks,
            total_tasks == 0,
            None,
            palette,
            move |_, w, cx| d_sel(WorkspaceAction::ToggleSelectAll, w, cx),
        ))
        .when(!is_stopped, |row| {
            row.child(header_icon_btn(
                "hdr-delete-selected",
                t.t("task.delete-selected-tasks"),
                IconName::Trash,
                props.selected.is_empty(),
                None,
                palette,
                move |ev, w, cx| {
                    d_del(
                        WorkspaceAction::BatchDelete {
                            delete_files: ev.modifiers().shift,
                        },
                        w,
                        cx,
                    );
                },
            ))
        })
        .child(header_icon_btn(
            "hdr-refresh",
            t.t("task.refresh-list"),
            IconName::RefreshCw,
            false,
            spin,
            palette,
            move |_, w, cx| d_ref(WorkspaceAction::Refresh, w, cx),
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
            move |_, w, cx| d_res(WorkspaceAction::ResumeAction, w, cx),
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
            move |_, w, cx| d_pau(WorkspaceAction::PauseAction, w, cx),
        ))
        .when(is_stopped, |row| {
            row.child(header_icon_btn(
                "btn-purge",
                t.t("task.purge-record"),
                IconName::Eraser,
                false,
                None,
                palette,
                move |_, w, cx| d_pur(WorkspaceAction::PurgeCompleted, w, cx),
            ))
        })
}

fn render_header(
    props: &TasksViewProps<'_>,
    current_page: &[TaskItem],
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mx = if window.viewport_size().width < px(568.) {
        px(16.)
    } else {
        px(36.)
    };
    #[cfg(not(target_os = "macos"))]
    let pr = px(128.);
    #[cfg(target_os = "macos")]
    let pr = px(0.);

    mo_enter(
        h_flex()
            .mx(mx)
            .pt(px(8.))
            .pb(px(8.))
            .pr(pr)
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
            .child(render_header_actions(
                props,
                current_page,
                t,
                palette,
                dispatch,
                window,
                cx,
            )),
        "tasks-header",
        EnterPreset::HeaderEnter,
        cx,
    )
}

fn build_toolbar_options(
    props: &TasksViewProps<'_>,
    t: &I18n,
    dispatch: &Dispatch,
) -> (
    Vec<DropdownOption>,
    Vec<DropdownOption>,
    Vec<DropdownOption>,
) {
    let mut tag_opts = vec![DropdownOption {
        id: "tag-opt-all".into(),
        label: t.t("task.filter-tag-all").into(),
        selected: props.selected_tag.is_none(),
        on_select: {
            let d = dispatch.clone();
            Box::new(move |_, w, cx| d(WorkspaceAction::SelectTag(None), w, cx))
        },
    }];
    for tag in props.tags {
        let owned = tag.clone();
        let d = dispatch.clone();
        tag_opts.push(DropdownOption {
            id: SharedString::from(format!("tag-opt-{tag}")).into(),
            label: tag.clone().into(),
            selected: props.selected_tag == Some(tag.as_str()),
            on_select: Box::new(move |_, w, cx| {
                d(WorkspaceAction::SelectTag(Some(owned.clone())), w, cx);
            }),
        });
    }
    let sort_opts = [
        TaskSortBy::Default,
        TaskSortBy::Name,
        TaskSortBy::Size,
        TaskSortBy::Time,
    ]
    .into_iter()
    .map(|sb| {
        let d = dispatch.clone();
        DropdownOption {
            id: SharedString::from(format!("sort-{sb:?}")).into(),
            label: t.t(sort_label_key(sb)).into(),
            selected: props.sort_by == sb,
            on_select: Box::new(move |_, w, cx| d(WorkspaceAction::ChangeSort(sb), w, cx)),
        }
    })
    .collect();
    let ps_opts = [10usize, 20, 50, 100]
        .into_iter()
        .map(|n| {
            let d = dispatch.clone();
            DropdownOption {
                id: SharedString::from(format!("ps-opt-{n}")).into(),
                label: t
                    .t_args("task.tasks-per-page", &[("count", &n.to_string())])
                    .into(),
                selected: props.page_size == n,
                on_select: Box::new(move |_, w, cx| d(WorkspaceAction::ChangePageSize(n), w, cx)),
            }
        })
        .collect();
    (tag_opts, sort_opts, ps_opts)
}

fn render_toolbar_controls(
    props: &TasksViewProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let tag_open = props.open_menu == Some(TaskToolbarMenu::Tag);
    let sort_open = props.open_menu == Some(TaskToolbarMenu::Sort);
    let ps_open = props.open_menu == Some(TaskToolbarMenu::PageSize);
    let tag_sample = popover_presence("task-menu-tag", tag_open, window, cx);
    let sort_sample = popover_presence("task-menu-sort", sort_open, window, cx);
    let ps_sample = popover_presence("task-menu-ps", ps_open, window, cx);
    let (tag_opts, sort_opts, ps_opts) = build_toolbar_options(props, t, dispatch);
    let (d_tag, d_sort, d_dir, d_ps) = (
        dispatch.clone(),
        dispatch.clone(),
        dispatch.clone(),
        dispatch.clone(),
    );

    h_flex()
        .items_center()
        .gap(px(6.))
        .when(!props.tags.is_empty(), |row| {
            row.child(dropdown_menu(
                DropdownSpec {
                    btn_id: "toolbar-tag-btn",
                    label: props
                        .selected_tag
                        .map(str::to_string)
                        .unwrap_or_else(|| t.t("task.filter-tag-placeholder"))
                        .into(),
                    active: props.selected_tag.is_some(),
                    open: tag_open,
                    sample: tag_sample,
                    min_w: 130.0,
                },
                tag_opts,
                palette,
                move |_, w, cx| {
                    d_tag(
                        WorkspaceAction::ToggleMenu((!tag_open).then_some(TaskToolbarMenu::Tag)),
                        w,
                        cx,
                    );
                },
            ))
        })
        .child(dropdown_menu(
            DropdownSpec {
                btn_id: "toolbar-sort-btn",
                label: t.t(sort_label_key(props.sort_by)).into(),
                active: props.sort_by != TaskSortBy::Default,
                open: sort_open,
                sample: sort_sample,
                min_w: 140.0,
            },
            sort_opts,
            palette,
            move |_, w, cx| {
                d_sort(
                    WorkspaceAction::ToggleMenu((!sort_open).then_some(TaskToolbarMenu::Sort)),
                    w,
                    cx,
                );
            },
        ))
        .child(
            IconBtn::new(
                "toolbar-sort-dir",
                if props.sort_asc {
                    IconName::ArrowUpNarrowWide
                } else {
                    IconName::ArrowDownNarrowWide
                },
            )
            .on_click(move |_, w, cx| d_dir(WorkspaceAction::ToggleSortDir, w, cx))
            .render(palette),
        )
        .child(dropdown_menu(
            DropdownSpec {
                btn_id: "toolbar-pagesize-btn",
                label: t
                    .t_args(
                        "task.tasks-per-page",
                        &[("count", &props.page_size.to_string())],
                    )
                    .into(),
                active: false,
                open: ps_open,
                sample: ps_sample,
                min_w: 130.0,
            },
            ps_opts,
            palette,
            move |_, w, cx| {
                d_ps(
                    WorkspaceAction::ToggleMenu((!ps_open).then_some(TaskToolbarMenu::PageSize)),
                    w,
                    cx,
                );
            },
        ))
}

fn render_toolbar(
    props: &TasksViewProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let mx = if window.viewport_size().width < px(568.) {
        px(16.)
    } else {
        px(36.)
    };
    let search_focused = props.search_input.focus_handle(cx).is_focused(window);
    let search_w = smooth_px(
        "task-search-width",
        if search_focused { px(210.) } else { px(180.) },
        160,
        window,
        cx,
    );

    h_flex()
        .mx(mx)
        .py(px(8.))
        .items_center()
        .justify_between()
        .gap(px(8.))
        .flex_wrap()
        .child(render_toolbar_controls(
            props, t, palette, dispatch, window, cx,
        ))
        .child(
            search_input(props.search_input, palette, 26.)
                .w(search_w)
                .bg(palette.surface_2)
                .focus_bordered(false)
                .border_color(
                    palette
                        .primary
                        .opacity(if search_focused { 0.4 } else { 0. }),
                )
                .text_size(px(11.5))
                .font_medium(),
        )
}

fn render_pagination(
    page: usize,
    total_pages: usize,
    mx: gpui_kit::Pixels,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Div {
    let d_prev = dispatch.clone();
    let d_next = dispatch.clone();
    h_flex()
        .mx(mx)
        .py(px(8.))
        .border_t_1()
        .border_color(palette.border)
        .items_center()
        .justify_between()
        .child(
            UiBtn::new("pagination-prev", t.t("task.pagination-prev"))
                .disabled(page <= 1)
                .on_click(move |_, w, cx| {
                    d_prev(WorkspaceAction::ChangePage(page.saturating_sub(1)), w, cx);
                })
                .render(palette, cx),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(palette.text_2)
                .child(format!("{page} / {total_pages}")),
        )
        .child(
            UiBtn::new("pagination-next", t.t("task.pagination-next"))
                .disabled(page >= total_pages)
                .on_click(move |_, w, cx| {
                    d_next(WorkspaceAction::ChangePage(page + 1), w, cx);
                })
                .render(palette, cx),
        )
}

#[derive(Default)]
struct DragEdgeScroll {
    bounds: Option<Bounds<Pixels>>,
    running: bool,
}

fn drag_edge_step(bounds: Bounds<Pixels>, pos: gpui_kit::Point<Pixels>) -> f32 {
    if !bounds.contains(&pos) {
        return 0.0;
    }
    if pos.y < bounds.top() + px(44.) {
        14.0
    } else if pos.y > bounds.bottom() - px(44.) {
        -14.0
    } else {
        0.0
    }
}

fn step_drag_scroll(scroll: &ScrollHandle, step_y: f32) -> bool {
    let mut offset = scroll.offset();
    let prev_y = offset.y;
    offset.y = (offset.y + px(step_y)).clamp(-scroll.max_offset().y, px(0.));
    if offset.y == prev_y {
        return false;
    }
    scroll.set_offset(offset);
    true
}

fn handle_drag_edge_move(
    ev: &DragMoveEvent<DraggedTasks>,
    edge: &Entity<DragEdgeScroll>,
    scroll: &ScrollHandle,
    window: &mut Window,
    cx: &mut App,
) {
    let step_y = drag_edge_step(ev.bounds, ev.event.position);
    let mut start_loop = false;
    edge.update(cx, |state, _| {
        state.bounds = Some(ev.bounds);
        if step_y != 0.0 && !state.running {
            state.running = true;
            start_loop = true;
        }
    });
    if !start_loop {
        return;
    }
    if !step_drag_scroll(scroll, step_y) {
        edge.update(cx, |state, _| state.running = false);
        return;
    }
    let edge_loop = edge.clone();
    let scroll_loop = scroll.clone();
    window
        .spawn(cx, async move |cx| loop {
            cx.background_executor()
                .timer(Duration::from_millis(32))
                .await;
            let keep = cx
                .update(|window, cx| {
                    let step = if cx.has_active_drag() {
                        edge_loop
                            .read(cx)
                            .bounds
                            .map_or(0.0, |b| drag_edge_step(b, window.mouse_position()))
                    } else {
                        0.0
                    };
                    if step == 0.0 || !step_drag_scroll(&scroll_loop, step) {
                        edge_loop.update(cx, |s, _| s.running = false);
                        return false;
                    }
                    window.refresh();
                    true
                })
                .unwrap_or(false);
            if !keep {
                break;
            }
        })
        .detach();
}

fn render_task_list(
    props: &TasksViewProps<'_>,
    current_page: &[TaskItem],
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let mx = if window.viewport_size().width < px(568.) {
        px(16.)
    } else {
        px(36.)
    };
    if props.tasks.is_empty() {
        let d_add = dispatch.clone();
        return mo_enter(
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .gap(px(12.))
                .child(
                    Icon::new(IconName::Inbox)
                        .size(px(36.))
                        .text_color(palette.text_3),
                )
                .child(
                    div()
                        .text_size(px(13.))
                        .text_color(palette.text_2)
                        .child(t.t("task.no-task")),
                )
                .child(
                    UiBtn::new("empty-add-task", t.t("app.add-task"))
                        .primary()
                        .icon(IconName::Plus)
                        .on_click(move |_, w, cx| d_add(WorkspaceAction::OpenAddTask, w, cx))
                        .render(palette, cx),
                ),
            "tasks-empty",
            EnterPreset::Fade,
            cx,
        );
    }

    let reorder = props
        .can_reorder
        .then(|| ReorderPage::new(current_page, props.selected));
    let scroll = window
        .use_state(cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone();
    let edge = window.use_state(cx, |_, _| DragEdgeScroll::default());
    let mut rows = v_flex()
        .id("tasks-list-scroll")
        .flex_1()
        .overflow_y_scroll()
        .track_scroll(&scroll)
        .when(props.can_reorder, |el| {
            let edge = edge.clone();
            let scroll = scroll.clone();
            el.on_drag_move(move |ev: &DragMoveEvent<DraggedTasks>, window, cx| {
                handle_drag_edge_move(ev, &edge, &scroll, window, cx);
            })
        })
        .px(mx)
        .pt(px(4.))
        .pb(px(16.))
        .gap(px(if props.density == TaskDensity::Card {
            8.
        } else {
            2.
        }));

    for (index, task) in current_page.iter().enumerate() {
        let row = render_task_row(
            TaskRowProps {
                task,
                selected: props.selected.contains(&task.gid),
                files_collapsed: props.collapsed_files.contains(&task.gid),
                density: props.density,
                reorder: reorder.clone().map(|page| (page, index)),
            },
            t,
            palette,
            dispatch,
            window,
            cx,
        );
        rows = if cx.reduce_motion() || current_page.len() >= 120 {
            rows.child(row)
        } else {
            rows.child(row.relative().with_animations(
                SharedString::from(format!("task-enter-{}", task.gid)),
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
}

pub fn render_tasks_view(
    props: TasksViewProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let win_w = window.viewport_size().width;
    let mx = if win_w < px(568.) { px(16.) } else { px(36.) };
    let total = props.tasks.len();
    let page_size = props.page_size.max(1);
    let total_pages = total.div_ceil(page_size).max(1);
    let page = props.page.clamp(1, total_pages);
    let current_page = page_tasks(props.tasks, page, page_size);

    let header = render_header(&props, current_page, t, palette, dispatch, window, cx);
    let toolbar = render_toolbar(&props, t, palette, dispatch, window, cx);
    let list_area = render_task_list(&props, current_page, t, palette, dispatch, window, cx);
    let pagination = (total_pages > 1)
        .then(|| render_pagination(page, total_pages, mx, t, palette, dispatch, cx));

    let d_bg = dispatch.clone();
    h_flex()
        .id("tasks-view")
        .flex_1()
        .min_h_0()
        .w_full()
        .on_click(move |_, w, cx| d_bg(WorkspaceAction::ToggleMenu(None), w, cx))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(header)
                .child(toolbar)
                .child(list_area)
                .when_some(pagination, |el, p| el.child(p)),
        )
        .when_some(props.inline_detail, |el, det| el.child(det))
        .test_support()
}
