use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::motion::MotionReveal;
use gpui_kit::base::ScrollBounce;
use gpui_kit::base::{ElementExt as _, LogicalStyledExt as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, point, px, uniform_list, AnyElement, App, AppContext as _, BoxShadow, Div,
    FocusHandle, Hsla, InteractiveElement as _, IntoElement, MouseButton, Orientation,
    ParentElement as _, Pixels, Role, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled, TestSupportExt as _, UniformListScrollHandle, Window,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::utils::format::{
    bytes_to_size, bytes_to_size_precision, format_eta_localized, format_progress_percent,
};

use super::action::{Dispatch, TaskMove, WorkspaceAction};
use super::model::{
    format_epoch_local, MirrorItem, RowDoubleClick, TaskFile, TaskItem, TaskStatus, TaskToggleOp,
    TaskWarning,
};
use super::motion::{directional_icon, inline_presence, pulsing_dot, smooth_f32};
use super::shared_element::RowGeometry;
use super::spacing::{gap, inset};
use super::theme::{sp, tabular_nums, RisukoPalette};
use super::widgets::{pill_badge, progress_bar, smooth_progress_bar, IconBtn};
use super::{icon_button, TaskDensity, VIRTUAL_ROWS_ABOVE};

const HANDLE_SIZE: Pixels = px(16.);
const HEADER_HEIGHT: Pixels = px(20.);
const BT_FILES_HEIGHT: Pixels = px(168.);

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RowMotion {
    Live,
    Paused,
}

pub struct TaskRowProps<'a> {
    pub task: &'a TaskItem,
    pub selected: bool,
    pub files_collapsed: bool,
    pub density: TaskDensity,
    pub motion: RowMotion,
    pub reorder: Option<(ReorderPage, usize)>,
    pub suppress_click: Option<Rc<Cell<bool>>>,
    pub geometry: &'a RowGeometry,
}

pub struct RowFace {
    pub name: SharedString,
    pub surface: Div,
    pub content: Div,
}

pub struct RowFaceProps<'a> {
    pub task: &'a TaskItem,
    pub selected: bool,
    pub files_collapsed: bool,
    pub density: TaskDensity,
    pub title_width: Option<Pixels>,
}

#[derive(Clone)]
struct RowInteraction {
    actions_focus: FocusHandle,
    handle_focus: FocusHandle,
    hovered: bool,
}

