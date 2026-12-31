use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, relative, App, Div, Hsla, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _,
};
use risuko_core::i18n::{ltr_value, I18n};
use risuko_core::tasks::{TaskError, TaskState, TaskView};
use risuko_core::utils::format::{
    bytes_to_size, format_duration_localized, format_local_datetime, format_progress_percent,
    format_speed,
};

use super::acts::{self, name_of};
use super::menu::task_menu;
use crate::shell::{Command, TaskAct};
use crate::ui::files::Kind;
use crate::ui::kit::{icon, menu_button, Btn, Meter, TextStyle as _, TIP_DELAY};
use crate::ui::prefs::RowStyle;
use crate::ui::shared::i18n;
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::theme::{sp, Palette};

pub const ROW_GROUP: &str = "task-row";

pub fn row_height(style: RowStyle) -> f32 {
    match style {
        RowStyle::Card => 64.,
        RowStyle::Compact => 40.,
    }
}

pub fn mark_of(task: &TaskView) -> IconName {
    if task.files > 1 {
        IconName::Folder
    } else if task.protocol == "Magnet" {
        IconName::Magnet
    } else {
        Kind::of(&task.name).icon()
    }
}

pub fn toggle_mark(state: TaskState) -> IconName {
    match state {
        TaskState::Seeding => IconName::Square,
        TaskState::Active | TaskState::Checking => IconName::Pause,
        TaskState::Waiting | TaskState::Paused | TaskState::Scheduled => IconName::Play,
        TaskState::Complete | TaskState::Error | TaskState::Removed => IconName::RotateCcw,
    }
}

pub fn color_of(state: TaskState, p: &Palette) -> Hsla {
    match state {
        TaskState::Active | TaskState::Checking => p.primary,
        TaskState::Seeding => p.seeding,
        TaskState::Complete => p.success,
        TaskState::Error => p.danger,
        TaskState::Scheduled => p.scheduled,
        TaskState::Waiting | TaskState::Paused | TaskState::Removed => p.text_3,
    }
}

pub fn error_text(error: &TaskError, t: &I18n) -> Option<String> {
    let Some(repair) = &error.repair else {
        return Some(error.message.clone()).filter(|message| !message.is_empty());
    };
    let needed = repair.needed_blocks.to_string();
    let available = repair.available_blocks.to_string();
    let blocks = [
        ("neededBlocks", needed.as_str()),
        ("availableBlocks", &available),
    ];
    let next = if repair.partials_retained {
        "task.usenet-repair-partials-retained"
    } else {
        "task.usenet-repair-partials-unavailable"
    };
    let summary = t.t_args("task.usenet-repair-insufficient", &blocks);
    Some(format!("{summary} {}", t.t(next)))
}

fn is_connecting(task: &TaskView) -> bool {
    task.state == TaskState::Active && task.completed == 0 && task.download_speed == 0
}

pub fn speed_text(task: &TaskView) -> Option<String> {
    let up = (task.upload_speed > 0).then(|| format!("↑ {}", format_speed(task.upload_speed)));
    let is_loading = task.state == TaskState::Active && !is_connecting(task);
    let down = is_loading.then(|| format!("↓ {}", format_speed(task.download_speed)));
    let parts: Vec<String> = up.into_iter().chain(down).collect();
    (!parts.is_empty()).then(|| parts.join("  "))
}

fn amount(task: &TaskView) -> Option<String> {
    let (done, total) = (task.completed, task.total);
    match (done, total) {
        (0, 0) => None,
        (0, total) => Some(bytes_to_size(total)),
        (done, 0) => Some(bytes_to_size(done)),
        (done, total) if done >= total => Some(bytes_to_size(total)),
        (done, total) => Some(format!(
            "{} / {}",
            bytes_to_size(done),
            bytes_to_size(total)
        )),
    }
}

pub fn state_text(task: &TaskView, t: &I18n) -> Option<String> {
    Some(match task.state {
        TaskState::Active if is_connecting(task) => t.t("share.status-connecting"),
        TaskState::Checking => t.t("task.checking-files"),
        TaskState::Waiting => t.t("task.waiting"),
        TaskState::Paused => t.t("task.paused"),
        TaskState::Seeding => t.t("task.seeding"),
        TaskState::Scheduled => format_local_datetime(task.start_at.unwrap_or_default()),
        TaskState::Removed => t.t_args("task.stopped", &[("count", "1")]),
        TaskState::Active | TaskState::Complete | TaskState::Error => return None,
    })
}

