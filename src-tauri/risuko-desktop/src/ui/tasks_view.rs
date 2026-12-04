use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{h_flex, v_flex, Sizable as _, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, Entity, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::I18n;
use risuko_core::TaskSortBy;
use serde_json::Value;
use std::collections::BTreeSet;

use super::task_row::{render_task_row, TaskRowCallbacks};
use super::theme::RisukoPalette;
use super::{task_gid, TaskDensity, UiAction, UiActionArg};

pub struct TasksViewProps<'a> {
    pub tasks: &'a [Value],
    pub selected: &'a BTreeSet<String>,
    pub expanded: &'a BTreeSet<String>,
    pub sort_by: TaskSortBy,
    pub sort_asc: bool,
    pub density: TaskDensity,
    pub search_input: &'a Entity<InputState>,
}

pub struct TasksViewCallbacks {
    pub row: TaskRowCallbacks,
    pub on_change_sort: UiActionArg<TaskSortBy>,
    pub on_toggle_density: UiAction,
    pub on_resume_all: UiAction,
    pub on_pause_all: UiAction,
    pub on_purge_completed: UiAction,
    pub on_select_all: UiAction,
    pub on_batch_resume: UiAction,
    pub on_batch_pause: UiAction,
    pub on_batch_delete: UiActionArg<bool>,
    pub on_add_task: UiAction,
    pub on_create_torrent: UiAction,
}

pub fn render_tasks_view(
    props: &TasksViewProps<'_>,
    t: &I18n,
    palette: RisukoPalette,
    cb: TasksViewCallbacks,
) -> impl IntoElement {
    let sort_options = [
        (TaskSortBy::Default, "Default"),
        (TaskSortBy::Name, "Name"),
        (TaskSortBy::Size, "Size"),
        (TaskSortBy::Time, "Time"),
    ];

    let mut sort_pills = h_flex().gap_1().items_center();
    for (sb, lbl) in sort_options {
        let active = props.sort_by == sb;
        let on_sort = cb.on_change_sort.clone();
        let arrow = if active {
            if props.sort_asc {
                " ↑"
            } else {
                " ↓"
            }
        } else {
            ""
        };
        sort_pills = sort_pills.child(
            div()
                .id(SharedString::from(format!("sort-{sb:?}")))
                .px_2()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .text_xs()
                .bg(if active {
                    palette.surface_2
                } else {
                    gpui_kit::transparent_black()
                })
                .text_color(if active {
                    palette.primary
                } else {
                    palette.text_2
                })
                .on_click(move |_, window, cx| on_sort(sb, window, cx))
                .child(format!("{lbl}{arrow}")),
        );
    }

    let on_resume_all = cb.on_resume_all.clone();
    let on_pause_all = cb.on_pause_all.clone();
    let on_purge = cb.on_purge_completed.clone();
    let on_density = cb.on_toggle_density.clone();
    let on_select_all = cb.on_select_all.clone();
    let on_batch_resume = cb.on_batch_resume.clone();
    let on_batch_pause = cb.on_batch_pause.clone();
    let on_batch_delete = cb.on_batch_delete.clone();
    let on_add = cb.on_add_task.clone();
    let on_create_tor = cb.on_create_torrent.clone();

    let mut list_box = v_flex()
        .id("tasks-list-scroll")
        .flex_1()
        .overflow_y_scroll()
        .p_4()
        .gap_2();

    if props.tasks.is_empty() {
        list_box = list_box.child(
            v_flex()
                .flex_1()
                .items_center()
                .justify_center()
                .py(px(64.))
                .gap_3()
                .child(
                    div()
                        .text_base()
                        .font_medium()
                        .text_color(palette.text_2)
                        .child(t.t("task.no-task")),
                )
                .child(
                    Button::new("empty-add-task")
                        .primary()
                        .icon(IconName::Plus)
                        .label(t.t("task.new-task"))
                        .on_click(move |_, window, cx| on_add(window, cx)),
                ),
        );
    } else {
        for task in props.tasks {
            let gid = task_gid(task);
            let sel = props.selected.contains(gid);
            let exp = props.expanded.contains(gid);
            list_box = list_box.child(render_task_row(
                task,
                sel,
                exp,
                props.density,
                t,
                palette,
                &cb.row,
            ));
        }
    }

    v_flex()
        .id("tasks-view")
        .flex_1()
        .h_full()
        .bg(palette.bg)
        .child(
            h_flex()
                .px_4()
                .py_2p5()
                .border_b_1()
                .border_color(palette.border)
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .w(px(260.))
                        .child(Input::new(props.search_input).cleanable(true)),
                )
                .child(sort_pills)
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .child(
                            Button::new("btn-resume-all")
                                .ghost()
                                .small()
                                .icon(IconName::Play)
                                .tooltip(t.t("task.resume-all-task"))
                                .on_click(move |_, window, cx| on_resume_all(window, cx)),
                        )
                        .child(
                            Button::new("btn-pause-all")
                                .ghost()
                                .small()
                                .icon(IconName::Pause)
                                .tooltip(t.t("task.pause-all-task"))
                                .on_click(move |_, window, cx| on_pause_all(window, cx)),
                        )
                        .child(
                            Button::new("btn-purge")
                                .ghost()
                                .small()
                                .icon(IconName::Trash)
                                .tooltip(t.t("task.purge-record"))
                                .on_click(move |_, window, cx| on_purge(window, cx)),
                        )
                        .child(
                            Button::new("btn-create-torrent")
                                .ghost()
                                .small()
                                .icon(IconName::FilePlus)
                                .tooltip(t.t("task.create-torrent"))
                                .on_click(move |_, window, cx| on_create_tor(window, cx)),
                        )
                        .child(
                            Button::new("btn-density")
                                .ghost()
                                .small()
                                .icon(if props.density == TaskDensity::Compact {
                                    IconName::Rows3
                                } else {
                                    IconName::LayoutGrid
                                })
                                .on_click(move |_, window, cx| on_density(window, cx)),
                        ),
                ),
        )
        .when(!props.selected.is_empty(), |col| {
            col.child(
                h_flex()
                    .px_4()
                    .py_1p5()
                    .bg(palette.surface_1)
                    .border_b_1()
                    .border_color(palette.border)
                    .items_center()
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .text_xs()
                                    .font_medium()
                                    .text_color(palette.primary)
                                    .child(format!("{} selected", props.selected.len())),
                            )
                            .child(
                                Button::new("bulk-select-all")
                                    .ghost()
                                    .xsmall()
                                    .label(t.t("edit.select-all"))
                                    .on_click(move |_, window, cx| on_select_all(window, cx)),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                Button::new("bulk-resume")
                                    .small()
                                    .icon(IconName::Play)
                                    .label(t.t("task.resume"))
                                    .on_click(move |_, window, cx| on_batch_resume(window, cx)),
                            )
                            .child(
                                Button::new("bulk-pause")
                                    .small()
                                    .icon(IconName::Pause)
                                    .label(t.t("task.pause"))
                                    .on_click(move |_, window, cx| on_batch_pause(window, cx)),
                            )
                            .child(
                                Button::new("bulk-delete")
                                    .danger()
                                    .small()
                                    .icon(IconName::Trash)
                                    .label(t.t("task.delete"))
                                    .on_click(move |ev, window, cx| {
                                        on_batch_delete(ev.modifiers().shift, window, cx);
                                    }),
                            ),
                    ),
            )
        })
        .child(list_box)
        .test_support()
}
