use std::ops::Range;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::{
    px, ClickEvent, Context, InteractiveElement as _, IntoElement, ParentElement as _,
    SharedString, StatefulInteractiveElement as _, Styled as _, TestSupportExt as _, Window,
};
use risuko_core::tasks::{TaskState, TaskView};

use super::Flyout;
use crate::shell::TaskAct;
use crate::ui::kit::{icon, toast, Btn, TIP_DELAY};
use crate::ui::shared::{i18n, tr, AskCore as _};
use crate::ui::spacing::{gap, inset, radius};
use crate::ui::tasks::{
    act_on, delete_label, lines, mark_of, name_of, over_end, speed, toggle_label, toggle_mark,
    ROW_GROUP,
};
use crate::ui::theme::Palette;

const HEIGHT: f32 = 56.;

impl Flyout {
    pub(super) fn rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui_kit::AnyElement> {
        let tasks = self.drawn.list.tasks.get(range).map(<[TaskView]>::to_vec);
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
        let [done, failed] = if task.state.is_stopped() {
            ["task.remove-record-success", "task.remove-record-fail"]
        } else {
            ["task.delete-task-success", "task.delete-task-fail"]
        };
        cx.ask(
            window,
            |core| async move { core.remove_tasks(&[gid], false).await },
            move |_, answer, window, cx| {
                let t = i18n(cx);
                let name = [("taskName", name.as_str())];
                match answer {
                    Ok(_) => {
                        toast::success(t.t_args(done, &name), window, cx);
                    }
                    Err(error) => {
                        let text = t.t_args(failed, &name);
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
            Btn::icon(id("open"), IconName::Folder, label)
                .on_click(Self::run(TaskAct::ShowInFolder, task))
        });
        let doomed = task.clone();
        let label = tr(delete_label(task.state), cx);
        let delete = Btn::icon(id("del"), IconName::Trash, label)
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
        let color = if task.state == TaskState::Error {
            p.danger
        } else {
            p.text_2
        };
        let mark = h_flex()
            .flex_shrink_0()
            .size(px(30.))
            .justify_center()
            .rounded(radius::INNER)
            .bg(p.fill)
            .text_color(color)
            .child(icon(mark_of(&task), 14., cx));
        let tip = SharedString::from(name_of(&task, cx));
        let text = lines(&task, speed(&task, cx), cx)
            .id(SharedString::from(format!("fly-name-{}", task.gid)))
            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
            .tooltip_show_delay(TIP_DELAY);
        let actions = over_end(Self::actions(&task, cx), cx);
        let opened = task.clone();
        h_flex()
            .id(SharedString::from(format!("fly-item-{}", task.gid)))
            .group(ROW_GROUP)
            .flex_row_dir(cx)
            .relative()
            .w_full()
            .h(px(HEIGHT))
            .px(inset::CONTROL)
            .gap(gap::PEER)
            .rounded(radius::CONTROL)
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
