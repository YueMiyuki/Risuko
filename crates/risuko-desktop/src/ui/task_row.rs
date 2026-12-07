use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::MotionReveal;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, AnyElement, App, AppContext as _, Div, FocusHandle, InteractiveElement as _,
    IntoElement, Orientation, ParentElement as _, Role, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{bytes_to_size, format_eta};

use super::action::{Dispatch, TaskMove, WorkspaceAction};
use super::model::{format_scheduled_start, RowDoubleClick, TaskItem, TaskStatus, TaskToggleOp};
use super::motion::{inline_presence, pulsing_dot, smooth_f32};
use super::theme::RisukoPalette;
use super::widgets::{pill_badge, progress_bar};
use super::{icon_button, TaskDensity};

#[derive(Clone)]
pub(super) struct DraggedTasks {
    gids: Rc<[String]>,
    group: u8,
}

#[derive(Clone)]
pub struct ReorderPage {
    gids: Rc<[String]>,
    groups: Rc<[Option<u8>]>,
    selected: Rc<[(String, Option<u8>)]>,
}

impl ReorderPage {
    pub fn new(tasks: &[TaskItem], selected: &BTreeSet<String>) -> Self {
        let gids: Rc<[String]> = tasks.iter().map(|t| t.gid.clone()).collect();
        let groups: Rc<[Option<u8>]> = tasks.iter().map(|t| t.status.reorder_group()).collect();
        let selected = tasks
            .iter()
            .filter(|t| selected.contains(&t.gid))
            .map(|t| (t.gid.clone(), t.status.reorder_group()))
            .collect();
        Self {
            gids,
            groups,
            selected,
        }
    }

    fn group_at(&self, index: usize) -> Option<u8> {
        self.groups.get(index).copied().flatten()
    }

    fn drag(&self, index: usize, selected: bool) -> Option<DraggedTasks> {
        let group = self.group_at(index)?;
        let gids: Rc<[String]> = if selected {
            let same: Vec<String> = self
                .selected
                .iter()
                .filter(|(_, g)| *g == Some(group))
                .map(|(gid, _)| gid.clone())
                .collect();
            if same.is_empty() {
                Rc::from([self.gids[index].clone()])
            } else {
                same.into()
            }
        } else {
            Rc::from([self.gids[index].clone()])
        };
        Some(DraggedTasks { gids, group })
    }

    fn key_target(&self, index: usize, key: &str) -> Option<usize> {
        let group = self.group_at(index)?;
        let first = self.groups.iter().position(|g| *g == Some(group))?;
        let last = self.groups.iter().rposition(|g| *g == Some(group))?;
        match key {
            "up" | "left" => index
                .checked_sub(1)
                .filter(|i| self.group_at(*i) == Some(group)),
            "down" | "right" => Some(index + 1).filter(|i| self.group_at(*i) == Some(group)),
            "home" => Some(first),
            "end" => Some(last),
            _ => None,
        }
        .filter(|i| *i != index)
    }

    fn group_position(&self, index: usize) -> (usize, usize) {
        let Some(group) = self.group_at(index) else {
            return (1, 1);
        };
        let first = self
            .groups
            .iter()
            .position(|g| *g == Some(group))
            .unwrap_or(index);
        let len = self
            .groups
            .iter()
            .filter(|g| **g == Some(group))
            .count()
            .max(1);
        (index.saturating_sub(first) + 1, len)
    }
}

pub struct TaskRowProps<'a> {
    pub task: &'a TaskItem,
    pub selected: bool,
    pub files_collapsed: bool,
    pub density: TaskDensity,
    pub reorder: Option<(ReorderPage, usize)>,
}

fn toggle_icon(op: TaskToggleOp) -> IconName {
    match op {
        TaskToggleOp::StopSeeding => IconName::Square,
        TaskToggleOp::Pause => IconName::Pause,
        TaskToggleOp::StartNow | TaskToggleOp::Resume => IconName::Play,
        TaskToggleOp::Restart => IconName::RotateCcw,
    }
}

