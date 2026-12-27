use std::rc::Rc;

use gpui_kit::{Context, Subscription, Window};
use risuko_core::policies::CoreEvent;
use risuko_core::tasks::{TaskList, TaskQuery, TaskView};

use crate::ui::shared::{core, core_events, prefs, run_on_core, Turn};

// Rows and what they answer. A view holds on to them while they fade out
#[derive(Clone)]
pub struct Answer {
    pub query: TaskQuery,
    pub list: TaskList,
}

pub struct TaskFeed {
    query: TaskQuery,
    answer: Rc<Answer>,
    turn: Turn,
    moves: u64,
    is_loaded: bool,
    is_shown: bool,
    is_stale: bool,
    _watched: [Subscription; 3],
}

pub fn may_follow(window: &Window, cx: &gpui_kit::App) -> bool {
    window.is_window_active() || window.is_visible() && prefs(cx).on("refresh-in-background")
}

impl TaskFeed {
    pub fn new(query: TaskQuery, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let events = core_events(cx);
        let answer = Answer {
            query: query.clone(),
            list: TaskList::default(),
        };
        let mut feed = Self {
            query,
            answer: Rc::new(answer),
            turn: Turn::default(),
            moves: 0,
            is_loaded: false,
            is_shown: true,
            is_stale: false,
            _watched: [
                cx.subscribe_in(&events, window, |feed, _, event, window, cx| {
                    let may_read = if matches!(event, CoreEvent::TaskListChanged) {
                        window.is_visible()
                    } else if matches!(event, CoreEvent::StatUpdated(_)) {
                        may_follow(window, cx)
                    } else {
                        return;
                    };
                    feed.is_stale = true;
                    if may_read && feed.is_shown {
                        feed.refresh(cx);
                    }
                }),
                cx.observe_window_activation(window, |feed, _, cx| feed.catch_up(cx)),
                cx.observe_window_visibility(window, |feed, _, _, cx| feed.catch_up(cx)),
            ],
        };
        feed.refresh(cx);
        feed
    }

    pub fn query(&self) -> &TaskQuery {
        &self.query
    }

    pub fn answer(&self) -> &Rc<Answer> {
        &self.answer
    }

    pub fn list(&self) -> &TaskList {
        &self.answer.list
    }

    pub fn tasks(&self) -> &[TaskView] {
        &self.answer.list.tasks
    }

    pub fn task(&self, gid: &str) -> Option<&TaskView> {
        self.tasks().iter().find(|task| task.gid == gid)
    }

    pub fn is_loaded(&self) -> bool {
        self.is_loaded
    }

    pub fn answers_query(&self) -> bool {
        self.query == self.answer.query
    }

    pub fn set_shown(&mut self, is_shown: bool, cx: &mut Context<Self>) {
        self.is_shown = is_shown;
        self.catch_up(cx);
    }

    fn catch_up(&mut self, cx: &mut Context<Self>) {
        if self.is_stale && self.is_shown {
            self.refresh(cx);
        }
    }

    pub fn ask(&mut self, change: impl FnOnce(&mut TaskQuery), cx: &mut Context<Self>) {
        let before = self.query.clone();
        change(&mut self.query);
        if self.query != before {
            self.refresh(cx);
            cx.notify();
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.is_stale = false;
        if !self.turn.take() {
            return;
        }
        let (query, moves) = (self.query.clone(), self.moves);
        let asked = query.clone();
        let answer = run_on_core(
            &core(cx),
            |core| async move { core.list_tasks(&query).await },
        );
        cx.spawn(async move |feed, cx| {
            let answer = answer.await;
            let _ = feed.update(cx, |feed, cx| {
                let is_current = asked == feed.query && moves == feed.moves;
                if feed.turn.end() || !is_current {
                    feed.refresh(cx);
                }
                if is_current {
                    if let Ok(Ok(list)) = answer {
                        feed.answer = Rc::new(Answer { query: asked, list });
                    }
                    feed.is_loaded = true;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    // Shown at once. A list that was read before the move no longer counts
    pub fn move_tasks(
        &mut self,
        gids: &[String],
        target: &str,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        if gids.iter().any(|gid| gid == target) {
            return;
        }
        let tasks = &mut Rc::make_mut(&mut self.answer).list.tasks;
        let is_moved = |task: &TaskView| gids.contains(&task.gid);
        let moved: Vec<TaskView> = tasks.extract_if(.., |task| is_moved(task)).collect();
        let place = tasks.iter().position(|task| task.gid == target);
        let place = place.map_or(tasks.len(), |place| place + usize::from(after));
        tasks.splice(place..place, moved);
        self.moves += 1;
        cx.notify();
    }
}
