use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, hsla, px, rgb, AnyElement, App, AppContext as _, Div, Hsla, InteractiveElement as _,
    IntoElement, MouseButton, ParentElement as _, Rgba, SharedString,
    StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::tasks::{TaskState, TaskView};
use risuko_core::theme::contrast::{legible, TEXT};
use risuko_core::utils::format::{
    bytes_to_size, format_duration_localized, format_local_datetime, format_progress_percent,
    format_speed,
};

use super::acts::{self, can_edit, can_schedule, is_torrent, name_of};
use super::gesture::{dragged_tasks, DraggedTasks, GRIP_GROUP};
use super::menu::task_menu;
use super::row::{color_of, error_text, over_end, state_text, toggle_mark, ROW_GROUP};
use crate::shell::{Command, TaskAct};
use crate::ui::kit::{icon, menu_button, Btn, Meter, TextStyle as _};
use crate::ui::prefs::RowStyle;
use crate::ui::shared::i18n;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{mix, sp, tabular_nums, Palette};

const LEADING_SIDE: f32 = 16.;

#[derive(Clone, Copy)]
pub struct ClassicWidth {
    pub is_tight: bool,
    pub is_wide: bool,
}

pub fn classic_row_height(style: RowStyle) -> f32 {
    match style {
        RowStyle::Card => 92.,
        RowStyle::Compact => 72.,
    }
}

fn rgb_u32(color: Hsla) -> u32 {
    let rgba = Rgba::from(color);
    let ch = |v: f32| (v.clamp(0., 1.) * 255.).round() as u32;
    (ch(rgba.r) << 16) | (ch(rgba.g) << 8) | ch(rgba.b)
}

fn tag_colors(tag: &str, p: &Palette) -> (Hsla, Hsla) {
    let mut hash: i32 = 0;
    for unit in tag.encode_utf16() {
        hash = i32::from(unit).wrapping_add(hash.wrapping_shl(5).wrapping_sub(hash));
    }
    let hue = (hash.unsigned_abs() % 360) as f32 / 360.0;
    let (fg_seed, tint) = if p.is_dark {
        (hsla(hue, 0.72, 0.72, 1.0), hsla(hue, 0.60, 0.50, 0.18))
    } else {
        (hsla(hue, 0.65, 0.34, 1.0), hsla(hue, 0.60, 0.50, 0.14))
    };
    let ground = mix(p.surface_1, hsla(hue, 0.60, 0.50, 1.0), tint.a);
    let fg = rgb(legible(rgb_u32(fg_seed), rgb_u32(ground), TEXT)).into();
    (fg, tint)
}

fn badge(text: impl Into<SharedString>, fg: Hsla, bg: Hsla) -> Div {
    h_flex()
        .flex_shrink_0()
        .h(sp(18.))
        .px(inset::CHIP)
        .rounded(radius::MARK)
        .bg(bg)
        .text_size(sp(10.5))
        .font_medium()
        .text_color(fg)
        .child(text.into())
}

fn leading_slot(task: &TaskView, drag: Option<DraggedTasks>, cx: &App) -> Div {
    let p = Palette::current(cx);
    let dot = div()
        .size(px(8.))
        .rounded_full()
        .bg(color_of(task.state, &p));
    let Some(dragged) = drag else {
        return h_flex()
            .size(px(LEADING_SIDE))
            .flex_shrink_0()
            .items_center()
            .justify_center()
            .child(dot);
    };
    let handle = h_flex()
        .id(SharedString::from(format!("drag-{}", task.gid)))
        .aria_label(i18n(cx).t("task.reorder-handle"))
        .absolute()
        .inset_0()
        .items_center()
        .justify_center()
        .text_color(p.text_3)
        .invisible()
        .group_hover(GRIP_GROUP, |s| s.visible())
        .cursor_grab()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
        .child(icon(IconName::GripVertical, 12., cx));
    div()
        .relative()
        .size(px(LEADING_SIDE))
        .flex_shrink_0()
        .child(
            h_flex()
                .absolute()
                .inset_0()
                .items_center()
                .justify_center()
                .group_hover(GRIP_GROUP, |s| s.invisible())
                .child(dot),
        )
        .child(handle)
}