fn toggle_label_key(op: TaskToggleOp) -> &'static str {
    match op {
        TaskToggleOp::StopSeeding => "task.stop-seeding",
        TaskToggleOp::Pause => "task.pause-task",
        TaskToggleOp::StartNow => "task.start-now",
        TaskToggleOp::Resume => "task.resume-task",
        TaskToggleOp::Restart => "task.restart-task",
    }
}

fn row_action_btn(
    prefix: &str,
    gid: &str,
    label: String,
    icon: IconName,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    build: impl Fn() -> WorkspaceAction + 'static,
) -> AnyElement {
    let d = dispatch.clone();
    icon_button(SharedString::from(format!("{prefix}-{gid}")), label, 24.)
        .text_color(palette.text_2)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            d(build(), window, cx);
        })
        .child(Icon::new(icon).size(px(13.)))
        .into_any_element()
}

fn render_delete_action_btn(
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> impl IntoElement {
    let g_del = task.gid.clone();
    let d_del = dispatch.clone();
    let del_key = if matches!(
        task.status,
        TaskStatus::Complete | TaskStatus::Error { .. } | TaskStatus::Removed
    ) {
        "task.remove-record"
    } else {
        "task.delete-task"
    };
    icon_button(
        SharedString::from(format!("delete-{}", task.gid)),
        t.t(del_key),
        24.,
    )
    .text_color(palette.danger)
    .on_click(move |ev, window, cx| {
        cx.stop_propagation();
        d_del(
            WorkspaceAction::DeleteTask {
                gid: g_del.clone(),
                skip_confirm: ev.modifiers().shift,
            },
            window,
            cx,
        );
    })
    .child(Icon::new(IconName::Trash).size(px(13.)))
}

fn render_row_actions(
    task: &TaskItem,
    actions_focus: &FocusHandle,
    opacity: f32,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> Stateful<Div> {
    let op = task.status.primary_toggle_op();
    let (gid_t, name_t) = (task.gid.clone(), task.name.clone());
    let mut row = h_flex()
        .id(SharedString::from(format!("actions-{}", task.gid)))
        .track_focus(actions_focus)
        .h(px(18.))
        .items_center()
        .gap(px(1.))
        .flex_shrink_0()
        .opacity(opacity)
        .child(row_action_btn(
            "toggle",
            &task.gid,
            t.t(toggle_label_key(op)),
            toggle_icon(op),
            palette,
            dispatch,
            move || WorkspaceAction::ToggleTask {
                gid: gid_t.clone(),
                name: name_t.clone(),
                op,
            },
        ));

    if task.status.can_edit() {
        let g = task.gid.clone();
        row = row.child(row_action_btn(
            "edit",
            &task.gid,
            t.t("task.edit-task"),
            IconName::Pencil,
            palette,
            dispatch,
            move || WorkspaceAction::EditTask(g.clone()),
        ));
    }
    if task.status.can_schedule() && !task.is_bt {
        let g = task.gid.clone();
        let sched_key = if matches!(task.status, TaskStatus::Scheduled { .. }) {
            "task.reschedule-task"
        } else {
            "task.schedule-task"
        };
        row = row.child(row_action_btn(
            "sched",
            &task.gid,
            t.t(sched_key),
            IconName::Clock,
            palette,
            dispatch,
            move || WorkspaceAction::ScheduleTask(g.clone()),
        ));
    }
    if let Some(path) = task.primary_path.clone() {
        row = row.child(row_action_btn(
            "folder",
            &task.gid,
            t.t("task.show-in-folder"),
            IconName::Folder,
            palette,
            dispatch,
            move || WorkspaceAction::RevealFolder(path.clone()),
        ));
    }
    if let Some(uri) = task.copy_uri.clone() {
        row = row.child(row_action_btn(
            "copy",
            &task.gid,
            t.t("task.copy-link"),
            IconName::Link,
            palette,
            dispatch,
            move || WorkspaceAction::CopyLink(uri.clone()),
        ));
    }

    let g_det = task.gid.clone();
    row.child(row_action_btn(
        "detail",
        &task.gid,
        t.t("task.task-detail-title"),
        IconName::Info,
        palette,
        dispatch,
        move || WorkspaceAction::OpenDetail(g_det.clone()),
    ))
    .child(render_delete_action_btn(task, t, palette, dispatch))
}

fn render_meta_line(task: &TaskItem, t: &I18n, palette: RisukoPalette) -> Div {
    let size_text = if task.total_length > 0 {
        format!(
            "{} / {}",
            bytes_to_size(task.completed_length),
            bytes_to_size(task.total_length)
        )
    } else if task.completed_length > 0 {
        bytes_to_size(task.completed_length)
    } else {
        String::new()
    };
    let sched = format_scheduled_start(task.status.scheduled_start());
    let mut meta = h_flex()
        .items_center()
        .flex_wrap()
        .gap(px(8.))
        .text_size(px(11.5))
        .text_color(palette.text_3);
    if !size_text.is_empty() {
        meta = meta.child(size_text);
    }
    if task.download_speed > 0 {
        meta = meta.child(
            div()
                .text_color(palette.status_active)
                .child(format!("↓ {}/s", bytes_to_size(task.download_speed))),
        );
    }
    if task.upload_speed > 0 {
        meta = meta.child(
            div()
                .text_color(palette.status_seeding)
                .child(format!("↑ {}/s", bytes_to_size(task.upload_speed))),
        );
    }
    if task.download_speed > 0 && task.total_length > task.completed_length {
        let eta = format_eta(
            task.total_length - task.completed_length,
            task.download_speed,
        );
        meta = meta.child(format!("{} {eta}", t.t("task.remaining-prefix")));
    }
    if let Some(when) = sched {
        meta = meta.child(div().text_color(palette.status_scheduled).child(when));
    }
    if let Some(err) = task.status.error_message() {
        meta = meta.child(
            div()
                .text_color(palette.danger)
                .truncate()
                .child(err.to_string()),
        );
    }
    meta
}

fn render_bt_files(
    task: &TaskItem,
    collapsed: bool,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> Option<Div> {
    if !task.is_bt || task.files.len() <= 1 {
        return None;
    }
    let gid = task.gid.clone();
    let d = dispatch.clone();
    let open = !collapsed;
    let sample = inline_presence(
        SharedString::from(format!("bt-files-{}", task.gid)),
        open,
        150,
        110,
        window,
        cx,
    );
    let label = t.t_args(
        "task.bt-files-count",
        &[("count", &task.files.len().to_string())],
    );
    let mut wrap = v_flex().mt(px(4.)).gap(px(4.)).child(
        h_flex()
            .id(SharedString::from(format!("bt-files-toggle-{}", task.gid)))
            .items_center()
            .gap(px(4.))
            .cursor_pointer()
            .text_size(px(11.))
            .text_color(palette.text_3)
            .hover(|s| s.text_color(palette.text_1))
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                d(WorkspaceAction::ToggleFiles(gid.clone()), window, cx);
            })
            .child(
                Icon::new(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(11.)),
            )
            .child(label),
    );
    if sample.should_render() {
        let mut list = v_flex()
            .pl(px(14.))
            .gap(px(3.))
            .opacity(sample.progress.clamp(0.0, 1.0));
        for f in task.files.iter().take(12) {
            let frac = if f.length > 0 {
                (f.completed_length as f32 / f.length as f32).clamp(0.0, 1.0)
            } else {
                0.0
            };
            list = list.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.))
                    .text_size(px(11.))
                    .text_color(palette.text_2)
                    .child(div().flex_1().min_w_0().truncate().child(f.name.clone()))
                    .child(
                        div()
                            .w(px(64.))
                            .child(progress_bar(frac, palette.primary, 3., palette)),
                    )
                    .child(
                        div()
                            .w(px(58.))
                            .text_right()
                            .text_color(palette.text_3)
                            .child(bytes_to_size(f.length)),
                    ),
            );
        }
        wrap = wrap.child(list);
    }
    Some(wrap)
}

