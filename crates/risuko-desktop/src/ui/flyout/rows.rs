use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex, StyledExt as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    div, px, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::i18n::ltr_value;
use risuko_core::tasks::{TaskState, TaskView};

use super::Flyout;
use crate::shell::TaskAct;
use crate::ui::kit::{icon, toast, Btn, Meter, TextStyle as _, TIP_DELAY};
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::spacing::{gap, inset};
use crate::ui::tasks::{
    act_on, caption, color_of, mark_of, name_of, speed_text, toggle_label, toggle_mark,
};
use crate::ui::theme::{sp, Palette};

const HEIGHT: f32 = 56.;
const GROUP: &str = "flyout-row";

impl Flyout {
    pub(super) fn rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let tasks = self.feed.read(cx).tasks();
        let tasks = tasks.get(range).map(<[TaskView]>::to_vec);
        tasks
            .into_iter()
            .flatten()
            .map(|task| Self::row(task, cx).into_any_element())
            .collect()
    }

    // Deleted as the panel always did it: without a question, the files stay
    fn delete(task: &TaskView, window: &mut Window, cx: &mut Context<Self>) {
        let gid = task.gid.clone();
        let name = name_of(task, cx);
        cx.ask(
            window,
            |core| async move { core.remove_tasks(&[gid], false).await },
            move |_, answer, window, cx| {
                let t = i18n(cx);
                let name = [("taskName", name.as_str())];
                match answer {
                    Ok(_) => {
                        toast::success(t.t_args("task.delete-task-success", &name), window, cx);
                    }
                    Err(error) => {
                        let text = t.t_args("task.delete-task-fail", &name);
                        toast::error(format!("{text}: {error}"), window, cx);
                    }
                }
            },
        );
    }

    fn run(act: TaskAct, task: &TaskView) -> impl Fn(&ClickEvent, &mut Window, &mut gpui_kit::App) {
        let task = task.clone();
        move |_, window, cx| act_on(act, &task, window, cx)
    }

    fn actions(task: &TaskView, cx: &mut Context<Self>) -> impl IntoElement {
        let id = |part: &str| SharedString::from(format!("fly-{part}-{}", task.gid));
        let toggle = (task.state != TaskState::Complete).then(|| {
            let label = tr(toggle_label(task.state), cx);
            Btn::icon(id("tog"), toggle_mark(task.state), label)
                .on_click(Self::run(TaskAct::Toggle, task))
        });
        let reveal = (task.state == TaskState::Complete).then(|| {
            let label = tr("task.show-in-folder", cx);
            Btn::icon(id("open"), IconName::FolderOpen, label)
                .on_click(Self::run(TaskAct::ShowInFolder, task))
        });
        let doomed = task.clone();
        let delete = Btn::icon(id("del"), IconName::Trash, tr("task.delete-task", cx))
            .danger()
            .on_click(cx.listener(move |_, _, window, cx| Self::delete(&doomed, window, cx)));
        h_flex()
            .flex_row_dir(cx)
            .children(toggle)
            .children(reveal)
            .child(delete)
    }

    fn row(task: TaskView, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        let t = i18n(cx);
        let (caption, is_error) = caption(&task, &t);
        let speed = speed_text(&task).map(|speed| ltr_value(t.locale(), &speed));
        let is_unfinished =
            !task.state.is_stopped() && task.state != TaskState::Seeding && task.progress() < 1.;
        let mark = div()
            .flex()
            .flex_shrink_0()
            .size(px(30.))
            .items_center()
            .justify_center()
            .rounded(px(8.))
            .bg(p.fill)
            .text_color(if is_error { p.danger } else { p.text_2 })
            .child(icon(mark_of(&task), 14., cx));
        let name = name_of(&task, cx);
        let tip = SharedString::from(name.clone());
        let title = h_flex()
            .flex_row_dir(cx)
            .gap(gap::PEER)
            .child(
                div()
                    .id(SharedString::from(format!("fly-name-{}", task.gid)))
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(sp(13.))
                    .font_medium()
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .tooltip_show_delay(TIP_DELAY)
                    .child(name.replace(['\r', '\n'], " "))
                    .test_support(),
            )
            .children(speed.map(|speed| div().flex_shrink_0().note(&p).child(speed)));
        let text = v_flex()
            .flex_1()
            .min_w_0()
            .gap(px(3.))
            .child(title)
            .when(is_unfinished, |el| {
                let id = SharedString::from(format!("fly-progress-{}", task.gid));
                let color = color_of(task.state, &p);
                el.child(Meter::new(id, task.progress() as f32, color, 3.))
            })
            .child(
                div()
                    .truncate()
                    .note(&p)
                    .when(is_error, |el| el.text_color(p.danger))
                    .child(caption),
            );
        // The buttons lie over the end of the row, on an opaque ground
        let actions = div()
            .absolute()
            .top_0()
            .bottom_0()
            .inset_e(inset::CHIP, cx)
            .flex()
            .items_center()
            .invisible()
            .group_hover(GROUP, |s| s.visible())
            .child(
                div()
                    .rounded(px(8.))
                    .bg(p.popover)
                    .shadow(p.shadow_1())
                    .child(Self::actions(&task, cx)),
            );
        let opened = task.clone();
        h_flex()
            .id(SharedString::from(format!("fly-item-{}", task.gid)))
            .group(GROUP)
            .flex_row_dir(cx)
            .relative()
            .w_full()
            .h(px(HEIGHT))
            .px(inset::CONTROL)
            .gap(gap::PEER)
            .rounded(px(10.))
            .hover(move |s| s.bg(p.fill))
            .on_click(cx.listener(move |_, event: &ClickEvent, window, cx| {
                if event.click_count() == 2 && opened.state == TaskState::Complete {
                    act_on(TaskAct::Open, &opened, window, cx);
                }
            }))
            .child(mark)
            .child(text)
            .child(actions)
            .test_support()
    }
}