fn send_act(
    gid: &str,
    act: TaskAct,
) -> impl Fn(&gpui_kit::ClickEvent, &mut gpui_kit::Window, &mut App) + 'static {
    let gid = gid.to_string();
    move |_, _, cx| Command::Task(act, gid.clone()).send(cx)
}

fn action_btn(prefix: &str, gid: &str, mark: IconName, label: String, act: TaskAct) -> Btn {
    let id = SharedString::from(format!("{prefix}-{gid}"));
    Btn::icon(id, mark, label)
        .small()
        .on_click(send_act(gid, act))
}

fn delete_btn(task: &TaskView, t: &I18n) -> Btn {
    let gid = task.gid.clone();
    let id = SharedString::from(format!("delete-{}", task.gid));
    Btn::icon(id, IconName::Trash, t.t(acts::delete_label(task.state)))
        .small()
        .danger()
        .on_click(move |event, _, cx| {
            let act = if event.modifiers().shift {
                TaskAct::DeleteWithFiles
            } else {
                TaskAct::Delete
            };
            Command::Task(act, gid.clone()).send(cx);
        })
}

fn toggle_btn(task: &TaskView, t: &I18n) -> Btn {
    let gid = task.gid.clone();
    let id = SharedString::from(format!("toggle-{}", task.gid));
    Btn::icon(
        id,
        toggle_mark(task.state),
        t.t(acts::toggle_label(task.state)),
    )
    .small()
    .on_click(move |event, _, cx| {
        let act = if event.modifiers().alt {
            TaskAct::RestartWithOptions
        } else {
            TaskAct::Toggle
        };
        Command::Task(act, gid.clone()).send(cx);
    })
}

fn compact_actions(task: &TaskView, cx: &App) -> Div {
    let t = i18n(cx);
    let menu = task.clone();
    let more_id = SharedString::from(format!("more-{}", task.gid));
    h_flex()
        .flex_row_dir(cx)
        .flex_shrink_0()
        .child(toggle_btn(task, &t))
        .child(delete_btn(task, &t))
        .child(menu_button(
            Btn::icon(more_id, IconName::Ellipsis, t.t("task.more-actions"))
                .small()
                .last(),
            move |_, cx| task_menu(&menu, cx),
        ))
}

fn full_actions(task: &TaskView, cx: &App) -> Div {
    let t = i18n(cx);
    let gid = &task.gid;
    let edit = can_edit(task).then(|| {
        action_btn(
            "edit",
            gid,
            IconName::Pencil,
            t.t("task.edit-task"),
            TaskAct::Edit,
        )
    });
    let schedule = can_schedule(task).then(|| {
        let key = if task.state == TaskState::Scheduled {
            "task.reschedule-task"
        } else {
            "task.schedule-task"
        };
        action_btn("sched", gid, IconName::Clock, t.t(key), TaskAct::Schedule)
    });
    let copy = task.has_link.then(|| {
        action_btn(
            "copy",
            gid,
            IconName::Link,
            t.t("task.copy-link"),
            TaskAct::CopyLink,
        )
    });
    h_flex()
        .flex_row_dir(cx)
        .flex_shrink_0()
        .invisible()
        .group_hover(ROW_GROUP, |s| s.visible())
        .child(toggle_btn(task, &t))
        .children(edit)
        .children(schedule)
        .child(delete_btn(task, &t))
        .child(action_btn(
            "folder",
            gid,
            IconName::Folder,
            t.t("task.show-in-folder"),
            TaskAct::ShowInFolder,
        ))
        .children(copy)
        .child(
            action_btn(
                "detail",
                gid,
                IconName::Info,
                t.t("task.task-detail-title"),
                TaskAct::Details,
            )
            .last(),
        )
}