fn render_drag_handle(
    props: &TaskRowProps<'_>,
    page: ReorderPage,
    index: usize,
    group: &SharedString,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> Option<AnyElement> {
    let task = props.task;
    let drag = page.drag(index, props.selected)?;
    let (pos, total) = page.group_position(index);
    let label = if drag.gids.len() > 1 {
        format!("{} ({})", task.name, drag.gids.len())
    } else {
        task.name.clone()
    };
    let d_move = dispatch.clone();
    Some(
        h_flex()
            .id(SharedString::from(format!("drag-{}", task.gid)))
            .w(px(18.))
            .h(px(18.))
            .items_center()
            .justify_center()
            .text_color(palette.text_3)
            .opacity(0.0)
            .group_hover(group.clone(), |s| s.opacity(0.55))
            .focusable()
            .tab_stop(true)
            .role(Role::Slider)
            .aria_label(t.t("task.reorder-handle"))
            .aria_orientation(Orientation::Vertical)
            .aria_min_numeric_value(1.)
            .aria_max_numeric_value(total as f64)
            .aria_numeric_value(pos as f64)
            .cursor_grab()
            .focus(move |s| s.opacity(1.).text_color(palette.primary))
            .on_click(|_, _, cx| cx.stop_propagation())
            .on_drag(drag, move |_, _, _, cx| {
                cx.new(|_| gpui_kit::component::tooltip::Tooltip::new(label.clone()))
            })
            .on_key_down(move |event, window, cx| {
                if let Some(to) = page.key_target(index, &event.keystroke.key) {
                    d_move(
                        WorkspaceAction::MoveTask(TaskMove {
                            gids: vec![page.gids[index].clone()],
                            target: page.gids[to].clone(),
                            after: to > index,
                        }),
                        window,
                        cx,
                    );
                    window.prevent_default();
                    cx.stop_propagation();
                }
            })
            .child(Icon::new(IconName::GripVertical).size(px(14.)))
            .into_any_element(),
    )
}

fn render_row_header(
    props: &TaskRowProps<'_>,
    group: &SharedString,
    actions: Stateful<Div>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Div {
    let task = props.task;
    let dot = pulsing_dot(
        div()
            .w(px(7.))
            .h(px(7.))
            .rounded_full()
            .flex_shrink_0()
            .bg(task.status.dot_color(&palette)),
        SharedString::from(format!("dot-{}", task.gid)),
        matches!(task.status, TaskStatus::Active { .. }),
        cx,
    );
    let mut header = h_flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            h_flex()
                .items_center()
                .gap(px(7.))
                .flex_1()
                .min_w_0()
                .when_some(
                    props.reorder.clone().and_then(|(page, index)| {
                        render_drag_handle(props, page, index, group, t, palette, dispatch)
                    }),
                    |el, handle| el.child(handle),
                )
                .child(dot)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .font_medium()
                        .text_color(palette.text_1)
                        .child(task.name.clone()),
                )
                .child(pill_badge(
                    task.protocol.label(),
                    palette.text_2,
                    palette.surface_2,
                ))
                .when_some(task.tag.clone(), |el, tag| {
                    el.child(pill_badge(tag, palette.primary, palette.primary_soft))
                }),
        )
        .child(actions);

    if task.mirrors.len() > 1 {
        let count_lbl = t.t_args(
            "task.mirror-sources",
            &[("count", &task.mirrors.len().to_string())],
        );
        header = header.child(pill_badge(count_lbl, palette.text_2, palette.surface_2));
    }
    header
}