pub fn caption(task: &TaskView, t: &I18n) -> (String, bool) {
    if let Some(error) = task.error.as_ref().and_then(|error| error_text(error, t)) {
        return (error, true);
    }
    let mut parts = Vec::from_iter(state_text(task, t));
    let is_moving = task.state == TaskState::Active && !is_connecting(task) && task.total > 0;
    if is_moving || task.state == TaskState::Checking {
        parts.push(format_progress_percent(task.total, task.completed));
    }
    if task.state != TaskState::Checking {
        parts.extend(amount(task));
    }
    if let Some(left) = task.seconds_left() {
        parts.push(format_duration_localized(left, t));
    }
    if !matches!(task.protocol, "HTTP" | "BT") {
        parts.push(task.protocol.to_string());
    }
    parts.extend(task.tag.clone());
    if let Some(warning) = &task.warning {
        parts.push(t.t(warning));
    }
    (t.line(parts), false)
}

fn has_meter(task: &TaskView) -> bool {
    let is_unfinished = !task.state.is_stopped() && task.state != TaskState::Seeding;
    let is_busy = matches!(task.state, TaskState::Active | TaskState::Checking);
    is_unfinished && task.progress() < 1. && (is_busy || task.progress() > 0.)
}

fn tile(task: &TaskView, side: f32, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    let glyph = side * 0.45;
    let label: SharedString = i18n(cx).t(acts::toggle_label(task.state)).into();
    let gid = task.gid.clone();
    let color = match task.state {
        TaskState::Error => p.danger,
        TaskState::Complete | TaskState::Removed => p.text_3,
        TaskState::Active
        | TaskState::Seeding
        | TaskState::Checking
        | TaskState::Waiting
        | TaskState::Paused
        | TaskState::Scheduled => p.text_2,
    };
    div()
        .id(SharedString::from(format!("toggle-{gid}")))
        .role(gpui_kit::Role::Button)
        .aria_label(label.clone())
        .relative()
        .flex_shrink_0()
        .size(px(side))
        .rounded(if side < 32. {
            radius::INNER
        } else {
            radius::CONTROL
        })
        .bg(p.fill)
        .text_color(color)
        .hover(move |s| s.bg(p.fill_press).text_color(p.text_1))
        .tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
        .tooltip_show_delay(TIP_DELAY)
        .on_click(move |event, _, cx| {
            cx.stop_propagation();
            let act = if event.modifiers().alt {
                TaskAct::RestartWithOptions
            } else {
                TaskAct::Toggle
            };
            Command::Task(act, gid.clone()).send(cx);
        })
        .child(
            h_flex()
                .absolute()
                .inset_0()
                .justify_center()
                .group_hover(ROW_GROUP, |s| s.invisible())
                .child(icon(mark_of(task), glyph, cx)),
        )
        .child(
            h_flex()
                .absolute()
                .inset_0()
                .justify_center()
                .invisible()
                .group_hover(ROW_GROUP, |s| s.visible())
                .child(icon(toggle_mark(task.state), glyph, cx)),
        )
        .test_support()
}

fn name(task: &TaskView, cx: &App) -> impl IntoElement {
    let p = Palette::current(cx);
    div()
        .id(SharedString::from(format!("task-name-{}", task.gid)))
        .flex_1()
        .min_w_0()
        .truncate()
        .text_size(sp(13.))
        .font_medium()
        .text_color(p.text_1)
        .child(name_of(task, cx).replace(['\r', '\n'], " "))
        .test_support()
}

pub fn speed(task: &TaskView, cx: &App) -> Option<Div> {
    let p = Palette::current(cx);
    let speed = ltr_value(i18n(cx).locale(), &speed_text(task)?);
    // The buttons of the row show in its place
    let line = div().group_hover(ROW_GROUP, |s| s.invisible());
    let line = line.flex_shrink_0().whitespace_nowrap();
    Some(line.note(&p).text_color(p.text_2).child(speed))
}

fn progress(task: &TaskView, cx: &App) -> Option<Meter> {
    let p = Palette::current(cx);
    let id = SharedString::from(format!("progress-{}", task.gid));
    let color = color_of(task.state, &p);
    has_meter(task).then(|| Meter::new(id, task.progress() as f32, color, 3.))
}

fn note_line(text: String, is_error: bool, cx: &App) -> Div {
    let p = Palette::current(cx);
    div()
        .min_w_0()
        .truncate()
        .note(&p)
        .when(is_error, |el| el.text_color(p.danger))
        .child(text)
}

fn caption_line(task: &TaskView, cx: &App) -> Div {
    let (text, is_error) = caption(task, &i18n(cx));
    note_line(text, is_error, cx)
}

// A narrow compact row has no caption, so its end says what the task is doing
fn state_line(task: &TaskView, cx: &App) -> Option<Div> {
    let t = i18n(cx);
    let error = task.error.as_ref().and_then(|error| error_text(error, &t));
    let is_error = error.is_some();
    let text = error.or_else(|| state_text(task, &t))?;
    let line = note_line(text, is_error, cx).max_w(px(TRAILING));
    Some(line.group_hover(ROW_GROUP, |s| s.invisible()))
}

