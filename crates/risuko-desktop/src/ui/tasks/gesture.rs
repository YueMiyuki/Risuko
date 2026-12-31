use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::base::LogicalStyledExt as _;
use gpui_kit::component::h_flex;
use gpui_kit::{
    div, px, App, AppContext as _, Context, Div, DragMoveEvent, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Point,
    Render, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
};
use risuko_core::tasks::{TaskFilter, TaskSort, TaskState, TaskView};

use super::acts::name_of;
use super::feed::TaskFeed;
use super::selection::Selection;
use super::{page_slice, TasksPage};
use crate::ui::kit::{icon, toast};
use crate::ui::shared::{tr, AskCore as _};
use crate::ui::spacing::{inset, radius};
use crate::ui::theme::{sp, Palette};

pub const GRIP_GROUP: &str = "task-grip";
const EDGE: Pixels = px(44.);
const EDGE_STEP: Pixels = px(14.);
const EDGE_EVERY: Duration = Duration::from_millis(32);

#[derive(Default)]
pub struct Gesture {
    area: Option<Area>,
    drop_at: Option<usize>,
    skips_click: bool,
    is_scrolling: bool,
}

// A rectangle drawn over the rows to select them
struct Area {
    from: Point<Pixels>,
    to: Point<Pixels>,
    before: HashSet<String>,
    is_drawn: bool,
}

#[derive(Clone)]
pub struct DraggedTasks {
    gids: Rc<[String]>,
    group: u8,
    label: SharedString,
}

impl Render for DraggedTasks {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::current(cx);
        div()
            .max_w(px(320.))
            .truncate()
            .px(inset::WELL)
            .py(inset::CONTROL)
            .rounded(radius::CONTROL)
            .bg(p.popover)
            .shadow(p.shadow_2())
            .text_size(sp(13.))
            .text_color(p.text_1)
            .child(self.label.clone())
    }
}

// Tasks can only trade places with tasks in the same state
pub fn group_of(task: &TaskView) -> Option<u8> {
    match task.state {
        TaskState::Active | TaskState::Seeding | TaskState::Checking => Some(0),
        TaskState::Waiting | TaskState::Paused => Some(1),
        TaskState::Scheduled => Some(2),
        TaskState::Complete | TaskState::Error | TaskState::Removed => None,
    }
}

pub fn dragged_tasks(
    task: &TaskView,
    selection: &Selection,
    tasks: &[TaskView],
    cx: &App,
) -> Option<DraggedTasks> {
    let group = group_of(task)?;
    let gids: Vec<String> = if selection.has(&task.gid) {
        let chosen = tasks.iter().filter(|other| selection.has(&other.gid));
        let same = chosen.filter(|other| group_of(other) == Some(group));
        same.map(|other| other.gid.clone()).collect()
    } else {
        vec![task.gid.clone()]
    };
    let label = match gids.len() {
        1 => name_of(task, cx),
        count => format!("{} ({count})", name_of(task, cx)),
    };
    Some(DraggedTasks {
        gids: gids.into(),
        group,
        label: label.into(),
    })
}

pub fn grip(
    task: &TaskView,
    selection: &Selection,
    tasks: &[TaskView],
    side: Pixels,
    cx: &App,
) -> Option<impl IntoElement> {
    let p = Palette::current(cx);
    let dragged = dragged_tasks(task, selection, tasks, cx)?;
    Some(
        h_flex()
            .id(SharedString::from(format!("drag-{}", task.gid)))
            .aria_label(tr("task.reorder-handle", cx))
            .absolute()
            .top_0()
            .bottom_0()
            .inset_s(px(0.), cx)
            .w(side.max(inset::CARD))
            .justify_center()
            .text_color(p.text_3)
            .invisible()
            .group_hover(GRIP_GROUP, |s| s.visible())
            .cursor_grab()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
            .child(icon(IconName::GripVertical, 12., cx)),
    )
}