fn render_selected_mirrors(
    task: &TaskItem,
    selected: bool,
    t: &I18n,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) -> Option<AnyElement> {
    if task.mirrors.len() <= 1 {
        return None;
    }
    let panel = inline_presence(
        SharedString::from(format!("mirrors-{}", task.gid)),
        selected,
        200,
        200,
        window,
        cx,
    );
    if !panel.should_render() {
        return None;
    }
    let mut sub = v_flex()
        .id(SharedString::from(format!("mirror-list-{}", task.gid)))
        .on_click(|_, _, cx| cx.stop_propagation())
        .mt(px(4.))
        .pt(px(6.))
        .border_t_1()
        .border_color(palette.border)
        .gap(px(3.))
        .child(
            div()
                .text_size(px(11.))
                .text_color(palette.text_3)
                .child(t.t_args(
                    "task.mirror-sources",
                    &[("count", &task.mirrors.len().to_string())],
                )),
        );
    for m in task.mirrors.iter().take(6) {
        let status = if m.status.is_empty() {
            "waiting"
        } else {
            m.status.as_str()
        };
        let active = status.eq_ignore_ascii_case("used");
        sub = sub.child(
            h_flex()
                .justify_between()
                .gap(px(8.))
                .text_size(px(11.))
                .text_color(if active {
                    palette.text_1
                } else {
                    palette.text_2
                })
                .child(div().flex_1().min_w_0().truncate().child(m.uri.clone()))
                .child(
                    div()
                        .text_color(if active {
                            palette.primary
                        } else {
                            palette.text_3
                        })
                        .child(status.to_string()),
                ),
        );
    }
    Some(
        MotionReveal::new(
            SharedString::from(format!("mirror-height-{}", task.gid)),
            panel.progress,
            sub.into_any_element(),
        )
        .into_any_element(),
    )
}

