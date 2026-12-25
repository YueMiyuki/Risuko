use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, LogicalStyledExt as _};
use gpui_kit::component::input::InputState;
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex, Disableable as _, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, radians, Animation, AnimationExt as _, AnyElement, App, Bounds, Div, DragMoveEvent,
    Entity, Focusable as _, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, Point, ScrollHandle, SharedString,
    Stateful, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::utils::format::{bytes_to_size_precision, format_progress_percent};
use risuko_core::{TaskSortBy, TaskViewFilter};

use super::action::{Dispatch, WorkspaceAction};
use super::model::{filter_title_key, sort_label_key, BackgroundRefreshMode, TaskItem};
use super::motion::{
    inline_presence, mo_enter, popover_presence, risuko_ease_out, rtl_icon, smooth_px, EnterPreset,
};
use super::shared_element::RowGeometry;
use super::spacing::{gap, inset, page_inset};
use super::task_row::{render_task_row, DraggedTasks, ReorderPage, RowMotion, TaskRowProps};
use super::theme::{sp, tabular_nums, RisukoPalette};
use super::widgets::{
    dropdown_menu, loading_overlay, DropdownOption, DropdownSpec, IconBtn, UiBtn,
};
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
    pub tab_total_bytes: u64,
    pub tab_completed_bytes: u64,
    pub tags: &'a [String],
    pub selected_tag: Option<&'a str>,
    pub selected: &'a BTreeSet<String>,
    pub collapsed_files: &'a BTreeSet<String>,
    pub sort_by: TaskSortBy,
    pub sort_asc: bool,
    pub page: usize,
    pub page_size: usize,
    pub density: TaskDensity,
    pub background_refresh: BackgroundRefreshMode,
    pub search_input: &'a Entity<InputState>,
    pub can_reorder: bool,
    pub open_menu: Option<TaskToolbarMenu>,
    pub refresh_spin_at: Option<Instant>,
    pub action_loading_text: Option<&'a str>,
    pub detail_slot: Pixels,
    pub away_gid: Option<&'a str>,
    pub geometry: &'a RowGeometry,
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
    icon: impl Into<Icon>,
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
    t: &I18n,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) -> Option<Div> {
    let sum_total = props.tab_total_bytes;
    let sum_done = props.tab_completed_bytes;
    let pct_str = format_progress_percent(sum_total, sum_done);
    let loc = t.locale();
    let show_prog = !matches!(
        props.filter,
        TaskViewFilter::Completed | TaskViewFilter::Stopped | TaskViewFilter::Scheduled
    ) && sum_total > 0
        && props.tasks_filter == props.filter;
    let prog_sample = inline_presence("task-hdr-total-prog", show_prog, 150, 110, window, cx);
    prog_sample.should_render().then(|| {
        let size_lbl = ltr_value(
            loc,
            &format!(
                "{} / {}",
                bytes_to_size_precision(sum_done, 1),
                bytes_to_size_precision(sum_total, 1)
            ),
        );
        h_flex()
            .flex_row_dir(cx)
            .h(px(24.))
            .px(inset::CONTROL)
            .me(gap::BOUND, cx)
            .rounded(px(6.))
            .bg(palette.surface_2)
            .opacity(prog_sample.progress.clamp(0.0, 1.0))
            .items_center()
            .gap(gap::BOUND)
            .text_size(sp(11.))
            .font_features(tabular_nums())
            .child(div().text_color(palette.text_2).child(size_lbl))
            .child(div().text_color(palette.text_3).child("·"))
            .child(
                div()
                    .font_bold()
                    .text_color(palette.text_1)
                    .child(ltr_value(loc, &pct_str)),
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
    let total_prog = render_total_progress_pill(props, t, palette, window, cx);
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
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::BOUND)
        .when_some(total_prog, |row, pill| row.child(pill))
        .child(header_icon_btn(
            "hdr-select-all",
            t.t(if all_page_selected {
                "task.deselect-all-task"
            } else {
                "task.select-all-task"
            }),
            rtl_icon(IconName::ListChecks, t.is_rtl()),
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
    let mx = page_inset(window.viewport_size().width);

    mo_enter(
        h_flex()
            .flex_row_dir(cx)
            .mx(mx)
            .pt(inset::CONTROL)
            .pb(inset::CONTROL)
            .border_b_1()
            .border_color(palette.border)
            .items_center()
            .justify_between()
            .gap(gap::GROUP)
            .child(
                div()
                    .id("task-filter-title")
                    .text_size(sp(15.))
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
    let ps_opts = [10usize, 20, 30, 40, 50]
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

fn render_sort_dir_btn(
    sort_asc: bool,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: Dispatch,
) -> AnyElement {
    let tip = t.t(if sort_asc {
        "task.sort-ascending"
    } else {
        "task.sort-descending"
    });
    IconBtn::new(
        "toolbar-sort-dir",
        if sort_asc {
            IconName::ArrowUpNarrowWide
        } else {
            IconName::ArrowDownNarrowWide
        },
    )
    .tooltip(tip)
    .on_click(move |_, w, cx| dispatch(WorkspaceAction::ToggleSortDir, w, cx))
    .render(palette)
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

    let rtl = t.is_rtl();
    let show_tag = !props.tags.is_empty() || props.selected_tag.is_some();
    let show_sort_dir = props.sort_by != TaskSortBy::Default;
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .when(show_tag, |row| {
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
                    rtl,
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
                rtl,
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
        .when(show_sort_dir, |row| {
            row.child(render_sort_dir_btn(props.sort_asc, t, palette, d_dir))
        })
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
                rtl,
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
    let mx = page_inset(window.viewport_size().width);
    let search_focused = props.search_input.focus_handle(cx).is_focused(window);
    let search_w = smooth_px(
        "task-search-width",
        if search_focused { px(210.) } else { px(180.) },
        200,
        window,
        cx,
    );

    h_flex()
        .flex_row_dir(cx)
        .mx(mx)
        .py(inset::CONTROL)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .flex_wrap()
        .child(
            search_input(props.search_input, palette, 26., cx)
                .w(search_w)
                .bg(palette.surface_2)
                .focus_bordered(false)
                .border_color(
                    palette
                        .primary
                        .opacity(if search_focused { 0.4 } else { 0. }),
                )
                .text_size(sp(11.5))
                .font_medium(),
        )
        .child(render_toolbar_controls(
            props, t, palette, dispatch, window, cx,
        ))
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
        .flex_row_dir(cx)
        .mx(mx)
        .py(inset::WELL)
        .border_t_1()
        .border_color(palette.border)
        .items_center()
        .justify_center()
        .gap(gap::GROUP)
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
                .text_size(sp(12.))
                .font_features(tabular_nums())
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
struct MarqueeState {
    dragging: bool,
    moved: bool,
    start_content: Point<Pixels>,
    current: Point<Pixels>,
    base_selected: BTreeSet<String>,
    list_bounds: Option<Bounds<Pixels>>,
    geometry: RowGeometry,
    suppress_next_click: Rc<Cell<bool>>,
}

impl MarqueeState {
    fn rect(&self, scroll_offset: Point<Pixels>) -> Option<Bounds<Pixels>> {
        if !(self.dragging && self.moved) {
            return None;
        }
        let start_screen = gpui_kit::point(
            self.start_content.x + scroll_offset.x,
            self.start_content.y + scroll_offset.y,
        );
        let x1 = start_screen.x.min(self.current.x);
        let y1 = start_screen.y.min(self.current.y);
        let x2 = start_screen.x.max(self.current.x);
        let y2 = start_screen.y.max(self.current.y);
        Some(Bounds::new(
            gpui_kit::point(x1, y1),
            gpui_kit::size(x2 - x1, y2 - y1),
        ))
    }

    fn hits(&self, rect: Bounds<Pixels>) -> Vec<String> {
        let mut selected = self.base_selected.clone();
        selected.extend(self.geometry.touching(rect));
        selected.into_iter().collect()
    }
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

fn render_empty_state(
    filtered: bool,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> AnyElement {
    let d_btn = dispatch.clone();
    let (label, btn_id, btn_label, btn_icon, act) = if filtered {
        (
            t.t("app.flyout-no-match"),
            "empty-clear-filter",
            t.t("task.clear-filter"),
            IconName::X,
            WorkspaceAction::ClearSearch,
        )
    } else {
        (
            t.t("task.no-task"),
            "empty-add-task",
            t.t("app.add-task"),
            IconName::Plus,
            WorkspaceAction::OpenAddTask,
        )
    };
    mo_enter(
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(gap::GROUP)
            .child(
                h_flex()
                    .size(px(48.))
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
                    .text_size(sp(13.))
                    .text_color(palette.text_3)
                    .child(label),
            )
            .child(
                UiBtn::new(btn_id, btn_label)
                    .icon(btn_icon)
                    .on_click(move |_, w, cx| d_btn(act.clone(), w, cx))
                    .render(palette, cx),
            ),
        "tasks-empty",
        EnterPreset::Fade,
        cx,
    )
}

fn render_marquee_overlay(
    marquee: &Entity<MarqueeState>,
    scroll: &ScrollHandle,
    palette: RisukoPalette,
    cx: &App,
) -> Option<Div> {
    let st = marquee.read(cx);
    let rect = st.rect(scroll.offset())?;
    let list_b = st.list_bounds?;
    let left = (rect.left() - list_b.left()).max(px(0.));
    let top = (rect.top() - list_b.top()).max(px(0.));
    let right = (rect.right() - list_b.left()).min(list_b.size.width);
    let bottom = (rect.bottom() - list_b.top()).min(list_b.size.height);
    if right <= left || bottom <= top {
        return None;
    }
    Some(
        div()
            .absolute()
            .left(left)
            .top(top)
            .w((right - left).max(px(1.)))
            .h((bottom - top).max(px(1.)))
            .bg(palette.marquee_fill)
            .border_1()
            .border_color(palette.marquee_border),
    )
}

fn finish_marquee(marquee: &Entity<MarqueeState>, cx: &mut App) {
    marquee.update(cx, |s, cx| {
        if s.dragging {
            if s.moved {
                s.suppress_next_click.set(true);
            }
            s.dragging = false;
            s.moved = false;
            cx.notify();
        }
    });
}

fn attach_marquee_handlers(
    el: Stateful<Div>,
    marquee: &Entity<MarqueeState>,
    scroll: &ScrollHandle,
    selected: &BTreeSet<String>,
    dispatch: &Dispatch,
) -> Stateful<Div> {
    let m_down = marquee.clone();
    let m_move = marquee.clone();
    let m_up = marquee.clone();
    let m_up_out = marquee.clone();
    let m_pre = marquee.clone();
    let s_down = scroll.clone();
    let s_move = scroll.clone();
    let cur_sel = selected.clone();
    let d_sel = dispatch.clone();
    el.on_prepaint(move |bounds, _, cx| {
        m_pre.update(cx, |s, _| s.list_bounds = Some(bounds));
    })
    .on_mouse_down(MouseButton::Left, move |ev: &MouseDownEvent, _, cx| {
        if cx.has_active_drag() {
            return;
        }
        let additive = ev.modifiers.shift || ev.modifiers.control || ev.modifiers.platform;
        let offset = s_down.offset();
        m_down.update(cx, |s, _| {
            s.dragging = true;
            s.moved = false;
            s.suppress_next_click.set(false);
            s.start_content = gpui_kit::point(ev.position.x - offset.x, ev.position.y - offset.y);
            s.current = ev.position;
            s.base_selected = if additive {
                cur_sel.clone()
            } else {
                BTreeSet::new()
            };
        });
    })
    .on_mouse_move(move |ev: &MouseMoveEvent, window, cx| {
        if cx.has_active_drag() || !ev.dragging() {
            return;
        }
        let offset = s_move.offset();
        let hits = m_move.update(cx, |s, cx| {
            if !s.dragging {
                return None;
            }
            s.current = ev.position;
            let start_x = s.start_content.x + offset.x;
            let start_y = s.start_content.y + offset.y;
            let dx = f32::from(ev.position.x - start_x).abs();
            let dy = f32::from(ev.position.y - start_y).abs();
            if dx >= 4.0 || dy >= 4.0 {
                s.moved = true;
            }
            cx.notify();
            s.rect(offset).map(|r| s.hits(r))
        });
        if let Some(gids) = hits {
            d_sel(WorkspaceAction::SetSelectedTasks(gids), window, cx);
        }
    })
    .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
        finish_marquee(&m_up, cx);
    })
    .on_mouse_up_out(MouseButton::Left, move |_: &MouseUpEvent, _, cx| {
        finish_marquee(&m_up_out, cx);
    })
}

fn row_gap(density: TaskDensity) -> Pixels {
    match density {
        TaskDensity::Card => gap::PEER,
        TaskDensity::Compact => gap::BOUND,
    }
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
    let mx = page_inset(window.viewport_size().width);
    let filtered =
        !props.search_input.read(cx).value().trim().is_empty() || props.selected_tag.is_some();
    props.geometry.reset();
    if props.tasks.is_empty() {
        return render_empty_state(filtered, t, palette, dispatch, cx);
    }

    let reorder = props
        .can_reorder
        .then(|| ReorderPage::new(current_page, props.selected));
    let scroll = window
        .use_state(cx, |_, _| ScrollHandle::new())
        .read(cx)
        .clone();
    let edge = window.use_state(cx, |_, _| DragEdgeScroll::default());
    let marquee = window.use_state(cx, |_, _| MarqueeState {
        geometry: props.geometry.clone(),
        ..MarqueeState::default()
    });
    let suppress_click = marquee.read(cx).suppress_next_click.clone();

    let mut rows = attach_marquee_handlers(
        v_flex()
            .id("tasks-list-scroll")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&scroll),
        &marquee,
        &scroll,
        props.selected,
        dispatch,
    )
    .when(props.can_reorder, |el| {
        let edge = edge.clone();
        let scroll = scroll.clone();
        el.on_drag_move(move |ev: &DragMoveEvent<DraggedTasks>, window, cx| {
            handle_drag_edge_move(ev, &edge, &scroll, window, cx);
        })
    })
    .px(mx)
    .pt(inset::CHIP)
    .pb(inset::CARD)
    .gap(row_gap(props.density));

    let row_motion = if props.background_refresh.should_refresh_window(window) {
        RowMotion::Live
    } else {
        RowMotion::Paused
    };

    for (index, task) in current_page.iter().enumerate() {
        let gid_b = task.gid.clone();
        let geometry = props.geometry.clone();
        let row = render_task_row(
            TaskRowProps {
                task,
                selected: props.selected.contains(&task.gid),
                files_collapsed: props.collapsed_files.contains(&task.gid),
                density: props.density,
                motion: row_motion,
                reorder: reorder.clone().map(|page| (page, index)),
                suppress_click: Some(suppress_click.clone()),
                geometry: props.geometry,
            },
            t,
            palette,
            dispatch,
            window,
            cx,
        );
        let wrapped = div()
            .w_full()
            .on_prepaint(move |bounds, _, _| {
                geometry.set_frame(&gid_b, bounds);
            })
            .child(
                div()
                    .when(props.away_gid == Some(task.gid.as_str()), |el| {
                        el.opacity(0.)
                    })
                    .child(row),
            );
        rows = if cx.reduce_motion() || current_page.len() >= 120 {
            rows.child(wrapped)
        } else {
            rows.child(wrapped.relative().with_animations(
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
    let overlay = render_marquee_overlay(&marquee, &scroll, palette, cx);
    let geometry = props.geometry.clone();
    div()
        .on_prepaint(move |bounds, _, _| geometry.set_viewport(bounds))
        .relative()
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_hidden()
        .child(rows)
        .vertical_scrollbar(&scroll)
        .when_some(overlay, |el, ov| el.child(ov))
        .into_any_element()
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
    let mx = page_inset(win_w);
    let total = props.tasks.len();
    let page_size = props.page_size.max(1);
    let total_pages = total.div_ceil(page_size).max(1);
    let page = props.page.clamp(1, total_pages);
    let current_page = page_tasks(props.tasks, page, page_size);

    let header = render_header(&props, current_page, t, palette, dispatch, window, cx);
    let toolbar = render_toolbar(&props, t, palette, dispatch, window, cx);
    let list_area = render_task_list(&props, current_page, t, palette, dispatch, window, cx);
    let pagination = (!props.tasks.is_empty())
        .then(|| render_pagination(page, total_pages, mx, t, palette, dispatch, cx));
    let overlay = loading_overlay(
        props.action_loading_text.is_some(),
        props
            .action_loading_text
            .map(|s| SharedString::from(s.to_string())),
        "tasks-action-loading",
        cx,
    );

    let d_bg = dispatch.clone();
    h_flex()
        .id("tasks-view")
        .flex_row_dir(cx)
        .flex_1()
        .min_h_0()
        .w_full()
        .on_click(move |_, w, cx| d_bg(WorkspaceAction::ToggleMenu(None), w, cx))
        .child(
            v_flex()
                .relative()
                .flex_1()
                .min_w_0()
                .h_full()
                .child(header)
                .child(toolbar)
                .child(list_area)
                .when_some(pagination, |el, p| el.child(p))
                .when_some(overlay, |el, ov| el.child(ov)),
        )
        .child(div().w(props.detail_slot).h_full().flex_shrink_0())
        .test_support()
}