struct HandleState {
    focus: FocusHandle,
    opacity: f32,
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

fn tag_colors(tag: &str) -> (Hsla, Hsla) {
    let mut hash: i32 = 0;
    for unit in tag.encode_utf16() {
        hash = i32::from(unit).wrapping_add(hash.wrapping_shl(5).wrapping_sub(hash));
    }
    let hue = (hash.unsigned_abs() % 360) as f32 / 360.0;
    (hsla(hue, 0.45, 0.45, 1.0), hsla(hue, 0.60, 0.50, 0.14))
}

fn render_delete_action_btn(
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> impl IntoElement {
    let g_del = task.gid.clone();
    let d_del = dispatch.clone();
    let del_key = if task.status.is_record() {
        "task.remove-record"
    } else {
        "task.delete-task"
    };
    IconBtn::new(
        SharedString::from(format!("delete-{}", task.gid)),
        IconName::Trash,
    )
    .size_px(24., 13.)
    .danger()
    .tooltip(t.t(del_key))
    .on_click(move |ev, window, cx| {
        cx.stop_propagation();
        d_del(
            WorkspaceAction::DeleteTask {
                gid: g_del.clone(),
                delete_files: ev.modifiers().shift,
            },
            window,
            cx,
        );
    })
    .render(palette)
}

fn render_row_actions(
    task: &TaskItem,
    actions_focus: &FocusHandle,
    opacity: f32,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Stateful<Div> {
    let op = task.status.primary_toggle_op();
    let is_complete = matches!(task.status, TaskStatus::Complete);
    let (gid_t, name_t) = (task.gid.clone(), task.name.clone());
    let d_tog = dispatch.clone();
    let toggle_btn = icon_button(
        SharedString::from(format!("toggle-{}", task.gid)),
        t.t(op.label_key()),
        24.,
    )
    .text_color(palette.text_2)
    .on_click(move |ev, window, cx| {
        cx.stop_propagation();
        d_tog(
            WorkspaceAction::ToggleTask {
                gid: gid_t.clone(),
                name: name_t.clone(),
                op,
                show_restart_dialog: op == TaskToggleOp::Restart
                    && (is_complete || ev.modifiers().alt),
            },
            window,
            cx,
        );
    })
    .child(Icon::new(op.icon()).size(px(13.)));

    let mut row = h_flex()
        .id(SharedString::from(format!("actions-{}", task.gid)))
        .flex_row_dir(cx)
        .track_focus(actions_focus)
        .h(HEADER_HEIGHT)
        .items_center()
        .flex_shrink_0()
        .opacity(opacity)
        .child(toggle_btn);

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
    row = row.child(render_delete_action_btn(task, t, palette, dispatch));
    if let Some(path) = task.primary_path.clone() {
        let fallback_dir = (!task.dir.is_empty()).then(|| task.dir.clone());
        row = row.child(row_action_btn(
            "folder",
            &task.gid,
            t.t("task.show-in-folder"),
            IconName::Folder,
            palette,
            dispatch,
            move || WorkspaceAction::RevealFolder {
                path: path.clone(),
                fallback_dir: fallback_dir.clone(),
            },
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
}

fn render_meta_right(
    task: &TaskItem,
    wide: bool,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let is_seeder = matches!(task.status, TaskStatus::Active { seeding: true });
    let loc = t.locale();
    let mut right = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .flex_shrink_0();
    if task.uploads {
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_color(palette.status_seeding)
                .child(Icon::new(IconName::ArrowUp).size(px(10.)))
                .child(ltr_value(
                    loc,
                    &format!("{}/s", bytes_to_size(task.upload_speed)),
                )),
        );
    }
    if !is_seeder {
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_color(palette.status_active)
                .child(Icon::new(IconName::ArrowDown).size(px(10.)))
                .child(ltr_value(
                    loc,
                    &format!("{}/s", bytes_to_size(task.download_speed)),
                )),
        );
    }
    if wide && !is_seeder && task.download_speed > 0 && task.total_length > task.completed_length {
        let eta = format_eta_localized(
            task.total_length - task.completed_length,
            task.download_speed,
            t,
        );
        if !eta.is_empty() {
            right = right.child(format!("{} {eta}", t.t("task.remaining-prefix")));
        }
    }
    if wide && task.is_bt {
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .child(Icon::new(IconName::Magnet).size(px(10.)))
                .child(task.num_seeders.to_string()),
        );
    }
    if wide {
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .child(Icon::new(IconName::Network).size(px(10.)))
                .child(task.connections.to_string()),
        );
    }
    right
}

fn render_meta_line(
    task: &TaskItem,
    win_w: Pixels,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let is_active = matches!(task.status, TaskStatus::Active { .. });
    let checking = matches!(task.status, TaskStatus::Checking { .. });
    let loc = t.locale();
    let pct_text = ltr_value(
        loc,
        &format_progress_percent(task.total_length, task.shown_length()),
    );
    let size_text = if checking {
        t.t("task.checking-files")
    } else if task.total_length > 0 {
        ltr_value(
            loc,
            &format!(
                "{} / {}",
                bytes_to_size_precision(task.completed_length, 2),
                bytes_to_size_precision(task.total_length, 2)
            ),
        )
    } else if task.completed_length > 0 {
        ltr_value(loc, &bytes_to_size_precision(task.completed_length, 2))
    } else {
        String::new()
    };
    let mut left = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .min_w_0()
        .child(
            div()
                .flex_shrink_0()
                .font_medium()
                .text_color(palette.text_2)
                .child(pct_text),
        );
    if !size_text.is_empty() {
        left = left.child(
            div()
                .min_w_0()
                .truncate()
                .when(checking, |el| el.text_color(palette.text_2))
                .child(size_text),
        );
    }
    if let Some(when) = format_epoch_local(task.status.scheduled_start()) {
        left = left.child(div().text_color(palette.status_scheduled).child(when));
    }
    if let Some(err) = task.display_error_message(t) {
        left = left.child(div().text_color(palette.danger).truncate().child(err));
    }
    if task.warning == Some(TaskWarning::MissingParts) {
        left = left.child(
            div()
                .text_color(palette.warning)
                .truncate()
                .child(t.t("task.missing-parts")),
        );
    }

    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .text_size(sp(11.5))
        .font_features(tabular_nums())
        .text_color(palette.text_3)
        .child(left)
        .when(is_active, |el| {
            el.child(render_meta_right(task, win_w >= px(792.), t, palette, cx))
        })
}

fn file_amounts(f: &TaskFile, status: &TaskStatus) -> (Option<String>, String) {
    let total = bytes_to_size(f.length);
    if status.still_to_check(f) {
        return (None, total);
    }
    let percent = format_progress_percent(f.length, f.completed_length);
    let done = bytes_to_size(f.completed_length);
    (Some(percent), format!("{done} / {total}"))
}

fn render_bt_file_row(
    gid: &str,
    f: &TaskFile,
    status: &TaskStatus,
    loc: &str,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let frac = if f.length > 0 {
        (f.completed_length as f32 / f.length as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let done = f.length > 0 && f.completed_length >= f.length;
    let bar_col = if done {
        palette.status_complete
    } else {
        status.bar_color(&palette)
    };
    let (percent, amount) = file_amounts(f, status);
    let path_tip = SharedString::from(if f.path.is_empty() {
        f.name.clone()
    } else {
        f.path.clone()
    });
    v_flex()
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::PEER)
                .text_size(sp(11.))
                .child(
                    div()
                        .id(SharedString::from(format!("bt-file-lbl-{gid}-{}", f.index)))
                        .test_support()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(palette.text_2)
                        .when(done, |el| el.opacity(0.7))
                        .tooltip(move |w, cx| Tooltip::new(path_tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .child(f.name.replace(['\r', '\n'], " ")),
                )
                .when_some(percent, |el, percent| {
                    el.child(
                        div()
                            .flex_shrink_0()
                            .text_color(palette.text_3)
                            .when(done, |el| el.opacity(0.7))
                            .child(ltr_value(loc, &percent)),
                    )
                }),
        )
        .child(progress_bar(frac, bar_col, 3., palette, cx))
        .child(
            div()
                .text_size(sp(10.5))
                .text_color(palette.text_3)
                .child(ltr_value(loc, &amount)),
        )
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
    let selected_files: Vec<_> = task.files.iter().filter(|f| f.selected).collect();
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
        &[("count", &selected_files.len().to_string())],
    );
    let mut wrap = v_flex().mt(gap::BOUND).gap(gap::BOUND).child(
        h_flex()
            .id(SharedString::from(format!("bt-files-toggle-{}", task.gid)))
            .flex_row_dir(cx)
            .items_center()
            .gap(gap::BOUND)
            .cursor_pointer()
            .text_size(sp(11.))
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
                    directional_icon(IconName::ChevronRight, t.is_rtl())
                })
                .size(px(12.)),
            )
            .child(label),
    );
    if sample.should_render() {
        let loc = t.locale();
        let opacity = sample.progress.clamp(0.0, 1.0);
        if selected_files.len() > VIRTUAL_ROWS_ABOVE {
            let list = render_virtual_bt_files(task, loc, palette, window, cx);
            return Some(wrap.child(list.opacity(opacity)));
        }
        let mut list = v_flex()
            .id(SharedString::from(format!("bt-files-list-{}", task.gid)))
            .ps(inset::CARD, cx)
            .max_h(BT_FILES_HEIGHT)
            .gap(gap::PEER)
            .opacity(opacity);
        for f in selected_files {
            list = list.child(render_bt_file_row(
                &task.gid,
                f,
                &task.status,
                loc,
                palette,
                cx,
            ));
        }
        wrap = wrap.child(list.overflow_y_scrollbar());
    }
    Some(wrap)
}