fn meta_right(task: &TaskView, is_wide: bool, t: &I18n, cx: &App) -> Div {
    let p = Palette::current(cx);
    let locale = t.locale();
    let mut right = h_flex()
        .flex_row_dir(cx)
        .items_center()
        .gap(gap::PEER)
        .flex_shrink_0();
    if task.shares || task.upload_speed > 0 {
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_color(p.seeding)
                .child(icon(IconName::ArrowUp, 10., cx))
                .child(ltr_value(locale, &format_speed(task.upload_speed))),
        );
    }
    if task.state != TaskState::Seeding {
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .text_color(p.primary)
                .child(icon(IconName::ArrowDown, 10., cx))
                .child(ltr_value(locale, &format_speed(task.download_speed))),
        );
    }
    if is_wide {
        if let Some(left) = task.seconds_left() {
            let eta = format_duration_localized(left, t);
            right = right.child(format!("{} {eta}", t.t("task.remaining-prefix")));
        }
        if is_torrent(task) {
            right = right.child(
                h_flex()
                    .flex_row_dir(cx)
                    .items_center()
                    .gap(gap::BOUND)
                    .child(icon(IconName::Magnet, 10., cx))
                    .child(task.seeders.to_string()),
            );
        }
        right = right.child(
            h_flex()
                .flex_row_dir(cx)
                .items_center()
                .gap(gap::BOUND)
                .child(icon(IconName::Network, 10., cx))
                .child(task.connections.to_string()),
        );
    }
    right
}

fn meta_line(task: &TaskView, width: ClassicWidth, cx: &App) -> Div {
    let p = Palette::current(cx);
    let t = i18n(cx);
    let locale = t.locale();
    let pct = ltr_value(locale, &format_progress_percent(task.total, task.completed));
    let size = if task.state == TaskState::Checking {
        t.t("task.checking-files")
    } else if task.total > 0 {
        ltr_value(
            locale,
            &format!(
                "{} / {}",
                bytes_to_size(task.completed),
                bytes_to_size(task.total)
            ),
        )
    } else if task.completed > 0 {
        ltr_value(locale, &bytes_to_size(task.completed))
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
                .text_color(p.text_2)
                .child(pct),
        );
    if !size.is_empty() {
        left = left.child(
            div()
                .min_w_0()
                .truncate()
                .when(task.state == TaskState::Checking, |el| {
                    el.text_color(p.text_2)
                })
                .child(size),
        );
    }
    if let Some(start_at) = task.start_at {
        left = left.child(
            div()
                .flex_shrink_0()
                .text_color(p.scheduled)
                .child(format_local_datetime(start_at)),
        );
    } else if !matches!(task.state, TaskState::Checking) {
        if let Some(status) = state_text(task, &t) {
            left = left.child(div().flex_shrink_0().text_color(p.text_3).child(status));
        }
    }
    if let Some(error) = task.error.as_ref().and_then(|err| error_text(err, &t)) {
        left = left.child(div().min_w_0().truncate().text_color(p.danger).child(error));
    } else if task.state == TaskState::Error {
        left = left.child(
            div()
                .flex_shrink_0()
                .text_color(p.danger)
                .child(t.t("health.statuses.fail")),
        );
    }
    if let Some(warning) = &task.warning {
        left = left.child(
            div()
                .min_w_0()
                .truncate()
                .text_color(p.warning)
                .child(t.t(warning)),
        );
    }
    let show_right = task.state.is_running() && !width.is_tight;
    h_flex()
        .flex_row_dir(cx)
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .note(&p)
        .font_features(tabular_nums())
        .child(left)
        .when(show_right, |el| {
            el.child(meta_right(task, width.is_wide, &t, cx))
        })
}