pub fn lines(task: &TaskView, speed: Option<Div>, cx: &App) -> Div {
    let title = h_flex()
        .flex_row_dir(cx)
        .gap(gap::PEER)
        .child(name(task, cx))
        .children(speed);
    v_flex()
        .flex_1()
        .min_w_0()
        .gap(gap::BOUND)
        .child(title)
        .children(progress(task, cx))
        .child(caption_line(task, cx))
}

// The start of a card row, and the top of the detail it opens into
pub fn face(task: &TaskView, speed: Option<Div>, cx: &App) -> Div {
    h_flex()
        .flex_row_dir(cx)
        .flex_1()
        .min_w_0()
        .gap(gap::GROUP)
        .child(tile(task, 40., cx))
        .child(lines(task, speed, cx))
}

// Buttons shown over the end of a row under the pointer
pub fn over_end(buttons: impl IntoElement, cx: &App) -> Div {
    let p = Palette::current(cx);
    h_flex()
        .absolute()
        .top_0()
        .bottom_0()
        .inset_e(inset::CONTROL, cx)
        .invisible()
        .group_hover(ROW_GROUP, |s| s.visible())
        .child(
            div()
                .rounded(radius::CONTROL)
                .bg(p.popover)
                .shadow(p.shadow_1())
                .child(buttons),
        )
}

fn actions(task: &TaskView, cx: &App) -> impl IntoElement {
    let t = i18n(cx);
    let id = |part: &str| SharedString::from(format!("{part}-{}", task.gid));
    let send = |act: TaskAct| {
        let gid = task.gid.clone();
        move |cx: &mut App| Command::Task(act, gid.clone()).send(cx)
    };
    let reveal = send(TaskAct::ShowInFolder);
    let (delete, delete_files) = (send(TaskAct::Delete), send(TaskAct::DeleteWithFiles));
    let menu = task.clone();
    h_flex()
        .flex_row_dir(cx)
        .flex_shrink_0()
        .child(
            Btn::icon(id("folder"), IconName::Folder, t.t("task.show-in-folder"))
                .on_click(move |_, _, cx| reveal(cx)),
        )
        .child(
            Btn::icon(
                id("delete"),
                IconName::Trash,
                t.t(acts::delete_label(task.state)),
            )
            .danger()
            .on_click(move |event, _, cx| {
                if event.modifiers().shift {
                    delete_files(cx);
                } else {
                    delete(cx);
                }
            }),
        )
        .child(menu_button(
            Btn::icon(id("more"), IconName::Ellipsis, t.t("task.more-actions")),
            move |_, cx| task_menu(&menu, cx),
        ))
}

const TRAILING: f32 = 92.;

fn trailing(task: &TaskView, note: Option<Div>, cx: &App) -> Div {
    div()
        .relative()
        .flex_shrink_0()
        .h_full()
        .min_w(px(TRAILING))
        .child(
            h_flex()
                .flex_row_dir(cx)
                .h_full()
                .justify_flex_end()
                .children(note),
        )
        .child(
            h_flex()
                .flex_row_dir(cx)
                .absolute()
                .top_0()
                .bottom_0()
                .inset_e(px(0.), cx)
                .invisible()
                .group_hover(ROW_GROUP, |s| s.visible())
                .child(actions(task, cx)),
        )
}

pub fn row(task: &TaskView, style: RowStyle, is_selected: bool, is_tight: bool, cx: &App) -> Div {
    let p = Palette::current(cx);
    let base = h_flex()
        .flex_row_dir(cx)
        .group(ROW_GROUP)
        .size_full()
        .px(inset::WELL)
        .gap(gap::GROUP)
        .rounded(match style {
            RowStyle::Card => radius::CARD,
            RowStyle::Compact => radius::CONTROL,
        })
        .map(|el| {
            if is_selected {
                el.bg(p.primary_soft)
            } else {
                el.hover(move |s| s.bg(p.fill))
            }
        });
    match style {
        RowStyle::Card if is_tight => base
            .relative()
            .child(face(task, speed(task, cx), cx))
            .child(over_end(actions(task, cx), cx)),
        RowStyle::Card => {
            let end = trailing(task, speed(task, cx), cx);
            base.child(face(task, None, cx)).child(end)
        }
        RowStyle::Compact => {
            let state = || is_tight.then(|| state_line(task, cx)).flatten();
            let end = trailing(task, speed(task, cx).or_else(state), cx);
            base.child(tile(task, 26., cx))
                .child(name(task, cx))
                .when(!is_tight, |el| {
                    el.child(caption_line(task, cx).max_w(relative(0.5)))
                })
                .children(
                    progress(task, cx).map(|meter| div().w(px(72.)).flex_shrink_0().child(meter)),
                )
                .child(end)
        }
    }
}
