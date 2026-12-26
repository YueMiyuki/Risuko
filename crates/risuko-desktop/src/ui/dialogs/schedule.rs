use gpui_kit::component::v_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    px, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window,
};
use risuko_core::policies::MissedTask;
use risuko_core::utils::format::{format_local_datetime, next_two_am_epoch};

use crate::ui::kit::modal::{self, Dialog, Leave};
use crate::ui::kit::{problem, toast, Btn, DateTimeField, Group, Row, Sheet, TimeChosen};
use crate::ui::shared::{tr, AskCore as _};

pub struct Schedule {
    gid: String,
    name: String,
    time: Entity<DateTimeField>,
    is_busy: bool,
    focus: FocusHandle,
    _chosen: Subscription,
}

impl EventEmitter<DismissEvent> for Schedule {}

pub fn open(gid: String, name: String, start_at: Option<u64>, window: &mut Window, cx: &mut App) {
    let dialog = cx.new(|cx| {
        let at = start_at.unwrap_or_else(next_two_am_epoch);
        let time =
            cx.new(|cx| DateTimeField::new("schedule-time", Some(at), window, cx).for_later());
        Schedule {
            gid,
            name,
            _chosen: cx.subscribe(&time, |_, _, _: &TimeChosen, cx| cx.notify()),
            time,
            is_busy: false,
            focus: cx.focus_handle(),
        }
    });
    modal::open(&dialog, window, cx);
}

impl Focusable for Schedule {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for Schedule {
    fn leave(&mut self, _: Leave, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let time = self.time.read(cx);
        let Some(at) = time.at().filter(|_| !self.is_busy && !time.is_past()) else {
            return;
        };
        self.is_busy = true;
        let gid = self.gid.clone();
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| {
            core.schedule_task(&gid, at).await
        };
        cx.ask(window, work, |dialog, answer, window, cx| {
            dialog.is_busy = false;
            match answer {
                Ok(()) => cx.emit(DismissEvent),
                Err(error) => toast::error(error, window, cx),
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Render for Schedule {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let is_past = self.time.read(cx).is_past();
        let cancel = Btn::new("schedule-cancel", tr("app.cancel", cx))
            .on_click(cx.listener(|dialog, _, window, cx| dialog.leave(Leave::Escape, window, cx)));
        let confirm = Btn::new("schedule-confirm", tr("task.schedule-confirm", cx))
            .primary()
            .busy(self.is_busy)
            .disabled(is_past)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.confirm(window, cx)));
        v_flex().min_h_0().track_focus(&self.focus).child(
            Sheet::new("schedule", tr("task.schedule-dialog-title", cx))
                .text(self.name.clone())
                .child(self.time.clone())
                .when(is_past, |sheet| {
                    sheet.child(problem(tr("task.schedule-pick-later", cx), cx))
                })
                .action(cancel)
                .action(confirm),
        )
    }
}

pub struct Missed {
    tasks: Vec<MissedTask>,
    is_busy: bool,
    focus: FocusHandle,
}

impl EventEmitter<DismissEvent> for Missed {}

pub fn open_missed(tasks: Vec<MissedTask>, window: &mut Window, cx: &mut App) {
    let dialog = cx.new(|cx| Missed {
        tasks,
        is_busy: false,
        focus: cx.focus_handle(),
    });
    modal::open_when_free(&dialog, window, cx);
}

impl Missed {
    fn start(&mut self, gids: Vec<String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_busy {
            return;
        }
        self.is_busy = true;
        let work = async move |core: std::sync::Arc<risuko_core::RisukoCore>| {
            let (mut started, mut error) = (Vec::new(), None);
            for gid in gids {
                match core.start_task_now(&gid).await {
                    Ok(_) => started.push(gid),
                    Err(e) => error = Some(e),
                }
            }
            (started, error)
        };
        cx.ask(window, work, |dialog, (started, error), window, cx| {
            dialog.is_busy = false;
            dialog.tasks.retain(|task| !started.contains(&task.gid));
            if let Some(error) = error {
                toast::error(error, window, cx);
            }
            if dialog.tasks.is_empty() {
                cx.emit(DismissEvent);
            }
            cx.notify();
        });
        cx.notify();
    }
}

impl Focusable for Missed {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog for Missed {
    fn leave(&mut self, _: Leave, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_busy {
            cx.emit(DismissEvent);
        }
    }

    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let gids = self.tasks.iter().map(|task| task.gid.clone()).collect();
        self.start(gids, window, cx);
    }
}

impl Render for Missed {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.tasks.iter().enumerate().map(|(index, task)| {
            let gid = task.gid.clone();
            let id = SharedString::from(format!("missed-start-{index}"));
            Row::new(task.name.clone())
                .hint(format_local_datetime(task.start_at))
                .control(
                    Btn::new(id, tr("task.start-now", cx))
                        .small()
                        .disabled(self.is_busy)
                        .on_click(cx.listener(move |dialog, _, window, cx| {
                            dialog.start(vec![gid.clone()], window, cx);
                        })),
                )
        });
        let list = v_flex()
            .id("missed-tasks")
            .max_h(px(320.))
            .min_h_0()
            .overflow_y_scroll()
            .child(Group::new().children(rows));
        let later = Btn::new("missed-dismiss", tr("task.missed-schedule-dismiss", cx))
            .on_click(cx.listener(|dialog, _, window, cx| dialog.leave(Leave::Escape, window, cx)));
        let start = Btn::new("missed-start-all", tr("task.missed-schedule-start-all", cx))
            .primary()
            .busy(self.is_busy)
            .on_click(cx.listener(|dialog, _, window, cx| dialog.confirm(window, cx)));
        v_flex().min_h_0().track_focus(&self.focus).child(
            Sheet::new("missed", tr("task.missed-schedule-title", cx))
                .width(440.)
                .child(list)
                .action(later)
                .action(start),
        )
    }
}