fn render_virtual_bt_files(
    task: &TaskItem,
    loc: &str,
    palette: RisukoPalette,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let scroll = window
        .use_keyed_state(
            SharedString::from(format!("bt-files-scroll-{}", task.gid)),
            cx,
            |_, _| UniformListScrollHandle::new(),
        )
        .read(cx)
        .clone();
    let selected: Vec<usize> = (0..task.files.len())
        .filter(|&i| task.files.get(i).is_some_and(|f| f.selected))
        .collect();
    let (gid, files, status) = (task.gid.clone(), task.files.clone(), task.status.clone());
    let loc = loc.to_owned();
    let list = uniform_list(
        SharedString::from(format!("bt-files-list-{}", task.gid)),
        selected.len(),
        move |range, _, cx| {
            selected
                .get(range)
                .into_iter()
                .flatten()
                .filter_map(|&i| files.get(i))
                .map(|f| {
                    // Every row must be as tall as the first, so no line may wrap
                    div()
                        .w_full()
                        .pb(gap::PEER)
                        .whitespace_nowrap()
                        .child(render_bt_file_row(&gid, f, &status, &loc, palette, cx))
                })
                .collect()
        },
    );
    // The list ends one gap lower than the box, which hides the gap after the last file
    div()
        .h(BT_FILES_HEIGHT)
        .relative()
        .overflow_hidden()
        .child(ScrollBounce::new(
            // Also keeps the wheel from scrolling the task list underneath
            SharedString::from(format!("bt-files-bounce-{}", task.gid)),
            &scroll,
            list.track_scroll(&scroll)
                .absolute()
                .top_0()
                .bottom(-gap::PEER)
                .left_0()
                .right_0()
                .ps(inset::CARD, cx),
        ))
        .vertical_scrollbar(&scroll)
}