fn dispatch_row_double_click(
    dbl_action: RowDoubleClick,
    gid: &str,
    name: &str,
    path: Option<&str>,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) {
    match dbl_action {
        RowDoubleClick::OpenFile => {
            if let Some(path) = path {
                dispatch(
                    WorkspaceAction::OpenFile {
                        path: path.to_string(),
                        name: name.to_string(),
                    },
                    window,
                    cx,
                );
            }
        }
        RowDoubleClick::Toggle(op) => dispatch(
            WorkspaceAction::ToggleTask {
                gid: gid.to_string(),
                name: name.to_string(),
                op,
            },
            window,
            cx,
        ),
    }
}

fn attach_drop_handlers(
    row: Stateful<Div>,
    gid: &str,
    target_group: u8,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> Stateful<Div> {
    let midpoint = Rc::new(Cell::new(px(0.)));
    let measure = midpoint.clone();
    let indicator = midpoint.clone();
    let target = gid.to_owned();
    let check_target = gid.to_owned();
    let d_move = dispatch.clone();
    row.relative()
        .on_prepaint(move |bounds, _, _| measure.set(bounds.center().y))
        .can_drop(move |value, _, _| {
            value.downcast_ref::<DraggedTasks>().is_some_and(|drag| {
                drag.group == target_group && !drag.gids.contains(&check_target)
            })
        })
        .drag_over::<DraggedTasks>(move |style, _, window, _| {
            if window.mouse_position().y > indicator.get() {
                style.border_b_2()
            } else {
                style.border_t_2()
            }
            .border_color(palette.primary)
        })
        .on_drop(move |drag: &DraggedTasks, window, cx| {
            d_move(
                WorkspaceAction::MoveTask(TaskMove {
                    gids: drag.gids.to_vec(),
                    target: target.clone(),
                    after: window.mouse_position().y > midpoint.get(),
                }),
                window,
                cx,
            );
        })
}

fn style_row_surface(
    row: Stateful<Div>,
    density: TaskDensity,
    selected: bool,
    palette: RisukoPalette,
) -> Stateful<Div> {
    if density == TaskDensity::Card {
        row.px(px(14.))
            .py(px(11.))
            .rounded(px(8.))
            .border_1()
            .bg(if selected {
                palette.primary_soft
            } else {
                palette.surface_1
            })
            .border_color(if selected {
                palette.primary_selected_border
            } else {
                palette.border
            })
    } else {
        row.px(px(12.))
            .py(px(9.))
            .rounded(px(6.))
            .border_b_1()
            .border_color(palette.border)
            .when(selected, |el| el.bg(palette.primary_soft))
            .when(!selected, |el| el.hover(|s| s.bg(palette.surface_1)))
    }
}

pub fn render_task_row(
    props: TaskRowProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement + Styled + 'static {
    let task = props.task;
    let group = SharedString::from(format!("row-{}", task.gid));
    let interaction = window.use_keyed_state(
        SharedString::from(format!("row-interaction-{}", task.gid)),
        cx,
        |_, cx| (cx.focus_handle(), false),
    );
    let (actions_focus, hovered) = interaction.read(cx).clone();
    let show_actions = hovered || actions_focus.contains_focused(window, cx);
    let actions_opacity = smooth_f32(
        SharedString::from(format!("actions-opacity-{}", task.gid)),
        if show_actions { 1. } else { 0. },
        120,
        window,
        cx,
    );
    let actions = render_row_actions(task, &actions_focus, actions_opacity, t, palette, dispatch);

    let bt_files = render_bt_files(
        task,
        props.files_collapsed,
        t,
        palette,
        dispatch,
        window,
        cx,
    );
    let mirror_list = if bt_files.is_none() {
        render_selected_mirrors(task, props.selected, t, palette, window, cx)
    } else {
        None
    };

    let body = v_flex()
        .gap(px(6.))
        .w_full()
        .child(render_row_header(
            &props, &group, actions, t, palette, dispatch, cx,
        ))
        .child(progress_bar(
            task.progress(),
            task.status.bar_color(&palette),
            3.5,
            palette,
        ))
        .child(render_meta_line(task, t, palette))
        .when_some(bt_files, |el, files| el.child(files))
        .when_some(mirror_list, |el, mirrors| el.child(mirrors));

    let g_click = task.gid.clone();
    let name_click = task.name.clone();
    let path_click = task.primary_path.clone();
    let dbl_action = task.status.double_click_action();
    let d_click = dispatch.clone();
    let base = div()
        .id(SharedString::from(format!("task-row-{}", task.gid)))
        .on_hover(move |hovered, _, cx| {
            interaction.update(cx, |s, cx| {
                s.1 = *hovered;
                cx.notify();
            });
        })
        .group(group)
        .w_full()
        .flex_shrink_0()
        .cursor_pointer();
    let mut row = style_row_surface(base, props.density, props.selected, palette).on_click(
        move |ev, window, cx| {
            if cx.has_active_drag() {
                return;
            }
            match ev.click_count() {
                1 => d_click(
                    WorkspaceAction::SelectTask {
                        gid: g_click.clone(),
                        modifiers: ev.modifiers(),
                    },
                    window,
                    cx,
                ),
                2 => dispatch_row_double_click(
                    dbl_action,
                    &g_click,
                    &name_click,
                    path_click.as_deref(),
                    &d_click,
                    window,
                    cx,
                ),
                _ => {}
            }
        },
    );
    if props.reorder.is_some() {
        if let Some(target_group) = task.status.reorder_group() {
            row = attach_drop_handlers(row, &task.gid, target_group, palette, dispatch);
        }
    }
    row.child(body)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use serde_json::json;

    use super::ReorderPage;
    use crate::ui::model::TaskItem;

    fn task(gid: &str, status: &str) -> TaskItem {
        TaskItem::from_value(&json!({
            "gid": gid,
            "status": status,
            "files": [{ "path": format!("/dl/{gid}.bin"), "length": "10", "completedLength": "5" }]
        }))
    }

    #[test]
    fn reorder_page_keeps_drag_and_keyboard_within_status_group() {
        let tasks = vec![
            task("a1", "active"),
            task("a2", "active"),
            task("w1", "waiting"),
            task("w2", "paused"),
            task("c1", "complete"),
        ];
        let sel = BTreeSet::from(["a1".to_string(), "w1".to_string()]);
        let page = ReorderPage::new(&tasks, &sel);

        assert_eq!(page.key_target(0, "down"), Some(1));
        assert_eq!(page.key_target(1, "down"), None);
        assert_eq!(page.key_target(1, "end"), None);
        assert_eq!(page.key_target(2, "up"), None);
        assert_eq!(page.key_target(2, "down"), Some(3));
        assert_eq!(page.key_target(3, "home"), Some(2));
        assert_eq!(page.key_target(4, "up"), None);

        let drag_a = page.drag(0, true).expect("active drag");
        assert_eq!(drag_a.gids.as_ref(), &["a1".to_string()]);
        assert_eq!(drag_a.group, 0);
        assert!(page.drag(4, false).is_none());
    }
}