pub fn follow_pointer(el: Stateful<Div>, cx: &mut Context<TasksPage>) -> Stateful<Div> {
    // A button in a row keeps the release to itself, which leaves a rectangle behind
    let forget =
        cx.listener(|page: &mut TasksPage, _: &MouseDownEvent, _, _| page.gesture.area = None);
    el.capture_any_mouse_down(forget)
        .on_mouse_down(MouseButton::Left, cx.listener(TasksPage::press))
        .on_mouse_move(cx.listener(TasksPage::draw_area))
        .on_mouse_up(
            MouseButton::Left,
            cx.listener(|page, _, window, cx| page.release(window, cx)),
        )
        .on_mouse_up_out(
            MouseButton::Left,
            cx.listener(|page, _, window, cx| page.release(window, cx)),
        )
        .on_drag_move(cx.listener(TasksPage::drag_over))
        .on_drop(cx.listener(TasksPage::drop_tasks))
}

impl Gesture {
    pub fn take_click(&mut self) -> bool {
        std::mem::take(&mut self.skips_click)
    }

    pub fn marks(&self, page: &TasksPage, window: &Window, cx: &App) -> Vec<Div> {
        let p = Palette::current(cx);
        let offset = page.rows.0.borrow().base_handle.offset().y;
        let drawn = self.area.as_ref().filter(|area| area.is_drawn).map(|area| {
            let (top, bottom) = (area.from.y.min(area.to.y), area.from.y.max(area.to.y));
            let (left, right) = (area.from.x.min(area.to.x), area.from.x.max(area.to.x));
            div()
                .absolute()
                .left(left)
                .top(top + offset)
                .w(right - left)
                .h(bottom - top)
                .rounded(radius::MARK)
                .bg(p.primary_soft)
                .border_1()
                .border_color(p.primary)
        });
        let line = self.drop_at.map(|place| {
            let side = page.row_side(window, cx);
            div()
                .absolute()
                .top(offset + page.height(window, cx) * place as f32 - px(1.))
                .left(side)
                .right(side)
                .h(px(2.))
                .rounded_full()
                .bg(p.primary)
        });
        drawn.into_iter().chain(line).collect()
    }
}

impl TasksPage {
    fn spot(&self, at: Point<Pixels>) -> Point<Pixels> {
        let list = self.rows.0.borrow().base_handle.clone();
        let (view, offset) = (list.bounds(), list.offset());
        gpui_kit::point(at.x - view.left(), at.y - view.top() - offset.y)
    }

    pub fn can_move(&self, cx: &App) -> bool {
        let feed = self.feed.read(cx);
        let query = feed.query();
        feed.answers_query()
            && !matches!(query.view, TaskFilter::Completed | TaskFilter::Stopped)
            && query.sort == TaskSort::Default
            && query.tag.is_empty()
            && query.text.is_empty()
    }

    fn press(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        let adds = event.modifiers.shift || event.modifiers.secondary(cx);
        let spot = self.spot(event.position);
        self.gesture.skips_click = false;
        self.gesture.area = Some(Area {
            from: spot,
            to: spot,
            before: if adds {
                self.selection.all()
            } else {
                HashSet::new()
            },
            is_drawn: false,
        });
    }

    fn draw_area(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.dragging() || cx.has_active_drag() {
            return;
        }
        let to = self.spot(event.position);
        let height = self.height(window, cx);
        let Some(area) = &mut self.gesture.area else {
            return;
        };
        let moved = to - area.from;
        area.to = to;
        area.is_drawn |= moved.x.abs() >= px(4.) || moved.y.abs() >= px(4.);
        if !area.is_drawn {
            return;
        }
        let place = |y: Pixels| (f32::from(y.max(px(0.))) / f32::from(height)) as usize;
        let (top, bottom) = (area.from.y.min(to.y), area.from.y.max(to.y));
        let covered: RangeInclusive<usize> = place(top)..=place(bottom);
        let tasks = page_slice(&self.drawn.list.tasks, self.drawn_page, cx)
            .iter()
            .enumerate();
        let covered = tasks.filter(|(place, _)| covered.contains(place) && bottom > px(0.));
        let gids: HashSet<String> = covered.map(|(_, task)| task.gid.clone()).collect();
        self.selection.set(area.before.union(&gids).cloned());
        self.scroll_at_edge(event.position, window, cx);
        cx.notify();
    }

    fn release(&mut self, window: &Window, cx: &mut Context<Self>) {
        if let Some(area) = self.gesture.area.take() {
            self.gesture.skips_click = area.is_drawn;
            let end = self.height(window, cx) * self.page_tasks(cx).len() as f32;
            if !area.is_drawn && area.from.y > end {
                self.selection.clear();
            }
        }
        self.gesture.drop_at = None;
        cx.notify();
    }