fn render_drag_handle(
    props: &TaskRowProps<'_>,
    reorder: (ReorderPage, usize),
    handle: &HandleState,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> Option<AnyElement> {
    let (page, index) = reorder;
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
            .absolute()
            .inset_0()
            .items_center()
            .justify_center()
            .text_color(palette.text_3)
            .opacity((handle.opacity * 0.65).clamp(0.0, 1.0))
            .hover(|s| s.opacity(1.0))
            .track_focus(&handle.focus)
            .tab_stop(true)
            .role(Role::Slider)
            .aria_label(t.t("task.reorder-handle"))
            .aria_orientation(Orientation::Vertical)
            .aria_min_numeric_value(1.)
            .aria_max_numeric_value(total as f64)
            .aria_numeric_value(pos as f64)
            .cursor_grab()
            .focus_visible(move |s| s.opacity(1.).text_color(palette.primary))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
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

fn render_row_leading(dot: AnyElement, handle: Option<(AnyElement, f32)>) -> AnyElement {
    let Some((handle_el, opacity)) = handle else {
        return h_flex()
            .size(HANDLE_SIZE)
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .child(dot)
            .into_any_element();
    };
    div()
        .relative()
        .size(HANDLE_SIZE)
        .flex_shrink_0()
        .child(
            h_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .opacity((1.0 - opacity).clamp(0.0, 1.0))
                .child(dot),
        )
        .child(handle_el)
        .into_any_element()
}

fn task_display_name(task: &TaskItem, t: &I18n) -> SharedString {
    if task.name.is_empty() {
        t.t("task.get-task-name").into()
    } else {
        task.name.clone().into()
    }
}

fn render_row_dot(task: &TaskItem, pulse: bool, palette: RisukoPalette, cx: &App) -> AnyElement {
    pulsing_dot(task.status.dot_color(&palette), pulse, cx)
}

fn row_title(name: SharedString, palette: RisukoPalette) -> Div {
    div()
        .relative()
        .min_w_0()
        .truncate()
        .text_size(sp(13.))
        .font_medium()
        .text_color(palette.text_1)
        .child(name)
}

fn render_row_identity(
    task: &TaskItem,
    leading: AnyElement,
    title: AnyElement,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .flex_1()
        .min_w_0()
        .child(leading)
        .child(title)
        .child(pill_badge(
            task.protocol.label(),
            palette.text_2,
            palette.surface_2,
        ))
        .when_some(task.tag.clone(), |el, tag| {
            let (fg, bg) = tag_colors(&tag);
            el.child(pill_badge(tag, fg, bg))
        })
}

fn render_mirror_count(task: &TaskItem, t: &I18n, palette: RisukoPalette) -> Option<Div> {
    (task.mirrors.len() > 1).then(|| {
        let label = t.t_args(
            "task.mirror-sources",
            &[("count", &task.mirrors.len().to_string())],
        );
        pill_badge(label, palette.text_2, palette.surface_2)
    })
}

fn render_row_header(
    props: &TaskRowProps<'_>,
    handle: &HandleState,
    actions: Stateful<Div>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Div {
    let task = props.task;
    let should_pulse = props.motion == RowMotion::Live
        && matches!(task.status, TaskStatus::Active { seeding: false })
        && (task.download_speed > 0 || task.upload_speed > 0);
    let display_name = task_display_name(task, t);
    let name_tip = display_name.clone();
    let (geometry, gid) = (props.geometry.clone(), task.gid.clone());
    let drag_handle = props.reorder.clone().and_then(|reorder| {
        render_drag_handle(props, reorder, handle, t, palette, dispatch)
            .map(|el| (el, handle.opacity))
    });
    let leading = render_row_leading(render_row_dot(task, should_pulse, palette, cx), drag_handle);
    let title = row_title(display_name, palette)
        .id(SharedString::from(format!("task-name-{}", task.gid)))
        .tooltip(move |w, cx| Tooltip::new(name_tip.clone()).build(w, cx))
        .tooltip_show_delay(Duration::from_millis(300))
        .on_prepaint(move |bounds, _, _| geometry.set_title(&gid, bounds))
        .into_any_element();
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .child(render_row_identity(task, leading, title, palette, cx))
        .child(actions)
        .when_some(render_mirror_count(task, t, palette), |el, count| {
            el.child(count)
        })
}

fn mirror_row_view(
    idx: usize,
    m: &MirrorItem,
    task: &TaskItem,
    t: &I18n,
    palette: RisukoPalette,
    cx: &App,
) -> Div {
    let is_active = matches!(task.status, TaskStatus::Active { .. });
    let is_failing = m.status.eq_ignore_ascii_case("failing");
    let is_idle = m.status.eq_ignore_ascii_case("idle");
    let frac = if task.total_length > 0 {
        (m.completed_length as f32 / task.total_length as f32).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar_col = if is_failing {
        palette.status_error
    } else if is_active && is_idle {
        palette.text_3
    } else {
        task.status.bar_color(&palette)
    };
    let uri_tip = SharedString::from(m.uri.clone());
    let conn_tip = SharedString::from(t.t("task.task-connections"));
    let loc = t.locale();
    let mut meta = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .text_size(sp(10.5))
        .font_features(tabular_nums())
        .text_color(palette.text_3)
        .child(ltr_value(loc, &bytes_to_size(m.completed_length)));
    if is_failing {
        meta = meta.child(
            div()
                .text_color(palette.danger)
                .child(t.t("task.mirror-failing")),
        );
    } else if is_active && is_idle {
        meta = meta.child(t.t("task.mirror-idle"));
    } else if is_active {
        meta = meta
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .child(Icon::new(IconName::ArrowDown).size(px(10.)))
                    .child(ltr_value(
                        loc,
                        &format!("{}/s", bytes_to_size(m.download_speed)),
                    )),
            )
            .child(
                h_flex()
                    .flex_row_dir(cx)
                    .id(SharedString::from(format!(
                        "mirror-conn-{}-{idx}",
                        task.gid
                    )))
                    .items_center()
                    .gap(gap::BOUND)
                    .tooltip(move |w, cx| Tooltip::new(conn_tip.clone()).build(w, cx))
                    .tooltip_show_delay(Duration::from_millis(300))
                    .child(Icon::new(IconName::Network).size(px(10.)))
                    .child(m.connections.to_string()),
            );
    }
    v_flex()
        .gap(gap::BOUND)
        .child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .justify_between()
                .gap(gap::PEER)
                .text_size(sp(11.))
                .child(
                    div()
                        .id(SharedString::from(format!("mirror-lbl-{}-{idx}", task.gid)))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(palette.text_2)
                        .tooltip(move |w, cx| Tooltip::new(uri_tip.clone()).build(w, cx))
                        .tooltip_show_delay(Duration::from_millis(300))
                        .child(m.label.clone()),
                )
                .child(div().flex_shrink_0().text_color(palette.text_3).child(
                    format_progress_percent(task.total_length, m.completed_length),
                )),
        )
        .child(progress_bar(frac, bar_col, 3., palette, cx))
        .child(meta)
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
        .mt(gap::BOUND)
        .pt(gap::PEER)
        .ps(inset::CARD, cx)
        .border_t_1()
        .border_color(palette.border)
        .max_h(px(168.))
        .gap(gap::PEER);
    for (idx, m) in task.mirrors.iter().enumerate() {
        sub = sub.child(mirror_row_view(idx, m, task, t, palette, cx));
    }
    Some(
        MotionReveal::new(
            SharedString::from(format!("mirror-height-{}", task.gid)),
            panel.progress,
            sub.overflow_y_scrollbar().into_any_element(),
        )
        .into_any_element(),
    )
}

fn dispatch_row_double_click(
    dbl_action: Option<RowDoubleClick>,
    gid: &str,
    name: &str,
    path: Option<&str>,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) {
    let Some(dbl_action) = dbl_action else {
        return;
    };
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
                show_restart_dialog: false,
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
            let offset_y = if window.mouse_position().y > indicator.get() {
                px(2.)
            } else {
                px(-2.)
            };
            style.shadow(vec![BoxShadow {
                color: palette.primary,
                offset: point(px(0.), offset_y),
                blur_radius: px(0.),
                spread_radius: px(0.),
                inset: true,
            }])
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

pub fn row_radius(density: TaskDensity) -> Pixels {
    match density {
        TaskDensity::Card => px(8.),
        TaskDensity::Compact => px(6.),
    }
}

fn pad_row<E: Styled>(row: E, density: TaskDensity) -> E {
    match density {
        TaskDensity::Card => row.px(inset::CARD).py(inset::WELL),
        TaskDensity::Compact => row.px(inset::WELL).py(inset::CONTROL),
    }
}

fn paint_row<E: Styled>(row: E, density: TaskDensity, selected: bool, palette: RisukoPalette) -> E {
    let row = row.rounded(row_radius(density));
    match (density, selected) {
        (TaskDensity::Card, true) => row
            .border_1()
            .bg(palette.primary_soft)
            .border_color(palette.primary_selected_border),
        (TaskDensity::Card, false) => row
            .border_1()
            .bg(palette.surface_1)
            .border_color(palette.border),
        (TaskDensity::Compact, true) => row
            .border_b_1()
            .bg(palette.primary_soft)
            .border_color(palette.border),
        (TaskDensity::Compact, false) => row.border_b_1().border_color(palette.border),
    }
}

fn style_row_surface(
    row: Stateful<Div>,
    density: TaskDensity,
    selected: bool,
    palette: RisukoPalette,
) -> Stateful<Div> {
    let row = paint_row(pad_row(row, density), density, selected, palette);
    row.when(!selected, |el| {
        el.hover(move |s| match density {
            TaskDensity::Card => s.border_color(palette.border_strong),
            TaskDensity::Compact => s.bg(palette.surface_1),
        })
    })
}

fn attach_row_click(
    row: Stateful<Div>,
    task: &TaskItem,
    suppress_click: Option<Rc<Cell<bool>>>,
    dispatch: &Dispatch,
) -> Stateful<Div> {
    let (g_click, name_click, path_click) = (
        task.gid.clone(),
        task.name.clone(),
        task.primary_path.clone(),
    );
    let dbl_action = task.status.double_click_action();
    let d_click = dispatch.clone();
    row.on_click(move |ev, window, cx| {
        if suppress_click.as_ref().is_some_and(|c| c.replace(false)) || cx.has_active_drag() {
            return;
        }
        match ev.click_count() {
            1 => {
                let act = WorkspaceAction::SelectTask {
                    gid: g_click.clone(),
                    modifiers: ev.modifiers(),
                };
                d_click(act, window, cx);
            }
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
    })
}

fn render_row_body(
    props: &RowFaceProps<'_>,
    header: Div,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> Div {
    let task = props.task;
    let bt_files = render_bt_files(
        task,
        props.files_collapsed,
        t,
        palette,
        dispatch,
        window,
        cx,
    );
    let mirror_list = render_selected_mirrors(task, props.selected, t, palette, window, cx);
    let indent = HANDLE_SIZE + gap::PEER;
    let win_w = window.viewport_size().width;
    v_flex()
        .gap(gap::PEER)
        .w_full()
        .child(header)
        .child(
            v_flex()
                .ps(indent, cx)
                .gap(gap::BOUND)
                .child(smooth_progress_bar(
                    SharedString::from(format!("row-bar-{}", task.gid)),
                    task.progress(),
                    task.status.bar_color(&palette),
                    4.,
                    palette,
                    window,
                    cx,
                ))
                .child(render_meta_line(task, win_w, t, palette, cx)),
        )
        .when_some(mirror_list, |el, mirrors| el.child(mirrors))
        .when_some(bt_files, |el, files| el.child(files))
}

pub fn render_row_face(
    props: &RowFaceProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> RowFace {
    let task = props.task;
    let name = task_display_name(task, t);
    let title = row_title(name.clone(), palette)
        .opacity(0.)
        .when_some(props.title_width, |el, w| el.w(w).flex_shrink_0())
        .into_any_element();
    let leading = render_row_leading(render_row_dot(task, false, palette, cx), None);
    let header = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .min_h(HEADER_HEIGHT)
        .child(render_row_identity(task, leading, title, palette, cx))
        .when_some(render_mirror_count(task, t, palette), |el, count| {
            el.child(count)
        });
    let body = render_row_body(props, header, t, palette, dispatch, window, cx);
    let content = match props.density {
        TaskDensity::Card => pad_row(div().border_1(), props.density),
        TaskDensity::Compact => pad_row(div().border_b_1(), props.density),
    };
    RowFace {
        name,
        surface: paint_row(div(), props.density, props.selected, palette),
        content: content
            .border_color(gpui_kit::transparent_black())
            .child(body),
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
    let interaction = window.use_keyed_state(
        SharedString::from(format!("row-interaction-{}", task.gid)),
        cx,
        |_, cx| RowInteraction {
            actions_focus: cx.focus_handle(),
            handle_focus: cx.focus_handle(),
            hovered: false,
        },
    );
    let RowInteraction {
        actions_focus,
        handle_focus,
        hovered,
    } = interaction.read(cx).clone();
    let show_actions = hovered || actions_focus.contains_focused(window, cx);
    let actions_opacity = smooth_f32(
        SharedString::from(format!("actions-opacity-{}", task.gid)),
        if show_actions { 1. } else { 0. },
        120,
        window,
        cx,
    );
    let show_handle = hovered || handle_focus.is_focused(window);
    let handle_opacity = smooth_f32(
        SharedString::from(format!("handle-opacity-{}", task.gid)),
        if show_handle { 1. } else { 0. },
        120,
        window,
        cx,
    );
    let handle = HandleState {
        focus: handle_focus,
        opacity: handle_opacity,
    };
    let actions = render_row_actions(
        task,
        &actions_focus,
        actions_opacity,
        t,
        palette,
        dispatch,
        cx,
    );

    let header = render_row_header(&props, &handle, actions, t, palette, dispatch, cx);
    let body = render_row_body(
        &RowFaceProps {
            task,
            selected: props.selected,
            files_collapsed: props.files_collapsed,
            density: props.density,
            title_width: None,
        },
        header,
        t,
        palette,
        dispatch,
        window,
        cx,
    );

    let base = div()
        .id(SharedString::from(format!("task-row-{}", task.gid)))
        .focusable()
        .tab_stop(true)
        .focus_visible(move |s| s.border_color(palette.primary))
        .on_hover(move |hovered, _, cx| {
            interaction.update(cx, |s, cx| {
                s.hovered = *hovered;
                cx.notify();
            });
        })
        .w_full()
        .flex_shrink_0()
        .cursor_pointer();
    let styled = style_row_surface(base, props.density, props.selected, palette);
    let mut row = attach_row_click(styled, task, props.suppress_click, dispatch);
    if props.reorder.is_some() {
        if let Some(target_group) = task.status.reorder_group() {
            row = attach_drop_handlers(row, &task.gid, target_group, palette, dispatch);
        }
    }
    row.child(body).test_support()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::rc::Rc;

    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        div, point, px, Context, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
        Render, ScrollDelta, SharedString, StatefulInteractiveElement as _, Styled as _,
        TestAppContext, Window,
    };
    use risuko_core::i18n::I18n;
    use serde_json::json;

    use super::{file_amounts, render_bt_files, ReorderPage, VIRTUAL_ROWS_ABOVE};
    use crate::ui::action::Dispatch;
    use crate::ui::model::TaskItem;
    use crate::ui::theme::RisukoPalette;

    fn task(gid: &str, status: &str) -> TaskItem {
        TaskItem::from_value(&json!({
            "gid": gid,
            "status": status,
            "files": [{ "path": format!("/dl/{gid}.bin"), "length": "10", "completedLength": "5" }]
        }))
    }

    struct Files(TaskItem);

    impl Render for Files {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let palette = RisukoPalette::current(cx);
            let dispatch: Dispatch = Rc::new(|_, _, _| {});
            let t = I18n::new("en-US");
            let files = render_bt_files(&self.0, false, &t, palette, &dispatch, window, cx);
            // The task list scrolls around the file list and must stay still
            div()
                .id("outer")
                .w(px(600.))
                .h(px(400.))
                .overflow_y_scroll()
                .children(files)
                .child(div().h(px(1000.)))
        }
    }

    fn file_row_tops(cx: &mut TestAppContext, count: usize) -> (Pixels, Pixels, Pixels) {
        let files: Vec<_> = (1..=count)
            .map(|i| json!({ "index": i, "path": format!("/dl/{i}.bin"), "length": "10" }))
            .collect();
        let task = TaskItem::from_value(&json!({
            "gid": "g",
            "status": "active",
            "bittorrent": {},
            "files": files
        }));
        let (_, cx) = cx.add_window_view(|_, _| Files(task));
        cx.update(|window, cx| {
            window.render_frame(cx);
            let top = |window: &Window, i: usize| {
                let label = window.try_find(SharedString::from(format!("bt-file-lbl-g-{i}")));
                label.map(|label| label.bounds().top())
            };
            let first = top(window, 1).expect("first file");
            let second = top(window, 2).expect("second file");
            assert_eq!(
                top(window, count).is_some(),
                count <= VIRTUAL_ROWS_ABOVE,
                "only a long list leaves rows out"
            );
            window.scroll(
                "bt-file-lbl-g-1",
                ScrollDelta::Pixels(point(px(0.), px(-100_000.))),
                cx,
            );
            window.render_frame(cx);
            (first, second, top(window, count).expect("last file"))
        })
    }

    #[gpui_kit::test]
    fn a_long_file_list_looks_like_a_short_one_and_builds_only_what_shows(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            cx.set_reduce_motion(true);
        });
        assert_eq!(
            file_row_tops(cx, VIRTUAL_ROWS_ABOVE),
            file_row_tops(cx, VIRTUAL_ROWS_ABOVE + 1)
        );
    }

    #[test]
    fn a_file_shows_only_its_size_until_the_check_gets_to_it() {
        let amounts = |more: serde_json::Value| {
            let mut task = json!({
                "gid": "g",
                "status": "active",
                "bittorrent": {},
                "files": [
                    { "path": "/dl/a.bin", "length": "200", "completedLength": "50" },
                    { "path": "/dl/b.bin", "length": "200", "completedLength": "0" }
                ]
            });
            for (key, value) in more.as_object().into_iter().flatten() {
                task[key] = value.clone();
            }
            let task = TaskItem::from_value(&task);
            [0, 1].map(|i| file_amounts(&task.files[i], &task.status))
        };
        let begun = (Some("25%".to_string()), "50 B / 200 B".to_string());
        let untouched = (Some("0%".to_string()), "0 B / 200 B".to_string());
        assert_eq!(amounts(json!({})), [begun.clone(), untouched]);
        assert_eq!(
            amounts(json!({ "verifiedLength": "60" })),
            [begun, (None, "200 B".to_string())]
        );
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