pub fn classic_row(
    task: &TaskView,
    style: RowStyle,
    is_selected: bool,
    width: ClassicWidth,
    drag: Option<DraggedTasks>,
    cx: &App,
) -> AnyElement {
    let p = Palette::current(cx);
    let title = div()
        .id(SharedString::from(format!("task-name-{}", task.gid)))
        .min_w_0()
        .truncate()
        .text_size(sp(13.))
        .font_medium()
        .text_color(p.text_1)
        .child(name_of(task, cx).replace(['\r', '\n'], " "))
        .test_support();
    let identity = h_flex()
        .flex_row_dir(cx)
        .flex_1()
        .min_w_0()
        .items_center()
        .gap(gap::PEER)
        .child(leading_slot(task, drag, cx))
        .child(title)
        .when(!width.is_tight, |el| {
            el.child(badge(task.protocol, p.text_2, p.surface_2))
                .when_some(task.tag.clone(), |el, tag| {
                    let (fg, bg) = tag_colors(&tag, &p);
                    el.child(badge(tag, fg, bg))
                })
        });
    let header = h_flex()
        .flex_row_dir(cx)
        .h(px(24.))
        .items_center()
        .justify_between()
        .gap(gap::PEER)
        .child(identity)
        .when(!width.is_tight, |el| el.child(full_actions(task, cx)));
    let indent = px(LEADING_SIDE) + gap::PEER;
    let meter = Meter::new(
        SharedString::from(format!("progress-{}", task.gid)),
        task.progress() as f32,
        color_of(task.state, &p),
        4.,
    );
    let body = v_flex().w_full().gap(gap::PEER).child(header).child(
        v_flex()
            .ps(indent, cx)
            .gap(gap::BOUND)
            .child(meter)
            .child(meta_line(task, width, cx)),
    );
    let card = div()
        .group(ROW_GROUP)
        .relative()
        .size_full()
        .flex()
        .items_center()
        .map(|el| match style {
            RowStyle::Card => el
                .px(inset::CARD)
                .py(inset::WELL)
                .rounded(radius::CARD)
                .border_1()
                .bg(if is_selected {
                    p.primary_soft
                } else {
                    p.surface_1
                })
                .border_color(if is_selected { p.primary } else { p.border })
                .when(!is_selected, |el| {
                    el.hover(move |s| s.border_color(p.border_strong))
                }),
            RowStyle::Compact => el
                .px(inset::WELL)
                .py(inset::CONTROL)
                .border_b_1()
                .border_color(p.border)
                .when(is_selected, |el| el.bg(p.primary_soft))
                .when(!is_selected, |el| el.hover(move |s| s.bg(p.surface_1))),
        })
        .child(body)
        .when(width.is_tight, |el| {
            el.child(over_end(compact_actions(task, cx), cx))
        });
    card.into_any_element()
}

pub fn make_drag(
    task: &TaskView,
    selection: &super::selection::Selection,
    tasks: &[TaskView],
    cx: &App,
) -> Option<DraggedTasks> {
    dragged_tasks(task, selection, tasks, cx)
}

#[cfg(test)]
mod tests {
    use risuko_core::theme::SchemePolarity;
    use serde_json::json;

    use super::*;

    fn luminance(rgb: u32) -> f32 {
        let ch = |shift: u32| {
            let v = ((rgb >> shift) & 0xff) as f32 / 255.;
            if v <= 0.04045 {
                v / 12.92
            } else {
                ((v + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * ch(16) + 0.7152 * ch(8) + 0.0722 * ch(0)
    }

    fn ratio(a: u32, b: u32) -> f32 {
        let (hi, lo) = (
            luminance(a).max(luminance(b)),
            luminance(a).min(luminance(b)),
        );
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn tag_badges_keep_wcag_aa_contrast_across_all_hues_and_polarities() {
        let empty = json!({});
        for polarity in [SchemePolarity::Light, SchemePolarity::Dark] {
            let p = Palette::from_scheme(polarity.active_from_config(&empty));
            for index in 0..120 {
                let tag = format!("tag-{index}");
                let (fg, bg) = tag_colors(&tag, &p);
                let ground = mix(p.surface_1, hsla(bg.h, bg.s, bg.l, 1.0), bg.a);
                assert!(
                    ratio(rgb_u32(fg), rgb_u32(ground)) >= TEXT,
                    "low contrast for {tag} in {polarity:?}"
                );
            }
        }
    }
}