    // The first place of the group and the place behind its last task
    fn places_of(&self, group: u8, cx: &App) -> Option<(usize, usize)> {
        let tasks = self.page_tasks(cx);
        let is_same = |task: &TaskView| group_of(task) == Some(group);
        let first = tasks.iter().position(is_same)?;
        Some((first, tasks.iter().rposition(is_same)? + 1))
    }

    fn drag_over(
        &mut self,
        event: &DragMoveEvent<DraggedTasks>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = event.drag(cx).group;
        let at = event.event.position;
        let place = f32::from(self.spot(at).y) / f32::from(self.height(window, cx));
        let places = self.places_of(group, cx);
        let is_over = event.bounds.contains(&at);
        self.gesture.drop_at = places
            .filter(|_| is_over)
            .map(|(first, end)| (place.round().max(0.) as usize).clamp(first, end));
        self.scroll_at_edge(at, window, cx);
        cx.notify();
    }

    fn drop_tasks(&mut self, dragged: &DraggedTasks, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(place) = self.gesture.drop_at.take() {
            self.move_to(&dragged.gids, dragged.group, place, window, cx);
        }
    }

    // Before the task that is at the place now
    fn move_to(
        &mut self,
        gids: &[String],
        group: u8,
        place: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((first, end)) = self.places_of(group, cx) else {
            return;
        };
        let tasks = self.page_tasks(cx);
        let stays = |task: &&TaskView| !gids.contains(&task.gid);
        let next = tasks[place.clamp(first, end)..end].iter().find(stays);
        let last = tasks[first..place.clamp(first, end)]
            .iter()
            .rev()
            .find(stays);
        let (target, after) = match (next, last) {
            (Some(next), _) => (next.gid.clone(), false),
            (None, Some(last)) => (last.gid.clone(), true),
            (None, None) => return,
        };
        let gids = gids.to_vec();
        self.feed
            .update(cx, |feed, cx| feed.move_tasks(&gids, &target, after, cx));
        cx.ask(
            window,
            |core| async move { core.reorder_tasks(&gids, &target, after).await },
            |page, answer, window, cx| {
                if let Err(error) = answer {
                    toast::error(error, window, cx);
                }
                page.feed.update(cx, TaskFeed::refresh);
            },
        );
        cx.notify();
    }

    pub fn move_by_key(&mut self, down: bool, window: &mut Window, cx: &mut Context<Self>) {
        let tasks = self.page_tasks(cx);
        let Some(gid) = self.selection.last() else {
            return;
        };
        let Some(place) = tasks.iter().position(|task| task.gid == gid) else {
            return;
        };
        let (Some(group), true) = (group_of(&tasks[place]), self.can_move(cx)) else {
            return;
        };
        let gids = [gid.to_string()];
        let to = if down {
            place + 2
        } else {
            place.saturating_sub(1)
        };
        self.move_to(&gids, group, to, window, cx);
    }

    fn edge_step(&self, at: Point<Pixels>) -> Pixels {
        let view = self.rows.0.borrow().base_handle.bounds();
        if at.y < view.top() + EDGE {
            EDGE_STEP
        } else if at.y > view.bottom() - EDGE {
            -EDGE_STEP
        } else {
            px(0.)
        }
    }

    fn scroll_by(&self, step: Pixels) -> bool {
        let list = self.rows.0.borrow().base_handle.clone();
        let before = list.offset();
        let y = (before.y + step).clamp(-list.max_offset().y, px(0.));
        list.set_offset(gpui_kit::point(before.x, y));
        y != before.y
    }

    fn scroll_at_edge(&mut self, at: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        if self.gesture.is_scrolling || self.edge_step(at) == px(0.) {
            return;
        }
        self.gesture.is_scrolling = true;
        cx.spawn_in(window, async move |page, cx| loop {
            cx.background_executor().timer(EDGE_EVERY).await;
            let goes_on = page.update_in(cx, |page, window, cx| {
                let is_held = cx.has_active_drag() || page.gesture.area.is_some();
                let step = page.edge_step(window.mouse_position());
                let goes_on = is_held && step != px(0.) && page.scroll_by(step);
                page.gesture.is_scrolling = goes_on;
                cx.notify();
                goes_on
            });
            if !goes_on.unwrap_or(false) {
                break;
            }
        })
        .detach();
    }
}
