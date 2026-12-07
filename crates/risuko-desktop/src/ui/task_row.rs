use gpui_kit::assets::IconName;
use gpui_kit::component::{h_flex, v_flex, Icon, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, App, Div, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::i18n::I18n;
use risuko_core::utils::format::{bytes_to_size, format_eta};

use super::action::{Dispatch, WorkspaceAction};
use super::model::{format_scheduled_start, RowDoubleClick, TaskItem, TaskStatus, TaskToggleOp};
use super::motion::{inline_presence, pulsing_dot};
use super::theme::RisukoPalette;
use super::widgets::{pill_badge, progress_bar, IconBtn};
use super::TaskDensity;

pub struct TaskRowProps<'a> {
    pub task: &'a TaskItem,
    pub selected: bool,
    pub files_collapsed: bool,
    pub density: TaskDensity,
    pub can_reorder: bool,
}

fn toggle_icon(op: TaskToggleOp) -> IconName {
    match op {
        TaskToggleOp::StopSeeding => IconName::Square,
        TaskToggleOp::Pause => IconName::Pause,
        TaskToggleOp::StartNow | TaskToggleOp::Resume => IconName::Play,
        TaskToggleOp::Restart => IconName::RotateCw,
    }
}

fn row_action_btn(
    prefix: &str,
    gid: &str,
    icon: IconName,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    build: impl Fn() -> WorkspaceAction + 'static,
) -> gpui_kit::AnyElement {
    let d = dispatch.clone();
    IconBtn::new(SharedString::from(format!("{prefix}-{gid}")), icon)
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            d(build(), window, cx);
        })
        .render(palette)
}

fn render_row_actions(
    task: &TaskItem,
    group: &SharedString,
    palette: RisukoPalette,
    dispatch: &Dispatch,
) -> Div {
    let op = task.status.primary_toggle_op();
    let (gid_t, name_t) = (task.gid.clone(), task.name.clone());
    let mut row = h_flex()
        .items_center()
        .gap(px(2.))
        .flex_shrink_0()
        .opacity(0.0)
        .group_hover(group.clone(), |s| s.opacity(1.0))
        .child(row_action_btn(
            "toggle",
            &task.gid,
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
            IconName::Pencil,
            palette,
            dispatch,
            move || WorkspaceAction::EditTask(g.clone()),
        ));
    }
    if task.status.can_schedule() {
        let g = task.gid.clone();
        row = row.child(row_action_btn(
            "sched",
            &task.gid,
            IconName::Calendar,
            palette,
            dispatch,
            move || WorkspaceAction::ScheduleTask(g.clone()),
        ));
    }
    if let Some(path) = task.primary_path.clone() {
        row = row.child(row_action_btn(
            "folder",
            &task.gid,
            IconName::FolderOpen,
            palette,
            dispatch,
            move || WorkspaceAction::RevealFolder(path.clone()),
        ));
    }
    if let Some(uri) = task.copy_uri.clone() {
        row = row.child(row_action_btn(
            "copy",
            &task.gid,
            IconName::Copy,
            palette,
            dispatch,
            move || WorkspaceAction::CopyLink(uri.clone()),
        ));
    }

    let g_det = task.gid.clone();
    let g_del = task.gid.clone();
    let d_del = dispatch.clone();
    row.child(row_action_btn(
        "detail",
        &task.gid,
        IconName::Info,
        palette,
        dispatch,
        move || WorkspaceAction::OpenDetail(g_det.clone()),
    ))
    .child(
        IconBtn::new(
            SharedString::from(format!("delete-{}", task.gid)),
            IconName::Trash,
        )
        .danger()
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
        .render(palette),
    )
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

fn render_row_header(
    task: &TaskItem,
    can_reorder: bool,
    group: &SharedString,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    cx: &App,
) -> Div {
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
                .when(can_reorder, |el| {
                    let g = task.gid.clone();
                    let d = dispatch.clone();
                    el.child(
                        IconBtn::new(
                            SharedString::from(format!("drag-{}", task.gid)),
                            IconName::GripVertical,
                        )
                        .size_px(20., 12.)
                        .on_click(move |ev, window, cx| {
                            cx.stop_propagation();
                            d(
                                WorkspaceAction::MoveTask {
                                    gid: g.clone(),
                                    down: ev.modifiers().shift,
                                },
                                window,
                                cx,
                            );
                        })
                        .render(palette),
                    )
                })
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
        .child(render_row_actions(task, group, palette, dispatch));

    if task.mirrors.len() > 1 {
        let count_lbl = t.t_args(
            "task.mirror-sources",
            &[("count", &task.mirrors.len().to_string())],
        );
        header = header.child(pill_badge(count_lbl, palette.text_2, palette.surface_2));
    }
    header
}

fn render_selected_mirrors(task: &TaskItem, t: &I18n, palette: RisukoPalette) -> Option<Div> {
    if task.mirrors.len() <= 1 {
        return None;
    }
    let mut sub = v_flex()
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
    Some(sub)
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

pub fn render_task_row(
    props: TaskRowProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    dispatch: &Dispatch,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let task = props.task;
    let group = SharedString::from(format!("row-{}", task.gid));
    let g_click = task.gid.clone();
    let name_click = task.name.clone();
    let path_click = task.primary_path.clone();
    let dbl_action = task.status.double_click_action();
    let d_click = dispatch.clone();

    let bt_files = render_bt_files(
        task,
        props.files_collapsed,
        t,
        palette,
        dispatch,
        window,
        cx,
    );
    let mirror_list = if bt_files.is_none() && props.selected {
        render_selected_mirrors(task, t, palette)
    } else {
        None
    };

    let body = v_flex()
        .gap(px(6.))
        .w_full()
        .child(render_row_header(
            task,
            props.can_reorder,
            &group,
            t,
            palette,
            dispatch,
            cx,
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

    let is_card = props.density == TaskDensity::Card;
    div()
        .id(SharedString::from(format!("task-row-{}", task.gid)))
        .group(group)
        .w_full()
        .cursor_pointer()
        .when(is_card, |el| {
            el.px(px(14.))
                .py(px(11.))
                .rounded(px(8.))
                .border_1()
                .bg(if props.selected {
                    palette.primary_soft
                } else {
                    palette.surface_1
                })
                .border_color(if props.selected {
                    palette.primary_selected_border
                } else {
                    palette.border
                })
        })
        .when(!is_card, |el| {
            el.px(px(12.))
                .py(px(9.))
                .rounded(px(6.))
                .border_b_1()
                .border_color(palette.border)
                .when(props.selected, |el| el.bg(palette.primary_soft))
                .when(!props.selected, |el| el.hover(|s| s.bg(palette.surface_1)))
        })
        .on_click(move |ev, window, cx| {
            if ev.click_count() >= 2 {
                dispatch_row_double_click(
                    dbl_action,
                    &g_click,
                    &name_click,
                    path_click.as_deref(),
                    &d_click,
                    window,
                    cx,
                );
            } else {
                let mods = ev.modifiers();
                d_click(
                    WorkspaceAction::SelectTask {
                        gid: g_click.clone(),
                        multi: mods.platform || mods.control || mods.shift,
                    },
                    window,
                    cx,
                );
            }
        })
        .child(body)
}
